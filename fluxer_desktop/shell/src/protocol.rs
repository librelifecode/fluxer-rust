// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `fluxer-app://app/` scheme. It serves the bundled web app, rewrites
//! `index.html` the way the Electron shell does (CSP nonce, preboot theme,
//! instance product name), and forwards `/api/<instance>/…` and
//! `/proxy/<instance>?url=…` to the instance so the renderer never needs CORS.

use crate::config::{self, DesktopSettings};
use crate::runtime::{RuntimePlan, RuntimePlans, http_origin};
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderName, HeaderValue};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use percent_encoding::percent_decode_str;
use serde_json::json;
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use url::Url;

const MAX_PROXY_BODY_BYTES: usize = 1024 * 1024 * 1024;
const PROXY_RESPONSE_DOCUMENT_POLICY: &str = "sandbox; default-src 'none'; frame-ancestors 'none'";
const UPLOAD_ID_HEADER: &str = "x-fluxer-local-upload-id";

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];
const API_REQUEST_BLOCKLIST: &[&str] = &[
    "x-fluxer-desktop-protocol-authorization",
    UPLOAD_ID_HEADER,
    "accept-encoding",
    "content-length",
    "cookie",
    "expect",
    "host",
    "origin",
    "proxy-connection",
    "referer",
];
const REMOTE_RESOURCE_EXTRA_BLOCKLIST: &[&str] = &["authorization", "x-fluxer-sudo-mode-jwt"];
const RESPONSE_BLOCKLIST: &[&str] = &[
    "access-control-allow-credentials",
    "access-control-allow-headers",
    "access-control-allow-methods",
    "access-control-allow-origin",
    "access-control-expose-headers",
    "access-control-max-age",
    "content-encoding",
    "content-length",
    "content-security-policy",
    "content-security-policy-report-only",
    "set-cookie",
    "set-cookie2",
];

/// Sources the web app reaches outside its own instance, from the Electron
/// shell's CSP (`LocalAppCSP.ts`), kept deliberately broad on media.
const EXTRA_CONNECT_SOURCES: &[&str] = &["https:", "wss:"];
const EXTRA_MEDIA_SOURCES: &[&str] = &["https:", "data:"];
const EXTRA_FRAME_SOURCES: &[&str] = &["https://www.youtube.com", "https://www.youtube-nocookie.com", "https:"];
const LOOPBACK_SOURCES: &[&str] = &["http://localhost:*", "http://127.0.0.1:*", "http://[::1]:*"];

/// Attachment downloads proxied through `/proxy` carry the user's token when
/// the renderer has granted it for that API endpoint.
#[derive(Default)]
pub struct AttachmentAuthorization {
    grant: Mutex<Option<(String, String, String)>>,
}

impl AttachmentAuthorization {
    pub fn set(&self, api_endpoint: &str, token: Option<&str>) -> bool {
        let mut grant = self.grant.lock().expect("attachment lock");
        let Some(token) = token.filter(|token| !token.is_empty()) else {
            *grant = None;
            return true;
        };
        let Ok(url) = Url::parse(api_endpoint) else {
            return false;
        };
        if !matches!(url.scheme(), "http" | "https") {
            return false;
        }
        *grant = Some((
            url.origin().ascii_serialization(),
            url.path().trim_end_matches('/').to_owned(),
            token.to_owned(),
        ));
        true
    }

    fn authorization_for(&self, method: &Method, target: &Url) -> Option<String> {
        if !(method == Method::GET || method == Method::HEAD) {
            return None;
        }
        let grant = self.grant.lock().expect("attachment lock");
        let (origin, base_path, token) = grant.as_ref()?;
        if target.origin().ascii_serialization() != *origin {
            return None;
        }
        let route = target.path().strip_prefix(base_path.as_str())?;
        if !route.starts_with('/') || route.contains("%2f") || route.contains("%2F") {
            return None;
        }
        let route = route
            .strip_prefix("/v")
            .and_then(|rest| rest.split_once('/').map(|(_, tail)| format!("/{tail}")))
            .unwrap_or_else(|| route.to_owned());
        route.starts_with("/attachments/").then(|| token.clone())
    }
}

pub struct LocalAppProtocol {
    pub renderer_dir: Option<PathBuf>,
    pub plans: Arc<RuntimePlans>,
    pub settings: Arc<DesktopSettings>,
    pub http: reqwest::Client,
    pub attachments: Arc<AttachmentAuthorization>,
    pub on_upload_progress: Box<dyn Fn(serde_json::Value) + Send + Sync>,
}

fn text_response(status: StatusCode, message: &str) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .header("Cache-Control", "no-store")
        .body(Cow::Owned(message.as_bytes().to_vec()))
        .expect("static response")
}

fn copy_headers(source: &HeaderMap, blocklists: &[&[&str]]) -> HeaderMap {
    let mut next = HeaderMap::new();
    for (name, value) in source {
        let lower = name.as_str();
        if HOP_BY_HOP.contains(&lower) || blocklists.iter().any(|list| list.contains(&lower)) {
            continue;
        }
        next.append(name.clone(), value.clone());
    }
    next
}

/// Requests that would render proxied content as a document are refused.
fn is_document_request(headers: &HeaderMap) -> bool {
    let dest = headers
        .get("sec-fetch-dest")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    matches!(dest, "document" | "embed" | "frame" | "iframe" | "object")
        || headers.contains_key("upgrade-insecure-requests")
}

fn is_cross_origin(headers: &HeaderMap) -> bool {
    headers
        .get("origin")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| origin != config::LOCAL_APP_ORIGIN && origin != "null")
}

/// Splits `/api/<encoded key>/rest` into the key and the local prefix.
fn parse_runtime_route(path: &str, base: &str) -> Option<(String, String)> {
    let base_with_slash = format!("/{base}/");
    let rest = path.strip_prefix(&base_with_slash)?;
    let encoded = rest.split('/').next().unwrap_or("");
    if encoded.is_empty() {
        return None;
    }
    let key = percent_decode_str(encoded).decode_utf8().ok()?.trim().to_owned();
    if key.is_empty() {
        return None;
    }
    Some((key, format!("{base_with_slash}{encoded}")))
}

fn random_nonce() -> String {
    let bytes: [u8; 16] = rand::random();
    hex::encode(bytes)
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Adds `theme-<name>` to the `<html>` element's class list.
fn stamp_theme(html: &str, theme: Option<&str>) -> String {
    let Some(theme) = theme.filter(|theme| config::is_safe_theme_token(theme)) else {
        return html.to_owned();
    };
    let Some(start) = html.find("<html") else {
        return html.to_owned();
    };
    let Some(end_rel) = html[start..].find('>') else {
        return html.to_owned();
    };
    let end = start + end_rel;
    let tag = &html[start..end];
    let class = format!("theme-{theme}");
    let new_tag = if let Some(class_pos) = tag.find("class=\"") {
        let insert = class_pos + "class=\"".len();
        format!("{}{} {}", &tag[..insert], class, &tag[insert..])
    } else {
        format!("{tag} class=\"{class}\"")
    };
    format!("{}{}{}", &html[..start], new_tag, &html[end..])
}

fn stamp_product_name(html: &str, product_name: Option<&str>) -> String {
    let Some(name) = product_name.map(str::trim).filter(|name| !name.is_empty() && name.len() <= 64) else {
        return html.to_owned();
    };
    let escaped = html_escape(name);
    let mut out = html.to_owned();
    if let (Some(open), Some(close)) = (out.find("<title"), out.find("</title>")) {
        if let Some(gt) = out[open..].find('>') {
            let content_start = open + gt + 1;
            if content_start <= close {
                out.replace_range(content_start..close, &escaped);
            }
        }
    }
    const META: &str = "<meta name=\"apple-mobile-web-app-title\" content=\"";
    if let Some(pos) = out.find(META) {
        let value_start = pos + META.len();
        if let Some(value_end) = out[value_start..].find('"') {
            out.replace_range(value_start..value_start + value_end, &escaped);
        }
    }
    out
}

pub fn build_csp(nonce: &str, instance_origins: &[String]) -> String {
    let mut instance: Vec<String> = instance_origins.to_vec();
    instance.extend(LOOPBACK_SOURCES.iter().map(|s| (*s).to_owned()));
    let join = |items: Vec<String>| items.join(" ");
    let with = |base: &[&str], extra: &[&str], include_instance: bool| {
        let mut items: Vec<String> = base.iter().chain(extra).map(|s| (*s).to_owned()).collect();
        if include_instance {
            items.extend(instance.iter().cloned());
        }
        items
    };
    let mut connect = with(&["'self'", "blob:", "data:"], EXTRA_CONNECT_SOURCES, true);
    connect.extend(["ws://localhost:*".to_owned(), "ws://127.0.0.1:*".to_owned()]);
    [
        "default-src 'self'".to_owned(),
        format!(
            "script-src 'self' 'nonce-{nonce}' 'wasm-unsafe-eval' blob: https://challenges.cloudflare.com https://js.hcaptcha.com https://hcaptcha.com"
        ),
        format!("style-src {}", join(with(&["'self'", "'unsafe-inline'"], &["https:"], true))),
        format!("img-src {}", join(with(&["'self'", "blob:", "data:"], &["https:"], true))),
        format!("media-src {}", join(with(&["'self'", "blob:"], EXTRA_MEDIA_SOURCES, true))),
        format!("font-src {}", join(with(&["'self'", "blob:", "data:"], &["https:"], true))),
        format!("connect-src {}", join(connect)),
        format!("frame-src {}", join(with(&["'self'"], EXTRA_FRAME_SOURCES, false))),
        "worker-src 'self' blob:".to_owned(),
        "object-src 'none'".to_owned(),
        "base-uri 'self'".to_owned(),
        "frame-ancestors 'none'".to_owned(),
    ]
    .join("; ")
}

fn safe_join(root: &Path, url_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode_str(url_path).decode_utf8().ok()?;
    let mut path = root.to_path_buf();
    for component in Path::new(decoded.trim_start_matches('/')).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(path)
}

fn content_type_for(path: &Path) -> String {
    match path.extension().and_then(|e| e.to_str()) {
        Some("wasm") => "application/wasm".into(),
        Some("js" | "mjs") => "text/javascript; charset=utf-8".into(),
        Some("html") => "text/html; charset=utf-8".into(),
        Some("css") => "text/css; charset=utf-8".into(),
        Some("json" | "map") => "application/json; charset=utf-8".into(),
        _ => mime_guess::from_path(path).first_or_octet_stream().to_string(),
    }
}

impl LocalAppProtocol {
    pub async fn handle(self: Arc<Self>, request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
        let Ok(url) = Url::parse(&request.uri().to_string()) else {
            return text_response(StatusCode::BAD_REQUEST, "Bad request");
        };
        if url.scheme() != config::LOCAL_APP_SCHEME
            || url.host_str() != Some(config::LOCAL_APP_HOST)
            || url.port().is_some()
        {
            return text_response(StatusCode::NOT_FOUND, "Not found");
        }
        let path = url.path().to_owned();
        if path == "/api" || path.starts_with("/api/") || path == "/proxy" || path.starts_with("/proxy/") {
            if is_document_request(request.headers()) || is_cross_origin(request.headers()) {
                return text_response(StatusCode::NOT_FOUND, "Not found");
            }
            if path.starts_with("/api/") {
                return self.handle_api(&url, request).await;
            }
            if path.starts_with("/proxy/") {
                return self.handle_remote_resource(&url, request).await;
            }
            return text_response(StatusCode::NOT_FOUND, "Not found");
        }
        self.handle_file(&path, request.method())
    }

    fn handle_file(&self, path: &str, method: &Method) -> Response<Cow<'static, [u8]>> {
        if !(method == Method::GET || method == Method::HEAD) {
            return text_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed");
        }
        let Some(root) = &self.renderer_dir else {
            return missing_renderer_page();
        };
        let Some(mut file) = safe_join(root, path) else {
            return text_response(StatusCode::NOT_FOUND, "Not found");
        };
        if file.is_dir() {
            file = file.join("index.html");
        }
        let has_extension = Path::new(path).extension().is_some();
        if !file.is_file() {
            if has_extension {
                return text_response(StatusCode::NOT_FOUND, "Not found");
            }
            // Client-side routes (`/channels/@me`) all load the app shell.
            file = root.join("index.html");
        }
        let Ok(canonical) = file.canonicalize() else {
            return text_response(StatusCode::NOT_FOUND, "Not found");
        };
        if !canonical.starts_with(root) {
            return text_response(StatusCode::NOT_FOUND, "Not found");
        }
        let bytes = match std::fs::read(&canonical) {
            Ok(bytes) => bytes,
            Err(_) => return text_response(StatusCode::NOT_FOUND, "Not found"),
        };
        let is_index = canonical == root.join("index.html");
        let content_type = content_type_for(&canonical);
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, content_type)
            .header("X-Content-Type-Options", "nosniff");
        let body = if is_index {
            let nonce = random_nonce();
            let origins: Vec<String> = self
                .plans
                .known_plans()
                .iter()
                .flat_map(RuntimePlan::trusted_origins)
                .collect();
            builder = builder
                .header("Content-Security-Policy", build_csp(&nonce, &origins))
                .header("Cache-Control", "no-store");
            self.rewrite_index(&String::from_utf8_lossy(&bytes), &nonce).into_bytes()
        } else {
            let name = canonical.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "manifest.json" | "browserconfig.xml") {
                builder = builder.header("Cache-Control", "no-cache");
                String::from_utf8_lossy(&bytes)
                    .replace("{{STATIC_CDN_ENDPOINT}}", "")
                    .into_bytes()
            } else {
                let immutable = path.starts_with("/assets/");
                builder = builder.header(
                    "Cache-Control",
                    if immutable { "public, max-age=31536000, immutable" } else { "no-cache" },
                );
                bytes
            }
        };
        let length = body.len();
        let body = if method == Method::HEAD { Vec::new() } else { body };
        builder
            .header(CONTENT_LENGTH, length)
            .body(Cow::Owned(body))
            .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"))
    }

    fn rewrite_index(&self, html: &str, nonce: &str) -> String {
        let substituted = html
            .replace("{{CSP_NONCE_PLACEHOLDER}}", nonce)
            .replace("{{STATIC_CDN_ENDPOINT}}", "")
            .replace("<link rel=\"preconnect\" href=\"{{MEDIA_ENDPOINT}}\">", "");
        let themed = stamp_theme(&substituted, self.settings.preboot_theme().as_deref());
        let product_name = self
            .plans
            .known_plans()
            .first()
            .and_then(|plan| self.settings.instance_product_name(&plan.instance_key));
        stamp_product_name(&themed, product_name.as_deref())
    }

    async fn forward(
        &self,
        method: Method,
        target: Url,
        headers: HeaderMap,
        body: Vec<u8>,
        upload_id: Option<String>,
        no_store_default: bool,
    ) -> Response<Cow<'static, [u8]>> {
        let body_len = body.len();
        let mut request = self.http.request(method.clone(), target.as_str()).headers(headers);
        if !body.is_empty() || matches!(method, Method::POST | Method::PUT | Method::PATCH) {
            request = request.body(body);
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                log::warn!("Local app proxy request to {} failed: {error}", target.origin().ascii_serialization());
                self.report_upload(upload_id.as_deref(), body_len, true);
                return text_response(StatusCode::BAD_GATEWAY, "Network error during API request");
            }
        };
        self.report_upload(upload_id.as_deref(), body_len, false);
        let status = response.status();
        let mut headers = copy_headers(response.headers(), &[RESPONSE_BLOCKLIST]);
        if no_store_default && !headers.contains_key("cache-control") {
            headers.insert("cache-control", HeaderValue::from_static("no-store"));
        }
        headers.insert(
            "content-security-policy",
            HeaderValue::from_static(PROXY_RESPONSE_DOCUMENT_POLICY),
        );
        headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
        if response.content_length().is_some_and(|len| len as usize > MAX_PROXY_BODY_BYTES) {
            return text_response(StatusCode::BAD_GATEWAY, "The response is too large");
        }
        let bytes = if method == Method::HEAD {
            Vec::new()
        } else {
            match response.bytes().await {
                Ok(bytes) => bytes.to_vec(),
                Err(error) => {
                    log::warn!("Local app proxy response body failed: {error}");
                    return text_response(StatusCode::BAD_GATEWAY, "Network error during API request");
                }
            }
        };
        let mut builder = Response::builder().status(status);
        if let Some(map) = builder.headers_mut() {
            *map = headers;
        }
        builder
            .header(CONTENT_LENGTH, bytes.len())
            .body(Cow::Owned(bytes))
            .unwrap_or_else(|_| text_response(StatusCode::BAD_GATEWAY, "Bad upstream response"))
    }

    fn report_upload(&self, upload_id: Option<&str>, bytes: usize, failed: bool) {
        if let Some(id) = upload_id {
            (self.on_upload_progress)(json!({
                "uploadId": id,
                "loaded": bytes,
                "total": bytes,
                "done": true,
                "failed": failed,
            }));
        }
    }

    fn upload_id(headers: &HeaderMap) -> Option<String> {
        headers
            .get(UPLOAD_ID_HEADER)
            .and_then(|value| value.to_str().ok())
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 128
                    && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .map(str::to_owned)
    }

    async fn handle_api(&self, url: &Url, request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
        let Some((key, prefix)) = parse_runtime_route(url.path(), "api") else {
            return text_response(StatusCode::NOT_FOUND, "Unknown local app API runtime");
        };
        let Some(plan) = self.plans.plan_for_route(&key) else {
            return text_response(StatusCode::NOT_FOUND, "Unknown local app API runtime");
        };
        let api = plan.endpoints.api_transport.as_deref().unwrap_or(&plan.endpoints.api);
        let Ok(mut target) = Url::parse(&format!("{}/", api.trim_end_matches('/'))) else {
            return text_response(StatusCode::SERVICE_UNAVAILABLE, "The instance API is unavailable");
        };
        let suffix = url.path().strip_prefix(&prefix).unwrap_or("").trim_start_matches('/');
        let base_path = target.path().trim_end_matches('/').to_owned();
        target.set_path(&format!("{base_path}/{suffix}"));
        target.set_query(url.query());
        let (parts, body) = request.into_parts();
        let upload_id = Self::upload_id(&parts.headers);
        let mut headers = copy_headers(&parts.headers, &[API_REQUEST_BLOCKLIST]);
        let has_body = matches!(parts.method, Method::POST | Method::PUT | Method::PATCH | Method::DELETE);
        if has_body {
            if let Some(origin) = plan.endpoints.web_app.as_deref().and_then(http_origin) {
                if let Ok(value) = HeaderValue::from_str(&origin) {
                    headers.insert(HeaderName::from_static("origin"), value);
                }
            }
        }
        self.forward(parts.method, target, headers, body, upload_id, true).await
    }

    async fn handle_remote_resource(&self, url: &Url, request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
        let method = request.method().clone();
        if !matches!(method, Method::GET | Method::HEAD | Method::PUT) {
            return Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header("Allow", "GET, HEAD, PUT")
                .body(Cow::Borrowed(&b"Method not allowed"[..]))
                .expect("static response");
        }
        let Some((key, _)) = parse_runtime_route(url.path(), "proxy") else {
            return text_response(StatusCode::NOT_FOUND, "Unknown local app resource runtime");
        };
        let target = url
            .query_pairs()
            .find(|(name, _)| name == "url")
            .and_then(|(_, value)| Url::parse(&value).ok())
            .filter(|target| {
                matches!(target.scheme(), "http" | "https") && target.username().is_empty() && target.password().is_none()
            });
        let Some(target) = target else {
            return text_response(StatusCode::BAD_REQUEST, "Missing remote resource URL");
        };
        let Some(plan) = self.plans.plan_for_route(&key) else {
            return text_response(StatusCode::NOT_FOUND, "Unknown local app resource runtime");
        };
        if !plan.allows_remote_resource(method.as_str(), &target) {
            log::warn!("Blocked a local app remote resource proxy request for {}", plan.instance_key);
            return text_response(StatusCode::FORBIDDEN, "Remote resource is not allowed for the requested instance");
        }
        let (parts, body) = request.into_parts();
        let upload_id = Self::upload_id(&parts.headers);
        let mut headers = copy_headers(&parts.headers, &[API_REQUEST_BLOCKLIST, REMOTE_RESOURCE_EXTRA_BLOCKLIST]);
        if let Some(token) = self.attachments.authorization_for(&method, &target) {
            if let Ok(value) = HeaderValue::from_str(&token) {
                headers.insert(http::header::AUTHORIZATION, value);
            }
        }
        self.forward(method, target, headers, body, upload_id, false).await
    }
}

fn missing_renderer_page() -> Response<Cow<'static, [u8]>> {
    let html = r#"<!doctype html><html><head><meta charset="utf-8"><title>Fluxer</title>
<style>body{font-family:system-ui,sans-serif;background:#1e1f22;color:#dbdee1;display:grid;place-items:center;height:100vh;margin:0}
main{max-width:40rem;padding:2rem}code{background:#2b2d31;padding:.1rem .3rem;border-radius:4px}</style></head>
<body><main><h1>The Fluxer web app is not installed</h1>
<p>This shell loads the web app built by <code>pnpm --filter fluxer_app build:desktop</code>.
Point it at the build with <code>--fluxer-renderer-dir=/path/to/dist</code> or <code>FLUXER_RENDERER_DIR</code>,
or place the build in a <code>renderer</code> folder next to the executable.</p></main></body></html>"#;
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/html; charset=utf-8")
        .body(Cow::Borrowed(html.as_bytes()))
        .expect("static response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_routes() {
        let (key, prefix) =
            parse_runtime_route("/api/https%3A%2F%2Fx.test%2Fapi/v1/users/@me", "api").unwrap();
        assert_eq!(key, "https://x.test/api");
        assert_eq!(prefix, "/api/https%3A%2F%2Fx.test%2Fapi");
        assert!(parse_runtime_route("/api/", "api").is_none());
        assert!(parse_runtime_route("/apix/a", "api").is_none());
    }

    #[test]
    fn safe_paths() {
        let root = Path::new("/srv/app");
        assert_eq!(safe_join(root, "/assets/a.js").unwrap(), Path::new("/srv/app/assets/a.js"));
        assert!(safe_join(root, "/../etc/passwd").is_none());
        assert!(safe_join(root, "/%2e%2e/etc/passwd").is_none());
    }

    #[test]
    fn index_stamping() {
        let html = r#"<html lang="en" class="a"><head><title>Fluxer</title><meta name="apple-mobile-web-app-title" content="Fluxer"></head></html>"#;
        let themed = stamp_theme(html, Some("dark"));
        assert!(themed.contains(r#"class="theme-dark a""#));
        let named = stamp_product_name(&themed, Some("My <Chat>"));
        assert!(named.contains("<title>My &lt;Chat&gt;</title>"));
        assert!(named.contains(r#"content="My &lt;Chat&gt;""#));
        assert!(!stamp_theme("<html>", Some("x y")).contains("theme-"));
    }

    #[test]
    fn attachment_grants() {
        let auth = AttachmentAuthorization::default();
        assert!(auth.set("https://x.test/api", Some("tok")));
        let ok = Url::parse("https://x.test/api/v1/attachments/1/2/a.png").unwrap();
        let other = Url::parse("https://x.test/api/v1/users/@me").unwrap();
        let elsewhere = Url::parse("https://evil.test/api/attachments/1").unwrap();
        assert_eq!(auth.authorization_for(&Method::GET, &ok).as_deref(), Some("tok"));
        assert_eq!(auth.authorization_for(&Method::GET, &other), None);
        assert_eq!(auth.authorization_for(&Method::POST, &ok), None);
        assert_eq!(auth.authorization_for(&Method::GET, &elsewhere), None);
    }

    #[test]
    fn csp_includes_nonce_and_instances() {
        let csp = build_csp("abc", &["https://x.test".to_owned()]);
        assert!(csp.contains("'nonce-abc'"));
        assert!(csp.contains("connect-src 'self' blob: data: https: wss: https://x.test"));
    }
}

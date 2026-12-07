// SPDX-License-Identifier: AGPL-3.0-or-later

//! REST access: instance discovery, sign-in (with the ALTCHA captcha and
//! TOTP), and the channel/message endpoints the UI uses.

use crate::altcha;
use crate::model::Message;
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

pub const API_VERSION: u32 = 1;
pub const DEFAULT_INSTANCE: &str = "web.fluxer.app";
pub const PAGE_SIZE: usize = 50;
const DISCOVERY_PATH: &str = "/.well-known/fluxer";

/// Hosts whose `/api` stands for an official endpoint, and where official
/// traffic is sent (same tables as the desktop shell).
const OFFICIAL_API_ALIASES: [(&str, &str); 4] = [
    ("web.fluxer.app", "https://web.fluxer.app/api"),
    ("fluxer.com", "https://web.fluxer.app/api"),
    ("web.canary.fluxer.app", "https://web.canary.fluxer.app/api"),
    ("canary.fluxer.com", "https://web.canary.fluxer.app/api"),
];
const OFFICIAL_API_TRANSPORTS: [(&str, &str); 2] = [
    ("https://web.fluxer.app/api", "https://fluxer.com/api"),
    ("https://web.canary.fluxer.app/api", "https://canary.fluxer.com/api"),
];

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Instance {
    /// The address the user typed, kept for display and re-discovery.
    pub input: String,
    /// Where REST calls go (`…/api`).
    pub api: String,
    pub gateway: String,
    pub media: Option<String>,
}

impl Instance {
    pub fn route(&self, path: &str) -> String {
        format!("{}/v{API_VERSION}{path}", transport_for(&self.api).trim_end_matches('/'))
    }

    pub fn gateway_url(&self) -> String {
        let Ok(mut url) = Url::parse(&self.gateway) else {
            return self.gateway.clone();
        };
        if url.path().is_empty() {
            url.set_path("/");
        }
        url.query_pairs_mut()
            .append_pair("v", &API_VERSION.to_string())
            .append_pair("encoding", "json")
            .append_pair("compress", "none");
        url.to_string()
    }

    pub fn avatar_url(&self, user_id: &str, hash: &str, size: u32) -> Option<String> {
        let media = self.media.as_deref()?.trim_end_matches('/');
        let hash = hash.strip_prefix("a_").unwrap_or(hash);
        Some(format!("{media}/avatars/{user_id}/{hash}.png?size={size}"))
    }

    pub fn guild_icon_url(&self, guild_id: &str, hash: &str, size: u32) -> Option<String> {
        let media = self.media.as_deref()?.trim_end_matches('/');
        let hash = hash.strip_prefix("a_").unwrap_or(hash);
        Some(format!("{media}/icons/{guild_id}/{hash}.png?size={size}"))
    }
}

/// Where API traffic for `api` is sent. The official web hosts only accept
/// non-GET requests carrying their own browser `Origin`, so desktop clients
/// use the official transport host instead (as the Electron shell does).
fn transport_for(api: &str) -> &str {
    let api = api.trim_end_matches('/');
    OFFICIAL_API_TRANSPORTS
        .iter()
        .find(|(official, _)| *official == api)
        .map(|(_, transport)| *transport)
        .unwrap_or(api)
}

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(format!("FluxerNative/{} (Linux)", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("HTTP client")
}

fn normalize_input(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("Enter an instance address");
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else if trimmed.starts_with("localhost") || trimmed.starts_with("127.0.0.1") {
        format!("http://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };
    let mut url = Url::parse(&with_scheme).map_err(|_| anyhow!("{input} is not a valid address"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("{input} is not a valid address");
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn discovery_candidates(base: &str) -> Vec<String> {
    let Ok(url) = Url::parse(base) else { return Vec::new() };
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    let mut candidates = vec![format!("{origin}{DISCOVERY_PATH}")];
    if !path.is_empty() {
        candidates.push(format!("{origin}{path}{DISCOVERY_PATH}"));
    }
    candidates.push(format!("{origin}/api{DISCOVERY_PATH}"));
    candidates.dedup();
    candidates
}

fn instance_from_document(input: &str, document: &Value) -> Result<Instance> {
    let endpoints = document
        .get("endpoints")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("The instance did not describe its endpoints"))?;
    let text = |name: &str| endpoints.get(name).and_then(Value::as_str).map(str::to_owned);
    let api_client = text("api_client")
        .or_else(|| text("api"))
        .ok_or_else(|| anyhow!("The instance did not advertise an API endpoint"))?;
    let api = transport_for(&api_client).to_owned();
    let gateway = text("gateway").ok_or_else(|| anyhow!("The instance did not advertise a gateway"))?;
    Ok(Instance { input: input.to_owned(), api, gateway, media: text("media") })
}

pub async fn discover(http: &reqwest::Client, input: &str) -> Result<Instance> {
    let mut base = normalize_input(input)?;
    if let Ok(url) = Url::parse(&base) {
        if url.scheme() == "https" && matches!(url.path(), "" | "/" | "/api") {
            if let Some((_, official)) = OFFICIAL_API_ALIASES.iter().find(|(alias, _)| Some(*alias) == url.host_str()) {
                base = (*official).to_owned();
            }
        }
    }
    let mut last_error = anyhow!("No instance answered at {input}");
    for candidate in discovery_candidates(&base) {
        let attempt = async {
            let response = http.get(&candidate).timeout(Duration::from_secs(15)).send().await?;
            if !response.status().is_success() {
                bail!("{candidate} answered HTTP {}", response.status().as_u16());
            }
            let document: Value = response.json().await?;
            instance_from_document(input.trim(), &document)
        };
        match attempt.await {
            Ok(instance) => return Ok(instance),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// A failed API call, with the server's error code when it sent one.
#[derive(Debug)]
pub struct ApiError {
    pub code: Option<String>,
    pub message: String,
    pub body: Value,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

async fn read_json(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let body: Value = if status == reqwest::StatusCode::NO_CONTENT {
        Value::Null
    } else {
        let bytes = response.bytes().await?;
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    if status.is_success() {
        return Ok(body);
    }
    let code = body.get("code").and_then(Value::as_str).map(str::to_owned);
    let mut message = body
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("The server answered HTTP {}", status.as_u16()));
    if let Some(errors) = body.get("errors").and_then(Value::as_array) {
        let details: Vec<&str> =
            errors.iter().filter_map(|e| e.get("message").and_then(Value::as_str)).take(3).collect();
        if !details.is_empty() {
            message = format!("{message}: {}", details.join("; "));
        }
    }
    Err(ApiError { code, message, body }.into())
}

fn captcha_challenge(error: &anyhow::Error) -> Option<Value> {
    let api = error.downcast_ref::<ApiError>()?;
    if !matches!(api.code.as_deref(), Some("CAPTCHA_REQUIRED" | "INVALID_CAPTCHA")) {
        return None;
    }
    api.body.get("altcha_challenge").cloned()
}

#[derive(Clone, Debug)]
pub enum LoginOutcome {
    Signed { token: String, user_id: String },
    NeedsMfa { ticket: String, totp: bool },
}

fn login_outcome(body: &Value) -> Result<LoginOutcome> {
    if body.get("mfa").and_then(Value::as_bool) == Some(true) {
        let ticket = body.get("ticket").and_then(Value::as_str).ok_or_else(|| anyhow!("The MFA ticket is missing"))?;
        return Ok(LoginOutcome::NeedsMfa {
            ticket: ticket.to_owned(),
            totp: body.get("totp").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    let token = body.get("token").and_then(Value::as_str).ok_or_else(|| anyhow!("The sign-in response had no token"))?;
    Ok(LoginOutcome::Signed {
        token: token.to_owned(),
        user_id: body.get("user_id").and_then(Value::as_str).unwrap_or_default().to_owned(),
    })
}

/// Signs in, solving the captcha whenever the server asks for one.
pub async fn login(http: &reqwest::Client, instance: &Instance, login: &str, password: &str) -> Result<LoginOutcome> {
    let body = json!({"login": login.trim(), "password": password});
    let mut captcha: Option<String> = None;
    for _ in 0..4 {
        let mut request = http.post(instance.route("/auth/login")).json(&body);
        if let Some(token) = &captcha {
            request = request.header("X-Captcha-Token", token);
        }
        match read_json(request.send().await?).await {
            Ok(body) => return login_outcome(&body),
            Err(error) => {
                let Some(challenge) = captcha_challenge(&error) else { return Err(error) };
                log::info!("Solving the sign-in captcha");
                captcha = Some(tokio::task::spawn_blocking(move || altcha::solve(&challenge)).await??);
            }
        }
    }
    bail!("The captcha kept being rejected; try again in a moment")
}

pub async fn login_totp(http: &reqwest::Client, instance: &Instance, ticket: &str, code: &str) -> Result<LoginOutcome> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let response = http
        .post(instance.route("/auth/login/mfa/totp"))
        .json(&json!({"ticket": ticket, "code": code}))
        .send()
        .await?;
    login_outcome(&read_json(response).await?)
}

/// An authenticated API client.
#[derive(Clone, Debug)]
pub struct Client {
    pub http: reqwest::Client,
    pub instance: Instance,
    pub token: String,
}

impl Client {
    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http.request(method, self.instance.route(path)).header("Authorization", &self.token)
    }

    pub async fn messages(&self, channel_id: &str, before: Option<&str>) -> Result<Vec<Message>> {
        let mut query = vec![("limit", PAGE_SIZE.to_string())];
        if let Some(before) = before {
            query.push(("before", before.to_owned()));
        }
        let response = self
            .request(reqwest::Method::GET, &format!("/channels/{channel_id}/messages"))
            .query(&query)
            .send()
            .await?;
        Ok(serde_json::from_value(read_json(response).await?)?)
    }

    pub async fn send_message(&self, channel_id: &str, content: &str, nonce: &str) -> Result<Message> {
        let response = self
            .request(reqwest::Method::POST, &format!("/channels/{channel_id}/messages"))
            .json(&json!({"content": content, "nonce": nonce}))
            .send()
            .await?;
        Ok(serde_json::from_value(read_json(response).await?)?)
    }

    pub async fn edit_message(&self, channel_id: &str, message_id: &str, content: &str) -> Result<()> {
        let response = self
            .request(reqwest::Method::PATCH, &format!("/channels/{channel_id}/messages/{message_id}"))
            .json(&json!({"content": content}))
            .send()
            .await?;
        read_json(response).await.map(|_| ())
    }

    pub async fn delete_message(&self, channel_id: &str, message_id: &str) -> Result<()> {
        let response = self
            .request(reqwest::Method::DELETE, &format!("/channels/{channel_id}/messages/{message_id}"))
            .send()
            .await?;
        read_json(response).await.map(|_| ())
    }

    pub async fn typing(&self, channel_id: &str) -> Result<()> {
        let response = self.request(reqwest::Method::POST, &format!("/channels/{channel_id}/typing")).send().await?;
        read_json(response).await.map(|_| ())
    }

    pub async fn logout(&self) -> Result<()> {
        let response = self.request(reqwest::Method::POST, "/auth/logout").send().await?;
        read_json(response).await.map(|_| ())
    }

    /// Downloads a media URL (avatars, icons, attachments) for display.
    pub async fn fetch_bytes(http: reqwest::Client, url: String) -> Result<Vec<u8>> {
        let response = http.get(&url).send().await?.error_for_status()?;
        if response.content_length().is_some_and(|len| len > 20 * 1024 * 1024) {
            bail!("the image is too large to preview");
        }
        Ok(response.bytes().await?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_routes() {
        let instance = instance_from_document(
            "web.fluxer.app",
            &json!({"endpoints": {
                "api_client": "https://web.fluxer.app/api",
                "gateway": "wss://gateway.fluxer.app",
                "media": "https://media.fluxer.app/"
            }}),
        )
        .unwrap();
        assert_eq!(instance.route("/users/@me"), "https://fluxer.com/api/v1/users/@me");
        assert_eq!(instance.gateway_url(), "wss://gateway.fluxer.app/?v=1&encoding=json&compress=none");
        assert_eq!(
            instance.avatar_url("5", "a_abc", 64).unwrap(),
            "https://media.fluxer.app/avatars/5/abc.png?size=64"
        );
    }

    #[test]
    fn saved_official_sessions_use_the_transport() {
        let saved = Instance {
            input: "web.fluxer.app".into(),
            api: "https://web.fluxer.app/api".into(),
            gateway: "wss://gateway.fluxer.com".into(),
            media: None,
        };
        assert_eq!(saved.route("/auth/login"), "https://fluxer.com/api/v1/auth/login");
    }

    #[test]
    fn untrusted_transport_is_ignored() {
        let instance = instance_from_document(
            "x.test",
            &json!({"endpoints": {"api": "https://x.test/api", "api_transport": "https://evil.test/api", "gateway": "wss://x.test/gw"}}),
        )
        .unwrap();
        assert_eq!(instance.api, "https://x.test/api");
    }

    #[test]
    fn outcomes() {
        assert!(matches!(
            login_outcome(&json!({"mfa": true, "ticket": "t", "totp": true})).unwrap(),
            LoginOutcome::NeedsMfa { totp: true, .. }
        ));
        assert!(matches!(
            login_outcome(&json!({"token": "abc", "user_id": "1"})).unwrap(),
            LoginOutcome::Signed { .. }
        ));
    }

    #[test]
    fn candidates() {
        assert_eq!(
            discovery_candidates("https://web.fluxer.app/api"),
            vec!["https://web.fluxer.app/.well-known/fluxer", "https://web.fluxer.app/api/.well-known/fluxer"]
        );
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// `cargo test -p fluxer_native_client -- --ignored` (needs the network).
    #[tokio::test]
    #[ignore]
    async fn official_login_route_accepts_native_requests() {
        // An empty body: the server answers with a captcha challenge (not
        // INVALID_API_ORIGIN); after solving it, with a validation error.
        // No credentials are ever sent.
        let http = http_client();
        let instance = discover(&http, DEFAULT_INSTANCE).await.expect("discovery");
        let first = read_json(http.post(instance.route("/auth/login")).json(&json!({})).send().await.unwrap()).await;
        let error = first.expect_err("an empty login must fail");
        let challenge = captcha_challenge(&error).unwrap_or_else(|| panic!("expected a captcha challenge, got {error}"));
        let token = tokio::task::spawn_blocking(move || crate::altcha::solve(&challenge)).await.unwrap().unwrap();
        let second = read_json(
            http.post(instance.route("/auth/login")).header("X-Captcha-Token", token).json(&json!({})).send().await.unwrap(),
        )
        .await
        .expect_err("an empty login must fail");
        let code = second.downcast_ref::<ApiError>().and_then(|e| e.code.clone());
        println!("after captcha: {code:?} {second}");
        assert!(!matches!(code.as_deref(), Some("CAPTCHA_REQUIRED" | "INVALID_CAPTCHA" | "INVALID_API_ORIGIN")));
    }

    #[tokio::test]
    #[ignore]
    async fn discovers_the_official_instance() {
        let instance = discover(&http_client(), DEFAULT_INSTANCE).await.expect("discovery");
        println!("{instance:?}");
        assert!(instance.api.starts_with("https://"));
        assert!(instance.gateway.starts_with("wss://"));
    }
}

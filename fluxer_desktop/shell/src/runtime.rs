// SPDX-License-Identifier: AGPL-3.0-or-later

//! Instance discovery and the runtime plans that back the local app's
//! `/api/<instance>` and `/proxy/<instance>` routes, plus the small
//! prepare/commit transaction protocol the renderer drives through
//! `window.electron.desktopRuntimeConfig`.

use crate::store::AppStorage;
use anyhow::{Result, anyhow, bail};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

/// The characters JavaScript's `encodeURIComponent` escapes, so local API
/// URLs match the ones the Electron shell produced.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use url::Url;

const DISCOVERY_PATH: &str = "/.well-known/fluxer";
const CONVENTIONAL_API_PATH: &str = "/api";
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);
const DISCOVERY_MAX_BYTES: usize = 4 * 1024 * 1024;
const REMEMBERED_DISCOVERY_PREFIX: &str = "rust_shell.runtime_discovery.v1:";
/// Hosts whose `/api` is an alias of an official client API endpoint
/// (`officialClientApiEndpointForAlias`).
const OFFICIAL_API_ALIASES: [(&str, &str); 4] = [
    ("web.fluxer.app", "https://web.fluxer.app/api"),
    ("fluxer.com", "https://web.fluxer.app/api"),
    ("web.canary.fluxer.app", "https://web.canary.fluxer.app/api"),
    ("canary.fluxer.com", "https://web.canary.fluxer.app/api"),
];
/// Official API endpoints and the transport the shell may send them through.
const OFFICIAL_API_TRANSPORTS: [(&str, &str); 2] = [
    ("https://web.fluxer.app/api", "https://fluxer.com/api"),
    ("https://web.canary.fluxer.app/api", "https://canary.fluxer.com/api"),
];

#[derive(Clone, Debug, Default)]
pub struct Endpoints {
    pub api: String,
    /// Where API traffic is actually sent; only official instances have one.
    pub api_transport: Option<String>,
    pub api_public: Option<String>,
    pub web_app: Option<String>,
    pub media: Option<String>,
    pub static_cdn: Option<String>,
    pub upload_relay: Option<String>,
    pub gateway: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RuntimePlan {
    pub instance_key: String,
    pub document: Value,
    pub endpoints: Endpoints,
}

impl RuntimePlan {
    pub fn from_document(document: Value) -> Result<Self> {
        let endpoints = document
            .get("endpoints")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("the discovery document has no endpoints"))?;
        let text = |name: &str| endpoints.get(name).and_then(Value::as_str).map(str::to_owned);
        let api = text("api_client")
            .or_else(|| text("api"))
            .ok_or_else(|| anyhow!("the discovery document has no endpoints.api_client"))?;
        let instance_key =
            instance_key_for(&api).ok_or_else(|| anyhow!("instance discovery advertised an unusable API endpoint: {api}"))?;
        Ok(Self {
            instance_key,
            endpoints: Endpoints {
                api_transport: text("api_transport").filter(|advertised| {
                    OFFICIAL_API_TRANSPORTS
                        .iter()
                        .any(|(official, transport)| *official == api && transport == advertised)
                }),
                api,
                api_public: text("api_public"),
                web_app: text("webapp"),
                media: text("media"),
                static_cdn: text("static_cdn"),
                upload_relay: text("upload_relay"),
                gateway: text("gateway"),
            },
            document,
        })
    }

    /// What `desktopRuntimeConfig.resolve` hands back to the renderer.
    pub fn projection(&self) -> Value {
        json!({
            "instanceKey": self.instance_key,
            "apiEndpoint": local_runtime_url("api", &self.instance_key),
            "remoteApiEndpoint": self.endpoints.api,
            "document": self.document,
        })
    }

    /// Origins the renderer may reach directly (CSP connect/img/media sources).
    pub fn trusted_origins(&self) -> Vec<String> {
        let e = &self.endpoints;
        let mut origins: Vec<String> = [
            Some(&e.api),
            e.api_public.as_ref(),
            e.media.as_ref(),
            e.upload_relay.as_ref(),
            e.static_cdn.as_ref(),
            e.web_app.as_ref(),
        ]
        .into_iter()
        .flatten()
        .filter_map(|endpoint| http_origin(endpoint))
        .collect();
        if let Some(gateway) = e.gateway.as_ref().and_then(|g| Url::parse(g).ok()) {
            let scheme = match gateway.scheme() {
                "wss" => "https",
                "ws" => "http",
                _ => "",
            };
            if !scheme.is_empty() {
                if let Some(host) = gateway.host_str() {
                    let port = gateway.port().map(|p| format!(":{p}")).unwrap_or_default();
                    origins.push(format!("{scheme}://{host}{port}"));
                }
            }
        }
        origins.sort();
        origins.dedup();
        origins
    }

    pub fn allows_remote_resource(&self, method: &str, target: &Url) -> bool {
        let Some(origin) = http_origin(target.as_str()) else {
            return false;
        };
        let e = &self.endpoints;
        if method.eq_ignore_ascii_case("PUT") {
            return e
                .upload_relay
                .as_deref()
                .and_then(http_origin)
                .is_some_and(|relay| relay == origin)
                && target.path().contains("/relay");
        }
        [Some(&e.api), e.api_public.as_ref(), e.web_app.as_ref(), e.media.as_ref(), e.static_cdn.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|endpoint| http_origin(endpoint))
            .any(|allowed| allowed == origin)
    }
}

pub fn http_origin(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

/// `origin + path` with trailing slashes removed, the key the renderer uses
/// for an instance.
pub fn instance_key_for(api_endpoint: &str) -> Option<String> {
    let url = Url::parse(api_endpoint.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    Some(format!("{}{}", url.origin().ascii_serialization().to_lowercase(), path))
}

pub fn local_runtime_url(base: &str, instance_key: &str) -> String {
    format!(
        "{}/{}/{}",
        crate::config::LOCAL_APP_ORIGIN,
        base,
        utf8_percent_encode(instance_key, URI_COMPONENT)
    )
}

/// Turns user input (`chat.example.com`, `https://x/api`) into an absolute
/// API endpoint, the shape `normalizeInstanceEndpoint` produces.
pub fn normalize_api_input(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("the instance address is empty");
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else if trimmed.starts_with("localhost") || trimmed.starts_with("127.0.0.1") {
        format!("http://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };
    let mut url = Url::parse(&with_scheme).map_err(|_| anyhow!("not an absolute http(s) API endpoint: {input}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("not an absolute http(s) API endpoint: {input}");
    }
    url.set_query(None);
    url.set_fragment(None);
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    let normalized = url.as_str().trim_end_matches('/').to_owned();
    if url.scheme() == "https" && path == CONVENTIONAL_API_PATH {
        if let Some(host) = url.host_str() {
            if let Some((_, official)) = OFFICIAL_API_ALIASES.iter().find(|(alias, _)| *alias == host) {
                return Ok((*official).to_owned());
            }
        }
    }
    Ok(normalized)
}

pub fn discovery_candidates(api_endpoint: &str) -> Vec<String> {
    let Ok(url) = Url::parse(api_endpoint) else {
        return Vec::new();
    };
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    let mut candidates = vec![format!("{origin}{DISCOVERY_PATH}")];
    if !path.is_empty() {
        candidates.push(format!("{origin}{path}{DISCOVERY_PATH}"));
    }
    candidates.push(format!("{origin}{CONVENTIONAL_API_PATH}{DISCOVERY_PATH}"));
    candidates.dedup();
    candidates
}

struct Preparation {
    instance_key: String,
    base_revision: u64,
}

struct TransactionState {
    revision: u64,
    active_instance_key: Option<String>,
    previous_active_instance_key: Option<String>,
    preparations: HashMap<String, Preparation>,
}

pub struct RuntimePlans {
    http: reqwest::Client,
    storage: Arc<AppStorage>,
    plans: Mutex<HashMap<String, RuntimePlan>>,
    resolutions: Mutex<HashMap<String, oneshot::Sender<()>>>,
    transactions: Mutex<TransactionState>,
    initial_input: Option<String>,
}

impl RuntimePlans {
    pub fn new(http: reqwest::Client, storage: Arc<AppStorage>, initial_input: Option<String>) -> Self {
        Self {
            http,
            storage,
            plans: Mutex::new(HashMap::new()),
            resolutions: Mutex::new(HashMap::new()),
            transactions: Mutex::new(TransactionState {
                revision: 0,
                active_instance_key: None,
                previous_active_instance_key: None,
                preparations: HashMap::new(),
            }),
            initial_input,
        }
    }

    pub fn initial_input(&self) -> Option<String> {
        self.initial_input.clone()
    }

    fn remember(&self, plan: &RuntimePlan, endpoints: &[&str]) {
        self.plans
            .lock()
            .expect("plans lock")
            .insert(plan.instance_key.clone(), plan.clone());
        let Ok(serialised) = serde_json::to_string(&plan.document) else {
            return;
        };
        for endpoint in endpoints {
            self.storage
                .set_internal_metadata(&format!("{REMEMBERED_DISCOVERY_PREFIX}{endpoint}"), &serialised);
        }
    }

    fn remembered(&self, api_endpoint: &str) -> Option<RuntimePlan> {
        let raw = self
            .storage
            .internal_metadata(&format!("{REMEMBERED_DISCOVERY_PREFIX}{api_endpoint}"))?;
        let document: Value = serde_json::from_str(&raw).ok()?;
        RuntimePlan::from_document(document).ok()
    }

    /// The plan for a `/api/<key>` or `/proxy/<key>` route. Falls back to the
    /// plan remembered from an earlier launch, so a restored session can
    /// make requests before the renderer resolves its instance again.
    pub fn plan_for_route(&self, instance_key: &str) -> Option<RuntimePlan> {
        if let Some(plan) = self.plans.lock().expect("plans lock").get(instance_key) {
            return Some(plan.clone());
        }
        let api_endpoint = normalize_api_input(instance_key).ok()?;
        let plan = self.remembered(&api_endpoint).filter(|plan| plan.instance_key == instance_key)?;
        self.plans
            .lock()
            .expect("plans lock")
            .insert(plan.instance_key.clone(), plan.clone());
        Some(plan)
    }

    pub fn known_plans(&self) -> Vec<RuntimePlan> {
        self.plans.lock().expect("plans lock").values().cloned().collect()
    }

    async fn fetch_document(&self, url: &str) -> Result<Value> {
        let response = self
            .http
            .get(url)
            .header("Accept", "application/json")
            .timeout(DISCOVERY_TIMEOUT)
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            bail!("HTTP {status}");
        }
        if response.content_length().is_some_and(|len| len as usize > DISCOVERY_MAX_BYTES) {
            bail!("the discovery document is too large");
        }
        let bytes = response.bytes().await?;
        if bytes.len() > DISCOVERY_MAX_BYTES {
            bail!("the discovery document is too large");
        }
        let document: Value = serde_json::from_slice(&bytes).map_err(|_| anyhow!("not a JSON document"))?;
        if !document.get("endpoints").is_some_and(Value::is_object) {
            bail!("not an instance discovery document");
        }
        Ok(document)
    }

    async fn resolve_at(&self, api_endpoint: &str) -> Result<RuntimePlan> {
        let mut attempts = Vec::new();
        for candidate in discovery_candidates(api_endpoint) {
            match self.fetch_document(&candidate).await {
                Ok(document) => match RuntimePlan::from_document(document) {
                    Ok(plan) => return Ok(plan),
                    Err(error) => attempts.push(format!("{candidate} ({error})")),
                },
                Err(error) => attempts.push(format!("{candidate} ({error})")),
            }
        }
        let error = anyhow!(
            "No usable instance discovery document was served for {api_endpoint}: {}",
            attempts.join("; ")
        );
        Err(error)
    }

    async fn resolve_from_network(&self, api_endpoint: &str) -> Result<RuntimePlan> {
        let plan = self.resolve_at(api_endpoint).await?;
        // The discovery document names its own API; if the input pointed at
        // another origin (a web app host, say) follow the declared one.
        let declared = normalize_api_input(&plan.endpoints.api).ok();
        if let Some(declared) = declared.filter(|declared| http_origin(declared) != http_origin(api_endpoint)) {
            log::info!("Instance discovery at {api_endpoint} declared {declared}, resolving that instance");
            let followed = self.resolve_at(&declared).await?;
            self.remember(&followed, &[api_endpoint, &declared]);
            return Ok(followed);
        }
        self.remember(&plan, &[api_endpoint]);
        Ok(plan)
    }

    pub async fn resolve(self: &Arc<Self>, input: &str, request_id: Option<String>) -> Result<Value> {
        let api_endpoint = normalize_api_input(input)?;
        if let Some(remembered) = self.remembered(&api_endpoint) {
            self.plans
                .lock()
                .expect("plans lock")
                .insert(remembered.instance_key.clone(), remembered.clone());
            let this = Arc::clone(self);
            let endpoint = api_endpoint.clone();
            tokio::spawn(async move {
                if let Err(error) = this.resolve_from_network(&endpoint).await {
                    log::warn!("Background instance discovery refresh failed for {endpoint}: {error}");
                }
            });
            return Ok(remembered.projection());
        }
        let (cancel_tx, cancel_rx) = oneshot::channel();
        if let Some(id) = &request_id {
            self.resolutions.lock().expect("resolutions lock").insert(id.clone(), cancel_tx);
        }
        let result = tokio::select! {
            result = self.resolve_from_network(&api_endpoint) => result,
            _ = cancel_rx => Err(anyhow!("The instance resolution was cancelled")),
        };
        if let Some(id) = &request_id {
            self.resolutions.lock().expect("resolutions lock").remove(id);
        }
        result.map(|plan| plan.projection())
    }

    pub fn cancel(&self, request_id: &str) {
        if let Some(sender) = self.resolutions.lock().expect("resolutions lock").remove(request_id) {
            let _ = sender.send(());
        }
    }

    pub fn prepare(&self, preparation_id: &str, instance_key: &str) -> Result<Value> {
        let plan = self
            .plan_for_route(instance_key)
            .ok_or_else(|| anyhow!("The instance {instance_key} has not been resolved"))?;
        let mut state = self.transactions.lock().expect("transactions lock");
        let base_revision = state.revision;
        let base_active = state.active_instance_key.clone();
        state.preparations.insert(
            preparation_id.to_owned(),
            Preparation {
                instance_key: instance_key.to_owned(),
                base_revision,
            },
        );
        let mut projection = plan.projection();
        projection["preparationId"] = json!(preparation_id);
        projection["baseRevision"] = json!(base_revision);
        projection["baseActiveInstanceKey"] = json!(base_active);
        Ok(projection)
    }

    pub fn commit(&self, preparation_id: &str, instance_key: &str, base_revision: u64) -> Result<Value> {
        let mut state = self.transactions.lock().expect("transactions lock");
        let preparation = state
            .preparations
            .get(preparation_id)
            .ok_or_else(|| anyhow!("Unknown runtime preparation {preparation_id}"))?;
        if preparation.instance_key != instance_key || preparation.base_revision != base_revision {
            bail!("The runtime preparation does not match the commit request");
        }
        if state.revision != base_revision {
            bail!("The runtime configuration changed since it was prepared");
        }
        state.revision += 1;
        state.previous_active_instance_key = state.active_instance_key.take();
        state.active_instance_key = Some(instance_key.to_owned());
        Ok(json!({
            "preparationId": preparation_id,
            "instanceKey": instance_key,
            "baseRevision": base_revision,
            "revision": state.revision,
        }))
    }

    pub fn abort(&self, preparation_id: &str) -> Value {
        let mut state = self.transactions.lock().expect("transactions lock");
        let disposition = if state.preparations.remove(preparation_id).is_some() {
            "aborted"
        } else {
            "absent"
        };
        json!({
            "disposition": disposition,
            "revision": state.revision,
            "activeInstanceKey": state.active_instance_key,
        })
    }

    pub fn finalize(&self, request: &Value) -> Value {
        let mut state = self.transactions.lock().expect("transactions lock");
        if let Some(id) = request.get("preparationId").and_then(Value::as_str) {
            state.preparations.remove(id);
        }
        request.clone()
    }

    pub fn rollback(&self, request: &Value) -> Value {
        let mut state = self.transactions.lock().expect("transactions lock");
        let committed = request.get("committedRevision").and_then(Value::as_u64);
        if committed == Some(state.revision) {
            state.revision += 1;
            state.active_instance_key = state.previous_active_instance_key.take();
        }
        if let Some(id) = request.get("preparationId").and_then(Value::as_str) {
            state.preparations.remove(id);
        }
        json!({"revision": state.revision, "activeInstanceKey": state.active_instance_key})
    }

    pub fn deactivate(&self, renderer_active_instance_key: &str) -> Value {
        let mut state = self.transactions.lock().expect("transactions lock");
        if state.active_instance_key.as_deref() == Some(renderer_active_instance_key) {
            state.revision += 1;
            state.previous_active_instance_key = state.active_instance_key.take();
        }
        json!({"revision": state.revision, "deactivatedInstanceKey": renderer_active_instance_key})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_keys() {
        assert_eq!(
            instance_key_for("https://API.example.com/api/").as_deref(),
            Some("https://api.example.com/api")
        );
        assert_eq!(instance_key_for("ftp://x").as_deref(), None);
        assert_eq!(instance_key_for("https://x.test/?a=1").as_deref(), None);
    }

    #[test]
    fn normalizes_input() {
        assert_eq!(normalize_api_input("chat.example.com").unwrap(), "https://chat.example.com");
        assert_eq!(normalize_api_input("https://x.test/api/").unwrap(), "https://x.test/api");
        assert_eq!(normalize_api_input("localhost:8088").unwrap(), "http://localhost:8088");
        assert!(normalize_api_input("ftp://x").is_err());
    }

    #[test]
    fn candidates() {
        assert_eq!(
            discovery_candidates("https://x.test/api"),
            vec![
                "https://x.test/.well-known/fluxer".to_owned(),
                "https://x.test/api/.well-known/fluxer".to_owned(),
            ]
        );
    }

    #[test]
    fn plan_from_document() {
        let plan = RuntimePlan::from_document(json!({
            "endpoints": {
                "api": "https://x.test/api",
                "api_client": "https://x.test/api/v1",
                "media": "https://media.x.test",
                "upload_relay": "https://up.x.test/v1/relay",
                "gateway": "wss://gw.x.test",
            }
        }))
        .unwrap();
        assert_eq!(plan.instance_key, "https://x.test/api/v1");
        assert_eq!(
            plan.projection()["apiEndpoint"],
            "fluxer-app://app/api/https%3A%2F%2Fx.test%2Fapi%2Fv1"
        );
        assert!(plan.trusted_origins().contains(&"https://gw.x.test".to_owned()));
        let media = Url::parse("https://media.x.test/a.png").unwrap();
        assert!(plan.allows_remote_resource("GET", &media));
        let evil = Url::parse("https://evil.test/a.png").unwrap();
        assert!(!plan.allows_remote_resource("GET", &evil));
        let relay = Url::parse("https://up.x.test/v1/relay/abc").unwrap();
        assert!(plan.allows_remote_resource("PUT", &relay));
    }
}

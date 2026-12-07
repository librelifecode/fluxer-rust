// SPDX-License-Identifier: AGPL-3.0-or-later

//! Host side of the desktop bridge: every `invoke` and `send` channel the
//! renderer uses, routed to the services that implement it.

use crate::app::{Host, WindowCommand};
use crate::config;
use crate::platform;
use anyhow::{Result, anyhow, bail};
use base64::Engine;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const HANDOFF_TIMEOUT: Duration = Duration::from_secs(15);
const THEME_FILE_MAX_BYTES: u64 = 8 * 1024 * 1024;
const VOICE_BACKGROUND_MAX_BYTES: usize = 64 * 1024 * 1024;

fn arg(args: &[Value], index: usize) -> &Value {
    args.get(index).unwrap_or(&Value::Null)
}

fn arg_str(args: &[Value], index: usize) -> Result<&str> {
    arg(args, index)
        .as_str()
        .ok_or_else(|| anyhow!("argument {index} must be a string"))
}

fn global_shortcuts_status() -> Value {
    json!({
        "backend": "none",
        "platform": "linux",
        "linux": {
            "session": if platform::is_wayland() { "wayland" } else { "x11" },
            "sandbox": if platform::flatpak_app_id().is_some() { "flatpak" } else { "none" },
            "desktop": "other",
            "portal": Value::Null,
            "directInput": {"available": false, "enabled": false, "locked": true},
        },
        "hooksActive": false,
        "hookError": Value::Null,
        "supportsMouseButtons": false,
        "supportsModifierOnly": false,
    })
}

fn mime_for_theme_file(path: &Path) -> String {
    mime_guess::from_path(path).first_or_octet_stream().to_string()
}

fn data_url(path: &Path, bytes: &[u8]) -> String {
    format!(
        "data:{};base64,{}",
        mime_for_theme_file(path),
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

fn handoff_code(value: &Value) -> Result<String> {
    let code = value.as_str().ok_or_else(|| anyhow!("the handoff code must be a string"))?;
    if code.is_empty() || code.len() > 64 || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("the handoff code is malformed");
    }
    Ok(code.to_owned())
}

pub async fn invoke(host: Arc<Host>, channel: &str, args: Vec<Value>) -> Result<Value> {
    let storage = &host.storage;
    match channel {
        // App store ------------------------------------------------------------
        "desktop-accounts:get-all" => storage.all_accounts(),
        "desktop-accounts:get" => storage.account(arg(&args, 0)),
        "desktop-accounts:upsert" => storage.upsert_account(arg(&args, 0)),
        "desktop-accounts:compare-and-swap" => storage.compare_and_swap_account(arg(&args, 0)),
        "desktop-accounts:delete" => storage.delete_account(arg(&args, 0)),
        "desktop-accounts:import" => storage.import_accounts(arg(&args, 0)),
        "desktop-accounts:prune" => storage.prune_accounts(arg(&args, 0)),
        "desktop-storage:get-status" => Ok(storage.status()),
        "desktop-storage:load" => storage.load_entries(arg(&args, 0)),
        "desktop-storage:get" => storage.get_entry(arg(&args, 0), arg(&args, 1)),
        "desktop-storage:set" => storage.set_entry(arg(&args, 0), arg(&args, 1), arg(&args, 2)),
        "desktop-storage:delete" => storage.delete_entry(arg(&args, 0), arg(&args, 1)),
        "desktop-storage:clear-all-for-scope" => storage.clear_scope(arg(&args, 0)),
        "desktop-storage:clear-all-except" => storage.clear_all_except(arg(&args, 0)),
        "desktop-storage:set-many" => storage.set_many(arg(&args, 0)),
        "desktop-storage:import" => storage.import_entries(arg(&args, 0)),
        "desktop-storage:get-marker" => storage.get_marker(arg(&args, 0)),
        "desktop-storage:set-marker" => storage.set_marker(arg(&args, 0), arg(&args, 1)),
        "desktop-known-instances:get-all" => storage.all_known_instances(),
        "desktop-known-instances:upsert" => storage.upsert_known_instance(arg(&args, 0)),
        "desktop-known-instances:delete" => storage.delete_known_instance(arg(&args, 0)),

        // Runtime configuration -------------------------------------------------
        "desktop-runtime-config:initial-input" => Ok(json!(host.plans.initial_input())),
        "desktop-runtime-config:resolve" => {
            let request = arg(&args, 0);
            let input = request.get("input").and_then(Value::as_str).ok_or_else(|| anyhow!("missing input"))?;
            let request_id = request.get("requestId").and_then(Value::as_str).map(str::to_owned);
            host.plans.resolve(input, request_id).await
        }
        "desktop-runtime-config:cancel-resolution" => {
            if let Some(id) = arg(&args, 0).get("requestId").and_then(Value::as_str) {
                host.plans.cancel(id);
            }
            Ok(Value::Null)
        }
        "desktop-runtime-config:prepare" => {
            let request = arg(&args, 0);
            let preparation_id = request.get("preparationId").and_then(Value::as_str).unwrap_or_default();
            let instance_key = request.get("instanceKey").and_then(Value::as_str).unwrap_or_default();
            host.plans.prepare(preparation_id, instance_key)
        }
        "desktop-runtime-config:commit" => {
            let request = arg(&args, 0);
            host.plans.commit(
                request.get("preparationId").and_then(Value::as_str).unwrap_or_default(),
                request.get("instanceKey").and_then(Value::as_str).unwrap_or_default(),
                request.get("baseRevision").and_then(Value::as_u64).unwrap_or(u64::MAX),
            )
        }
        "desktop-runtime-config:abort" => Ok(host
            .plans
            .abort(arg(&args, 0).get("preparationId").and_then(Value::as_str).unwrap_or_default())),
        "desktop-runtime-config:finalize" => Ok(host.plans.finalize(arg(&args, 0))),
        "desktop-runtime-config:rollback" => Ok(host.plans.rollback(arg(&args, 0))),
        "desktop-runtime-config:deactivate" => Ok(host.plans.deactivate(
            arg(&args, 0)
                .get("rendererActiveInstanceKey")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )),
        "desktop-api-attachment-authorization:set" => {
            let request = arg(&args, 0);
            let endpoint = request.get("apiEndpoint").and_then(Value::as_str).unwrap_or_default();
            let token = request.get("token").and_then(Value::as_str);
            Ok(Value::Bool(host.attachments.set(endpoint, token)))
        }
        "desktop-handoff:initiate" => handoff_initiate(&host, arg(&args, 0)).await,
        "desktop-handoff:status" => handoff_status(&host, arg(&args, 0)).await,
        "desktop-other-platform-template:fetch" => {
            Err(anyhow!("Importing templates is not available in this desktop shell"))
        }

        // System information ---------------------------------------------------
        "get-desktop-info" => Ok(json!({
            "version": config::build_version(),
            "channel": host.channel.as_str(),
            "arch": std::env::consts::ARCH,
            "hardwareArch": std::env::consts::ARCH,
            "runningUnderRosetta": false,
            "os": "linux",
            "osVersion": platform::os_release(),
            "electronVersion": "",
            "chromeVersion": "",
            "nodeVersion": "",
            "shell": "rust-webkitgtk",
            "webkitVersion": host.webkit_version,
            "waylandSession": platform::is_wayland(),
            "portable": host.portable,
            "flatpak": platform::flatpak_app_id().is_some(),
            "flatpakAppId": platform::flatpak_app_id(),
            "chromiumRuntime": {"enableFeatures": [], "disableFeatures": [], "switches": []},
        })),
        "get-gpu-info" => Ok(platform::gpu_info()),
        "get-app-metrics" => Ok(platform::app_metrics()),
        "system-idle-time-ms" => Ok(json!(platform::system_idle_time_ms().await)),
        "system-locale-get" => Ok(json!(platform::system_locale())),
        "linux-appearance-get" => Ok(host.appearance.snapshot()),
        "global-shortcuts:get-status" => Ok(global_shortcuts_status()),

        // Settings ---------------------------------------------------------------
        "desktop-window-behavior-get" => Ok(serde_json::to_value(host.settings.window_behavior())?),
        "desktop-window-behavior-set" => {
            let patch = arg(&args, 0).as_object().cloned().unwrap_or_default();
            let updated = host.settings.update_window_behavior(&patch);
            host.command(WindowCommand::ApplyBehavior);
            Ok(serde_json::to_value(updated)?)
        }
        "desktop-window-behavior-pending-restart" => Ok(json!(host.settings.window_behavior_pending_restart())),
        "desktop-app-relaunch" => {
            host.command(WindowCommand::Relaunch);
            Ok(Value::Null)
        }
        "desktop-troubleshooting-get" => Ok(serde_json::to_value(host.settings.troubleshooting())?),
        "desktop-troubleshooting-set-disable-hardware-acceleration" => {
            let options = arg(&args, 0);
            let disable = options.get("disable").and_then(Value::as_bool).unwrap_or(false);
            let updated = host.settings.set_troubleshooting("disableHardwareAcceleration", disable);
            if options.get("restart").and_then(Value::as_bool) == Some(true) {
                host.command(WindowCommand::Relaunch);
            }
            Ok(serde_json::to_value(updated)?)
        }
        "desktop-troubleshooting-set-disable-module-updates" => {
            let disable = arg(&args, 0).get("disable").and_then(Value::as_bool).unwrap_or(false);
            Ok(serde_json::to_value(host.settings.set_troubleshooting("disableModuleUpdates", disable))?)
        }
        "updater-check" => {
            let context = arg(&args, 0).as_str().unwrap_or("user").to_owned();
            host.emit("updater-event", vec![json!({"type": "checking", "context": context})]);
            host.emit("updater-event", vec![json!({"type": "not-available", "context": context})]);
            Ok(Value::Null)
        }

        // Window ------------------------------------------------------------------
        "window-is-maximized" => Ok(json!(host.flags.maximized())),
        "window-is-shown" => Ok(json!(host.flags.visible())),

        // Shell ---------------------------------------------------------------------
        "open-external" => {
            platform::open_external(arg_str(&args, 0)?)?;
            Ok(Value::Null)
        }
        "clipboard-write-text" => {
            let text = arg_str(&args, 0)?.to_owned();
            tokio::task::spawn_blocking(move || -> Result<()> {
                arboard::Clipboard::new()?.set_text(text)?;
                Ok(())
            })
            .await??;
            Ok(Value::Null)
        }
        "clipboard-read-text" => {
            let text = tokio::task::spawn_blocking(|| -> Result<String> {
                Ok(arboard::Clipboard::new()?.get_text().unwrap_or_default())
            })
            .await??;
            Ok(json!(text))
        }
        "clipboard-write-file" => Ok(host.downloads.clipboard_write_file(arg(&args, 0), &host.cache_dir).await),
        "get-initial-deep-link" => Ok(json!(host.take_initial_deep_link())),
        "autostart-enable" => {
            platform::autostart_set(host.channel, true)?;
            Ok(Value::Null)
        }
        "autostart-disable" => {
            platform::autostart_set(host.channel, false)?;
            Ok(Value::Null)
        }
        "autostart-is-enabled" => Ok(json!(platform::autostart_is_enabled(host.channel))),
        "autostart-is-initialized" => Ok(json!(host.settings.flag("autostart_initialized"))),
        "autostart-mark-initialized" => {
            host.settings.set_flag("autostart_initialized", true);
            Ok(Value::Null)
        }
        "download-file" => {
            let request = arg(&args, 0);
            let url = request.get("url").and_then(Value::as_str).unwrap_or_default();
            let default_path = request.get("defaultPath").and_then(Value::as_str).unwrap_or("download");
            let sha256 = request.get("sha256").and_then(Value::as_str);
            Ok(host.downloads.download_file(url, default_path, sha256).await)
        }
        "downloads-list" => Ok(host.downloads.list()),
        "show-notification" => host.notifications.show(arg(&args, 0)).await,
        "notification-sound-allowed" => Ok(json!(true)),

        // Spellcheck --------------------------------------------------------------
        "spellcheck-set-state" => {
            let state = host.update_spellcheck(arg(&args, 0));
            Ok(state)
        }
        "spellcheck-get-available-languages" => Ok(json!(available_spellcheck_languages())),

        // Themes --------------------------------------------------------------------
        "theme-local-files-pick" => pick_theme_files(&host).await,
        "theme-local-files-read" => read_theme_files(&host, arg(&args, 0)).await,
        "theme-local-files-clear" => {
            host.settings.set_string_list("theme_allowed_local_files", &[]);
            Ok(Value::Null)
        }
        "theme-directory-import" | "theme-linked-files-pick" => pick_css_files(&host, channel == "theme-linked-files-pick").await,
        "theme-linked-files-watch" | "theme-folders-watch" => Ok(Value::Null),
        "theme-folder-import" => Ok(Value::Null),
        "theme-folder-remove" => Ok(Value::Null),

        // Voice background media cache ----------------------------------------------
        "voice-background-media-cache:write" => voice_background_write(&host, arg(&args, 0)).await,
        "voice-background-media-cache:read" => voice_background_read(&host, arg(&args, 0)).await,
        "voice-background-media-cache:delete" => {
            if let Some(path) = voice_background_path(&host, arg(&args, 0)) {
                for entry in glob_media(&path) {
                    let _ = tokio::fs::remove_file(&entry).await;
                    let _ = tokio::fs::remove_file(entry.with_extension(format!(
                        "{}.mime",
                        entry.extension().and_then(|e| e.to_str()).unwrap_or("")
                    )))
                    .await;
                }
            }
            Ok(Value::Null)
        }

        other => {
            log::debug!("Unhandled desktop bridge invoke: {other}");
            Err(anyhow!("The desktop shell does not handle {other}"))
        }
    }
}

pub fn send(host: &Arc<Host>, channel: &str, args: Vec<Value>) {
    match channel {
        "window-minimize" => host.command(WindowCommand::Minimize),
        "window-maximize" => host.command(WindowCommand::ToggleMaximize),
        "window-close" => host.command(WindowCommand::Close),
        "window-drag" => host.command(WindowCommand::Drag),
        "window-flash" => host.command(WindowCommand::Flash(arg(&args, 0).as_bool().unwrap_or(false))),
        "window-stop-flash" => host.command(WindowCommand::StopFlash),
        "set-zoom-factor" => {
            if let Some(factor) = arg(&args, 0).as_f64().filter(|f| f.is_finite() && *f >= 0.25 && *f <= 5.0) {
                host.command(WindowCommand::Zoom(factor));
            }
        }
        "desktop-window:first-content-painted" => host.command(WindowCommand::FirstContentPainted),
        "desktop-last-route:report" => {
            if let Some(route) = arg(&args, 0).as_str() {
                config::record_last_route(&host.user_data, route);
            }
        }
        "desktop-preboot-theme:report" => {
            if let Some(theme) = arg(&args, 0).as_str() {
                host.settings.set_preboot_theme(theme);
            }
        }
        "desktop-instance-product-name:report" => {
            let report = arg(&args, 0);
            if let (Some(key), Some(name)) = (
                report.get("instanceKey").and_then(Value::as_str),
                report.get("productName").and_then(Value::as_str),
            ) {
                host.settings.set_instance_product_name(key, name);
            }
        }
        "set-badge-count" | "set-unread-badge" => {
            let count = arg(&args, 0).as_f64().unwrap_or(0.0).max(0.0) as u32;
            host.set_badge(channel == "set-unread-badge", count);
        }
        "tray-runtime-state-update" => {
            if let Some(state) = arg(&args, 0).as_object() {
                host.command(WindowCommand::TrayState(state.clone()));
            }
        }
        "native-locale-set" => {
            if let Some(strings) = arg(&args, 0).get("strings").and_then(Value::as_object) {
                host.command(WindowCommand::Locale(strings.clone()));
            }
        }
        "close-notification" => {
            if let Some(id) = arg(&args, 0).as_str() {
                let notifications = Arc::clone(&host.notifications);
                let id = id.to_owned();
                host.runtime.spawn(async move { notifications.close(&id).await });
            }
        }
        "close-notifications" => {
            let ids: Vec<String> = arg(&args, 0)
                .as_array()
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            let notifications = Arc::clone(&host.notifications);
            host.runtime.spawn(async move {
                for id in ids {
                    notifications.close(&id).await;
                }
            });
        }
        "download-cancel" => host.downloads.cancel(arg(&args, 0).as_str().unwrap_or_default()),
        "download-open" => host.downloads.open(arg(&args, 0).as_str().unwrap_or_default()),
        "download-reveal" => host.downloads.reveal(arg(&args, 0).as_str().unwrap_or_default()),
        "download-dismiss" => host.downloads.dismiss(arg(&args, 0).as_str().unwrap_or_default()),
        "downloads-clear" => host.downloads.clear(),
        "direct-messages-availability-set" | "taskbar-progress-set" | "streaming-priority-acquire"
        | "streaming-priority-release" | "spellcheck:update-autodetect-text" => {}
        other => log::debug!("Unhandled desktop bridge send: {other}"),
    }
}

// Spellcheck -------------------------------------------------------------------

fn available_spellcheck_languages() -> Vec<String> {
    let mut languages = Vec::new();
    for dir in ["/usr/share/hunspell", "/usr/share/myspell", "/usr/share/myspell/dicts"] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(stem) = name.strip_suffix(".dic") {
                    let tag = stem.replace('_', "-");
                    if !languages.contains(&tag) {
                        languages.push(tag);
                    }
                }
            }
        }
    }
    languages.sort();
    languages
}

// Browser sign-in handoff ---------------------------------------------------------

async fn handoff_request(
    host: &Host,
    instance: &Value,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<(u16, Option<Map<String, Value>>)> {
    let api = instance.get("apiEndpoint").and_then(Value::as_str).ok_or_else(|| anyhow!("missing apiEndpoint"))?;
    let version = instance.get("apiVersion").and_then(Value::as_u64).unwrap_or(1);
    let url = url::Url::parse(&format!("{}/v{version}{path}", api.trim_end_matches('/')))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("the handoff API endpoint is not http(s)");
    }
    let mut request = host
        .http
        .request(method.clone(), url)
        .header("Accept", "application/json")
        .timeout(HANDOFF_TIMEOUT);
    if method == reqwest::Method::POST {
        if let Some(origin) = instance
            .get("webAppEndpoint")
            .and_then(Value::as_str)
            .and_then(crate::runtime::http_origin)
        {
            request = request.header("Origin", origin);
        }
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await?;
    let payload = if bytes.len() > 64 * 1024 {
        None
    } else {
        serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| v.as_object().cloned())
    };
    Ok((status, payload))
}

async fn handoff_initiate(host: &Arc<Host>, instance: &Value) -> Result<Value> {
    for field in ["apiEndpoint", "webAppEndpoint"] {
        if !instance.get(field).is_some_and(Value::is_string) {
            bail!("the handoff instance is missing {field}");
        }
    }
    let (status, payload) = handoff_request(host, instance, reqwest::Method::POST, "/auth/handoff/initiate", Some(json!({}))).await?;
    if status != 200 && status != 201 {
        bail!("The sign-in handoff could not start (HTTP {status})");
    }
    let payload = payload.ok_or_else(|| anyhow!("The sign-in handoff response was malformed"))?;
    let code = handoff_code(payload.get("code").unwrap_or(&Value::Null))?;
    let expires_at = payload
        .get("expires_at")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("The sign-in handoff response was malformed"))?
        .to_owned();
    let poll_secret = payload
        .get("poll_secret")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= 256 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .map(str::to_owned);
    host.handoffs.lock().expect("handoff lock").insert(code.clone(), (instance.clone(), poll_secret));
    Ok(json!({"instance": instance, "code": code, "expiresAt": expires_at, "returnMethod": "code"}))
}

async fn handoff_status(host: &Arc<Host>, code: &Value) -> Result<Value> {
    let code = handoff_code(code)?;
    let (instance, poll_secret) = host
        .handoffs
        .lock()
        .expect("handoff lock")
        .get(&code)
        .cloned()
        .ok_or_else(|| anyhow!("No sign-in handoff is active for this code"))?;
    let path = format!("/auth/handoff/{}/status", percent_encoding::utf8_percent_encode(&code, percent_encoding::NON_ALPHANUMERIC));
    let mut result = None;
    if let Some(secret) = &poll_secret {
        let attempt = handoff_request(host, &instance, reqwest::Method::POST, &path, Some(json!({"poll_secret": secret}))).await?;
        if attempt.0 != 404 && attempt.0 != 405 {
            result = Some(attempt);
        }
    }
    let (status, payload) = match result {
        Some(result) => result,
        None => handoff_request(host, &instance, reqwest::Method::GET, &path, None).await?,
    };
    if status != 200 {
        bail!("The sign-in handoff status request failed (HTTP {status})");
    }
    let payload = payload.ok_or_else(|| anyhow!("The sign-in handoff response was malformed"))?;
    let state = payload.get("status").and_then(Value::as_str).unwrap_or("pending");
    let value = match state {
        "expired" | "denied" => json!({"status": state}),
        "completed" => {
            let token = payload.get("token").and_then(Value::as_str);
            let user_id = payload.get("user_id").and_then(Value::as_str);
            let (Some(token), Some(user_id)) = (token, user_id) else {
                bail!("The sign-in handoff response was malformed");
            };
            let user = payload.get("user").filter(|u| u.is_object()).map(|user| {
                json!({
                    "username": user.get("username"),
                    "discriminator": user.get("discriminator"),
                    "global_name": user.get("global_name"),
                    "avatar": user.get("avatar"),
                })
            });
            json!({"status": "completed", "token": token, "userId": user_id, "user": user})
        }
        _ => json!({"status": "pending"}),
    };
    if state != "pending" {
        host.handoffs.lock().expect("handoff lock").remove(&code);
    }
    Ok(value)
}

// Theme files ---------------------------------------------------------------------

async fn pick_theme_files(host: &Arc<Host>) -> Result<Value> {
    let Some(files) = rfd::AsyncFileDialog::new()
        .add_filter("Images and fonts", &["png", "jpg", "jpeg", "gif", "webp", "svg", "woff", "woff2", "ttf", "otf"])
        .pick_files()
        .await
    else {
        return Ok(json!([]));
    };
    let mut allowed = host.settings.string_list("theme_allowed_local_files");
    let mut references = Vec::new();
    for file in files {
        let path = file.path().to_path_buf();
        let Ok(metadata) = std::fs::metadata(&path) else { continue };
        if !metadata.is_file() || metadata.len() > THEME_FILE_MAX_BYTES {
            continue;
        }
        let path_string = path.to_string_lossy().into_owned();
        if !allowed.contains(&path_string) {
            allowed.push(path_string.clone());
        }
        references.push(json!({
            "id": hex::encode(<sha2::Sha256 as sha2::Digest>::digest(path_string.as_bytes()))[..16].to_owned(),
            "name": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            "path": path_string,
            "mimeType": mime_for_theme_file(&path),
            "size": metadata.len(),
        }));
    }
    host.settings.set_string_list("theme_allowed_local_files", &allowed);
    Ok(Value::Array(references))
}

async fn read_theme_files(host: &Arc<Host>, paths: &Value) -> Result<Value> {
    let allowed = host.settings.string_list("theme_allowed_local_files");
    let mut results = Vec::new();
    for path in paths.as_array().cloned().unwrap_or_default() {
        let Some(path) = path.as_str() else { continue };
        if !allowed.iter().any(|a| a == path) {
            results.push(json!({"path": path, "error": "not_allowed"}));
            continue;
        }
        let file = PathBuf::from(path);
        match tokio::fs::metadata(&file).await {
            Ok(meta) if meta.len() <= THEME_FILE_MAX_BYTES => match tokio::fs::read(&file).await {
                Ok(bytes) => results.push(json!({"path": path, "dataUrl": data_url(&file, &bytes)})),
                Err(_) => results.push(json!({"path": path, "error": "read_failed"})),
            },
            Ok(_) => results.push(json!({"path": path, "error": "too_large"})),
            Err(_) => results.push(json!({"path": path, "error": "missing"})),
        }
    }
    Ok(Value::Array(results))
}

async fn pick_css_files(_host: &Arc<Host>, multiple: bool) -> Result<Value> {
    let dialog = rfd::AsyncFileDialog::new().add_filter("CSS", &["css"]);
    let files = if multiple {
        dialog.pick_files().await.unwrap_or_default()
    } else {
        dialog.pick_file().await.into_iter().collect()
    };
    let mut results = Vec::new();
    for file in files {
        let path = file.path().to_path_buf();
        let Ok(css) = tokio::fs::read_to_string(&path).await else { continue };
        if css.len() as u64 > THEME_FILE_MAX_BYTES {
            continue;
        }
        results.push(json!({
            "fileName": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            "path": path.to_string_lossy(),
            "css": css,
        }));
    }
    Ok(Value::Array(results))
}

// Voice background media ------------------------------------------------------------

fn voice_background_path(host: &Host, id: &Value) -> Option<PathBuf> {
    let id = id.as_str()?;
    if id.is_empty() || id.len() > 128 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    Some(host.user_data.join("voice-backgrounds").join(id))
}

fn glob_media(base: &Path) -> Vec<PathBuf> {
    ["static", "animated", "video"]
        .iter()
        .map(|kind| base.with_extension(kind))
        .filter(|p| p.exists())
        .collect()
}

/// Bytes the bridge encoded as `{"__fluxerBytes": base64}`.
fn decode_bytes(value: &Value) -> Option<Vec<u8>> {
    let encoded = value.get("__fluxerBytes")?.as_str()?;
    base64::engine::general_purpose::STANDARD.decode(encoded).ok()
}

fn media_mime_for(kind: &str, stored: &Path) -> String {
    let sidecar = stored.with_extension(format!("{kind}.mime"));
    std::fs::read_to_string(sidecar)
        .ok()
        .filter(|mime| mime.len() < 128 && mime.contains('/'))
        .unwrap_or_else(|| if kind == "video" { "video/mp4".into() } else { "image/png".into() })
}

async fn voice_background_write(host: &Arc<Host>, request: &Value) -> Result<Value> {
    let path = voice_background_path(host, request.get("id").unwrap_or(&Value::Null))
        .ok_or_else(|| anyhow!("invalid voice background id"))?;
    let mime = request.get("mimeType").and_then(Value::as_str).unwrap_or("application/octet-stream");
    let kind = if mime.starts_with("video/") {
        "video"
    } else if mime == "image/gif" || mime == "image/apng" {
        "animated"
    } else {
        "static"
    };
    let bytes = decode_bytes(request.get("data").unwrap_or(&Value::Null))
        .ok_or_else(|| anyhow!("missing voice background data"))?;
    if bytes.len() > VOICE_BACKGROUND_MAX_BYTES {
        bail!("the voice background is too large");
    }
    for existing in glob_media(&path) {
        let _ = tokio::fs::remove_file(existing).await;
    }
    let file = path.with_extension(kind);
    if let Some(parent) = file.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&file, &bytes).await?;
    tokio::fs::write(path.with_extension(format!("{kind}.mime")), mime.as_bytes()).await?;
    Ok(json!({"path": file.to_string_lossy(), "mediaKind": kind}))
}

async fn voice_background_read(host: &Arc<Host>, id: &Value) -> Result<Value> {
    let Some(base) = voice_background_path(host, id) else {
        return Ok(Value::Null);
    };
    for kind in ["static", "animated", "video"] {
        let file = base.with_extension(kind);
        if let Ok(bytes) = tokio::fs::read(&file).await {
            let data_url = format!(
                "data:{};base64,{}",
                media_mime_for(kind, &base),
                base64::engine::general_purpose::STANDARD.encode(&bytes)
            );
            return Ok(json!({"path": file.to_string_lossy(), "mediaKind": kind, "dataUrl": data_url}));
        }
    }
    Ok(Value::Null)
}

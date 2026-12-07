// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linux desktop integration over D-Bus and XDG files: notifications, the
//! launcher badge, appearance from the settings portal, idle time,
//! autostart and the `.desktop` entry that owns the deep link scheme.

use crate::config::{self, BuildChannel};
use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use zbus::{Connection, Proxy, Variant};

const NOTIFICATIONS_BUS: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
const PORTAL_BUS: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_SETTINGS: &str = "org.freedesktop.portal.Settings";
const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";

pub type EventSink = Arc<dyn Fn(&str, Vec<Value>) + Send + Sync>;

pub fn desktop_entry_id(channel: BuildChannel) -> String {
    channel.app_id().to_owned()
}

fn unwrap_variant<'a>(value: &'a Variant<'a>) -> &'a Variant<'a> {
    match value {
        Variant::Variant(inner) => unwrap_variant(inner),
        other => other,
    }
}

fn variant_u32(value: &Variant<'_>) -> Option<u32> {
    match unwrap_variant(value) {
        Variant::U32(v) => Some(*v),
        Variant::I32(v) => u32::try_from(*v).ok(),
        Variant::U8(v) => Some(u32::from(*v)),
        _ => None,
    }
}

fn variant_rgb(value: &Variant<'_>) -> Option<Value> {
    let Variant::Structure(structure) = unwrap_variant(value) else {
        return None;
    };
    let fields: Vec<f64> = structure
        .fields()
        .iter()
        .filter_map(|field| match unwrap_variant(field) {
            Variant::F64(v) => Some(*v),
            _ => None,
        })
        .collect();
    if fields.len() != 3 || fields.iter().any(|v| !(0.0..=1.0).contains(v)) {
        return None;
    }
    let channel = |v: f64| (v * 255.0).round() as u8;
    Some(json!({"r": channel(fields[0]), "g": channel(fields[1]), "b": channel(fields[2])}))
}

fn color_scheme_name(value: u32) -> &'static str {
    match value {
        1 => "prefer-dark",
        2 => "prefer-light",
        _ => "no-preference",
    }
}

// Notifications ---------------------------------------------------------------

struct NotificationRecord {
    renderer_id: String,
    url: Option<String>,
    account_key: Option<String>,
}

pub struct Notifications {
    app_name: String,
    desktop_entry: String,
    icon_cache: PathBuf,
    http: reqwest::Client,
    events: EventSink,
    connection: tokio::sync::OnceCell<Option<Connection>>,
    by_server_id: Mutex<HashMap<u32, NotificationRecord>>,
    by_renderer_id: Mutex<HashMap<String, u32>>,
    next_id: std::sync::atomic::AtomicU64,
    activate_window: Arc<dyn Fn() + Send + Sync>,
}

impl Notifications {
    pub fn new(
        channel: BuildChannel,
        cache_dir: PathBuf,
        http: reqwest::Client,
        events: EventSink,
        activate_window: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            app_name: channel.product_name().to_owned(),
            desktop_entry: desktop_entry_id(channel),
            icon_cache: cache_dir.join("notification-icons"),
            http,
            events,
            connection: tokio::sync::OnceCell::new(),
            by_server_id: Mutex::new(HashMap::new()),
            by_renderer_id: Mutex::new(HashMap::new()),
            next_id: std::sync::atomic::AtomicU64::new(1),
            activate_window,
        })
    }

    async fn connection(self: &Arc<Self>) -> Option<Connection> {
        self.connection
            .get_or_init(|| async {
                let connection = match Connection::session().await {
                    Ok(connection) => connection,
                    Err(error) => {
                        log::warn!("No session bus for notifications: {error}");
                        return None;
                    }
                };
                let this = Arc::clone(self);
                let listener = connection.clone();
                tokio::spawn(async move { this.listen(listener).await });
                Some(connection)
            })
            .await
            .clone()
    }

    async fn listen(self: Arc<Self>, connection: Connection) {
        let proxy = match Proxy::new(&connection, NOTIFICATIONS_BUS, NOTIFICATIONS_PATH, NOTIFICATIONS_BUS).await {
            Ok(proxy) => proxy,
            Err(error) => {
                log::warn!("Notification signals are unavailable: {error}");
                return;
            }
        };
        let (Ok(mut actions), Ok(mut closed)) = (
            proxy.receive_signal("ActionInvoked").await,
            proxy.receive_signal("NotificationClosed").await,
        ) else {
            return;
        };
        loop {
            tokio::select! {
                Some(message) = actions.next() => {
                    if let Ok((id, _action)) = message.body().deserialize::<(u32, String)>() {
                        let record = self.by_server_id.lock().expect("notifications lock").remove(&id);
                        if let Some(record) = record {
                            self.by_renderer_id.lock().expect("notifications lock").remove(&record.renderer_id);
                            (self.activate_window)();
                            (self.events)(
                                "notification-click",
                                vec![json!(record.renderer_id), json!(record.url), json!(record.account_key)],
                            );
                        }
                    }
                }
                Some(message) = closed.next() => {
                    if let Ok((id, _reason)) = message.body().deserialize::<(u32, u32)>() {
                        if let Some(record) = self.by_server_id.lock().expect("notifications lock").remove(&id) {
                            self.by_renderer_id.lock().expect("notifications lock").remove(&record.renderer_id);
                        }
                    }
                }
                else => break,
            }
        }
    }

    async fn cached_icon(&self, icon: &str) -> Option<String> {
        if !(icon.starts_with("https://") || icon.starts_with("http://")) {
            return None;
        }
        let digest = hex::encode(Sha256::digest(icon.as_bytes()));
        let path = self.icon_cache.join(format!("{digest}.img"));
        if path.is_file() {
            return Some(path.to_string_lossy().into_owned());
        }
        let response = self.http.get(icon).send().await.ok()?.error_for_status().ok()?;
        if response.content_length().is_some_and(|len| len > 4 * 1024 * 1024) {
            return None;
        }
        let bytes = response.bytes().await.ok()?;
        tokio::fs::create_dir_all(&self.icon_cache).await.ok()?;
        tokio::fs::write(&path, &bytes).await.ok()?;
        Some(path.to_string_lossy().into_owned())
    }

    pub async fn show(self: &Arc<Self>, options: &Value) -> Result<Value> {
        let renderer_id = options
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "notification-{}",
                    self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                )
            });
        let title = options.get("title").and_then(Value::as_str).unwrap_or("");
        let mut body = options.get("body").and_then(Value::as_str).unwrap_or("").to_owned();
        if let Some(subtitle) = options.get("subtitle").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            body = format!("{subtitle}\n{body}");
        }
        let icon = match options.get("icon").and_then(Value::as_str) {
            Some(icon) => self.cached_icon(icon).await.unwrap_or_default(),
            None => String::new(),
        };
        let connection = self
            .connection()
            .await
            .ok_or_else(|| anyhow!("notifications are unavailable"))?;
        let replaces = self
            .by_renderer_id
            .lock()
            .expect("notifications lock")
            .get(&renderer_id)
            .copied()
            .unwrap_or(0);
        let mut hints: HashMap<&str, Variant<'_>> = HashMap::new();
        hints.insert("desktop-entry", Variant::from(self.desktop_entry.as_str()));
        hints.insert("category", Variant::from("im.received"));
        let actions = vec!["default", "Open"];
        let reply = connection
            .call_method(
                Some(NOTIFICATIONS_BUS),
                NOTIFICATIONS_PATH,
                Some(NOTIFICATIONS_BUS),
                "Notify",
                &(
                    self.app_name.as_str(),
                    replaces,
                    icon.as_str(),
                    escape_markup(title).as_str(),
                    escape_markup(&body).as_str(),
                    actions,
                    hints,
                    -1i32,
                ),
            )
            .await
            .context("Notify")?;
        let server_id: u32 = reply.body().deserialize()?;
        self.by_server_id.lock().expect("notifications lock").insert(
            server_id,
            NotificationRecord {
                renderer_id: renderer_id.clone(),
                url: options.get("url").and_then(Value::as_str).map(str::to_owned),
                account_key: options.get("accountKey").and_then(Value::as_str).map(str::to_owned),
            },
        );
        self.by_renderer_id
            .lock()
            .expect("notifications lock")
            .insert(renderer_id.clone(), server_id);
        Ok(json!({"id": renderer_id}))
    }

    pub async fn close(self: &Arc<Self>, renderer_id: &str) {
        let Some(server_id) = self.by_renderer_id.lock().expect("notifications lock").remove(renderer_id) else {
            return;
        };
        self.by_server_id.lock().expect("notifications lock").remove(&server_id);
        if let Some(connection) = self.connection().await {
            let _ = connection
                .call_method(
                    Some(NOTIFICATIONS_BUS),
                    NOTIFICATIONS_PATH,
                    Some(NOTIFICATIONS_BUS),
                    "CloseNotification",
                    &(server_id,),
                )
                .await;
        }
    }
}

/// Notification bodies may be interpreted as markup by the server.
fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

// Launcher badge --------------------------------------------------------------

/// The Unity LauncherEntry protocol, which GNOME (Dash to Dock), KDE and
/// most docks understand.
pub async fn set_launcher_badge(channel: BuildChannel, count: u32) -> Result<()> {
    let connection = Connection::session().await?;
    let desktop_id = format!("{}.desktop", desktop_entry_id(channel));
    let path = format!(
        "/com/canonical/unity/launcherentry/{}",
        hex::encode(&Sha256::digest(desktop_id.as_bytes())[..8])
    );
    let mut properties: HashMap<&str, Variant<'_>> = HashMap::new();
    properties.insert("count", Variant::from(i64::from(count)));
    properties.insert("count-visible", Variant::from(count > 0));
    connection
        .emit_signal(
            None::<&str>,
            path.as_str(),
            "com.canonical.Unity.LauncherEntry",
            "Update",
            &(format!("application://{desktop_id}"), properties),
        )
        .await?;
    Ok(())
}

// Appearance ------------------------------------------------------------------

async fn portal_read(connection: &Connection, key: &str) -> Option<Variant<'static>> {
    let reply = connection
        .call_method(
            Some(PORTAL_BUS),
            PORTAL_PATH,
            Some(PORTAL_SETTINGS),
            "ReadOne",
            &(APPEARANCE_NAMESPACE, key),
        )
        .await
        .ok()?;
    let value: zbus::OwnedVariant = reply.body().deserialize().ok()?;
    Some(Variant::from(value))
}

#[derive(Clone, Debug, Default)]
pub struct Appearance {
    color_scheme: u32,
    contrast: u32,
    accent: Option<Value>,
}

impl Appearance {
    pub fn snapshot(&self) -> Value {
        json!({
            "colorScheme": color_scheme_name(self.color_scheme),
            "contrast": if self.contrast == 1 { "high" } else { "no-preference" },
            "accent": self.accent,
        })
    }

    pub fn prefers_dark(&self) -> Option<bool> {
        match self.color_scheme {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }
}

pub struct AppearanceWatcher {
    current: Mutex<Appearance>,
}

impl AppearanceWatcher {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            current: Mutex::new(Appearance::default()),
        })
    }

    pub fn snapshot(&self) -> Value {
        self.current.lock().expect("appearance lock").snapshot()
    }

    pub fn current(&self) -> Appearance {
        self.current.lock().expect("appearance lock").clone()
    }

    /// Reads the portal once, then keeps the snapshot current and reports
    /// changes through `on_change`.
    pub async fn run(self: Arc<Self>, on_change: impl Fn(Value) + Send + 'static) {
        let Ok(connection) = Connection::session().await else {
            return;
        };
        {
            let mut appearance = Appearance::default();
            if let Some(value) = portal_read(&connection, "color-scheme").await {
                appearance.color_scheme = variant_u32(&value).unwrap_or(0);
            }
            if let Some(value) = portal_read(&connection, "contrast").await {
                appearance.contrast = variant_u32(&value).unwrap_or(0);
            }
            if let Some(value) = portal_read(&connection, "accent-color").await {
                appearance.accent = variant_rgb(&value);
            }
            *self.current.lock().expect("appearance lock") = appearance;
        }
        let Ok(proxy) = Proxy::new(&connection, PORTAL_BUS, PORTAL_PATH, PORTAL_SETTINGS).await else {
            return;
        };
        let Ok(mut changes) = proxy.receive_signal("SettingChanged").await else {
            return;
        };
        while let Some(message) = changes.next().await {
            let Ok((namespace, key, value)) = message.body().deserialize::<(String, String, zbus::OwnedVariant)>()
            else {
                continue;
            };
            if namespace != APPEARANCE_NAMESPACE {
                continue;
            }
            let value = Variant::from(value);
            let snapshot = {
                let mut current = self.current.lock().expect("appearance lock");
                match key.as_str() {
                    "color-scheme" => current.color_scheme = variant_u32(&value).unwrap_or(0),
                    "contrast" => current.contrast = variant_u32(&value).unwrap_or(0),
                    "accent-color" => current.accent = variant_rgb(&value),
                    _ => continue,
                }
                current.snapshot()
            };
            on_change(snapshot);
        }
    }
}

// Idle time -------------------------------------------------------------------

/// Milliseconds since the last user input, from Mutter's idle monitor or
/// the X screensaver extension; 0 when neither is reachable.
pub async fn system_idle_time_ms() -> u64 {
    if let Ok(connection) = Connection::session().await {
        let reply = connection
            .call_method(
                Some("org.gnome.Mutter.IdleMonitor"),
                "/org/gnome/Mutter/IdleMonitor/Core",
                Some("org.gnome.Mutter.IdleMonitor"),
                "GetIdletime",
                &(),
            )
            .await;
        if let Ok(reply) = reply {
            if let Ok(idle) = reply.body().deserialize::<u64>() {
                return idle;
            }
        }
        let reply = connection
            .call_method(
                Some("org.freedesktop.ScreenSaver"),
                "/org/freedesktop/ScreenSaver",
                Some("org.freedesktop.ScreenSaver"),
                "GetSessionIdleTime",
                &(),
            )
            .await;
        if let Ok(reply) = reply {
            if let Ok(idle) = reply.body().deserialize::<u32>() {
                return u64::from(idle) * 1000;
            }
        }
    }
    0
}

// Session information ---------------------------------------------------------

pub fn is_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v.eq_ignore_ascii_case("wayland"))
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

pub fn flatpak_app_id() -> Option<String> {
    if Path::new("/.flatpak-info").exists() {
        std::env::var("FLATPAK_ID").ok()
    } else {
        None
    }
}

pub fn os_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

pub fn system_locale() -> String {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(var) {
            let tag = value.split(['.', '@']).next().unwrap_or("").replace('_', "-");
            if !tag.is_empty() && tag != "C" && tag != "POSIX" {
                return tag;
            }
        }
    }
    "en-US".to_owned()
}

fn meminfo_kb(key: &str) -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    text.lines()
        .find(|line| line.starts_with(key))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
}

pub fn app_metrics() -> Value {
    let cpu_model = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("model name"))
                .and_then(|line| line.split_once(':'))
                .map(|(_, value)| value.trim().to_owned())
        })
        .unwrap_or_default();
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let rss_kb = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("VmRSS:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
        })
        .unwrap_or(0);
    let hwm_kb = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("VmHWM:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
        })
        .unwrap_or(rss_kb);
    json!({
        "cpuInfo": {"model": cpu_model, "speed": 0, "cores": cores, "physicalCores": cores},
        "processes": [{
            "cpu": {"percentCPUUsage": 0},
            "memory": {"workingSetSize": rss_kb, "peakWorkingSetSize": hwm_kb},
            "pid": std::process::id(),
            "type": "Browser",
            "name": "fluxer",
        }],
        "totalMemoryMB": meminfo_kb("MemTotal:").unwrap_or(0) / 1024,
        "freeMemoryMB": meminfo_kb("MemAvailable:").unwrap_or(0) / 1024,
    })
}

/// GPU devices from sysfs (`/sys/class/drm/card*/device`).
pub fn gpu_info() -> Value {
    let mut devices = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("card") || name.contains('-') {
                continue;
            }
            let device = entry.path().join("device");
            let read_hex = |file: &str| {
                std::fs::read_to_string(device.join(file))
                    .ok()
                    .and_then(|v| u32::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok())
            };
            if let (Some(vendor), Some(device_id)) = (read_hex("vendor"), read_hex("device")) {
                let boot_vga = std::fs::read_to_string(device.join("boot_vga"))
                    .map(|v| v.trim() == "1")
                    .unwrap_or(false);
                devices.push(json!({
                    "active": boot_vga,
                    "vendorId": vendor,
                    "deviceId": device_id,
                    "source": "linux-sysfs",
                }));
            }
        }
    }
    json!({"devices": devices, "nativeSource": "linux-sysfs"})
}

// Autostart and the desktop entry --------------------------------------------

fn escape_desktop_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
}

fn quote_exec_arg(arg: &str) -> String {
    if arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+'))
    {
        arg.to_owned()
    } else {
        let escaped = arg
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('`', "\\`")
            .replace('$', "\\$");
        format!("\"{escaped}\"")
    }
}

pub fn launch_command() -> String {
    if let Some(command) = config::launch_command_override() {
        return command.to_owned();
    }
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return appimage.to_string_lossy().into_owned();
    }
    std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "fluxer".to_owned())
}

fn applications_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from(".local/share"))
        .join("applications")
}

fn autostart_path(channel: BuildChannel) -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("autostart")
        .join(format!("{}.desktop", desktop_entry_id(channel)))
}

pub fn autostart_is_enabled(channel: BuildChannel) -> bool {
    std::fs::read_to_string(autostart_path(channel))
        .map(|text| !text.lines().any(|line| line.trim() == "Hidden=true"))
        .unwrap_or(false)
}

pub fn autostart_set(channel: BuildChannel, enabled: bool) -> Result<()> {
    let path = autostart_path(channel);
    if !enabled {
        match std::fs::remove_file(&path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    let command = launch_command();
    let contents = [
        "[Desktop Entry]".to_owned(),
        "Type=Application".to_owned(),
        format!("Name={}", escape_desktop_value(channel.product_name())),
        format!(
            "Exec={}",
            escape_desktop_value(&format!("{} --start-minimized", quote_exec_arg(&command)))
        ),
        format!("Icon={}", desktop_entry_id(channel)),
        "Terminal=false".to_owned(),
        format!("StartupWMClass={}", desktop_entry_id(channel)),
        "X-GNOME-Autostart-enabled=true".to_owned(),
        String::new(),
    ]
    .join("\n");
    config::write_atomically(&path, contents.as_bytes())?;
    Ok(())
}

/// Installs the application icon and a `.desktop` entry that handles the
/// `fluxer://` scheme, unless a packaged entry already exists.
pub fn register_desktop_entry(channel: BuildChannel, icon_png: &[u8]) {
    if config::is_offline_build() {
        return;
    }
    let id = desktop_entry_id(channel);
    let file_name = format!("{id}.desktop");
    let system_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    if system_dirs
        .split(':')
        .any(|dir| Path::new(dir).join("applications").join(&file_name).exists())
    {
        return;
    }
    let icon_dir = dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from(".local/share"))
        .join("icons/hicolor/256x256/apps");
    let _ = std::fs::create_dir_all(&icon_dir);
    let _ = std::fs::write(icon_dir.join(format!("{id}.png")), icon_png);
    let command = launch_command();
    let contents = [
        "[Desktop Entry]".to_owned(),
        "# Generated by the Fluxer desktop shell".to_owned(),
        "Type=Application".to_owned(),
        "Version=1.5".to_owned(),
        format!("Name={}", escape_desktop_value(channel.product_name())),
        "GenericName=Chat".to_owned(),
        "Comment=Instant messaging and VoIP".to_owned(),
        format!("Exec={}", escape_desktop_value(&format!("{} %U", quote_exec_arg(&command)))),
        format!("Icon={id}"),
        "Terminal=false".to_owned(),
        "Categories=Network;InstantMessaging;Chat;".to_owned(),
        format!("MimeType=x-scheme-handler/{};", channel.deep_link_protocol()),
        format!("StartupWMClass={id}"),
        "SingleMainWindow=true".to_owned(),
        "StartupNotify=true".to_owned(),
        String::new(),
    ]
    .join("\n");
    let path = applications_dir().join(&file_name);
    if std::fs::read_to_string(&path).is_ok_and(|existing| existing == contents) {
        return;
    }
    if let Err(error) = config::write_atomically(&path, contents.as_bytes()) {
        log::warn!("Failed to write {}: {error}", path.display());
        return;
    }
    let _ = std::process::Command::new("update-desktop-database")
        .arg(applications_dir())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let _ = std::process::Command::new("xdg-mime")
        .args(["default", &file_name, &format!("x-scheme-handler/{}", channel.deep_link_protocol())])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Opens http(s) and mailto links in the user's browser or mail client.
pub fn open_external(url: &str) -> Result<()> {
    let parsed = url::Url::parse(url).map_err(|_| anyhow!("not a URL"))?;
    if !matches!(parsed.scheme(), "http" | "https" | "mailto") {
        return Err(anyhow!("refusing to open a {} URL", parsed.scheme()));
    }
    open::that_detached(parsed.as_str())?;
    Ok(())
}

pub fn reveal_in_folder(path: &Path) -> Result<()> {
    let parent = path.parent().unwrap_or(path);
    open::that_detached(parent)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_quoting() {
        assert_eq!(quote_exec_arg("/usr/bin/fluxer"), "/usr/bin/fluxer");
        assert_eq!(quote_exec_arg("/opt/My App/fluxer"), "\"/opt/My App/fluxer\"");
        assert_eq!(quote_exec_arg("/a/$x"), "\"/a/\\$x\"");
    }

    #[test]
    fn markup_escaping() {
        assert_eq!(escape_markup("<b>&</b>"), "&lt;b&gt;&amp;&lt;/b&gt;");
    }
}

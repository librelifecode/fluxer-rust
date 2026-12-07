// SPDX-License-Identifier: AGPL-3.0-or-later

//! Build identity, launch arguments, data paths and the persisted desktop
//! settings. The on-disk formats (`settings.json`, `window-state.json`,
//! `last-route.json`) match the Electron shell so both shells can share one
//! data directory.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const LOCAL_APP_SCHEME: &str = "fluxer-app";
pub const LOCAL_APP_HOST: &str = "app";
pub const LOCAL_APP_ORIGIN: &str = "fluxer-app://app";
pub const LOCAL_APP_URL: &str = "fluxer-app://app/";
pub const LOCAL_APP_LANDING_URL: &str = "fluxer-app://app/channels/@me";

pub const DEFAULT_WINDOW_WIDTH: f64 = 1280.0;
pub const DEFAULT_WINDOW_HEIGHT: f64 = 800.0;
pub const MIN_WINDOW_WIDTH: f64 = 800.0;
pub const MIN_WINDOW_HEIGHT: f64 = 600.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildChannel {
    Stable,
    Canary,
    Development,
}

impl BuildChannel {
    pub fn from_build_env() -> Self {
        match option_env!("BUILD_CHANNEL").unwrap_or("stable") {
            "canary" => Self::Canary,
            "development" => Self::Development,
            _ => Self::Stable,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Canary => "canary",
            Self::Development => "development",
        }
    }

    pub fn product_name(self) -> &'static str {
        match self {
            Self::Stable => "Fluxer",
            Self::Canary => "Fluxer Canary",
            Self::Development => "Fluxer Development",
        }
    }

    /// Reverse-DNS application id, used for the .desktop file and D-Bus.
    pub fn app_id(self) -> &'static str {
        match self {
            Self::Stable => "app.fluxer.FluxerDesktop",
            Self::Canary => "app.fluxer.FluxerDesktopCanary",
            Self::Development => "app.fluxer.FluxerDesktopDevelopment",
        }
    }

    pub fn user_data_directory_name(self) -> &'static str {
        match self {
            Self::Stable => "fluxer",
            Self::Canary => "fluxercanary",
            Self::Development => "fluxerdevelopment",
        }
    }

    pub fn deep_link_protocol(self) -> &'static str {
        match self {
            Self::Stable | Self::Canary => "fluxer",
            Self::Development => "fluxer-development",
        }
    }

    pub fn local_development_instance_url(self) -> Option<&'static str> {
        match self {
            Self::Development => Some("http://localhost:8088"),
            _ => None,
        }
    }
}

pub fn build_version() -> &'static str {
    match option_env!("BUILD_VERSION") {
        Some(version) if !version.is_empty() => version,
        _ => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
    }
}

pub fn is_offline_build() -> bool {
    matches!(option_env!("FLUXER_OFFLINE"), Some("1" | "true"))
}

pub fn launch_command_override() -> Option<&'static str> {
    option_env!("FLUXER_LAUNCH_COMMAND").filter(|value| !value.is_empty())
}

#[derive(Clone, Debug, Default)]
pub struct LaunchArgs {
    pub instance: Option<String>,
    pub deep_link: Option<String>,
    pub renderer_dir: Option<PathBuf>,
    pub user_data_dir: Option<PathBuf>,
    pub start_minimized: bool,
    pub portable: bool,
    pub devtools: bool,
}

impl LaunchArgs {
    pub fn parse(args: impl IntoIterator<Item = String>, protocol: &str) -> Self {
        let mut parsed = Self::default();
        let prefix = format!("{protocol}://");
        let mut iter = args.into_iter().skip(1).peekable();
        while let Some(arg) = iter.next() {
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => (flag.to_owned(), Some(value.to_owned())),
                _ => (arg.clone(), None),
            };
            let value = |iter: &mut std::iter::Peekable<_>| -> Option<String> {
                inline.clone().or_else(|| {
                    let next: Option<&String> = iter.peek();
                    if next.is_some_and(|next| !next.starts_with("--")) {
                        iter.next()
                    } else {
                        None
                    }
                })
            };
            match flag.as_str() {
                "--fluxer-instance" => parsed.instance = value(&mut iter),
                "--fluxer-renderer-dir" => parsed.renderer_dir = value(&mut iter).map(PathBuf::from),
                "--fluxer-user-data-dir" | "--user-data-dir" => {
                    parsed.user_data_dir = value(&mut iter).map(PathBuf::from)
                }
                "--start-minimized" | "--fluxer-start-minimized" => parsed.start_minimized = true,
                "--fluxer-portable" => parsed.portable = true,
                "--fluxer-devtools" => parsed.devtools = true,
                _ if arg.starts_with(&prefix) => parsed.deep_link = Some(arg.clone()),
                _ => {}
            }
        }
        if let Ok(value) = std::env::var("FLUXER_PORTABLE") {
            if matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on") {
                parsed.portable = true;
            }
        }
        if parsed.renderer_dir.is_none() {
            parsed.renderer_dir = std::env::var_os("FLUXER_RENDERER_DIR").map(PathBuf::from);
        }
        parsed
    }
}

pub fn executable_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn resolve_user_data_dir(channel: BuildChannel, args: &LaunchArgs) -> PathBuf {
    if let Some(dir) = &args.user_data_dir {
        return dir.clone();
    }
    let portable_marker = executable_dir().join(".portable");
    let appimage_marker = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .and_then(|path| path.parent().map(|parent| parent.join(".portable")));
    if args.portable || portable_marker.exists() || appimage_marker.is_some_and(|marker| marker.exists()) {
        let base = std::env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(executable_dir);
        return base.join("data");
    }
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from(".config"));
    let mut name = channel.user_data_directory_name().to_owned();
    if is_offline_build() {
        // Distribution builds keep their own data directory, like the Electron shell.
        name.push_str("-offline");
    }
    base.join(name)
}

/// Finds the built web app (`fluxer_app` `build:desktop` output).
pub fn resolve_renderer_dir(args: &LaunchArgs) -> Option<PathBuf> {
    let exe_dir = executable_dir();
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = &args.renderer_dir {
        candidates.push(dir.clone());
    }
    candidates.push(exe_dir.join("renderer"));
    candidates.push(exe_dir.join("resources").join("renderer"));
    candidates.push(exe_dir.join("../share/fluxer/renderer"));
    candidates.push(exe_dir.join("../lib/fluxer/renderer"));
    candidates.push(PathBuf::from("/usr/lib/fluxer/renderer"));
    candidates.push(PathBuf::from("/usr/share/fluxer/renderer"));
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../dist/renderer"));
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fluxer_app/dist"));
    candidates
        .into_iter()
        .find(|dir| dir.join("index.html").is_file())
        .and_then(|dir| dir.canonicalize().ok())
}

/// Writes `contents` to `path` through a temporary file and rename.
pub fn write_atomically(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WindowBehaviorSettings {
    pub show_tray_icon: bool,
    pub colored_tray_icon: bool,
    pub monochrome_tray_icon_tone: String,
    pub dark_taskbar_badge: bool,
    pub unread_launcher_badge: bool,
    pub minimize_to_tray: bool,
    pub close_to_tray: bool,
    pub start_minimized: bool,
    pub use_native_title_bar: bool,
    pub active_use_native_title_bar: bool,
    pub remember_window_state: bool,
    pub allow_transparency: bool,
    pub active_allow_transparency: bool,
    pub smooth_scrolling: bool,
    pub active_smooth_scrolling: bool,
    pub middle_click_autoscroll: bool,
    pub active_middle_click_autoscroll: bool,
}

impl Default for WindowBehaviorSettings {
    fn default() -> Self {
        Self {
            show_tray_icon: true,
            colored_tray_icon: false,
            monochrome_tray_icon_tone: "auto".into(),
            dark_taskbar_badge: false,
            unread_launcher_badge: false,
            minimize_to_tray: false,
            close_to_tray: true,
            start_minimized: false,
            use_native_title_bar: false,
            active_use_native_title_bar: false,
            remember_window_state: true,
            allow_transparency: false,
            active_allow_transparency: false,
            smooth_scrolling: true,
            active_smooth_scrolling: true,
            middle_click_autoscroll: false,
            active_middle_click_autoscroll: false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TroubleshootingSettings {
    pub disable_hardware_acceleration: bool,
    pub disable_module_updates: bool,
}

/// `settings.json`, kept as a JSON object so keys this shell does not
/// understand survive a round trip.
pub struct DesktopSettings {
    path: PathBuf,
    raw: Mutex<Map<String, Value>>,
    /// Settings that need a restart are "active" from launch until then.
    launch_behavior: WindowBehaviorSettings,
}

fn read_bool(map: &Map<String, Value>, key: &str) -> Option<bool> {
    map.get(key).and_then(Value::as_bool)
}

impl DesktopSettings {
    pub fn load(user_data: &Path) -> Self {
        let path = user_data.join("settings.json");
        let raw = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| match value {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default();
        let mut settings = Self {
            path,
            raw: Mutex::new(raw),
            launch_behavior: WindowBehaviorSettings::default(),
        };
        settings.launch_behavior = settings.window_behavior();
        settings
    }

    fn persist(&self, raw: &Map<String, Value>) {
        match serde_json::to_vec_pretty(raw) {
            Ok(bytes) => {
                if let Err(error) = write_atomically(&self.path, &bytes) {
                    log::warn!("Failed to write settings.json: {error}");
                }
            }
            Err(error) => log::warn!("Failed to serialise settings.json: {error}"),
        }
    }

    pub fn window_behavior(&self) -> WindowBehaviorSettings {
        let raw = self.raw.lock().expect("settings lock");
        let mut settings = WindowBehaviorSettings::default();
        if let Some(Value::Object(stored)) = raw.get("window_behavior") {
            if let Some(v) = read_bool(stored, "showTrayIcon") {
                settings.show_tray_icon = v;
            }
            if let Some(v) = read_bool(stored, "coloredTrayIcon") {
                settings.colored_tray_icon = v;
            }
            if let Some(v) = stored.get("monochromeTrayIconTone").and_then(Value::as_str) {
                if matches!(v, "auto" | "white" | "black") {
                    settings.monochrome_tray_icon_tone = v.to_owned();
                }
            }
            if let Some(v) = read_bool(stored, "darkTaskbarBadge") {
                settings.dark_taskbar_badge = v;
            }
            if let Some(v) = read_bool(stored, "unreadLauncherBadgeV2") {
                settings.unread_launcher_badge = v;
            }
            if let Some(v) = read_bool(stored, "useNativeTitleBar") {
                settings.use_native_title_bar = v;
            }
            if let Some(v) = read_bool(stored, "minimizeToTrayV2") {
                settings.minimize_to_tray = v;
            }
            if let Some(v) = read_bool(stored, "closeToTrayV2") {
                settings.close_to_tray = v;
            }
            if let Some(v) = read_bool(stored, "startMinimized") {
                settings.start_minimized = v;
            }
            if let Some(v) = read_bool(stored, "rememberWindowState") {
                settings.remember_window_state = v;
            }
            if let Some(v) = read_bool(stored, "allowTransparency") {
                settings.allow_transparency = v;
            }
            if let Some(v) = read_bool(stored, "smoothScrolling") {
                settings.smooth_scrolling = v;
            }
            if let Some(v) = read_bool(stored, "middleClickAutoscroll") {
                settings.middle_click_autoscroll = v;
            }
        }
        settings.active_use_native_title_bar = self.launch_behavior.use_native_title_bar;
        settings.active_allow_transparency = self.launch_behavior.allow_transparency;
        settings.active_smooth_scrolling = self.launch_behavior.smooth_scrolling;
        settings.active_middle_click_autoscroll = self.launch_behavior.middle_click_autoscroll;
        settings
    }

    /// Applies a partial update from the renderer and returns the result.
    pub fn update_window_behavior(&self, patch: &Map<String, Value>) -> WindowBehaviorSettings {
        {
            let mut raw = self.raw.lock().expect("settings lock");
            let stored = raw
                .entry("window_behavior")
                .or_insert_with(|| Value::Object(Map::new()));
            if !stored.is_object() {
                *stored = Value::Object(Map::new());
            }
            let stored = stored.as_object_mut().expect("object");
            let renames = [
                ("showTrayIcon", "showTrayIcon"),
                ("coloredTrayIcon", "coloredTrayIcon"),
                ("darkTaskbarBadge", "darkTaskbarBadge"),
                ("unreadLauncherBadge", "unreadLauncherBadgeV2"),
                ("useNativeTitleBar", "useNativeTitleBar"),
                ("minimizeToTray", "minimizeToTrayV2"),
                ("closeToTray", "closeToTrayV2"),
                ("startMinimized", "startMinimized"),
                ("rememberWindowState", "rememberWindowState"),
                ("allowTransparency", "allowTransparency"),
                ("smoothScrolling", "smoothScrolling"),
                ("middleClickAutoscroll", "middleClickAutoscroll"),
            ];
            for (incoming, persisted) in renames {
                if let Some(value) = patch.get(incoming).and_then(Value::as_bool) {
                    stored.insert(persisted.to_owned(), Value::Bool(value));
                }
            }
            if let Some(tone) = patch.get("monochromeTrayIconTone").and_then(Value::as_str) {
                if matches!(tone, "auto" | "white" | "black") {
                    stored.insert("monochromeTrayIconTone".into(), json!(tone));
                }
            }
            let snapshot = raw.clone();
            drop(raw);
            self.persist(&snapshot);
        }
        self.window_behavior()
    }

    pub fn window_behavior_pending_restart(&self) -> bool {
        let current = self.window_behavior();
        current.use_native_title_bar != self.launch_behavior.use_native_title_bar
            || current.allow_transparency != self.launch_behavior.allow_transparency
            || current.smooth_scrolling != self.launch_behavior.smooth_scrolling
            || current.middle_click_autoscroll != self.launch_behavior.middle_click_autoscroll
    }

    pub fn launch_window_behavior(&self) -> &WindowBehaviorSettings {
        &self.launch_behavior
    }

    pub fn troubleshooting(&self) -> TroubleshootingSettings {
        let raw = self.raw.lock().expect("settings lock");
        let mut settings = TroubleshootingSettings::default();
        if let Some(Value::Object(stored)) = raw.get("troubleshooting") {
            settings.disable_hardware_acceleration =
                read_bool(stored, "disableHardwareAcceleration").unwrap_or(false);
            settings.disable_module_updates = read_bool(stored, "disableModuleUpdates").unwrap_or(false);
        }
        settings
    }

    pub fn set_troubleshooting(&self, key: &str, value: bool) -> TroubleshootingSettings {
        {
            let mut raw = self.raw.lock().expect("settings lock");
            let stored = raw
                .entry("troubleshooting")
                .or_insert_with(|| Value::Object(Map::new()));
            if !stored.is_object() {
                *stored = Value::Object(Map::new());
            }
            stored
                .as_object_mut()
                .expect("object")
                .insert(key.to_owned(), Value::Bool(value));
            let snapshot = raw.clone();
            drop(raw);
            self.persist(&snapshot);
        }
        self.troubleshooting()
    }

    pub fn preboot_theme(&self) -> Option<String> {
        let raw = self.raw.lock().expect("settings lock");
        raw.get("preboot_theme")
            .and_then(Value::as_str)
            .filter(|theme| is_safe_theme_token(theme))
            .map(str::to_owned)
    }

    pub fn set_preboot_theme(&self, theme: &str) {
        if !is_safe_theme_token(theme) {
            return;
        }
        let mut raw = self.raw.lock().expect("settings lock");
        if raw.get("preboot_theme").and_then(Value::as_str) == Some(theme) {
            return;
        }
        raw.insert("preboot_theme".into(), json!(theme));
        let snapshot = raw.clone();
        drop(raw);
        self.persist(&snapshot);
    }

    pub fn instance_product_name(&self, instance_key: &str) -> Option<String> {
        let raw = self.raw.lock().expect("settings lock");
        raw.get("instance_product_names")
            .and_then(Value::as_array)?
            .iter()
            .find(|entry| entry.get("instance_key").and_then(Value::as_str) == Some(instance_key))
            .and_then(|entry| entry.get("product_name").and_then(Value::as_str))
            .map(str::to_owned)
    }

    pub fn set_instance_product_name(&self, instance_key: &str, product_name: &str) {
        let name = product_name.trim();
        if name.is_empty() || name.len() > 64 || instance_key.is_empty() {
            return;
        }
        let mut raw = self.raw.lock().expect("settings lock");
        let mut entries: Vec<Value> = raw
            .get("instance_product_names")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        entries.retain(|entry| entry.get("instance_key").and_then(Value::as_str) != Some(instance_key));
        entries.push(json!({"instance_key": instance_key, "product_name": name}));
        while entries.len() > 32 {
            entries.remove(0);
        }
        raw.insert("instance_product_names".into(), Value::Array(entries));
        let snapshot = raw.clone();
        drop(raw);
        self.persist(&snapshot);
    }

    pub fn flag(&self, key: &str) -> bool {
        let raw = self.raw.lock().expect("settings lock");
        raw.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    pub fn set_flag(&self, key: &str, value: bool) {
        let mut raw = self.raw.lock().expect("settings lock");
        raw.insert(key.to_owned(), Value::Bool(value));
        let snapshot = raw.clone();
        drop(raw);
        self.persist(&snapshot);
    }

    pub fn string_list(&self, key: &str) -> Vec<String> {
        let raw = self.raw.lock().expect("settings lock");
        raw.get(key)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    }

    pub fn set_string_list(&self, key: &str, values: &[String]) {
        let mut raw = self.raw.lock().expect("settings lock");
        raw.insert(key.to_owned(), json!(values));
        let snapshot = raw.clone();
        drop(raw);
        self.persist(&snapshot);
    }
}

pub fn is_safe_theme_token(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct WindowState {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: f64,
    pub height: f64,
    #[serde(rename = "isMaximized", default)]
    pub is_maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: DEFAULT_WINDOW_WIDTH,
            height: DEFAULT_WINDOW_HEIGHT,
            is_maximized: false,
        }
    }
}

pub fn load_window_state(user_data: &Path) -> WindowState {
    fs::read_to_string(user_data.join("window-state.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<WindowState>(&text).ok())
        .map(|mut state| {
            state.width = state.width.max(MIN_WINDOW_WIDTH);
            state.height = state.height.max(MIN_WINDOW_HEIGHT);
            state
        })
        .unwrap_or_default()
}

pub fn save_window_state(user_data: &Path, state: &WindowState) {
    if let Ok(bytes) = serde_json::to_vec(state) {
        let _ = write_atomically(&user_data.join("window-state.json"), &bytes);
    }
}

/// Mirrors `isRestorableDesktopRoutePath` from `@fluxer/desktop_ipc`, plus a
/// guard against the reserved proxy prefixes of this shell.
pub fn is_restorable_route(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 2048
        && path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains('\\')
        && !path.contains("://")
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|segment| segment == "..")
        && !(path == "/api" || path.starts_with("/api/"))
        && !(path == "/proxy" || path.starts_with("/proxy/"))
}

pub fn record_last_route(user_data: &Path, route: &str) {
    if !is_restorable_route(route) {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec(&json!({"path": route})) {
        let _ = write_atomically(&user_data.join("last-route.json"), &bytes);
    }
}

pub fn landing_url(user_data: &Path) -> String {
    let stored = fs::read_to_string(user_data.join("last-route.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("path").and_then(Value::as_str).map(str::to_owned))
        .filter(|path| is_restorable_route(path));
    match stored {
        Some(path) => format!("{LOCAL_APP_ORIGIN}{path}"),
        None => LOCAL_APP_LANDING_URL.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_launch_arguments() {
        let args = LaunchArgs::parse(
            [
                "fluxer",
                "--fluxer-instance=https://chat.example.com",
                "--start-minimized",
                "fluxer://invite/abc",
            ]
            .map(String::from),
            "fluxer",
        );
        assert_eq!(args.instance.as_deref(), Some("https://chat.example.com"));
        assert_eq!(args.deep_link.as_deref(), Some("fluxer://invite/abc"));
        assert!(args.start_minimized);
    }

    #[test]
    fn separate_value_arguments() {
        let args = LaunchArgs::parse(
            ["fluxer", "--fluxer-instance", "https://x.test"].map(String::from),
            "fluxer",
        );
        assert_eq!(args.instance.as_deref(), Some("https://x.test"));
    }

    #[test]
    fn restorable_routes() {
        assert!(is_restorable_route("/channels/@me"));
        assert!(!is_restorable_route("//evil.test"));
        assert!(!is_restorable_route("/api/x"));
        assert!(!is_restorable_route("channels"));
        assert!(!is_restorable_route("/channels/../x"));
    }

    #[test]
    fn theme_tokens() {
        assert!(is_safe_theme_token("dark"));
        assert!(!is_safe_theme_token("-dark"));
        assert!(!is_safe_theme_token("a b"));
    }
}

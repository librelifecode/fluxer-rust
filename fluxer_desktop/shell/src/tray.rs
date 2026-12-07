// SPDX-License-Identifier: AGPL-3.0-or-later

//! The status-area icon and its menu (`DesktopTray.ts`). On Linux the icon is
//! an AppIndicator, which only delivers menu activations, so every action is
//! a menu item.

use crate::config::{BuildChannel, WindowBehaviorSettings};
use serde_json::{Map, Value};
use tray_icon::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

pub struct IconSet {
    pub app_png: &'static [u8],
    pub colored_tray_png: &'static [u8],
    pub template_tray_png: &'static [u8],
}

macro_rules! icon_set {
    ($dir:literal) => {
        IconSet {
            app_png: include_bytes!(concat!("../../build_resources/", $dir, "/256x256.png")),
            colored_tray_png: include_bytes!(concat!("../../build_resources/", $dir, "/32x32.png")),
            template_tray_png: include_bytes!(concat!("../../build_resources/", $dir, "/FluxerTrayTemplate@2x.png")),
        }
    };
}

pub fn icon_set(channel: BuildChannel) -> IconSet {
    match channel {
        BuildChannel::Stable => icon_set!("icons-stable"),
        BuildChannel::Canary => icon_set!("icons-canary"),
        BuildChannel::Development => icon_set!("icons-development"),
    }
}

/// Decodes a PNG into RGBA pixels, optionally recoloured to a flat tone
/// while keeping its alpha (monochrome tray icons).
pub fn decode_png(png: &[u8], tint: Option<[u8; 3]>) -> Option<(Vec<u8>, u32, u32)> {
    let mut rgba = image::load_from_memory(png).ok()?.to_rgba8();
    if let Some([r, g, b]) = tint {
        for pixel in rgba.pixels_mut() {
            pixel.0[0] = r;
            pixel.0[1] = g;
            pixel.0[2] = b;
        }
    }
    let (width, height) = rgba.dimensions();
    Some((rgba.into_raw(), width, height))
}

/// What a tray menu item asks the app to do.
#[derive(Clone, Debug, PartialEq)]
pub enum TrayCommand {
    ToggleWindow,
    OpenSettings,
    SetStatus(String),
    ToggleMute,
    ToggleDeafen,
    DisconnectVoice,
    ToggleCustomCss,
    CopyBuildInfo,
    Restart,
    Quit,
}

impl TrayCommand {
    pub fn from_menu_id(id: &str) -> Option<Self> {
        Some(match id {
            "toggle-window" => Self::ToggleWindow,
            "open-settings" => Self::OpenSettings,
            "toggle-mute" => Self::ToggleMute,
            "toggle-deafen" => Self::ToggleDeafen,
            "disconnect-voice" => Self::DisconnectVoice,
            "toggle-custom-css" => Self::ToggleCustomCss,
            "copy-build-info" => Self::CopyBuildInfo,
            "restart" => Self::Restart,
            "quit" => Self::Quit,
            other => {
                let status = other.strip_prefix("status:")?;
                if !STATUSES.contains(&status) {
                    return None;
                }
                Self::SetStatus(status.to_owned())
            }
        })
    }
}

const STATUSES: [&str; 4] = ["online", "idle", "dnd", "invisible"];

fn fallback_string(key: &str) -> &'static str {
    match key {
        "desktop.tray.show" => "Show {appName}",
        "desktop.tray.hide" => "Hide {appName}",
        "desktop.tray.openSettings" => "Open settings",
        "desktop.tray.status" => "Status",
        "desktop.tray.statusOnline" => "Online",
        "desktop.tray.statusIdle" => "Idle",
        "desktop.tray.statusDnd" => "Do not disturb",
        "desktop.tray.statusInvisible" => "Invisible",
        "desktop.tray.muteMic" => "Mute microphone",
        "desktop.tray.unmuteMic" => "Unmute microphone",
        "desktop.tray.deafen" => "Deafen",
        "desktop.tray.undeafen" => "Undeafen",
        "desktop.tray.disconnectFrom" => "Disconnect from {channel}",
        "desktop.tray.disconnectVoice" => "Disconnect from voice",
        "desktop.tray.copyBuildInfo" => "Copy build info",
        "desktop.tray.turnOffCustomCss" => "Turn off custom CSS",
        "desktop.tray.turnOnCustomCss" => "Turn on custom CSS",
        "desktop.tray.restart" => "Restart {appName}",
        "desktop.tray.quit" => "Quit {appName}",
        "desktop.tray.toolTipWithUnread" => "{appName} - {description}",
        _ => "",
    }
}

/// Renderer-reported state the menu reflects (`TrayRuntimeStateUpdate`).
#[derive(Default)]
pub struct TrayState {
    raw: Map<String, Value>,
}

impl TrayState {
    pub fn merge(&mut self, update: Map<String, Value>) {
        for (key, value) in update {
            self.raw.insert(key, value);
        }
    }

    fn bool(&self, key: &str) -> bool {
        self.raw.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    fn string(&self, key: &str) -> Option<&str> {
        self.raw.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
    }

    pub fn build_info(&self) -> Option<String> {
        self.string("buildInfo").map(str::to_owned)
    }
}

pub struct Tray {
    product_name: &'static str,
    icons: IconSet,
    icon: Option<TrayIcon>,
    pub state: TrayState,
    strings: Map<String, Value>,
    unread_description: Option<String>,
}

impl Tray {
    pub fn new(channel: BuildChannel) -> Self {
        Self {
            product_name: channel.product_name(),
            icons: icon_set(channel),
            icon: None,
            state: TrayState::default(),
            strings: Map::new(),
            unread_description: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.icon.is_some()
    }

    pub fn set_strings(&mut self, strings: Map<String, Value>) {
        self.strings = strings;
    }

    fn t(&self, key: &str, vars: &[(&str, &str)]) -> String {
        let template = self
            .strings
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_else(|| fallback_string(key));
        let template = if template.is_empty() { key } else { template };
        let mut text = template.replace("{appName}", self.product_name);
        for (name, value) in vars {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }

    fn icon_for(&self, behavior: &WindowBehaviorSettings, prefers_dark: Option<bool>) -> Option<Icon> {
        let (rgba, width, height) = if behavior.colored_tray_icon {
            decode_png(self.icons.colored_tray_png, None)?
        } else {
            let light = match behavior.monochrome_tray_icon_tone.as_str() {
                "light" => true,
                "dark" => false,
                // Most Linux panels are dark whatever the app theme is.
                _ => prefers_dark.unwrap_or(true),
            };
            decode_png(self.icons.template_tray_png, Some(if light { [255; 3] } else { [0x1e, 0x1f, 0x22] }))?
        };
        Icon::from_rgba(rgba, width, height).ok()
    }

    /// Creates, updates or removes the icon to match the settings.
    pub fn apply(&mut self, behavior: &WindowBehaviorSettings, prefers_dark: Option<bool>, window_visible: bool) {
        if !behavior.show_tray_icon {
            self.icon = None;
            return;
        }
        let icon = self.icon_for(behavior, prefers_dark);
        let menu = self.build_menu(window_visible);
        match &self.icon {
            Some(tray) => {
                let _ = tray.set_icon(icon);
                tray.set_menu(Some(Box::new(menu)));
            }
            None => {
                let mut builder = TrayIconBuilder::new()
                    .with_id("fluxer")
                    .with_menu(Box::new(menu))
                    .with_tooltip(self.tooltip());
                if let Some(icon) = icon {
                    builder = builder.with_icon(icon);
                }
                match builder.build() {
                    Ok(tray) => self.icon = Some(tray),
                    Err(error) => log::warn!("The tray icon could not be created: {error}"),
                }
            }
        }
    }

    pub fn refresh_menu(&self, window_visible: bool) {
        if let Some(tray) = &self.icon {
            tray.set_menu(Some(Box::new(self.build_menu(window_visible))));
        }
    }

    fn tooltip(&self) -> String {
        match &self.unread_description {
            Some(description) => self.t("desktop.tray.toolTipWithUnread", &[("description", description)]),
            None => self.product_name.to_owned(),
        }
    }

    fn build_menu(&self, window_visible: bool) -> Menu {
        let menu = Menu::new();
        let mut items: Vec<Box<dyn IsMenuItem>> = Vec::new();
        let toggle_label = if window_visible {
            self.t("desktop.tray.hide", &[])
        } else {
            self.t("desktop.tray.show", &[])
        };
        items.push(Box::new(MenuItem::with_id("toggle-window", toggle_label, true, None)));
        items.push(Box::new(MenuItem::with_id(
            "open-settings",
            self.t("desktop.tray.openSettings", &[]),
            true,
            None,
        )));
        items.push(Box::new(PredefinedMenuItem::separator()));

        let status = Submenu::new(self.t("desktop.tray.status", &[]), true);
        let current = self.state.string("presenceStatus");
        for (value, key) in [
            ("online", "desktop.tray.statusOnline"),
            ("idle", "desktop.tray.statusIdle"),
            ("dnd", "desktop.tray.statusDnd"),
            ("invisible", "desktop.tray.statusInvisible"),
        ] {
            let item = CheckMenuItem::with_id(format!("status:{value}"), self.t(key, &[]), true, current == Some(value), None);
            let _ = status.append(&item);
        }
        items.push(Box::new(status));

        if self.state.bool("voiceConnected") {
            items.push(Box::new(PredefinedMenuItem::separator()));
            let mute = if self.state.bool("selfMute") { "desktop.tray.unmuteMic" } else { "desktop.tray.muteMic" };
            let deaf = if self.state.bool("selfDeaf") { "desktop.tray.undeafen" } else { "desktop.tray.deafen" };
            items.push(Box::new(MenuItem::with_id("toggle-mute", self.t(mute, &[]), true, None)));
            items.push(Box::new(MenuItem::with_id("toggle-deafen", self.t(deaf, &[]), true, None)));
            let disconnect = match self.state.string("voiceChannelLabel") {
                Some(label) => self.t("desktop.tray.disconnectFrom", &[("channel", label)]),
                None => self.t("desktop.tray.disconnectVoice", &[]),
            };
            items.push(Box::new(MenuItem::with_id("disconnect-voice", disconnect, true, None)));
        }

        items.push(Box::new(PredefinedMenuItem::separator()));
        if let Some(off) = self.state.raw.get("customCssOff").and_then(Value::as_bool) {
            let key = if off { "desktop.tray.turnOnCustomCss" } else { "desktop.tray.turnOffCustomCss" };
            items.push(Box::new(MenuItem::with_id("toggle-custom-css", self.t(key, &[]), true, None)));
        }
        if self.state.build_info().is_some() {
            items.push(Box::new(MenuItem::with_id(
                "copy-build-info",
                self.t("desktop.tray.copyBuildInfo", &[]),
                true,
                None,
            )));
        }
        items.push(Box::new(PredefinedMenuItem::separator()));
        items.push(Box::new(MenuItem::with_id("restart", self.t("desktop.tray.restart", &[]), true, None)));
        items.push(Box::new(MenuItem::with_id("quit", self.t("desktop.tray.quit", &[]), true, None)));

        for item in &items {
            let _ = menu.append(item.as_ref());
        }
        menu
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_menu_ids() {
        assert_eq!(TrayCommand::from_menu_id("status:dnd"), Some(TrayCommand::SetStatus("dnd".into())));
        assert_eq!(TrayCommand::from_menu_id("status:away"), None);
        assert_eq!(TrayCommand::from_menu_id("quit"), Some(TrayCommand::Quit));
    }

    #[test]
    fn embedded_icons_decode() {
        for channel in [BuildChannel::Stable, BuildChannel::Canary, BuildChannel::Development] {
            let icons = icon_set(channel);
            assert!(decode_png(icons.app_png, None).is_some());
            assert!(decode_png(icons.template_tray_png, Some([255; 3])).is_some());
        }
    }
}

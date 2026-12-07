// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fluxer, natively: a Rust client drawn with iced, talking to the Fluxer
//! API and gateway directly. No web view.

mod altcha;
mod api;
mod app;
mod gateway;
mod markdown;
mod model;
mod session;
mod theme;

/// BCP 47 tag for the system locale, `en-US` when unset.
pub fn system_locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|value| !value.is_empty() && value != "C" && value != "POSIX")
        .map(|value| value.split(['.', '@']).next().unwrap_or("en_US").replace('_', "-"))
        .unwrap_or_else(|| "en-US".into())
}

fn main() -> iced::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn,cosmic_text=warn,iced_wgpu=warn,zbus=warn,tracing=warn")).init();
    iced::application(app::App::boot, app::App::update, app::App::view)
        .title(app::App::title)
        .subscription(app::App::subscription)
        .theme(theme::theme())
        .window(iced::window::Settings {
            size: iced::Size::new(1280.0, 800.0),
            min_size: Some(iced::Size::new(800.0, 560.0)),
            platform_specific: iced::window::settings::PlatformSpecific {
                application_id: "app.fluxer.FluxerNative".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .run()
}

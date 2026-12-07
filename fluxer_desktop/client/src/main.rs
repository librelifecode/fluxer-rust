// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fluxer, natively: a Rust client drawn with iced, talking to the Fluxer
//! API and gateway directly. No web view.

mod altcha;
mod api;
mod app;
mod emoji;
mod gateway;
mod markdown;
mod media;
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

const SUPPORTED_LOCALES: [&str; 43] = [
    "ar", "be", "bg", "bn", "ca", "cs", "da", "de", "el", "en-GB", "en-US", "es-ES", "es-419", "fi", "fil", "fr", "he",
    "hi", "hr", "hu", "id", "it", "ja", "ko", "lt", "lv", "nl", "no", "pl", "pt-BR", "pt-PT", "ro", "ru", "sk", "sl", "sq",
    "sv-SE", "th", "tok", "tr", "uk", "vi", "zh-CN",
];

/// The system locale mapped onto one the API accepts.
pub fn api_locale() -> String {
    supported_locale(&system_locale())
}

fn supported_locale(tag: &str) -> String {
    if tag.eq_ignore_ascii_case("zh-TW") || tag.eq_ignore_ascii_case("zh-HK") || tag.eq_ignore_ascii_case("zh-MO") {
        return "zh-TW".into();
    }
    if let Some(exact) = SUPPORTED_LOCALES.iter().find(|l| l.eq_ignore_ascii_case(tag)) {
        return (*exact).into();
    }
    let mut parts = tag.split('-');
    let language = parts.next().unwrap_or_default().to_ascii_lowercase();
    let region = parts.next().unwrap_or_default().to_ascii_uppercase();
    let mapped = match (language.as_str(), region.as_str()) {
        ("en", "GB" | "IE" | "AU" | "NZ" | "IN" | "ZA") => "en-GB",
        ("en", _) => "en-US",
        ("es", "ES") => "es-ES",
        ("es", _) => "es-419",
        ("pt", "PT") => "pt-PT",
        ("pt", _) => "pt-BR",
        ("zh", _) => "zh-CN",
        ("sv", _) => "sv-SE",
        ("nb" | "nn", _) => "no",
        (other, _) => return SUPPORTED_LOCALES.iter().find(|l| **l == other).map_or("en-US", |l| *l).into(),
    };
    mapped.into()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales_map_to_supported_ones() {
        assert_eq!(supported_locale("en-CA"), "en-US");
        assert_eq!(supported_locale("en-GB"), "en-GB");
        assert_eq!(supported_locale("en-AU"), "en-GB");
        assert_eq!(supported_locale("fr-CA"), "fr");
        assert_eq!(supported_locale("es-MX"), "es-419");
        assert_eq!(supported_locale("zh-TW"), "zh-TW");
        assert_eq!(supported_locale("nb-NO"), "no");
        assert_eq!(supported_locale("xx-YY"), "en-US");
    }
}

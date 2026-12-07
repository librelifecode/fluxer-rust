// SPDX-License-Identifier: AGPL-3.0-or-later

//! Colours and shared widget styles (a dark theme in Fluxer's spirit).

use iced::widget::{button, container, text_input};
use iced::{Background, Border, Color, Theme, color};

pub const RAIL: Color = color!(0x121214);
pub const SIDEBAR: Color = color!(0x1a1a1e);
pub const CHAT: Color = color!(0x222226);
pub const PANEL: Color = color!(0x16161a);
pub const INPUT: Color = color!(0x2c2c31);
pub const HOVER: Color = color!(0x2a2a30);
pub const SELECTED: Color = color!(0x34343b);
pub const TEXT: Color = color!(0xe6e6ea);
pub const MUTED: Color = color!(0x8d8d96);
pub const ACCENT: Color = color!(0x4641d9);
pub const LINK: Color = color!(0x6aa7ff);
pub const MENTION: Color = color!(0xc9cdfb);
pub const MENTION_BG: Color = color!(0x3c3f8a, 0.45);
pub const CODE_BG: Color = color!(0x17171b);
pub const QUOTE_BAR: Color = color!(0x4e4e57);
pub const SPOILER: Color = color!(0x3a3a40);
pub const ONLINE: Color = color!(0x3ba55d);
pub const WARNING: Color = color!(0xe0a43b);
pub const DANGER: Color = color!(0xe5484d);

pub fn theme() -> Theme {
    Theme::custom(
        "Fluxer",
        iced::theme::Palette {
            background: CHAT,
            text: TEXT,
            primary: ACCENT,
            success: ONLINE,
            warning: WARNING,
            danger: DANGER,
        },
    )
}

pub fn panel(background: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(background)),
        border: Border { radius: radius.into(), ..Border::default() },
        ..container::Style::default()
    }
}

pub fn fill(background: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style { background: Some(Background::Color(background)), text_color: Some(TEXT), ..container::Style::default() }
}

/// Sidebar rows: flat, highlighted on hover or when selected.
pub fn list_item(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let background = match (selected, status) {
            (true, _) => Some(Background::Color(SELECTED)),
            (false, button::Status::Hovered | button::Status::Pressed) => Some(Background::Color(HOVER)),
            _ => None,
        };
        button::Style {
            background,
            text_color: if selected { TEXT } else { MUTED },
            border: Border { radius: 4.0.into(), ..Border::default() },
            ..button::Style::default()
        }
    }
}

/// Server icons in the left rail.
pub fn rail_item(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if selected || hovered { ACCENT } else { SIDEBAR })),
            text_color: TEXT,
            border: Border { radius: (if selected || hovered { 14.0 } else { 24.0 }).into(), ..Border::default() },
            ..button::Style::default()
        }
    }
}

pub fn primary_button(_: &Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => color!(0x5853e6),
        button::Status::Disabled => color!(0x35337a),
        _ => ACCENT,
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color: Color::WHITE,
        border: Border { radius: 6.0.into(), ..Border::default() },
        ..button::Style::default()
    }
}

pub fn ghost_button(_: &Theme, status: button::Status) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: hovered.then_some(Background::Color(HOVER)),
        text_color: if hovered { TEXT } else { MUTED },
        border: Border { radius: 4.0.into(), ..Border::default() },
        ..button::Style::default()
    }
}

pub fn input(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let base = text_input::default(theme, status);
    text_input::Style {
        background: Background::Color(INPUT),
        border: Border { radius: 8.0.into(), width: 0.0, color: Color::TRANSPARENT },
        placeholder: MUTED,
        value: TEXT,
        ..base
    }
}

/// Reaction counters under a message; outlined when the user has reacted.
pub fn pill(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let background = if active {
            ACCENT.scale_alpha(0.28)
        } else if hovered {
            HOVER
        } else {
            INPUT
        };
        button::Style {
            background: Some(Background::Color(background)),
            text_color: TEXT,
            border: Border { radius: 8.0.into(), width: 1.0, color: if active { ACCENT } else { Color::TRANSPARENT } },
            ..button::Style::default()
        }
    }
}

/// Square cells in the emoji and GIF pickers, and composer icons.
pub fn cell(_: &Theme, status: button::Status) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: hovered.then_some(Background::Color(SELECTED)),
        text_color: if hovered { TEXT } else { MUTED },
        border: Border { radius: 6.0.into(), ..Border::default() },
        ..button::Style::default()
    }
}

/// Tabs along the top of the emoji picker.
pub fn tab(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let mut style = cell(theme, status);
        if selected {
            style.background = Some(Background::Color(SELECTED));
        }
        style
    }
}

/// Media that is still loading, or that could not be shown.
pub fn placeholder(_: &Theme) -> container::Style {
    panel(CODE_BG, 6.0)
}

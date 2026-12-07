// SPDX-License-Identifier: AGPL-3.0-or-later

//! Renders message markdown with the same parser the web app uses
//! (`fluxer_markdown_parser`), into iced widgets.

use crate::app::Message;
use crate::model::Store;
use crate::theme;
use fluxer_markdown_parser::ast::{AlertType, EmojiKind, ListItem, MentionKind, TimestampStyle};
use fluxer_markdown_parser::{EmojiContext, MarkdownParser, Node, ParserFlags};
use iced::font::{Style as FontStyle, Weight};
use iced::widget::text::Span;
use iced::widget::{Column, Row, column, container, image, rich_text, row, span, text};
use iced::{Element, Font, Length, Padding};

pub struct Context<'s> {
    pub store: &'s Store,
    pub guild_id: Option<&'s str>,
    /// The current frame of a custom emoji (`id`, `animated`), once loaded.
    pub emoji: &'s dyn Fn(&str, bool) -> Option<image::Handle>,
}

/// Custom emoji travel through the span list as links with this prefix;
/// paragraphs that hold one are laid out as a wrapping row with images.
const EMOJI_LINK: &str = "\u{1}emoji:";
const EMOJI_SIZE: f32 = 22.0;

fn emoji_link(id: &str, animated: bool, name: &str) -> String {
    format!("{EMOJI_LINK}{id}:{}:{name}", u8::from(animated))
}

fn parse_emoji_link(link: &str) -> Option<(&str, bool, &str)> {
    let rest = link.strip_prefix(EMOJI_LINK)?;
    let mut parts = rest.splitn(3, ':');
    Some((parts.next()?, parts.next()? == "1", parts.next().unwrap_or_default()))
}

#[derive(Clone, Copy, Default)]
struct Style {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    code: bool,
    spoiler: bool,
    size: Option<f32>,
    color: Option<iced::Color>,
}

type Spans = Vec<Span<'static, String>>;

pub fn parse(content: &str) -> Vec<Node> {
    let mut parser = MarkdownParser::new(ParserFlags::ALL, EmojiContext::default());
    parser.parse(content).unwrap_or_else(|_| vec![Node::Text { content: content.to_owned() }])
}

fn make_span(content: String, style: Style, link: Option<String>) -> Span<'static, String> {
    let mut font = if style.code { Font::MONOSPACE } else { Font::DEFAULT };
    if style.bold {
        font.weight = Weight::Bold;
    }
    if style.italic {
        font.style = FontStyle::Italic;
    }
    let mut out = span(content).font(font).underline(style.underline || link.is_some()).strikethrough(style.strike);
    if let Some(size) = style.size {
        out = out.size(size);
    }
    if style.code {
        out = out.background(theme::CODE_BG).padding(Padding::from([0, 3]));
    }
    if style.spoiler {
        out = out.background(theme::SPOILER).color(theme::SPOILER);
    } else if let Some(link) = link {
        out = out.color(theme::LINK).link(link);
    } else if let Some(color) = style.color {
        out = out.color(color);
    }
    out
}

fn format_timestamp(seconds: u64, style: TimestampStyle) -> String {
    use chrono::{Local, TimeZone};
    let Some(time) = Local.timestamp_opt(seconds as i64, 0).single() else {
        return seconds.to_string();
    };
    let pattern = match style {
        TimestampStyle::ShortTime => "%H:%M",
        TimestampStyle::LongTime => "%H:%M:%S",
        TimestampStyle::ShortDate => "%d/%m/%Y",
        TimestampStyle::LongDate => "%e %B %Y",
        TimestampStyle::LongDateTime => "%A, %e %B %Y %H:%M",
        TimestampStyle::RelativeTime => {
            let delta = chrono::Utc::now().timestamp() - seconds as i64;
            return relative(delta);
        }
        _ => "%e %B %Y %H:%M",
    };
    time.format(pattern).to_string()
}

fn relative(delta: i64) -> String {
    let (amount, future) = (delta.unsigned_abs(), delta < 0);
    let (value, unit) = match amount {
        0..60 => (amount, "second"),
        60..3600 => (amount / 60, "minute"),
        3600..86_400 => (amount / 3600, "hour"),
        86_400..2_592_000 => (amount / 86_400, "day"),
        2_592_000..31_536_000 => (amount / 2_592_000, "month"),
        _ => (amount / 31_536_000, "year"),
    };
    let plural = if value == 1 { "" } else { "s" };
    if future { format!("in {value} {unit}{plural}") } else { format!("{value} {unit}{plural} ago") }
}

fn inline(node: &Node, style: Style, ctx: &Context, out: &mut Spans) {
    let children = |nodes: &[Node], style: Style, out: &mut Spans| {
        for child in nodes {
            inline(child, style, ctx, out);
        }
    };
    match node {
        Node::Text { content } => out.push(make_span(content.clone(), style, None)),
        Node::Strong { children: c } => children(c, Style { bold: true, ..style }, out),
        Node::Emphasis { children: c } => children(c, Style { italic: true, ..style }, out),
        Node::Underline { children: c } => children(c, Style { underline: true, ..style }, out),
        Node::Strikethrough { children: c } => children(c, Style { strike: true, ..style }, out),
        Node::Spoiler { children: c, .. } => children(c, Style { spoiler: true, ..style }, out),
        Node::Sequence { children: c } | Node::Subtext { children: c } => children(c, style, out),
        Node::InlineCode { content } => out.push(make_span(content.clone(), Style { code: true, ..style }, None)),
        Node::CodeBlock { content, .. } => out.push(make_span(content.clone(), Style { code: true, ..style }, None)),
        Node::Link { text: label, url, .. } => {
            let start = out.len();
            match label {
                Some(label) => inline(label, style, ctx, out),
                None => out.push(make_span(url.clone(), style, None)),
            }
            let link = url.clone();
            for piece in &mut out[start..] {
                *piece = piece.clone().color(theme::LINK).underline(true).link(link.clone());
            }
        }
        Node::Mention { kind } => {
            let label = match kind {
                MentionKind::User { id } => format!("@{}", ctx.store.user_name(ctx.guild_id, id)),
                MentionKind::Channel { id } => match ctx.store.channels.get(id) {
                    Some(channel) => format!("#{}", channel.display_name()),
                    None => "#unknown-channel".into(),
                },
                MentionKind::Role { id } => {
                    let name = ctx
                        .guild_id
                        .and_then(|g| ctx.store.guilds.get(g))
                        .and_then(|g| g.roles.iter().find(|r| &r.id == id))
                        .map(|r| r.name.clone())
                        .unwrap_or_else(|| "unknown-role".into());
                    format!("@{name}")
                }
                MentionKind::Command { name, .. } => format!("/{name}"),
                MentionKind::GuildNavigation { .. } => "#channels".into(),
                MentionKind::Everyone => "@everyone".into(),
                MentionKind::Here => "@here".into(),
            };
            out.push(make_span(label, style, None).color(theme::MENTION).background(theme::MENTION_BG));
        }
        Node::Timestamp { timestamp, style: ts } => {
            out.push(make_span(format_timestamp(*timestamp, *ts), style, None).background(theme::CODE_BG));
        }
        Node::Emoji { kind } => {
            match kind {
                EmojiKind::Standard { raw, .. } => out.push(make_span(raw.clone(), style, None)),
                EmojiKind::Custom { name, id, animated } => {
                    let mut piece = make_span(format!(":{name}:"), style, None);
                    piece.link = Some(emoji_link(id, *animated, name));
                    out.push(piece);
                }
            }
        }
        // Blocks nested inside inline content: flatten to text.
        other => {
            for block in block_children(other) {
                inline(&block, style, ctx, out);
            }
        }
    }
}

fn block_children(node: &Node) -> Vec<Node> {
    match node {
        Node::Blockquote { children, .. } | Node::Heading { children, .. } | Node::Alert { children, .. } => {
            children.clone()
        }
        Node::TableCell { children } => children.clone(),
        _ => Vec::new(),
    }
}

fn is_block(node: &Node) -> bool {
    matches!(
        node,
        Node::Blockquote { .. }
            | Node::Heading { .. }
            | Node::List { .. }
            | Node::CodeBlock { .. }
            | Node::Table { .. }
            | Node::Alert { .. }
            | Node::Subtext { .. }
    ) || matches!(node, Node::Spoiler { is_block: Some(true), .. })
}

fn paragraph(spans: Spans, ctx: &Context) -> Option<Element<'static, Message>> {
    // Trim the newlines that separate paragraphs from blocks.
    let mut spans = spans;
    while let Some(first) = spans.first() {
        if first.text.trim_matches('\n').is_empty() && first.text.contains('\n') {
            spans.remove(0);
        } else {
            break;
        }
    }
    while let Some(last) = spans.last() {
        if last.text.trim_matches('\n').is_empty() && last.text.contains('\n') {
            spans.pop();
        } else {
            break;
        }
    }
    if spans.is_empty() {
        return None;
    }
    if spans.iter().any(|s| s.link.as_deref().is_some_and(|l| l.starts_with(EMOJI_LINK))) {
        return Some(flow(spans, ctx));
    }
    Some(rich_text(spans).on_link_click(Message::OpenUrl).size(15).width(Length::Fill).into())
}

/// Lays out a paragraph that holds custom emoji: one wrapping row per line,
/// words as separate text runs and emoji as images.
fn flow(spans: Spans, ctx: &Context) -> Element<'static, Message> {
    let mut lines: Vec<Vec<Element<'static, Message>>> = vec![Vec::new()];
    for piece in spans {
        if let Some((id, animated, name)) = piece.link.as_deref().and_then(parse_emoji_link) {
            let size = piece.size.map(|s| f32::from(s) * 1.1).unwrap_or(EMOJI_SIZE);
            let element: Element<'static, Message> = match (ctx.emoji)(id, animated) {
                Some(handle) => image(handle).width(size).height(size).into(),
                None => text(format!(":{name}:")).size(15).color(theme::MUTED).into(),
            };
            lines.last_mut().expect("a line").push(element);
            continue;
        }
        let content = piece.text.to_string();
        for (index, line) in content.split('\n').enumerate() {
            if index > 0 {
                lines.push(Vec::new());
            }
            let mut start = 0;
            // Words keep their trailing spaces so runs sit apart.
            for (at, c) in line.char_indices() {
                if c == ' ' {
                    let word = &line[start..at + 1];
                    let mut run = piece.clone();
                    run.text = word.to_owned().into();
                    lines.last_mut().expect("a line").push(rich_text([run]).on_link_click(Message::OpenUrl).size(15).into());
                    start = at + 1;
                }
            }
            if start < line.len() {
                let mut run = piece.clone();
                run.text = line[start..].to_owned().into();
                lines.last_mut().expect("a line").push(rich_text([run]).on_link_click(Message::OpenUrl).size(15).into());
            }
        }
    }
    let rows: Vec<Element<'static, Message>> = lines
        .into_iter()
        .map(|line| {
            if line.is_empty() {
                text(" ").size(15).into()
            } else {
                Row::with_children(line).align_y(iced::Alignment::Center).wrap().into()
            }
        })
        .collect();
    Column::with_children(rows).width(Length::Fill).into()
}

fn blocks(nodes: &[Node], style: Style, ctx: &Context) -> Vec<Element<'static, Message>> {
    let mut elements = Vec::new();
    let mut pending: Spans = Vec::new();
    for node in nodes {
        if !is_block(node) {
            inline(node, style, ctx, &mut pending);
            continue;
        }
        if let Some(p) = paragraph(std::mem::take(&mut pending), ctx) {
            elements.push(p);
        }
        elements.push(block(node, style, ctx));
    }
    if let Some(p) = paragraph(pending, ctx) {
        elements.push(p);
    }
    elements
}

fn stack(items: Vec<Element<'static, Message>>) -> Column<'static, Message> {
    Column::with_children(items).spacing(4)
}

fn block(node: &Node, style: Style, ctx: &Context) -> Element<'static, Message> {
    match node {
        Node::CodeBlock { content, language } => {
            let mut body = column![];
            if let Some(language) = language.as_deref().filter(|l| !l.is_empty()) {
                body = body.push(text(language.to_owned()).size(11).color(theme::MUTED));
            }
            body = body.push(text(content.trim_end_matches('\n').to_owned()).font(Font::MONOSPACE).size(13));
            container(body)
                .padding(8)
                .width(Length::Fill)
                .style(|_| theme::panel(theme::CODE_BG, 4.0))
                .into()
        }
        Node::Blockquote { children, .. } => quote(stack(blocks(children, style, ctx)).into(), theme::QUOTE_BAR),
        Node::Alert { alert_type, children } => {
            let (label, color) = match alert_type {
                AlertType::Note => ("Note", theme::LINK),
                AlertType::Tip => ("Tip", theme::ONLINE),
                AlertType::Important => ("Important", theme::ACCENT),
                AlertType::Warning => ("Warning", theme::WARNING),
                AlertType::Caution => ("Caution", theme::DANGER),
            };
            let mut items = vec![text(label).size(13).color(color).font(bold()).into()];
            items.extend(blocks(children, style, ctx));
            quote(stack(items).into(), color)
        }
        Node::Heading { level, children } => {
            let size = match level {
                1 => 24.0,
                2 => 20.0,
                _ => 17.0,
            };
            stack(blocks(children, Style { bold: true, size: Some(size), ..style }, ctx)).into()
        }
        Node::Subtext { children } => {
            stack(blocks(children, Style { size: Some(12.0), color: Some(theme::MUTED), ..style }, ctx)).into()
        }
        Node::List { ordered, items } => list(*ordered, items, style, ctx),
        Node::Table { header, rows, .. } => {
            let row_view = |node: &Node, header: bool| -> Element<'static, Message> {
                let Node::TableRow { cells } = node else { return text("").into() };
                let cell_style = Style { bold: header, ..style };
                let cells: Vec<Element<'static, Message>> = cells
                    .iter()
                    .map(|cell| {
                        let content = match cell {
                            Node::TableCell { children } => children.clone(),
                            other => vec![other.clone()],
                        };
                        container(stack(blocks(&content, cell_style, ctx))).width(Length::Fill).padding(4).into()
                    })
                    .collect();
                iced::widget::Row::with_children(cells).into()
            };
            let mut table = column![row_view(header, true)];
            for r in rows {
                table = table.push(row_view(r, false));
            }
            container(table).style(|_| theme::panel(theme::CODE_BG, 4.0)).padding(4).into()
        }
        Node::Spoiler { children, .. } => stack(blocks(children, Style { spoiler: true, ..style }, ctx)).into(),
        other => paragraph(
            {
                let mut spans = Vec::new();
                inline(other, style, ctx, &mut spans);
                spans
            },
            ctx,
        )
        .unwrap_or_else(|| text("").into()),
    }
}

fn list(ordered: bool, items: &[ListItem], style: Style, ctx: &Context) -> Element<'static, Message> {
    let mut out = column![].spacing(2);
    for (index, item) in items.iter().enumerate() {
        let marker = if ordered { format!("{}.", item.ordinal.unwrap_or(index + 1)) } else { "•".into() };
        out = out.push(row![
            text(marker).width(22).color(theme::MUTED),
            stack(blocks(&item.children, style, ctx)).width(Length::Fill),
        ]);
    }
    out.into()
}

fn quote(content: Element<'static, Message>, bar: iced::Color) -> Element<'static, Message> {
    row![
        container(text("")).width(4).height(Length::Fill).style(move |_| theme::panel(bar, 2.0)),
        container(content).padding(Padding::from([0, 8])).width(Length::Fill),
    ]
    .height(Length::Shrink)
    .into()
}

pub fn bold() -> Font {
    Font { weight: Weight::Bold, ..Font::DEFAULT }
}

/// The rendered body of a message.
pub fn render(content: &str, ctx: &Context) -> Element<'static, Message> {
    let nodes = parse(content);
    // Messages that are only emoji are shown large.
    let style = if crate::emoji::only_emoji(content) { Style { size: Some(44.0), ..Style::default() } } else { Style::default() };
    stack(blocks(&nodes, style, ctx)).width(Length::Fill).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_markdown() {
        let nodes = parse("hello **world**\n```rs\nfn x() {}\n```");
        assert!(nodes.iter().any(|n| matches!(n, Node::CodeBlock { .. })));
        assert!(nodes.iter().any(|n| matches!(n, Node::Strong { .. })));
    }

    #[test]
    fn emoji_links_round_trip() {
        let link = emoji_link("42", true, "party_blob");
        assert_eq!(parse_emoji_link(&link), Some(("42", true, "party_blob")));
        assert_eq!(parse_emoji_link("https://example.com"), None);
    }

    #[test]
    fn relative_times() {
        assert_eq!(relative(30), "30 seconds ago");
        assert_eq!(relative(-7200), "in 2 hours");
        assert_eq!(relative(86_400), "1 day ago");
    }
}

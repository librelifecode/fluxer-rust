// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unicode emoji data (the web app's `emojis.json`), shortcode handling and
//! the `<:name:id>` / `<a:name:id>` custom emoji syntax.

use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

const DATA: &str = include_str!("../../../fluxer_app/src/media/data/emojis.json");

pub const CATEGORIES: [(&str, &str); 8] = [
    ("people", "😀"),
    ("nature", "🐻"),
    ("food", "🍔"),
    ("activity", "⚽"),
    ("travel", "🚗"),
    ("objects", "💡"),
    ("symbols", "❤"),
    ("flags", "🏁"),
];

#[derive(Debug, Deserialize)]
pub struct Emoji {
    pub names: Vec<String>,
    pub surrogates: String,
    #[serde(default)]
    pub keywords: Vec<String>,
}

impl Emoji {
    pub fn name(&self) -> &str {
        self.names.first().map(String::as_str).unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct Data {
    categories: HashMap<String, Vec<Emoji>>,
}

struct Table {
    categories: HashMap<String, Vec<Emoji>>,
    /// Shortcode → (category, index).
    names: HashMap<String, (String, usize)>,
}

fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        let data: Data = serde_json::from_str(DATA).unwrap_or_else(|error| {
            log::warn!("Emoji data did not parse: {error}");
            Data { categories: HashMap::new() }
        });
        let mut names = HashMap::new();
        for (category, list) in &data.categories {
            for (index, emoji) in list.iter().enumerate() {
                for name in &emoji.names {
                    names.entry(name.clone()).or_insert_with(|| (category.clone(), index));
                }
            }
        }
        Table { categories: data.categories, names }
    })
}

pub fn category(name: &str) -> &'static [Emoji] {
    table().categories.get(name).map(Vec::as_slice).unwrap_or_default()
}

pub fn by_name(name: &str) -> Option<&'static Emoji> {
    let table = table();
    let (category, index) = table.names.get(name)?;
    table.categories.get(category)?.get(*index)
}

/// Emoji whose names or keywords match `query`, best matches first.
pub fn search(query: &str, limit: usize) -> Vec<&'static Emoji> {
    let query = query.trim().trim_matches(':').to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(u8, &'static Emoji)> = Vec::new();
    for (name, _) in CATEGORIES {
        for emoji in category(name) {
            let score = if emoji.names.iter().any(|n| *n == query) {
                0
            } else if emoji.names.iter().any(|n| n.starts_with(&query)) {
                1
            } else if emoji.names.iter().any(|n| n.contains(&query)) {
                2
            } else if emoji.keywords.iter().any(|k| k.starts_with(&query)) {
                3
            } else {
                continue;
            };
            scored.push((score, emoji));
        }
    }
    scored.sort_by_key(|(score, _)| *score);
    scored.into_iter().take(limit).map(|(_, emoji)| emoji).collect()
}

/// A custom emoji reference found in message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomRef {
    pub name: String,
    pub id: String,
    pub animated: bool,
    /// Byte length of the `<…>` form.
    pub len: usize,
}

/// Parses `<:name:id>` or `<a:name:id>` at the start of `text`.
pub fn custom_at(text: &str) -> Option<CustomRef> {
    let (animated, rest) = if let Some(rest) = text.strip_prefix("<a:") {
        (true, rest)
    } else {
        (false, text.strip_prefix("<:")?)
    };
    let name_end = rest.find(':')?;
    let name = &rest[..name_end];
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return None;
    }
    let after = &rest[name_end + 1..];
    let id_end = after.find('>')?;
    let id = &after[..id_end];
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let prefix = if animated { 3 } else { 2 };
    Some(CustomRef { name: name.to_owned(), id: id.to_owned(), animated, len: prefix + name_end + 1 + id_end + 1 })
}

/// Every custom emoji referenced in `text` (cheap scan, no markdown parse).
pub fn custom_refs(text: &str) -> Vec<CustomRef> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(offset) = text[at..].find('<') {
        let start = at + offset;
        match custom_at(&text[start..]) {
            Some(custom) => {
                at = start + custom.len;
                found.push(custom);
            }
            None => at = start + 1,
        }
    }
    found
}

fn is_shortcode_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+')
}

/// Turns `:name:` shortcodes into emoji before sending. `custom` resolves a
/// name to a custom emoji's `<:name:id>` form first; then the Unicode table
/// is tried. Code spans and existing `<:name:id>` forms are left alone.
pub fn replace_shortcodes(text: &str, custom: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut in_code = false;
    while let Some(c) = rest.chars().next() {
        if c == '`' {
            in_code = !in_code;
            out.push(c);
            rest = &rest[1..];
            continue;
        }
        if !in_code && c == '<' {
            if let Some(found) = custom_at(rest) {
                out.push_str(&rest[..found.len]);
                rest = &rest[found.len..];
                continue;
            }
        }
        if !in_code && c == ':' {
            let body = &rest[1..];
            let name_len = body.find(|ch: char| !is_shortcode_char(ch)).unwrap_or(body.len());
            if name_len > 0 && body[name_len..].starts_with(':') {
                let name = &body[..name_len];
                let replacement = custom(name).or_else(|| by_name(name).map(|e| e.surrogates.clone()));
                if let Some(replacement) = replacement {
                    out.push_str(&replacement);
                    rest = &body[name_len + 1..];
                    continue;
                }
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Whether `text` is nothing but emoji and whitespace (shown large).
pub fn only_emoji(text: &str) -> bool {
    let mut rest = text.trim();
    if rest.is_empty() {
        return false;
    }
    let mut count = 0;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(custom) = custom_at(rest) {
            rest = &rest[custom.len..];
        } else {
            let c = rest.chars().next().expect("not empty");
            if !is_emoji_char(c) {
                return false;
            }
            rest = &rest[c.len_utf8()..];
            if is_regional(c) {
                if let Some(pair) = rest.chars().next().filter(|n| is_regional(*n)) {
                    rest = &rest[pair.len_utf8()..];
                }
            }
            // Joiners, skin tones, variation selectors and tags ride along.
            loop {
                match rest.chars().next() {
                    Some('\u{200d}') => {
                        rest = &rest['\u{200d}'.len_utf8()..];
                        if let Some(joined) = rest.chars().next() {
                            rest = &rest[joined.len_utf8()..];
                        }
                    }
                    Some(m @ ('\u{fe0f}' | '\u{20e3}' | '\u{1f3fb}'..='\u{1f3ff}' | '\u{e0020}'..='\u{e007f}')) => {
                        rest = &rest[m.len_utf8()..];
                    }
                    _ => break,
                }
            }
        }
        count += 1;
        if count > 27 {
            return false;
        }
    }
    true
}

fn is_regional(c: char) -> bool {
    ('\u{1f1e6}'..='\u{1f1ff}').contains(&c)
}

fn is_emoji_char(c: char) -> bool {
    matches!(c,
        '\u{1f000}'..='\u{1faff}'
        | '\u{2600}'..='\u{27bf}'
        | '\u{2300}'..='\u{23ff}'
        | '\u{2b00}'..='\u{2bff}'
        | '\u{3030}' | '\u{303d}' | '\u{3297}' | '\u{3299}'
        | '\u{00a9}' | '\u{00ae}' | '\u{203c}' | '\u{2049}' | '\u{2122}' | '\u{2139}'
        | '\u{2194}'..='\u{21aa}'
        | '\u{24c2}' | '\u{25aa}'..='\u{25fe}' | '\u{2934}' | '\u{2935}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_loads() {
        assert!(category("people").len() > 100);
        assert_eq!(by_name("grinning").unwrap().surrogates, "😀");
        assert_eq!(search("grinn", 5)[0].name(), "grinning");
    }

    #[test]
    fn shortcodes_become_emoji() {
        let custom = |name: &str| (name == "blob").then(|| "<:blob:42>".to_owned());
        assert_eq!(replace_shortcodes("hi :grinning: :blob: :nope:", custom), "hi 😀 <:blob:42> :nope:");
        assert_eq!(replace_shortcodes("`:grinning:` 12:30:00", custom), "`:grinning:` 12:30:00");
        assert_eq!(replace_shortcodes("<:grinning:1> ok", custom), "<:grinning:1> ok");
    }

    #[test]
    fn custom_references() {
        let refs = custom_refs("a <:x:1> b <a:y_z:22> <:bad:> <c");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[1], CustomRef { name: "y_z".into(), id: "22".into(), animated: true, len: 10 });
    }

    #[test]
    fn emoji_only_messages() {
        assert!(only_emoji("😀"));
        assert!(only_emoji(" 😀 <:x:1> 👍🏽 ❤️ 🇬🇧 👨‍👩‍👧"));
        assert!(!only_emoji("hi 😀"));
        assert!(!only_emoji(""));
    }
}

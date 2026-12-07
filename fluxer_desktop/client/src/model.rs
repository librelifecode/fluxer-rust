// SPDX-License-Identifier: AGPL-3.0-or-later

//! Wire types (the subset this client shows) and the in-memory state the
//! gateway keeps current.

use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};

pub mod channel_type {
    pub const GUILD_TEXT: i64 = 0;
    pub const DM: i64 = 1;
    pub const GUILD_VOICE: i64 = 2;
    pub const GROUP_DM: i64 = 3;
    pub const GUILD_CATEGORY: i64 = 4;
    pub const GUILD_ANNOUNCEMENT: i64 = 5;
    pub const GUILD_STAGE_VOICE: i64 = 13;
    pub const GUILD_FORUM: i64 = 15;
    pub const GUILD_LINK: i64 = 998;
    pub const DM_PERSONAL_NOTES: i64 = 999;
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct User {
    pub id: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub bot: bool,
}

impl User {
    pub fn display_name(&self) -> &str {
        self.global_name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&self.username)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Channel {
    pub id: String,
    #[serde(rename = "type", default)]
    pub kind: i64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub guild_id: Option<String>,
    #[serde(default)]
    pub recipients: Vec<User>,
    #[serde(default)]
    pub last_message_id: Option<String>,
}

impl Channel {
    pub fn is_text(&self) -> bool {
        use channel_type::*;
        matches!(self.kind, GUILD_TEXT | GUILD_ANNOUNCEMENT | DM | GROUP_DM | DM_PERSONAL_NOTES)
    }

    pub fn is_voice(&self) -> bool {
        use channel_type::*;
        matches!(self.kind, GUILD_VOICE | GUILD_STAGE_VOICE)
    }

    pub fn is_dm(&self) -> bool {
        use channel_type::*;
        matches!(self.kind, DM | GROUP_DM | DM_PERSONAL_NOTES)
    }

    pub fn display_name(&self) -> String {
        if let Some(name) = self.name.as_deref().filter(|n| !n.is_empty()) {
            return name.to_owned();
        }
        if self.kind == channel_type::DM_PERSONAL_NOTES {
            return "Personal notes".into();
        }
        let names: Vec<&str> = self.recipients.iter().map(User::display_name).collect();
        if names.is_empty() { "Unnamed".into() } else { names.join(", ") }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Role {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub color: u32,
    #[serde(default)]
    pub position: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Member {
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub nick: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct GuildProperties {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Guild {
    pub id: String,
    #[serde(default)]
    pub properties: Option<GuildProperties>,
    /// Some payloads (GUILD_UPDATE) carry the fields at the top level.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub channels: Vec<Channel>,
    #[serde(default)]
    pub roles: Vec<Role>,
    #[serde(default)]
    pub members: Vec<Member>,
    #[serde(default)]
    pub emojis: Vec<GuildEmoji>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct GuildEmoji {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub animated: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct ReactionEmoji {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub animated: Option<bool>,
}

impl ReactionEmoji {
    /// Reactions are the same emoji when their ids match, or (for Unicode
    /// emoji, which have no id) their names do.
    pub fn same(&self, other: &ReactionEmoji) -> bool {
        match (&self.id, &other.id) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.name == other.name,
            _ => false,
        }
    }

    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Reaction {
    pub emoji: ReactionEmoji,
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub me: bool,
}

impl Guild {
    pub fn display_name(&self) -> &str {
        self.properties
            .as_ref()
            .map(|p| p.name.as_str())
            .filter(|n| !n.is_empty())
            .or(self.name.as_deref())
            .unwrap_or("Unavailable server")
    }

    pub fn icon_hash(&self) -> Option<&str> {
        self.properties.as_ref().and_then(|p| p.icon.as_deref()).or(self.icon.as_deref())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Attachment {
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub size: u64,
}

impl Attachment {
    pub fn is_image(&self) -> bool {
        self.content_type.as_deref().is_some_and(|t| t.starts_with("image/") && t != "image/svg+xml")
            || ["png", "jpg", "jpeg", "webp", "gif"]
                .iter()
                .any(|ext| self.filename.to_ascii_lowercase().ends_with(&format!(".{ext}")))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Message {
    pub id: String,
    pub channel_id: String,
    #[serde(default)]
    pub author: User,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub edited_timestamp: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub embeds: Vec<Value>,
    #[serde(default)]
    pub referenced_message: Option<Box<Message>>,
    #[serde(default)]
    pub nonce: Option<Value>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    /// Set locally while a sent message waits for the server.
    #[serde(skip)]
    pub pending: bool,
}

fn add_reaction(message: &mut Message, emoji: ReactionEmoji, mine: bool) {
    match message.reactions.iter_mut().find(|r| r.emoji.same(&emoji)) {
        Some(reaction) => {
            if mine && reaction.me {
                return;
            }
            reaction.count += 1;
            reaction.me |= mine;
        }
        None => message.reactions.push(Reaction { emoji, count: 1, me: mine }),
    }
}

fn remove_reaction(message: &mut Message, emoji: &ReactionEmoji, mine: bool) {
    let Some(index) = message.reactions.iter().position(|r| r.emoji.same(emoji)) else { return };
    let reaction = &mut message.reactions[index];
    if mine && !reaction.me {
        return;
    }
    reaction.count = reaction.count.saturating_sub(1);
    if mine {
        reaction.me = false;
    }
    if reaction.count == 0 {
        message.reactions.remove(index);
    }
}

/// Snowflake order: longer ids are newer; equal lengths compare as text.
pub fn snowflake_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Milliseconds since the Fluxer epoch encoded in a snowflake.
pub fn snowflake_millis(id: &str) -> Option<u64> {
    const FLUXER_EPOCH: u64 = 1_420_070_400_000;
    id.parse::<u64>().ok().map(|n| (n >> 22) + FLUXER_EPOCH)
}

#[derive(Default)]
pub struct ChannelMessages {
    pub messages: VecDeque<Message>,
    /// No older history remains on the server.
    pub reached_start: bool,
    pub loading: bool,
    pub loaded: bool,
}

const MAX_CACHED_MESSAGES: usize = 500;

/// Everything the UI renders, fed by READY and dispatch events.
#[derive(Default)]
pub struct Store {
    pub me: Option<User>,
    pub guild_order: Vec<String>,
    pub guilds: HashMap<String, Guild>,
    pub channels: HashMap<String, Channel>,
    pub private_channels: Vec<String>,
    pub users: HashMap<String, User>,
    pub nicknames: HashMap<(String, String), String>,
    pub member_roles: HashMap<(String, String), Vec<String>>,
    pub messages: HashMap<String, ChannelMessages>,
}

fn parse<T: for<'de> Deserialize<'de>>(value: &Value) -> Option<T> {
    match serde_json::from_value(value.clone()) {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            log::debug!("Skipped a payload that did not parse: {error}");
            None
        }
    }
}

impl Store {
    fn remember_user(&mut self, user: &User) {
        if !user.id.is_empty() {
            self.users.insert(user.id.clone(), user.clone());
        }
    }

    fn add_guild(&mut self, mut guild: Guild) {
        for channel in &mut guild.channels {
            channel.guild_id = Some(guild.id.clone());
            self.channels.insert(channel.id.clone(), channel.clone());
        }
        for member in &guild.members {
            if let Some(user) = &member.user {
                self.users.insert(user.id.clone(), user.clone());
                if let Some(nick) = member.nick.as_ref().filter(|n| !n.is_empty()) {
                    self.nicknames.insert((guild.id.clone(), user.id.clone()), nick.clone());
                }
                self.member_roles.insert((guild.id.clone(), user.id.clone()), member.roles.clone());
            }
        }
        if !self.guild_order.contains(&guild.id) {
            self.guild_order.push(guild.id.clone());
        }
        self.guilds.insert(guild.id.clone(), guild);
    }

    pub fn apply_ready(&mut self, data: &Value) {
        *self = Store::default();
        self.me = data.get("user").and_then(parse::<User>);
        for user in data.get("users").and_then(Value::as_array).into_iter().flatten() {
            if let Some(user) = parse::<User>(user) {
                self.remember_user(&user);
            }
        }
        for guild in data.get("guilds").and_then(Value::as_array).into_iter().flatten() {
            if let Some(guild) = parse::<Guild>(guild) {
                self.add_guild(guild);
            }
        }
        for channel in data.get("private_channels").and_then(Value::as_array).into_iter().flatten() {
            if let Some(channel) = parse::<Channel>(channel) {
                for user in &channel.recipients {
                    self.remember_user(user);
                }
                self.private_channels.push(channel.id.clone());
                self.channels.insert(channel.id.clone(), channel);
            }
        }
        // Guild order from the user's settings when READY carries it.
        if let Some(order) = data
            .pointer("/user_settings/guild_positions")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>())
        {
            self.guild_order.sort_by_key(|id| order.iter().position(|o| o == id).unwrap_or(usize::MAX));
        }
    }

    /// Applies a gateway dispatch. Returns the channel whose messages changed.
    pub fn apply_dispatch(&mut self, event: &str, data: &Value) -> Option<String> {
        match event {
            "READY" => self.apply_ready(data),
            "GUILD_CREATE" => {
                if let Some(guild) = parse::<Guild>(data) {
                    self.add_guild(guild);
                }
            }
            "GUILD_UPDATE" => {
                if let Some(update) = parse::<Guild>(data) {
                    if let Some(guild) = self.guilds.get_mut(&update.id) {
                        if update.properties.is_some() {
                            guild.properties = update.properties;
                        }
                        if update.name.is_some() {
                            guild.name = update.name;
                            guild.icon = update.icon;
                        }
                    }
                }
            }
            "GUILD_DELETE" => {
                if let Some(id) = data.get("id").and_then(Value::as_str) {
                    if data.get("unavailable").and_then(Value::as_bool) != Some(true) {
                        self.guilds.remove(id);
                        self.guild_order.retain(|g| g != id);
                        self.channels.retain(|_, c| c.guild_id.as_deref() != Some(id));
                    }
                }
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => {
                if let Some(channel) = parse::<Channel>(data) {
                    if channel.guild_id.is_none() && !self.private_channels.contains(&channel.id) {
                        self.private_channels.push(channel.id.clone());
                    }
                    if let Some(guild) = channel.guild_id.as_ref().and_then(|g| self.guilds.get_mut(g)) {
                        guild.channels.retain(|c| c.id != channel.id);
                        guild.channels.push(channel.clone());
                    }
                    self.channels.insert(channel.id.clone(), channel);
                }
            }
            "CHANNEL_DELETE" => {
                if let Some(id) = data.get("id").and_then(Value::as_str) {
                    if let Some(channel) = self.channels.remove(id) {
                        if let Some(guild) = channel.guild_id.as_ref().and_then(|g| self.guilds.get_mut(g)) {
                            guild.channels.retain(|c| c.id != id);
                        }
                    }
                    self.private_channels.retain(|c| c != id);
                }
            }
            "MESSAGE_CREATE" => {
                let message = parse::<Message>(data)?;
                self.remember_user(&message.author);
                let channel_id = message.channel_id.clone();
                if let Some(channel) = self.channels.get_mut(&channel_id) {
                    channel.last_message_id = Some(message.id.clone());
                }
                let entry = self.messages.entry(channel_id.clone()).or_default();
                // Replace our optimistic copy if the nonce matches.
                let nonce = message.nonce.as_ref().and_then(Value::as_str).map(str::to_owned);
                if let Some(nonce) = nonce {
                    if let Some(slot) = entry
                        .messages
                        .iter_mut()
                        .find(|m| m.pending && m.nonce.as_ref().and_then(Value::as_str) == Some(nonce.as_str()))
                    {
                        *slot = message;
                        return Some(channel_id);
                    }
                }
                if !entry.messages.iter().any(|m| m.id == message.id) {
                    entry.messages.push_back(message);
                    while entry.messages.len() > MAX_CACHED_MESSAGES {
                        entry.messages.pop_front();
                        entry.reached_start = false;
                    }
                }
                return Some(channel_id);
            }
            "MESSAGE_UPDATE" => {
                let channel_id = data.get("channel_id").and_then(Value::as_str)?.to_owned();
                let id = data.get("id").and_then(Value::as_str)?;
                let message = self.messages.get_mut(&channel_id)?.messages.iter_mut().find(|m| m.id == id)?;
                if let Some(content) = data.get("content").and_then(Value::as_str) {
                    message.content = content.to_owned();
                }
                if let Some(edited) = data.get("edited_timestamp").and_then(Value::as_str) {
                    message.edited_timestamp = Some(edited.to_owned());
                }
                if let Some(attachments) = data.get("attachments").and_then(parse::<Vec<Attachment>>) {
                    message.attachments = attachments;
                }
                if let Some(embeds) = data.get("embeds").and_then(Value::as_array) {
                    message.embeds = embeds.clone();
                }
                return Some(channel_id);
            }
            "MESSAGE_DELETE" => {
                let channel_id = data.get("channel_id").and_then(Value::as_str)?.to_owned();
                let id = data.get("id").and_then(Value::as_str)?;
                self.messages.get_mut(&channel_id)?.messages.retain(|m| m.id != id);
                return Some(channel_id);
            }
            "MESSAGE_DELETE_BULK" => {
                let channel_id = data.get("channel_id").and_then(Value::as_str)?.to_owned();
                let ids: Vec<&str> = data.get("ids")?.as_array()?.iter().filter_map(Value::as_str).collect();
                self.messages.get_mut(&channel_id)?.messages.retain(|m| !ids.contains(&m.id.as_str()));
                return Some(channel_id);
            }
            "GUILD_MEMBER_ADD" | "GUILD_MEMBER_UPDATE" => {
                if let (Some(guild_id), Some(member)) =
                    (data.get("guild_id").and_then(Value::as_str), parse::<Member>(data))
                {
                    if let Some(user) = &member.user {
                        self.remember_user(user);
                        let key = (guild_id.to_owned(), user.id.clone());
                        self.member_roles.insert(key.clone(), member.roles.clone());
                        match member.nick.filter(|n| !n.is_empty()) {
                            Some(nick) => self.nicknames.insert(key, nick),
                            None => self.nicknames.remove(&key),
                        };
                    }
                }
            }
            "TYPING_START" => {
                // Typing members may be ones the client has not seen yet.
                if let (Some(guild_id), Some(member)) =
                    (data.get("guild_id").and_then(Value::as_str), data.get("member").and_then(parse::<Member>))
                {
                    if let Some(user) = &member.user {
                        self.remember_user(user);
                        if let Some(nick) = member.nick.filter(|n| !n.is_empty()) {
                            self.nicknames.insert((guild_id.to_owned(), user.id.clone()), nick);
                        }
                    }
                }
            }
            "GUILD_EMOJIS_UPDATE" => {
                let guild_id = data.get("guild_id").and_then(Value::as_str)?;
                let emojis = data.get("emojis").and_then(parse::<Vec<GuildEmoji>>)?;
                if let Some(guild) = self.guilds.get_mut(guild_id) {
                    guild.emojis = emojis;
                }
            }
            "MESSAGE_REACTION_ADD" | "MESSAGE_REACTION_REMOVE" => {
                let channel_id = data.get("channel_id").and_then(Value::as_str)?.to_owned();
                let user_id = data.get("user_id").and_then(Value::as_str).unwrap_or_default();
                let emoji = data.get("emoji").and_then(parse::<ReactionEmoji>)?;
                let mine = self.me.as_ref().is_some_and(|me| me.id == user_id);
                let message = self.find_message_mut(&channel_id, data)?;
                if event == "MESSAGE_REACTION_ADD" {
                    add_reaction(message, emoji, mine);
                } else {
                    remove_reaction(message, &emoji, mine);
                }
                return Some(channel_id);
            }
            "MESSAGE_REACTION_ADD_MANY" => {
                let channel_id = data.get("channel_id").and_then(Value::as_str)?.to_owned();
                let me = self.me.as_ref().map(|me| me.id.clone()).unwrap_or_default();
                let entries = data.get("reactions").and_then(Value::as_array)?.clone();
                let message = self.find_message_mut(&channel_id, data)?;
                for entry in entries {
                    let Some(emoji) = entry.get("emoji").and_then(parse::<ReactionEmoji>) else { continue };
                    let mine = entry.get("user_id").and_then(Value::as_str) == Some(me.as_str());
                    add_reaction(message, emoji, mine);
                }
                return Some(channel_id);
            }
            "MESSAGE_REACTION_REMOVE_ALL" => {
                let channel_id = data.get("channel_id").and_then(Value::as_str)?.to_owned();
                self.find_message_mut(&channel_id, data)?.reactions.clear();
                return Some(channel_id);
            }
            "MESSAGE_REACTION_REMOVE_EMOJI" => {
                let channel_id = data.get("channel_id").and_then(Value::as_str)?.to_owned();
                let emoji = data.get("emoji").and_then(parse::<ReactionEmoji>)?;
                self.find_message_mut(&channel_id, data)?.reactions.retain(|r| !r.emoji.same(&emoji));
                return Some(channel_id);
            }
            "USER_UPDATE" => {
                if let Some(user) = parse::<User>(data) {
                    if self.me.as_ref().is_some_and(|me| me.id == user.id) {
                        self.me = Some(user.clone());
                    }
                    self.remember_user(&user);
                }
            }
            _ => {}
        }
        None
    }

    fn find_message_mut(&mut self, channel_id: &str, data: &Value) -> Option<&mut Message> {
        let id = data.get("message_id").and_then(Value::as_str)?;
        self.messages.get_mut(channel_id)?.messages.iter_mut().find(|m| m.id == id)
    }

    /// A custom emoji by name: the given guild's first, then any other.
    pub fn custom_emoji(&self, guild_id: Option<&str>, name: &str) -> Option<&GuildEmoji> {
        let in_guild = |id: &str| self.guilds.get(id).and_then(|g| g.emojis.iter().find(|e| e.name == name));
        guild_id
            .and_then(in_guild)
            .or_else(|| self.guild_order.iter().find_map(|id| in_guild(id)))
    }

    /// Older history fetched over REST, newest first as the API returns it.
    pub fn prepend_history(&mut self, channel_id: &str, mut older: Vec<Message>, page_size: usize) {
        let reached_start = older.len() < page_size;
        older.sort_by(|a, b| snowflake_cmp(&a.id, &b.id));
        for message in &older {
            self.remember_user(&message.author);
        }
        let entry = self.messages.entry(channel_id.to_owned()).or_default();
        let known: std::collections::HashSet<String> = entry.messages.iter().map(|m| m.id.clone()).collect();
        for message in older.into_iter().rev().filter(|m| !known.contains(&m.id)) {
            entry.messages.push_front(message);
        }
        entry.reached_start = reached_start;
        entry.loading = false;
        entry.loaded = true;
    }

    pub fn author_name(&self, guild_id: Option<&str>, user: &User) -> String {
        if let Some(guild_id) = guild_id {
            if let Some(nick) = self.nicknames.get(&(guild_id.to_owned(), user.id.clone())) {
                return nick.clone();
            }
        }
        user.display_name().to_owned()
    }

    /// The colour of the member's highest coloured role, if any.
    pub fn author_color(&self, guild_id: Option<&str>, user_id: &str) -> Option<u32> {
        let guild_id = guild_id?;
        let guild = self.guilds.get(guild_id)?;
        let roles = self.member_roles.get(&(guild_id.to_owned(), user_id.to_owned()))?;
        guild
            .roles
            .iter()
            .filter(|role| role.color != 0 && roles.contains(&role.id))
            .max_by_key(|role| role.position)
            .map(|role| role.color)
    }

    pub fn user_name(&self, guild_id: Option<&str>, id: &str) -> String {
        match self.users.get(id) {
            Some(user) => self.author_name(guild_id, user),
            None => "unknown-user".into(),
        }
    }

    /// Text channels of a guild grouped under their categories, in order.
    pub fn guild_channel_tree(&self, guild_id: &str) -> Vec<(Option<Channel>, Vec<Channel>)> {
        let Some(guild) = self.guilds.get(guild_id) else { return Vec::new() };
        let sort = |list: &mut Vec<Channel>| {
            list.sort_by(|a, b| {
                (a.is_voice(), a.position, a.id.len(), &a.id).cmp(&(b.is_voice(), b.position, b.id.len(), &b.id))
            })
        };
        let mut categories: Vec<Channel> =
            guild.channels.iter().filter(|c| c.kind == channel_type::GUILD_CATEGORY).cloned().collect();
        sort(&mut categories);
        let listed = |c: &&Channel| {
            c.kind != channel_type::GUILD_CATEGORY && c.kind != channel_type::GUILD_LINK && c.kind != channel_type::GUILD_FORUM
        };
        let mut loose: Vec<Channel> = guild
            .channels
            .iter()
            .filter(listed)
            .filter(|c| c.parent_id.as_ref().is_none_or(|p| !categories.iter().any(|cat| &cat.id == p)))
            .cloned()
            .collect();
        sort(&mut loose);
        let mut tree = vec![(None, loose)];
        for category in categories {
            let mut children: Vec<Channel> = guild
                .channels
                .iter()
                .filter(listed)
                .filter(|c| c.parent_id.as_deref() == Some(category.id.as_str()))
                .cloned()
                .collect();
            sort(&mut children);
            tree.push((Some(category), children));
        }
        tree
    }

    /// DMs, most recently active first.
    pub fn sorted_private_channels(&self) -> Vec<&Channel> {
        let mut list: Vec<&Channel> = self.private_channels.iter().filter_map(|id| self.channels.get(id)).collect();
        list.sort_by(|a, b| {
            let a = a.last_message_id.as_deref().unwrap_or(&a.id);
            let b = b.last_message_id.as_deref().unwrap_or(&b.id);
            snowflake_cmp(b, a)
        });
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ready() -> Value {
        json!({
            "user": {"id": "1", "username": "me"},
            "guilds": [{
                "id": "10",
                "properties": {"name": "Guild"},
                "channels": [
                    {"id": "20", "type": 4, "name": "Cat", "position": 0},
                    {"id": "21", "type": 0, "name": "general", "position": 1, "parent_id": "20"},
                    {"id": "22", "type": 2, "name": "voice", "position": 0, "parent_id": "20"},
                    {"id": "23", "type": 0, "name": "loose", "position": 5}
                ],
                "members": [{"user": {"id": "2", "username": "bob"}, "nick": "Bobby"}],
                "roles": []
            }],
            "private_channels": [{"id": "30", "type": 1, "recipients": [{"id": "2", "username": "bob"}]}]
        })
    }

    #[test]
    fn ready_builds_tree() {
        let mut store = Store::default();
        store.apply_ready(&ready());
        let tree = store.guild_channel_tree("10");
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].1[0].id, "23");
        let names: Vec<_> = tree[1].1.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(names, ["21", "22"]);
        assert_eq!(store.user_name(Some("10"), "2"), "Bobby");
        assert_eq!(store.channels["30"].display_name(), "bob");
    }

    #[test]
    fn messages_flow() {
        let mut store = Store::default();
        store.apply_ready(&ready());
        let pending = Message {
            id: "pending".into(),
            channel_id: "21".into(),
            nonce: Some(json!("n1")),
            pending: true,
            ..Default::default()
        };
        store.messages.entry("21".into()).or_default().messages.push_back(pending);
        store.apply_dispatch(
            "MESSAGE_CREATE",
            &json!({"id": "100", "channel_id": "21", "nonce": "n1", "content": "hi", "author": {"id": "1", "username": "me"}}),
        );
        let list = &store.messages["21"].messages;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "100");
        assert!(!list[0].pending);
        store.apply_dispatch("MESSAGE_UPDATE", &json!({"id": "100", "channel_id": "21", "content": "edited"}));
        assert_eq!(store.messages["21"].messages[0].content, "edited");
        store.apply_dispatch("MESSAGE_DELETE", &json!({"id": "100", "channel_id": "21"}));
        assert!(store.messages["21"].messages.is_empty());
    }

    #[test]
    fn reactions_follow_the_gateway() {
        let mut store = Store::default();
        store.apply_ready(&ready());
        store.apply_dispatch(
            "MESSAGE_CREATE",
            &json!({"id": "100", "channel_id": "21", "content": "hi", "author": {"id": "2", "username": "bob"}}),
        );
        let add = |user: &str| json!({"channel_id": "21", "message_id": "100", "user_id": user, "emoji": {"name": "👍"}});
        store.apply_dispatch("MESSAGE_REACTION_ADD", &add("2"));
        store.apply_dispatch("MESSAGE_REACTION_ADD", &add("1"));
        store.apply_dispatch("MESSAGE_REACTION_ADD", &add("1"));
        let reactions = &store.messages["21"].messages[0].reactions;
        assert_eq!((reactions[0].count, reactions[0].me), (2, true));
        store.apply_dispatch("MESSAGE_REACTION_REMOVE", &add("1"));
        store.apply_dispatch("MESSAGE_REACTION_REMOVE", &add("2"));
        assert!(store.messages["21"].messages[0].reactions.is_empty());
    }

    #[test]
    fn history_prepends_in_order() {
        let mut store = Store::default();
        let older = vec![
            Message { id: "5".into(), channel_id: "c".into(), ..Default::default() },
            Message { id: "4".into(), channel_id: "c".into(), ..Default::default() },
        ];
        store.prepend_history("c", older, 50);
        let ids: Vec<_> = store.messages["c"].messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["4", "5"]);
        assert!(store.messages["c"].reached_start);
    }
}

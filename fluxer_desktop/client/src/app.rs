// SPDX-License-Identifier: AGPL-3.0-or-later

//! The application: sign-in screen and the chat view (server rail, channel
//! list, messages, composer with emoji/GIF pickers and uploads).

use crate::api::{self, Client, Gif, GifFeatured, Instance, LoginOutcome, Upload};
use crate::emoji;
use crate::gateway::{self, Command as GatewayCommand};
use crate::markdown;
use crate::media::{self, Media};
use crate::model::{self, Message as ChatMessage, ReactionEmoji, Store};
use crate::session;
use crate::theme;
use iced::widget::{
    Column, Row, Space, button, center, column, container, image, mouse_area, row, rule, scrollable, stack, text,
    text_input, tooltip,
};
use iced::{Alignment, ContentFit, Element, Length, Padding, Subscription, Task};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

const COMPOSER_ID: &str = "composer";
const PICKER_SEARCH_ID: &str = "picker-search";
const GROUP_WINDOW_MS: u64 = 7 * 60 * 1000;
const TYPING_INTERVAL: Duration = Duration::from_secs(8);
/// How long someone counts as typing after their last TYPING_START.
const TYPING_TIMEOUT: Duration = Duration::from_secs(10);
const ANIMATION_FRAME: Duration = Duration::from_millis(40);
const GIF_SEARCH_DELAY: Duration = Duration::from_millis(350);
const MAX_IMAGE_WIDTH: f32 = 420.0;
const MAX_IMAGE_HEIGHT: f32 = 320.0;
const MAX_UPLOADS: usize = 10;
const PICKER_HEIGHT: f32 = 340.0;
const GIF_TILE_WIDTH: f32 = 160.0;
const MAX_GIF_RESULTS: usize = 40;

#[derive(Debug, Clone)]
pub enum Message {
    // Sign-in
    InstanceChanged(String),
    LoginChanged(String),
    PasswordChanged(String),
    CodeChanged(String),
    SubmitLogin,
    SubmitCode,
    LoginStage(&'static str),
    LoginFinished(Result<(Instance, LoginOutcome), String>),
    CancelMfa,
    // Chat
    Gateway(gateway::Event),
    SelectGuild(Option<String>),
    SelectChannel(String),
    History(String, Result<Vec<ChatMessage>, String>),
    LoadOlder,
    DraftChanged(String),
    Send,
    Sent(String, String, Result<ChatMessage, String>),
    ImageLoaded(String, Result<Media, String>),
    OpenUrl(String),
    Hover(Option<String>),
    StartEdit(String),
    EditChanged(String),
    SubmitEdit,
    CancelEdit,
    Delete(String),
    ReplyTo(String),
    CancelReply,
    ToggleReaction(String, ReactionEmoji),
    // Uploads
    PickFiles,
    FilesPicked(Vec<PathBuf>),
    FileDropped(PathBuf),
    RemoveUpload(usize),
    // Pickers
    ToggleEmojiPicker,
    ReactWith(String),
    PickerSearch(String),
    PickerTab(Tab),
    PickEmoji(Choice),
    ToggleGifPicker,
    GifSearch(String),
    GifSearchFire(u64),
    GifsLoaded(u64, Result<Vec<Gif>, String>),
    GifFeaturedLoaded(Result<GifFeatured, String>),
    SendGif(Box<Gif>),
    // Misc
    Tick,
    Escape,
    ActionFailed(String),
    DismissError,
    Logout,
    Ignore,
}

/// An emoji picked in the picker.
#[derive(Debug, Clone)]
pub enum Choice {
    Unicode(String),
    Custom { id: String, name: String, animated: bool },
}

/// Emoji picker tabs: the servers' own emoji, then Unicode categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Custom,
    Unicode(usize),
}

#[derive(Default)]
struct LoginForm {
    instance: String,
    login: String,
    password: String,
    code: String,
    mfa: Option<(Instance, String)>,
    busy: Option<&'static str>,
    error: Option<String>,
}

#[derive(Clone)]
enum ImageState {
    Loading,
    Ready(Media),
    Failed,
}

#[derive(PartialEq)]
enum Connection {
    Connecting,
    Online,
    Offline(String),
}

enum Picker {
    Emoji {
        /// Set when the pick reacts to this message instead of typing.
        reaction_for: Option<String>,
        query: String,
        tab: Tab,
    },
    Gif {
        query: String,
        seq: u64,
        results: Option<Vec<Gif>>,
        loading: bool,
    },
}

/// An image the current view wants.
struct Want {
    url: String,
    /// Message media and picker tiles, dropped when no longer shown.
    heavy: bool,
    /// Animations are scaled to fit this before they are kept in memory.
    max_side: Option<u32>,
}

struct Chat {
    client: Client,
    user_id: String,
    store: Store,
    connection: Connection,
    gateway: Option<UnboundedSender<GatewayCommand>>,
    ready: bool,
    guild: Option<String>,
    channel: Option<String>,
    last_channel: HashMap<Option<String>, String>,
    draft: String,
    images: HashMap<String, ImageState>,
    /// Drop off-screen heavy media at the next image pass.
    prune: bool,
    /// Something on screen is animated, so frames need ticking.
    animating: bool,
    /// The clock animations run on.
    started: Instant,
    subscribed: HashSet<String>,
    hovered: Option<String>,
    editing: Option<(String, String)>,
    replying: Option<String>,
    uploads: Vec<Upload>,
    picker: Option<Picker>,
    gif_featured: Option<GifFeatured>,
    gif_featured_loading: bool,
    gif_seq: u64,
    /// Channel → who is typing there and since when.
    typing: HashMap<String, Vec<(String, Instant)>>,
    last_typing: Option<(String, Instant)>,
    error: Option<String>,
}

enum Screen {
    Login(LoginForm),
    Chat(Box<Chat>),
}

pub struct App {
    http: reqwest::Client,
    screen: Screen,
}

fn login_screen(error: Option<String>, instance: Option<&str>) -> Screen {
    Screen::Login(LoginForm {
        instance: instance.unwrap_or(api::DEFAULT_INSTANCE).to_owned(),
        error,
        ..LoginForm::default()
    })
}

fn chat_screen(http: &reqwest::Client, instance: Instance, token: String, user_id: String) -> Screen {
    Screen::Chat(Box::new(Chat {
        client: Client { http: http.clone(), instance, token },
        user_id,
        store: Store::default(),
        connection: Connection::Connecting,
        gateway: None,
        ready: false,
        guild: None,
        channel: None,
        last_channel: HashMap::new(),
        draft: String::new(),
        images: HashMap::new(),
        prune: false,
        animating: false,
        started: Instant::now(),
        subscribed: HashSet::new(),
        hovered: None,
        editing: None,
        replying: None,
        uploads: Vec::new(),
        picker: None,
        gif_featured: None,
        gif_featured_loading: false,
        gif_seq: 0,
        typing: HashMap::new(),
        last_typing: None,
        error: None,
    }))
}

/// Window events the chat cares about: dropped files and Escape.
fn window_event(event: iced::Event, _status: iced::event::Status, _window: iced::window::Id) -> Option<Message> {
    use iced::keyboard::{self, key::Named};
    match event {
        iced::Event::Window(iced::window::Event::FileDropped(path)) => Some(Message::FileDropped(path)),
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key: keyboard::Key::Named(Named::Escape), .. }) => {
            Some(Message::Escape)
        }
        _ => None,
    }
}

impl App {
    pub fn boot() -> (Self, Task<Message>) {
        let http = api::http_client();
        let screen = match session::load() {
            Some(saved) => chat_screen(&http, saved.instance, saved.token, saved.user_id),
            None => login_screen(None, None),
        };
        (Self { http, screen }, Task::none())
    }

    pub fn title(&self) -> String {
        match &self.screen {
            Screen::Login(_) => "Fluxer".into(),
            Screen::Chat(chat) => match chat.channel.as_ref().and_then(|id| chat.store.channels.get(id)) {
                Some(channel) if channel.is_dm() => format!("{} - Fluxer", channel.display_name()),
                Some(channel) => format!("#{} - Fluxer", channel.display_name()),
                None => "Fluxer".into(),
            },
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        match &self.screen {
            Screen::Chat(chat) => {
                let mut subscriptions = vec![
                    gateway::subscription(gateway::Config {
                        url: chat.client.instance.gateway_url(),
                        token: chat.client.token.clone(),
                    })
                    .map(Message::Gateway),
                    iced::event::listen_with(window_event),
                ];
                if chat.animating {
                    subscriptions.push(iced::time::every(ANIMATION_FRAME).map(|_| Message::Tick));
                }
                if !chat.typing.is_empty() {
                    subscriptions.push(iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick));
                }
                Subscription::batch(subscriptions)
            }
            Screen::Login(_) => Subscription::none(),
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        if let Message::OpenUrl(url) = &message {
            open_url(url);
            return Task::none();
        }
        if let Message::Logout = message {
            if let Screen::Chat(chat) = &self.screen {
                let client = chat.client.clone();
                let instance = chat.client.instance.input.clone();
                session::clear();
                self.screen = login_screen(None, Some(&instance));
                return Task::perform(async move { client.logout().await }, |_| Message::Ignore);
            }
            return Task::none();
        }
        match &mut self.screen {
            Screen::Login(form) => {
                let (task, signed_in) = update_login(&self.http, form, message);
                if let Some((instance, token, user_id)) = signed_in {
                    session::save(&session::Saved { instance: instance.clone(), token: token.clone(), user_id: user_id.clone() });
                    self.screen = chat_screen(&self.http, instance, token, user_id);
                }
                task
            }
            Screen::Chat(chat) => {
                if let Message::Gateway(gateway::Event::AuthenticationFailed) = message {
                    session::clear();
                    let instance = chat.client.instance.input.clone();
                    self.screen =
                        login_screen(Some("Your session has expired. Sign in again.".into()), Some(&instance));
                    return Task::none();
                }
                // These change nothing an image pass would look at.
                let quiet = matches!(
                    message,
                    Message::Tick | Message::Hover(_) | Message::DraftChanged(_) | Message::EditChanged(_) | Message::Ignore
                );
                let task = chat.update(message);
                if quiet { task } else { Task::batch([task, chat.request_images()]) }
            }
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        match &self.screen {
            Screen::Login(form) => view_login(form),
            Screen::Chat(chat) => chat.view(),
        }
    }
}

fn open_url(url: &str) {
    if url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:") {
        if let Err(error) = open::that_detached(url) {
            log::warn!("Could not open {url}: {error}");
        }
    }
}

// Sign-in ----------------------------------------------------------------------

type SignedIn = Option<(Instance, String, String)>;

fn update_login(http: &reqwest::Client, form: &mut LoginForm, message: Message) -> (Task<Message>, SignedIn) {
    match message {
        Message::InstanceChanged(value) => form.instance = value,
        Message::LoginChanged(value) => form.login = value,
        Message::PasswordChanged(value) => form.password = value,
        Message::CodeChanged(value) => form.code = value,
        Message::LoginStage(stage) => form.busy = Some(stage),
        Message::CancelMfa => {
            form.mfa = None;
            form.code.clear();
            form.error = None;
        }
        Message::SubmitLogin => {
            if form.busy.is_some() {
                return (Task::none(), None);
            }
            if form.login.trim().is_empty() || form.password.is_empty() {
                form.error = Some("Enter your email or username and password.".into());
                return (Task::none(), None);
            }
            form.busy = Some("Finding the instance…");
            form.error = None;
            let (http, input, login, password) =
                (http.clone(), form.instance.clone(), form.login.clone(), form.password.clone());
            let (stage_tx, stage_rx) = iced::futures::channel::mpsc::unbounded::<Message>();
            let work = Task::perform(
                async move {
                    let instance = api::discover(&http, &input).await.map_err(|e| e.to_string())?;
                    let _ = stage_tx.unbounded_send(Message::LoginStage("Signing in…"));
                    let outcome = api::login(&http, &instance, &login, &password).await.map_err(|e| e.to_string())?;
                    Ok((instance, outcome))
                },
                Message::LoginFinished,
            );
            return (Task::batch([Task::run(stage_rx, |m| m), work]), None);
        }
        Message::SubmitCode => {
            let Some((instance, ticket)) = form.mfa.clone() else { return (Task::none(), None) };
            if form.busy.is_some() || form.code.trim().is_empty() {
                return (Task::none(), None);
            }
            form.busy = Some("Checking the code…");
            form.error = None;
            let (http, code) = (http.clone(), form.code.clone());
            return (
                Task::perform(
                    async move {
                        let outcome = api::login_totp(&http, &instance, &ticket, &code).await.map_err(|e| e.to_string())?;
                        Ok((instance, outcome))
                    },
                    Message::LoginFinished,
                ),
                None,
            );
        }
        Message::LoginFinished(result) => {
            form.busy = None;
            match result {
                Ok((instance, LoginOutcome::Signed { token, user_id })) => {
                    form.password.clear();
                    return (Task::none(), Some((instance, token, user_id)));
                }
                Ok((instance, LoginOutcome::NeedsMfa { ticket, totp })) => {
                    if totp {
                        form.mfa = Some((instance, ticket));
                        form.code.clear();
                        form.error = None;
                        return (iced::widget::operation::focus("mfa-code"), None);
                    }
                    form.error = Some(
                        "This account needs a security key or passkey to sign in, which this client does not support yet."
                            .into(),
                    );
                }
                Err(error) => form.error = Some(error),
            }
        }
        _ => {}
    }
    (Task::none(), None)
}

fn field<'a>(label: &'a str, input: Element<'a, Message>) -> Column<'a, Message> {
    column![text(label).size(12).color(theme::MUTED).font(markdown::bold()), input].spacing(6)
}

fn view_login(form: &LoginForm) -> Element<'_, Message> {
    let busy = form.busy.is_some();
    let submit_label = form.busy.unwrap_or(if form.mfa.is_some() { "Verify" } else { "Sign in" });
    let mut body = column![
        text(if form.mfa.is_some() { "Two-factor authentication" } else { "Welcome back" }).size(24).font(markdown::bold()),
        text(if form.mfa.is_some() {
            "Enter the 6-digit code from your authenticator app."
        } else {
            "Sign in to Fluxer."
        })
        .color(theme::MUTED),
    ]
    .spacing(8);

    if form.mfa.is_some() {
        body = body.push(Space::new().height(12)).push(field(
            "CODE",
            text_input("123456", &form.code)
                .id("mfa-code")
                .on_input(Message::CodeChanged)
                .on_submit(Message::SubmitCode)
                .padding(10)
                .style(theme::input)
                .into(),
        ));
    } else {
        body = body
            .push(Space::new().height(12))
            .push(field(
                "INSTANCE",
                text_input(api::DEFAULT_INSTANCE, &form.instance)
                    .on_input(Message::InstanceChanged)
                    .padding(10)
                    .style(theme::input)
                    .into(),
            ))
            .push(field(
                "EMAIL OR USERNAME",
                text_input("", &form.login)
                    .on_input(Message::LoginChanged)
                    .on_submit(Message::SubmitLogin)
                    .padding(10)
                    .style(theme::input)
                    .into(),
            ))
            .push(field(
                "PASSWORD",
                text_input("", &form.password)
                    .secure(true)
                    .on_input(Message::PasswordChanged)
                    .on_submit(Message::SubmitLogin)
                    .padding(10)
                    .style(theme::input)
                    .into(),
            ));
    }
    if let Some(error) = &form.error {
        body = body.push(text(error).color(theme::DANGER).size(14));
    }
    let submit = button(center(text(submit_label)).height(22))
        .width(Length::Fill)
        .padding(10)
        .style(theme::primary_button)
        .on_press_maybe((!busy).then_some(if form.mfa.is_some() { Message::SubmitCode } else { Message::SubmitLogin }));
    body = body.push(Space::new().height(8)).push(submit);
    if form.mfa.is_some() && !busy {
        body = body.push(button(text("Back").size(14)).style(theme::ghost_button).on_press(Message::CancelMfa));
    }
    center(
        container(body.spacing(14).width(400))
            .padding(32)
            .style(|_| theme::panel(theme::SIDEBAR, 10.0)),
    )
    .style(theme::fill(theme::RAIL))
    .into()
}


// Chat -------------------------------------------------------------------------

fn user_key(guild: &Option<String>) -> Option<String> {
    guild.clone()
}

fn custom_form(emoji: &model::GuildEmoji) -> String {
    format!("<{}:{}:{}>", if emoji.animated { "a" } else { "" }, emoji.name, emoji.id)
}

impl Chat {
    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Gateway(event) => return self.on_gateway(event),
            Message::SelectGuild(guild) => {
                self.guild = guild.clone();
                if let Some(guild_id) = &guild {
                    self.subscribe(guild_id);
                }
                let remembered = self.last_channel.get(&user_key(&guild)).cloned();
                let first = remembered.filter(|id| self.store.channels.contains_key(id)).or_else(|| self.first_channel());
                return match first {
                    Some(id) => self.open_channel(id),
                    None => {
                        self.channel = None;
                        Task::none()
                    }
                };
            }
            Message::SelectChannel(id) => return self.open_channel(id),
            Message::History(channel_id, result) => match result {
                Ok(messages) => self.store.prepend_history(&channel_id, messages, api::PAGE_SIZE),
                Err(error) => {
                    if let Some(entry) = self.store.messages.get_mut(&channel_id) {
                        entry.loading = false;
                    }
                    self.error = Some(format!("Could not load messages: {error}"));
                }
            },
            Message::LoadOlder => {
                if let Some(channel_id) = self.channel.clone() {
                    return self.load_history(channel_id, true);
                }
            }
            Message::DraftChanged(draft) => {
                self.draft = draft;
                return self.maybe_send_typing();
            }
            Message::Send => return self.send(),
            Message::Sent(channel_id, nonce, result) => {
                let entry = self.store.messages.entry(channel_id.clone()).or_default();
                let slot = entry.messages.iter().position(|m| m.pending && m.nonce.as_ref().and_then(|n| n.as_str()) == Some(nonce.as_str()));
                match result {
                    Ok(sent) => {
                        if let Some(index) = slot {
                            if entry.messages.iter().any(|m| m.id == sent.id) {
                                entry.messages.remove(index);
                            } else {
                                entry.messages[index] = sent;
                            }
                        }
                    }
                    Err(error) => {
                        if let Some(index) = slot {
                            entry.messages.remove(index);
                        }
                        self.error = Some(format!("Message not sent: {error}"));
                    }
                }
            }
            Message::ImageLoaded(url, result) => {
                let state = match result {
                    Ok(media) => ImageState::Ready(media),
                    Err(error) => {
                        log::debug!("Image {url} failed: {error}");
                        ImageState::Failed
                    }
                };
                self.images.insert(url, state);
            }
            Message::Hover(id) => self.hovered = id,
            Message::StartEdit(id) => {
                let content = self.current_messages().find(|m| m.id == id).map(|m| m.content.clone());
                if let Some(content) = content {
                    self.editing = Some((id, content));
                    return iced::widget::operation::focus("edit-input");
                }
            }
            Message::EditChanged(value) => {
                if let Some((_, draft)) = &mut self.editing {
                    *draft = value;
                }
            }
            Message::CancelEdit => self.editing = None,
            Message::SubmitEdit => {
                let (Some((id, content)), Some(channel_id)) = (self.editing.take(), self.channel.clone()) else {
                    return Task::none();
                };
                let content = self.expand_shortcodes(&content);
                let client = self.client.clone();
                return Task::perform(
                    async move { client.edit_message(&channel_id, &id, &content).await },
                    |result| match result {
                        Ok(()) => Message::Ignore,
                        Err(error) => Message::ActionFailed(format!("Edit failed: {error}")),
                    },
                );
            }
            Message::Delete(id) => {
                let Some(channel_id) = self.channel.clone() else { return Task::none() };
                let client = self.client.clone();
                return Task::perform(
                    async move { client.delete_message(&channel_id, &id).await },
                    |result| match result {
                        Ok(()) => Message::Ignore,
                        Err(error) => Message::ActionFailed(format!("Delete failed: {error}")),
                    },
                );
            }
            Message::ReplyTo(id) => {
                self.replying = Some(id);
                return iced::widget::operation::focus(COMPOSER_ID);
            }
            Message::CancelReply => self.replying = None,
            Message::ToggleReaction(message_id, emoji) => {
                let mine = self
                    .current_messages()
                    .find(|m| m.id == message_id)
                    .and_then(|m| m.reactions.iter().find(|r| r.emoji.same(&emoji)))
                    .is_some_and(|r| r.me);
                return self.react(message_id, emoji, !mine);
            }
            Message::PickFiles => {
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Attach files")
                            .pick_files()
                            .await
                            .map(|files| files.into_iter().map(|f| f.path().to_path_buf()).collect())
                            .unwrap_or_default()
                    },
                    Message::FilesPicked,
                );
            }
            Message::FilesPicked(paths) => {
                for path in paths {
                    self.add_upload(path);
                }
                return iced::widget::operation::focus(COMPOSER_ID);
            }
            Message::FileDropped(path) => {
                if self.channel.is_some() {
                    self.add_upload(path);
                }
            }
            Message::RemoveUpload(index) => {
                if index < self.uploads.len() {
                    self.uploads.remove(index);
                }
            }
            Message::ToggleEmojiPicker => {
                if matches!(self.picker, Some(Picker::Emoji { reaction_for: None, .. })) {
                    return self.close_picker();
                }
                return self.open_emoji_picker(None);
            }
            Message::ReactWith(message_id) => return self.open_emoji_picker(Some(message_id)),
            Message::PickerSearch(value) => {
                if let Some(Picker::Emoji { query, .. }) = &mut self.picker {
                    *query = value;
                }
            }
            Message::PickerTab(new_tab) => {
                if let Some(Picker::Emoji { tab, query, .. }) = &mut self.picker {
                    *tab = new_tab;
                    query.clear();
                }
            }
            Message::PickEmoji(choice) => {
                let reaction_for = match &self.picker {
                    Some(Picker::Emoji { reaction_for, .. }) => reaction_for.clone(),
                    _ => None,
                };
                let close = self.close_picker();
                return match reaction_for {
                    Some(message_id) => {
                        let emoji = match choice {
                            Choice::Unicode(raw) => ReactionEmoji { name: Some(raw), ..Default::default() },
                            Choice::Custom { id, name, animated } => {
                                ReactionEmoji { id: Some(id), name: Some(name), animated: Some(animated) }
                            }
                        };
                        Task::batch([close, self.react(message_id, emoji, true)])
                    }
                    None => {
                        let insert = match choice {
                            Choice::Unicode(raw) => raw,
                            Choice::Custom { name, .. } => format!(":{name}:"),
                        };
                        if !self.draft.is_empty() && !self.draft.ends_with(' ') {
                            self.draft.push(' ');
                        }
                        self.draft.push_str(&insert);
                        close
                    }
                };
            }
            Message::ToggleGifPicker => {
                if matches!(self.picker, Some(Picker::Gif { .. })) {
                    return self.close_picker();
                }
                self.picker = Some(Picker::Gif { query: String::new(), seq: self.gif_seq, results: None, loading: false });
                let focus = iced::widget::operation::focus(PICKER_SEARCH_ID);
                if self.gif_featured.is_some() || self.gif_featured_loading {
                    return focus;
                }
                self.gif_featured_loading = true;
                let client = self.client.clone();
                return Task::batch([
                    focus,
                    Task::perform(async move { client.gifs_featured().await.map_err(|e| e.to_string()) }, Message::GifFeaturedLoaded),
                ]);
            }
            Message::GifFeaturedLoaded(result) => {
                self.gif_featured_loading = false;
                match result {
                    Ok(featured) => self.gif_featured = Some(featured),
                    Err(error) => self.error = Some(format!("Could not load GIFs: {error}")),
                }
            }
            Message::GifSearch(value) => {
                self.gif_seq += 1;
                let seq = self.gif_seq;
                if let Some(Picker::Gif { query, seq: current, results, loading }) = &mut self.picker {
                    *query = value.clone();
                    *current = seq;
                    if value.trim().is_empty() {
                        *results = None;
                        *loading = false;
                        return Task::none();
                    }
                    *loading = true;
                    return Task::perform(tokio::time::sleep(GIF_SEARCH_DELAY), move |_| Message::GifSearchFire(seq));
                }
            }
            Message::GifSearchFire(seq) => {
                let Some(Picker::Gif { query, seq: current, .. }) = &self.picker else { return Task::none() };
                if *current != seq {
                    return Task::none();
                }
                let (client, query) = (self.client.clone(), query.trim().to_owned());
                return Task::perform(
                    async move {
                        let result = if query.eq_ignore_ascii_case("trending") {
                            client.gifs_trending().await
                        } else {
                            client.gifs_search(&query).await
                        };
                        (seq, result.map_err(|e| e.to_string()))
                    },
                    |(seq, result)| Message::GifsLoaded(seq, result),
                );
            }
            Message::GifsLoaded(seq, result) => {
                if let Some(Picker::Gif { seq: current, results, loading, .. }) = &mut self.picker {
                    if *current == seq {
                        *loading = false;
                        match result {
                            Ok(mut gifs) => {
                                gifs.truncate(MAX_GIF_RESULTS);
                                *results = Some(gifs);
                            }
                            Err(error) => self.error = Some(format!("GIF search failed: {error}")),
                        }
                    }
                }
            }
            Message::SendGif(gif) => {
                let query = match &self.picker {
                    Some(Picker::Gif { query, .. }) => query.clone(),
                    _ => String::new(),
                };
                let close = self.close_picker();
                let client = self.client.clone();
                let id = gif.id.clone();
                let share = Task::perform(async move { client.gif_register_share(&id, &query).await }, |_| Message::Ignore);
                let send = self.send_content(gif.url.clone(), Vec::new());
                return Task::batch([close, share, send]);
            }
            Message::Tick => {
                let now = Instant::now();
                self.typing.retain(|_, people| {
                    people.retain(|(_, since)| now.duration_since(*since) < TYPING_TIMEOUT);
                    !people.is_empty()
                });
            }
            Message::Escape => {
                if self.picker.is_some() {
                    return self.close_picker();
                } else if self.editing.is_some() {
                    self.editing = None;
                } else if self.replying.is_some() {
                    self.replying = None;
                }
            }
            Message::ActionFailed(error) => self.error = Some(error),
            Message::DismissError => self.error = None,
            _ => {}
        }
        Task::none()
    }

    fn on_gateway(&mut self, event: gateway::Event) -> Task<Message> {
        match event {
            gateway::Event::Connected(sender) => {
                self.connection = Connection::Online;
                self.gateway = Some(sender);
                // Subscriptions are per connection.
                self.subscribed.clear();
                if let Some(guild) = self.guild.clone() {
                    self.subscribe(&guild);
                }
            }
            gateway::Event::Disconnected(reason) => {
                log::info!("Gateway disconnected: {reason}");
                self.connection = Connection::Offline(reason);
                self.gateway = None;
            }
            gateway::Event::AuthenticationFailed => {}
            gateway::Event::Dispatch(name, data) => {
                let first_ready = name == "READY" && !self.ready;
                self.store.apply_dispatch(&name, &data);
                match name.as_str() {
                    "READY" => {
                        self.ready = true;
                        self.connection = Connection::Online;
                        // Channels already open need their history again
                        // after a full reconnect.
                        for entry in self.store.messages.values_mut() {
                            entry.loaded = false;
                        }
                        if first_ready {
                            let first = self.first_channel();
                            if let Some(id) = first {
                                return self.open_channel(id);
                            }
                        } else if let Some(id) = self.channel.clone() {
                            return self.load_history(id, false);
                        }
                    }
                    "TYPING_START" => {
                        let channel = data.get("channel_id").and_then(Value::as_str);
                        let user = data.get("user_id").and_then(Value::as_str);
                        if let (Some(channel), Some(user)) = (channel, user) {
                            if user != self.user_id {
                                let people = self.typing.entry(channel.to_owned()).or_default();
                                people.retain(|(id, _)| id != user);
                                people.push((user.to_owned(), Instant::now()));
                            }
                        }
                    }
                    "MESSAGE_CREATE" => {
                        let channel = data.get("channel_id").and_then(Value::as_str);
                        let author = data.pointer("/author/id").and_then(Value::as_str);
                        if let (Some(channel), Some(author)) = (channel, author) {
                            if let Some(people) = self.typing.get_mut(channel) {
                                people.retain(|(id, _)| id != author);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Task::none()
    }

    fn subscribe(&mut self, guild_id: &str) {
        if self.subscribed.contains(guild_id) {
            return;
        }
        if let Some(gateway) = &self.gateway {
            if gateway.send(GatewayCommand::SubscribeGuild(guild_id.to_owned())).is_ok() {
                self.subscribed.insert(guild_id.to_owned());
            }
        }
    }

    fn first_channel(&self) -> Option<String> {
        match &self.guild {
            Some(guild_id) => self
                .store
                .guild_channel_tree(guild_id)
                .into_iter()
                .flat_map(|(_, channels)| channels)
                .find(|c| c.is_text())
                .map(|c| c.id),
            None => self.store.sorted_private_channels().first().map(|c| c.id.clone()),
        }
    }

    fn open_channel(&mut self, id: String) -> Task<Message> {
        let Some(channel) = self.store.channels.get(&id) else { return Task::none() };
        if !channel.is_text() {
            return Task::none();
        }
        let guild = channel.guild_id.clone();
        self.guild = guild.clone();
        self.last_channel.insert(user_key(&guild), id.clone());
        if self.channel.as_deref() != Some(id.as_str()) {
            self.draft.clear();
            self.uploads.clear();
            self.replying = None;
            self.picker = None;
            self.prune = true;
        }
        self.channel = Some(id.clone());
        self.editing = None;
        let loaded = self.store.messages.get(&id).is_some_and(|m| m.loaded || m.loading);
        let history = if loaded { Task::none() } else { self.load_history(id, false) };
        Task::batch([history, iced::widget::operation::focus(COMPOSER_ID)])
    }

    fn load_history(&mut self, channel_id: String, older: bool) -> Task<Message> {
        let entry = self.store.messages.entry(channel_id.clone()).or_default();
        if entry.loading || (older && entry.reached_start) {
            return Task::none();
        }
        entry.loading = true;
        let before = if older { entry.messages.front().map(|m| m.id.clone()) } else { None };
        if !older {
            entry.messages.clear();
        }
        let client = self.client.clone();
        Task::perform(
            async move {
                let result = client.messages(&channel_id, before.as_deref()).await.map_err(|e| e.to_string());
                (channel_id, result)
            },
            |(channel_id, result)| Message::History(channel_id, result),
        )
    }

    fn maybe_send_typing(&mut self) -> Task<Message> {
        let Some(channel_id) = self.channel.clone() else { return Task::none() };
        if self.draft.trim().is_empty() {
            return Task::none();
        }
        if let Some((last_channel, at)) = &self.last_typing {
            if *last_channel == channel_id && at.elapsed() < TYPING_INTERVAL {
                return Task::none();
            }
        }
        self.last_typing = Some((channel_id.clone(), Instant::now()));
        let client = self.client.clone();
        Task::perform(async move { client.typing(&channel_id).await }, |_| Message::Ignore)
    }

    /// `:name:` → the server's custom emoji, else the Unicode emoji.
    fn expand_shortcodes(&self, content: &str) -> String {
        let guild = self.guild.as_deref();
        emoji::replace_shortcodes(content, |name| self.store.custom_emoji(guild, name).map(custom_form))
    }

    fn send(&mut self) -> Task<Message> {
        let content = self.expand_shortcodes(self.draft.trim());
        if content.is_empty() && self.uploads.is_empty() {
            return Task::none();
        }
        if content.chars().count() > 4000 {
            self.error = Some("Messages can be at most 4000 characters.".into());
            return Task::none();
        }
        self.draft.clear();
        let uploads = std::mem::take(&mut self.uploads);
        self.send_content(content, uploads)
    }

    /// Sends a message (with the reply and files, if any), showing it at
    /// once as pending.
    fn send_content(&mut self, content: String, uploads: Vec<Upload>) -> Task<Message> {
        let Some(channel_id) = self.channel.clone() else { return Task::none() };
        self.last_typing = None;
        let nonce = format!("{}", rand::random::<u64>() >> 1);
        let me = self.store.me.clone().unwrap_or_else(|| model::User { id: self.user_id.clone(), ..Default::default() });
        let replied = self.replying.take().and_then(|id| self.current_messages().find(|m| m.id == id).cloned());
        let reply = replied.as_ref().map(|m| api::Reply {
            message_id: m.id.clone(),
            channel_id: m.channel_id.clone(),
            guild_id: self.guild.clone(),
        });
        let pending = ChatMessage {
            id: format!("pending-{nonce}"),
            channel_id: channel_id.clone(),
            author: me,
            content: content.clone(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            nonce: Some(Value::String(nonce.clone())),
            referenced_message: replied.map(Box::new),
            attachments: uploads
                .iter()
                .map(|u| model::Attachment {
                    filename: u.filename.clone(),
                    content_type: Some(u.content_type.clone()),
                    size: u.size,
                    ..Default::default()
                })
                .collect(),
            pending: true,
            ..Default::default()
        };
        self.store.messages.entry(channel_id.clone()).or_default().messages.push_back(pending);
        let client = self.client.clone();
        Task::perform(
            async move {
                let result = client
                    .send_message(&channel_id, &content, &nonce, reply.as_ref(), &uploads)
                    .await
                    .map_err(|e| e.to_string());
                (channel_id, nonce, result)
            },
            |(channel_id, nonce, result)| Message::Sent(channel_id, nonce, result),
        )
    }

    fn react(&mut self, message_id: String, emoji: ReactionEmoji, add: bool) -> Task<Message> {
        let Some(channel_id) = self.channel.clone() else { return Task::none() };
        let path = api::reaction_path(emoji.name(), emoji.id.as_deref());
        let client = self.client.clone();
        Task::perform(
            async move { client.set_reaction(&channel_id, &message_id, &path, add).await },
            |result| match result {
                Ok(()) => Message::Ignore,
                Err(error) => Message::ActionFailed(format!("Reaction failed: {error}")),
            },
        )
    }

    fn add_upload(&mut self, path: PathBuf) {
        if self.uploads.len() >= MAX_UPLOADS {
            self.error = Some(format!("A message can carry at most {MAX_UPLOADS} files."));
            return;
        }
        match Upload::from_path(path) {
            Ok(upload) if upload.size > api::MAX_UPLOAD_BYTES => {
                self.error = Some(format!("{} is too large to upload.", upload.filename));
            }
            Ok(upload) => self.uploads.push(upload),
            Err(error) => self.error = Some(format!("Could not attach the file: {error}")),
        }
    }

    fn open_emoji_picker(&mut self, reaction_for: Option<String>) -> Task<Message> {
        let tab = if self.picker_emojis().is_empty() { Tab::Unicode(0) } else { Tab::Custom };
        self.picker = Some(Picker::Emoji { reaction_for, query: String::new(), tab });
        iced::widget::operation::focus(PICKER_SEARCH_ID)
    }

    fn close_picker(&mut self) -> Task<Message> {
        if matches!(self.picker.take(), Some(Picker::Gif { .. })) {
            self.prune = true;
        }
        iced::widget::operation::focus(COMPOSER_ID)
    }

    /// Custom emoji offered in the picker: this server's first.
    fn picker_emojis(&self) -> Vec<&model::GuildEmoji> {
        let mut order: Vec<&String> = Vec::new();
        if let Some(guild) = &self.guild {
            order.push(guild);
        }
        order.extend(self.store.guild_order.iter().filter(|g| Some(*g) != self.guild.as_ref()));
        order
            .into_iter()
            .filter_map(|id| self.store.guilds.get(id))
            .flat_map(|g| g.emojis.iter())
            .collect()
    }

    fn current_messages(&self) -> impl Iterator<Item = &ChatMessage> {
        self.channel.as_ref().and_then(|id| self.store.messages.get(id)).into_iter().flat_map(|m| m.messages.iter())
    }

    fn avatar_url(&self, user: &model::User) -> Option<String> {
        self.client.instance.avatar_url(&user.id, user.avatar.as_deref()?, 80)
    }

    /// The freshest copy of a user (DM recipient lists can be stale).
    fn user<'a>(&'a self, user: &'a model::User) -> &'a model::User {
        self.store.users.get(&user.id).unwrap_or(user)
    }

    fn emoji_url(&self, id: &str, animated: bool) -> Option<String> {
        self.client.instance.emoji_url(id, animated)
    }
}

// Images -----------------------------------------------------------------------

/// A media URL from an embed's `image`/`thumbnail`/`video` object, with its
/// size, preferring the proxied copy.
fn embed_media(value: Option<&Value>) -> Option<(String, f32, f32)> {
    let value = value?;
    let original = value.get("url").and_then(Value::as_str)?;
    let url = value.get("proxy_url").and_then(Value::as_str).filter(|u| !u.is_empty()).unwrap_or(original);
    let width = value.get("width").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let height = value.get("height").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    Some((url.to_owned(), width, height))
}

fn embed_kind(embed: &Value) -> &str {
    embed.get("type").and_then(Value::as_str).unwrap_or("rich")
}

/// The picture an embed shows on its own (GIFs and plain images), and its
/// display size.
fn embed_picture(embed: &Value) -> Option<(String, f32, f32)> {
    match embed_kind(embed) {
        "gifv" => {
            let (url, w, h) = embed_media(embed.get("thumbnail")).or_else(|| embed_media(embed.get("image")))?;
            let (vw, vh) = embed_media(embed.get("video")).map(|(_, w, h)| (w, h)).unwrap_or((w, h));
            Some((api::animated_proxy_url(&url), if vw > 0.0 { vw } else { w }, if vh > 0.0 { vh } else { h }))
        }
        "image" => {
            let (url, w, h) = embed_media(embed.get("image")).or_else(|| embed_media(embed.get("thumbnail")))?;
            Some((api::animated_proxy_url(&url), w, h))
        }
        _ => None,
    }
}

/// Scales `(w, h)` down to fit the box, keeping the aspect ratio.
fn fit(width: f32, height: f32, max_width: f32, max_height: f32) -> (f32, f32) {
    let (width, height) = (if width > 0.0 { width } else { 400.0 }, if height > 0.0 { height } else { 300.0 });
    let scale = (max_width / width).min(max_height / height).min(1.0);
    ((width * scale).max(1.0), (height * scale).max(1.0))
}

fn attachment_url(attachment: &model::Attachment) -> String {
    let url = attachment.proxy_url.clone().unwrap_or_else(|| attachment.url.clone());
    let animated = attachment.content_type.as_deref().is_some_and(|t| t == "image/gif" || t == "image/webp")
        || attachment.filename.to_ascii_lowercase().ends_with(".gif");
    if animated && !url.is_empty() { api::animated_proxy_url(&url) } else { url }
}

impl Chat {
    fn wanted_images(&self) -> Vec<Want> {
        let mut wanted = Vec::new();
        let light = |url: String| Want { url, heavy: false, max_side: Some(96) };
        let heavy = |url: String, max: u32| Want { url, heavy: true, max_side: Some(max) };
        for guild_id in &self.store.guild_order {
            if let Some(guild) = self.store.guilds.get(guild_id) {
                if let Some(url) = guild.icon_hash().and_then(|h| self.client.instance.guild_icon_url(guild_id, h, 96)) {
                    wanted.push(light(url));
                }
            }
        }
        if let Some(url) = self.store.me.as_ref().and_then(|me| self.avatar_url(me)) {
            wanted.push(light(url));
        }
        if self.guild.is_none() {
            for channel in self.store.sorted_private_channels() {
                if let Some(url) = channel.recipients.first().and_then(|u| self.avatar_url(self.user(u))) {
                    wanted.push(light(url));
                }
            }
        }
        for message in self.current_messages() {
            if let Some(url) = self.avatar_url(&message.author) {
                wanted.push(light(url));
            }
            for custom in emoji::custom_refs(&message.content) {
                if let Some(url) = self.emoji_url(&custom.id, custom.animated) {
                    wanted.push(light(url));
                }
            }
            for reaction in &message.reactions {
                if let Some(id) = &reaction.emoji.id {
                    if let Some(url) = self.emoji_url(id, reaction.emoji.animated.unwrap_or(false)) {
                        wanted.push(light(url));
                    }
                }
            }
            for attachment in message.attachments.iter().filter(|a| a.is_image() && !a.url.is_empty()) {
                wanted.push(heavy(attachment_url(attachment), 640));
            }
            for embed in &message.embeds {
                if let Some((url, _, _)) = embed_picture(embed) {
                    wanted.push(heavy(url, 640));
                } else if let Some((url, _, _)) = embed_media(embed.get("image")).or_else(|| embed_media(embed.get("thumbnail"))) {
                    wanted.push(heavy(url, 640));
                }
            }
        }
        match &self.picker {
            Some(Picker::Emoji { query, tab, .. }) => {
                let query = query.trim().to_lowercase();
                for emoji in self.picker_emojis() {
                    let shown = if query.is_empty() { *tab == Tab::Custom } else { emoji.name.to_lowercase().contains(&query) };
                    if shown {
                        if let Some(url) = self.emoji_url(&emoji.id, emoji.animated) {
                            wanted.push(light(url));
                        }
                    }
                }
            }
            Some(Picker::Gif { results: Some(gifs), .. }) => {
                for gif in gifs {
                    wanted.push(heavy(gif.preview().0, GIF_TILE_WIDTH as u32));
                }
            }
            Some(Picker::Gif { results: None, .. }) => {
                for category in self.gif_featured.iter().flat_map(|f| f.categories.iter()) {
                    let url = if category.proxy_src.is_empty() { category.src.clone() } else { category.proxy_src.clone() };
                    if !url.is_empty() {
                        wanted.push(heavy(url, GIF_TILE_WIDTH as u32));
                    }
                }
            }
            None => {}
        }
        wanted
    }

    /// Starts downloads for images the current view shows, drops heavy
    /// media that went off screen, and works out whether to animate.
    fn request_images(&mut self) -> Task<Message> {
        let wanted = self.wanted_images();
        if self.prune {
            self.prune = false;
            let keep: HashSet<&str> = wanted.iter().map(|w| w.url.as_str()).collect();
            let before = self.images.len();
            self.images.retain(|url, state| {
                keep.contains(url.as_str()) || !matches!(state, ImageState::Ready(media) if media.is_animated() || is_content_url(url))
            });
            log::debug!("Dropped {} cached images", before - self.images.len());
        }
        self.animating = wanted
            .iter()
            .any(|w| matches!(self.images.get(&w.url), Some(ImageState::Ready(media)) if media.is_animated()));
        let mut tasks = Vec::new();
        for want in wanted {
            if self.images.contains_key(&want.url) {
                continue;
            }
            self.images.insert(want.url.clone(), ImageState::Loading);
            let http = self.client.http.clone();
            let (url, max_side, heavy) = (want.url, want.max_side, want.heavy);
            tasks.push(Task::perform(
                async move {
                    let result = async {
                        let bytes = Client::fetch_bytes(http, url.clone()).await?;
                        tokio::task::spawn_blocking(move || media::decode(bytes, max_side)).await?
                    }
                    .await
                    .map_err(|e| e.to_string());
                    if heavy {
                        log::debug!("Loaded {url}");
                    }
                    (url, result)
                },
                |(url, result)| Message::ImageLoaded(url, result),
            ));
        }
        Task::batch(tasks)
    }

    /// The current frame of a loaded image.
    fn image(&self, url: Option<&String>) -> Option<image::Handle> {
        match self.images.get(url?)? {
            ImageState::Ready(media) => Some(media.frame(self.started.elapsed())),
            _ => None,
        }
    }

    fn custom_emoji_image(&self, id: &str, animated: bool) -> Option<image::Handle> {
        self.image(self.emoji_url(id, animated).as_ref())
    }

    // Views --------------------------------------------------------------------

    fn view(&self) -> Element<'_, Message> {
        let body = row![self.view_rail(), self.view_sidebar(), self.view_main()].height(Length::Fill);
        container(body).style(theme::fill(theme::CHAT)).into()
    }

    /// A round avatar, or initials when there is no picture yet.
    fn avatar(&self, user: Option<&model::User>, fallback: &str, size: f32) -> Element<'static, Message> {
        let handle = user.and_then(|u| self.image(self.avatar_url(self.user(u)).as_ref()));
        match handle {
            Some(handle) => image(handle).width(size).height(size).border_radius(size / 2.0).into(),
            None => container(center(text(initials(fallback)).size(size * 0.36)))
                .width(size)
                .height(size)
                .style(move |_| theme::panel(theme::ACCENT, size / 2.0))
                .into(),
        }
    }

    fn view_rail(&self) -> Element<'_, Message> {
        let mut rail = column![].spacing(8).padding(Padding::from([12, 12])).align_x(Alignment::Center);
        let home = button(center(text("✉").size(20)))
            .width(48)
            .height(48)
            .style(theme::rail_item(self.guild.is_none()))
            .on_press(Message::SelectGuild(None));
        rail = rail.push(home).push(container(rule::horizontal(2)).width(32));
        for guild_id in &self.store.guild_order {
            let Some(guild) = self.store.guilds.get(guild_id) else { continue };
            let selected = self.guild.as_deref() == Some(guild_id.as_str());
            let icon_url = guild.icon_hash().and_then(|h| self.client.instance.guild_icon_url(guild_id, h, 96));
            let content: Element<'_, Message> = match self.image(icon_url.as_ref()) {
                Some(handle) => image(handle).width(48).height(48).border_radius(if selected { 14.0 } else { 24.0 }).into(),
                None => center(text(initials(guild.display_name())).size(15)).into(),
            };
            let item = button(content)
                .width(48)
                .height(48)
                .padding(0)
                .style(theme::rail_item(selected))
                .on_press(Message::SelectGuild(Some(guild_id.clone())));
            rail = rail.push(tooltip(item, text(guild.display_name()).size(13), tooltip::Position::Right).style(|_| theme::panel(theme::PANEL, 4.0)).padding(6));
        }
        container(scrollable(rail).direction(scrollable::Direction::Vertical(scrollable::Scrollbar::hidden())))
            .width(72)
            .height(Length::Fill)
            .style(theme::fill(theme::RAIL))
            .into()
    }

    fn channel_button<'a>(&self, label: String, id: &str, enabled: bool) -> Element<'a, Message> {
        let selected = self.channel.as_deref() == Some(id);
        let mut item = button(text(label).size(15).wrapping(text::Wrapping::None))
            .width(Length::Fill)
            .padding(Padding::from([5, 8]))
            .style(theme::list_item(selected));
        if enabled {
            item = item.on_press(Message::SelectChannel(id.to_owned()));
        }
        item.into()
    }

    fn dm_button(&self, channel: &model::Channel) -> Element<'_, Message> {
        let selected = self.channel.as_deref() == Some(channel.id.as_str());
        let name = channel.display_name();
        let group = channel.kind == model::channel_type::GROUP_DM;
        let avatar = self.avatar(if group { None } else { channel.recipients.first() }, &name, 32.0);
        let mut label = column![text(name.clone()).size(15).wrapping(text::Wrapping::None)];
        if group {
            label = label.push(text(format!("{} members", channel.recipients.len() + 1)).size(11).color(theme::MUTED));
        }
        let typing = self.typing.get(&channel.id).is_some_and(|people| !people.is_empty());
        if typing {
            label = label.push(text("typing…").size(11).color(theme::MUTED));
        }
        button(row![avatar, label].spacing(10).align_y(Alignment::Center))
            .width(Length::Fill)
            .padding(Padding::from([5, 8]))
            .style(theme::list_item(selected))
            .on_press(Message::SelectChannel(channel.id.clone()))
            .into()
    }

    fn view_sidebar(&self) -> Element<'_, Message> {
        let mut list = column![].spacing(1).padding(Padding::from([8, 8]));
        let title = match &self.guild {
            Some(guild_id) => {
                for (category, channels) in self.store.guild_channel_tree(guild_id) {
                    if let Some(category) = category {
                        list = list.push(
                            container(text(category.display_name().to_uppercase()).size(11).color(theme::MUTED).font(markdown::bold()))
                                .padding(Padding { top: 14.0, bottom: 4.0, left: 6.0, right: 6.0 }),
                        );
                    }
                    for channel in channels {
                        let (glyph, enabled) = if channel.is_voice() { ("🔊", false) } else { ("#", channel.is_text()) };
                        list = list.push(self.channel_button(format!("{glyph} {}", channel.display_name()), &channel.id, enabled));
                    }
                }
                self.store.guilds.get(guild_id).map(|g| g.display_name().to_owned()).unwrap_or_default()
            }
            None => {
                list = list.push(
                    container(text("DIRECT MESSAGES").size(11).color(theme::MUTED).font(markdown::bold()))
                        .padding(Padding { top: 6.0, bottom: 4.0, left: 6.0, right: 6.0 }),
                );
                for channel in self.store.sorted_private_channels() {
                    list = list.push(self.dm_button(channel));
                }
                "Direct messages".to_owned()
            }
        };
        let header = container(text(title).size(16).font(markdown::bold()).wrapping(text::Wrapping::None))
            .padding(Padding::from([14, 16]))
            .width(Length::Fill);
        let me = self.store.me.as_ref();
        let footer = container(
            row![
                self.avatar(me, me.map(|m| m.display_name()).unwrap_or("?"), 32.0),
                column![
                    text(me.map(|m| m.display_name().to_owned()).unwrap_or_default()).size(14).font(markdown::bold()),
                    text(me.map(|m| m.username.clone()).unwrap_or_default()).size(12).color(theme::MUTED),
                ]
                .width(Length::Fill),
                button(text("Sign out").size(12)).style(theme::ghost_button).on_press(Message::Logout),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding(10)
        .style(theme::fill(theme::PANEL));
        container(column![header, rule::horizontal(1), scrollable(list).height(Length::Fill), footer])
            .width(240)
            .height(Length::Fill)
            .style(theme::fill(theme::SIDEBAR))
            .into()
    }

    fn view_main(&self) -> Element<'_, Message> {
        let channel = self.channel.as_ref().and_then(|id| self.store.channels.get(id));
        let mut main = column![];
        let header_text = match channel {
            Some(c) if c.is_dm() => c.display_name(),
            Some(c) => format!("# {}", c.display_name()),
            None => String::new(),
        };
        let mut header = row![text(header_text).size(16).font(markdown::bold())].spacing(12).align_y(Alignment::Center);
        if let Some(topic) = channel.and_then(|c| c.topic.as_deref()).filter(|t| !t.is_empty()) {
            header = header.push(text(topic.replace('\n', " ")).size(13).color(theme::MUTED).wrapping(text::Wrapping::None));
        }
        main = main.push(container(header).padding(Padding::from([12, 16])).height(48).width(Length::Fill));
        main = main.push(rule::horizontal(1));

        match &self.connection {
            Connection::Connecting if !self.ready => {
                return center(column![text("Connecting…").size(18), text(self.client.instance.input.clone()).color(theme::MUTED)].spacing(6).align_x(Alignment::Center)).into();
            }
            Connection::Offline(reason) => {
                main = main.push(
                    container(text(format!("Reconnecting… ({reason})")).size(13))
                        .padding(6)
                        .width(Length::Fill)
                        .style(|_| theme::panel(theme::WARNING.scale_alpha(0.25), 0.0)),
                );
            }
            _ => {}
        }
        if let Some(error) = &self.error {
            main = main.push(
                container(
                    row![
                        text(error.clone()).size(13).width(Length::Fill),
                        button(text("Dismiss").size(12)).style(theme::ghost_button).on_press(Message::DismissError),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding(Padding::from([4, 10]))
                .width(Length::Fill)
                .style(|_| theme::panel(theme::DANGER.scale_alpha(0.3), 0.0)),
            );
        }

        let Some(channel) = channel else {
            main = main.push(center(text("Pick a conversation").color(theme::MUTED)));
            return main.into();
        };
        main = main.push(self.view_messages(channel));
        main = main.push(self.view_composer(channel));
        main.into()
    }

    fn view_composer(&self, channel: &model::Channel) -> Element<'_, Message> {
        let mut area = column![].spacing(6).padding(Padding { top: 4.0, bottom: 6.0, left: 16.0, right: 16.0 });
        if let Some(picker) = self.view_picker() {
            area = area.push(picker);
        }
        if let Some(reply_id) = &self.replying {
            let name = self
                .current_messages()
                .find(|m| &m.id == reply_id)
                .map(|m| self.store.author_name(channel.guild_id.as_deref(), &m.author))
                .unwrap_or_else(|| "a message".into());
            area = area.push(
                container(
                    row![
                        text("Replying to ").size(13).color(theme::MUTED),
                        text(name).size(13).font(markdown::bold()),
                        Space::new().width(Length::Fill),
                        button(text("✕").size(12)).style(theme::ghost_button).on_press(Message::CancelReply),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding(Padding::from([4, 10]))
                .style(|_| theme::panel(theme::PANEL, 6.0)),
            );
        }
        if !self.uploads.is_empty() {
            let chips: Vec<Element<'_, Message>> = self
                .uploads
                .iter()
                .enumerate()
                .map(|(index, upload)| {
                    let preview: Element<'_, Message> = if upload.is_image() {
                        image(image::Handle::from_path(&upload.path)).width(48).height(48).content_fit(ContentFit::Cover).border_radius(4.0).into()
                    } else {
                        container(center(text("📄").size(22))).width(48).height(48).into()
                    };
                    container(
                        row![
                            preview,
                            column![
                                text(upload.filename.clone()).size(13).wrapping(text::Wrapping::None),
                                text(human_size(upload.size)).size(11).color(theme::MUTED),
                            ]
                            .width(140),
                            button(text("✕").size(12)).style(theme::ghost_button).on_press(Message::RemoveUpload(index)),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .padding(6)
                    .style(|_| theme::panel(theme::PANEL, 6.0))
                    .into()
                })
                .collect();
            area = area.push(Row::with_children(chips).spacing(6).wrap());
        }

        let placeholder = if channel.is_dm() {
            format!("Message {}", channel.display_name())
        } else {
            format!("Message #{}", channel.display_name())
        };
        let input = text_input(&placeholder, &self.draft)
            .id(COMPOSER_ID)
            .on_input(Message::DraftChanged)
            .on_submit(Message::Send)
            .padding(12)
            .size(15)
            .style(theme::input);
        let icon = |label: &'static str, message: Message, active: bool, hint: &'static str| -> Element<'_, Message> {
            let button = button(center(text(label).size(if label.len() > 2 { 12 } else { 18 })))
                .width(40)
                .height(40)
                .padding(0)
                .style(theme::tab(active))
                .on_press(message);
            tooltip(button, text(hint).size(12), tooltip::Position::Top).style(|_| theme::panel(theme::PANEL, 4.0)).padding(6).into()
        };
        let emoji_open = matches!(self.picker, Some(Picker::Emoji { reaction_for: None, .. }));
        let gif_open = matches!(self.picker, Some(Picker::Gif { .. }));
        area = area.push(
            row![
                icon("+", Message::PickFiles, false, "Attach files"),
                input,
                icon("GIF", Message::ToggleGifPicker, gif_open, "GIFs"),
                icon("😀", Message::ToggleEmojiPicker, emoji_open, "Emoji"),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );
        area = area.push(container(self.typing_line(channel)).height(16));
        area.into()
    }

    fn typing_line(&self, channel: &model::Channel) -> Element<'_, Message> {
        let names: Vec<String> = self
            .typing
            .get(&channel.id)
            .into_iter()
            .flatten()
            .map(|(id, _)| self.store.user_name(channel.guild_id.as_deref(), id))
            .collect();
        let line = match names.as_slice() {
            [] => String::new(),
            [one] => format!("{one} is typing…"),
            [a, b] => format!("{a} and {b} are typing…"),
            [a, b, c] => format!("{a}, {b} and {c} are typing…"),
            _ => "Several people are typing…".into(),
        };
        text(line).size(12).color(theme::MUTED).into()
    }

    fn view_picker(&self) -> Option<Element<'_, Message>> {
        let body = match self.picker.as_ref()? {
            Picker::Emoji { reaction_for, query, tab } => self.view_emoji_picker(reaction_for.is_some(), query, *tab),
            Picker::Gif { query, results, loading, .. } => self.view_gif_picker(query, results.as_deref(), *loading),
        };
        Some(
            container(body)
                .height(PICKER_HEIGHT)
                .width(Length::Fill)
                .padding(8)
                .style(|_| theme::panel(theme::PANEL, 8.0))
                .into(),
        )
    }

    fn emoji_cell_custom(&self, emoji: &model::GuildEmoji) -> Element<'_, Message> {
        let content: Element<'_, Message> = match self.custom_emoji_image(&emoji.id, emoji.animated) {
            Some(handle) => image(handle).width(28).height(28).into(),
            None => text(emoji.name.chars().take(2).collect::<String>()).size(11).into(),
        };
        let cell = button(center(content))
            .width(40)
            .height(40)
            .padding(0)
            .style(theme::cell)
            .on_press(Message::PickEmoji(Choice::Custom { id: emoji.id.clone(), name: emoji.name.clone(), animated: emoji.animated }));
        tooltip(cell, text(format!(":{}:", emoji.name)).size(12), tooltip::Position::Top)
            .style(|_| theme::panel(theme::SIDEBAR, 4.0))
            .padding(4)
            .into()
    }

    fn emoji_cell_unicode(emoji: &'static emoji::Emoji) -> Element<'static, Message> {
        let cell = button(center(text(emoji.surrogates.as_str()).size(24)))
            .width(40)
            .height(40)
            .padding(0)
            .style(theme::cell)
            .on_press(Message::PickEmoji(Choice::Unicode(emoji.surrogates.clone())));
        tooltip(cell, text(format!(":{}:", emoji.name())).size(12), tooltip::Position::Top)
            .style(|_| theme::panel(theme::SIDEBAR, 4.0))
            .padding(4)
            .into()
    }

    fn view_emoji_picker(&self, reacting: bool, query: &str, tab: Tab) -> Element<'_, Message> {
        let custom = self.picker_emojis();
        let search = text_input(if reacting { "Find an emoji to react with" } else { "Find an emoji" }, query)
            .id(PICKER_SEARCH_ID)
            .on_input(Message::PickerSearch)
            .padding(8)
            .style(theme::input);
        let mut tabs = row![].spacing(2);
        if !custom.is_empty() {
            tabs = tabs.push(
                button(center(text("★").size(16))).width(34).height(34).padding(0).style(theme::tab(tab == Tab::Custom)).on_press(Message::PickerTab(Tab::Custom)),
            );
        }
        for (index, (_, glyph)) in emoji::CATEGORIES.iter().enumerate() {
            tabs = tabs.push(
                button(center(text(*glyph).size(16)))
                    .width(34)
                    .height(34)
                    .padding(0)
                    .style(theme::tab(tab == Tab::Unicode(index)))
                    .on_press(Message::PickerTab(Tab::Unicode(index))),
            );
        }
        let mut cells: Vec<Element<'_, Message>> = Vec::new();
        let query = query.trim().trim_matches(':').to_lowercase();
        if !query.is_empty() {
            for emoji in custom.iter().filter(|e| e.name.to_lowercase().contains(&query)).take(60) {
                cells.push(self.emoji_cell_custom(emoji));
            }
            for emoji in emoji::search(&query, 120) {
                cells.push(Self::emoji_cell_unicode(emoji));
            }
        } else {
            match tab {
                Tab::Custom => cells.extend(custom.iter().map(|e| self.emoji_cell_custom(e))),
                Tab::Unicode(index) => {
                    let name = emoji::CATEGORIES.get(index).map(|(name, _)| *name).unwrap_or("people");
                    cells.extend(emoji::category(name).iter().map(|e| Self::emoji_cell_unicode(e)));
                }
            }
        }
        let grid: Element<'_, Message> = if cells.is_empty() {
            center(text("No emoji found").color(theme::MUTED)).height(120).into()
        } else {
            Row::with_children(cells).spacing(2).wrap().into()
        };
        let title = if reacting { "Add a reaction" } else { "Emoji" };
        column![
            row![text(title).size(13).font(markdown::bold()).width(Length::Fill), tabs].align_y(Alignment::Center),
            search,
            scrollable(container(grid).width(Length::Fill)).height(Length::Fill),
        ]
        .spacing(6)
        .into()
    }

    fn view_gif_picker(&self, query: &str, results: Option<&[Gif]>, loading: bool) -> Element<'_, Message> {
        let search = text_input("Search GIFs", query).id(PICKER_SEARCH_ID).on_input(Message::GifSearch).padding(8).style(theme::input);
        let body: Element<'_, Message> = match results {
            Some([]) => center(text("No GIFs found").color(theme::MUTED)).into(),
            Some(gifs) => {
                let tiles: Vec<Element<'_, Message>> = gifs
                    .iter()
                    .map(|gif| {
                        let (url, w, h) = gif.preview();
                        let (w, h) = fit(w as f32, h as f32, GIF_TILE_WIDTH, GIF_TILE_WIDTH);
                        let content: Element<'_, Message> = match self.image(Some(&url)) {
                            Some(handle) => image(handle).width(w).height(h).content_fit(ContentFit::Cover).border_radius(6.0).into(),
                            None => container(Space::new()).width(w).height(h).style(theme::placeholder).into(),
                        };
                        let tile = button(content).padding(0).style(theme::cell).on_press(Message::SendGif(Box::new(gif.clone())));
                        if gif.title.is_empty() {
                            tile.into()
                        } else {
                            tooltip(tile, text(gif.title.clone()).size(12), tooltip::Position::Top)
                                .style(|_| theme::panel(theme::SIDEBAR, 4.0))
                                .padding(4)
                                .into()
                        }
                    })
                    .collect();
                scrollable(Row::with_children(tiles).spacing(6).wrap()).height(Length::Fill).into()
            }
            None if loading => center(text("Searching…").color(theme::MUTED)).into(),
            None => {
                let mut tiles: Vec<Element<'_, Message>> = vec![self.gif_category_tile("Trending", None)];
                for category in self.gif_featured.iter().flat_map(|f| f.categories.iter()) {
                    let url = if category.proxy_src.is_empty() { category.src.clone() } else { category.proxy_src.clone() };
                    tiles.push(self.gif_category_tile(&category.name, Some(url)));
                }
                if self.gif_featured_loading {
                    tiles.push(text("Loading…").color(theme::MUTED).into());
                }
                scrollable(Row::with_children(tiles).spacing(6).wrap()).height(Length::Fill).into()
            }
        };
        let body = if loading && results.is_some() {
            column![text("Searching…").size(12).color(theme::MUTED), body].spacing(4).into()
        } else {
            body
        };
        column![row![text("GIFs").size(13).font(markdown::bold()).width(Length::Fill)], search, body].spacing(6).into()
    }

    fn gif_category_tile(&self, name: &str, url: Option<String>) -> Element<'_, Message> {
        let (w, h) = (GIF_TILE_WIDTH, 80.0);
        let background: Element<'_, Message> = match self.image(url.as_ref()) {
            Some(handle) => image(handle).width(w).height(h).content_fit(ContentFit::Cover).border_radius(6.0).opacity(0.55_f32).into(),
            None => container(Space::new()).width(w).height(h).style(|_| theme::panel(theme::ACCENT.scale_alpha(0.35), 6.0)).into(),
        };
        let label = center(text(name.to_owned()).size(14).font(markdown::bold())).width(w).height(h);
        button(stack![background, label])
            .padding(0)
            .style(theme::cell)
            .on_press(Message::GifSearch(name.to_owned()))
            .into()
    }

    fn view_messages(&self, channel: &model::Channel) -> Element<'_, Message> {
        let guild_id = channel.guild_id.as_deref();
        let entry = self.store.messages.get(&channel.id);
        let mut list = column![].padding(Padding { top: 8.0, bottom: 12.0, left: 0.0, right: 8.0 });
        match entry {
            Some(entry) if entry.reached_start => {
                list = list.push(
                    container(column![
                        text(if channel.is_dm() { channel.display_name() } else { format!("Welcome to #{}", channel.display_name()) }).size(22).font(markdown::bold()),
                        text("This is the start of the conversation.").color(theme::MUTED),
                    ].spacing(4))
                    .padding(Padding::from([16, 16])),
                );
            }
            Some(entry) if entry.loading => {
                list = list.push(center(text("Loading…").color(theme::MUTED)).height(40));
            }
            Some(entry) if entry.loaded => {
                list = list.push(
                    center(button(text("Load older messages").size(13)).style(theme::ghost_button).on_press(Message::LoadOlder)).height(40),
                );
            }
            _ => list = list.push(center(text("Loading…").color(theme::MUTED)).height(40)),
        }
        let emoji = |id: &str, animated: bool| self.custom_emoji_image(id, animated);
        let ctx = markdown::Context { store: &self.store, guild_id, emoji: &emoji };
        let mut previous: Option<&ChatMessage> = None;
        for message in entry.into_iter().flat_map(|e| e.messages.iter()) {
            let grouped = previous.is_some_and(|prev| {
                prev.author.id == message.author.id
                    && message.referenced_message.is_none()
                    && match (model::snowflake_millis(&prev.id), model::snowflake_millis(&message.id)) {
                        (Some(a), Some(b)) => b.saturating_sub(a) < GROUP_WINDOW_MS,
                        _ => true,
                    }
            });
            list = list.push(self.view_message(message, grouped, &ctx));
            previous = Some(message);
        }
        scrollable(list).anchor_bottom().height(Length::Fill).width(Length::Fill).into()
    }

    fn view_message<'a>(&'a self, message: &'a ChatMessage, grouped: bool, ctx: &markdown::Context) -> Element<'a, Message> {
        let mut content = column![].spacing(4).width(Length::Fill);
        if let Some(reply) = &message.referenced_message {
            let snippet: String = reply.content.chars().take(100).collect::<String>().replace('\n', " ");
            let snippet = if snippet.is_empty() && !reply.attachments.is_empty() { "📎 attachment".to_owned() } else { snippet };
            content = content.push(
                row![
                    text("↪").size(12).color(theme::MUTED),
                    text(self.store.author_name(ctx.guild_id, &reply.author)).size(12).font(markdown::bold()).color(theme::MUTED),
                    text(snippet).size(12).color(theme::MUTED).wrapping(text::Wrapping::None),
                ]
                .spacing(6),
            );
        }
        if !grouped {
            let mut name_row = row![
                text(self.store.author_name(ctx.guild_id, &message.author))
                    .size(15)
                    .font(markdown::bold())
                    .color(
                        self.store
                            .author_color(ctx.guild_id, &message.author.id)
                            .map(|c| iced::Color::from_rgb8((c >> 16) as u8, (c >> 8) as u8, c as u8))
                            .unwrap_or(theme::TEXT),
                    ),
                text(format_time(&message.timestamp, &message.id)).size(11).color(theme::MUTED),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if message.author.bot {
                name_row = name_row.push(container(text("BOT").size(10)).padding(Padding::from([1, 4])).style(|_| theme::panel(theme::ACCENT, 3.0)));
            }
            content = content.push(name_row);
        }
        // A bare GIF link is shown as the GIF alone.
        let content_is_embed = message.embeds.iter().any(|e| {
            embed_picture(e).is_some() && e.get("url").and_then(Value::as_str) == Some(message.content.trim())
        });
        let editing = self.editing.as_ref().filter(|(id, _)| *id == message.id);
        if let Some((_, draft)) = editing {
            content = content.push(
                column![
                    text_input("", draft).id("edit-input").on_input(Message::EditChanged).on_submit(Message::SubmitEdit).padding(8).style(theme::input),
                    row![
                        button(text("Save").size(12)).style(theme::primary_button).on_press(Message::SubmitEdit),
                        button(text("Cancel").size(12)).style(theme::ghost_button).on_press(Message::CancelEdit),
                        text("Escape to cancel").size(11).color(theme::MUTED),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                ]
                .spacing(4),
            );
        } else if !message.content.is_empty() && !content_is_embed {
            let mut body = column![markdown::render(&message.content, ctx)];
            if message.edited_timestamp.is_some() {
                body = body.push(text("(edited)").size(10).color(theme::MUTED));
            }
            let body: Element<'_, Message> = if message.pending {
                container(body).style(|_| container::Style { text_color: Some(theme::MUTED), ..Default::default() }).into()
            } else {
                body.into()
            };
            content = content.push(body);
        }
        if message.pending && !message.attachments.is_empty() {
            content = content.push(text(format!("Uploading {} file(s)…", message.attachments.len())).size(12).color(theme::MUTED));
        }
        for attachment in &message.attachments {
            content = content.push(self.view_attachment(attachment));
        }
        for embed in &message.embeds {
            if let Some(view) = self.view_embed(embed) {
                content = content.push(view);
            }
        }
        if !message.reactions.is_empty() {
            content = content.push(self.view_reactions(message));
        }

        let gutter: Element<'_, Message> = if grouped {
            Space::new().width(40).into()
        } else {
            self.avatar(Some(&message.author), message.author.display_name(), 40.0)
        };
        let hovered = self.hovered.as_deref() == Some(message.id.as_str());
        let mut line = row![gutter, content].spacing(14);
        if hovered && !message.pending && editing.is_none() {
            let mut actions = row![
                button(text("React").size(12)).style(theme::ghost_button).on_press(Message::ReactWith(message.id.clone())),
                button(text("Reply").size(12)).style(theme::ghost_button).on_press(Message::ReplyTo(message.id.clone())),
            ]
            .spacing(2);
            if message.author.id == self.user_id {
                actions = actions
                    .push(button(text("Edit").size(12)).style(theme::ghost_button).on_press(Message::StartEdit(message.id.clone())))
                    .push(button(text("Delete").size(12)).style(theme::ghost_button).on_press(Message::Delete(message.id.clone())));
            }
            line = line.push(container(actions).padding(2).style(|_| theme::panel(theme::PANEL, 6.0)));
        }
        let top = if grouped { 1.0 } else { 12.0 };
        let replying = self.replying.as_deref() == Some(message.id.as_str());
        let block = container(line)
            .padding(Padding { top, bottom: 1.0, left: 16.0, right: 16.0 })
            .width(Length::Fill)
            .style(move |_| {
                if replying {
                    theme::panel(theme::ACCENT.scale_alpha(0.12), 0.0)
                } else if hovered {
                    theme::panel(theme::HOVER.scale_alpha(0.5), 0.0)
                } else {
                    container::Style::default()
                }
            });
        mouse_area(block)
            .on_enter(Message::Hover(Some(message.id.clone())))
            .on_exit(Message::Hover(None))
            .into()
    }

    fn view_reactions<'a>(&'a self, message: &'a ChatMessage) -> Element<'a, Message> {
        let pills: Vec<Element<'_, Message>> = message
            .reactions
            .iter()
            .map(|reaction| {
                let glyph: Element<'_, Message> = match &reaction.emoji.id {
                    Some(id) => match self.custom_emoji_image(id, reaction.emoji.animated.unwrap_or(false)) {
                        Some(handle) => image(handle).width(18).height(18).into(),
                        None => text(format!(":{}:", reaction.emoji.name())).size(12).into(),
                    },
                    None => text(reaction.emoji.name().to_owned()).size(16).into(),
                };
                button(row![glyph, text(reaction.count.to_string()).size(13)].spacing(6).align_y(Alignment::Center))
                    .padding(Padding::from([2, 8]))
                    .style(theme::pill(reaction.me))
                    .on_press(Message::ToggleReaction(message.id.clone(), reaction.emoji.clone()))
                    .into()
            })
            .collect();
        let add = button(text("+").size(14))
            .padding(Padding::from([2, 8]))
            .style(theme::pill(false))
            .on_press(Message::ReactWith(message.id.clone()));
        Row::with_children(pills).push(add).spacing(4).wrap().into()
    }

    /// An image (or GIF) that opens `open` when clicked; a sized placeholder
    /// while it loads.
    fn media_view(&self, url: &str, width: f32, height: f32, open: String) -> Option<Element<'_, Message>> {
        let url = url.to_owned();
        let (w, h) = fit(width, height, MAX_IMAGE_WIDTH, MAX_IMAGE_HEIGHT);
        match self.images.get(&url) {
            Some(ImageState::Ready(_)) => {
                let handle = self.image(Some(&url))?;
                Some(
                    button(image(handle).width(w).height(h).border_radius(6.0))
                        .padding(0)
                        .style(|_, _| button::Style::default())
                        .on_press(Message::OpenUrl(open))
                        .into(),
                )
            }
            Some(ImageState::Failed) => None,
            _ => Some(container(center(text("Loading…").size(12).color(theme::MUTED))).width(w).height(h).style(theme::placeholder).into()),
        }
    }

    fn view_attachment<'a>(&'a self, attachment: &'a model::Attachment) -> Element<'a, Message> {
        if attachment.is_image() && !attachment.url.is_empty() {
            let (w, h) = (attachment.width.unwrap_or(400) as f32, attachment.height.unwrap_or(300) as f32);
            if let Some(view) = self.media_view(&attachment_url(attachment), w, h, attachment.url.clone()) {
                return view;
            }
        }
        let mut chip = button(
            row![text("📎").size(18), column![text(attachment.filename.clone()).color(theme::LINK).size(14), text(human_size(attachment.size)).size(11).color(theme::MUTED)]]
                .spacing(8)
                .align_y(Alignment::Center),
        )
        .padding(10)
        .style(|_, _| button::Style { background: Some(theme::CODE_BG.into()), border: iced::Border { radius: 6.0.into(), ..Default::default() }, text_color: theme::TEXT, ..Default::default() });
        if !attachment.url.is_empty() {
            chip = chip.on_press(Message::OpenUrl(attachment.url.clone()));
        }
        chip.into()
    }

    fn view_embed(&self, embed: &Value) -> Option<Element<'_, Message>> {
        let link = embed.get("url").and_then(Value::as_str).map(str::to_owned);
        if let Some((url, w, h)) = embed_picture(embed) {
            return self.media_view(&url, w, h, link.unwrap_or_else(|| url.clone()));
        }
        let title = embed.get("title").and_then(Value::as_str);
        let description = embed.get("description").and_then(Value::as_str);
        let provider = embed.pointer("/provider/name").and_then(Value::as_str);
        let picture = embed_media(embed.get("image"));
        let thumbnail = embed_media(embed.get("thumbnail"));
        if title.is_none() && description.is_none() && picture.is_none() {
            return None;
        }
        let mut body = column![].spacing(4).width(Length::Fill);
        if let Some(provider) = provider {
            body = body.push(text(provider.to_owned()).size(11).color(theme::MUTED));
        }
        if let Some(title) = title {
            let title = text(title.to_owned()).size(14).font(markdown::bold()).color(if link.is_some() { theme::LINK } else { theme::TEXT });
            body = body.push(match link.clone() {
                Some(url) => Element::from(button(title).padding(0).style(|_, _| button::Style::default()).on_press(Message::OpenUrl(url))),
                None => title.into(),
            });
        }
        if let Some(description) = description {
            let short: String = description.chars().take(350).collect();
            body = body.push(text(short).size(13).color(theme::MUTED));
        }
        let open = link.clone().unwrap_or_default();
        if let Some((url, w, h)) = &picture {
            if let Some(view) = self.media_view(url, *w, *h, open.clone()) {
                body = body.push(view);
            }
        }
        let mut inner = row![body].spacing(10);
        if picture.is_none() {
            if let Some((url, w, h)) = &thumbnail {
                if let Some(handle) = self.image(Some(url)) {
                    let (w, h) = fit(*w, *h, 80.0, 80.0);
                    inner = inner.push(image(handle).width(w).height(h).border_radius(4.0));
                }
            }
        }
        let color = embed
            .get("color")
            .and_then(Value::as_u64)
            .map(|c| iced::Color::from_rgb8((c >> 16) as u8, (c >> 8) as u8, c as u8))
            .unwrap_or(theme::QUOTE_BAR);
        Some(
            container(row![
                container(text("")).width(4).height(Length::Fill).style(move |_| theme::panel(color, 2.0)),
                container(inner).padding(10).width(Length::Fill),
            ])
            .max_width(520)
            .style(|_| theme::panel(theme::CODE_BG, 4.0))
            .into(),
        )
    }
}

/// Message attachments and embed media (as opposed to avatars, icons and
/// emoji, which stay cached).
fn is_content_url(url: &str) -> bool {
    !(url.contains("/avatars/") || url.contains("/icons/") || url.contains("/emojis/"))
}

fn initials(name: &str) -> String {
    let letters: String = name.split_whitespace().filter_map(|w| w.chars().next()).take(3).collect();
    if letters.is_empty() { "?".into() } else { letters }
}

fn human_size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

fn format_time(timestamp: &str, id: &str) -> String {
    use chrono::{DateTime, Local, TimeZone};
    let time = DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|t| t.with_timezone(&Local))
        .or_else(|| model::snowflake_millis(id).and_then(|ms| Local.timestamp_millis_opt(ms as i64).single()));
    let Some(time) = time else { return String::new() };
    let today = Local::now().date_naive();
    if time.date_naive() == today {
        format!("Today at {}", time.format("%H:%M"))
    } else if today.pred_opt() == Some(time.date_naive()) {
        format!("Yesterday at {}", time.format("%H:%M"))
    } else {
        time.format("%d/%m/%Y %H:%M").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn helpers() {
        assert_eq!(initials("Rust Lovers Club Extra"), "RLC");
        assert_eq!(initials(""), "?");
        assert_eq!(human_size(2048), "2.0 KB");
        assert_eq!(fit(840.0, 320.0, 420.0, 320.0), (420.0, 160.0));
    }

    #[test]
    fn gif_embeds_show_their_animated_thumbnail() {
        let embed = json!({
            "type": "gifv",
            "url": "https://klipy.com/gifs/x",
            "thumbnail": {"url": "https://static.klipy.com/x.webp", "proxy_url": "https://media.example/external/x.webp", "width": 200, "height": 100},
            "video": {"url": "https://static.klipy.com/x.mp4", "width": 400, "height": 200},
        });
        let (url, w, h) = embed_picture(&embed).unwrap();
        assert_eq!(url, "https://media.example/external/x.webp?animated=true");
        assert_eq!((w, h), (400.0, 200.0));
        assert!(embed_picture(&json!({"type": "rich", "title": "x"})).is_none());
    }

    #[test]
    fn content_urls_are_pruned_but_emoji_are_kept() {
        assert!(is_content_url("https://media.example/attachments/1/2/a.png"));
        assert!(!is_content_url("https://media.example/emojis/1.webp?animated=true"));
        assert!(!is_content_url("https://media.example/avatars/1/abc.png?size=80"));
    }
}

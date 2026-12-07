// SPDX-License-Identifier: AGPL-3.0-or-later

//! The application: sign-in screen and the chat view (server rail, channel
//! list, messages, composer).

use crate::api::{self, Client, Instance, LoginOutcome};
use crate::gateway::{self, Command as GatewayCommand};
use crate::markdown;
use crate::model::{self, Message as ChatMessage, Store};
use crate::session;
use crate::theme;
use iced::widget::{
    Column, Space, button, center, column, container, image, mouse_area, row, rule, scrollable, text, text_input,
};
use iced::{Alignment, Element, Length, Padding, Subscription, Task};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

const COMPOSER_ID: &str = "composer";
const GROUP_WINDOW_MS: u64 = 7 * 60 * 1000;
const TYPING_INTERVAL: Duration = Duration::from_secs(8);
const MAX_IMAGE_WIDTH: f32 = 420.0;
const MAX_IMAGE_HEIGHT: f32 = 320.0;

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
    ImageLoaded(String, Result<image::Handle, String>),
    OpenUrl(String),
    Hover(Option<String>),
    StartEdit(String),
    EditChanged(String),
    SubmitEdit,
    CancelEdit,
    Delete(String),
    ActionFailed(String),
    DismissError,
    Logout,
    Ignore,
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
    Ready(image::Handle),
    Failed,
}

#[derive(PartialEq)]
enum Connection {
    Connecting,
    Online,
    Offline(String),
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
    subscribed: HashSet<String>,
    hovered: Option<String>,
    editing: Option<(String, String)>,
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
        subscribed: HashSet::new(),
        hovered: None,
        editing: None,
        last_typing: None,
        error: None,
    }))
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
            Screen::Chat(chat) => gateway::subscription(gateway::Config {
                url: chat.client.instance.gateway_url(),
                token: chat.client.token.clone(),
            })
            .map(Message::Gateway),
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
                let task = chat.update(message);
                Task::batch([task, chat.request_images()])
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
                    Ok(handle) => ImageState::Ready(handle),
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
                if name == "READY" {
                    self.ready = true;
                    self.connection = Connection::Online;
                    // Channels already open need their history again after
                    // a full reconnect.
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
        self.channel = Some(id.clone());
        self.editing = None;
        self.draft.clear();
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

    fn send(&mut self) -> Task<Message> {
        let content = self.draft.trim().to_owned();
        let Some(channel_id) = self.channel.clone() else { return Task::none() };
        if content.is_empty() {
            return Task::none();
        }
        if content.chars().count() > 4000 {
            self.error = Some("Messages can be at most 4000 characters.".into());
            return Task::none();
        }
        self.draft.clear();
        self.last_typing = None;
        let nonce = format!("{}", rand::random::<u64>() >> 1);
        let me = self.store.me.clone().unwrap_or_else(|| model::User { id: self.user_id.clone(), ..Default::default() });
        let pending = ChatMessage {
            id: format!("pending-{nonce}"),
            channel_id: channel_id.clone(),
            author: me,
            content: content.clone(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            nonce: Some(serde_json::Value::String(nonce.clone())),
            pending: true,
            ..Default::default()
        };
        self.store.messages.entry(channel_id.clone()).or_default().messages.push_back(pending);
        let client = self.client.clone();
        Task::perform(
            async move {
                let result = client.send_message(&channel_id, &content, &nonce).await.map_err(|e| e.to_string());
                (channel_id, nonce, result)
            },
            |(channel_id, nonce, result)| Message::Sent(channel_id, nonce, result),
        )
    }

    fn current_messages(&self) -> impl Iterator<Item = &ChatMessage> {
        self.channel.as_ref().and_then(|id| self.store.messages.get(id)).into_iter().flat_map(|m| m.messages.iter())
    }

    fn avatar_url(&self, user: &model::User) -> Option<String> {
        self.client.instance.avatar_url(&user.id, user.avatar.as_deref()?, 80)
    }

    /// Starts downloads for images the current view shows.
    fn request_images(&mut self) -> Task<Message> {
        let mut wanted: Vec<String> = Vec::new();
        for guild_id in &self.store.guild_order {
            if let Some(guild) = self.store.guilds.get(guild_id) {
                if let Some(url) = guild.icon_hash().and_then(|h| self.client.instance.guild_icon_url(guild_id, h, 96)) {
                    wanted.push(url);
                }
            }
        }
        for message in self.current_messages() {
            if let Some(url) = self.avatar_url(&message.author) {
                wanted.push(url);
            }
            for attachment in message.attachments.iter().filter(|a| a.is_image()) {
                wanted.push(attachment.proxy_url.clone().unwrap_or_else(|| attachment.url.clone()));
            }
        }
        let mut tasks = Vec::new();
        for url in wanted {
            if self.images.contains_key(&url) {
                continue;
            }
            self.images.insert(url.clone(), ImageState::Loading);
            let http = self.client.http.clone();
            tasks.push(Task::perform(
                async move {
                    let result = Client::fetch_bytes(http, url.clone()).await.map(image::Handle::from_bytes).map_err(|e| e.to_string());
                    (url, result)
                },
                |(url, result)| Message::ImageLoaded(url, result),
            ));
        }
        Task::batch(tasks)
    }

    fn image(&self, url: Option<&String>) -> Option<image::Handle> {
        match self.images.get(url?)? {
            ImageState::Ready(handle) => Some(handle.clone()),
            _ => None,
        }
    }

    // Views --------------------------------------------------------------------

    fn view(&self) -> Element<'_, Message> {
        let body = row![self.view_rail(), self.view_sidebar(), self.view_main()].height(Length::Fill);
        container(body).style(theme::fill(theme::CHAT)).into()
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
            rail = rail.push(iced::widget::tooltip(item, text(guild.display_name()).size(13), iced::widget::tooltip::Position::Right).style(|_| theme::panel(theme::PANEL, 4.0)).padding(6));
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
                    list = list.push(self.channel_button(channel.display_name(), &channel.id, true));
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
                column![
                    text(me.map(|m| m.display_name().to_owned()).unwrap_or_default()).size(14).font(markdown::bold()),
                    text(me.map(|m| m.username.clone()).unwrap_or_default()).size(12).color(theme::MUTED),
                ]
                .width(Length::Fill),
                button(text("Sign out").size(12)).style(theme::ghost_button).on_press(Message::Logout),
            ]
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

        let placeholder = if channel.is_dm() {
            format!("Message {}", channel.display_name())
        } else {
            format!("Message #{}", channel.display_name())
        };
        let composer = text_input(&placeholder, &self.draft)
            .id(COMPOSER_ID)
            .on_input(Message::DraftChanged)
            .on_submit(Message::Send)
            .padding(12)
            .size(15)
            .style(theme::input);
        main = main.push(container(composer).padding(Padding { top: 4.0, bottom: 16.0, left: 16.0, right: 16.0 }));
        main.into()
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
        let ctx = markdown::Context { store: &self.store, guild_id };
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
            content = content.push(
                text(format!("↪ {}  {}", self.store.author_name(ctx.guild_id, &reply.author), snippet))
                    .size(12)
                    .color(theme::MUTED)
                    .wrapping(text::Wrapping::None),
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
        let editing = self.editing.as_ref().filter(|(id, _)| *id == message.id);
        if let Some((_, draft)) = editing {
            content = content.push(
                column![
                    text_input("", draft).id("edit-input").on_input(Message::EditChanged).on_submit(Message::SubmitEdit).padding(8).style(theme::input),
                    row![
                        button(text("Save").size(12)).style(theme::primary_button).on_press(Message::SubmitEdit),
                        button(text("Cancel").size(12)).style(theme::ghost_button).on_press(Message::CancelEdit),
                    ]
                    .spacing(6),
                ]
                .spacing(4),
            );
        } else if !message.content.is_empty() {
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
        for attachment in &message.attachments {
            content = content.push(self.view_attachment(attachment));
        }
        for embed in &message.embeds {
            if let Some(view) = view_embed(embed) {
                content = content.push(view);
            }
        }

        let gutter: Element<'_, Message> = if grouped {
            Space::new().width(40).into()
        } else {
            match self.image(self.avatar_url(&message.author).as_ref()) {
                Some(handle) => image(handle).width(40).height(40).border_radius(20.0).into(),
                None => container(center(text(initials(message.author.display_name())).size(14)))
                    .width(40)
                    .height(40)
                    .style(|_| theme::panel(theme::ACCENT, 20.0))
                    .into(),
            }
        };
        let hovered = self.hovered.as_deref() == Some(message.id.as_str());
        let mut line = row![gutter, content].spacing(14);
        if hovered && message.author.id == self.user_id && !message.pending && editing.is_none() {
            line = line.push(
                row![
                    button(text("Edit").size(12)).style(theme::ghost_button).on_press(Message::StartEdit(message.id.clone())),
                    button(text("Delete").size(12)).style(theme::ghost_button).on_press(Message::Delete(message.id.clone())),
                ]
                .spacing(2),
            );
        }
        let top = if grouped { 1.0 } else { 12.0 };
        let block = container(line)
            .padding(Padding { top, bottom: 1.0, left: 16.0, right: 16.0 })
            .width(Length::Fill)
            .style(move |_| if hovered { theme::panel(theme::HOVER.scale_alpha(0.5), 0.0) } else { container::Style::default() });
        mouse_area(block)
            .on_enter(Message::Hover(Some(message.id.clone())))
            .on_exit(Message::Hover(None))
            .into()
    }

    fn view_attachment<'a>(&'a self, attachment: &'a model::Attachment) -> Element<'a, Message> {
        let url = attachment.proxy_url.clone().unwrap_or_else(|| attachment.url.clone());
        if attachment.is_image() {
            if let Some(handle) = self.image(Some(&url)) {
                let (w, h) = (attachment.width.unwrap_or(400) as f32, attachment.height.unwrap_or(300) as f32);
                let scale = (MAX_IMAGE_WIDTH / w).min(MAX_IMAGE_HEIGHT / h).min(1.0);
                return button(image(handle).width(w * scale).height(h * scale).border_radius(6.0))
                    .padding(0)
                    .style(|_, _| button::Style::default())
                    .on_press(Message::OpenUrl(attachment.url.clone()))
                    .into();
            }
            if matches!(self.images.get(&url), Some(ImageState::Loading)) {
                return container(text("Loading image…").size(12).color(theme::MUTED))
                    .width(200)
                    .height(80)
                    .center_x(200)
                    .center_y(80)
                    .style(|_| theme::panel(theme::CODE_BG, 6.0))
                    .into();
            }
        }
        button(
            row![text("📎").size(18), column![text(attachment.filename.clone()).color(theme::LINK).size(14), text(human_size(attachment.size)).size(11).color(theme::MUTED)]]
                .spacing(8)
                .align_y(Alignment::Center),
        )
        .padding(10)
        .style(|_, _| button::Style { background: Some(theme::CODE_BG.into()), border: iced::Border { radius: 6.0.into(), ..Default::default() }, text_color: theme::TEXT, ..Default::default() })
        .on_press(Message::OpenUrl(attachment.url.clone()))
        .into()
    }
}

fn view_embed(embed: &serde_json::Value) -> Option<Element<'static, Message>> {
    let title = embed.get("title").and_then(|v| v.as_str());
    let description = embed.get("description").and_then(|v| v.as_str());
    let provider = embed.pointer("/provider/name").and_then(|v| v.as_str());
    if title.is_none() && description.is_none() {
        return None;
    }
    let url = embed.get("url").and_then(|v| v.as_str()).map(str::to_owned);
    let mut body = column![].spacing(4);
    if let Some(provider) = provider {
        body = body.push(text(provider.to_owned()).size(11).color(theme::MUTED));
    }
    if let Some(title) = title {
        let title = text(title.to_owned()).size(14).font(markdown::bold()).color(if url.is_some() { theme::LINK } else { theme::TEXT });
        body = body.push(match url {
            Some(url) => Element::from(button(title).padding(0).style(|_, _| button::Style::default()).on_press(Message::OpenUrl(url))),
            None => title.into(),
        });
    }
    if let Some(description) = description {
        let short: String = description.chars().take(350).collect();
        body = body.push(text(short).size(13).color(theme::MUTED));
    }
    let color = embed
        .get("color")
        .and_then(|v| v.as_u64())
        .map(|c| iced::Color::from_rgb8((c >> 16) as u8, (c >> 8) as u8, c as u8))
        .unwrap_or(theme::QUOTE_BAR);
    Some(
        container(row![
            container(text("")).width(4).height(Length::Fill).style(move |_| theme::panel(color, 2.0)),
            container(body).padding(10).width(Length::Fill),
        ])
        .max_width(520)
        .style(|_| theme::panel(theme::CODE_BG, 4.0))
        .into(),
    )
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

    #[test]
    fn helpers() {
        assert_eq!(initials("Rust Lovers Club Extra"), "RLC");
        assert_eq!(initials(""), "?");
        assert_eq!(human_size(2048), "2.0 KB");
    }
}

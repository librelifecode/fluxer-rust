// SPDX-License-Identifier: AGPL-3.0-or-later

//! The main window: a tao window holding a WebKitGTK webview that loads the
//! web app from `fluxer-app://app/`, plus the event loop that ties the
//! bridge, the tray and the window together.

use crate::config::{self, BuildChannel, DesktopSettings, LaunchArgs, WindowState};
use crate::downloads::Downloads;
use crate::ipc;
use crate::platform::{self, AppearanceWatcher, Notifications};
use crate::protocol::{AttachmentAuthorization, LocalAppProtocol};
use crate::runtime::RuntimePlans;
use crate::store::AppStorage;
use crate::tray::{self, Tray, TrayCommand};
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopProxy};
use tao::window::{UserAttentionType, Window, WindowBuilder};
use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebView, WebViewBuilder, WebViewBuilderExtUnix};

const BRIDGE_SCRIPT: &str = include_str!("bridge.js");
/// How long the window stays hidden waiting for the web app's first paint.
const REVEAL_FALLBACK: Duration = Duration::from_secs(6);

/// Requests the bridge (or the tray) makes of the main window.
#[derive(Debug)]
pub enum WindowCommand {
    Minimize,
    ToggleMaximize,
    Close,
    Drag,
    Flash(bool),
    StopFlash,
    Zoom(f64),
    FirstContentPainted,
    /// Shows the window if first paint never arrived.
    RevealFallback,
    Relaunch,
    ApplyBehavior,
    TrayState(Map<String, Value>),
    Locale(Map<String, Value>),
    Show,
}

pub enum UserEvent {
    /// JavaScript to run in the page (invoke replies and pushed events).
    Script(String),
    Window(WindowCommand),
    SecondInstance(Vec<String>),
    Menu(String),
    Spellcheck { enabled: bool, languages: Vec<String> },
    /// The top-level page left the local app for `url`.
    LeftApp(String),
}

#[derive(Default)]
pub struct WindowFlags {
    maximized: AtomicBool,
    visible: AtomicBool,
}

impl WindowFlags {
    pub fn maximized(&self) -> bool {
        self.maximized.load(Ordering::SeqCst)
    }
    pub fn visible(&self) -> bool {
        self.visible.load(Ordering::SeqCst)
    }
}

/// Everything the bridge handlers reach. Shared between the GTK thread and
/// the tokio runtime; the window itself stays on the GTK thread and is
/// driven through `command`.
pub struct Host {
    pub channel: BuildChannel,
    pub user_data: PathBuf,
    pub cache_dir: PathBuf,
    pub settings: Arc<DesktopSettings>,
    pub storage: Arc<AppStorage>,
    pub plans: Arc<RuntimePlans>,
    pub attachments: Arc<AttachmentAuthorization>,
    pub notifications: Arc<Notifications>,
    pub downloads: Arc<Downloads>,
    pub appearance: Arc<AppearanceWatcher>,
    pub http: reqwest::Client,
    pub runtime: tokio::runtime::Handle,
    pub flags: WindowFlags,
    pub handoffs: Mutex<HashMap<String, (Value, Option<String>)>>,
    pub portable: bool,
    pub webkit_version: String,
    initial_deep_link: Mutex<Option<String>>,
    spellcheck: Mutex<Value>,
    badge: Mutex<u32>,
    proxy: Mutex<EventLoopProxy<UserEvent>>,
}

fn emit_script(channel: &str, args: &[Value]) -> String {
    format!(
        "window.__fluxerHost&&window.__fluxerHost.emit({},{});",
        Value::from(channel),
        Value::Array(args.to_vec())
    )
}

fn settle_script(id: &Value, result: Result<Value>) -> String {
    let (ok, value) = match result {
        Ok(value) => (true, value),
        Err(error) => (false, Value::String(format!("{error:#}"))),
    };
    format!("window.__fluxerHost&&window.__fluxerHost.settle({id},{ok},{value});")
}

fn webkit_version() -> String {
    // SAFETY: plain getters with no arguments.
    unsafe {
        format!(
            "{}.{}.{}",
            webkit2gtk::ffi::webkit_get_major_version(),
            webkit2gtk::ffi::webkit_get_minor_version(),
            webkit2gtk::ffi::webkit_get_micro_version()
        )
    }
}

fn default_spellcheck_state() -> Value {
    json!({
        "enabled": true,
        "engine": "auto",
        "autoDetect": true,
        "languages": [],
        "personalDictionary": [],
    })
}

/// WebKitGTK takes `en_US`-style tags; with none chosen, follow the system.
fn webkit_spellcheck_languages(state: &Value) -> Vec<String> {
    let chosen: Vec<String> = state
        .get("languages")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(|tag| tag.replace('-', "_")).collect())
        .unwrap_or_default();
    if !chosen.is_empty() {
        return chosen;
    }
    vec![platform::system_locale().replace('-', "_")]
}

impl Host {
    fn send_event(&self, event: UserEvent) {
        let _ = self.proxy.lock().expect("proxy lock").send_event(event);
    }

    pub fn command(&self, command: WindowCommand) {
        self.send_event(UserEvent::Window(command));
    }

    pub fn emit(&self, channel: &str, args: Vec<Value>) {
        self.send_event(UserEvent::Script(emit_script(channel, &args)));
    }

    fn settle(&self, id: &Value, result: Result<Value>) {
        if let Err(error) = &result {
            log::debug!("Bridge invoke {id} failed: {error:#}");
        }
        self.send_event(UserEvent::Script(settle_script(id, result)));
    }

    /// The launcher badge counts mentions. Plain unread state has no Linux
    /// launcher equivalent, so it is not shown.
    pub fn set_badge(&self, is_unread: bool, count: u32) {
        if is_unread {
            return;
        }
        {
            let mut badge = self.badge.lock().expect("badge lock");
            if *badge == count {
                return;
            }
            *badge = count;
        }
        let channel = self.channel;
        self.runtime.spawn(async move {
            if let Err(error) = platform::set_launcher_badge(channel, count).await {
                log::debug!("Launcher badge update failed: {error:#}");
            }
        });
    }

    pub fn take_initial_deep_link(&self) -> Option<String> {
        self.initial_deep_link.lock().expect("deep link lock").take()
    }

    pub fn update_spellcheck(&self, patch: &Value) -> Value {
        let state = {
            let mut state = self.spellcheck.lock().expect("spellcheck lock");
            for key in ["enabled", "autoDetect"] {
                if let Some(value) = patch.get(key).and_then(Value::as_bool) {
                    state[key] = Value::Bool(value);
                }
            }
            if let Some(engine) = patch.get("engine").and_then(Value::as_str) {
                if matches!(engine, "auto" | "hunspell" | "system") {
                    state["engine"] = json!(engine);
                }
            }
            for key in ["languages", "personalDictionary"] {
                if let Some(list) = patch.get(key).and_then(Value::as_array) {
                    let cleaned: Vec<Value> = list
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.is_empty() && s.len() <= 64)
                        .take(64)
                        .map(|s| json!(s))
                        .collect();
                    state[key] = Value::Array(cleaned);
                }
            }
            state.clone()
        };
        self.send_event(UserEvent::Spellcheck {
            enabled: state["enabled"].as_bool().unwrap_or(true),
            languages: webkit_spellcheck_languages(&state),
        });
        self.emit("spellcheck-state-changed", vec![state.clone()]);
        state
    }
}

pub struct AppOptions {
    pub channel: BuildChannel,
    pub args: LaunchArgs,
    pub raw_args: Vec<String>,
    pub user_data: PathBuf,
    pub cache_dir: PathBuf,
    pub renderer_dir: Option<PathBuf>,
    pub runtime: tokio::runtime::Handle,
    pub single_instance: Option<std::os::unix::net::UnixListener>,
    pub single_instance_path: Option<PathBuf>,
}

fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!(
            "Fluxer/{} (Linux; {}) FluxerDesktopShell",
            config::build_version(),
            config::BuildChannel::from_build_env().as_str()
        ))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .context("building the HTTP client")
}

fn window_icon(channel: BuildChannel) -> Option<tao::window::Icon> {
    let (rgba, width, height) = tray::decode_png(tray::icon_set(channel).app_png, None)?;
    tao::window::Icon::from_rgba(rgba, width, height).ok()
}

fn boot_json(channel: BuildChannel, settings: &DesktopSettings, app_store: bool) -> Value {
    let behavior = settings.launch_window_behavior();
    json!({
        "buildChannel": channel.as_str(),
        "localDevelopmentInstanceUrl": channel.local_development_instance_url(),
        "appStore": app_store,
        "offlineBuild": config::is_offline_build(),
        "activeAllowTransparency": false,
        "activeUseNativeTitleBar": behavior.active_use_native_title_bar,
    })
}

fn is_app_url(url: &str) -> bool {
    url.starts_with(config::LOCAL_APP_URL) || url == config::LOCAL_APP_ORIGIN
}

fn configure_webkit(webview: &WebView, settings: &DesktopSettings, devtools: bool, spellcheck: &Value) {
    use webkit2gtk::{
        DeviceInfoPermissionRequest, HardwareAccelerationPolicy,
        NotificationPermissionRequest, PermissionRequestExt, SecurityManagerExt, SettingsExt,
        UserMediaPermissionRequest, WebContextExt, WebViewExt,
    };
    use wry::WebViewExtUnix;
    use gtk::glib::prelude::ObjectExt;

    let view = webview.webview();
    let behavior = settings.launch_window_behavior();
    if let Some(web_settings) = WebViewExt::settings(&view) {
        web_settings.set_enable_media_stream(true);
        web_settings.set_enable_webrtc(true);
        web_settings.set_enable_mediasource(true);
        web_settings.set_enable_encrypted_media(true);
        web_settings.set_media_playback_requires_user_gesture(false);
        web_settings.set_javascript_can_access_clipboard(true);
        web_settings.set_enable_smooth_scrolling(behavior.active_smooth_scrolling);
        web_settings.set_enable_developer_extras(devtools);
        if settings.troubleshooting().disable_hardware_acceleration {
            web_settings.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Never);
        }
    }
    view.connect_permission_request(|_view, request| {
        let allowed = request.is::<UserMediaPermissionRequest>()
            || request.is::<NotificationPermissionRequest>()
            || request.is::<DeviceInfoPermissionRequest>();
        if allowed {
            request.allow();
        } else {
            request.deny();
        }
        true
    });
    if let Some(context) = view.context() {
        if let Some(security) = context.security_manager() {
            security.register_uri_scheme_as_cors_enabled(config::LOCAL_APP_SCHEME);
        }
        apply_spellcheck(&context, spellcheck["enabled"].as_bool().unwrap_or(true), &webkit_spellcheck_languages(spellcheck));
    }
}

fn apply_spellcheck(context: &webkit2gtk::WebContext, enabled: bool, languages: &[String]) {
    use webkit2gtk::WebContextExt;
    context.set_spell_checking_enabled(enabled);
    let tags: Vec<&str> = languages.iter().map(String::as_str).collect();
    context.set_spell_checking_languages(&tags);
}

/// Launches a fresh copy of this executable once this one has exited.
fn spawn_replacement(raw_args: &[String], protocol: &str) {
    let Ok(exe) = std::env::current_exe() else { return };
    let args: Vec<&String> = raw_args
        .iter()
        .skip(1)
        .filter(|arg| !arg.starts_with(&format!("{protocol}://")) && arg.as_str() != "--start-minimized")
        .collect();
    let result = std::process::Command::new(exe)
        .args(args)
        .env("FLUXER_RELAUNCH_WAIT_PID", std::process::id().to_string())
        .spawn();
    if let Err(error) = result {
        log::error!("Relaunch failed: {error}");
    }
}

struct MainWindow {
    window: Window,
    webview: WebView,
    host: Arc<Host>,
    tray: Tray,
    revealed: bool,
    start_hidden: bool,
    restore_maximized: bool,
    normal_state: WindowState,
}

impl MainWindow {
    fn eval(&self, script: &str) {
        if let Err(error) = self.webview.evaluate_script(script) {
            log::debug!("evaluate_script failed: {error}");
        }
    }

    fn emit(&self, channel: &str, args: Vec<Value>) {
        self.eval(&emit_script(channel, &args));
    }

    fn set_visible(&mut self, visible: bool) {
        if visible {
            self.window.set_visible(true);
            self.window.set_minimized(false);
            self.window.set_focus();
        } else {
            self.remember_geometry();
            self.window.set_visible(false);
        }
        if self.host.flags.visible.swap(visible, Ordering::SeqCst) != visible {
            self.emit("window-shown-change", vec![json!(visible)]);
        }
        self.tray.refresh_menu(visible);
    }

    fn reveal(&mut self) {
        if self.revealed {
            return;
        }
        self.revealed = true;
        if self.start_hidden && self.tray.is_active() {
            return;
        }
        self.set_visible(true);
        if self.restore_maximized {
            self.window.set_maximized(true);
        }
        if self.start_hidden {
            self.window.set_minimized(true);
        }
    }

    fn remember_geometry(&mut self) {
        if self.window.is_maximized() || self.window.is_minimized() || !self.window.is_visible() {
            return;
        }
        let scale = self.window.scale_factor();
        let size: LogicalSize<f64> = self.window.inner_size().to_logical(scale);
        self.normal_state.width = size.width.max(config::MIN_WINDOW_WIDTH);
        self.normal_state.height = size.height.max(config::MIN_WINDOW_HEIGHT);
        if let Ok(position) = self.window.outer_position() {
            let position: LogicalPosition<f64> = position.to_logical(scale);
            self.normal_state.x = Some(position.x.round() as i32);
            self.normal_state.y = Some(position.y.round() as i32);
        }
    }

    fn save_state(&mut self) {
        if !self.host.settings.window_behavior().remember_window_state {
            return;
        }
        self.remember_geometry();
        let mut state = self.normal_state;
        state.is_maximized = self.window.is_maximized();
        config::save_window_state(&self.host.user_data, &state);
    }

    fn apply_behavior(&mut self) {
        let behavior = self.host.settings.window_behavior();
        let prefers_dark = self.host.appearance.current().prefers_dark();
        self.tray.apply(&behavior, prefers_dark, self.host.flags.visible());
    }

    fn sync_maximized(&self) {
        let maximized = self.window.is_maximized();
        if self.host.flags.maximized.swap(maximized, Ordering::SeqCst) != maximized {
            self.emit("window-maximize-change", vec![json!(maximized)]);
        }
    }
}

pub fn run(options: AppOptions) -> Result<()> {
    let AppOptions {
        channel,
        args,
        raw_args,
        user_data,
        cache_dir,
        renderer_dir,
        runtime,
        single_instance,
        single_instance_path,
    } = options;

    let event_loop: EventLoop<UserEvent> = tao::event_loop::EventLoopBuilder::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let http = build_http_client()?;
    let settings = Arc::new(DesktopSettings::load(&user_data));
    let storage = Arc::new(AppStorage::open(&user_data));
    let plans = Arc::new(RuntimePlans::new(http.clone(), Arc::clone(&storage), args.instance.clone()));
    let attachments = Arc::new(AttachmentAuthorization::default());
    let appearance = AppearanceWatcher::new();

    // Events raised off the GTK thread go through the proxy as scripts.
    let event_proxy = Mutex::new(proxy.clone());
    let events: platform::EventSink = Arc::new(move |channel: &str, args: Vec<Value>| {
        let _ = event_proxy
            .lock()
            .expect("proxy lock")
            .send_event(UserEvent::Script(emit_script(channel, &args)));
    });
    let activate_proxy = Mutex::new(proxy.clone());
    let activate: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = activate_proxy.lock().expect("proxy lock").send_event(UserEvent::Window(WindowCommand::Show));
    });
    let notifications = Notifications::new(channel, cache_dir.clone(), http.clone(), Arc::clone(&events), activate);
    let downloads = Downloads::new(http.clone(), Arc::clone(&events));

    let spellcheck = default_spellcheck_state();
    let host = Arc::new(Host {
        channel,
        user_data: user_data.clone(),
        cache_dir: cache_dir.clone(),
        settings: Arc::clone(&settings),
        storage: Arc::clone(&storage),
        plans: Arc::clone(&plans),
        attachments: Arc::clone(&attachments),
        notifications,
        downloads,
        appearance: Arc::clone(&appearance),
        http: http.clone(),
        runtime: runtime.clone(),
        flags: WindowFlags::default(),
        handoffs: Mutex::new(HashMap::new()),
        portable: args.portable,
        webkit_version: webkit_version(),
        initial_deep_link: Mutex::new(args.deep_link.clone()),
        spellcheck: Mutex::new(spellcheck.clone()),
        badge: Mutex::new(0),
        proxy: Mutex::new(proxy.clone()),
    });

    {
        let watcher = Arc::clone(&appearance);
        let events = Arc::clone(&events);
        runtime.spawn(async move {
            watcher.run(move |snapshot| events("linux-appearance-changed", vec![snapshot])).await;
        });
    }

    if let Some(listener) = single_instance {
        let proxy = Mutex::new(proxy.clone());
        crate::single_instance::listen(listener, move |argv| {
            let _ = proxy.lock().expect("proxy lock").send_event(UserEvent::SecondInstance(argv));
        });
    }

    let protocol = Arc::new(LocalAppProtocol {
        renderer_dir,
        plans: Arc::clone(&plans),
        settings: Arc::clone(&settings),
        http: http.clone(),
        attachments: Arc::clone(&attachments),
        on_upload_progress: {
            let events = Arc::clone(&events);
            Box::new(move |progress| events("upload-progress", vec![progress]))
        },
    });

    // Window ------------------------------------------------------------------
    let behavior = settings.launch_window_behavior().clone();
    let saved = if behavior.remember_window_state {
        config::load_window_state(&user_data)
    } else {
        WindowState::default()
    };
    let mut builder = WindowBuilder::new()
        .with_title(channel.product_name())
        .with_inner_size(LogicalSize::new(saved.width, saved.height))
        .with_min_inner_size(LogicalSize::new(config::MIN_WINDOW_WIDTH, config::MIN_WINDOW_HEIGHT))
        .with_decorations(behavior.active_use_native_title_bar)
        .with_visible(false)
        .with_window_icon(window_icon(channel));
    if let (Some(x), Some(y)) = (saved.x, saved.y) {
        builder = builder.with_position(LogicalPosition::new(x, y));
    }
    let window = builder.build(&event_loop).context("creating the main window")?;

    // Webview -----------------------------------------------------------------
    let mut web_context = WebContext::new(Some(user_data.join("webkit")));
    let init_script = BRIDGE_SCRIPT.replace(
        "__FLUXER_BOOT__",
        &boot_json(channel, &settings, storage.is_available()).to_string(),
    );
    let protocol_handler = {
        let protocol = Arc::clone(&protocol);
        let runtime = runtime.clone();
        move |_id: wry::WebViewId, request: http::Request<Vec<u8>>, responder: wry::RequestAsyncResponder| {
            let protocol = Arc::clone(&protocol);
            runtime.spawn(async move {
                let response = protocol.handle(request).await;
                responder.respond(response);
            });
        }
    };
    let ipc_handler = {
        let host = Arc::clone(&host);
        move |request: http::Request<String>| {
            if !is_app_url(&request.uri().to_string()) {
                log::warn!("Ignored a bridge message from {}", request.uri());
                return;
            }
            let Ok(message) = serde_json::from_str::<Value>(request.body()) else { return };
            let channel = message.get("channel").and_then(Value::as_str).unwrap_or_default().to_owned();
            let args = match message.get("args") {
                Some(Value::Array(args)) => args.clone(),
                _ => Vec::new(),
            };
            match message.get("kind").and_then(Value::as_str) {
                Some("invoke") => {
                    let id = message.get("id").cloned().unwrap_or(Value::Null);
                    if !id.is_u64() {
                        return;
                    }
                    let host = Arc::clone(&host);
                    let runtime = host.runtime.clone();
                    runtime.spawn(async move {
                        let result = ipc::invoke(Arc::clone(&host), &channel, args).await;
                        host.settle(&id, result);
                    });
                }
                Some("send") => {
                    let _guard = host.runtime.enter();
                    ipc::send(&host, &channel, args);
                }
                _ => {}
            }
        }
    };
    let navigation_proxy = proxy.clone();
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(config::landing_url(&user_data))
        .with_initialization_script(init_script)
        .with_asynchronous_custom_protocol(config::LOCAL_APP_SCHEME.to_owned(), protocol_handler)
        .with_ipc_handler(ipc_handler)
        .with_devtools(args.devtools || channel == BuildChannel::Development)
        .with_clipboard(true)
        .with_navigation_handler(|url: String| {
            // Frames (embeds) may load the web; the top-level page leaving the
            // app is caught by the page-load handler below.
            if is_app_url(&url)
                || ["about:", "blob:", "data:", "http:", "https:"].iter().any(|p| url.starts_with(p))
            {
                return true;
            }
            let _ = platform::open_external(&url);
            false
        })
        .with_new_window_req_handler(|url: String, _features| {
            if let Err(error) = platform::open_external(&url) {
                log::debug!("Refused to open {url}: {error:#}");
            }
            NewWindowResponse::Deny
        })
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Started) && !is_app_url(&url) && url != "about:blank" {
                let _ = navigation_proxy.send_event(UserEvent::LeftApp(url));
            }
        })
        .build_gtk({
            use tao::platform::unix::WindowExtUnix;
            window.default_vbox().context("the window has no GTK container")?
        })
        .context("creating the webview")?;
    configure_webkit(&webview, &settings, args.devtools || channel == BuildChannel::Development, &spellcheck);

    let mut main = MainWindow {
        window,
        webview,
        host: Arc::clone(&host),
        tray: Tray::new(channel),
        revealed: false,
        start_hidden: args.start_minimized,
        restore_maximized: saved.is_maximized,
        normal_state: saved,
    };
    main.apply_behavior();

    tray_icon::menu::MenuEvent::set_event_handler(Some({
        let proxy = Mutex::new(proxy.clone());
        Arc::new(move |event: tray_icon::menu::MenuEvent| {
            let _ = proxy.lock().expect("proxy lock").send_event(UserEvent::Menu(event.id.0.clone()));
        })
    }));

    {
        let proxy = Mutex::new(proxy.clone());
        runtime.spawn(async move {
            tokio::time::sleep(REVEAL_FALLBACK).await;
            let _ = proxy.lock().expect("proxy lock").send_event(UserEvent::Window(WindowCommand::RevealFallback));
        });
    }

    let protocol_name = channel.deep_link_protocol();
    let mut web_context = Some(web_context);
    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        let quit = |main: &mut MainWindow, control_flow: &mut ControlFlow| {
            main.save_state();
            main.tray = Tray::new(channel);
            if let Some(path) = &single_instance_path {
                let _ = std::fs::remove_file(path);
            }
            *control_flow = ControlFlow::Exit;
        };
        match event {
            Event::NewEvents(StartCause::Init) => {}
            Event::UserEvent(UserEvent::Script(script)) => main.eval(&script),
            Event::UserEvent(UserEvent::Window(command)) => match command {
                WindowCommand::Minimize => main.window.set_minimized(true),
                WindowCommand::ToggleMaximize => {
                    let maximized = main.window.is_maximized();
                    if !maximized {
                        main.remember_geometry();
                    }
                    main.window.set_maximized(!maximized);
                }
                WindowCommand::Close => handle_close(&mut main, control_flow, &quit),
                WindowCommand::Drag => {
                    let _ = main.window.drag_window();
                }
                WindowCommand::Flash(true) if !main.window.is_focused() => {
                    main.window.request_user_attention(Some(UserAttentionType::Informational));
                }
                WindowCommand::Flash(_) | WindowCommand::StopFlash => main.window.request_user_attention(None),
                WindowCommand::Zoom(factor) => {
                    let _ = main.webview.zoom(factor);
                }
                WindowCommand::FirstContentPainted | WindowCommand::RevealFallback => main.reveal(),
                WindowCommand::Relaunch => {
                    if let Some(path) = &single_instance_path {
                        let _ = std::fs::remove_file(path);
                    }
                    spawn_replacement(&raw_args, protocol_name);
                    quit(&mut main, control_flow);
                }
                WindowCommand::ApplyBehavior => main.apply_behavior(),
                WindowCommand::TrayState(state) => {
                    main.tray.state.merge(state);
                    main.tray.refresh_menu(main.host.flags.visible());
                }
                WindowCommand::Locale(strings) => {
                    main.tray.set_strings(strings);
                    main.tray.refresh_menu(main.host.flags.visible());
                }
                WindowCommand::Show => {
                    main.revealed = true;
                    main.set_visible(true);
                }
            },
            Event::UserEvent(UserEvent::SecondInstance(argv)) => {
                let launch = LaunchArgs::parse(argv, protocol_name);
                main.revealed = true;
                main.set_visible(true);
                if let Some(link) = launch.deep_link {
                    main.emit("deep-link", vec![json!(link)]);
                }
            }
            Event::UserEvent(UserEvent::Menu(id)) => match TrayCommand::from_menu_id(&id) {
                Some(TrayCommand::ToggleWindow) => {
                    let visible = main.host.flags.visible() && !main.window.is_minimized();
                    main.revealed = true;
                    main.set_visible(!visible);
                }
                Some(TrayCommand::OpenSettings) => {
                    main.revealed = true;
                    main.set_visible(true);
                    main.emit("open-settings", vec![]);
                }
                Some(TrayCommand::SetStatus(status)) => {
                    main.tray.state.merge(Map::from_iter([("presenceStatus".to_owned(), json!(status))]));
                    main.tray.refresh_menu(main.host.flags.visible());
                    main.emit("tray-action", vec![json!({"action": "set-status", "status": status})]);
                }
                Some(TrayCommand::ToggleMute) => main.emit("tray-action", vec![json!({"action": "toggle-mute"})]),
                Some(TrayCommand::ToggleDeafen) => main.emit("tray-action", vec![json!({"action": "toggle-deafen"})]),
                Some(TrayCommand::DisconnectVoice) => {
                    main.emit("tray-action", vec![json!({"action": "disconnect-voice"})])
                }
                Some(TrayCommand::ToggleCustomCss) => {
                    main.emit("tray-action", vec![json!({"action": "toggle-custom-css"})])
                }
                Some(TrayCommand::CopyBuildInfo) => {
                    if let Some(info) = main.tray.state.build_info() {
                        if let Ok(mut clipboard) = arboard::Clipboard::new() {
                            let _ = clipboard.set_text(info);
                        }
                    }
                }
                Some(TrayCommand::Restart) => main.host.command(WindowCommand::Relaunch),
                Some(TrayCommand::Quit) => quit(&mut main, control_flow),
                None => {}
            },
            Event::UserEvent(UserEvent::Spellcheck { enabled, languages }) => {
                use webkit2gtk::WebViewExt;
                use wry::WebViewExtUnix;
                if let Some(context) = main.webview.webview().context() {
                    apply_spellcheck(&context, enabled, &languages);
                }
            }
            Event::UserEvent(UserEvent::LeftApp(url)) => {
                log::info!("Opening {url} outside the app");
                let _ = platform::open_external(&url);
                let _ = main.webview.load_url(&config::landing_url(&main.host.user_data));
            }
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::CloseRequested => handle_close(&mut main, control_flow, &quit),
                WindowEvent::Resized(_) => {
                    main.sync_maximized();
                    let behavior = main.host.settings.window_behavior();
                    if main.window.is_minimized() && behavior.minimize_to_tray && main.tray.is_active() {
                        main.set_visible(false);
                    } else {
                        main.remember_geometry();
                    }
                }
                WindowEvent::Moved(_) => main.remember_geometry(),
                WindowEvent::Focused(true) => main.window.request_user_attention(None),
                _ => {}
            },
            Event::LoopDestroyed => {
                web_context.take();
            }
            _ => {}
        }
    });
}

fn handle_close(
    main: &mut MainWindow,
    control_flow: &mut ControlFlow,
    quit: &impl Fn(&mut MainWindow, &mut ControlFlow),
) {
    let behavior = main.host.settings.window_behavior();
    if behavior.close_to_tray && main.tray.is_active() {
        main.save_state();
        main.set_visible(false);
    } else {
        quit(main, control_flow);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_are_json_safe() {
        let script = emit_script("deep-link", &[json!("fluxer://x\"</script>")]);
        assert!(script.contains(r#"emit("deep-link",["fluxer://x\"</script>"])"#));
        let settle = settle_script(&json!(7), Err(anyhow::anyhow!("nope")));
        assert!(settle.contains("settle(7,false,\"nope\")"));
    }

    #[test]
    fn spellcheck_languages_use_webkit_tags() {
        let state = json!({"languages": ["en-GB", "de-DE"]});
        assert_eq!(webkit_spellcheck_languages(&state), vec!["en_GB", "de_DE"]);
    }
}

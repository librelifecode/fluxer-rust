// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fluxer for Linux: a native shell around the Fluxer web app, replacing the
//! Electron build with tao, wry and WebKitGTK.

mod app;
mod config;
mod downloads;
mod ipc;
mod platform;
mod protocol;
mod runtime;
mod single_instance;
mod store;
mod tray;

// The SQLite storage shared with the Electron build, compiled in directly so
// the database format stays identical.
#[allow(dead_code)]
#[path = "../../native/app-store/src/accounts.rs"]
mod accounts;
#[allow(dead_code)]
#[path = "../../native/app-store/src/import.rs"]
mod import;
#[allow(dead_code)]
#[path = "../../native/app-store/src/model.rs"]
mod model;
#[allow(dead_code)]
#[path = "../../native/app-store/src/scoped_storage.rs"]
mod scoped_storage;

use anyhow::{Context, Result};
use config::{BuildChannel, LaunchArgs};
use std::time::{Duration, Instant};

/// After a relaunch, waits for the previous process to let go of the data
/// directory.
fn wait_for_previous_process() {
    let Some(pid) = std::env::var("FLUXER_RELAUNCH_WAIT_PID").ok().and_then(|p| p.parse::<u32>().ok()) else {
        return;
    };
    // SAFETY: removing a variable before any other thread exists.
    unsafe { std::env::remove_var("FLUXER_RELAUNCH_WAIT_PID") };
    let proc_path = format!("/proc/{pid}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::path::Path::new(&proc_path).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    wait_for_previous_process();

    let channel = BuildChannel::from_build_env();
    let raw_args: Vec<String> = std::env::args().collect();
    let args = LaunchArgs::parse(raw_args.clone(), channel.deep_link_protocol());

    // WebKitGTK's DMA-BUF renderer is unreliable on NVIDIA's proprietary driver.
    if std::path::Path::new("/proc/driver/nvidia/version").exists()
        && std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none()
    {
        // SAFETY: no other threads have been started yet.
        unsafe { std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1") };
    }

    let user_data = config::resolve_user_data_dir(channel, &args);
    std::fs::create_dir_all(&user_data).with_context(|| format!("creating {}", user_data.display()))?;
    let cache_dir = if args.portable {
        user_data.join("Cache")
    } else {
        dirs::cache_dir()
            .unwrap_or_else(|| user_data.join("Cache"))
            .join(user_data.file_name().unwrap_or_default())
    };
    let _ = std::fs::create_dir_all(&cache_dir);

    let socket_path = single_instance::socket_path(channel.app_id(), &user_data);
    let listener = match single_instance::acquire(channel.app_id(), &user_data, &raw_args) {
        single_instance::Instance::Forwarded => {
            log::info!("{} is already running; handed the launch over", channel.product_name());
            return Ok(());
        }
        single_instance::Instance::Primary(listener) => listener,
    };

    gtk::glib::set_prgname(Some(channel.app_id()));
    gtk::glib::set_application_name(channel.product_name());

    let renderer_dir = config::resolve_renderer_dir(&args);
    match &renderer_dir {
        Some(dir) => log::info!("Serving the web app from {}", dir.display()),
        None => log::warn!("No built web app found; set FLUXER_RENDERER_DIR or pass --fluxer-renderer-dir"),
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("fluxer-worker")
        .enable_all()
        .build()
        .context("starting the async runtime")?;

    // Custom and portable profiles must not take over the system's
    // `fluxer://` handler.
    if !args.portable && args.user_data_dir.is_none() {
        platform::register_desktop_entry(channel, tray::icon_set(channel).app_png);
    }

    let has_listener = listener.is_some();
    app::run(app::AppOptions {
        channel,
        args,
        raw_args,
        user_data,
        cache_dir,
        renderer_dir,
        runtime: runtime.handle().clone(),
        single_instance: listener,
        single_instance_path: has_listener.then_some(socket_path),
    })
}

// SPDX-License-Identifier: AGPL-3.0-or-later

mod app_dev_server;
mod app_wasm;
mod appimage;
mod calver;
mod common;
mod desktop;
mod desktop_native;
mod functions;
mod release;
mod schema;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "fluxer-ci")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
    AppDevServer(app_dev_server::AppDevServerArgs),
    BuildAppWasm(app_wasm::BuildAppWasmArgs),
    BuildDesktop(desktop::BuildDesktopArgs),
    BuildDesktopNativeAddon(desktop_native::BuildDesktopNativeAddonArgs),
    CleanSchemaGeneratedFiles(schema::CleanSchemaGeneratedFilesArgs),
    Release(release::ReleaseArgs),
    ResolveCalver(calver::ResolveCalverArgs),
}

pub async fn run() -> Result<()> {
    match Cli::parse().command {
        Command::AppDevServer(args) => app_dev_server::run(args).await,
        Command::BuildAppWasm(args) => app_wasm::run_build_app_wasm(args),
        Command::BuildDesktop(args) => desktop::run(args).await,
        Command::BuildDesktopNativeAddon(args) => {
            desktop_native::run_build_desktop_native_addon(args)
        }
        Command::CleanSchemaGeneratedFiles(args) => schema::run_clean_generated_files(args),
        Command::Release(args) => release::run(args).await,
        Command::ResolveCalver(args) => calver::run(args),
    }
}

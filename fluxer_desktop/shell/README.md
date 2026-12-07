# Fluxer for Linux — native Rust shell

A Rust replacement for the Electron build of `fluxer_desktop` on Linux. It
hosts the same `fluxer_app` web app in WebKitGTK (via `wry`/`tao`) and
re-implements the `window.electron` bridge the web app expects.

## Build and run

System packages (Debian/Ubuntu names): `libwebkit2gtk-4.1-dev`,
`libgtk-3-dev`, `libayatana-appindicator3-dev`, `libxdo-dev`.

```bash
cargo build -p fluxer_desktop_shell --release
```

```bash
(cd fluxer_app && pnpm build)
```

```bash
./target/release/fluxer --fluxer-renderer-dir fluxer_app/dist
```

The renderer is looked up in `--fluxer-renderer-dir`, `$FLUXER_RENDERER_DIR`,
next to the executable (`renderer/`, `resources/renderer/`),
`/usr/{lib,share}/fluxer/renderer`, then `fluxer_app/dist` in a checkout.

Build-time environment: `BUILD_CHANNEL` (`stable`/`canary`/`development`),
`BUILD_VERSION`, `FLUXER_OFFLINE`, `FLUXER_LAUNCH_COMMAND`.

Useful flags: `--fluxer-instance <url>`, `--fluxer-user-data-dir <dir>`,
`--fluxer-portable`, `--start-minimized`, `--fluxer-devtools`.

## Compatibility

It uses the Electron build's data directory (`~/.config/fluxer`, …),
`settings.json`, `window-state.json`, `last-route.json` and the
`desktop-app-store.sqlite3` database (the `native/app-store` code is compiled
in directly), so accounts and settings carry over in both directions. The
desktop id, WM class and `fluxer://` scheme are the same too.

## Layout

| File | Role |
| --- | --- |
| `main.rs` | Startup: arguments, single instance, runtime, desktop entry |
| `app.rs` | Window, webview, event loop, `Host` shared with the bridge |
| `bridge.js` | The renderer half of `window.electron` |
| `ipc.rs` | Bridge channel handlers |
| `protocol.rs` | `fluxer-app://app/` — files, CSP, `/api` and `/proxy` forwarding |
| `runtime.rs` | Instance discovery (`.well-known/fluxer`) and runtime plans |
| `store.rs` | Account and scoped storage over the shared SQLite store |
| `platform.rs` | Notifications, launcher badge, portal appearance, idle, autostart, desktop entry |
| `downloads.rs` | Downloads list and media-to-clipboard |
| `tray.rs` | AppIndicator tray icon and menu |
| `single_instance.rs` | Forwards later launches (deep links) to the running copy |

## Not ported

These report themselves as unavailable to the web app, which already handles
that for the web build: voice/native audio capture and virtual mic, global
shortcuts, passkeys/WebAuthn bridge, the updater, the native account engine
and gateway socket, popout windows, the screen-share source picker (WebKit's
portal picker is used instead), and legacy data harvest.

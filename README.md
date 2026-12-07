# Fluxer, in Rust, for Linux

Two Rust desktop apps for [Fluxer](https://fluxer.com), the free and open
source chat app:

| App | What it is | Where |
| --- | --- | --- |
| **Native client** (`fluxer-native`) | A Fluxer client written entirely in Rust. The UI is drawn with [iced](https://iced.rs) and it talks to the Fluxer API and gateway directly. No browser engine, no web view. | [`fluxer_desktop/client`](fluxer_desktop/client) |
| **Rust shell** (`fluxer`) | A drop-in replacement for the Electron build on Linux. It runs the official Fluxer web app in WebKitGTK and implements the desktop bridge the app expects, sharing settings and accounts with the Electron build. | [`fluxer_desktop/shell`](fluxer_desktop/shell) |

This repository is a fork of
[fluxerapp/fluxer](https://github.com/fluxerapp/fluxer), slimmed down to the
desktop side: the server, admin panel, docs site and deployment files are
gone. Both apps connect to the official instance (`web.fluxer.app`) or any
self-hosted one.

## Native client

```bash
cargo run -p fluxer_native_client --release
```

Signing in works against any instance, including the captcha (solved
natively) and two-factor codes. Then you get:

- servers, channels and direct messages, with avatars and live updates
- message history with replies, edits, deletes, markdown, embeds and inline
  images
- emoji: custom server emoji, large emoji-only messages, `:shortcodes:` and
  an emoji picker
- GIFs: a GIF picker with search, and animated GIFs and WebP everywhere
- file uploads with the `+` button or drag and drop
- reactions, replies and typing indicators

Not there yet: voice and video, video playback, notifications and unread
state, member lists, threads, profiles and settings. The full list is in the
[client README](fluxer_desktop/client/README.md).

To run it you need a Vulkan or OpenGL driver (iced falls back to software
rendering), a colour emoji font such as Noto Color Emoji, and
`xdg-desktop-portal` for the file picker. The session is stored in
`~/.config/fluxer-native/`.

## Rust shell

The shell needs the web app built first and some WebKitGTK packages
(Debian/Ubuntu names): `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`,
`libayatana-appindicator3-dev`, `libxdo-dev`.

```bash
(cd fluxer_app && pnpm install && pnpm build)
```

```bash
cargo run -p fluxer_desktop_shell --release -- --fluxer-renderer-dir fluxer_app/dist
```

Building the web app needs Node with pnpm, plus the Rust `wasm32` target for
its WebAssembly parts. The [shell README](fluxer_desktop/shell/README.md)
covers options, data directories and what isn't ported from Electron.

## What's in the repository

| Path | Contents |
| --- | --- |
| `fluxer_desktop/client` | The native client |
| `fluxer_desktop/shell` | The Rust shell |
| `fluxer_desktop` | The upstream Electron desktop app and its native Rust modules (the shell reuses its app store) |
| `fluxer_app` | The Fluxer web app, which the shell hosts |
| `packages` | Shared libraries for the web app, including the markdown parser both Rust apps use |
| `fluxer_static` | Static assets for the web app |
| `tools` | Build tooling for the web app and desktop builds |

## Tests

```bash
cargo test -p fluxer_native_client -p fluxer_desktop_shell -p fluxer_markdown_parser
```

```bash
cargo test -p fluxer_native_client -- --ignored
```

The ignored tests talk to the live `web.fluxer.app`. They never sign in, but
one reads GIF listings with your saved session if there is one.

## Upstream

Fluxer itself (the server, the web and mobile apps, self-hosting docs) lives
at [fluxerapp/fluxer](https://github.com/fluxerapp/fluxer) and
[fluxer.com](https://fluxer.com). Fluxer takes bug reports at
[feedback.fluxer.com](https://feedback.fluxer.com). Problems with the Rust apps
in this fork belong here, not there.

## License

[AGPL-3.0-or-later](LICENSE), the same as Fluxer.

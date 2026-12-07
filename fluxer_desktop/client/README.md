# Fluxer native client (Rust, no web view)

A Fluxer client written entirely in Rust: the UI is drawn with
[iced](https://iced.rs), and it talks to the Fluxer REST API and gateway
directly. There is no browser engine involved.

```bash
cargo run -p fluxer_native_client --release
```

Linux needs a Vulkan/GL driver (iced falls back to a software renderer).

## What works

- Sign-in to any instance (`.well-known/fluxer` discovery), with the ALTCHA
  proof-of-work captcha solved natively and TOTP two-factor codes.
- Live updates over the gateway (identify, resume, heartbeats, reconnect with
  backoff; expired sessions return to sign-in).
- Server rail with icons, categorised channel list, direct messages.
- Message history with "load older", grouping, avatars, role colours,
  replies, edited markers, image attachments inline, other files as links,
  link embeds.
- Markdown via the repository's own `fluxer_markdown_parser` (bold, italic,
  underline, strike, spoilers, code, code blocks, quotes, alerts, headings,
  lists, tables, mentions, timestamps, emoji, links).
- Sending (optimistic, reconciled by nonce), editing and deleting your own
  messages, typing indicator sent.

The session is stored in `~/.config/fluxer-native/session.json` (mode 0600);
override the folder with `FLUXER_NATIVE_CONFIG_DIR`.

## Not yet

Voice and video, uploads, reactions, threads and forums, member list and
presence, typing indicators from others, unread state and notifications,
custom emoji images, user profiles, settings, passkey/security-key sign-in,
registration, invites, search.

## Tests

```bash
cargo test -p fluxer_native_client
```

```bash
cargo test -p fluxer_native_client -- --ignored
```

The ignored tests contact the live `web.fluxer.app` (discovery and gateway
HELLO only; they never sign in).

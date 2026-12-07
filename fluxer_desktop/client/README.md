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
- Server rail with icons, categorised channel list, direct messages with
  avatars (and who is typing).
- Message history with "load older", grouping, avatars, role colours,
  replies, edited markers, image attachments inline, other files as links,
  link embeds with their images and thumbnails.
- Animated GIF and WebP playback (attachments, GIF embeds, custom emoji),
  decoded natively and stepped on a timer; off-screen animations are freed.
- Emoji: Unicode emoji (colour font), custom server emoji as images, large
  emoji-only messages, `:shortcode:` expansion when sending, and an emoji
  picker with search, categories and the servers' own emoji.
- GIF picker: featured categories, trending and search through the
  instance's GIF provider; picking one sends it.
- File uploads: the `+` button (desktop file portal) or drag and drop, up to
  10 files per message, sent through the presigned single/multipart upload
  flow.
- Reactions: shown under messages, toggled with a click, added through the
  picker; kept live from gateway events.
- Replies (hover a message → Reply), typing indicators from others.
- Markdown via the repository's own `fluxer_markdown_parser` (bold, italic,
  underline, strike, spoilers, code, code blocks, quotes, alerts, headings,
  lists, tables, mentions, timestamps, emoji, links).
- Sending (optimistic, reconciled by nonce), editing and deleting your own
  messages, typing indicator sent. Escape closes pickers and cancels edits
  and replies.

The session is stored in `~/.config/fluxer-native/session.json` (mode 0600);
override the folder with `FLUXER_NATIVE_CONFIG_DIR`.

## Not yet

Voice and video (and video playback: GIFs show their animated still, other
videos are links), pasting images from the clipboard, upload progress,
stickers, threads and forums, member list and presence, unread state and
notifications, user profiles, settings, passkey/security-key sign-in,
registration, invites, search.

## Tests

```bash
cargo test -p fluxer_native_client
```

```bash
cargo test -p fluxer_native_client -- --ignored
```

The ignored tests contact the live `web.fluxer.app` (discovery and gateway
HELLO; they never sign in). One also lists GIFs with the saved session when
there is one, read-only.

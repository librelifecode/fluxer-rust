// SPDX-License-Identifier: AGPL-3.0-or-later

//! The real-time gateway connection, as an iced subscription: HELLO →
//! IDENTIFY (or RESUME), heartbeats, dispatch events, reconnects with
//! backoff.

use futures_util::{SinkExt, StreamExt};
use iced::Subscription;
use iced::futures::channel::mpsc as iced_mpsc;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

mod op {
    pub const DISPATCH: u64 = 0;
    pub const HEARTBEAT: u64 = 1;
    pub const IDENTIFY: u64 = 2;
    pub const RESUME: u64 = 6;
    pub const RECONNECT: u64 = 7;
    pub const INVALID_SESSION: u64 = 9;
    pub const HELLO: u64 = 10;
    pub const HEARTBEAT_ACK: u64 = 11;
    pub const GATEWAY_ERROR: u64 = 12;
    pub const LAZY_REQUEST: u64 = 14;
}

/// Close codes after which reconnecting cannot help.
const FATAL_CLOSE_CODES: [u16; 4] = [4004, 4010, 4011, 4012];
const AUTHENTICATION_FAILED: u16 = 4004;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Config {
    pub url: String,
    pub token: String,
}

/// Commands the UI sends to the open connection.
#[derive(Clone, Debug)]
pub enum Command {
    SubscribeGuild(String),
}

#[derive(Clone, Debug)]
pub enum Event {
    /// The connection is open; commands go through this sender.
    Connected(mpsc::UnboundedSender<Command>),
    Dispatch(String, std::sync::Arc<Value>),
    Disconnected(String),
    /// The token was rejected: sign in again.
    AuthenticationFailed,
}

pub fn subscription(config: Config) -> Subscription<Event> {
    Subscription::run_with(config, |config| {
        let config = config.clone();
        iced::stream::channel(256, async move |output| run(config, output).await)
    })
}

fn identify_payload(token: &str) -> Value {
    json!({
        "op": op::IDENTIFY,
        "d": {
            "token": token,
            "properties": {
                "os": "Linux",
                "browser": "Fluxer Native",
                "device": "",
                "locale": crate::system_locale(),
                "user_agent": format!("FluxerNative/{} (Linux)", env!("CARGO_PKG_VERSION")),
                "browser_version": env!("CARGO_PKG_VERSION"),
                "os_version": "",
                "build_version": env!("CARGO_PKG_VERSION"),
            },
            "flags": 0,
        },
    })
}

struct Session {
    id: Option<String>,
    seq: Option<u64>,
}

enum Ending {
    Retry(String),
    /// Retry with a fresh IDENTIFY.
    RetryFresh(String),
    Fatal(u16, String),
}

async fn run(config: Config, mut output: iced_mpsc::Sender<Event>) {
    let mut session = Session { id: None, seq: None };
    let mut failures: u32 = 0;
    loop {
        let ending = connect_once(&config, &mut session, &mut output, &mut failures).await;
        let reason = match ending {
            Ending::Fatal(code, reason) => {
                let event = if code == AUTHENTICATION_FAILED {
                    Event::AuthenticationFailed
                } else {
                    Event::Disconnected(format!("{reason} (code {code})"))
                };
                let _ = output.send(event).await;
                // Stay parked: the UI decides what happens next.
                std::future::pending::<()>().await;
                return;
            }
            Ending::RetryFresh(reason) => {
                session = Session { id: None, seq: None };
                reason
            }
            Ending::Retry(reason) => reason,
        };
        failures = failures.saturating_add(1);
        let _ = output.send(Event::Disconnected(reason)).await;
        let delay = Duration::from_millis((1000u64 << failures.min(5)).min(30_000)) + jitter();
        tokio::time::sleep(delay).await;
    }
}

fn jitter() -> Duration {
    Duration::from_millis(rand::random::<u64>() % 750)
}

async fn connect_once(
    config: &Config,
    session: &mut Session,
    output: &mut iced_mpsc::Sender<Event>,
    failures: &mut u32,
) -> Ending {
    let (socket, _) = match tokio_tungstenite::connect_async(&config.url).await {
        Ok(connected) => connected,
        Err(error) => return Ending::Retry(format!("Could not reach the gateway: {error}")),
    };
    let (mut sink, mut stream) = socket.split();
    let (commands_tx, mut commands) = mpsc::unbounded_channel::<Command>();

    let mut heartbeat = tokio::time::interval(Duration::from_secs(3600));
    let mut awaiting_ack = false;
    let mut hello_seen = false;
    let hello_deadline = tokio::time::sleep(Duration::from_secs(20));
    tokio::pin!(hello_deadline);

    loop {
        tokio::select! {
            _ = &mut hello_deadline, if !hello_seen => {
                return Ending::Retry("The gateway did not say hello".into());
            }
            _ = heartbeat.tick(), if hello_seen => {
                if awaiting_ack {
                    return Ending::Retry("The gateway stopped answering heartbeats".into());
                }
                let beat = json!({"op": op::HEARTBEAT, "d": session.seq});
                if sink.send(WsMessage::text(beat.to_string())).await.is_err() {
                    return Ending::Retry("The gateway connection dropped".into());
                }
                awaiting_ack = true;
            }
            command = commands.recv() => {
                let Some(command) = command else { continue };
                let payload = match command {
                    Command::SubscribeGuild(guild_id) => json!({
                        "op": op::LAZY_REQUEST,
                        "d": {"subscriptions": {guild_id: {"active": true}}},
                    }),
                };
                let _ = sink.send(WsMessage::text(payload.to_string())).await;
            }
            frame = stream.next() => {
                let text = match frame {
                    Some(Ok(WsMessage::Text(text))) => text.to_string(),
                    Some(Ok(WsMessage::Binary(_))) => continue,
                    Some(Ok(WsMessage::Close(frame))) => return close_ending(frame),
                    Some(Ok(_)) => continue,
                    Some(Err(error)) => return Ending::Retry(format!("The gateway connection failed: {error}")),
                    None => return Ending::Retry("The gateway closed the connection".into()),
                };
                let Ok(payload) = serde_json::from_str::<Value>(&text) else { continue };
                if let Some(seq) = payload.get("s").and_then(Value::as_u64) {
                    session.seq = Some(seq);
                }
                match payload.get("op").and_then(Value::as_u64) {
                    Some(op::HELLO) => {
                        hello_seen = true;
                        let interval = payload.pointer("/d/heartbeat_interval").and_then(Value::as_u64).unwrap_or(41_250);
                        let interval = Duration::from_millis(interval.max(1000));
                        // First beat after a random fraction of the interval.
                        heartbeat = tokio::time::interval_at(
                            tokio::time::Instant::now() + interval.mul_f64(rand::random::<f64>()),
                            interval,
                        );
                        let hello_reply = match (&session.id, session.seq) {
                            (Some(id), Some(seq)) => json!({"op": op::RESUME, "d": {"token": config.token, "session_id": id, "seq": seq}}),
                            _ => identify_payload(&config.token),
                        };
                        if sink.send(WsMessage::text(hello_reply.to_string())).await.is_err() {
                            return Ending::Retry("The gateway connection dropped".into());
                        }
                    }
                    Some(op::HEARTBEAT) => {
                        let beat = json!({"op": op::HEARTBEAT, "d": session.seq});
                        let _ = sink.send(WsMessage::text(beat.to_string())).await;
                    }
                    Some(op::HEARTBEAT_ACK) => awaiting_ack = false,
                    Some(op::RECONNECT) => return Ending::Retry("The gateway asked to reconnect".into()),
                    Some(op::INVALID_SESSION) => {
                        let resumable = payload.get("d").and_then(Value::as_bool).unwrap_or(false);
                        tokio::time::sleep(Duration::from_millis(1000) + jitter()).await;
                        if resumable {
                            return Ending::Retry("The gateway session needs resuming".into());
                        }
                        return Ending::RetryFresh("The gateway session expired".into());
                    }
                    Some(op::GATEWAY_ERROR) => {
                        log::warn!("Gateway error: {}", payload.get("d").cloned().unwrap_or(Value::Null));
                    }
                    Some(op::DISPATCH) => {
                        let name = payload.get("t").and_then(Value::as_str).unwrap_or_default().to_owned();
                        let data = payload.get("d").cloned().unwrap_or(Value::Null);
                        if name == "READY" {
                            session.id = data.get("session_id").and_then(Value::as_str).map(str::to_owned);
                            *failures = 0;
                            let _ = output.send(Event::Connected(commands_tx.clone())).await;
                        } else if name == "RESUMED" {
                            *failures = 0;
                            let _ = output.send(Event::Connected(commands_tx.clone())).await;
                        }
                        if output.send(Event::Dispatch(name, std::sync::Arc::new(data))).await.is_err() {
                            return Ending::Fatal(1000, "The app closed".into());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn close_ending(frame: Option<CloseFrame>) -> Ending {
    let Some(frame) = frame else {
        return Ending::Retry("The gateway closed the connection".into());
    };
    let code = u16::from(frame.code);
    let reason = if frame.reason.is_empty() { "The gateway closed the connection".to_owned() } else { frame.reason.to_string() };
    if FATAL_CLOSE_CODES.contains(&code) {
        Ending::Fatal(code, reason)
    } else if matches!(code, 4007 | 4009) {
        Ending::RetryFresh(reason)
    } else {
        Ending::Retry(reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identify_has_token_and_properties() {
        let payload = identify_payload("secret");
        assert_eq!(payload["op"], 2);
        assert_eq!(payload["d"]["token"], "secret");
        assert_eq!(payload["d"]["properties"]["os"], "Linux");
    }

    /// Connects to the live gateway and waits for HELLO (no IDENTIFY sent).
    #[tokio::test]
    #[ignore]
    async fn live_gateway_says_hello() {
        let instance = crate::api::discover(&crate::api::http_client(), crate::api::DEFAULT_INSTANCE).await.unwrap();
        let (mut socket, _) = tokio_tungstenite::connect_async(instance.gateway_url()).await.expect("connect");
        let frame = tokio::time::timeout(Duration::from_secs(15), socket.next()).await.expect("hello in time").unwrap().unwrap();
        let payload: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        println!("{payload}");
        assert_eq!(payload["op"], op::HELLO);
        let _ = socket.close(None).await;
    }
}

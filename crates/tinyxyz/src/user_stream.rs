//! Lock-free actor-based WebSocket stream for Tiny's authenticated user channel
//! (`wss://account.tiny.xyz/v1/ws/user`).
//!
//! Zero `Mutex`: single-owner Tokio actor + `ArcSwap` state snapshots + `broadcast` events.

use arc_swap::ArcSwap;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::account_state::AccountState;
use crate::client::TinyClient;
use crate::cred::user_auth_message;
use crate::types::UserEvent;

pub const USER_WS_URL: &str = "wss://account.tiny.xyz/v1/ws/user";

#[derive(Debug, Clone)]
pub enum UserStreamEvent {
    Live,
    Resync { account: String },
    Listen { account: String, ok: bool },
    Event(UserEvent),
    Error(String),
}

enum UserCmd {
    Stop,
}

pub struct UserStreamHandle {
    cmd_tx: mpsc::Sender<UserCmd>,
    events_tx: broadcast::Sender<UserStreamEvent>,
    states: Arc<ArcSwap<HashMap<String, AccountState>>>,
}

impl UserStreamHandle {
    /// Spawns the lock-free user stream actor. Requires credentials on `client`.
    pub fn spawn(client: Arc<TinyClient>, sub_wallets: Vec<String>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (events_tx, _) = broadcast::channel(256);
        let states = Arc::new(ArcSwap::from_pointee(HashMap::new()));

        let actor_states = Arc::clone(&states);
        let actor_events = events_tx.clone();

        tokio::spawn(async move {
            run_user_actor(client, sub_wallets, cmd_rx, actor_events, actor_states).await;
        });

        Self {
            cmd_tx,
            events_tx,
            states,
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<UserStreamEvent> {
        self.events_tx.subscribe()
    }

    pub async fn stop(&self) {
        let _ = self.cmd_tx.send(UserCmd::Stop).await;
    }

    /// Wait-free snapshot read of all synced account states.
    pub fn states_snapshot(&self) -> Arc<HashMap<String, AccountState>> {
        self.states.load_full()
    }
}

async fn run_user_actor(
    client: Arc<TinyClient>,
    sub_wallets: Vec<String>,
    mut cmd_rx: mpsc::Receiver<UserCmd>,
    events_tx: broadcast::Sender<UserStreamEvent>,
    states_pub: Arc<ArcSwap<HashMap<String, AccountState>>>,
) {
    let Some(creds) = client.credentials().cloned() else {
        let _ = events_tx.send(UserStreamEvent::Error(
            "UserStream requires TINY_ADDRESS, TINY_API_KEY, TINY_SECRET".to_string(),
        ));
        return;
    };
    let own = creds.address_lower();
    let subs: Vec<String> = sub_wallets
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| s != &own)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let ws_url = client.endpoints().user_ws_url.clone();
    let mut states: HashMap<String, AccountState> = HashMap::new();
    let mut attempt: u32 = 0;

    'reconnect: loop {
        let ws_stream =
            match tokio::time::timeout(Duration::from_secs(15), connect_async(ws_url.as_str()))
                .await
            {
                Ok(Ok((ws, _))) => {
                    attempt = 0;
                    ws
                }
                Ok(Err(e)) => {
                    let _ = events_tx.send(UserStreamEvent::Error(format!(
                        "user ws connect failed: {e}"
                    )));
                    let wait =
                        Duration::from_millis((1_000_u64 * (1_u64 << attempt.min(4))).min(15_000));
                    attempt = attempt.saturating_add(1);
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => continue 'reconnect,
                        cmd = cmd_rx.recv() => {
                            if matches!(cmd, None | Some(UserCmd::Stop)) {
                                return;
                            }
                            continue 'reconnect;
                        }
                    }
                }
                Err(_) => {
                    let _ = events_tx.send(UserStreamEvent::Error(
                        "user ws connect timeout".to_string(),
                    ));
                    let wait =
                        Duration::from_millis((1_000_u64 * (1_u64 << attempt.min(4))).min(15_000));
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(wait).await;
                    continue 'reconnect;
                }
            };

        let (mut sink, mut stream) = ws_stream.split();
        let Ok(auth_msg) = user_auth_message(&creds, client.now_seconds()) else {
            let _ = events_tx.send(UserStreamEvent::Error("failed to sign user auth".into()));
            return;
        };
        let _ = sink.send(Message::Text(auth_msg.into())).await;
        let _ = sink.send(Message::Text("PING".into())).await;

        let mut live = false;
        let mut last_rx = tokio::time::Instant::now();
        let mut ping_iv = tokio::time::interval(Duration::from_secs(20));
        ping_iv.reset();

        loop {
            tokio::select! {
                _ = ping_iv.tick() => {
                    if last_rx.elapsed() >= Duration::from_secs(45) {
                        let _ = events_tx.send(UserStreamEvent::Error("user ws idle timeout; reconnecting".to_string()));
                        break;
                    }
                    if sink.send(Message::Text("PING".into())).await.is_err() {
                        break;
                    }
                }
                cmd = cmd_rx.recv() => {
                    if matches!(cmd, None | Some(UserCmd::Stop)) {
                        let _ = sink.close().await;
                        return;
                    }
                }
                msg = stream.next() => {
                    last_rx = tokio::time::Instant::now();
                    let text = match msg {
                        Some(Ok(Message::Text(t))) => t.to_string(),
                        Some(Ok(Message::Ping(p))) => {
                            let _ = sink.send(Message::Pong(p)).await;
                            continue;
                        }
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Err(e)) => {
                            let _ = events_tx.send(UserStreamEvent::Error(format!("user ws read error: {e}")));
                            break;
                        }
                        _ => continue,
                    };

                    if text == "PONG" {
                        if !live {
                            live = true;
                            let _ = events_tx.send(UserStreamEvent::Live);
                            // Sync own account + sub-wallets from REST snapshots.
                            if let Ok(snap) = client.snapshot(None).await {
                                let st = AccountState::from_snapshot(&snap, states.get(&own));
                                states.insert(own.clone(), st);
                                states_pub.store(Arc::new(states.clone()));
                                let _ = events_tx.send(UserStreamEvent::Resync { account: own.clone() });
                            }
                            for sub in &subs {
                                if let Ok(snap) = client.snapshot(Some(sub)).await {
                                    let st = AccountState::from_snapshot(&snap, states.get(sub));
                                    states.insert(sub.clone(), st);
                                    states_pub.store(Arc::new(states.clone()));
                                    let _ = events_tx.send(UserStreamEvent::Resync { account: sub.clone() });
                                }
                            }
                            for chunk in subs.chunks(10) {
                                let quoted: Vec<String> = chunk.iter().map(|a| format!(r#""{a}""#)).collect();
                                let listen_msg = format!(r#"{{"type":"listen","body":{{"accounts":[{}]}}}}"#, quoted.join(","));
                                let _ = sink.send(Message::Text(listen_msg.into())).await;
                            }
                        }
                        continue;
                    }

                    let Ok(val) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };

                    if val.get("event_type").is_some() {
                        if let Ok(ev) = serde_json::from_value::<UserEvent>(val) {
                            let acct = ev.account.clone().unwrap_or_else(|| own.clone()).to_ascii_lowercase();
                            if let Some(st) = states.get_mut(&acct)
                                && st.apply(&ev)
                            {
                                states_pub.store(Arc::new(states.clone()));
                            }
                            let _ = events_tx.send(UserStreamEvent::Event(ev));
                        }
                        continue;
                    }

                    let frame_type = val.get("type").and_then(Value::as_str).unwrap_or("");
                    if frame_type == "snapshot_end"
                        && let Some(acct) = val.get("body").and_then(|b| b.get("account")).and_then(Value::as_str)
                    {
                        let _ = events_tx.send(UserStreamEvent::Listen {
                            account: acct.to_ascii_lowercase(),
                            ok: true,
                        });
                    } else if frame_type == "listen_rejected"
                        && let Some(acct) = val.get("body").and_then(|b| b.get("account")).and_then(Value::as_str)
                    {
                        let _ = events_tx.send(UserStreamEvent::Listen {
                            account: acct.to_ascii_lowercase(),
                            ok: false,
                        });
                    }
                }
            }
        }
    }
}

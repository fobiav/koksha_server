//! A user's event stream: WebSocket and `/sync` (spec 03 §3.7).
//!
//! Both read the same stored stream ([`Storage::stream_since`]); WebSocket also gets new items from
//! [`EventBus`](crate::events::EventBus).

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::Response;
use axum::{Extension, Json};
use koksha_proto::event::{ClientMessage, ServerControl, SyncResponse};
use koksha_proto::federation::FedEphemeral;
use koksha_proto::room::Membership;
use koksha_proto::{Event, StreamItem};
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;

use super::extract::{CurrentUser, user_by_token};
use super::rooms::remote_domains;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::client_ip::ClientIp;
use crate::policy::UserCtx;
use crate::presence::Device;
use crate::ratelimit;
use crate::storage::{Storage, StorageError, StreamRow};

/// How many stream messages to return at once.
const PAGE: u32 = 200;
/// How long to wait for the first message (`auth`) over WebSocket.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest message of a client: they are only sign-in, presence and typing.
const CLIENT_MESSAGE_MAX: usize = 64 * 1024;
/// How often to check that the session is still valid.
const SESSION_CHECK: Duration = Duration::from_secs(60);
/// A client sends something (`ping`) every 30 s. One silent for longer is gone without a goodbye
/// (the network of a phone, a computer put to sleep), and the person must not stay online. An
/// `away` stream may be silent: a sleeping phone does not run its timers.
const SILENCE_MAX: Duration = Duration::from_secs(100);

/// A page of the stream after position `since`.
fn page(
    storage: &Storage,
    user_id: i64,
    since: i64,
    limit: u32,
) -> Result<Vec<StreamItem>, StorageError> {
    storage
        .stream_since(user_id, since, limit)?
        .into_iter()
        .map(|(pos, row)| {
            let event = match row {
                StreamRow::Event(event) => Event::Event { event },
                StreamRow::Payload(json) => serde_json::from_str(&json)?,
            };
            Ok(StreamItem {
                pos: Some(pos),
                event,
            })
        })
        .collect()
}

#[derive(Deserialize)]
pub struct SyncQuery {
    #[serde(default)]
    since: i64,
    limit: Option<u32>,
}

/// `GET /api/v0/sync?since=`: missed items in a batch (without a permanent connection).
pub async fn sync(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(q): Query<SyncQuery>,
) -> ApiResult<Json<SyncResponse>> {
    let limit = q.limit.unwrap_or(PAGE).clamp(1, 1000);
    let items = page(&state.storage, me.user_id, q.since, limit)?;
    let pos = items.last().and_then(|i| i.pos).unwrap_or(q.since);
    Ok(Json(SyncResponse {
        more: items.len() == limit as usize,
        items,
        pos,
    }))
}

/// `GET /api/v0/ws`.
pub async fn ws(
    State(state): State<AppState>,
    ip: Option<Extension<ClientIp>>,
    upgrade: WebSocketUpgrade,
) -> ApiResult<Response> {
    let place = match ip {
        Some(Extension(ip)) => Some(
            state
                .limits
                .hold(&format!("ws:{ip}"), ratelimit::STREAMS_AT_ONCE)
                .ok_or(AppError::RateLimited(60))?,
        ),
        None => None,
    };
    let upgrade = upgrade.max_message_size(CLIENT_MESSAGE_MAX);
    Ok(upgrade.on_upgrade(move |socket| async move {
        let _place = place;
        let mut socket = socket;
        if let Err(reason) = run(&state, &mut socket).await {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 4000,
                    reason: Utf8Bytes::from(reason),
                })))
                .await;
        }
    }))
}

async fn send_json<T: serde::Serialize>(socket: &mut WebSocket, value: &T) -> Result<(), String> {
    let text = serde_json::to_string(value).map_err(|e| e.to_string())?;
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|e| e.to_string())
}

fn reason(e: AppError) -> String {
    match e {
        AppError::Api(e) => e.message,
        AppError::RateLimited(_) => "too often".into(),
        AppError::Internal(detail) => {
            tracing::error!(%detail, "stream");
            "internal error".into()
        }
    }
}

/// The first message of a client.
struct Opening {
    me: UserCtx,
    token: String,
    since: i64,
    away: bool,
    phone: bool,
}

async fn auth(socket: &mut WebSocket, state: &AppState) -> Result<Opening, String> {
    let first = tokio::time::timeout(AUTH_TIMEOUT, socket.recv())
        .await
        .map_err(|_| "no auth message".to_owned())?;
    let Some(Ok(Message::Text(text))) = first else {
        return Err("auth message expected".into());
    };
    match serde_json::from_str::<ClientMessage>(&text) {
        Ok(ClientMessage::Auth {
            token,
            since,
            away,
            phone,
        }) => Ok(Opening {
            me: user_by_token(state, &token).map_err(reason)?,
            token,
            since,
            away,
            phone,
        }),
        _ => Err("the first message must be auth".into()),
    }
}

/// Sends stored items after `last`; returns the new last position.
async fn catch_up(
    socket: &mut WebSocket,
    state: &AppState,
    user_id: i64,
    mut last: i64,
) -> Result<i64, String> {
    loop {
        let items = page(&state.storage, user_id, last, PAGE).map_err(|e| reason(e.into()))?;
        let full = items.len() == PAGE as usize;
        for item in &items {
            send_json(socket, item).await?;
            last = item.pos.unwrap_or(last);
        }
        if !full {
            return Ok(last);
        }
    }
}

/// Shows our members of the room that `user` is typing. `false`: `user` is not in the room.
pub(super) fn publish_typing(state: &AppState, room_id: &str, user: &str, on: bool) -> bool {
    let joined = state
        .storage
        .member(room_id, user)
        .ok()
        .flatten()
        .is_some_and(|m| m.membership == Membership::Join);
    if !joined {
        return false;
    }
    let others: Vec<String> = state
        .storage
        .joined_members(room_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a != user)
        .collect();
    if let Ok(ids) = state.local_ids(&others) {
        let _ = state.events.send(
            &ids,
            Event::Typing {
                room_id: room_id.to_owned(),
                user: user.to_owned(),
                on,
            },
        );
    }
    true
}

/// Typing goes to the servers of the other members at once and without repeats (ephemeral).
fn federate_typing(state: &AppState, room_id: String, user: String, on: bool) {
    let Ok(domains) = remote_domains(state, &room_id) else {
        return;
    };
    let Ok(item) = serde_json::to_value(FedEphemeral::Typing { room_id, user, on }) else {
        return;
    };
    for domain in domains {
        let fed = state.federation.clone();
        let item = item.clone();
        tokio::spawn(async move { fed.send_ephemeral(&domain, vec![item]).await });
    }
}

async fn on_client(
    state: &AppState,
    me: &UserCtx,
    conn: u64,
    msg: ClientMessage,
) -> Option<ServerControl> {
    match msg {
        ClientMessage::Ping => Some(ServerControl::Pong),
        ClientMessage::Typing { room_id, on } => {
            if publish_typing(state, &room_id, &me.address, on) {
                federate_typing(state, room_id, me.address.clone(), on);
            }
            None
        }
        ClientMessage::Presence { idle, away } => {
            let changed = state
                .online
                .set_device(me.user_id, conn, Device::of(idle, away));
            super::presence::activity_changed(state, me.user_id, changed);
            None
        }
        ClientMessage::Auth { .. } => None,
    }
}

async fn run(state: &AppState, socket: &mut WebSocket) -> Result<(), String> {
    let opening = auth(socket, state).await?;
    let me = &opening.me;
    let device = Device::of(false, opening.away);
    let (conn, changed) = state.online.connect(me.user_id, device, opening.phone);
    super::presence::activity_changed(state, me.user_id, changed);
    let result = serve(state, socket, &opening, conn).await;
    let changed = state.online.disconnect(me.user_id, conn);
    super::presence::activity_changed(state, me.user_id, changed);
    result
}

async fn serve(
    state: &AppState,
    socket: &mut WebSocket,
    opening: &Opening,
    conn: u64,
) -> Result<(), String> {
    let Opening {
        me, token, since, ..
    } = opening;
    let mut may_be_silent = opening.away;
    let mut heard = Instant::now();
    // Subscribe before reading stored items so that nothing is lost in between.
    let mut rx = state.events.subscribe();
    let mut last = catch_up(socket, state, me.user_id, *since).await?;
    send_json(socket, &ServerControl::Ready { pos: last }).await?;
    let mut check = tokio::time::interval(SESSION_CHECK);
    check.tick().await;
    loop {
        tokio::select! {
            delivery = rx.recv() => match delivery {
                Ok(d) => {
                    if let Some(item) = d.item_for(me.user_id) {
                        match item.pos {
                            Some(p) if p <= last => {}
                            Some(p) => {
                                send_json(socket, &item).await?;
                                last = p;
                            }
                            None => send_json(socket, &item).await?,
                        }
                    }
                }
                // Fell behind the bus: read the rest from the database.
                Err(RecvError::Lagged(_)) => last = catch_up(socket, state, me.user_id, last).await?,
                Err(RecvError::Closed) => return Ok(()),
            },
            () = tokio::time::sleep_until(heard + SILENCE_MAX), if !may_be_silent => {
                return Err("no ping".into());
            }
            msg = socket.recv() => { heard = Instant::now(); match msg {
                Some(Ok(Message::Text(text))) => {
                    let msg = serde_json::from_str::<ClientMessage>(&text)
                        .map_err(|_| "unknown message".to_owned())?;
                    if let ClientMessage::Presence { away, .. } = msg {
                        may_be_silent = away;
                    }
                    if let Some(reply) = on_client(state, me, conn, msg).await {
                        send_json(socket, &reply).await?;
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return Ok(()),
                Some(Ok(_)) => {}
            } },
            _ = check.tick() => {
                user_by_token(state, token).map_err(reason)?;
            }
        }
    }
}

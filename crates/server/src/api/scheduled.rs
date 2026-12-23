//! Scheduled and disappearing messages (spec 03 §3.4.2).
//!
//! A scheduled message is kept on the author's server as ready ciphertext and goes to the room by
//! the ordinary sending when the time comes (scheduled task). A disappearing one has the open field
//! `ttl`; the first other person who opens it starts the term, and when it ends the server of that
//! person erases the message on their behalf.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use koksha_proto::room::{
    RoomKind, SCHEDULE_MAX_MS, SCHEDULED_MAX, ScheduleRequest, ScheduledList, ScheduledMessage,
    SendEventRequest, ViewedResponse, disappearing_ttl, event_type,
};
use serde_json::json;

use super::extract::{ApiJson, CurrentUser};
use super::rooms::room_for;
use super::timeline::{check_shape, op_send, send_as, stored_rate, valid_txn};
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::policy::{RoomAction, UserCtx};

/// Closer than this it should be sent at once, not scheduled.
const SCHEDULE_MIN_AHEAD_MS: i64 = 5_000;
/// How many scheduled messages to send in one run.
const DUE_BATCH: u32 = 50;

/// `PUT /api/v0/rooms/{room_id}/schedule/{txn_id}`.
pub async fn schedule(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, txn_id)): Path<(String, String)>,
    ApiJson(req): ApiJson<ScheduleRequest>,
) -> ApiResult<Json<ScheduledMessage>> {
    valid_txn(&txn_id)?;
    room_for(&state, &me, &room_id, RoomAction::Send)?;
    check_shape(&req.kind, &req.content)?;
    if req.kind != event_type::MESSAGE {
        return Err(AppError::bad_request("only messages can be scheduled"));
    }
    stored_rate(&state, me.user_id, req.content.to_string().len())?;
    let now = now_ms();
    if req.send_at < now + SCHEDULE_MIN_AHEAD_MS || req.send_at > now + SCHEDULE_MAX_MS {
        return Err(AppError::bad_request(
            "send_at: not sooner than in 5 s and not later than in a year",
        ));
    }
    let id = format!("{}.{txn_id}", me.user_id);
    if let Some(existing) = state.storage.scheduled(&id)? {
        return Ok(Json(existing.msg));
    }
    if state.storage.count_scheduled(me.user_id)? >= SCHEDULED_MAX {
        return Err(AppError::bad_request("too many scheduled messages"));
    }
    let msg = ScheduledMessage {
        id,
        room_id,
        kind: req.kind,
        content: req.content,
        send_at: req.send_at,
        created_at: now,
    };
    state.storage.put_scheduled(me.user_id, &msg)?;
    Ok(Json(msg))
}

/// `GET /api/v0/scheduled`: own scheduled messages by sending time.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<ScheduledList>> {
    Ok(Json(ScheduledList {
        scheduled: state.storage.scheduled_of(me.user_id)?,
    }))
}

/// `DELETE /api/v0/scheduled/{id}`: cancel.
pub async fn cancel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    match state.storage.scheduled(&id)? {
        Some(row) if row.user_id == me.user_id => {
            state.storage.delete_scheduled(&id)?;
            Ok(StatusCode::NO_CONTENT)
        }
        _ => Err(AppError::not_found("no such scheduled message")),
    }
}

/// `POST /api/v0/rooms/{room_id}/events/{event_id}/viewed`: the other side opened a disappearing
/// message, its term starts.
pub async fn viewed(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, event_id)): Path<(String, String)>,
) -> ApiResult<Json<ViewedResponse>> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    if room.kind != RoomKind::Dm {
        return Err(AppError::bad_request(
            "disappearing messages exist only in direct chats",
        ));
    }
    let event = state
        .storage
        .event(&event_id)?
        .filter(|e| e.room_id == room_id && !e.redacted && e.kind == event_type::MESSAGE)
        .ok_or_else(|| AppError::not_found("no such message in the room"))?;
    let ttl = disappearing_ttl(&event.content)
        .ok_or_else(|| AppError::bad_request("the message is not a disappearing one"))?;
    if event.sender == me.address {
        return Err(AppError::bad_request(
            "the term is started by the other side",
        ));
    }
    let expires_at = state.storage.set_expiry(
        &event_id,
        &room_id,
        &me.address,
        now_ms() + i64::from(ttl) * 1000,
    )?;
    Ok(Json(ViewedResponse { expires_at }))
}

fn user_ctx(state: &AppState, user_id: i64) -> ApiResult<Option<UserCtx>> {
    Ok(state.storage.user_by_id(user_id)?.map(|u| UserCtx {
        user_id,
        address: state.address_of(&u.username),
        username: u.username,
        session_id: String::new(),
        device_id: String::new(),
    }))
}

/// Scheduled task: send messages whose time has come. If it fails (the author left the room, the
/// other side forbade writing), the message is dropped; after a temporary error (another server did
/// not answer) we try next time.
pub async fn send_due(state: &AppState, now: i64) {
    let due = match state.storage.due_scheduled(now, DUE_BATCH) {
        Ok(d) => d,
        Err(e) => {
            tracing::error!("scheduled messages: {e}");
            return;
        }
    };
    for row in due {
        let Ok(Some(me)) = user_ctx(state, row.user_id) else {
            let _ = state.storage.delete_scheduled(&row.msg.id);
            continue;
        };
        let txn = format!(
            "sched.{}",
            row.msg.id.split_once('.').map_or("", |(_, t)| t)
        );
        let req = SendEventRequest {
            kind: row.msg.kind.clone(),
            content: row.msg.content.clone(),
        };
        match send_as(state, &me, &row.msg.room_id, &txn, req).await {
            Ok(_) => {
                let _ = state.storage.delete_scheduled(&row.msg.id);
            }
            Err(AppError::Internal(e)) => {
                tracing::warn!(id = %row.msg.id, "scheduled message: {e}")
            }
            Err(AppError::Api(e)) if e.code == koksha_proto::ErrorCode::Unavailable => {
                tracing::info!(id = %row.msg.id, "scheduled message waits for another server");
            }
            Err(e) => {
                tracing::info!(id = %row.msg.id, "scheduled message dropped: {e:?}");
                let _ = state.storage.delete_scheduled(&row.msg.id);
            }
        }
    }
}

/// Scheduled task: erase disappearing messages whose term is over.
pub fn expire_due(state: &AppState, now: i64) {
    let rows = match state.storage.take_expired(now, DUE_BATCH) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("disappearing messages: {e}");
            return;
        }
    };
    for r in rows {
        let Some(name) = state.local_name(&r.viewer) else {
            continue;
        };
        let Ok(Some(user)) = state.storage.user_by_name(name) else {
            continue;
        };
        let address = state.address_of(&user.username);
        let party = crate::policy::Party::local(user.id, &address);
        let content = json!({"target": r.event_id, "reason": "expired"});
        if let Err(e) = op_send(
            state,
            &party,
            &r.room_id,
            event_type::REDACT,
            &content,
            None,
        ) {
            tracing::info!(event = %r.event_id, "disappearing message not erased: {e:?}");
        }
    }
}

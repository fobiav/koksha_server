//! Sending events and room history (spec 03 §3.4).

use axum::Json;
use axum::extract::{Path, Query, State};
use koksha_proto::room::{
    EVENT_MAX_BYTES, EventsPage, PINS_MAX, PinsResponse, RoomEvent, RoomKind, SendEventRequest,
    SendEventResponse, disappearing_ttl, event_type,
};
use serde::Deserialize;

use super::extract::{ApiJson, CurrentUser};
use koksha_proto::federation::RoomOp;

use super::rooms::{append_txn, check_dm, notify_event, room_for, room_for_addr};
use super::rooms_remote;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::policy::{Party, RoomAction};
use crate::ratelimit;
use crate::storage::Appended;

/// Types that change the room state go only through their own requests.
const STATE_TYPES: [&str; 6] = [
    event_type::MEMBER,
    event_type::ROOM_NAME,
    event_type::ROOM_AVATAR,
    event_type::CHANNEL,
    event_type::CALL_LOG,
    event_type::PROPOSAL,
];

pub(super) fn valid_txn(txn: &str) -> ApiResult<()> {
    let ok = (1..=64).contains(&txn.len())
        && txn
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    ok.then_some(())
        .ok_or_else(|| AppError::bad_request("txn_id: 1–64 characters A-Z a-z 0-9 . _ -"))
}

fn valid_type(kind: &str) -> ApiResult<()> {
    if STATE_TYPES.contains(&kind) {
        return Err(AppError::bad_request(
            "members and the name are changed by separate requests",
        ));
    }
    let ok = (1..=64).contains(&kind.len())
        && kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._".contains(c));
    ok.then_some(())
        .ok_or_else(|| AppError::bad_request("type: 1–64 characters a-z 0-9 . _"))
}

/// The event `content.target` refers to, from the same room.
fn target(state: &AppState, room_id: &str, req: &SendEventRequest) -> ApiResult<RoomEvent> {
    let id = req
        .content
        .get("target")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::bad_request("content.target: event_id"))?;
    state
        .storage
        .event(id)?
        .filter(|e| e.room_id == room_id && !e.redacted)
        .ok_or_else(|| AppError::not_found("no such event in the room"))
}

/// Checks by event type. Returns the event to erase (`redact`).
fn check_content(
    state: &AppState,
    room_id: &str,
    kind: RoomKind,
    me: &str,
    my: &koksha_proto::room::RoomMember,
    req: &SendEventRequest,
) -> ApiResult<Option<String>> {
    match req.kind.as_str() {
        event_type::EDIT => {
            let t = target(state, room_id, req)?;
            if t.sender != me || t.kind != event_type::MESSAGE {
                return Err(AppError::forbidden("you can edit only your own messages"));
            }
            Ok(None)
        }
        event_type::REDACT => {
            let t = target(state, room_id, req)?;
            // A disappearing message may be erased by any member (spec 03 §3.4.2).
            if t.sender != me && disappearing_ttl(&t.content).is_none() {
                state
                    .policy
                    .can_in_room(kind, Some(my), RoomAction::RedactOthers, None)?;
            }
            Ok(Some(t.event_id))
        }
        event_type::REACTION => {
            target(state, room_id, req)?;
            let key_ok = req
                .content
                .get("key")
                .and_then(|v| v.as_str())
                .is_some_and(|k| (1..=64).contains(&k.chars().count()));
            key_ok
                .then_some(None)
                .ok_or_else(|| AppError::bad_request("content.key: 1 to 64 characters"))
        }
        event_type::PIN => {
            let t = target(state, room_id, req)?;
            state
                .policy
                .can_in_room(kind, Some(my), RoomAction::Pin, None)?;
            check_pin(state, room_id, &t, &req.content)?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Only messages (not disappearing ones) are pinned, at most [`PINS_MAX`].
pub(super) fn check_pin(
    state: &AppState,
    room_id: &str,
    target: &RoomEvent,
    content: &serde_json::Value,
) -> ApiResult<()> {
    let Some(on) = content.get("on").and_then(|v| v.as_bool()) else {
        return Err(AppError::bad_request("content.on: true or false"));
    };
    if !on {
        return Ok(());
    }
    if target.kind != event_type::MESSAGE || disappearing_ttl(&target.content).is_some() {
        return Err(AppError::bad_request("only a message can be pinned"));
    }
    let pins = state.storage.pins(room_id)?;
    if pins.len() >= PINS_MAX && !pins.iter().any(|p| p.event_id == target.event_id) {
        return Err(AppError::forbidden(format!(
            "at most {PINS_MAX} messages can be pinned"
        )));
    }
    Ok(())
}

/// `GET /api/v0/rooms/{room_id}/pins`: pinned messages.
pub async fn pins(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
) -> ApiResult<Json<PinsResponse>> {
    room_for(&state, &me, &room_id, RoomAction::View)?;
    Ok(Json(PinsResponse {
        events: state.storage.pins(&room_id)?,
    }))
}

/// `PUT /api/v0/rooms/{room_id}/send/{txn_id}`. A repeat with the same `txn_id` returns the same
/// `event_id`. In a group of another server the event is accepted by its owner.
pub async fn send(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, txn_id)): Path<(String, String)>,
    ApiJson(req): ApiJson<SendEventRequest>,
) -> ApiResult<Json<SendEventResponse>> {
    valid_txn(&txn_id)?;
    state
        .limits
        .hit(&format!("send:{}", me.user_id), ratelimit::SEND)
        .map_err(AppError::RateLimited)?;
    stored_rate(&state, me.user_id, req.content.to_string().len())?;
    let event_id = send_as(&state, &me, &room_id, &txn_id, req).await?;
    Ok(Json(SendEventResponse { event_id }))
}

/// Limits how much one user makes the server store, in bytes.
pub(super) fn stored_rate(state: &AppState, user_id: i64, bytes: usize) -> ApiResult<()> {
    state
        .limits
        .spend(&format!("stored:{user_id}"), bytes, ratelimit::STORED_BYTES)
        .map_err(AppError::RateLimited)
}

/// Sends an event on behalf of `me`, at once or when the time of a scheduled one comes. A repeat
/// with the same `txn_id` returns the same `event_id`.
pub(super) async fn send_as(
    state: &AppState,
    me: &crate::policy::UserCtx,
    room_id: &str,
    txn_id: &str,
    req: SendEventRequest,
) -> ApiResult<String> {
    let (room, _) = room_for(state, me, room_id, RoomAction::Send)?;
    // A repeat of a completed request: the same answer without new checks.
    if let Some(event_id) = state.storage.txn_event(me.user_id, txn_id)? {
        return Ok(event_id);
    }
    if let Some(owner) = rooms_remote::remote_owner(state, &room) {
        check_shape(&req.kind, &req.content)?;
        let op = RoomOp::Send {
            kind: req.kind,
            content: req.content,
        };
        let res = rooms_remote::forward(state, &owner, room_id, &me.address, txn_id, op).await?;
        let event_id = res
            .event_id
            .ok_or_else(|| AppError::Internal("the owner did not return event_id".into()))?;
        state
            .storage
            .remember_txn(me.user_id, txn_id, &event_id, now_ms())?;
        return Ok(event_id);
    }
    if room.kind == RoomKind::Dm {
        check_dm(state, me, room_id)?;
    }
    op_send(
        state,
        &me.party(),
        room_id,
        &req.kind,
        &req.content,
        Some((me.user_id, txn_id)),
    )
}

/// Type and size of the event.
pub(super) fn check_shape(kind: &str, content: &serde_json::Value) -> ApiResult<()> {
    valid_type(kind)?;
    if !content.is_object() {
        return Err(AppError::bad_request("content: a JSON object expected"));
    }
    if content.to_string().len() + kind.len() > EVENT_MAX_BYTES {
        return Err(AppError::bad_request("the event is larger than 64 KB"));
    }
    Ok(())
}

/// Adds an event of member `who` (in our room, or in our group from a member of another server).
/// The caller has checked the rights to the room and the direct chat, except the right to write.
pub(super) fn op_send(
    state: &AppState,
    who: &Party<'_>,
    room_id: &str,
    kind: &str,
    content: &serde_json::Value,
    txn: Option<(i64, &str)>,
) -> ApiResult<String> {
    let (room, my) = room_for_addr(state, who.address, room_id, RoomAction::Send)?;
    check_shape(kind, content)?;
    let req = SendEventRequest {
        kind: kind.to_owned(),
        content: content.clone(),
    };
    let redact = check_content(state, room_id, room.kind, who.address, &my, &req)?;
    let event = match append_txn(state, room_id, who.address, kind, content, txn)? {
        Appended::New(event) => event,
        Appended::Repeat(existing) => return Ok(existing),
    };
    if let Some(target) = redact {
        state.storage.redact_event(&target)?;
        if let Some(erased) = state.storage.event(&target)? {
            notify_event(state, room_id, &erased)?;
            // Erased items also go to copies of members from other servers (they erase by the
            // redact event).
        }
    }
    Ok(event.event_id)
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    before: Option<i64>,
    limit: Option<u32>,
}

/// `GET /api/v0/rooms/{room_id}/events?before=&limit=`, newest first.
pub async fn history(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
    Query(q): Query<HistoryQuery>,
) -> ApiResult<Json<EventsPage>> {
    room_for(&state, &me, &room_id, RoomAction::View)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let cleared = state.storage.cleared_seq(&room_id, &me.address)?;
    let events =
        state
            .storage
            .events_before(&room_id, q.before.unwrap_or(i64::MAX), cleared, limit)?;
    let next_before = (events.len() == limit as usize)
        .then(|| events.last().map(|e| e.seq))
        .flatten()
        .filter(|&s| s > cleared + 1);
    Ok(Json(EventsPage {
        events,
        next_before,
    }))
}

//! Calls: join, leave, decline, liveness check (spec 07 §7.3).
//!
//! A room's call is run by the server in `room_id` (the owner of a group, the creator's server for
//! a direct chat). It issues tokens of its LiveKit and keeps the call state. If the call's server
//! is another one, our server passes the user's action to it (`POST
//! /federation/v0/rooms/{room_id}/call/{action}`) and gets the state back in federation events
//! (spec 07 §7.7).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use koksha_proto::Event;
use koksha_proto::call::{
    CallResponse, CallState, DeclineCallRequest, JoinCallResponse, LivekitGrant, MuteCallRequest,
};
use koksha_proto::federation::{CallAction, FedCallRequest, FedCallResponse, FedEvent, PREFIX};
use koksha_proto::room::{CallLog, RoomKind, event_type};

use super::extract::{ApiJson, CurrentUser};
use super::rooms::{append, federate, room_for, room_for_addr};
use super::{ApiResult, AppError};
use crate::AppState;
use crate::calls::CallChange;
use crate::clock::now_ms;
use crate::config::LivekitConfig;
use crate::crypto::{livekit_room, livekit_token};
use crate::federation::pct;
use crate::federation::remote::domain_of;
use crate::policy::{RoomAction, UserCtx};

/// How long a LiveKit token is valid, s (LiveKit renews it by itself afterwards).
const TOKEN_TTL_SECS: i64 = 6 * 3600;

fn livekit(state: &AppState) -> ApiResult<&LivekitConfig> {
    state
        .config
        .livekit
        .as_ref()
        .ok_or_else(|| AppError::forbidden("calls are off on this server"))
}

/// The call's server of a room, if it is not us.
pub fn call_host(state: &AppState, room_id: &str) -> Option<String> {
    domain_of(room_id).filter(|d| *d != state.config.domain)
}

/// The right needed for an action.
fn needed(action: CallAction) -> RoomAction {
    match action {
        CallAction::Join | CallAction::Decline => RoomAction::Call,
        CallAction::Leave | CallAction::Ping | CallAction::Mute => RoomAction::View,
    }
}

/// Sends the new call state to room members (own ones and the servers of the others).
pub fn publish_change(state: &AppState, change: CallChange) -> ApiResult<()> {
    let room_id = change.room_id().to_owned();
    state.calls.save(&state.storage)?;
    if let CallChange::Ended { log: Some(log), .. } = &change {
        write_log(state, &room_id, log)?;
    }
    let call = change.into_state();
    let users = state.local_ids(&state.storage.joined_members(&room_id)?)?;
    state.events.send(
        &users,
        Event::Call {
            room_id: room_id.clone(),
            call: call.clone(),
        },
    )?;
    federate(
        state,
        &room_id,
        &FedEvent::Call {
            room_id: room_id.clone(),
            call,
        },
    )
}

/// A record of a call in the history of a direct chat or a group. On behalf of the caller; in a
/// direct chat called from another server, on behalf of our own member: the server sends events of
/// direct chats only for its own users (`by` tells who called).
fn write_log(state: &AppState, room_id: &str, log: &CallLog) -> ApiResult<()> {
    let Some(room) = state.storage.room(room_id)? else {
        return Ok(());
    };
    if !matches!(room.kind, RoomKind::Dm | RoomKind::Group) {
        return Ok(());
    }
    let sender = if state.local_name(&log.by).is_some() || room.kind == RoomKind::Group {
        Some(log.by.clone())
    } else {
        state
            .storage
            .joined_members(room_id)?
            .into_iter()
            .find(|u| state.local_name(u).is_some())
    };
    if let Some(sender) = sender {
        append(
            state,
            room_id,
            &sender,
            event_type::CALL_LOG,
            &serde_json::json!(log),
        )?;
    }
    Ok(())
}

/// Performs a call action here (we are the call's server). `user` may be from another server:
/// rights are checked by the same policy.
pub(super) fn run_call(
    state: &AppState,
    user: &str,
    device_id: &str,
    room_id: &str,
    action: CallAction,
    call_id: Option<&str>,
    mute: Option<&MuteCallRequest>,
) -> ApiResult<FedCallResponse> {
    let (room, my) = room_for_addr(state, user, room_id, needed(action))?;
    match action {
        CallAction::Join => {
            let lk = livekit(state)?;
            let (call, changed) = state.calls.join(room_id, user, device_id, now_ms());
            if changed {
                publish_change(state, CallChange::Updated(call.clone()))?;
            }
            let room = livekit_room(room_id);
            let token = livekit_token(
                &lk.key,
                &lk.secret,
                &format!("{user}|{device_id}"),
                user,
                &room,
                now_ms() / 1000,
                TOKEN_TTL_SECS,
            );
            Ok(FedCallResponse {
                call: Some(call),
                livekit: Some(LivekitGrant {
                    url: lk.url.clone(),
                    room,
                    token,
                }),
            })
        }
        CallAction::Leave => {
            if let Some(change) = state.calls.leave(room_id, user, device_id, now_ms()) {
                publish_change(state, change)?;
            }
            Ok(FedCallResponse {
                call: state.calls.get(room_id),
                livekit: None,
            })
        }
        CallAction::Ping => {
            if !state.calls.ping(room_id, user, device_id, now_ms()) {
                return Err(AppError::not_found("the device is not in the call"));
            }
            Ok(FedCallResponse {
                call: state.calls.get(room_id),
                livekit: None,
            })
        }
        CallAction::Mute => {
            let req =
                mute.ok_or_else(|| AppError::bad_request("mute: whom, and whether to mute"))?;
            let target = state.storage.member(room_id, &req.user)?;
            state
                .policy
                .can_in_room(room.kind, Some(&my), RoomAction::Mute, target.as_ref())?;
            let call = state
                .calls
                .set_muted(room_id, &req.user, req.on)
                .ok_or_else(|| AppError::not_found("they are not in the call"))?;
            publish_change(state, CallChange::Updated(call.clone()))?;
            Ok(FedCallResponse {
                call: Some(call),
                livekit: None,
            })
        }
        CallAction::Decline => {
            let call = state
                .calls
                .get(room_id)
                .filter(|c| Some(c.call_id.as_str()) == call_id)
                .ok_or_else(|| AppError::not_found("the call has already ended"))?;
            let users = state.local_ids(&state.storage.joined_members(room_id)?)?;
            state.events.send(
                &users,
                Event::CallDeclined {
                    room_id: room_id.to_owned(),
                    call_id: call.call_id.clone(),
                    user: user.to_owned(),
                },
            )?;
            federate(
                state,
                room_id,
                &FedEvent::CallDeclined {
                    room_id: room_id.to_owned(),
                    call_id: call.call_id.clone(),
                    user: user.to_owned(),
                },
            )?;
            Ok(FedCallResponse {
                call: Some(call),
                livekit: None,
            })
        }
    }
}

/// An action of our user: here or at the call's server.
async fn act(
    state: &AppState,
    me: &UserCtx,
    room_id: &str,
    action: CallAction,
    call_id: Option<String>,
    mute: Option<MuteCallRequest>,
) -> ApiResult<FedCallResponse> {
    let Some(host) = call_host(state, room_id) else {
        return run_call(
            state,
            &me.address,
            &me.device_id,
            room_id,
            action,
            call_id.as_deref(),
            mute.as_ref(),
        );
    };
    // Our half of the rights (blocks, membership) is checked here, the other half by the call's
    // server.
    room_for(state, me, room_id, needed(action))?;
    let res: FedCallResponse = state
        .federation
        .call(
            &host,
            Method::POST,
            &format!("{PREFIX}/rooms/{}/call/{}", pct(room_id), action.as_str()),
            Some(&FedCallRequest {
                actor: me.address.clone(),
                device_id: me.device_id.clone(),
                call_id,
                mute,
            }),
        )
        .await?;
    if state.calls.get(room_id) != res.call {
        state.calls.set_mirror(room_id, res.call.clone());
        state.calls.save(&state.storage)?;
    }
    Ok(res)
}

/// Call state from the call's server: remember it and show it to our members.
pub fn import_call(
    state: &AppState,
    origin: &str,
    room_id: &str,
    call: Option<CallState>,
) -> ApiResult<()> {
    check_origin(state, origin, room_id)?;
    if call.as_ref().is_some_and(|c| c.room_id != room_id) {
        return Err(AppError::bad_request("the call belongs to another room"));
    }
    state.calls.set_mirror(room_id, call.clone());
    state.calls.save(&state.storage)?;
    let users = state.local_ids(&state.storage.joined_members(room_id)?)?;
    state.events.send(
        &users,
        Event::Call {
            room_id: room_id.to_owned(),
            call,
        },
    )?;
    Ok(())
}

/// A declined call reported by the call's server.
pub fn import_declined(
    state: &AppState,
    origin: &str,
    room_id: &str,
    call_id: &str,
    user: &str,
) -> ApiResult<()> {
    check_origin(state, origin, room_id)?;
    let users = state.local_ids(&state.storage.joined_members(room_id)?)?;
    state.events.send(
        &users,
        Event::CallDeclined {
            room_id: room_id.to_owned(),
            call_id: call_id.to_owned(),
            user: user.to_owned(),
        },
    )?;
    Ok(())
}

/// Only the call's server may report it, and only for a room we have a copy of.
fn check_origin(state: &AppState, origin: &str, room_id: &str) -> ApiResult<()> {
    if call_host(state, room_id).as_deref() != Some(origin) {
        return Err(AppError::forbidden(
            "the call of this room is run by another server",
        ));
    }
    if state.storage.room(room_id)?.is_none() {
        return Err(AppError::not_found("no such room"));
    }
    Ok(())
}

pub async fn get(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
) -> ApiResult<Json<CallResponse>> {
    room_for(&state, &me, &room_id, RoomAction::View)?;
    Ok(Json(CallResponse {
        call: state.calls.get(&room_id),
    }))
}

pub async fn join(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
) -> ApiResult<Json<JoinCallResponse>> {
    let res = act(&state, &me, &room_id, CallAction::Join, None, None).await?;
    match (res.call, res.livekit) {
        (Some(call), Some(livekit)) => Ok(Json(JoinCallResponse { call, livekit })),
        _ => Err(AppError::Api(koksha_proto::ApiError::new(
            koksha_proto::ErrorCode::Unavailable,
            "the call's server gave no access to the call",
        ))),
    }
}

pub async fn leave(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
) -> ApiResult<Json<CallResponse>> {
    let res = act(&state, &me, &room_id, CallAction::Leave, None, None).await?;
    Ok(Json(CallResponse { call: res.call }))
}

pub async fn decline(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
    ApiJson(req): ApiJson<DeclineCallRequest>,
) -> ApiResult<StatusCode> {
    act(
        &state,
        &me,
        &room_id,
        CallAction::Decline,
        Some(req.call_id),
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn ping(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
) -> ApiResult<StatusCode> {
    act(&state, &me, &room_id, CallAction::Ping, None, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v0/rooms/{room_id}/call/mute`: an administrator mutes a participant.
pub async fn mute(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
    ApiJson(req): ApiJson<MuteCallRequest>,
) -> ApiResult<StatusCode> {
    act(&state, &me, &room_id, CallAction::Mute, None, Some(req)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Scheduled task: remove devices that have not sent `ping` for long.
pub fn expire(state: &AppState) {
    let timeout_ms =
        i64::try_from(koksha_proto::call::CALL_TIMEOUT_SECS * 1000).unwrap_or(i64::MAX);
    for change in state.calls.expire(now_ms() - timeout_ms, now_ms()) {
        if let Err(e) = publish_change(state, change) {
            tracing::error!("calls: {e:?}");
        }
    }
}

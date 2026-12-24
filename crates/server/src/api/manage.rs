//! Managing rooms (spec 03 §3.3, §3.9): deletion, channel access, the right to invite, member
//! proposals and "who read it".
//!
//! Like other group actions, they are performed by the room's owner (`op_*`), and the member's
//! server only passes them on ([`run`]).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use koksha_proto::Event;
use koksha_proto::federation::{FedEvent, RoomOp};
use koksha_proto::room::{
    AnswerProposalRequest, ChannelAccessRequest, DeleteRoomRequest, DeleteScope,
    MemberRightRequest, Membership, ProposalContent, ProposalsResponse, ReadersResponse, Role,
    RoomKind, event_type,
};
use serde_json::json;

use super::extract::{ApiJson, CurrentUser};
use super::rooms::{
    append, federate, member_event, notify_room, op_invite_local_party, op_remove_quiet, room_for,
    room_for_addr,
};
use super::rooms_remote::{self, remote_owner};
use super::spaces::add_to_channel;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::calls::CallChange;
use crate::federation::remote::domain_of;
use crate::policy::{Party, RoomAction, UserCtx};
use crate::storage::RoomRow;

/// Performs an action at the room's owner: here or on another server.
async fn run(state: &AppState, me: &UserCtx, room: &RoomRow, op: RoomOp) -> ApiResult<()> {
    match remote_owner(state, room) {
        Some(owner) => {
            rooms_remote::forward(
                state,
                &owner,
                &room.id,
                &me.address,
                &rooms_remote::fresh_txn(),
                op,
            )
            .await?;
            Ok(())
        }
        None => op_manage(state, &me.party(), &room.id, &op).await,
    }
}

/// An action of `who` in our room (from our member or one from another server).
pub(super) async fn op_manage(
    state: &AppState,
    who: &Party<'_>,
    room_id: &str,
    op: &RoomOp,
) -> ApiResult<()> {
    match op {
        RoomOp::InviteRight { user, on } => {
            op_member_right(state, who.address, room_id, user, Right::Invite, *on)
        }
        RoomOp::ChannelsRight { user, on } => {
            op_member_right(state, who.address, room_id, user, Right::Channels, *on)
        }
        RoomOp::Propose { user } => op_propose(state, who.address, room_id, user),
        RoomOp::AnswerProposal { user, accept } => {
            op_answer(state, who, room_id, user, *accept).await
        }
        RoomOp::Access { private, members } => {
            op_access(state, who.address, room_id, *private, members).await
        }
        RoomOp::Delete => op_delete(state, who.address, room_id),
        _ => Err(AppError::Internal("not a management action".into())),
    }
}

fn address(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

// --- separate rights and proposals ----------------------------------------------

/// What a member of a space may be allowed without being an administrator.
#[derive(Clone, Copy)]
enum Right {
    Invite,
    Channels,
}

fn op_member_right(
    state: &AppState,
    who: &str,
    room_id: &str,
    user: &str,
    right: Right,
    on: bool,
) -> ApiResult<()> {
    let (room, _) = room_for_addr(state, who, room_id, RoomAction::Edit)?;
    if room.kind != RoomKind::Space {
        return Err(AppError::bad_request(
            "separate rights exist only in spaces",
        ));
    }
    let target = state
        .storage
        .member(room_id, user)?
        .filter(|m| m.membership == Membership::Join)
        .ok_or_else(|| AppError::not_found("no such member"))?;
    let field = match right {
        Right::Invite => "can_invite",
        Right::Channels => "can_create_channels",
    };
    member_event(
        state,
        room_id,
        who,
        &json!({"user": user, "membership": "join", "role": target.role, field: on, "by": who}),
    )?;
    match right {
        Right::Invite => state.storage.set_can_invite(room_id, user, on)?,
        Right::Channels => state.storage.set_can_create_channels(room_id, user, on)?,
    }
    notify_room(state, room_id, &state.storage.joined_members(room_id)?)
}

fn proposal_event(
    state: &AppState,
    room_id: &str,
    who: &str,
    content: &ProposalContent,
) -> ApiResult<()> {
    append(state, room_id, who, event_type::PROPOSAL, &json!(content))?;
    let admins: Vec<String> = state
        .storage
        .members(room_id)?
        .into_iter()
        .filter(|m| m.membership == Membership::Join && m.role >= Role::Admin)
        .map(|m| m.user)
        .collect();
    notify_room(state, room_id, &admins)
}

fn op_propose(state: &AppState, who: &str, room_id: &str, user: &str) -> ApiResult<()> {
    let (room, _) = room_for_addr(state, who, room_id, RoomAction::View)?;
    if room.kind != RoomKind::Space {
        return Err(AppError::bad_request("members are proposed only in spaces"));
    }
    if domain_of(user).is_none() {
        return Err(AppError::bad_request("invalid address"));
    }
    let joined = state
        .storage
        .member(room_id, user)?
        .is_some_and(|m| m.membership == Membership::Join);
    if joined {
        return Err(AppError::conflict("already a member"));
    }
    if state
        .storage
        .proposals(room_id)?
        .iter()
        .any(|p| p.user == user)
    {
        return Ok(());
    }
    proposal_event(
        state,
        room_id,
        who,
        &ProposalContent {
            user: user.to_owned(),
            open: true,
            accepted: false,
        },
    )
}

/// When accepting, the administrator adds the person on behalf of the proposer: it is they who know
/// the person.
async fn op_answer(
    state: &AppState,
    who: &Party<'_>,
    room_id: &str,
    user: &str,
    accept: bool,
) -> ApiResult<()> {
    room_for_addr(state, who.address, room_id, RoomAction::Edit)?;
    let proposal = state
        .storage
        .proposals(room_id)?
        .into_iter()
        .find(|p| p.user == user)
        .ok_or_else(|| AppError::not_found("no such proposal"))?;
    if accept {
        let by = match state.local_name(&proposal.by) {
            Some(name) => state.storage.user_by_name(name)?.map(|u| u.id).map_or_else(
                || Party::remote(&proposal.by),
                |id| Party::local(id, &proposal.by),
            ),
            None => Party::remote(&proposal.by),
        };
        op_invite_local_party(state, &by, who, room_id, user).await?;
    }
    proposal_event(
        state,
        room_id,
        who.address,
        &ProposalContent {
            user: user.to_owned(),
            open: false,
            accepted: accept,
        },
    )
}

/// `GET /api/v0/rooms/{room_id}/proposals`.
pub async fn proposals(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
) -> ApiResult<Json<ProposalsResponse>> {
    room_for(&state, &me, &room_id, RoomAction::Edit)?;
    Ok(Json(ProposalsResponse {
        proposals: state.storage.proposals(&room_id)?,
    }))
}

/// `PUT /api/v0/rooms/{room_id}/proposals/{address}`: propose adding a person.
pub async fn propose(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, user)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    let user = address(&user);
    run(&state, &me, &room, RoomOp::Propose { user }).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v0/rooms/{room_id}/proposals/{address}`: an administrator's answer.
pub async fn answer_proposal(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, user)): Path<(String, String)>,
    ApiJson(req): ApiJson<AnswerProposalRequest>,
) -> ApiResult<StatusCode> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    let op = RoomOp::AnswerProposal {
        user: address(&user),
        accept: req.accept,
    };
    run(&state, &me, &room, op).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v0/rooms/{room_id}/members/{address}/invite_right`.
pub async fn invite_right(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, user)): Path<(String, String)>,
    ApiJson(req): ApiJson<MemberRightRequest>,
) -> ApiResult<StatusCode> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    let op = RoomOp::InviteRight {
        user: address(&user),
        on: req.on,
    };
    run(&state, &me, &room, op).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v0/rooms/{room_id}/members/{address}/channels_right`.
pub async fn channels_right(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, user)): Path<(String, String)>,
    ApiJson(req): ApiJson<MemberRightRequest>,
) -> ApiResult<StatusCode> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    let op = RoomOp::ChannelsRight {
        user: address(&user),
        on: req.on,
    };
    run(&state, &me, &room, op).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- who sees a channel ----------------------------------------------------------

async fn op_access(
    state: &AppState,
    who: &str,
    room_id: &str,
    private: bool,
    members: &[String],
) -> ApiResult<()> {
    let (room, _) = room_for_addr(state, who, room_id, RoomAction::Edit)?;
    let mut info = room
        .channel
        .ok_or_else(|| AppError::bad_request("access can be changed only for channels"))?;
    let wanted: Vec<(String, Role)> = state
        .storage
        .members(&info.parent)?
        .into_iter()
        .filter(|m| m.membership == Membership::Join)
        .filter(|m| {
            !private
                || m.role >= Role::Admin
                || m.user == who
                || members.iter().any(|u| address(u) == m.user)
        })
        .map(|m| (m.user, m.role))
        .collect();
    if info.private != private {
        info.private = private;
        state.storage.set_channel(room_id, &info)?;
        append(state, room_id, who, event_type::CHANNEL, &json!(info))?;
    }
    for user in state.storage.joined_members(room_id)? {
        if !wanted.iter().any(|(u, _)| *u == user) {
            op_remove_quiet(state, who, room_id, &user, Membership::Kick)?;
        }
    }
    for (user, role) in wanted {
        add_to_channel(state, room_id, &user, role, who).await;
    }
    notify_room(state, room_id, &state.storage.joined_members(room_id)?)
}

/// `PUT /api/v0/rooms/{room_id}/access`.
pub async fn access(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
    ApiJson(req): ApiJson<ChannelAccessRequest>,
) -> ApiResult<StatusCode> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    let op = RoomOp::Access {
        private: req.private,
        members: req.members,
    };
    run(&state, &me, &room, op).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- deletion --------------------------------------------------------------------

/// Deletes the room only on this server.
pub(super) fn delete_here(state: &AppState, room_id: &str, by: &str) -> ApiResult<()> {
    delete_everywhere(state, room_id, by, false)
}

/// Deletes the room here and tells the members and their servers.
fn delete_everywhere(state: &AppState, room_id: &str, by: &str, tell: bool) -> ApiResult<()> {
    if tell {
        federate(
            state,
            room_id,
            &FedEvent::RoomDeleted {
                room_id: room_id.to_owned(),
                by: by.to_owned(),
            },
        )?;
    }
    if state.calls.end(room_id) {
        super::calls::publish_change(
            state,
            CallChange::Ended {
                room_id: room_id.to_owned(),
                log: None,
            },
        )?;
    }
    let audience = state.local_ids(&state.storage.joined_members(room_id)?)?;
    state.storage.delete_room(room_id)?;
    state.events.send(
        &audience,
        Event::RoomRemoved {
            room_id: room_id.to_owned(),
            by: Some(by.to_owned()),
        },
    )?;
    Ok(())
}

fn op_delete(state: &AppState, who: &str, room_id: &str) -> ApiResult<()> {
    let (room, _) = room_for_addr(state, who, room_id, RoomAction::Delete)?;
    if room.kind == RoomKind::Space {
        for ch in state.storage.channels_of(room_id)? {
            delete_everywhere(state, &ch.id, who, true)?;
        }
    }
    delete_everywhere(state, room_id, who, true)
}

/// `POST /api/v0/rooms/{room_id}/delete`. "Only for me" is for direct chats; for everyone it needs
/// the password, as the conversation cannot be brought back.
pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
    ApiJson(req): ApiJson<DeleteRoomRequest>,
) -> ApiResult<StatusCode> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    if req.scope == DeleteScope::Me {
        if room.kind != RoomKind::Dm {
            return Err(AppError::bad_request(
                "only a direct chat can be deleted just for yourself",
            ));
        }
        state.storage.clear_room_for(&room_id, &me.address)?;
        state.events.send(
            &[me.user_id],
            Event::RoomRemoved {
                room_id: room_id.clone(),
                by: Some(me.address.clone()),
            },
        )?;
        return Ok(StatusCode::NO_CONTENT);
    }
    // A channel is minor compared to a space: no password needed.
    if room.kind != RoomKind::Channel {
        super::auth::check_password(&state, &me, req.auth_secret.as_deref().unwrap_or_default())
            .await?;
    }
    if room.kind == RoomKind::Dm {
        delete_everywhere(&state, &room_id, &me.address, true)?;
        return Ok(StatusCode::NO_CONTENT);
    }
    room_for(&state, &me, &room_id, RoomAction::Delete)?;
    run(&state, &me, &room, RoomOp::Delete).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The room was deleted on another server.
pub fn import_deleted(state: &AppState, origin: &str, room_id: &str, by: &str) -> ApiResult<()> {
    let Some(room) = state.storage.room(room_id)? else {
        return Ok(());
    };
    let allowed = match room.kind {
        RoomKind::Dm => {
            domain_of(by).as_deref() == Some(origin) && state.storage.member(room_id, by)?.is_some()
        }
        RoomKind::Saved => false,
        _ => domain_of(room_id).as_deref() == Some(origin),
    };
    if !allowed {
        return Err(AppError::forbidden("only the owner can delete the room"));
    }
    delete_everywhere(state, room_id, by, false)
}

// --- who read it -----------------------------------------------------------------

/// `GET /api/v0/rooms/{room_id}/events/{event_id}/readers`.
pub async fn readers(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, event_id)): Path<(String, String)>,
) -> ApiResult<Json<ReadersResponse>> {
    room_for(&state, &me, &room_id, RoomAction::View)?;
    let event = state
        .storage
        .event(&event_id)?
        .filter(|e| e.room_id == room_id)
        .ok_or_else(|| AppError::not_found("no such event in the room"))?;
    Ok(Json(ReadersResponse {
        readers: state.storage.readers(&room_id, event.seq, &event.sender)?,
    }))
}

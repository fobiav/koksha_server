//! Spaces with channels (spec 03 §3.9). A space is a room of kind `space` (members and roles, no
//! messages), channels are rooms of kind `channel` with a `parent`. Everything is run by the server
//! in `room_id` (as with groups): it keeps channel members the same as those of the space (private
//! channels have their own list) and gives copies to other servers through `FedInvite`.

use axum::Json;
use axum::extract::{Path, State};
use koksha_proto::encoding::b64_encode;
use koksha_proto::federation::{FedSpaceJoin, PREFIX, RoomOp};
use koksha_proto::room::{
    CHANNELS_MAX, ChannelInfo, CreateRoomRequest, JoinSpaceRequest, Membership, Role, RoomKind,
    RoomSummary, SpaceInvite, event_type,
};
use reqwest::Method;
use serde_json::json;
use subtle::ConstantTimeEq;

use super::extract::{ApiJson, CurrentUser};
use super::rooms::{
    append, member_event, notify_room, op_remove_quiet, room_for_addr, room_name, summary_for,
};
use super::rooms_remote::{self, remote_owner};
use super::users::local_user;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::remote::domain_of;
use crate::policy::{RoomAction, UserCtx};
use crate::storage::{NewRoom, RoomRow};

/// How long we wait for an invite from another server's space after asking to join.
const JOIN_WAIT_MS: i64 = 60_000;

fn space_of(state: &AppState, space_id: &str) -> ApiResult<RoomRow> {
    state
        .storage
        .room(space_id)?
        .filter(|r| r.kind == RoomKind::Space)
        .ok_or_else(|| AppError::not_found("no such space"))
}

/// A space with the channels "general" and "Voice".
pub(super) async fn create_space(
    state: &AppState,
    me: &UserCtx,
    req: &CreateRoomRequest,
) -> ApiResult<Json<RoomSummary>> {
    let name = room_name(req.name.as_deref().unwrap_or_default())?;
    let space_id = state.new_id('!');
    state.storage.create_room(&NewRoom {
        id: &space_id,
        kind: RoomKind::Space,
        name: Some(&name),
        dm_key: None,
        members: &[(me.address.clone(), Role::Owner)],
        now: now_ms(),
        channel: None,
    })?;
    member_event(
        state,
        &space_id,
        &me.address,
        &json!({"user": me.address, "membership": "join", "by": me.address}),
    )?;
    append(
        state,
        &space_id,
        &me.address,
        event_type::ROOM_NAME,
        &json!({ "name": name }),
    )?;
    notify_room(state, &space_id, std::slice::from_ref(&me.address))?;
    op_create_channel(state, &me.address, &space_id, "general", false, false, &[]).await?;
    op_create_channel(state, &me.address, &space_id, "Voice", true, false, &[]).await?;
    summary_for(state, &space_id, me)
}

/// A channel in a space (at the owner). An open one gets all members of the space, a private one
/// the creator, administrators and `members`. Returns `room_id`.
pub(super) async fn op_create_channel(
    state: &AppState,
    who: &str,
    space_id: &str,
    name: &str,
    voice: bool,
    private: bool,
    members: &[String],
) -> ApiResult<String> {
    space_of(state, space_id)?;
    room_for_addr(state, who, space_id, RoomAction::CreateChannel)?;
    let name = room_name(name)?;
    let channels = state.storage.channels_of(space_id)?;
    if channels.len() >= CHANNELS_MAX {
        return Err(AppError::bad_request("the space already has 100 channels"));
    }
    let position = channels
        .iter()
        .filter_map(|c| c.channel.as_ref().map(|i| i.position))
        .max()
        .map_or(0, |p| p + 1);
    let info = ChannelInfo {
        parent: space_id.to_owned(),
        voice,
        private,
        position,
    };
    let space_members: Vec<(String, Role)> = state
        .storage
        .members(space_id)?
        .into_iter()
        .filter(|m| m.membership == Membership::Join)
        .map(|m| (m.user, m.role))
        .collect();
    let wanted: Vec<(String, Role)> = space_members
        .into_iter()
        .filter(|(u, role)| {
            !private
                || u == who
                || *role >= Role::Admin
                || members.iter().any(|m| m.trim().eq_ignore_ascii_case(u))
        })
        .collect();
    let (local, remote): (Vec<_>, Vec<_>) = wanted
        .into_iter()
        .partition(|(u, _)| state.local_name(u).is_some());
    let room_id = state.new_id('!');
    state.storage.create_room(&NewRoom {
        id: &room_id,
        kind: RoomKind::Channel,
        name: Some(&name),
        dm_key: None,
        members: &local,
        now: now_ms(),
        channel: Some(&info),
    })?;
    for (user, role) in &local {
        member_event(
            state,
            &room_id,
            who,
            &json!({"user": user, "membership": "join", "role": role, "by": who}),
        )?;
    }
    append(
        state,
        &room_id,
        who,
        event_type::ROOM_NAME,
        &json!({ "name": name }),
    )?;
    append(state, &room_id, who, event_type::CHANNEL, &json!(info))?;
    let addresses: Vec<String> = local.into_iter().map(|(a, _)| a).collect();
    notify_room(state, &room_id, &addresses)?;
    for (user, role) in remote {
        add_remote(state, who, &room_id, &user, role).await;
    }
    Ok(room_id)
}

/// A member from another server in a channel: their server creates a copy.
async fn add_remote(state: &AppState, who: &str, room_id: &str, user: &str, role: Role) {
    match rooms_remote::invite_remote(state, who, room_id, user).await {
        Ok(()) if role != Role::Member => {
            let _ = state.storage.set_role(room_id, user, role);
            let _ = member_event(
                state,
                room_id,
                who,
                &json!({"user": user, "membership": "join", "role": role, "by": who}),
            );
        }
        Ok(()) => {}
        Err(e) => tracing::info!(%room_id, %user, "channel: member not added: {e:?}"),
    }
}

/// Adds a member of the space to a channel if they are not there yet.
pub(super) async fn add_to_channel(
    state: &AppState,
    room_id: &str,
    user: &str,
    role: Role,
    by: &str,
) {
    let already = state
        .storage
        .member(room_id, user)
        .ok()
        .flatten()
        .is_some_and(|m| m.membership == Membership::Join);
    if already {
        return;
    }
    if state.local_name(user).is_none() {
        add_remote(state, by, room_id, user, role).await;
        return;
    }
    let added = state
        .storage
        .set_member(room_id, user, role, Membership::Join, now_ms())
        .map_err(AppError::from)
        .and_then(|()| {
            member_event(
                state,
                room_id,
                by,
                &json!({"user": user, "membership": "join", "role": role, "by": by}),
            )
        })
        .and_then(|()| notify_room(state, room_id, &[user.to_owned()]));
    if let Err(e) = added {
        tracing::warn!(channel = %room_id, %user, "channel: not added: {e:?}");
    }
}

/// A new member of a space gets all open channels.
pub(super) async fn joined_space(state: &AppState, space_id: &str, user: &str, by: &str) {
    let Ok(channels) = state.storage.channels_of(space_id) else {
        return;
    };
    let role = state
        .storage
        .member(space_id, user)
        .ok()
        .flatten()
        .map_or(Role::Member, |m| m.role);
    for ch in channels {
        let private = ch.channel.as_ref().is_some_and(|c| c.private);
        if private && role < Role::Admin {
            continue;
        }
        add_to_channel(state, &ch.id, user, role, by).await;
    }
}

/// Whoever leaves or is removed from a space leaves all its channels.
pub(super) fn left_space(
    state: &AppState,
    space_id: &str,
    user: &str,
    by: &str,
    membership: Membership,
) -> ApiResult<()> {
    for ch in state.storage.channels_of(space_id)? {
        op_remove_quiet(state, by, &ch.id, user, membership)?;
    }
    Ok(())
}

/// Roles in channels are the same as in the space.
pub(super) fn sync_roles(state: &AppState, space_id: &str, by: &str) -> ApiResult<()> {
    let roles: Vec<(String, Role)> = state
        .storage
        .members(space_id)?
        .into_iter()
        .filter(|m| m.membership == Membership::Join)
        .map(|m| (m.user, m.role))
        .collect();
    for ch in state.storage.channels_of(space_id)? {
        let mut changed = false;
        for m in state.storage.members(&ch.id)? {
            if m.membership != Membership::Join {
                continue;
            }
            let Some((_, role)) = roles.iter().find(|(u, _)| *u == m.user) else {
                continue;
            };
            if *role != m.role {
                state.storage.set_role(&ch.id, &m.user, *role)?;
                member_event(
                    state,
                    &ch.id,
                    by,
                    &json!({"user": m.user, "membership": "join", "role": role, "by": by}),
                )?;
                changed = true;
            }
        }
        if changed {
            notify_room(state, &ch.id, &state.storage.joined_members(&ch.id)?)?;
        }
    }
    Ok(())
}

/// Invite code (at the owner) for those who may invite. A new one is issued by administrators.
pub(super) fn op_invite_code(
    state: &AppState,
    who: &str,
    space_id: &str,
    renew: bool,
) -> ApiResult<String> {
    space_of(state, space_id)?;
    let action = if renew {
        RoomAction::Edit
    } else {
        RoomAction::Invite
    };
    room_for_addr(state, who, space_id, action)?;
    if !renew && let Some(code) = state.storage.space_code(space_id)? {
        return Ok(code);
    }
    let code = b64_encode(&crate::crypto::random_bytes::<12>());
    state.storage.set_space_code(space_id, &code, now_ms())?;
    Ok(code)
}

/// Join by a code (at the owner): `user` is from any server.
pub(super) async fn op_join(
    state: &AppState,
    space_id: &str,
    user: &str,
    code: &str,
) -> ApiResult<()> {
    space_of(state, space_id)?;
    let valid = state
        .storage
        .space_code(space_id)?
        .is_some_and(|c| bool::from(c.as_bytes().ct_eq(code.as_bytes())));
    if !valid {
        return Err(AppError::forbidden("the invite is not valid"));
    }
    let owner = state
        .storage
        .members(space_id)?
        .into_iter()
        .find(|m| m.role == Role::Owner && m.membership == Membership::Join)
        .map_or_else(|| user.to_owned(), |m| m.user);
    let joined = state
        .storage
        .member(space_id, user)?
        .is_some_and(|m| m.membership == Membership::Join);
    if !joined {
        if state.local_name(user).is_some() {
            local_user(state, user)?;
            state
                .storage
                .set_member(space_id, user, Role::Member, Membership::Join, now_ms())?;
            member_event(
                state,
                space_id,
                user,
                &json!({"user": user, "membership": "join", "by": user}),
            )?;
            notify_room(state, space_id, &state.storage.joined_members(space_id)?)?;
        } else {
            rooms_remote::invite_remote(state, &owner, space_id, user).await?;
            notify_room(state, space_id, &state.storage.joined_members(space_id)?)?;
        }
    }
    joined_space(state, space_id, user, &owner).await;
    Ok(())
}

// --- handlers ------------------------------------------------------------------

/// `GET /api/v0/spaces/{space}/invite`: invite code (created on the first request).
pub async fn get_invite(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(space_id): Path<String>,
) -> ApiResult<Json<SpaceInvite>> {
    invite_code(&state, &me, &space_id, false).await
}

/// `POST /api/v0/spaces/{space}/invite`: a new code, the previous one stops working.
pub async fn renew_invite(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(space_id): Path<String>,
) -> ApiResult<Json<SpaceInvite>> {
    invite_code(&state, &me, &space_id, true).await
}

async fn invite_code(
    state: &AppState,
    me: &UserCtx,
    space_id: &str,
    renew: bool,
) -> ApiResult<Json<SpaceInvite>> {
    let space = space_of(state, space_id)?;
    let code = match remote_owner(state, &space) {
        Some(owner) => rooms_remote::forward(
            state,
            &owner,
            space_id,
            &me.address,
            &rooms_remote::fresh_txn(),
            RoomOp::InviteCode { renew },
        )
        .await?
        .code
        .ok_or_else(|| AppError::Internal("the owner did not send the code".into()))?,
        None => op_invite_code(state, &me.address, space_id, renew)?,
    };
    Ok(Json(SpaceInvite {
        space: space_id.to_owned(),
        code,
    }))
}

/// `POST /api/v0/spaces/join`: join by an invite.
pub async fn join(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<JoinSpaceRequest>,
) -> ApiResult<Json<RoomSummary>> {
    let space_id = req.space.trim().to_owned();
    let domain = domain_of(&space_id).ok_or_else(|| AppError::bad_request("invalid space"))?;
    if domain == state.config.domain {
        op_join(&state, &space_id, &me.address, req.code.trim()).await?;
        return summary_for(&state, &space_id, &me);
    }
    state.policy.can_federate(&state.config, &domain)?;
    state
        .storage
        .expect_space_join(&me.address, &space_id, now_ms() + JOIN_WAIT_MS)?;
    let _: () = state
        .federation
        .call(
            &domain,
            Method::POST,
            &format!("{PREFIX}/spaces/join"),
            Some(&FedSpaceJoin {
                user: me.address.clone(),
                space: space_id.clone(),
                code: req.code.trim().to_owned(),
            }),
        )
        .await
        .map_err(|e| AppError::Api(e.into_api()))?;
    summary_for(&state, &space_id, &me)
}

/// `POST /federation/v0/spaces/join`: a user of another server joins here.
pub async fn fed_join(state: &AppState, origin: &str, req: &FedSpaceJoin) -> ApiResult<()> {
    let user = req.user.to_ascii_lowercase();
    if domain_of(&user).as_deref() != Some(origin) {
        return Err(AppError::forbidden(
            "the user does not belong to the sending server",
        ));
    }
    if domain_of(&req.space).as_deref() != Some(&state.config.domain) {
        return Err(AppError::not_found("no such space"));
    }
    op_join(state, &req.space, &user, req.code.trim()).await
}

/// Whether our user may accept an invite to a copy of a space or a channel without `can_chat`: to a
/// space if they asked to join, to a channel if they are already a member of the copy of its space.
pub(super) fn accepts_without_can_chat(
    state: &AppState,
    origin: &str,
    kind: RoomKind,
    room_id: &str,
    channel: Option<&ChannelInfo>,
    invitee: &str,
) -> ApiResult<bool> {
    match kind {
        RoomKind::Space => state
            .storage
            .take_space_join(invitee, room_id, now_ms())
            .map_err(Into::into),
        RoomKind::Channel => {
            let parent = channel
                .map(|c| c.parent.as_str())
                .ok_or_else(|| AppError::bad_request("a channel without a space"))?;
            if domain_of(parent).as_deref() != Some(origin) {
                return Err(AppError::forbidden(
                    "the channel belongs to a space of another server",
                ));
            }
            let member = state
                .storage
                .member(parent, invitee)?
                .is_some_and(|m| m.membership == Membership::Join);
            if !member {
                return Err(AppError::forbidden("not a member of the space"));
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

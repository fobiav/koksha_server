//! Rooms with members from other servers (spec 04 §4.4–4.5).
//!
//! - Direct chats: each of the two servers has a full copy; an event is accepted by the sender's
//!   server and passed to the other.
//! - Groups: the owning server (the domain in `room_id`) is the only one that accepts events and
//!   changes the state; the others keep copies for their members and forward their users' actions
//!   to it ([`forward`]).

use axum::Json;
use axum::http::Method;
use koksha_proto::federation::{
    FedDmRequest, FedDmResponse, FedInvite, FedRoomOp, FedRoomOpResponse, PREFIX, RoomOp,
};
use koksha_proto::room::{
    ChannelInfo, EVENT_MAX_BYTES, Membership, Role, RoomEvent, RoomKind, RoomSummary, event_type,
};
use serde_json::{Value, json};

use super::rooms::{
    dm_peer, member_event, notify_event, notify_read, notify_room, op_invite_local_party, op_patch,
    op_remove, op_set_role, summary_for,
};
use super::timeline::op_send;
use super::users::local_user;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::crypto::sha256_b64;
use crate::federation::pct;
use crate::federation::remote::domain_of;
use crate::policy::{Party, UserCtx};
use crate::storage::{Appended, NewEvent, NewRoom, RoomRow};

/// A group of another server: the owner's domain. `None` for own groups and direct chats.
pub fn remote_owner(state: &AppState, room: &RoomRow) -> Option<String> {
    if !room.kind.is_shared() {
        return None;
    }
    domain_of(&room.id).filter(|d| *d != state.config.domain)
}

/// Performs an action of our user in a group of another server, at its owner. `txn` makes a repeat
/// safe (it gets the same answer).
pub async fn forward(
    state: &AppState,
    owner: &str,
    room_id: &str,
    actor: &str,
    txn: &str,
    op: RoomOp,
) -> ApiResult<FedRoomOpResponse> {
    // The owner must not see the same number from two of our users.
    let txn = sha256_b64(format!("{actor}|{txn}").as_bytes());
    let txn: String = txn.chars().take(43).collect();
    state
        .federation
        .call(
            owner,
            Method::PUT,
            &format!("{PREFIX}/rooms/{}/op/{txn}", pct(room_id)),
            Some(&FedRoomOp {
                actor: actor.to_owned(),
                op,
            }),
        )
        .await
        .map_err(|e| AppError::Api(e.into_api()))
}

/// Random action number (for actions without a client `txn_id`).
pub fn fresh_txn() -> String {
    koksha_proto::encoding::b64_encode(&crate::crypto::random_bytes::<12>())
}

/// A direct chat with a user of another server (spec 04 §4.4): first their server creates its copy
/// (and checks its own `can_write` rule), then we do.
pub(super) async fn create_remote_dm(
    state: &AppState,
    me: &UserCtx,
    peer: &str,
) -> ApiResult<Json<RoomSummary>> {
    let peer = peer.trim().to_ascii_lowercase();
    let domain = domain_of(&peer).ok_or_else(|| AppError::bad_request("invalid address"))?;
    let key = dm_key(&me.address, &peer);
    if let Some(id) = state.storage.room_by_dm_key(&key)? {
        return summary_for(state, &id, me);
    }
    state.policy.can_federate(&state.config, &domain)?;
    state.policy.can_write(
        &state.config,
        &state.storage,
        &me.party(),
        &Party::remote(&peer),
        None,
    )?;
    let proposed = state.new_id('!');
    let res: FedDmResponse = state
        .federation
        .call(
            &domain,
            axum::http::Method::PUT,
            &format!("{}/dm", koksha_proto::federation::PREFIX),
            Some(&FedDmRequest {
                room_id: proposed.clone(),
                creator: me.address.clone(),
                peer: peer.clone(),
            }),
        )
        .await
        .map_err(|e| AppError::Api(e.into_api()))?;
    // While we waited, a copy could have appeared by a counter-request.
    if let Some(id) = state.storage.room_by_dm_key(&key)? {
        return summary_for(state, &id, me);
    }
    let members = [
        (me.address.clone(), Role::Member),
        (peer.clone(), Role::Member),
    ];
    state.storage.create_room(&NewRoom {
        id: &res.room_id,
        kind: RoomKind::Dm,
        name: None,
        dm_key: Some(&key),
        members: &members,
        now: now_ms(),
        channel: None,
    })?;
    // If the other server named the room, its events will come from there.
    if res.room_id == proposed {
        for (user, _) in &members {
            member_event(
                state,
                &res.room_id,
                &me.address,
                &json!({"user": user, "membership": "join", "by": me.address}),
            )?;
        }
    }
    notify_room(state, &res.room_id, std::slice::from_ref(&me.address))?;
    summary_for(state, &res.room_id, me)
}

/// The key of a direct chat of two people, the same on both servers.
pub(super) fn dm_key(a: &str, b: &str) -> String {
    let mut pair = [a, b];
    pair.sort();
    format!("dm:{}|{}", pair[0], pair[1])
}

// --- federation: incoming --------------------------------------------------------

/// `PUT /federation/v0/dm`: create a copy of the direct chat of a user of `origin` with ours.
pub fn accept_remote_dm(
    state: &AppState,
    origin: &str,
    req: &FedDmRequest,
) -> ApiResult<FedDmResponse> {
    if domain_of(&req.creator).as_deref() != Some(origin)
        || domain_of(&req.room_id).as_deref() != Some(origin)
    {
        return Err(AppError::forbidden(
            "the creator and the room must belong to the sending server",
        ));
    }
    let (user, peer) = local_user(state, &req.peer)?;
    let creator = req.creator.to_ascii_lowercase();
    let key = dm_key(&creator, &peer);
    if let Some(id) = state.storage.room_by_dm_key(&key)? {
        return Ok(FedDmResponse { room_id: id });
    }
    state.policy.can_write(
        &state.config,
        &state.storage,
        &Party::remote(&creator),
        &Party::local(user.id, &peer),
        None,
    )?;
    state.storage.create_room(&NewRoom {
        id: &req.room_id,
        kind: RoomKind::Dm,
        name: None,
        dm_key: Some(&key),
        members: &[(creator, Role::Member), (peer.clone(), Role::Member)],
        now: now_ms(),
        channel: None,
    })?;
    notify_room(state, &req.room_id, &[peer])?;
    Ok(FedDmResponse {
        room_id: req.room_id.clone(),
    })
}

/// A room event from another server: check it and add it to our copy.
pub fn import_event(state: &AppState, origin: &str, event: &RoomEvent) -> ApiResult<()> {
    if state.storage.event(&event.event_id)?.is_some() {
        return Ok(()); // already there: repeated delivery
    }
    if domain_of(&event.event_id).as_deref() != Some(origin) {
        return Err(AppError::forbidden(
            "the event was not issued by the sending server",
        ));
    }
    if !event.content.is_object()
        || event.content.to_string().len() + event.kind.len() > EVENT_MAX_BYTES
    {
        return Err(AppError::bad_request("event: a JSON object up to 64 KB"));
    }
    let room = state
        .storage
        .room(&event.room_id)?
        .ok_or_else(|| AppError::not_found("no such room"))?;
    match room.kind {
        RoomKind::Dm => import_dm_event(state, origin, &room, event),
        RoomKind::Group | RoomKind::Space | RoomKind::Channel => {
            import_group_event(state, origin, &room, event)
        }
        RoomKind::Saved => Err(AppError::forbidden("Saved messages are not federated")),
    }
}

/// A group event from its owner: the owner has checked everything, the copy applies state changes
/// (members, roles, name) and adds the event.
fn import_group_event(
    state: &AppState,
    origin: &str,
    room: &RoomRow,
    event: &RoomEvent,
) -> ApiResult<()> {
    if domain_of(&room.id).as_deref() != Some(origin) {
        return Err(AppError::forbidden(
            "group events are sent only by the group's owner",
        ));
    }
    let text = |k: &str| {
        event
            .content
            .get(k)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let mut state_changed = false;
    let mut removed = None;
    match event.kind.as_str() {
        event_type::MEMBER => {
            let user = text("user").ok_or_else(|| AppError::bad_request("member: no user"))?;
            let membership: Membership = event
                .content
                .get("membership")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .ok_or_else(|| AppError::bad_request("member: invalid membership"))?;
            let role: Option<Role> = event
                .content
                .get("role")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let current = state.storage.member(&room.id, &user)?;
            let role = role.or(current.map(|m| m.role)).unwrap_or(Role::Member);
            state
                .storage
                .set_member(&room.id, &user, role, membership, now_ms())?;
            if let Some(on) = event.content.get("can_invite").and_then(Value::as_bool) {
                state.storage.set_can_invite(&room.id, &user, on)?;
            }
            if let Some(on) = event
                .content
                .get("can_create_channels")
                .and_then(Value::as_bool)
            {
                state.storage.set_can_create_channels(&room.id, &user, on)?;
            }
            if membership != Membership::Join && state.local_name(&user).is_some() {
                removed = Some(user);
            }
            state_changed = true;
        }
        event_type::ROOM_NAME => {
            state
                .storage
                .set_room_name(&room.id, text("name").as_deref())?;
            state_changed = true;
        }
        event_type::ROOM_AVATAR => {
            state
                .storage
                .set_room_avatar(&room.id, text("avatar").as_deref())?;
            state_changed = true;
        }
        event_type::CHANNEL if room.kind == RoomKind::Channel => {
            let info: ChannelInfo = serde_json::from_value(event.content.clone())
                .map_err(|_| AppError::bad_request("channel: invalid properties"))?;
            if domain_of(&info.parent).as_deref() != Some(origin) {
                return Err(AppError::forbidden(
                    "the channel belongs to a space of another server",
                ));
            }
            state.storage.set_channel(&room.id, &info)?;
            state_changed = true;
        }
        // The list of proposals changes together with the event; administrators get a new counter.
        event_type::PROPOSAL => state_changed = true,
        _ => {}
    }
    // The leaving person also gets the event about themselves: sent before they are gone.
    let mut audience = state.storage.joined_members(&room.id)?;
    if let Some(user) = &removed {
        audience.push(user.clone());
    }
    if let Appended::New(added) = state.storage.append_event(&NewEvent {
        event_id: &event.event_id,
        room_id: &room.id,
        sender: &event.sender,
        kind: &event.kind,
        content: &event.content,
        now: event.origin_ts,
        txn: None,
    })? {
        let ids = state.local_ids(&audience)?;
        state
            .events
            .send(&ids, koksha_proto::Event::Event { event: added })?;
    }
    if event.kind == event_type::REDACT
        && let Some(target) = text("target")
        && state
            .storage
            .event(&target)?
            .is_some_and(|t| t.room_id == room.id)
    {
        state.storage.redact_event(&target)?;
        if let Some(erased) = state.storage.event(&target)? {
            notify_event(state, &room.id, &erased)?;
        }
    }
    if let Some(user) = removed {
        let ids = state.local_ids(std::slice::from_ref(&user))?;
        state.events.send(
            &ids,
            koksha_proto::Event::RoomRemoved {
                room_id: room.id.clone(),
                by: None,
            },
        )?;
    }
    if state_changed {
        notify_room(state, &room.id, &state.storage.joined_members(&room.id)?)?;
    }
    Ok(())
}

/// `PUT /federation/v0/rooms/{room_id}/invite`: the group's owner adds our user. We check our half
/// of `can_chat` and create a copy of the room.
pub fn accept_invite(
    state: &AppState,
    origin: &str,
    room_id: &str,
    req: &FedInvite,
) -> ApiResult<()> {
    if domain_of(room_id).as_deref() != Some(origin) || req.state.room_id != room_id {
        return Err(AppError::forbidden("only the group's owner can invite"));
    }
    if !req.state.kind.is_shared() {
        return Err(AppError::bad_request("an invite can only be to a group"));
    }
    let (user, invitee) = local_user(state, &req.invitee)?;
    // A space and its channels: joining by an invite is the person's own consent.
    let by_space = super::spaces::accepts_without_can_chat(
        state,
        origin,
        req.state.kind,
        room_id,
        req.state.channel.as_ref(),
        &invitee,
    )?;
    let inviter = req.inviter.to_ascii_lowercase();
    // Consent of the person, whatever the owning server says.
    let consent_only = req.state.kind == RoomKind::Space;
    let inviter_party = match state
        .local_name(&inviter)
        .map(|n| state.storage.user_by_name(n))
        .transpose()?
        .flatten()
    {
        Some(u) => Party::local(u.id, &inviter),
        None => Party::remote(&inviter),
    };
    // A person moved (spec 09 §9.4): the group replaces their old address with the new one.
    let moved_here = state
        .storage
        .move_from(&inviter)?
        .is_some_and(|r| r.to == invitee);
    if !moved_here && !by_space {
        if consent_only {
            return Err(AppError::forbidden("the person did not ask to join"));
        }
        state.policy.can_chat(
            &state.storage,
            &inviter_party,
            &Party::local(user.id, &invitee),
            None,
        )?;
    }
    if state.storage.room(room_id)?.is_none() {
        let members: Vec<(String, Role)> = req
            .state
            .members
            .iter()
            .filter(|m| m.membership == Membership::Join)
            .map(|m| (m.user.clone(), m.role))
            .collect();
        state.storage.create_room(&NewRoom {
            id: room_id,
            kind: req.state.kind,
            name: req.state.name.as_deref(),
            dm_key: None,
            members: &members,
            now: now_ms(),
            channel: req.state.channel.as_ref(),
        })?;
        if let Some(avatar) = &req.state.avatar {
            state.storage.set_room_avatar(room_id, Some(avatar))?;
        }
    }
    state
        .storage
        .set_member(room_id, &invitee, Role::Member, Membership::Join, now_ms())?;
    Ok(())
}

/// `PUT /federation/v0/rooms/{room_id}/op/{txn_id}`: an action of a member from another server in
/// our group. The same checks as for our own users.
pub async fn run_op(
    state: &AppState,
    origin: &str,
    room_id: &str,
    req: &FedRoomOp,
) -> ApiResult<FedRoomOpResponse> {
    let actor = req.actor.to_ascii_lowercase();
    if domain_of(&actor).as_deref() != Some(origin) {
        return Err(AppError::forbidden(
            "the actor does not belong to the sending server",
        ));
    }
    let room = state
        .storage
        .room(room_id)?
        .ok_or_else(|| AppError::not_found("no such room"))?;
    if !room.kind.is_shared() || domain_of(room_id).as_deref() != Some(&state.config.domain) {
        return Err(AppError::not_found("no such group on this server"));
    }
    let who = Party::remote(&actor);
    let event_id = match &req.op {
        RoomOp::Send { kind, content } => Some(op_send(state, &who, room_id, kind, content, None)?),
        RoomOp::Invite { user } => {
            op_invite_local_party(state, &who, room_id, user).await?;
            None
        }
        RoomOp::Remove { user } => {
            op_remove(state, &actor, room_id, user)?;
            None
        }
        RoomOp::SetRole { user, role } => {
            op_set_role(state, &actor, room_id, user, *role)?;
            None
        }
        RoomOp::Patch(patch) => {
            op_patch(state, &actor, room_id, patch)?;
            None
        }
        RoomOp::InviteRight { .. }
        | RoomOp::ChannelsRight { .. }
        | RoomOp::Propose { .. }
        | RoomOp::AnswerProposal { .. }
        | RoomOp::Access { .. }
        | RoomOp::Delete => {
            super::manage::op_manage(state, &who, room_id, &req.op).await?;
            None
        }
        RoomOp::CreateChannel {
            name,
            voice,
            private,
            members,
        } => {
            let id = super::spaces::op_create_channel(
                state, &actor, room_id, name, *voice, *private, members,
            )
            .await?;
            return Ok(FedRoomOpResponse {
                room_id: Some(id),
                ..FedRoomOpResponse::default()
            });
        }
        RoomOp::InviteCode { renew } => {
            let code = super::spaces::op_invite_code(state, &actor, room_id, *renew)?;
            return Ok(FedRoomOpResponse {
                code: Some(code),
                ..FedRoomOpResponse::default()
            });
        }
    };
    Ok(FedRoomOpResponse {
        event_id,
        ..FedRoomOpResponse::default()
    })
}

/// Invite a user of another server to our group: their server checks its half of the rule and
/// creates a copy, then they become "joined" here.
pub async fn invite_remote(
    state: &AppState,
    inviter: &str,
    room_id: &str,
    invitee: &str,
) -> ApiResult<()> {
    let domain = domain_of(invitee).ok_or_else(|| AppError::bad_request("invalid address"))?;
    state.policy.can_federate(&state.config, &domain)?;
    let room_state = state
        .storage
        .room_state(room_id)?
        .ok_or_else(|| AppError::not_found("no such room"))?;
    let _: () = state
        .federation
        .call(
            &domain,
            Method::PUT,
            &format!("{PREFIX}/rooms/{}/invite", pct(room_id)),
            Some(&FedInvite {
                inviter: inviter.to_owned(),
                invitee: invitee.to_owned(),
                state: room_state,
            }),
        )
        .await
        .map_err(|e| AppError::Api(e.into_api()))?;
    state
        .storage
        .set_member(room_id, invitee, Role::Member, Membership::Join, now_ms())?;
    member_event(
        state,
        room_id,
        inviter,
        &json!({"user": invitee, "membership": "join", "by": inviter}),
    )?;
    Ok(())
}

fn import_dm_event(
    state: &AppState,
    origin: &str,
    room: &RoomRow,
    event: &RoomEvent,
) -> ApiResult<()> {
    if domain_of(&event.sender).as_deref() != Some(origin) {
        return Err(AppError::forbidden(
            "the sender does not belong to the sending server",
        ));
    }
    let sender = state
        .storage
        .member(&room.id, &event.sender)?
        .filter(|m| m.membership == Membership::Join)
        .ok_or_else(|| AppError::forbidden("the sender is not a member of the room"))?;
    if !event.content.is_object()
        || event.content.to_string().len() + event.kind.len() > EVENT_MAX_BYTES
    {
        return Err(AppError::bad_request("event: a JSON object up to 64 KB"));
    }
    let mut redact = None;
    match event.kind.as_str() {
        event_type::MEMBER => {
            // In a direct chat only the initial "joined" of its members.
            let user = event
                .content
                .get("user")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let join = event.content.get("membership").and_then(Value::as_str) == Some("join");
            if !join || state.storage.member(&room.id, user)?.is_none() {
                return Err(AppError::forbidden(
                    "members of a direct chat do not change",
                ));
            }
        }
        event_type::ROOM_NAME | event_type::ROOM_AVATAR => {
            return Err(AppError::forbidden("a direct chat has no name"));
        }
        event_type::CALL_LOG => {
            if domain_of(&room.id).as_deref() != Some(origin) {
                return Err(AppError::forbidden("the call was run by another server"));
            }
        }
        kind => {
            if let Some(peer) = dm_peer(state, &room.id, &sender.user)?
                && let Some(name) = state.local_name(&peer)
                && let Some(local) = state.storage.user_by_name(name)?
            {
                state.policy.can_write(
                    &state.config,
                    &state.storage,
                    &Party::remote(&sender.user),
                    &Party::local(local.id, &peer),
                    Some(&room.id),
                )?;
            }
            if matches!(
                kind,
                event_type::EDIT | event_type::REDACT | event_type::REACTION | event_type::PIN
            ) {
                let target_id = event
                    .content
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let target = state
                    .storage
                    .event(target_id)?
                    .filter(|t| t.room_id == room.id && !t.redacted)
                    .ok_or_else(|| AppError::not_found("no such event in the room"))?;
                let anyone = kind == event_type::REDACT
                    && koksha_proto::room::disappearing_ttl(&target.content).is_some();
                if kind == event_type::PIN {
                    super::timeline::check_pin(state, &room.id, &target, &event.content)?;
                } else if kind != event_type::REACTION && target.sender != event.sender && !anyone {
                    return Err(AppError::forbidden(
                        "in a direct chat you can change only your own messages",
                    ));
                }
                if kind == event_type::REDACT {
                    redact = Some(target.event_id);
                }
            }
        }
    }
    if let Appended::New(added) = state.storage.append_event(&NewEvent {
        event_id: &event.event_id,
        room_id: &room.id,
        sender: &event.sender,
        kind: &event.kind,
        content: &event.content,
        now: event.origin_ts,
        txn: None,
    })? {
        notify_event(state, &room.id, &added)?;
    }
    if let Some(target) = redact {
        state.storage.redact_event(&target)?;
        if let Some(erased) = state.storage.event(&target)? {
            notify_event(state, &room.id, &erased)?;
        }
    }
    Ok(())
}

/// A read mark of another server's user.
pub fn import_read(
    state: &AppState,
    origin: &str,
    room_id: &str,
    user: &str,
    event_id: &str,
) -> ApiResult<()> {
    if domain_of(user).as_deref() != Some(origin) {
        return Err(AppError::forbidden(
            "the user does not belong to the sending server",
        ));
    }
    let member = state.storage.member(room_id, user)?;
    if !member.is_some_and(|m| m.membership == Membership::Join) {
        return Err(AppError::forbidden("not a member of the room"));
    }
    let Some(event) = state
        .storage
        .event(event_id)?
        .filter(|e| e.room_id == room_id)
    else {
        return Ok(()); // we do not have the event yet: skip the mark
    };
    if state
        .storage
        .set_read(room_id, user, event.seq, true, now_ms())?
    {
        notify_read(state, room_id, user, event.seq, true)?;
    }
    Ok(())
}

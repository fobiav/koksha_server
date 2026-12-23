//! Rooms: creation, state, members, roles, read marks (spec 03 §3.3).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use koksha_proto::Event;
use koksha_proto::room::{
    CREATE_MEMBERS_MAX, CreateRoomRequest, Membership, PatchRoomRequest, ROOM_NAME_MAX_CHARS,
    ReadRequest, Receipt, ReceiptsResponse, Role, RoomEvent, RoomKind, RoomMember, RoomState,
    RoomSummary, RoomsResponse, SetRoleRequest, event_type,
};
use serde_json::{Value, json};

use koksha_proto::federation::{FedEvent, RoomOp};

use super::extract::{ApiJson, CurrentUser};
use super::rooms_remote::{self, remote_owner};
use super::users::local_user;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::outbox::OutboxItem;
use crate::federation::remote::domain_of;
use crate::policy::{Party, RoomAction, UserCtx};
use crate::storage::{Appended, NewEvent, NewRoom, RoomRow};

// --- shared by rooms and events ------------------------------------------------

/// A room and the asking user's membership in it, with a check of the right.
pub(super) fn room_for(
    state: &AppState,
    me: &UserCtx,
    room_id: &str,
    action: RoomAction,
) -> ApiResult<(RoomRow, RoomMember)> {
    room_for_addr(state, &me.address, room_id, action)
}

/// The same for any address (a member from another server in a group of this server).
pub(super) fn room_for_addr(
    state: &AppState,
    address: &str,
    room_id: &str,
    action: RoomAction,
) -> ApiResult<(RoomRow, RoomMember)> {
    let room = state.storage.room(room_id)?;
    let member = match &room {
        Some(r) => state.storage.member(&r.id, address)?,
        None => None,
    };
    let kind = room.as_ref().map_or(RoomKind::Group, |r| r.kind);
    state
        .policy
        .can_in_room(kind, member.as_ref(), action, None)?;
    match (room, member) {
        (Some(r), Some(m)) => Ok((r, m)),
        _ => Err(AppError::not_found("no such room")),
    }
}

/// The other side of a direct chat.
pub(super) fn dm_peer(state: &AppState, room_id: &str, me: &str) -> ApiResult<Option<String>> {
    Ok(state
        .storage
        .members(room_id)?
        .into_iter()
        .map(|m| m.user)
        .find(|u| u != me))
}

/// Checks whether one may write to the other side of a direct chat.
pub(super) fn check_dm(state: &AppState, me: &UserCtx, room_id: &str) -> ApiResult<()> {
    if let Some(peer) = dm_peer(state, room_id, &me.address)? {
        if state.local_name(&peer).is_none() {
            // The other side is on another server: its half of the rule is checked there.
            state.policy.can_chat(
                &state.storage,
                &me.party(),
                &Party::remote(&peer),
                Some(room_id),
            )?;
            return Ok(());
        }
        let (user, address) = local_user(state, &peer)?;
        state.policy.can_chat(
            &state.storage,
            &me.party(),
            &Party::local(user.id, &address),
            Some(room_id),
        )?;
    }
    Ok(())
}

/// Adds an event and sends it to members. With `txn` a repeat returns [`Appended::Repeat`].
pub(super) fn append_txn(
    state: &AppState,
    room_id: &str,
    sender: &str,
    kind: &str,
    content: &Value,
    txn: Option<(i64, &str)>,
) -> ApiResult<Appended> {
    let event_id = state.new_id('$');
    let appended = state.storage.append_event(&NewEvent {
        event_id: &event_id,
        room_id,
        sender,
        kind,
        content,
        now: now_ms(),
        txn,
    })?;
    if let Appended::New(event) = &appended {
        notify_event(state, room_id, event)?;
        // Direct chat: the event is sent by the sender's server; group: by its owner (us).
        let group_here = state
            .storage
            .room(room_id)?
            .is_some_and(|r| r.kind.is_shared() && remote_owner(state, &r).is_none());
        if group_here || state.local_name(sender).is_some() {
            federate(
                state,
                room_id,
                &FedEvent::Room {
                    event: event.clone(),
                },
            )?;
        }
    }
    Ok(appended)
}

/// Domains of room members from other servers.
pub(super) fn remote_domains(state: &AppState, room_id: &str) -> ApiResult<Vec<String>> {
    let mut domains: Vec<String> = state
        .storage
        .joined_members(room_id)?
        .iter()
        .filter(|u| state.local_name(u).is_none())
        .filter_map(|u| domain_of(u))
        .collect();
    domains.sort();
    domains.dedup();
    Ok(domains)
}

/// Sends an event to the servers of room members (through the delivery queue).
pub(super) fn federate(state: &AppState, room_id: &str, event: &FedEvent) -> ApiResult<()> {
    let domains = remote_domains(state, room_id)?;
    if domains.is_empty() {
        return Ok(());
    }
    let item = OutboxItem::Event {
        event: serde_json::to_value(event).map_err(|e| AppError::Internal(e.to_string()))?,
    };
    for domain in domains {
        state.federation.enqueue(&domain, &item)?;
    }
    Ok(())
}

/// Adds an event from the server (without `txn_id`) and sends it to members.
pub(super) fn append(
    state: &AppState,
    room_id: &str,
    sender: &str,
    kind: &str,
    content: &Value,
) -> ApiResult<RoomEvent> {
    match append_txn(state, room_id, sender, kind, content, None)? {
        Appended::New(event) => Ok(event),
        Appended::Repeat(_) => Err(AppError::Internal("repeat without txn_id".into())),
    }
}

/// Sends an event to everyone who is in the room now.
pub(super) fn notify_event(state: &AppState, room_id: &str, event: &RoomEvent) -> ApiResult<()> {
    let joined = state.storage.joined_members(room_id)?;
    // The conversation was deleted "only for me" and now has something new: it is back in the list.
    for user in &joined {
        let cleared = state.storage.cleared_seq(room_id, user)?;
        if cleared > 0 && cleared + 1 == event.seq {
            notify_room(state, room_id, std::slice::from_ref(user))?;
        }
    }
    let users = state.local_ids(&joined)?;
    state.events.send(
        &users,
        Event::Event {
            event: event.clone(),
        },
    )?;
    Ok(())
}

/// Sends members the mark "read up to `seq`"; a hidden one (`public: false`) goes only to the
/// devices of `user`.
pub(super) fn notify_read(
    state: &AppState,
    room_id: &str,
    user: &str,
    seq: i64,
    public: bool,
) -> ApiResult<()> {
    let users = if public {
        state.local_ids(&state.storage.joined_members(room_id)?)?
    } else {
        state.local_ids(&[user.to_owned()])?
    };
    state.events.send(
        &users,
        Event::Read {
            room_id: room_id.to_owned(),
            user: user.to_owned(),
            seq,
        },
    )?;
    Ok(())
}

/// Sends each of `users` (addresses) their view of the room.
pub(super) fn notify_room(state: &AppState, room_id: &str, users: &[String]) -> ApiResult<()> {
    for user in users {
        let Some(name) = state.local_name(user) else {
            continue;
        };
        let ids = state.storage.user_ids_by_names(&[name])?;
        if let Some(room) = state.storage.room_summary(room_id, user)? {
            state.events.send(&ids, Event::Room { room })?;
        }
    }
    Ok(())
}

pub(super) fn member_event(
    state: &AppState,
    room_id: &str,
    by: &str,
    content: &Value,
) -> ApiResult<()> {
    append(state, room_id, by, event_type::MEMBER, content)?;
    Ok(())
}

pub(super) fn room_name(name: &str) -> ApiResult<String> {
    let name = name.trim();
    let n = name.chars().count();
    if n == 0 || n > ROOM_NAME_MAX_CHARS {
        return Err(AppError::bad_request("name: 1 to 64 characters"));
    }
    Ok(name.to_owned())
}

pub(super) fn summary_for(
    state: &AppState,
    room_id: &str,
    me: &UserCtx,
) -> ApiResult<Json<RoomSummary>> {
    state
        .storage
        .room_summary(room_id, &me.address)?
        .map(Json)
        .ok_or_else(|| AppError::not_found("no such room"))
}

// --- handlers ------------------------------------------------------------------

/// `GET /api/v0/rooms`, by last activity, newest first.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<RoomsResponse>> {
    let mut rooms = Vec::new();
    for id in state.storage.rooms_of(&me.address)? {
        if let Some(s) = state.storage.room_summary(&id, &me.address)? {
            // A conversation deleted for oneself returns with the first new event.
            let hidden = s.last_event.is_none()
                && s.kind == RoomKind::Dm
                && state.storage.cleared_seq(&id, &me.address)? > 0;
            if !hidden {
                rooms.push(s);
            }
        }
    }
    rooms.sort_by_key(|r| std::cmp::Reverse(r.last_event.as_ref().map_or(0, |e| e.origin_ts)));
    Ok(Json(RoomsResponse { rooms }))
}

/// `POST /api/v0/rooms`. A direct chat with the same person and Saved messages are not created
/// twice.
pub async fn create(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<CreateRoomRequest>,
) -> ApiResult<Json<RoomSummary>> {
    let mut remote_members = Vec::new();
    let (dm_key, name, members) = match req.kind {
        RoomKind::Space => return super::spaces::create_space(&state, &me, &req).await,
        RoomKind::Channel => {
            let parent = req
                .parent
                .as_deref()
                .ok_or_else(|| AppError::bad_request("channel: parent is needed"))?;
            let (space, _) = room_for(&state, &me, parent, RoomAction::View)?;
            let name = req.name.clone().unwrap_or_default();
            let room_id = match remote_owner(&state, &space) {
                Some(owner) => rooms_remote::forward(
                    &state,
                    &owner,
                    parent,
                    &me.address,
                    &rooms_remote::fresh_txn(),
                    RoomOp::CreateChannel {
                        name,
                        voice: req.voice,
                        private: req.private,
                        members: req.members.clone(),
                    },
                )
                .await?
                .room_id
                .ok_or_else(|| AppError::Internal("the owner did not send the channel".into()))?,
                None => {
                    super::spaces::op_create_channel(
                        &state,
                        &me.address,
                        parent,
                        &name,
                        req.voice,
                        req.private,
                        &req.members,
                    )
                    .await?
                }
            };
            return summary_for(&state, &room_id, &me);
        }
        RoomKind::Saved => {
            if !req.members.is_empty() {
                return Err(AppError::bad_request(
                    "Saved messages have no other members",
                ));
            }
            (
                Some(format!("saved:{}", me.address)),
                None,
                vec![(me.address.clone(), Role::Owner)],
            )
        }
        RoomKind::Dm => {
            let [peer] = req.members.as_slice() else {
                return Err(AppError::bad_request(
                    "a direct chat needs exactly one other person",
                ));
            };
            if state.local_name(peer.trim()).is_none() {
                return rooms_remote::create_remote_dm(&state, &me, peer).await;
            }
            let (user, address) = local_user(&state, peer)?;
            if user.id == me.user_id {
                return Err(AppError::bad_request(
                    "a chat with yourself is Saved messages",
                ));
            }
            let key = rooms_remote::dm_key(&me.address, &address);
            if let Some(id) = state.storage.room_by_dm_key(&key)? {
                return summary_for(&state, &id, &me);
            }
            state.policy.can_chat(
                &state.storage,
                &me.party(),
                &Party::local(user.id, &address),
                None,
            )?;
            (
                Some(key),
                None,
                vec![(me.address.clone(), Role::Member), (address, Role::Member)],
            )
        }
        RoomKind::Group => {
            let name = room_name(req.name.as_deref().unwrap_or_default())?;
            if req.members.len() > CREATE_MEMBERS_MAX {
                return Err(AppError::bad_request("too many members at once"));
            }
            let mut members = vec![(me.address.clone(), Role::Owner)];
            for m in &req.members {
                if state.local_name(m.trim()).is_none() {
                    // People from other servers are added after creation, through their servers.
                    remote_members.push(m.trim().to_ascii_lowercase());
                    continue;
                }
                let (user, address) = local_user(&state, m)?;
                if members.iter().any(|(a, _)| *a == address) {
                    continue;
                }
                state.policy.can_chat(
                    &state.storage,
                    &me.party(),
                    &Party::local(user.id, &address),
                    None,
                )?;
                members.push((address, Role::Member));
            }
            (None, Some(name), members)
        }
    };

    if let Some(key) = &dm_key
        && let Some(id) = state.storage.room_by_dm_key(key)?
    {
        return summary_for(&state, &id, &me);
    }
    let room_id = state.new_id('!');
    state.storage.create_room(&NewRoom {
        id: &room_id,
        kind: req.kind,
        name: name.as_deref(),
        dm_key: dm_key.as_deref(),
        members: &members,
        now: now_ms(),
        channel: None,
    })?;
    for (user, _) in &members {
        member_event(
            &state,
            &room_id,
            &me.address,
            &json!({"user": user, "membership": "join", "by": me.address}),
        )?;
    }
    if let Some(name) = &name {
        append(
            &state,
            &room_id,
            &me.address,
            event_type::ROOM_NAME,
            &json!({ "name": name }),
        )?;
    }
    let addresses: Vec<String> = members.into_iter().map(|(a, _)| a).collect();
    notify_room(&state, &room_id, &addresses)?;
    for m in remote_members {
        // Anyone refused by their server is just not added: the group already exists.
        if let Err(e) = rooms_remote::invite_remote(&state, &me.address, &room_id, &m).await {
            tracing::info!(%room_id, user = %m, "member from another server not added: {e:?}");
        }
    }
    summary_for(&state, &room_id, &me)
}

/// `GET /api/v0/rooms/{room_id}`.
pub async fn get(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
) -> ApiResult<Json<RoomState>> {
    room_for(&state, &me, &room_id, RoomAction::View)?;
    state
        .storage
        .room_state(&room_id)?
        .map(Json)
        .ok_or_else(|| AppError::not_found("no such room"))
}

/// `PATCH /api/v0/rooms/{room_id}`: name and avatar.
pub async fn patch(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
    ApiJson(req): ApiJson<PatchRoomRequest>,
) -> ApiResult<Json<RoomSummary>> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    match rooms_remote::remote_owner(&state, &room) {
        Some(owner) => {
            let op = RoomOp::Patch(req);
            rooms_remote::forward(
                &state,
                &owner,
                &room_id,
                &me.address,
                &rooms_remote::fresh_txn(),
                op,
            )
            .await?;
        }
        None => op_patch(&state, &me.address, &room_id, &req)?,
    }
    summary_for(&state, &room_id, &me)
}

/// Name and avatar (at the group's owner).
pub(super) fn op_patch(
    state: &AppState,
    who: &str,
    room_id: &str,
    req: &PatchRoomRequest,
) -> ApiResult<()> {
    let (room, _) = room_for_addr(state, who, room_id, RoomAction::Edit)?;
    if let Some(position) = req.position {
        let mut info = room
            .channel
            .ok_or_else(|| AppError::bad_request("position is only for channels"))?;
        info.position = position;
        state.storage.set_channel(room_id, &info)?;
        append(state, room_id, who, event_type::CHANNEL, &json!(info))?;
    }
    if let Some(name) = &req.name {
        let name = room_name(name)?;
        state.storage.set_room_name(room_id, Some(&name))?;
        append(
            state,
            room_id,
            who,
            event_type::ROOM_NAME,
            &json!({ "name": name }),
        )?;
    }
    if let Some(avatar) = &req.avatar {
        let avatar = avatar.trim();
        if avatar.len() > 512 {
            return Err(AppError::bad_request("avatar: at most 512 bytes"));
        }
        let avatar = (!avatar.is_empty()).then_some(avatar);
        state.storage.set_room_avatar(room_id, avatar)?;
        append(
            state,
            room_id,
            who,
            event_type::ROOM_AVATAR,
            &json!({ "avatar": avatar }),
        )?;
    }
    notify_room(state, room_id, &state.storage.joined_members(room_id)?)
}

/// `PUT /api/v0/rooms/{room_id}/members/{address}`: add to a group (`join` at once).
pub async fn invite(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, address)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    match rooms_remote::remote_owner(&state, &room) {
        Some(owner) => {
            let op = RoomOp::Invite {
                user: address.trim().to_ascii_lowercase(),
            };
            rooms_remote::forward(
                &state,
                &owner,
                &room_id,
                &me.address,
                &rooms_remote::fresh_txn(),
                op,
            )
            .await?;
        }
        None => op_invite_local_party(&state, &me.party(), &me.party(), &room_id, &address).await?,
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Adds a member (at the group's owner). A user of another server is first accepted by their
/// server. The right to add is that of `who`; it may be another member, `by`, who knows the person
/// (`can_chat`): the administrator accepts their proposal.
pub(super) async fn op_invite_local_party(
    state: &AppState,
    by: &Party<'_>,
    who: &Party<'_>,
    room_id: &str,
    address: &str,
) -> ApiResult<()> {
    let (room, _) = room_for_addr(state, who.address, room_id, RoomAction::Invite)?;
    let address = address.trim().to_ascii_lowercase();
    if let Some(info) = &room.channel {
        if !info.private {
            return Err(AppError::forbidden(
                "members of an open channel are all members of the space",
            ));
        }
        let in_space = state
            .storage
            .member(&info.parent, &address)?
            .is_some_and(|m| m.membership == Membership::Join);
        if !in_space {
            return Err(AppError::forbidden(
                "the person must first be a member of the space",
            ));
        }
    }
    if state
        .storage
        .member(room_id, &address)?
        .is_some_and(|m| m.membership == Membership::Join)
    {
        return Err(AppError::conflict("already a member"));
    }
    if state.local_name(&address).is_none() {
        state
            .policy
            .can_chat(&state.storage, by, &Party::remote(&address), None)?;
        rooms_remote::invite_remote(state, by.address, room_id, &address).await?;
        if room.kind == RoomKind::Space {
            super::spaces::joined_space(state, room_id, &address, who.address).await;
        }
        return Ok(());
    }
    let (user, address) = local_user(state, &address)?;
    state
        .policy
        .can_chat(&state.storage, by, &Party::local(user.id, &address), None)?;
    state
        .storage
        .set_member(room_id, &address, Role::Member, Membership::Join, now_ms())?;
    member_event(
        state,
        room_id,
        who.address,
        &json!({"user": address, "membership": "join", "by": who.address}),
    )?;
    notify_room(state, room_id, std::slice::from_ref(&address))?;
    if room.kind == RoomKind::Space {
        super::spaces::joined_space(state, room_id, &address, who.address).await;
    }
    Ok(())
}

/// `DELETE /api/v0/rooms/{room_id}/members/{address}`: remove or (own address) leave. A leaving
/// owner passes the role to the longest-standing administrator, or else to the longest-standing
/// member.
pub async fn remove(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, address)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    match rooms_remote::remote_owner(&state, &room) {
        Some(owner) => {
            let op = RoomOp::Remove {
                user: address.trim().to_ascii_lowercase(),
            };
            rooms_remote::forward(
                &state,
                &owner,
                &room_id,
                &me.address,
                &rooms_remote::fresh_txn(),
                op,
            )
            .await?;
        }
        None => op_remove(&state, &me.address, &room_id, &address)?,
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Remove or leave (at the group's owner; direct chats and Saved messages: here).
pub(super) fn op_remove(
    state: &AppState,
    who: &str,
    room_id: &str,
    address: &str,
) -> ApiResult<()> {
    let address = address.trim().to_owned();
    let leaving = address == who;
    let (room, my) = room_for_addr(
        state,
        who,
        room_id,
        if leaving {
            RoomAction::Leave
        } else {
            RoomAction::View
        },
    )?;
    if !leaving && room.channel.as_ref().is_some_and(|c| !c.private) {
        return Err(AppError::forbidden(
            "nobody is removed from an open channel, only from the space",
        ));
    }
    let membership = if leaving {
        Membership::Leave
    } else {
        let target = state.storage.member(room_id, &address)?;
        state
            .policy
            .can_in_room(room.kind, Some(&my), RoomAction::Kick, target.as_ref())?;
        Membership::Kick
    };
    // Sent before the change so that the leaving person also gets the event about themselves.
    let mut audience = state.storage.joined_members(room_id)?;
    if leaving && my.role == Role::Owner {
        let heir = state
            .storage
            .members(room_id)?
            .into_iter()
            .filter(|m| m.membership == Membership::Join && m.user != who)
            .max_by_key(|m| m.role);
        if let Some(heir) = heir {
            state.storage.set_role(room_id, &heir.user, Role::Owner)?;
            member_event(
                state,
                room_id,
                who,
                &json!({"user": heir.user, "membership": "join", "role": "owner", "by": who}),
            )?;
        }
    }
    member_event(
        state,
        room_id,
        who,
        &json!({"user": address, "membership": membership, "by": who}),
    )?;
    let current = state.storage.member(room_id, &address)?;
    let role = current.map_or(Role::Member, |m| m.role);
    state
        .storage
        .set_member(room_id, &address, role, membership, now_ms())?;
    let removed = state.local_ids(std::slice::from_ref(&address))?;
    state.events.send(
        &removed,
        Event::RoomRemoved {
            room_id: room_id.to_owned(),
            by: None,
        },
    )?;
    audience.retain(|a| *a != address);
    notify_room(state, room_id, &audience)?;
    if room.kind == RoomKind::Space {
        super::spaces::left_space(state, room_id, &address, who, membership)?;
        super::spaces::sync_roles(state, room_id, who)?;
    }
    Ok(())
}

/// Removes a member from a channel following the space or access (rights are already checked).
pub(super) fn op_remove_quiet(
    state: &AppState,
    by: &str,
    room_id: &str,
    user: &str,
    membership: Membership,
) -> ApiResult<()> {
    let Some(m) = state
        .storage
        .member(room_id, user)?
        .filter(|m| m.membership == Membership::Join)
    else {
        return Ok(());
    };
    member_event(
        state,
        room_id,
        by,
        &json!({"user": user, "membership": membership, "by": by}),
    )?;
    state
        .storage
        .set_member(room_id, user, m.role, membership, now_ms())?;
    let ids = state.local_ids(&[user.to_owned()])?;
    state.events.send(
        &ids,
        Event::RoomRemoved {
            room_id: room_id.to_owned(),
            by: None,
        },
    )?;
    notify_room(state, room_id, &state.storage.joined_members(room_id)?)
}

/// `PUT /api/v0/rooms/{room_id}/members/{address}/role`.
pub async fn set_role(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((room_id, address)): Path<(String, String)>,
    ApiJson(req): ApiJson<SetRoleRequest>,
) -> ApiResult<StatusCode> {
    let (room, _) = room_for(&state, &me, &room_id, RoomAction::View)?;
    match rooms_remote::remote_owner(&state, &room) {
        Some(owner) => {
            let op = RoomOp::SetRole {
                user: address.trim().to_ascii_lowercase(),
                role: req.role,
            };
            rooms_remote::forward(
                &state,
                &owner,
                &room_id,
                &me.address,
                &rooms_remote::fresh_txn(),
                op,
            )
            .await?;
        }
        None => op_set_role(&state, &me.address, &room_id, &address, req.role)?,
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Assigns a role (at the group's owner).
pub(super) fn op_set_role(
    state: &AppState,
    who: &str,
    room_id: &str,
    address: &str,
    role: Role,
) -> ApiResult<()> {
    let (room, my) = room_for_addr(state, who, room_id, RoomAction::View)?;
    let address = address.trim().to_owned();
    let target = state.storage.member(room_id, &address)?;
    state
        .policy
        .can_in_room(room.kind, Some(&my), RoomAction::SetRole, target.as_ref())?;
    state.storage.set_role(room_id, &address, role)?;
    member_event(
        state,
        room_id,
        who,
        &json!({"user": address, "membership": "join", "role": role, "by": who}),
    )?;
    if role == Role::Owner {
        state.storage.set_role(room_id, who, Role::Admin)?;
        member_event(
            state,
            room_id,
            who,
            &json!({"user": who, "membership": "join", "role": "admin", "by": who}),
        )?;
    }
    notify_room(state, room_id, &state.storage.joined_members(room_id)?)?;
    if room.kind == RoomKind::Space {
        super::spaces::sync_roles(state, room_id, who)?;
    }
    Ok(())
}

/// `POST /api/v0/rooms/{room_id}/read`: "read up to" (only forward).
pub async fn read(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
    ApiJson(req): ApiJson<ReadRequest>,
) -> ApiResult<StatusCode> {
    room_for(&state, &me, &room_id, RoomAction::View)?;
    let event = state
        .storage
        .event(&req.event_id)?
        .filter(|e| e.room_id == room_id)
        .ok_or_else(|| AppError::not_found("no such event in the room"))?;
    let public = super::presence::visibility(&state, me.user_id)?.public_receipts();
    if !state
        .storage
        .set_read(&room_id, &me.address, event.seq, public, now_ms())?
    {
        return Ok(StatusCode::NO_CONTENT);
    }
    // A hidden mark does not go to other servers: members would see it there.
    if public {
        federate(
            &state,
            &room_id,
            &FedEvent::Read {
                room_id: room_id.clone(),
                user: me.address.clone(),
                event_id: event.event_id.clone(),
            },
        )?;
    }
    notify_read(&state, &room_id, &me.address, event.seq, public)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v0/rooms/{room_id}/receipts`: public read marks of members.
pub async fn receipts(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(room_id): Path<String>,
) -> ApiResult<Json<ReceiptsResponse>> {
    room_for(&state, &me, &room_id, RoomAction::View)?;
    let receipts = state
        .storage
        .receipts(&room_id)?
        .into_iter()
        .map(|(user, seq)| Receipt { user, seq })
        .collect();
    Ok(Json(ReceiptsResponse { receipts }))
}

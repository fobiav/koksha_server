//! Moving an account (spec 09 §9.4): the "I have moved" record, accepting it and moving the address
//! in contacts, blocks and groups of this server.

use axum::extract::State;
use axum::http::StatusCode;
use koksha_proto::Event;
use koksha_proto::error::ApiError;
use koksha_proto::federation::FedEvent;
use koksha_proto::migration::{ANNOUNCE_MAX, AnnounceMoveRequest, MoveRecord, MovedRequest};
use koksha_proto::room::{Membership, Role};
use serde_json::json;

use super::extract::{ApiJson, CurrentUser};
use super::rooms::{member_event, notify_room};
use super::{ApiResult, AppError, rooms_remote};
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::outbox::OutboxItem;
use crate::federation::remote::domain_of;
use crate::policy::UserCtx;

/// Checks the record's signature and that its key is the signed-in user's key.
fn check_own(state: &AppState, me: &UserCtx, record: &MoveRecord) -> ApiResult<()> {
    record
        .verify()
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    let user = state
        .storage
        .user_by_id(me.user_id)?
        .ok_or_else(|| AppError::unauthorized("no such user"))?;
    if record.identity_key != user.identity_key {
        return Err(AppError::forbidden(
            "the record is not signed with your identity key",
        ));
    }
    Ok(())
}

/// `PUT /api/v0/account/moved_from`, on the new server: "I moved here from `from`".
pub async fn moved_from(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<MovedRequest>,
) -> ApiResult<StatusCode> {
    check_own(&state, &me, &req.record)?;
    if req.record.to != me.address {
        return Err(AppError::bad_request(format!("to must be {}", me.address)));
    }
    state.storage.put_move(&req.record)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v0/account/moved`, on the old server: the account has moved. From then on the server
/// answers `gone` for this address and sends the record to those it knows.
pub async fn moved(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<MovedRequest>,
) -> ApiResult<StatusCode> {
    check_own(&state, &me, &req.record)?;
    if req.record.from != me.address {
        return Err(AppError::bad_request(format!(
            "from must be {}",
            me.address
        )));
    }
    let mut known: Vec<String> = state
        .storage
        .contacts_of(me.user_id)?
        .into_iter()
        .map(|c| c.user)
        .collect();
    for room_id in state.storage.rooms_of(&me.address)? {
        known.extend(state.storage.joined_members(&room_id)?);
    }
    state.storage.put_move(&req.record)?;
    announce_to(&state, &req.record, &known).await?;
    tracing::info!(from = %req.record.from, to = %req.record.to, "account moved");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v0/account/announce_move`, on the new server: send the record to the servers of the
/// listed addresses.
pub async fn announce(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<AnnounceMoveRequest>,
) -> ApiResult<StatusCode> {
    check_own(&state, &me, &req.record)?;
    if req.record.to != me.address {
        return Err(AppError::bad_request(format!("to must be {}", me.address)));
    }
    if req.notify.len() > ANNOUNCE_MAX {
        return Err(AppError::bad_request(format!(
            "notify: up to {ANNOUNCE_MAX} addresses"
        )));
    }
    state.storage.put_move(&req.record)?;
    announce_to(&state, &req.record, &req.notify).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Applies it here and sends it to the servers of the addresses (one event per domain).
async fn announce_to(state: &AppState, record: &MoveRecord, addresses: &[String]) -> ApiResult<()> {
    let own = state.config.domain.to_ascii_lowercase();
    let mut domains: Vec<String> = addresses.iter().filter_map(|a| domain_of(a)).collect();
    domains.extend(domain_of(&record.from));
    domains.sort();
    domains.dedup();
    apply(state, record, None).await?;
    let event = serde_json::to_value(FedEvent::Moved {
        record: record.clone(),
    })
    .map_err(|e| AppError::Internal(e.to_string()))?;
    for domain in domains.into_iter().filter(|d| *d != own) {
        if state.policy.can_federate(&state.config, &domain).is_err() {
            continue;
        }
        state.federation.enqueue(
            &domain,
            &OutboxItem::Event {
                event: event.clone(),
            },
        )?;
    }
    Ok(())
}

/// The `moved` event from server `origin`.
pub async fn import(state: &AppState, origin: &str, record: &MoveRecord) -> ApiResult<()> {
    record
        .verify()
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    apply(state, record, Some(origin)).await
}

/// Identity key of an address known to this server.
fn known_identity(state: &AppState, address: &str) -> ApiResult<Option<String>> {
    if let Some(name) = state.local_name(address) {
        return Ok(state.storage.user_by_name(name)?.map(|u| u.identity_key));
    }
    Ok(state.storage.remote_user(address)?.map(|p| p.identity_key))
}

/// Moves the address `from` to `to` here. `origin: None` is a record of an own user whose signature
/// and key are already checked.
async fn apply(state: &AppState, record: &MoveRecord, origin: Option<&str>) -> ApiResult<()> {
    match known_identity(state, &record.from)? {
        Some(key) if key != record.identity_key => {
            return Err(AppError::forbidden(
                "the identity key does not match the one known for from",
            ));
        }
        Some(_) => {}
        None => {
            let trusted = origin.is_none_or(|o| {
                domain_of(&record.from).as_deref() == Some(o)
                    || domain_of(&record.to).as_deref() == Some(o)
            });
            if !trusted {
                return Err(AppError::forbidden(
                    "unknown address: the record is accepted only from its server",
                ));
            }
        }
    }
    // An own record is already saved by the handler; a foreign one is saved here, a repeat changes
    // nothing.
    if origin.is_some() && !state.storage.put_move(record)? {
        return Ok(());
    }

    let (from, to) = (&record.from, &record.to);
    let (mut affected, parties) = state.storage.move_address(from, to)?;
    affected.extend(state.local_ids(&parties)?);

    // Groups owned by this server.
    let mut members: Vec<String> = Vec::new();
    for room_id in state
        .storage
        .owned_groups_with(from, &state.config.domain)?
    {
        let role = state
            .storage
            .member(&room_id, from)?
            .map_or(Role::Member, |m| m.role);
        if let Err(e) = move_member(state, &room_id, record, role).await {
            tracing::info!(room = %room_id, to = %to, "move in a group failed: {e:?}");
            continue;
        }
        members.extend(state.storage.joined_members(&room_id)?);
    }
    affected.extend(state.local_ids(&members)?);
    affected.sort_unstable();
    affected.dedup();
    state.events.send(
        &affected,
        Event::Moved {
            from: from.clone(),
            to: to.clone(),
        },
    )?;
    state.events.send(&affected, Event::Contacts)?;
    Ok(())
}

/// In a group: the new address joins with the same role, the old one leaves.
async fn move_member(
    state: &AppState,
    room_id: &str,
    record: &MoveRecord,
    role: Role,
) -> ApiResult<()> {
    let (from, to) = (&record.from, &record.to);
    let joined = state
        .storage
        .member(room_id, to)?
        .is_some_and(|m| m.membership == Membership::Join);
    if !joined {
        if state.local_name(to).is_some() {
            state
                .storage
                .set_member(room_id, to, Role::Member, Membership::Join, now_ms())?;
            member_event(
                state,
                room_id,
                from,
                &json!({"user": to, "membership": "join", "by": from}),
            )?;
        } else {
            rooms_remote::invite_remote(state, from, room_id, to).await?;
        }
    }
    if role != Role::Member {
        state.storage.set_role(room_id, to, role)?;
        member_event(
            state,
            room_id,
            from,
            &json!({"user": to, "membership": "join", "role": role, "by": from}),
        )?;
    }
    member_event(
        state,
        room_id,
        from,
        &json!({"user": from, "membership": "leave", "by": from}),
    )?;
    state
        .storage
        .set_member(room_id, from, role, Membership::Leave, now_ms())?;
    let removed = state.local_ids(std::slice::from_ref(from))?;
    state.events.send(
        &removed,
        Event::RoomRemoved {
            by: None,
            room_id: room_id.to_owned(),
        },
    )?;
    notify_room(state, room_id, &state.storage.joined_members(room_id)?)
}

/// `gone` if the address has moved or the account is deleted.
pub fn check_not_moved(state: &AppState, address: &str) -> ApiResult<()> {
    super::deletion::check_exists(state, address)?;
    match state.storage.move_from(address)? {
        Some(record) => Err(AppError::Api(ApiError::gone(record))),
        None => Ok(()),
    }
}

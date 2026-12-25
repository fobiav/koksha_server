//! Deleting an account for good (spec 09 §9.5).

use axum::extract::State;
use axum::http::StatusCode;
use koksha_proto::Event;
use koksha_proto::account::DeleteAccountRequest;
use koksha_proto::error::{ApiError, ErrorCode};
use koksha_proto::federation::FedEvent;
use koksha_proto::room::RoomKind;

use super::extract::{ApiJson, CurrentUser};
use super::rooms::op_remove;
use super::rooms_remote::remote_owner;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::outbox::OutboxItem;
use crate::federation::remote::domain_of;

/// `POST /api/v0/account/delete`: needs the password, cannot be undone.
pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<DeleteAccountRequest>,
) -> ApiResult<StatusCode> {
    super::auth::check_password(&state, &me, &req.auth_secret).await?;

    // Everyone who has to hear about it, before the traces disappear.
    let mut known: Vec<String> = state
        .storage
        .contacts_of(me.user_id)?
        .into_iter()
        .map(|c| c.user)
        .collect();
    for r in state.storage.contact_requests_of(&me.address)? {
        known.extend([r.from, r.to]);
    }
    for room_id in state.storage.rooms_of(&me.address)? {
        known.extend(state.storage.joined_members(&room_id)?);
    }
    let mut domains: Vec<String> = known.iter().filter_map(|a| domain_of(a)).collect();
    // It keeps a mirror.
    domains.extend(state.storage.backup_server(me.user_id)?.map(|(s, _)| s));
    domains.sort();
    domains.dedup();
    let event = serde_json::to_value(FedEvent::Deleted {
        user: me.address.clone(),
        erase: req.erase_messages,
    })
    .map_err(|e| AppError::Internal(e.to_string()))?;
    for domain in domains {
        if domain == state.config.domain
            || state.policy.can_federate(&state.config, &domain).is_err()
        {
            continue;
        }
        state.federation.enqueue(
            &domain,
            &OutboxItem::Event {
                event: event.clone(),
            },
        )?;
    }

    let files = state.storage.files_of(me.user_id)?;
    let avatar = state
        .storage
        .user_by_id(me.user_id)?
        .and_then(|u| u.profile.avatar);
    apply(&state, &me.address, req.erase_messages)?;
    // Files sent to others stay with their messages.
    for (id, ..) in files {
        if (req.erase_messages || avatar.as_ref() == Some(&id))
            && state.storage.remove_file(&id, me.user_id)? == Some(true)
            && let Err(e) = state.files.remove(&id).await
        {
            tracing::error!(%id, "deleting a file: {e}");
        }
    }
    // Last: until then the other devices of the person can still hear about it.
    state.storage.delete_extensions_of(&me.address)?;
    state.storage.delete_user(me.user_id)?;
    tracing::info!(user = %me.address, "account deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// The `deleted` event from server `origin`.
pub fn import(state: &AppState, origin: &str, user: &str, erase: bool) -> ApiResult<()> {
    if domain_of(user).as_deref() != Some(origin) {
        return Err(AppError::forbidden(
            "only the server of an account can delete it",
        ));
    }
    if state.storage.is_deleted(user)? {
        return Ok(());
    }
    apply(state, user, erase)
}

/// Removes the address from this server: from contacts and groups; its messages stay or are erased.
fn apply(state: &AppState, user: &str, erase: bool) -> ApiResult<()> {
    let mut knew: Vec<String> = Vec::new();
    for room_id in state.storage.rooms_of(user)? {
        let Some(room) = state.storage.room(&room_id)? else {
            continue;
        };
        let others: Vec<String> = state
            .storage
            .joined_members(&room_id)?
            .into_iter()
            .filter(|u| u != user)
            .collect();
        let owned = room.kind.is_shared() && remote_owner(state, &room).is_none();
        // A room of our own lives for people of other servers too, a copy only for ours.
        let needed = others
            .iter()
            .any(|u| owned || (state.local_name(u).is_some() && !gone(state, u)));
        if !needed {
            super::manage::delete_here(state, &room_id, user)?;
            continue;
        }
        // Members leave channels together with the space. Copies hear about it from the owner.
        if owned && room.kind != RoomKind::Channel {
            op_remove(state, user, &room_id, user)?;
        }
        knew.extend(others);
    }
    if erase {
        let n = state.storage.erase_messages_of(user)?;
        tracing::info!(%user, messages = n, "messages of a deleted account erased");
    }
    let forgotten = state.storage.forget_address(user, now_ms())?;
    knew.extend(forgotten.requests);
    // Their own other devices too.
    knew.push(user.to_owned());
    let mut ids = state.local_ids(&knew)?;
    ids.extend(forgotten.owners);
    ids.sort_unstable();
    ids.dedup();
    state.events.send(
        &ids,
        Event::Deleted {
            user: user.to_owned(),
            erased: erase,
        },
    )?;
    state.events.send(&ids, Event::Contacts)?;
    Ok(())
}

fn gone(state: &AppState, address: &str) -> bool {
    state.storage.is_deleted(address).unwrap_or(false)
}

/// `gone` if the account was deleted.
pub fn check_exists(state: &AppState, address: &str) -> ApiResult<()> {
    if state.storage.is_deleted(address)? {
        return Err(AppError::Api(ApiError::new(
            ErrorCode::Gone,
            "the account is deleted",
        )));
    }
    Ok(())
}

//! Contacts, contact requests and blocks (spec 03 §3.2).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use koksha_proto::Event;
use koksha_proto::contacts::{
    ContactRequest, ContactRequestOutcome, ContactsResponse, InviteRight, NOTE_MAX_CHARS,
    NewContactRequest, NewContactResponse, ONE_TIME_INVITES_MAX, OneTimeInvite, OneTimeInvites,
    PersonalInvite,
};
use koksha_proto::encoding::b64_encode;
use koksha_proto::user::split_address;

use koksha_proto::federation::FedEvent;

use super::extract::{ApiJson, CurrentUser};
use super::users::local_user;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::crypto::random_bytes;
use crate::federation::outbox::OutboxItem;
use crate::federation::remote::domain_of;
use crate::policy::UserCtx;
use crate::ratelimit;

/// Tells users of this server that their contacts changed.
fn notify(state: &AppState, users: &[i64]) -> ApiResult<()> {
    state.events.send(users, Event::Contacts)?;
    Ok(())
}

/// Makes two people mutual contacts and removes requests between them.
pub(super) fn befriend(
    state: &AppState,
    (my_id, me): (i64, &str),
    (other_id, other): (i64, &str),
) -> ApiResult<()> {
    let now = now_ms();
    state.storage.add_contact(my_id, other, now)?;
    state.storage.add_contact(other_id, me, now)?;
    for (from, to) in [(me, other), (other, me)] {
        if let Some(r) = state.storage.contact_request_between(from, to)? {
            state.storage.delete_contact_request(&r.id)?;
        }
    }
    notify(state, &[my_id, other_id])
}

/// A contact event to the server of user `to` (through the delivery queue).
fn send_remote(state: &AppState, to: &str, event: &FedEvent) -> ApiResult<()> {
    let domain = domain_of(to).ok_or_else(|| AppError::bad_request("invalid address"))?;
    let event = serde_json::to_value(event).map_err(|e| AppError::Internal(e.to_string()))?;
    state
        .federation
        .enqueue(&domain, &OutboxItem::Event { event })?;
    Ok(())
}

/// A contact request to a user of another server (spec 04 §4.4).
async fn request_remote(
    state: &AppState,
    me: &UserCtx,
    to: &str,
    note: Option<String>,
    code: Option<String>,
) -> ApiResult<Json<NewContactResponse>> {
    let to = to.trim().to_ascii_lowercase();
    let domain = domain_of(&to).ok_or_else(|| AppError::bad_request("invalid address"))?;
    state.policy.can_federate(&state.config, &domain)?;
    if state.storage.is_blocked(me.user_id, &to)? {
        return Err(AppError::forbidden("unblock the user first"));
    }
    // Does the person exist? (This also checks that the server answers.)
    let profile = state.federation.remote_profile(&to).await?;
    let to = profile.user;
    if let Some(incoming) = state.storage.contact_request_between(&to, &me.address)? {
        // A counter-request means it is mutual.
        state.storage.add_contact(me.user_id, &to, now_ms())?;
        state.storage.delete_contact_request(&incoming.id)?;
        send_remote(
            state,
            &to,
            &FedEvent::ContactAccept {
                from: me.address.clone(),
                to: to.clone(),
            },
        )?;
        notify(state, &[me.user_id])?;
        return Ok(Json(NewContactResponse {
            outcome: ContactRequestOutcome::Accepted,
        }));
    }
    if state
        .storage
        .contact_request_between(&me.address, &to)?
        .is_none()
        || code.is_some()
    {
        let id = b64_encode(&random_bytes::<12>());
        state.storage.put_contact_request(&ContactRequest {
            id: id.clone(),
            from: me.address.clone(),
            to: to.clone(),
            note: note.clone(),
            created_at: now_ms(),
        })?;
        send_remote(
            state,
            &to,
            &FedEvent::ContactRequest {
                id,
                from: me.address.clone(),
                to: to.clone(),
                note,
                code,
            },
        )?;
        notify(state, &[me.user_id])?;
    }
    Ok(Json(NewContactResponse {
        outcome: ContactRequestOutcome::Pending,
    }))
}

/// A contact event from server `origin` (spec 04 §4.4).
pub fn import_contact_event(state: &AppState, origin: &str, event: &FedEvent) -> ApiResult<()> {
    let (from, to) = match event {
        FedEvent::ContactRequest { from, to, .. }
        | FedEvent::ContactAccept { from, to }
        | FedEvent::ContactDecline { from, to } => (from.to_ascii_lowercase(), to),
        _ => return Err(AppError::Internal("not a contact event".into())),
    };
    if domain_of(&from).as_deref() != Some(origin) {
        return Err(AppError::forbidden(
            "the sender does not belong to the sending server",
        ));
    }
    let (user, to) = local_user(state, to)?;
    match event {
        FedEvent::ContactRequest { id, note, code, .. } => {
            // Someone who blocked you does not learn about the request (and the sender does not
            // learn about the block).
            if state.storage.is_blocked(user.id, &from)? {
                return Ok(());
            }
            let note = note
                .as_ref()
                .map(|n| n.chars().take(NOTE_MAX_CHARS).collect::<String>());
            let mine = state.storage.contact_request_between(&to, &from)?;
            let invited = match code {
                Some(code) => state.storage.use_contact_invite(user.id, code)?,
                None => false,
            };
            if invited || mine.is_some() || state.storage.has_contact(user.id, &from)? {
                // An invite, a counter-request or already a contact: mutual at once.
                state.storage.add_contact(user.id, &from, now_ms())?;
                if let Some(r) = mine {
                    state.storage.delete_contact_request(&r.id)?;
                }
                send_remote(
                    state,
                    &from,
                    &FedEvent::ContactAccept {
                        from: to.clone(),
                        to: from.clone(),
                    },
                )?;
            } else if state.storage.contact_request_between(&from, &to)?.is_none() {
                for (key, rule) in [
                    (
                        format!("contact-from:{origin}:{}", user.id),
                        ratelimit::FOREIGN_CONTACT,
                    ),
                    (
                        format!("contact-to:{}", user.id),
                        ratelimit::FOREIGN_CONTACTS,
                    ),
                ] {
                    state
                        .limits
                        .hit(&key, rule)
                        .map_err(AppError::RateLimited)?;
                }
                let id_ok = (1..=64).contains(&id.len());
                state.storage.put_contact_request(&ContactRequest {
                    id: if id_ok {
                        id.clone()
                    } else {
                        b64_encode(&random_bytes::<12>())
                    },
                    from: from.clone(),
                    to: to.clone(),
                    note,
                    created_at: now_ms(),
                })?;
            }
        }
        FedEvent::ContactAccept { .. } => {
            // Only our request can be accepted (or a counter-request sent at the same time).
            let Some(r) = state.storage.contact_request_between(&to, &from)? else {
                return Ok(());
            };
            state.storage.add_contact(user.id, &from, now_ms())?;
            state.storage.delete_contact_request(&r.id)?;
            if let Some(back) = state.storage.contact_request_between(&from, &to)? {
                state.storage.delete_contact_request(&back.id)?;
            }
        }
        _ => {
            for (a, b) in [(&from, &to), (&to, &from)] {
                if let Some(r) = state.storage.contact_request_between(a, b)? {
                    state.storage.delete_contact_request(&r.id)?;
                }
            }
        }
    }
    notify(state, &[user.id])
}

/// `GET /api/v0/contacts`.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<ContactsResponse>> {
    let blocked = state.storage.blocked_by(me.user_id)?;
    let (incoming, outgoing): (Vec<ContactRequest>, Vec<ContactRequest>) = state
        .storage
        .contact_requests_of(&me.address)?
        .into_iter()
        .filter(|r| !blocked.contains(&r.from))
        .partition(|r| r.to == me.address);
    Ok(Json(ContactsResponse {
        contacts: state.storage.contacts_of(me.user_id)?,
        incoming,
        outgoing,
        blocked,
    }))
}

/// `POST /api/v0/contacts/requests`.
///
/// If there is a counter-request already (or the other side has you in contacts), you become
/// contacts at once.
pub async fn request(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<NewContactRequest>,
) -> ApiResult<Json<NewContactResponse>> {
    state
        .limits
        .hit(
            &format!("contact:{}", me.user_id),
            ratelimit::CONTACT_REQUEST,
        )
        .map_err(AppError::RateLimited)?;
    let note = req
        .note
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty());
    if note
        .as_ref()
        .is_some_and(|n| n.chars().count() > NOTE_MAX_CHARS)
    {
        return Err(AppError::bad_request("note: at most 250 characters"));
    }
    if state.local_name(req.to.trim()).is_none() {
        return request_remote(&state, &me, &req.to, note, req.code).await;
    }
    let (to, to_addr) = local_user(&state, &req.to)?;
    if to.id == me.user_id {
        return Err(AppError::bad_request("you cannot add yourself"));
    }
    if state.storage.is_blocked(me.user_id, &to_addr)? {
        return Err(AppError::forbidden("unblock the user first"));
    }
    let accepted = Json(NewContactResponse {
        outcome: ContactRequestOutcome::Accepted,
    });
    let pending = Json(NewContactResponse {
        outcome: ContactRequestOutcome::Pending,
    });
    // Someone who blocked you does not learn about the request, and you do not learn about the
    // block.
    if state.storage.is_blocked(to.id, &me.address)? {
        return Ok(pending);
    }
    let incoming = state
        .storage
        .contact_request_between(&to_addr, &me.address)?;
    let invited = match &req.code {
        Some(code) => state.storage.use_contact_invite(to.id, code)?,
        None => false,
    };
    if invited || incoming.is_some() || state.storage.has_contact(to.id, &me.address)? {
        befriend(&state, (me.user_id, &me.address), (to.id, &to_addr))?;
        return Ok(accepted);
    }
    state.storage.put_contact_request(&ContactRequest {
        id: b64_encode(&random_bytes::<12>()),
        from: me.address.clone(),
        to: to_addr,
        note,
        created_at: now_ms(),
    })?;
    notify(&state, &[me.user_id, to.id])?;
    Ok(pending)
}

/// `POST /api/v0/contacts/requests/{id}/accept`.
pub async fn accept(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let req = state
        .storage
        .contact_request(&id)?
        .filter(|r| r.to == me.address)
        .ok_or_else(|| AppError::not_found("no such request"))?;
    if state.local_name(&req.from).is_none() {
        // A request from another server: a contact here, "accepted" to that server.
        state.storage.add_contact(me.user_id, &req.from, now_ms())?;
        state.storage.delete_contact_request(&req.id)?;
        send_remote(
            &state,
            &req.from,
            &FedEvent::ContactAccept {
                from: me.address.clone(),
                to: req.from.clone(),
            },
        )?;
        notify(&state, &[me.user_id])?;
        return Ok(StatusCode::NO_CONTENT);
    }
    let (from, from_addr) = local_user(&state, &req.from)?;
    befriend(&state, (me.user_id, &me.address), (from.id, &from_addr))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v0/contacts/requests/{id}/decline`: decline an incoming request or withdraw your own.
pub async fn decline(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let req = state
        .storage
        .contact_request(&id)?
        .filter(|r| r.to == me.address || r.from == me.address)
        .ok_or_else(|| AppError::not_found("no such request"))?;
    state.storage.delete_contact_request(&req.id)?;
    let other = if req.from == me.address {
        &req.to
    } else {
        &req.from
    };
    if state.local_name(other).is_none() {
        send_remote(
            &state,
            other,
            &FedEvent::ContactDecline {
                from: me.address.clone(),
                to: other.clone(),
            },
        )?;
    }
    let users = state.local_ids(&[req.from, req.to])?;
    notify(&state, &users)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v0/contacts/{address}`: remove from your contacts.
pub async fn remove(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(address): Path<String>,
) -> ApiResult<StatusCode> {
    if !state.storage.remove_contact(me.user_id, address.trim())? {
        return Err(AppError::not_found("no such contact"));
    }
    notify(&state, &[me.user_id])?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v0/account/invite`: personal invite code (created on the first request).
pub async fn invite(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<PersonalInvite>> {
    match state.storage.user_invite(me.user_id)? {
        Some(code) => Ok(Json(PersonalInvite {
            code,
            right: invite_right(&state, &me)?,
        })),
        None => new_invite(&state, &me),
    }
}

/// `POST /api/v0/account/invite`: a new code, the previous one stops working.
pub async fn renew_invite(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<PersonalInvite>> {
    new_invite(&state, &me)
}

fn new_invite(state: &AppState, me: &UserCtx) -> ApiResult<Json<PersonalInvite>> {
    let code = b64_encode(&random_bytes::<12>());
    state.storage.set_user_invite(me.user_id, &code)?;
    Ok(Json(PersonalInvite {
        code,
        right: invite_right(state, me)?,
    }))
}

fn invite_right(state: &AppState, me: &UserCtx) -> ApiResult<InviteRight> {
    Ok(state.policy.invite_right(
        &state.config,
        super::admin::is_admin(state, &me.username)?,
        state.storage.user_can_invite(me.user_id)?,
    ))
}

/// `GET /api/v0/account/invites`: unused one-time invites.
pub async fn one_time_invites(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<OneTimeInvites>> {
    Ok(Json(OneTimeInvites {
        invites: state.storage.one_time_invites(me.user_id)?,
    }))
}

/// `POST /api/v0/account/invites`: a new one-time invite.
pub async fn add_one_time_invite(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<OneTimeInvite>> {
    if invite_right(&state, &me)? == InviteRight::None {
        return Err(AppError::forbidden("you cannot invite new people"));
    }
    if state.storage.one_time_invites(me.user_id)?.len() >= ONE_TIME_INVITES_MAX {
        return Err(AppError::conflict("too many unused invites"));
    }
    let invite = OneTimeInvite {
        code: b64_encode(&random_bytes::<12>()),
        created_at: now_ms(),
    };
    state.storage.add_one_time_invite(me.user_id, &invite)?;
    Ok(Json(invite))
}

/// `DELETE /api/v0/account/invites/{code}`: an unused one-time invite stops working.
pub async fn delete_one_time_invite(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(code): Path<String>,
) -> ApiResult<StatusCode> {
    if !state.storage.delete_one_time_invite(me.user_id, &code)? {
        return Err(AppError::not_found("no such invite"));
    }
    Ok(StatusCode::NO_CONTENT)
}

fn valid_address(address: &str) -> ApiResult<&str> {
    let address = address.trim();
    split_address(address)
        .map(|_| address)
        .ok_or_else(|| AppError::bad_request("an address looks like name@domain"))
}

/// `PUT /api/v0/blocks/{address}`. An incoming request from this address is removed.
pub async fn block(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(address): Path<String>,
) -> ApiResult<StatusCode> {
    let address = valid_address(&address)?;
    if address == me.address {
        return Err(AppError::bad_request("you cannot block yourself"));
    }
    state
        .storage
        .set_blocked(me.user_id, address, true, now_ms())?;
    if let Some(r) = state
        .storage
        .contact_request_between(address, &me.address)?
    {
        state.storage.delete_contact_request(&r.id)?;
    }
    notify(&state, &[me.user_id])?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v0/blocks/{address}`.
pub async fn unblock(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(address): Path<String>,
) -> ApiResult<StatusCode> {
    let address = valid_address(&address)?;
    state
        .storage
        .set_blocked(me.user_id, address, false, now_ms())?;
    notify(&state, &[me.user_id])?;
    Ok(StatusCode::NO_CONTENT)
}

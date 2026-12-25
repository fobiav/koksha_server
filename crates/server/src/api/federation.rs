//! API for other servers: `/federation/v0/…` (spec 04, 02 §2.2–2.3).
//!
//! Signed requests come through [`Signed`]: the signature is already verified and `origin` is the
//! sender's domain. The rest follows the usual pattern: input checks, policy, action, events.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use koksha_proto::contacts::UserSearchResponse;
use koksha_proto::discovery::RegistrationMode;
use koksha_proto::federation::{
    CallAction, EventResult, FedCallRequest, FedCallResponse, FedDmRequest, FedDmResponse,
    FedEphemeral, FedEvent, FedInvite, FedKeysClaimRequest, FedRoomOp, FedRoomOpResponse, Peer,
    PeersResponse, ServerKey, ServerKeys, Transaction, TransactionResponse,
};
use koksha_proto::keys::{KeysClaimResponse, KeysQueryRequest, KeysQueryResponse};
use koksha_proto::user::SignedProfile;
use koksha_proto::{ApiError, ErrorCode};
use serde::Deserialize;

use super::extract::Signed;
use super::keys::{check_to_device, claim_local_keys, deliver_to_device, local_device_keys};
use super::users::local_user;
use super::{ApiResult, AppError, migration};
use super::{calls, contacts, files, rooms_remote, stream};
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::remote::{PEER_FRESH_MS, domain_of};

/// How many addresses or devices in one request.
const TARGETS_MAX: usize = 500;
/// How long the answer to a transaction is kept for repeats.
pub const FED_TXN_KEEP_MS: i64 = 7 * 24 * 3600 * 1000;

/// The address belongs to the sending server.
fn from_origin(address: &str, origin: &str) -> ApiResult<()> {
    if domain_of(address).as_deref() == Some(origin) {
        Ok(())
    } else {
        Err(AppError::forbidden(
            "the address does not belong to the sending server",
        ))
    }
}

/// `GET /federation/v0/keys`: keys of this server (no signature).
pub async fn keys(State(state): State<AppState>) -> Json<ServerKeys> {
    Json(ServerKeys {
        domain: state.config.domain.clone(),
        keys: vec![ServerKey {
            key: state.identity.public_key_string(),
            valid_from: state.identity.signing_from(),
            valid_until: None,
        }],
    })
}

/// `GET /federation/v0/peers`: known servers (no signature).
pub async fn peers(State(state): State<AppState>) -> ApiResult<Json<PeersResponse>> {
    if !state.config.federation.enabled || !state.config.federation.publish_peers {
        return Ok(Json(PeersResponse {
            peers: Vec::new(),
            offers: None,
        }));
    }
    let rows = state.storage.fed_peers(now_ms() - PEER_FRESH_MS, 200)?;
    let peers = rows
        .into_iter()
        .filter(|r| state.policy.can_federate(&state.config, &r.domain).is_ok())
        .filter_map(|r| {
            let registration: RegistrationMode =
                serde_json::from_value(serde_json::Value::String(r.registration?)).ok()?;
            Some(Peer {
                domain: r.domain,
                registration,
                users: None,
                seen_at: r.last_ok_at?,
            })
        })
        .collect();
    Ok(Json(PeersResponse {
        peers,
        offers: None,
    }))
}

/// `GET /federation/v0/users/{address}/profile`.
pub async fn profile(
    State(state): State<AppState>,
    Path(address): Path<String>,
    _req: Signed<()>,
) -> ApiResult<Json<SignedProfile>> {
    let (user, _) = local_user(&state, &address)?;
    Ok(Json(user.profile))
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
    #[serde(default)]
    requester: Option<String>,
}

/// `GET /federation/v0/users/search?q=&requester=`: by name, only those who allowed search.
pub async fn search(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
    req: Signed<()>,
) -> ApiResult<Json<UserSearchResponse>> {
    let q = query.q.trim();
    if q.is_empty() || q.chars().count() > 64 || q.contains('@') {
        return Err(AppError::bad_request("q: a name, 1 to 64 characters"));
    }
    let requester = query
        .requester
        .filter(|r| from_origin(r, &req.origin).is_ok());
    let mut users = Vec::new();
    for u in state.storage.search_users(q, 20)? {
        let blocked = match &requester {
            Some(r) => state.storage.is_blocked(u.id, r)?,
            None => false,
        };
        if !blocked {
            users.push(u.profile);
        }
    }
    Ok(Json(UserSearchResponse { users }))
}

/// `POST /federation/v0/keys/query`.
pub async fn keys_query(
    State(state): State<AppState>,
    req: Signed<KeysQueryRequest>,
) -> ApiResult<Json<KeysQueryResponse>> {
    if req.body.users.len() > TARGETS_MAX {
        return Err(AppError::bad_request("too many addresses"));
    }
    let devices = local_device_keys(&state, &req.body.users)?;
    Ok(Json(KeysQueryResponse { devices }))
}

/// `POST /federation/v0/keys/claim`.
pub async fn keys_claim(
    State(state): State<AppState>,
    req: Signed<FedKeysClaimRequest>,
) -> ApiResult<Json<KeysClaimResponse>> {
    from_origin(&req.body.requester, &req.origin)?;
    if req.body.devices.values().map(Vec::len).sum::<usize>() > TARGETS_MAX {
        return Err(AppError::bad_request("too many devices"));
    }
    let keys = claim_local_keys(&state, &req.body.requester, &req.body.devices)?;
    Ok(Json(KeysClaimResponse { keys }))
}

/// `PUT /federation/v0/send/{txn_id}`: a transaction of events and to-device messages. A repeat
/// with the same `(origin, txn_id)` gets the same answer.
pub async fn send(
    State(state): State<AppState>,
    Path(txn_id): Path<String>,
    req: Signed<Transaction>,
) -> ApiResult<Json<TransactionResponse>> {
    if txn_id.is_empty() || txn_id.len() > 64 {
        return Err(AppError::bad_request("txn_id: 1–64 characters"));
    }
    if let Some(saved) = state.storage.fed_txn(&req.origin, &txn_id)? {
        let saved: TransactionResponse =
            serde_json::from_str(&saved).map_err(|e| AppError::Internal(e.to_string()))?;
        return Ok(Json(saved));
    }
    let mut results = BTreeMap::new();
    for (i, raw) in req.body.events.iter().enumerate() {
        let Ok(event) = serde_json::from_value::<FedEvent>(raw.clone()) else {
            results.insert(
                format!("#{i}"),
                EventResult::Err(ApiError::new(ErrorCode::BadRequest, "unknown event type")),
            );
            continue;
        };
        let outcome = match &event {
            FedEvent::Room { event } => rooms_remote::import_event(&state, &req.origin, event),
            FedEvent::Read {
                room_id,
                user,
                event_id,
            } => rooms_remote::import_read(&state, &req.origin, room_id, user, event_id),
            FedEvent::Call { room_id, call } => {
                calls::import_call(&state, &req.origin, room_id, call.clone())
            }
            FedEvent::CallDeclined {
                room_id,
                call_id,
                user,
            } => calls::import_declined(&state, &req.origin, room_id, call_id, user),
            FedEvent::RoomDeleted { room_id, by } => {
                super::manage::import_deleted(&state, &req.origin, room_id, by)
            }
            FedEvent::Deleted { user, erase } => {
                super::deletion::import(&state, &req.origin, user, *erase)
            }
            FedEvent::Moved { record } => migration::import(&state, &req.origin, record).await,
            other => contacts::import_contact_event(&state, &req.origin, other),
        };
        let result = match outcome {
            Ok(()) => EventResult::ok(),
            Err(AppError::Api(e)) => EventResult::Err(e),
            Err(AppError::RateLimited(_)) => {
                EventResult::Err(ApiError::new(ErrorCode::RateLimited, "too often"))
            }
            // Our internal error: do not accept the transaction, the sender will repeat it
            // (processing events is repeatable).
            Err(AppError::Internal(e)) => {
                return Err(AppError::Internal(format!("federation event: {e}")));
            }
        };
        results.insert(event.result_key(i), result);
    }
    for batch in &req.body.to_device {
        if let Err(e) = accept_to_device(&state, &req.origin, batch) {
            // To-device messages are not repeated one by one, so a refusal only goes to the log.
            tracing::info!(origin = %req.origin, sender = %batch.sender, "to-device messages rejected: {e:?}");
        }
    }
    for raw in &req.body.ephemeral {
        // Ephemeral items are not repeated: unsuitable ones are skipped.
        match serde_json::from_value::<FedEphemeral>(raw.clone()) {
            Ok(FedEphemeral::Typing { room_id, user, on }) => {
                if from_origin(&user, &req.origin).is_ok() {
                    stream::publish_typing(&state, &room_id, &user, on);
                }
            }
            Ok(FedEphemeral::Presence { presence, to }) => {
                super::presence::import(&state, &req.origin, presence, &to);
            }
            Ok(FedEphemeral::Profile { user, to }) => {
                super::presence::import_profile(&state, &req.origin, user, &to);
            }
            Err(_) => continue,
        }
    }
    let response = TransactionResponse { results };
    if req.body.events.is_empty() && req.body.to_device.is_empty() {
        // Only ephemeral items: nobody will repeat them, no need to keep the answer.
        return Ok(Json(response));
    }
    let json = serde_json::to_string(&response).map_err(|e| AppError::Internal(e.to_string()))?;
    state
        .storage
        .fed_txn_put(&req.origin, &txn_id, &json, now_ms())?;
    Ok(Json(response))
}

/// `PUT /federation/v0/dm`: a copy of a direct chat of the sending server's user with ours.
pub async fn dm(
    State(state): State<AppState>,
    req: Signed<FedDmRequest>,
) -> ApiResult<Json<FedDmResponse>> {
    Ok(Json(rooms_remote::accept_remote_dm(
        &state,
        &req.origin,
        &req.body,
    )?))
}

/// `PUT /federation/v0/rooms/{room_id}/invite`: the owner of a group adds our user.
pub async fn room_invite(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    req: Signed<FedInvite>,
) -> ApiResult<axum::http::StatusCode> {
    rooms_remote::accept_invite(&state, &req.origin, &room_id, &req.body)?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// `POST /federation/v0/spaces/join`: a user of another server joins our space by an invite (spec
/// 04 §4.5.1).
pub async fn space_join(
    State(state): State<AppState>,
    req: Signed<koksha_proto::federation::FedSpaceJoin>,
) -> ApiResult<axum::http::StatusCode> {
    super::spaces::fed_join(&state, &req.origin, &req.body).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// `PUT /federation/v0/rooms/{room_id}/op/{txn_id}`: an action of a member in our group.
pub async fn room_op(
    State(state): State<AppState>,
    Path((room_id, txn_id)): Path<(String, String)>,
    req: Signed<FedRoomOp>,
) -> ApiResult<Json<FedRoomOpResponse>> {
    if txn_id.is_empty() || txn_id.len() > 64 {
        return Err(AppError::bad_request("txn_id: 1–64 characters"));
    }
    let key = format!("op:{txn_id}");
    if let Some(saved) = state.storage.fed_txn(&req.origin, &key)? {
        let saved = serde_json::from_str(&saved).map_err(|e| AppError::Internal(e.to_string()))?;
        return Ok(Json(saved));
    }
    let res = rooms_remote::run_op(&state, &req.origin, &room_id, &req.body).await?;
    let json = serde_json::to_string(&res).map_err(|e| AppError::Internal(e.to_string()))?;
    state
        .storage
        .fed_txn_put(&req.origin, &key, &json, now_ms())?;
    Ok(Json(res))
}

/// `POST /federation/v0/rooms/{room_id}/call/{action}`: a user of another server joins a call run
/// by us (spec 07 §7.7).
pub async fn room_call(
    State(state): State<AppState>,
    Path((room_id, action)): Path<(String, String)>,
    req: Signed<FedCallRequest>,
) -> ApiResult<Json<FedCallResponse>> {
    let action = CallAction::parse(&action).ok_or_else(|| {
        AppError::bad_request("action: join, leave, ping, decline, mute or stream")
    })?;
    from_origin(&req.body.actor, &req.origin)?;
    let device = &req.body.device_id;
    if !koksha_proto::auth::is_device_id(device) {
        return Err(AppError::bad_request(
            "device_id: 1–64 characters A–Z, 0–9, _ and -",
        ));
    }
    if calls::call_host(&state, &room_id).is_some() {
        return Err(AppError::bad_request(
            "the call of this room is run by another server",
        ));
    }
    Ok(Json(calls::run_call(
        &state,
        &req.body.actor,
        device,
        &room_id,
        action,
        &calls::CallArgs {
            call_id: req.body.call_id,
            mute: req.body.mute,
            stream: req.body.stream,
        },
    )?))
}

/// `GET /federation/v0/files/{id}`: a file uploaded to this server. `id` cannot be guessed, so the
/// server's signature is enough.
pub async fn file(
    State(state): State<AppState>,
    Path(id): Path<String>,
    _req: Signed<()>,
) -> ApiResult<axum::response::Response> {
    files::serve_local(&state, &id).await
}

/// To-device messages to own users from a user of another server.
fn accept_to_device(
    state: &AppState,
    origin: &str,
    batch: &koksha_proto::federation::FedToDevice,
) -> ApiResult<()> {
    from_origin(&batch.sender, origin)?;
    let mut targets = Vec::new();
    for (address, per_device) in &batch.messages {
        let Ok((user, address)) = local_user(state, address) else {
            continue;
        };
        if state
            .policy
            .can_send_to_device(&state.storage, &batch.sender, &address)
            .is_err()
        {
            continue;
        }
        for (device_id, content) in per_device {
            check_to_device(device_id, content)?;
            targets.push((user.id, device_id.clone(), content.clone()));
        }
    }
    deliver_to_device(state, &batch.sender, &batch.sender_device, targets)
}

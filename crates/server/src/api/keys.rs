//! Encryption keys, to-device messages, room key backup (spec 03 §3.6, 05).

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use koksha_proto::Event;
use koksha_proto::encoding::parse_ed25519;
use koksha_proto::keys::{
    ALL_DEVICES, DeviceKeys, KEY_BACKUP_MAX_BYTES, KeyBackupBlob, KeysClaimRequest,
    KeysClaimResponse, KeysQueryRequest, KeysQueryResponse, ONE_TIME_LOW, ONE_TIME_STORE_MAX,
    ONE_TIME_UPLOAD_MAX, OneTimeKey, OneTimeKeysCount, OneTimeKeysUpload, TO_DEVICE_MAX_BYTES,
    ToDeviceRequest,
};

use koksha_proto::federation::FedToDevice;

use super::extract::{ApiJson, CurrentUser};
use super::users::local_user;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::outbox::OutboxItem;
use crate::federation::remote::domain_of;
use crate::ratelimit;

/// How many recipients and devices can be given in one request.
const TARGETS_MAX: usize = 500;

fn curve_key(s: &str) -> bool {
    s.strip_prefix("curve25519:")
        .and_then(|k| koksha_proto::encoding::b64_decode_exact::<32>(k).ok())
        .is_some()
}

fn valid_one_time(k: &OneTimeKey) -> ApiResult<()> {
    let id_ok = (1..=64).contains(&k.key_id.len())
        && k.key_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-:".contains(c));
    (id_ok && curve_key(&k.key)).then_some(()).ok_or_else(|| {
        AppError::bad_request("key: key_id up to 64 characters, key is curve25519:…")
    })
}

fn rate(state: &AppState, user_id: i64) -> ApiResult<()> {
    state
        .limits
        .hit(&format!("keys:{user_id}"), ratelimit::KEYS)
        .map_err(AppError::RateLimited)
}

/// `PUT /api/v0/keys/device`: keys of one's own (current) device.
///
/// The signature is checked with the device's signing key from the profile, which closes the chain
/// "identity key → device → Olm keys".
pub async fn put_device(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(keys): ApiJson<DeviceKeys>,
) -> ApiResult<StatusCode> {
    if keys.user != me.address || keys.device_id != me.device_id {
        return Err(AppError::bad_request(
            "keys can be uploaded only for the current device",
        ));
    }
    if !curve_key(&keys.curve25519) || parse_ed25519(&keys.ed25519).is_err() {
        return Err(AppError::bad_request(
            "keys: curve25519:… and ed25519:… of 32 bytes",
        ));
    }
    let user = state
        .storage
        .user_by_id(me.user_id)?
        .ok_or_else(|| AppError::unauthorized("no such user"))?;
    let device = user
        .profile
        .devices
        .iter()
        .find(|d| d.device_id == me.device_id)
        .ok_or_else(|| {
            AppError::bad_request("the device is not in the profile: update the profile first")
        })?;
    let signing = parse_ed25519(&device.signing_key)
        .map_err(|_| AppError::Internal("device key in the profile".into()))?;
    keys.verify(&signing)
        .map_err(|e| AppError::bad_request(format!("key signature: {e}")))?;
    state.storage.set_device_keys(me.user_id, &keys, now_ms())?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v0/keys/one-time`: add one-time keys of the current device.
pub async fn upload_one_time(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<OneTimeKeysUpload>,
) -> ApiResult<Json<OneTimeKeysCount>> {
    if req.keys.len() > ONE_TIME_UPLOAD_MAX {
        return Err(AppError::bad_request("at most 100 keys at once"));
    }
    for k in req.keys.iter().chain(req.fallback.as_ref()) {
        valid_one_time(k)?;
    }
    let have = state.storage.one_time_count(me.user_id, &me.device_id)?;
    if have as usize + req.keys.len() > ONE_TIME_STORE_MAX as usize {
        return Err(AppError::bad_request("the server already has enough keys"));
    }
    let count = state.storage.add_one_time_keys(
        me.user_id,
        &me.device_id,
        &req.keys,
        req.fallback.as_ref(),
    )?;
    Ok(Json(OneTimeKeysCount { count }))
}

/// `POST /api/v0/keys/query`: keys of all devices of the users.
pub async fn query(
    State(state): State<AppState>,
    CurrentUser(_me): CurrentUser,
    ApiJson(req): ApiJson<KeysQueryRequest>,
) -> ApiResult<Json<KeysQueryResponse>> {
    if req.users.len() > TARGETS_MAX {
        return Err(AppError::bad_request("too many addresses"));
    }
    // Other servers are asked over federation; unknown addresses are skipped.
    let (local, remote): (Vec<String>, Vec<String>) = req
        .users
        .into_iter()
        .partition(|a| state.local_name(a.trim()).is_some());
    let mut devices = local_device_keys(&state, &local)?;
    if !remote.is_empty() {
        devices.extend(state.federation.remote_keys_query(&remote).await);
    }
    Ok(Json(KeysQueryResponse { devices }))
}

/// `POST /api/v0/keys/claim`: one one-time key per device.
pub async fn claim(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<KeysClaimRequest>,
) -> ApiResult<Json<KeysClaimResponse>> {
    rate(&state, me.user_id)?;
    if req.devices.values().map(Vec::len).sum::<usize>() > TARGETS_MAX {
        return Err(AppError::bad_request("too many devices"));
    }
    let (local, remote): (BTreeMap<_, _>, BTreeMap<_, _>) = req
        .devices
        .into_iter()
        .partition(|(a, _)| state.local_name(a.trim()).is_some());
    let mut keys = claim_local_keys(&state, &me.address, &local)?;
    if !remote.is_empty() {
        keys.extend(
            state
                .federation
                .remote_keys_claim(&me.address, remote)
                .await,
        );
    }
    Ok(Json(KeysClaimResponse { keys }))
}

/// Device keys of this server's users (unknown addresses are skipped).
pub fn local_device_keys(
    state: &AppState,
    users: &[String],
) -> ApiResult<BTreeMap<String, Vec<DeviceKeys>>> {
    let mut devices = BTreeMap::new();
    for address in users {
        if let Ok((user, address)) = local_user(state, address) {
            devices.insert(address, state.storage.device_keys_of(user.id)?);
        }
    }
    Ok(devices)
}

/// One-time keys of this server's users for `requester` (own or from another server). People who
/// blocked them do not give keys.
pub fn claim_local_keys(
    state: &AppState,
    requester: &str,
    devices: &BTreeMap<String, Vec<String>>,
) -> ApiResult<BTreeMap<String, BTreeMap<String, OneTimeKey>>> {
    let mut keys = BTreeMap::new();
    for (address, device_ids) in devices {
        let Ok((user, address)) = local_user(state, address) else {
            continue;
        };
        if state.storage.is_blocked(user.id, requester)? {
            continue;
        }
        let mut got = BTreeMap::new();
        for device_id in device_ids {
            if let Some((key, left)) = state.storage.claim_one_time_key(user.id, device_id)? {
                got.insert(device_id.clone(), key);
                if left < ONE_TIME_LOW {
                    state.events.send(
                        &[user.id],
                        Event::KeysLow {
                            device_id: device_id.clone(),
                            count: left,
                        },
                    )?;
                }
            }
        }
        if !got.is_empty() {
            keys.insert(address, got);
        }
    }
    Ok(keys)
}

/// `PUT /api/v0/to-device/{txn_id}`: encrypted to-device messages. To users of other servers they
/// go through the federation queue.
pub async fn to_device(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(txn_id): Path<String>,
    ApiJson(req): ApiJson<ToDeviceRequest>,
) -> ApiResult<StatusCode> {
    rate(&state, me.user_id)?;
    let txn_ok = (1..=64).contains(&txn_id.len())
        && txn_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if !txn_ok {
        return Err(AppError::bad_request(
            "txn_id: 1–64 characters A-Z a-z 0-9 . _ -",
        ));
    }
    if req.messages.values().map(BTreeMap::len).sum::<usize>() > TARGETS_MAX {
        return Err(AppError::bad_request("too many recipients"));
    }
    // Everything is checked before sending, so that nothing is sent partially.
    let mut bytes = 0;
    let mut targets = Vec::new();
    let mut remote: BTreeMap<String, FedToDevice> = BTreeMap::new();
    for (address, per_device) in &req.messages {
        for (device_id, content) in per_device {
            check_to_device(device_id, content)?;
            bytes += content.to_string().len();
        }
        if state.local_name(address.trim()).is_some() {
            let (user, address) = local_user(&state, address)?;
            state
                .policy
                .can_send_to_device(&state.storage, &me.address, &address)?;
            for (device_id, content) in per_device {
                targets.push((user.id, device_id.clone(), content.clone()));
            }
        } else {
            let address = address.trim().to_ascii_lowercase();
            let domain =
                domain_of(&address).ok_or_else(|| AppError::bad_request("invalid address"))?;
            state.policy.can_federate(&state.config, &domain)?;
            state
                .policy
                .can_send_to_device(&state.storage, &me.address, &address)?;
            remote
                .entry(domain)
                .or_insert_with(|| FedToDevice {
                    sender: me.address.clone(),
                    sender_device: me.device_id.clone(),
                    messages: BTreeMap::new(),
                })
                .messages
                .insert(address, per_device.clone());
        }
    }
    super::timeline::stored_rate(&state, me.user_id, bytes)?;
    if !state.storage.remember_txn(
        me.user_id,
        &format!("to-device:{txn_id}"),
        "to-device",
        now_ms(),
    )? {
        return Ok(StatusCode::NO_CONTENT);
    }
    deliver_to_device(&state, &me.address, &me.device_id, targets)?;
    for (domain, batch) in remote {
        state
            .federation
            .enqueue(&domain, &OutboxItem::ToDevice(batch))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Check of one to-device message.
pub fn check_to_device(device_id: &str, content: &serde_json::Value) -> ApiResult<()> {
    if !content.is_object() || content.to_string().len() > TO_DEVICE_MAX_BYTES {
        return Err(AppError::bad_request("content: a JSON object up to 64 KB"));
    }
    if !(device_id == ALL_DEVICES || (1..=64).contains(&device_id.len())) {
        return Err(AppError::bad_request("device: an id or *"));
    }
    Ok(())
}

/// Delivers to-device messages to users of this server.
pub fn deliver_to_device(
    state: &AppState,
    sender: &str,
    sender_device: &str,
    targets: Vec<(i64, String, serde_json::Value)>,
) -> ApiResult<()> {
    for (user_id, device_id, content) in targets {
        state.events.send(
            &[user_id],
            Event::ToDevice {
                sender: sender.to_owned(),
                sender_device: sender_device.to_owned(),
                device_id,
                content,
            },
        )?;
    }
    Ok(())
}

/// `GET /api/v0/keys/backup`.
pub async fn get_backup(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<KeyBackupBlob>> {
    state
        .storage
        .key_backup(me.user_id)?
        .map(Json)
        .ok_or_else(|| AppError::not_found("no key backup yet"))
}

/// `PUT /api/v0/keys/backup`: the version must be above the stored one.
pub async fn put_backup(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(blob): ApiJson<KeyBackupBlob>,
) -> ApiResult<StatusCode> {
    if blob.algorithm.is_empty() || blob.algorithm.len() > 64 {
        return Err(AppError::bad_request("algorithm: 1–64 characters"));
    }
    if blob.data.len() > KEY_BACKUP_MAX_BYTES
        || koksha_proto::encoding::b64_decode(&blob.data).is_err()
    {
        return Err(AppError::bad_request("data: base64url up to 8 MB"));
    }
    if !state.storage.put_key_backup(me.user_id, &blob)? {
        return Err(AppError::conflict(
            "the backup version is not newer than the stored one",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

//! Backup server (spec 09 §9.3): own mirror on another server, mirrors of others here and restoring
//! an account from a mirror.

use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::{Extension, Json};
use koksha_proto::account::SetBackupServerRequest;
use koksha_proto::auth::{KdfParams, PreloginResponse};
use koksha_proto::encoding::b64_encode;
use koksha_proto::federation::PREFIX;
use koksha_proto::migration::{
    Mirror, MirrorRecovery, RestoreBeginResponse, RestorePreloginRequest, RestoreProof,
};
use koksha_proto::user::{address, normalize_username, split_address};

use super::auth::{DUMMY_HASH, auth_secret, guess_rate};
use super::extract::{ApiJson, CurrentUser, Signed};
use super::{ApiResult, AppError};
use crate::AppState;
use crate::client_ip::ClientIp;
use crate::clock::now_ms;
use crate::crypto::hmac_prefix;
use crate::federation::pct;

/// How many mirrors to send in one scheduler run.
const SYNC_BATCH: u32 = 50;
/// How much space other people's mirrors may take.
const MIRRORS_MAX_BYTES: u64 = 1024 * 1024 * 1024;

/// Mirror of an own user.
fn build(state: &AppState, user_id: i64) -> ApiResult<Mirror> {
    let user = state
        .storage
        .user_by_id(user_id)?
        .ok_or_else(|| AppError::not_found("no such user"))?;
    let recovery = state
        .storage
        .recovery(user_id)?
        .map(|(auth_hash, recovery_backup)| MirrorRecovery {
            auth_hash,
            recovery_backup,
        });
    Ok(Mirror {
        user: state.address_of(&user.username),
        identity_key: user.identity_key,
        salt: user.salt,
        kdf: user.kdf,
        auth_hash: user.auth_hash,
        key_backup: user.key_backup,
        recovery,
        profile: user.profile,
        backup: state.storage.account_backup(user_id)?,
        updated_at: now_ms(),
    })
}

/// Sends a mirror to the backup server.
async fn push(state: &AppState, user_id: i64, server: &str) -> ApiResult<()> {
    let mirror = build(state, user_id)?;
    let (name, _) =
        split_address(&mirror.user).ok_or_else(|| AppError::Internal("address".into()))?;
    let _: () = state
        .federation
        .call(
            server,
            Method::PUT,
            &format!("{PREFIX}/mirror/{}", pct(name)),
            Some(&mirror),
        )
        .await
        .map_err(|e| AppError::Api(e.into_api()))?;
    state.storage.mirror_synced(user_id, server, now_ms())?;
    Ok(())
}

/// Scheduled task: send changed mirrors.
pub async fn sync_mirrors(state: &AppState) {
    let dirty = match state.storage.dirty_mirrors(SYNC_BATCH) {
        Ok(d) => d,
        Err(e) => return tracing::error!("mirrors: {e}"),
    };
    for (user_id, server) in dirty {
        if let Err(e) = push(state, user_id, &server).await {
            tracing::info!(user_id, %server, "mirror not sent: {e:?}");
        }
    }
}

/// Switches the user to `server` and sends the mirror there at once. If it does not
/// get through, the previous choice (`old`) stays.
pub(super) async fn assign(
    state: &AppState,
    user_id: i64,
    old: Option<&str>,
    server: &str,
) -> ApiResult<()> {
    state.storage.set_backup_server(user_id, Some(server))?;
    if let Err(e) = push(state, user_id, server).await {
        state.storage.set_backup_server(user_id, old)?;
        return Err(e);
    }
    Ok(())
}

/// `PUT /api/v0/account/backup_server`: choose a backup server or give it up. The mirror is sent at
/// once; if it did not arrive, the choice is not saved.
pub async fn set_backup_server(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<SetBackupServerRequest>,
) -> ApiResult<StatusCode> {
    let previous = state.storage.backup_server(me.user_id)?.map(|(s, _)| s);
    let server = req
        .server
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(s) = &server {
        if s.contains(['@', '/', ' ']) {
            return Err(AppError::bad_request("server: a domain expected"));
        }
        if *s == state.config.domain {
            return Err(AppError::bad_request(
                "the backup server must be a different one",
            ));
        }
        state.policy.can_federate(&state.config, s)?;
    }
    if req.auto {
        if server.is_some() {
            return Err(AppError::bad_request("auto: server must be null"));
        }
        state.storage.set_backup_auto(me.user_id, true)?;
        if previous.is_none() {
            super::assign_backups(&state).await;
        }
        return Ok(StatusCode::NO_CONTENT);
    }
    if server == previous {
        state.storage.set_backup_auto(me.user_id, false)?;
        return Ok(StatusCode::NO_CONTENT);
    }
    match &server {
        Some(s) => assign(&state, me.user_id, previous.as_deref(), s).await?,
        None => state.storage.set_backup_server(me.user_id, None)?,
    }
    state.storage.set_backup_auto(me.user_id, false)?;
    // Tell the old backup server to remove the mirror (if it is not reached, no harm: the mirror
    // gets outdated).
    if let Some(old) = previous {
        let r: Result<(), _> = state
            .federation
            .call(
                &old,
                Method::DELETE,
                &format!("{PREFIX}/mirror/{}", pct(&me.username)),
                None::<&()>,
            )
            .await;
        if let Err(e) = r {
            tracing::info!(server = %old, "old mirror not removed: {e:?}");
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /federation/v0/mirror/{username}`: mirror of the sending server's user.
pub async fn put_mirror(
    State(state): State<AppState>,
    Path(username): Path<String>,
    req: Signed<Mirror>,
) -> ApiResult<StatusCode> {
    if !state.config.mirrors && !state.policy.trusts(&state.config, &req.origin) {
        return Err(AppError::forbidden(
            "this server does not keep account copies",
        ));
    }
    let name = normalize_username(&username).ok_or_else(|| AppError::bad_request("username"))?;
    let m = &req.body;
    if m.user != address(&name, &req.origin) {
        return Err(AppError::forbidden(
            "the mirror does not belong to a user of the sending server",
        ));
    }
    m.profile
        .verify()
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    if m.profile.user != m.user || m.profile.identity_key != m.identity_key {
        return Err(AppError::bad_request(
            "the profile does not match the mirror",
        ));
    }
    if !m.kdf.is_acceptable() {
        return Err(AppError::bad_request("kdf: the parameters are too weak"));
    }
    // Other people's copies must not eat the disk.
    if state.storage.mirror_totals()?.1 > MIRRORS_MAX_BYTES
        && state.storage.mirror(&m.user)?.is_none()
    {
        return Err(AppError::forbidden("no room for more account copies"));
    }
    if !state.storage.put_mirror(&req.origin, m)? {
        return Err(AppError::conflict(
            "the mirror is older than the stored one",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /federation/v0/mirror/{username}`.
pub async fn delete_mirror(
    State(state): State<AppState>,
    Path(username): Path<String>,
    req: Signed<()>,
) -> ApiResult<StatusCode> {
    let name = normalize_username(&username).ok_or_else(|| AppError::bad_request("username"))?;
    state.storage.delete_mirror(&address(&name, &req.origin))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v0/auth/restore/prelogin`: salt and parameters from the mirror.
pub async fn restore_prelogin(
    State(state): State<AppState>,
    ApiJson(req): ApiJson<RestorePreloginRequest>,
) -> ApiResult<Json<PreloginResponse>> {
    let user = req.user.trim().to_ascii_lowercase();
    if let Some(m) = state.storage.mirror(&user)? {
        return Ok(Json(PreloginResponse {
            salt: m.salt,
            kdf: m.kdf,
        }));
    }
    let fake = hmac_prefix::<16>(
        state.identity.secret(),
        format!("restore:{user}").as_bytes(),
    );
    Ok(Json(PreloginResponse {
        salt: b64_encode(&fake),
        kdf: KdfParams::default(),
    }))
}

/// The mirror, if the password or the phrase fits. The response time does not reveal whether there
/// is one.
pub async fn check_restore(
    state: &AppState,
    ip: Option<ClientIp>,
    proof: &RestoreProof,
) -> ApiResult<Mirror> {
    let user = proof.user.trim().to_ascii_lowercase();
    guess_rate(state, ip, "restore", &user)?;
    let mirror = state.storage.mirror(&user)?;
    let (secret, stored) = match (&proof.auth_secret, &proof.recovery_auth) {
        (Some(s), None) => (
            auth_secret(s)?,
            mirror.as_ref().map(|m| m.auth_hash.clone()),
        ),
        (None, Some(s)) => (
            auth_secret(s)?,
            mirror
                .as_ref()
                .and_then(|m| m.recovery.as_ref().map(|r| r.auth_hash.clone())),
        ),
        _ => {
            return Err(AppError::bad_request(
                "exactly one of auth_secret and recovery_auth is needed",
            ));
        }
    };
    let ok = state
        .passwords
        .verify(
            secret,
            stored.clone().unwrap_or_else(|| DUMMY_HASH.to_owned()),
        )
        .await?;
    match mirror {
        Some(m) if ok && stored.is_some() => Ok(m),
        _ => Err(AppError::unauthorized(
            "no copy of the account or a wrong password",
        )),
    }
}

/// `POST /api/v0/auth/restore/begin`: a copy of the key and data by the password or the phrase.
pub async fn restore_begin(
    State(state): State<AppState>,
    ip: Option<Extension<ClientIp>>,
    ApiJson(proof): ApiJson<RestoreProof>,
) -> ApiResult<Json<RestoreBeginResponse>> {
    let m = check_restore(&state, ip.map(|Extension(ip)| ip), &proof).await?;
    let by_phrase = proof.recovery_auth.is_some();
    Ok(Json(RestoreBeginResponse {
        key_backup: (!by_phrase).then(|| m.key_backup.clone()),
        recovery_backup: if by_phrase {
            m.recovery.map(|r| r.recovery_backup)
        } else {
            None
        },
        backup: m.backup,
        profile: m.profile,
    }))
}

//! One's own account: profile and preferences (spec 03 §3.2).

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use koksha_proto::Event;
use koksha_proto::account::{
    ACCOUNT_BACKUP_MAX_BYTES, AccountBackup, BackupServerInfo, MeResponse, PREFS_MAX_BYTES,
};
use koksha_proto::user::SignedProfile;
use serde_json::Value;

use super::extract::{ApiJson, CurrentUser};
use super::{ApiResult, AppError};
use crate::AppState;

/// `GET /api/v0/me`.
pub async fn me(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<MeResponse>> {
    let user = state
        .storage
        .user_by_id(me.user_id)?
        .ok_or_else(|| AppError::unauthorized("no such user"))?;
    Ok(Json(MeResponse {
        user: me.address,
        profile: user.profile,
        prefs: state.storage.prefs(me.user_id)?,
        recovery: state.storage.recovery(me.user_id)?.is_some(),
        backup_server: state
            .storage
            .backup_server(me.user_id)?
            .map(|(server, synced_at)| BackupServerInfo { server, synced_at }),
        backup_auto: state.storage.backup_auto(me.user_id)?,
        admin: super::admin::is_admin(&state, &me.username)?,
        reports_to: state.config.reports_to.clone(),
    }))
}

/// `PUT /api/v0/me/profile`: a new signed profile.
///
/// The identity key cannot be changed this way (that is a move, a separate procedure), and
/// `updated_at` must grow so that an old profile cannot be replayed.
pub async fn put_profile(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(profile): ApiJson<SignedProfile>,
) -> ApiResult<StatusCode> {
    profile
        .verify()
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    let user = state
        .storage
        .user_by_id(me.user_id)?
        .ok_or_else(|| AppError::unauthorized("no such user"))?;
    if profile.user != me.address {
        return Err(AppError::bad_request(format!(
            "profile.user must be {}",
            me.address
        )));
    }
    if profile.identity_key != user.identity_key {
        return Err(AppError::forbidden(
            "the identity key changes only by moving the account",
        ));
    }
    if profile.updated_at <= user.profile.updated_at {
        return Err(AppError::conflict(
            "the profile is older than the stored one (updated_at)",
        ));
    }
    state.storage.set_profile(me.user_id, &profile)?;
    state.storage.mark_mirror_dirty(me.user_id)?;
    super::presence::publish_profile(&state, &me);
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v0/me/prefs`: preferences (a JSON object up to 256 KB).
pub async fn put_prefs(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(prefs): ApiJson<Value>,
) -> ApiResult<StatusCode> {
    if !prefs.is_object() {
        return Err(AppError::bad_request("prefs: a JSON object expected"));
    }
    if prefs.to_string().len() > PREFS_MAX_BYTES {
        return Err(AppError::bad_request("prefs: larger than 256 KB"));
    }
    let before = super::presence::visibility(&state, me.user_id)?;
    state.storage.set_prefs(me.user_id, &prefs)?;
    state.events.send(&[me.user_id], Event::Prefs)?;
    if super::presence::Visibility::from_prefs(&prefs) != before {
        super::presence::publish(&state, me.user_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v0/account/backup`: the copy of account data (spec 09 §9.2).
pub async fn get_backup(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<AccountBackup>> {
    state
        .storage
        .account_backup(me.user_id)?
        .map(Json)
        .ok_or_else(|| AppError::not_found("no copy of account data"))
}

/// `PUT /api/v0/account/backup`: a new copy; the version must grow.
pub async fn put_backup(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(backup): ApiJson<AccountBackup>,
) -> ApiResult<StatusCode> {
    if backup.data.len() > ACCOUNT_BACKUP_MAX_BYTES {
        return Err(AppError::bad_request("data: larger than 1 MB"));
    }
    if koksha_proto::encoding::b64_decode(&backup.data).is_err() {
        return Err(AppError::bad_request("data: base64url expected"));
    }
    if !state.storage.put_account_backup(me.user_id, &backup)? {
        return Err(AppError::conflict(
            "the version is not above the stored one",
        ));
    }
    state.storage.mark_mirror_dirty(me.user_id)?;
    Ok(StatusCode::NO_CONTENT)
}

//! Registration, sign-in, sessions, password change (spec 03 §3.1, 01 §1.4).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use koksha_proto::auth::{
    AuthResponse, ChangePasswordRequest, KdfParams, KeyBackup, LoginRequest, LoginResponse,
    NewDevice, PreloginRequest, PreloginResponse, RecoverBeginRequest, RecoverBeginResponse,
    RecoverRequest, RegisterRequest, SessionInfo, SessionsResponse, SetRecoveryRequest,
};
use koksha_proto::encoding::{b64_decode_exact, b64_encode};
use koksha_proto::user::normalize_username;

use super::extract::{ApiJson, CurrentUser};
use super::{ApiResult, AppError};
use crate::AppState;
use crate::client_ip::ClientIp;
use crate::clock::now_ms;
use crate::crypto::{hmac_prefix, new_token, sha256_b64};
use crate::policy::{Actor, UserCtx};
use crate::ratelimit;
use crate::storage::{Created, NewUser};

// --- input checks --------------------------------------------------------------

pub(super) fn username(input: &str) -> ApiResult<String> {
    normalize_username(input).ok_or_else(|| {
        AppError::bad_request(
            "username: 3–32 characters a-z, 0-9, _ . -, starting with a letter or a digit",
        )
    })
}

fn salt(s: &str) -> ApiResult<()> {
    b64_decode_exact::<16>(s)
        .map(|_| ())
        .map_err(|_| AppError::bad_request("salt: 16 bytes of base64url"))
}

pub(super) fn auth_secret(s: &str) -> ApiResult<[u8; 32]> {
    b64_decode_exact::<32>(s)
        .map_err(|_| AppError::bad_request("auth_secret: 32 bytes of base64url"))
}

fn kdf(k: &KdfParams) -> ApiResult<()> {
    k.is_acceptable()
        .then_some(())
        .ok_or_else(|| AppError::bad_request("kdf: the parameters are too weak"))
}

fn key_backup(b: &KeyBackup) -> ApiResult<()> {
    let nonce_ok = b64_decode_exact::<24>(&b.nonce).is_ok();
    let ct_ok = koksha_proto::encoding::b64_decode(&b.ciphertext)
        .is_ok_and(|c| (16..=4096).contains(&c.len()));
    (nonce_ok && ct_ok).then_some(()).ok_or_else(|| {
        AppError::bad_request("key_backup: 24-byte nonce, 16–4096 bytes of ciphertext")
    })
}

fn device(d: &NewDevice) -> ApiResult<()> {
    let id_ok = koksha_proto::auth::is_device_id(&d.device_id);
    let name_len = d.name.trim().chars().count();
    (id_ok && (1..=64).contains(&name_len))
        .then_some(())
        .ok_or_else(|| {
            AppError::bad_request(
                "device: id up to 64 characters A-Z a-z 0-9 _ -, name 1–64 characters",
            )
        })
}

/// Limits guessing a password of `name` (or a phrase): counted for the address it is guessed from,
/// so that a stranger cannot keep the owner out. `what` separates kinds of names.
pub(super) fn guess_rate(
    state: &AppState,
    ip: Option<ClientIp>,
    what: &str,
    name: &str,
) -> ApiResult<()> {
    let hit = |key: String, rule| state.limits.hit(&key, rule).map_err(AppError::RateLimited);
    match ip {
        Some(ip) => {
            hit(format!("guess:{ip}"), ratelimit::LOGIN_ADDRESS)?;
            hit(format!("{what}:{name}:{ip}"), ratelimit::LOGIN)?;
            hit(format!("{what}:{name}"), ratelimit::LOGIN_NAME)
        }
        None => hit(format!("{what}:{name}"), ratelimit::LOGIN),
    }
}

/// The same for someone already signed in: strangers do not count.
fn confirm_rate(state: &AppState, me: &UserCtx) -> ApiResult<()> {
    state
        .limits
        .hit(&format!("confirm:{}", me.user_id), ratelimit::LOGIN)
        .map_err(AppError::RateLimited)
}

/// Confirming a dangerous action with the user's password.
pub(super) async fn check_password(state: &AppState, me: &UserCtx, secret: &str) -> ApiResult<()> {
    confirm_rate(state, me)?;
    let secret = auth_secret(secret)?;
    let user = state
        .storage
        .user_by_id(me.user_id)?
        .ok_or_else(|| AppError::unauthorized("no such user"))?;
    if !state.passwords.verify(secret, user.auth_hash).await? {
        return Err(AppError::forbidden("wrong password"));
    }
    Ok(())
}

fn not_disabled(state: &AppState, user_id: i64) -> ApiResult<()> {
    if state.storage.is_disabled(user_id)? {
        return Err(AppError::forbidden(
            "this account is disabled by the server admin",
        ));
    }
    Ok(())
}

fn start_session(state: &AppState, user_id: i64, device_id: &str) -> ApiResult<String> {
    let token = new_token();
    let id = b64_encode(&crate::crypto::random_bytes::<12>());
    state.storage.create_session(
        &id,
        &sha256_b64(token.as_bytes()),
        user_id,
        device_id,
        now_ms(),
    )?;
    Ok(token)
}

// --- handlers ------------------------------------------------------------------

/// `POST /api/v0/auth/prelogin`: salt and parameters for deriving the key from the password.
pub async fn prelogin(
    State(state): State<AppState>,
    ApiJson(req): ApiJson<PreloginRequest>,
) -> ApiResult<Json<PreloginResponse>> {
    let name = req.username.trim().to_ascii_lowercase();
    if let Some(name) = normalize_username(&name)
        && let Some(user) = state.storage.user_by_name(&name)?
    {
        return Ok(Json(PreloginResponse {
            salt: user.salt,
            kdf: user.kdf,
        }));
    }
    // Unknown name: a deterministic fake salt, so the answer does not reveal whether the person is
    // registered.
    let fake = hmac_prefix::<16>(
        state.identity.secret(),
        format!("prelogin:{name}").as_bytes(),
    );
    Ok(Json(PreloginResponse {
        salt: b64_encode(&fake),
        kdf: KdfParams::default(),
    }))
}

/// `POST /api/v0/auth/register`.
pub async fn register(
    State(state): State<AppState>,
    ip: Option<Extension<ClientIp>>,
    ApiJson(req): ApiJson<RegisterRequest>,
) -> ApiResult<Json<AuthResponse>> {
    let ip = ip.map(|Extension(ip)| ip);
    // Before everything else: invite codes must not be guessed either.
    if let Some(ip) = ip {
        state
            .limits
            .hit(&format!("register:{ip}"), ratelimit::REGISTER)
            .map_err(AppError::RateLimited)?;
    }
    // Restoring from a mirror (spec 09 §9.3) needs no invite.
    let inviter = match req.invite.as_deref().map(str::trim) {
        Some(code) if !code.is_empty() => state.storage.invite_owner(code)?,
        _ => None,
    };
    let by_admin = match &inviter {
        Some(i) => super::admin::is_admin(&state, &i.username)?,
        None => false,
    };
    let invited = inviter.as_ref().map(|i| {
        let right = state
            .policy
            .invite_right(&state.config, by_admin, i.can_invite);
        (right, i.one_time)
    });
    let first = !state.storage.has_users()?;
    let restored = match &req.restore {
        Some(proof) => Some(super::mirror::check_restore(&state, ip, proof).await?),
        None => {
            state
                .policy
                .can_register(&state.config, req.invite.as_deref(), invited, first)?;
            None
        }
    };
    let name = username(&req.username)?;
    salt(&req.salt)?;
    kdf(&req.kdf)?;
    let secret = auth_secret(&req.auth_secret)?;
    key_backup(&req.key_backup)?;
    device(&req.device)?;

    let address = state.address_of(&name);
    // The name of a deleted account is not given to anyone else.
    if state.storage.is_deleted(&address)? {
        return Err(AppError::conflict("the username is taken"));
    }
    req.profile
        .verify()
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    if req.profile.user != address {
        return Err(AppError::bad_request(format!(
            "profile.user must be {address}"
        )));
    }
    if !req
        .profile
        .devices
        .iter()
        .any(|d| d.device_id == req.device.device_id)
    {
        return Err(AppError::bad_request(
            "the device being registered is not in the profile",
        ));
    }
    if let Some(mirror) = &restored
        && mirror.identity_key != req.profile.identity_key
    {
        return Err(AppError::forbidden(
            "when restoring, the identity key must stay the same",
        ));
    }

    let one_time_invite = match &inviter {
        Some(i) if i.one_time && restored.is_none() => req.invite.as_deref().map(str::trim),
        _ => None,
    };
    let auth_hash = state.passwords.hash(secret).await?;
    let now = now_ms();
    let created = state.storage.create_user(&NewUser {
        username: &name,
        salt: &req.salt,
        kdf: &req.kdf,
        auth_hash: &auth_hash,
        profile: &req.profile,
        key_backup: &req.key_backup,
        device_id: &req.device.device_id,
        device_name: req.device.name.trim(),
        now,
        // Guests of an administrator may invite, their own guests may not.
        can_invite: first || by_admin,
        one_time_invite,
    })?;
    let user_id = match created {
        Created::User(id) => id,
        Created::NameTaken => return Err(AppError::conflict("the username is taken")),
        Created::InviteUsed => return Err(AppError::forbidden("the invite is already used")),
    };
    let token = start_session(&state, user_id, &req.device.device_id)?;
    if let Some(mirror) = restored {
        state.storage.delete_mirror(&mirror.user)?;
        tracing::info!(user = %address, from = %mirror.user, "account restored from a mirror");
    }
    // A personal invite makes the new user and the inviter contacts at once.
    if let Some(inviter) = inviter {
        let theirs = state.address_of(&inviter.username);
        super::contacts::befriend(&state, (user_id, &address), (inviter.user_id, &theirs))?;
    }
    // A backup server right away, not in an hour.
    let peers = state.clone();
    tokio::spawn(async move { super::assign_backups(&peers).await });
    tracing::info!(user = %address, "user registered");
    Ok(Json(AuthResponse {
        token,
        user: address,
    }))
}

/// `POST /api/v0/auth/login`.
pub async fn login(
    State(state): State<AppState>,
    ip: Option<Extension<ClientIp>>,
    ApiJson(req): ApiJson<LoginRequest>,
) -> ApiResult<Json<LoginResponse>> {
    let ip = ip.map(|Extension(ip)| ip);
    let name = username(&req.username)?;
    guess_rate(&state, ip, "login", &name)?;
    let secret = auth_secret(&req.auth_secret)?;
    device(&req.device)?;

    let user = state.storage.user_by_name(&name)?;
    // Argon2 runs for an unknown name too, so the response time does not reveal it.
    let stored = user
        .as_ref()
        .map(|u| u.auth_hash.clone())
        .unwrap_or_else(|| DUMMY_HASH.to_owned());
    let ok = state.passwords.verify(secret, stored).await?;
    let user = user
        .filter(|_| ok)
        .ok_or_else(|| AppError::unauthorized("wrong username or password"))?;
    super::migration::check_not_moved(&state, &state.address_of(&user.username))?;
    not_disabled(&state, user.id)?;

    state.storage.upsert_device(
        user.id,
        &req.device.device_id,
        req.device.name.trim(),
        now_ms(),
    )?;
    let token = start_session(&state, user.id, &req.device.device_id)?;
    Ok(Json(LoginResponse {
        token,
        user: state.address_of(&user.username),
        key_backup: user.key_backup,
        profile: user.profile,
    }))
}

/// Hash of a random secret, to even out the time for an unknown name.
pub(super) const DUMMY_HASH: &str =
    "argon2id$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// `POST /api/v0/auth/logout`: ends the current session.
pub async fn logout(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<StatusCode> {
    state.storage.delete_session(me.user_id, &me.session_id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v0/auth/sessions`.
pub async fn sessions(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<SessionsResponse>> {
    let sessions = state
        .storage
        .sessions_of(me.user_id)?
        .into_iter()
        .map(|s| SessionInfo {
            current: s.id == me.session_id,
            id: s.id,
            device_id: s.device_id,
            device_name: s.device_name,
            created_at: s.created_at,
            last_seen_at: s.last_seen_at,
        })
        .collect();
    Ok(Json(SessionsResponse { sessions }))
}

/// `DELETE /api/v0/auth/sessions/{id}`: signs out another device.
pub async fn delete_session(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if state.storage.delete_session(me.user_id, &id)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::not_found("no such session"))
    }
}

/// `PUT /api/v0/account/password`: a new password and a re-encrypted key copy. Other sessions end.
pub async fn change_password(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<ChangePasswordRequest>,
) -> ApiResult<StatusCode> {
    confirm_rate(&state, &me)?;
    let old = auth_secret(&req.auth_secret)?;
    salt(&req.new_salt)?;
    kdf(&req.new_kdf)?;
    let new = auth_secret(&req.new_auth_secret)?;
    key_backup(&req.key_backup)?;

    let user = state
        .storage
        .user_by_id(me.user_id)?
        .ok_or_else(|| AppError::unauthorized("no such user"))?;
    if !state.passwords.verify(old, user.auth_hash).await? {
        return Err(AppError::forbidden("wrong current password"));
    }
    let hash = state.passwords.hash(new).await?;
    state.storage.set_password(
        me.user_id,
        &req.new_salt,
        &req.new_kdf,
        &hash,
        &req.key_backup,
    )?;
    state
        .storage
        .delete_other_sessions(me.user_id, &me.session_id)?;
    state.storage.mark_mirror_dirty(me.user_id)?;
    Ok(StatusCode::NO_CONTENT)
}

// --- recovery phrase (spec 09 §9.1) --------------------------------------------

/// `PUT /api/v0/account/recovery`: enable, replace or disable the phrase.
pub async fn set_recovery(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<SetRecoveryRequest>,
) -> ApiResult<StatusCode> {
    confirm_rate(&state, &me)?;
    let current = auth_secret(&req.auth_secret)?;
    let user = state
        .storage
        .user_by_id(me.user_id)?
        .ok_or_else(|| AppError::unauthorized("no such user"))?;
    if !state.passwords.verify(current, user.auth_hash).await? {
        return Err(AppError::forbidden("wrong current password"));
    }
    match req.recovery {
        Some(r) => {
            let secret = auth_secret(&r.recovery_auth)?;
            key_backup(&r.recovery_backup)?;
            let hash = state.passwords.hash(secret).await?;
            state
                .storage
                .set_recovery(me.user_id, Some((&hash, &r.recovery_backup)))?;
        }
        None => state.storage.set_recovery(me.user_id, None)?,
    }
    state.storage.mark_mirror_dirty(me.user_id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// User by name and phrase secret. The response time does not reveal whether the name and the
/// phrase exist.
async fn recovery_user(
    state: &AppState,
    ip: Option<ClientIp>,
    username_input: &str,
    recovery_auth: &str,
) -> ApiResult<(crate::storage::UserRow, KeyBackup)> {
    let name = username(username_input)?;
    guess_rate(state, ip, "login", &name)?;
    let secret = auth_secret(recovery_auth)?;
    let user = state.storage.user_by_name(&name)?;
    let recovery = match &user {
        Some(u) => state.storage.recovery(u.id)?,
        None => None,
    };
    let stored = recovery
        .as_ref()
        .map(|(h, _)| h.clone())
        .unwrap_or_else(|| DUMMY_HASH.to_owned());
    let ok = state.passwords.verify(secret, stored).await?;
    match (user, recovery) {
        (Some(u), Some((_, backup))) if ok => Ok((u, backup)),
        _ => Err(AppError::unauthorized("wrong username or phrase")),
    }
}

/// `POST /api/v0/auth/recover/begin`: key copy under the phrase key.
pub async fn recover_begin(
    State(state): State<AppState>,
    ip: Option<Extension<ClientIp>>,
    ApiJson(req): ApiJson<RecoverBeginRequest>,
) -> ApiResult<Json<RecoverBeginResponse>> {
    let ip = ip.map(|Extension(ip)| ip);
    let (_, recovery_backup) = recovery_user(&state, ip, &req.username, &req.recovery_auth).await?;
    Ok(Json(RecoverBeginResponse { recovery_backup }))
}

/// `POST /api/v0/auth/recover`: a new password by the phrase; previous sessions end.
pub async fn recover(
    State(state): State<AppState>,
    ip: Option<Extension<ClientIp>>,
    ApiJson(req): ApiJson<RecoverRequest>,
) -> ApiResult<Json<LoginResponse>> {
    let ip = ip.map(|Extension(ip)| ip);
    salt(&req.new_salt)?;
    kdf(&req.new_kdf)?;
    let new = auth_secret(&req.new_auth_secret)?;
    key_backup(&req.key_backup)?;
    device(&req.device)?;
    let (user, _) = recovery_user(&state, ip, &req.username, &req.recovery_auth).await?;

    let hash = state.passwords.hash(new).await?;
    state
        .storage
        .set_password(user.id, &req.new_salt, &req.new_kdf, &hash, &req.key_backup)?;
    state.storage.delete_other_sessions(user.id, "")?;
    state.storage.mark_mirror_dirty(user.id)?;
    state.storage.upsert_device(
        user.id,
        &req.device.device_id,
        req.device.name.trim(),
        now_ms(),
    )?;
    let token = start_session(&state, user.id, &req.device.device_id)?;
    let address = state.address_of(&user.username);
    tracing::info!(user = %address, "password reset with the recovery phrase");
    Ok(Json(LoginResponse {
        token,
        user: address,
        key_backup: req.key_backup,
        profile: user.profile,
    }))
}

/// For uniformity with other handlers: the signed-in user as an `Actor`.
pub fn actor(me: &UserCtx) -> Actor {
    Actor::User(me.clone())
}

//! The admin panel (spec 03 §3.12): load, settings, users and known servers.
//! Everything here is for the server admins only.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use koksha_deploy::params::{PARAMS, ParamKind};
use koksha_proto::account::ServerStats;
use koksha_proto::admin::{
    AddServerRequest, KnownServer, KnownServers, ServerSetting, ServerSettings, ServerUser,
    ServerUsers, SetServerSettings, SetServerUser, SettingKind,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use super::extract::{ApiJson, CurrentUser};
use super::{ApiResult, AppError};
use crate::AppState;
use crate::policy::UserCtx;
use crate::storage::{Storage, StorageError};

/// When the server started; set by [`router`](super::router).
static STARTED: OnceLock<Instant> = OnceLock::new();

pub(super) fn mark_started() {
    STARTED.get_or_init(Instant::now);
}

/// CPU load is measured between two requests, so the state outlives one of them.
static SYSTEM: Mutex<Option<System>> = Mutex::new(None);

/// Whether this user is an admin: listed in `KOKSHA_ADMINS`, appointed from the app,
/// or, when there is nobody like that, the first one registered.
pub(super) fn is_admin(state: &AppState, username: &str) -> ApiResult<bool> {
    Ok(admins(state)?.iter().any(|a| a == username))
}

fn admins(state: &AppState) -> ApiResult<Vec<String>> {
    let mut all = state.config.admins.clone();
    all.extend(state.storage.admin_names()?);
    if all.is_empty() {
        all.extend(state.storage.first_username()?);
    }
    Ok(all)
}

pub(super) fn need_admin(state: &AppState, me: &UserCtx) -> ApiResult<()> {
    if !is_admin(state, &me.username)? {
        return Err(AppError::forbidden("only the server admin can do this"));
    }
    Ok(())
}

struct Machine {
    cpu: f32,
    mem_used: u64,
    mem_total: u64,
    mem_app: u64,
    disk_free: u64,
    disk_total: u64,
}

fn machine(data_dir: &std::path::Path) -> Machine {
    let mut guard = SYSTEM.lock().unwrap_or_else(|e| e.into_inner());
    let sys = guard.get_or_insert_with(System::new);
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    let pid = Pid::from_u32(std::process::id());
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::nothing().with_memory(),
    );
    let disk = crate::files::disk_space(data_dir).ok();
    Machine {
        cpu: sys.global_cpu_usage(),
        mem_used: sys.used_memory(),
        mem_total: sys.total_memory(),
        mem_app: sys.process(pid).map_or(0, |p| p.memory()),
        disk_free: disk.map_or(0, |d| d.free),
        disk_total: disk.map_or(0, |d| d.total),
    }
}

pub async fn stats(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<ServerStats>> {
    need_admin(&state, &me)?;
    let data = state.config.data_dir.clone();
    let m = tokio::task::spawn_blocking(move || machine(&data)).await?;
    let (users, messages, uploads) = state.storage.totals()?;
    Ok(Json(ServerStats {
        uptime: STARTED.get().map_or(0, |t| t.elapsed().as_secs()),
        cpu: m.cpu,
        mem_used: m.mem_used,
        mem_total: m.mem_total,
        mem_app: m.mem_app,
        disk_free: m.disk_free,
        disk_total: m.disk_total,
        uploads,
        online: state.online.count(),
        in_calls: state.calls.people(),
        users,
        messages,
    }))
}

// --- settings -------------------------------------------------------------------

/// Where the choice made in the panel is kept (JSON `{env: value}`).
const SETTINGS_KEY: &str = "admin.settings";
/// Lets the answer leave before the server restarts.
const RESTART_DELAY: Duration = Duration::from_millis(300);

/// Settings changed from the app; they lie over the environment.
pub fn saved_settings(storage: &Storage) -> Result<BTreeMap<String, String>, StorageError> {
    Ok(storage
        .kv_get(SETTINGS_KEY)?
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default())
}

/// `GET /api/v0/admin/settings`.
pub async fn settings(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<ServerSettings>> {
    need_admin(&state, &me)?;
    let settings = PARAMS
        .iter()
        .filter(|p| p.panel)
        .map(|p| {
            let value = state.config.value(*p);
            let (kind, choices) = match p.kind {
                ParamKind::Text => (SettingKind::Text, &[][..]),
                ParamKind::Number => (SettingKind::Number, &[][..]),
                ParamKind::Switch => (SettingKind::Switch, &[][..]),
                ParamKind::Choice(c) => (SettingKind::Choice, c),
                ParamKind::Secret => (SettingKind::Secret, &[][..]),
                ParamKind::List => (SettingKind::List, &[][..]),
            };
            ServerSetting {
                key: p.env.to_owned(),
                help: p.help.to_owned(),
                kind,
                set: !value.trim().is_empty(),
                value: match kind {
                    SettingKind::Secret => String::new(),
                    _ => value.to_owned(),
                },
                choices: choices.iter().map(|c| (*c).to_owned()).collect(),
            }
        })
        .collect();
    Ok(Json(ServerSettings { settings }))
}

/// `PUT /api/v0/admin/settings`: checks the values, saves them and restarts the server.
pub async fn set_settings(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<SetServerSettings>,
) -> ApiResult<StatusCode> {
    need_admin(&state, &me)?;
    let mut saved = saved_settings(&state.storage)?;
    for (key, value) in req.values {
        if !PARAMS.iter().any(|p| p.panel && p.env == key) {
            return Err(AppError::bad_request(format!("{key}: no such setting")));
        }
        match value {
            Some(v) if v.contains(['\n', '\r', '\0']) => {
                return Err(AppError::bad_request(format!("{key}: one line expected")));
            }
            Some(v) => saved.insert(key, v.trim().to_owned()),
            None => saved.remove(&key),
        };
    }
    state
        .config
        .with_overrides(&saved)
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    state
        .storage
        .kv_set(SETTINGS_KEY, &serde_json::json!(saved).to_string())?;
    tracing::info!(by = %me.username, "settings changed, restarting");
    let restart = state.restart.clone();
    tokio::spawn(async move {
        tokio::time::sleep(RESTART_DELAY).await;
        restart.notify_one();
    });
    Ok(StatusCode::NO_CONTENT)
}

// --- users ----------------------------------------------------------------------

/// `GET /api/v0/admin/users`.
pub async fn users(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<ServerUsers>> {
    need_admin(&state, &me)?;
    let admins = admins(&state)?;
    let users = state
        .storage
        .users_overview()?
        .into_iter()
        .map(|u| ServerUser {
            admin: admins.contains(&u.username),
            username: u.username,
            display_name: u.display_name,
            created_at: u.created_at,
            last_seen: u.last_seen,
            files: u.files,
            disabled: u.disabled,
            can_invite: u.can_invite,
        })
        .collect();
    Ok(Json(ServerUsers { users }))
}

/// `PUT /api/v0/admin/users/{username}`: appoint or dismiss an admin, close or open
/// sign-in, allow or forbid one-time invites. Nobody can do it to themselves, so a server never loses its last admin.
pub async fn set_user(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(username): Path<String>,
    ApiJson(req): ApiJson<SetServerUser>,
) -> ApiResult<StatusCode> {
    need_admin(&state, &me)?;
    let user = state
        .storage
        .user_by_name(&username.to_ascii_lowercase())?
        .ok_or_else(|| AppError::not_found("no such user"))?;
    if user.id == me.user_id {
        return Err(AppError::bad_request("you cannot change your own rights"));
    }
    if let Some(admin) = req.admin {
        if !admin && state.config.admins.contains(&user.username) {
            return Err(AppError::conflict(
                "this admin is set in KOKSHA_ADMINS on the server",
            ));
        }
        // Whoever was an admin only for being the first one stays an admin.
        state.storage.set_admin(me.user_id, true)?;
        state.storage.set_admin(user.id, admin)?;
    }
    if let Some(disabled) = req.disabled {
        if disabled && is_admin(&state, &user.username)? {
            return Err(AppError::conflict("dismiss the admin first"));
        }
        state.storage.set_disabled(user.id, disabled)?;
    }
    if let Some(on) = req.can_invite {
        state.storage.set_user_can_invite(user.id, on)?;
    }
    tracing::info!(by = %me.username, user = %user.username, ?req, "user changed by admin");
    Ok(StatusCode::NO_CONTENT)
}

// --- known servers --------------------------------------------------------------

/// `GET /api/v0/admin/servers`.
pub async fn servers(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<KnownServers>> {
    need_admin(&state, &me)?;
    let (mirrors_here, _, backed_up) = state.storage.mirror_totals()?;
    let mut servers: Vec<_> = state
        .storage
        .fed_peers(0, 500)?
        .into_iter()
        .map(|s| {
            let offers = state.peers.offers(&s.domain);
            KnownServer {
                registration: s
                    .registration
                    .and_then(|r| serde_json::from_value(serde_json::Value::String(r)).ok()),
                last_ok_at: s.last_ok_at,
                down_since: s.first_fail_at,
                mirrors: offers.mirrors,
                telegram: offers.telegram,
                trusted: state.policy.trusts(&state.config, &s.domain),
                domain: s.domain,
            }
        })
        .collect();
    // A trusted one that has never answered: the owner should see it, a typo included.
    for d in &state.config.federation.trusted {
        if *d != state.config.domain && !servers.iter().any(|s| s.domain == *d) {
            servers.push(KnownServer {
                domain: d.clone(),
                registration: None,
                last_ok_at: None,
                down_since: None,
                mirrors: false,
                telegram: false,
                trusted: state.policy.trusts(&state.config, d),
            });
        }
    }
    Ok(Json(KnownServers {
        servers,
        mirrors_here,
        backed_up,
    }))
}

/// `POST /api/v0/admin/servers`: get to know a server by its domain. From then on it is
/// greeted every hour, and its acquaintances become ours.
pub async fn add_server(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<AddServerRequest>,
) -> ApiResult<StatusCode> {
    need_admin(&state, &me)?;
    let domain = req.domain.trim().to_ascii_lowercase();
    if domain.is_empty() || domain.contains(['@', '/', ' ']) || domain == state.config.domain {
        return Err(AppError::bad_request("domain: another server expected"));
    }
    super::peers::greet(&state, &domain)
        .await
        .map_err(|e| AppError::Api(e.into_api()))?;
    let later = state.clone();
    tokio::spawn(async move { super::assign_backups(&later).await });
    Ok(StatusCode::NO_CONTENT)
}

//! User profiles by address and search (spec 03 §3.2).

use axum::Json;
use axum::extract::{Path, Query, State};
use koksha_proto::contacts::UserSearchResponse;
use koksha_proto::user::{SignedProfile, normalize_username};
use serde::Deserialize;

use super::auth::actor;
use super::extract::CurrentUser;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::storage::UserRow;

/// A user of this server by address (`not_found` for an address of another server). Returns the
/// user and their canonical address.
pub fn local_user(state: &AppState, address: &str) -> ApiResult<(UserRow, String)> {
    let name = state
        .local_name(address.trim())
        .ok_or_else(|| AppError::not_found("a user of another server or an invalid address"))?;
    let user = normalize_username(name)
        .map(|n| state.storage.user_by_name(&n))
        .transpose()?
        .flatten()
        .ok_or_else(|| AppError::not_found("no such user"))?;
    let address = state.address_of(&user.username);
    super::migration::check_not_moved(state, &address)?;
    Ok((user, address))
}

/// `GET /api/v0/users/{address}`.
pub async fn profile(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(address): Path<String>,
) -> ApiResult<Json<SignedProfile>> {
    state.policy.can_view_profile(&actor(&me))?;
    super::migration::check_not_moved(&state, &address.trim().to_ascii_lowercase())?;
    if state.local_name(address.trim()).is_none() {
        return Ok(Json(state.federation.remote_profile(&address).await?));
    }
    let (user, _) = local_user(&state, &address)?;
    Ok(Json(user.profile))
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
}

/// How many search results to return.
const SEARCH_LIMIT: u32 = 20;

/// `GET /api/v0/users/search?q=`: an exact address is always found, by name only those who allowed
/// it (`prefs.discoverable`). People who blocked you are not found.
pub async fn search(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<UserSearchResponse>> {
    state.policy.can_view_profile(&actor(&me))?;
    let q = query.q.trim();
    if q.is_empty() || q.chars().count() > 64 {
        return Err(AppError::bad_request("q: 1 to 64 characters"));
    }
    // An exact address on another server: its profile over federation.
    if q.contains('@') && state.local_name(q).is_none() {
        let users = match state.federation.remote_profile(q).await {
            Ok(p) => vec![p],
            Err(_) => Vec::new(),
        };
        return Ok(Json(UserSearchResponse { users }));
    }
    let found = if q.contains('@') {
        match local_user(&state, q) {
            Ok((user, _)) => vec![user],
            Err(_) => Vec::new(),
        }
    } else {
        state.storage.search_users(q, SEARCH_LIMIT)?
    };
    let mut users = Vec::with_capacity(found.len());
    for u in found {
        if !state.storage.is_blocked(u.id, &me.address)? {
            users.push(u.profile);
        }
    }
    // By name, known servers are searched too.
    if !q.contains('@') && state.config.federation.enabled {
        // A relay also searches its PC servers: they may not be known yet (spec 10 §10.6).
        let tunneled: Vec<String> = match &state.config.relay {
            Some(relay) => state
                .tunnels
                .labels()
                .into_iter()
                .map(|label| format!("{label}.{}", relay.domain))
                .collect(),
            None => Vec::new(),
        };
        users.extend(
            state
                .federation
                .remote_search(q, &me.address, tunneled)
                .await,
        );
        users.truncate(SEARCH_LIMIT as usize * 2);
    }
    Ok(Json(UserSearchResponse { users }))
}

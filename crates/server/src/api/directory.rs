//! Signed list of servers for registration (spec 02 §2.4).
//!
//! The publisher (`KOKSHA_DIRECTORY=on`) checks known servers with open registration (and itself)
//! hourly, signs the list with its key and serves it at `GET /federation/v0/directory`.

use std::sync::{Arc, RwLock};

use axum::Json;
use axum::extract::State;
use futures_util::StreamExt;
use koksha_proto::directory::{Directory, DirectoryEntry};
use koksha_proto::discovery::RegistrationMode;
use koksha_proto::{ApiError, ErrorCode};

use super::ApiResult;
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::remote::PEER_FRESH_MS;

/// How many servers to check at once.
const CHECK_PARALLEL: usize = 8;

/// The last signed list (at the publisher).
#[derive(Clone, Default)]
pub struct DirectoryCache(Arc<RwLock<Option<Directory>>>);

impl DirectoryCache {
    pub fn get(&self) -> Option<Directory> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, d: Directory) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Some(d);
    }
}

/// `GET /federation/v0/directory`.
pub async fn directory(State(state): State<AppState>) -> ApiResult<Json<Directory>> {
    state.directory.get().map(Json).ok_or_else(|| {
        ApiError::new(
            ErrorCode::NotFound,
            "this server does not publish a server list",
        )
        .into()
    })
}

/// Check servers and sign a new list (scheduled task).
pub async fn rebuild(state: &AppState) {
    if !state.config.directory || !state.config.federation.enabled {
        return;
    }
    let now = now_ms();
    let mut servers = Vec::new();
    if state.config.registration == RegistrationMode::Open {
        servers.push(DirectoryEntry {
            domain: state.config.domain.clone(),
            server_key: state.identity.public_key_string(),
            registration: RegistrationMode::Open,
            checked_at: now,
        });
    }
    let candidates: Vec<String> = match state.storage.fed_peers(now - PEER_FRESH_MS, 1000) {
        Ok(rows) => rows
            .into_iter()
            .filter(|r| r.registration.as_deref() == Some("open"))
            .filter(|r| state.policy.can_federate(&state.config, &r.domain).is_ok())
            .map(|r| r.domain)
            .collect(),
        Err(e) => {
            tracing::error!("server list: {e}");
            return;
        }
    };
    let checked: Vec<Option<DirectoryEntry>> = futures_util::stream::iter(candidates)
        .map(|domain| async move { check(state, domain).await })
        .buffer_unordered(CHECK_PARALLEL)
        .collect()
        .await;
    servers.extend(checked.into_iter().flatten());
    servers.sort_by(|a, b| a.domain.cmp(&b.domain));
    match Directory::signed(
        &state.config.domain,
        now,
        servers,
        state.identity.signing_key(),
    ) {
        Ok(d) => {
            tracing::info!(servers = d.servers.len(), "server list signed");
            state.directory.set(d);
        }
        Err(e) => tracing::error!("server list: {e}"),
    }
}

/// The server is alive and registration is open: an entry with its current key.
async fn check(state: &AppState, domain: String) -> Option<DirectoryEntry> {
    let server = state.federation.server(&domain).await.ok()?;
    if server.registration != "open" {
        return None;
    }
    let now = now_ms();
    let key = server
        .keys
        .keys
        .iter()
        .find(|k| k.valid_until.is_none())?
        .key
        .clone();
    Some(DirectoryEntry {
        domain,
        server_key: key,
        registration: RegistrationMode::Open,
        checked_at: now,
    })
}

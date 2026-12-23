//! Users of other servers: profiles, search, device keys (spec 04 §4.3).
//!
//! Client API handlers call these functions when an address is foreign. Everything received is
//! checked: a profile by the identity key's signature, device keys by belonging to users of that
//! very server.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::http::Method;
use koksha_proto::contacts::UserSearchResponse;
use koksha_proto::federation::{FedKeysClaimRequest, PREFIX};
use koksha_proto::keys::{
    DeviceKeys, KeysClaimResponse, KeysQueryRequest, KeysQueryResponse, OneTimeKey,
};
use koksha_proto::user::{SignedProfile, split_address};
use koksha_proto::{ApiError, ErrorCode};

use super::{FedError, Federation, pct};
use crate::clock::now_ms;

/// How long to wait for one server when searching by name.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(3);
/// How many known servers to search.
const SEARCH_SERVERS: u32 = 10;
/// Known means a successful exchange within the last 30 days.
pub const PEER_FRESH_MS: i64 = 30 * 24 * 3600 * 1000;

/// Domain of an address in lowercase.
pub fn domain_of(address: &str) -> Option<String> {
    split_address(address).map(|(_, d)| d.to_ascii_lowercase())
}

/// The profile belongs to user `address` of server `domain` and is signed.
fn check_profile(p: &SignedProfile, domain: &str) -> bool {
    domain_of(&p.user).as_deref() == Some(domain) && p.verify().is_ok()
}

impl Federation {
    /// Profile of another server's user. If the server is unavailable, the last known one.
    pub async fn remote_profile(&self, address: &str) -> Result<SignedProfile, ApiError> {
        let address = address.trim().to_ascii_lowercase();
        let domain = domain_of(&address)
            .ok_or_else(|| ApiError::new(ErrorCode::BadRequest, "invalid address"))?;
        let cached = self.storage().remote_user(&address).ok().flatten();
        let fetched: Result<SignedProfile, FedError> = self
            .call::<(), _>(
                &domain,
                Method::GET,
                &format!("{PREFIX}/users/{}/profile", pct(&address)),
                None,
            )
            .await;
        let profile = match fetched {
            Ok(p) if p.user == address && check_profile(&p, &domain) => p,
            Ok(_) => {
                tracing::warn!(%address, "a server sent a foreign or unsigned profile");
                return cached.ok_or_else(|| {
                    ApiError::new(
                        ErrorCode::Unavailable,
                        "the other server sent an invalid profile",
                    )
                });
            }
            Err(FedError::Unavailable(e)) if cached.is_some() => {
                tracing::debug!(%address, "profile from the cache: {e}");
                return cached.ok_or_else(|| ApiError::new(ErrorCode::Internal, "cache"));
            }
            Err(e) => return Err(e.into_api()),
        };
        if let Some(old) = &cached {
            if old.identity_key == profile.identity_key && old.updated_at > profile.updated_at {
                // An old answer (a rollback) does not replace a newer signed profile.
                return Ok(old.clone());
            }
            if old.identity_key != profile.identity_key {
                tracing::warn!(%address, "the identity key of another server's user has changed");
            }
        }
        if let Err(e) = self.storage().remote_user_put(&profile, now_ms()) {
            tracing::error!("profile cache: {e}");
        }
        Ok(profile)
    }

    /// Search by name on known servers (at most [`SEARCH_SERVERS`], up to 3 s each). `extra` are
    /// servers to search besides the known ones (a relay's PC servers).
    pub async fn remote_search(
        &self,
        q: &str,
        requester: &str,
        extra: Vec<String>,
    ) -> Vec<SignedProfile> {
        let mut domains: Vec<String> = self
            .storage()
            .fed_peers(now_ms() - PEER_FRESH_MS, SEARCH_SERVERS)
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.domain)
            .collect();
        // A server on a PC also searches its relay: its neighbours are there (spec 10 §10.6).
        if let Some(relay) = self.relay_domain()
            && !domains.contains(&relay)
        {
            domains.push(relay);
        }
        for d in extra {
            if !domains.contains(&d) {
                domains.push(d);
            }
        }
        let path = format!(
            "{PREFIX}/users/search?q={}&requester={}",
            pct(q),
            pct(requester)
        );
        let asks = domains
            .into_iter()
            .filter(|d| self.allowed(d).is_ok())
            .map(|domain| {
                let path = path.clone();
                async move {
                    let call =
                        self.call::<(), UserSearchResponse>(&domain, Method::GET, &path, None);
                    match tokio::time::timeout(SEARCH_TIMEOUT, call).await {
                        Ok(Ok(r)) => r
                            .users
                            .into_iter()
                            .filter(|u| check_profile(u, &domain))
                            .collect(),
                        _ => Vec::new(),
                    }
                }
            });
        futures_util::future::join_all(asks)
            .await
            .into_iter()
            .flatten()
            .collect()
    }

    /// Domain of the relay this server works through (from `KOKSHA_RELAY_VIA`).
    pub fn relay_domain(&self) -> Option<String> {
        let via = self.config().relay_via.as_deref()?;
        let rest = via.split_once("://").map_or(via, |(_, r)| r);
        let host = rest.split(['/', ':']).next()?.to_ascii_lowercase();
        (!host.is_empty()).then_some(host)
    }

    /// Device keys of other servers' users (one request per server).
    pub async fn remote_keys_query(&self, users: &[String]) -> BTreeMap<String, Vec<DeviceKeys>> {
        let mut out = BTreeMap::new();
        for (domain, users) in group_by_domain(users.iter().cloned()) {
            let req = KeysQueryRequest { users };
            match self
                .call::<_, KeysQueryResponse>(
                    &domain,
                    Method::POST,
                    &format!("{PREFIX}/keys/query"),
                    Some(&req),
                )
                .await
            {
                Ok(r) => {
                    for (address, keys) in r.devices {
                        if domain_of(&address).as_deref() == Some(domain.as_str())
                            && req.users.contains(&address)
                        {
                            let keys: Vec<_> =
                                keys.into_iter().filter(|k| k.user == address).collect();
                            out.insert(address, keys);
                        }
                    }
                }
                Err(e) => tracing::info!(%domain, "device keys: {e}"),
            }
        }
        out
    }

    /// One-time keys of devices of other servers' users.
    pub async fn remote_keys_claim(
        &self,
        requester: &str,
        devices: BTreeMap<String, Vec<String>>,
    ) -> BTreeMap<String, BTreeMap<String, OneTimeKey>> {
        let mut by_domain: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
        for (address, ids) in devices {
            if let Some(d) = domain_of(&address) {
                by_domain
                    .entry(d)
                    .or_default()
                    .insert(address.to_ascii_lowercase(), ids);
            }
        }
        let mut out = BTreeMap::new();
        for (domain, devices) in by_domain {
            let req = FedKeysClaimRequest {
                requester: requester.to_owned(),
                devices,
            };
            match self
                .call::<_, KeysClaimResponse>(
                    &domain,
                    Method::POST,
                    &format!("{PREFIX}/keys/claim"),
                    Some(&req),
                )
                .await
            {
                Ok(r) => {
                    for (address, keys) in r.keys {
                        if req.devices.contains_key(&address) {
                            out.insert(address, keys);
                        }
                    }
                }
                Err(e) => tracing::info!(%domain, "one-time keys: {e}"),
            }
        }
        out
    }
}

/// Addresses grouped by domain (lowercase); invalid addresses are skipped.
pub fn group_by_domain(addresses: impl Iterator<Item = String>) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for a in addresses {
        let a = a.trim().to_ascii_lowercase();
        if let Some(d) = domain_of(&a) {
            out.entry(d).or_default().push(a);
        }
    }
    out
}

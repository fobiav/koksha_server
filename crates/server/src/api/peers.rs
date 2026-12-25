//! Getting to know other servers and choosing backup servers (spec 04 §4.6, 09 §9.3.1).
//!
//! Once an hour the server greets every server it knows, learns about new ones from
//! them, remembers what each of them offers and gives a backup server to every user
//! who has none.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::Method;
use futures_util::StreamExt;
use koksha_proto::discovery::Offers;
use koksha_proto::federation::{PREFIX, PeersResponse};

use super::extract::Signed;
use super::{ApiResult, federation, mirror};
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::FedError;
use crate::federation::remote::PEER_FRESH_MS;
use crate::ratelimit;

/// How many known servers to greet per round, and how many at a time.
const GREET_MAX: u32 = 200;
const GREET_PARALLEL: usize = 8;
/// How many servers first heard of from others to greet per round.
const NEW_MAX: usize = 30;
/// A backup server silent for this long is replaced.
const BACKUP_DOWN_MS: i64 = 3 * 24 * 3600 * 1000;
/// How many users get a backup server per round.
const ASSIGN_BATCH: u32 = 500;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

/// Servers that answered the last greeting and what they offer.
#[derive(Clone, Default)]
pub struct Peers(Arc<RwLock<BTreeMap<String, Offers>>>);

impl Peers {
    fn put(&self, domain: &str, offers: Offers) {
        self.0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(domain.to_owned(), offers);
    }

    fn remove(&self, domain: &str) {
        self.0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(domain);
    }

    fn has(&self, domain: &str) -> bool {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(domain)
    }

    pub fn offers(&self, domain: &str) -> Offers {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(domain)
            .copied()
            .unwrap_or_default()
    }

    fn having(&self, wanted: impl Fn(&Offers) -> bool) -> Vec<String> {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, o)| wanted(o))
            .map(|(d, _)| d.clone())
            .collect()
    }

    /// Servers that fetch Telegram sticker sets for others.
    pub fn with_telegram(&self) -> Vec<String> {
        self.having(|o| o.telegram)
    }

    /// Servers that share their catalogue of extensions.
    pub fn with_extensions(&self) -> Vec<String> {
        self.having(|o| o.extensions)
    }
}

/// `GET /federation/v0/hello`: a signed greeting. Both servers now know each other;
/// the answer is the list of servers this one knows and what it does for the other one.
pub async fn hello(state: State<AppState>, req: Signed<()>) -> ApiResult<Json<PeersResponse>> {
    let offers = state.policy.offers(&state.config, Some(&req.origin));
    let Json(known) = federation::peers(state).await?;
    Ok(Json(PeersResponse {
        offers: Some(offers),
        ..known
    }))
}

/// Greets one server. `Ok` — the servers it knows.
pub async fn greet(state: &AppState, domain: &str) -> Result<Vec<String>, FedError> {
    let answer: Result<PeersResponse, FedError> = state
        .federation
        .call(domain, Method::GET, &format!("{PREFIX}/hello"), None::<&()>)
        .await;
    let (known, offers) = match answer {
        Ok(r) => (r.peers.into_iter().map(|p| p.domain).collect(), r.offers),
        // It is alive but too old to know the greeting.
        Err(FedError::Remote(_)) => (Vec::new(), None),
        Err(e) => {
            state.peers.remove(domain);
            if let Err(e) = state.storage.fed_down(domain, now_ms()) {
                tracing::error!("peers: {e}");
            }
            return Err(e);
        }
    };
    let offers = match offers {
        Some(o) => o,
        None => state.federation.offers(domain).await,
    };
    state.peers.put(domain, offers);
    Ok(known)
}

async fn greet_all(state: &AppState, domains: Vec<String>) -> Vec<String> {
    futures_util::stream::iter(domains)
        .map(|d| async move { greet(state, &d).await.unwrap_or_default() })
        .buffer_unordered(GREET_PARALLEL)
        .collect::<Vec<_>>()
        .await
        .concat()
}

/// Servers known by the settings, by backup copies and by earlier contacts.
fn known(state: &AppState) -> Result<BTreeSet<String>, crate::storage::StorageError> {
    let mut all: BTreeSet<String> = state.config.seeds.iter().cloned().collect();
    all.extend(state.config.federation.trusted.iter().cloned());
    all.extend(state.storage.backup_servers()?);
    all.extend(state.federation.relay_domain());
    all.extend(
        state
            .storage
            .fed_peers(now_ms() - PEER_FRESH_MS, GREET_MAX)?
            .into_iter()
            .map(|p| p.domain),
    );
    all.remove(&state.config.domain);
    Ok(all)
}

/// Greets the servers that did not answer last time: one that was being restarted then
/// must not be missed until the next round. At most once in [`ratelimit::GREET_AGAIN`].
pub async fn greet_missing(state: &AppState) {
    if !state.config.federation.enabled
        || state
            .limits
            .hit("greet:missing", ratelimit::GREET_AGAIN)
            .is_err()
    {
        return;
    }
    match known(state) {
        Ok(all) => {
            let missing = all.into_iter().filter(|d| !state.peers.has(d)).collect();
            greet_all(state, missing).await;
        }
        Err(e) => tracing::error!("peers: {e}"),
    }
}

/// Scheduler job: greet everyone, get to know their acquaintances, assign backup servers.
pub async fn refresh(state: &AppState) {
    if !state.config.federation.enabled {
        return;
    }
    let mut seen = match known(state) {
        Ok(k) => k,
        Err(e) => return tracing::error!("peers: {e}"),
    };
    let heard = greet_all(state, seen.iter().cloned().collect()).await;
    seen.insert(state.config.domain.clone());
    let new: Vec<String> = heard
        .into_iter()
        .map(|d| d.to_ascii_lowercase())
        .filter(|d| state.federation.allowed(d).is_ok() && seen.insert(d.clone()))
        .take(NEW_MAX)
        .collect();
    greet_all(state, new).await;
    assign_backups(state).await;
}

// --- choosing a backup server ---------------------------------------------------

/// The part of an address that tells hosting providers apart: /16 for IPv4, /32 for IPv6.
fn network(ip: IpAddr) -> [u8; 4] {
    match ip {
        IpAddr::V4(v) => [v.octets()[0], v.octets()[1], 0, 4],
        IpAddr::V6(v) => {
            let o = v.octets();
            [o[0], o[1], o[2], o[3]]
        }
    }
}

async fn networks(domain: &str) -> BTreeSet<[u8; 4]> {
    let look = tokio::net::lookup_host((domain, 443));
    match tokio::time::timeout(LOOKUP_TIMEOUT, look).await {
        Ok(Ok(found)) => found.map(|a| network(a.ip())).collect(),
        _ => BTreeSet::new(),
    }
}

/// What is known about a server that could keep copies.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    domain: String,
    /// The owner trusts it.
    trusted: bool,
    /// The same hosting as ours, or our own relay: both would go down together.
    near: bool,
    /// For how long it has been answering without failures, ms.
    steady: i64,
}

/// The best candidates: trusted ones if there are any, then far ones, and among them those that have
/// been steady for at least half as long as the steadiest.
fn best(mut all: Vec<Candidate>) -> Vec<String> {
    if all.iter().any(|c| c.trusted) {
        all.retain(|c| c.trusted);
    }
    if all.iter().any(|c| !c.near) {
        all.retain(|c| !c.near);
    }
    let top = all.iter().map(|c| c.steady).max().unwrap_or(0);
    all.into_iter()
        .filter(|c| c.steady >= top / 2)
        .map(|c| c.domain)
        .collect()
}

async fn candidates(state: &AppState) -> Vec<Candidate> {
    let own = networks(&state.config.domain).await;
    let relay = state.federation.relay_domain();
    let now = now_ms();
    let mut out = Vec::new();
    for domain in state.peers.having(|o| o.mirrors) {
        if domain == state.config.domain || state.federation.allowed(&domain).is_err() {
            continue;
        }
        let steady = match state.storage.fed_server(&domain) {
            Ok(Some(s)) if s.first_fail_at.is_none() => {
                now - s.first_ok_at.max(s.last_fail_at).unwrap_or(now)
            }
            _ => continue,
        };
        let near = relay.as_deref() == Some(&domain) || !own.is_disjoint(&networks(&domain).await);
        out.push(Candidate {
            trusted: state.policy.trusts(&state.config, &domain),
            domain,
            near,
            steady,
        });
    }
    out
}

fn pick(from: &[String]) -> Option<&String> {
    let n = u32::from_le_bytes(crate::crypto::random_bytes::<4>()) as usize;
    from.get(n.checked_rem(from.len())?)
}

/// Gives a backup server to everyone who left the choice to us and has none, or whose
/// backup server has been silent for days.
pub async fn assign_backups(state: &AppState) {
    let waiting = match state.storage.without_backup(
        &state.config.domain,
        now_ms() - BACKUP_DOWN_MS,
        ASSIGN_BATCH,
    ) {
        Ok(w) if w.is_empty() => return,
        Ok(w) => w,
        Err(e) => return tracing::error!("backup servers: {e}"),
    };
    let mut pool = candidates(state).await;
    for (user_id, old) in waiting {
        while let Some(server) = pick(&best(pool.clone())).cloned() {
            if old.as_deref() == Some(&server) {
                break;
            }
            match mirror::assign(state, user_id, old.as_deref(), &server).await {
                Ok(()) => {
                    tracing::info!(user_id, %server, "backup server assigned");
                    break;
                }
                Err(e) => {
                    tracing::info!(%server, "backup server refused: {e:?}");
                    pool.retain(|c| c.domain != server);
                }
            }
        }
        if pool.is_empty() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(domain: &str, near: bool, steady: i64) -> Candidate {
        Candidate {
            domain: domain.into(),
            trusted: false,
            near,
            steady,
        }
    }

    #[test]
    fn far_and_steady_servers_win() {
        let all = vec![
            c("near", true, 1000),
            c("old", false, 100),
            c("older", false, 60),
            c("new", false, 10),
        ];
        assert_eq!(best(all), ["old", "older"]);
        assert_eq!(best(vec![c("near", true, 5)]), ["near"]);
        let own = Candidate {
            trusted: true,
            ..c("own", true, 1)
        };
        assert_eq!(best(vec![own, c("stranger", false, 1000)]), ["own"]);
        assert!(pick(&best(Vec::new())).is_none());
    }
}

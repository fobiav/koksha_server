//! Where another server's API lives and what keys it has (spec 02 §2.1, §2.3).
//!
//! `https://<domain>/.well-known/koksha` → API address → `/federation/v0/keys`. Answers are cached
//! in memory for an hour; keys can be refreshed earlier (at most once a minute) when a signature
//! with an unknown key comes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::http::Method;
use koksha_proto::discovery::{Offers, WellKnown};
use koksha_proto::federation::{PREFIX, ServerKeys};
use serde::de::DeserializeOwned;

use super::FedError;
use super::transport::{OutRequest, Transport};
use crate::clock::now_ms;

/// Keys one server may have: the current one and a few retired.
const KEYS_MAX: usize = 32;
const TTL_MS: i64 = 3600 * 1000;
const REFRESH_MIN_MS: i64 = 60 * 1000;

/// Information about another server.
#[derive(Debug, Clone)]
pub struct RemoteServer {
    /// API address without a trailing `/`.
    pub api: String,
    pub keys: ServerKeys,
    /// `open` | `invite` | `closed`.
    pub registration: String,
    pub offers: Offers,
    fetched_at: i64,
}

pub struct Resolver {
    transport: Arc<dyn Transport>,
    cache: Mutex<HashMap<String, RemoteServer>>,
}

impl Resolver {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn cached(&self, domain: &str) -> Option<RemoteServer> {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(domain)
            .cloned()
    }

    /// Whether the server is already in the cache.
    pub fn knows(&self, domain: &str) -> bool {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(domain)
    }

    /// Forget a server (its API address stopped answering).
    pub fn forget(&self, domain: &str) {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(domain);
    }

    /// Information about a server (from the cache if fresh).
    pub async fn server(&self, domain: &str) -> Result<RemoteServer, FedError> {
        match self.cached(domain) {
            Some(s) if now_ms() - s.fetched_at < TTL_MS => Ok(s),
            _ => self.fetch(domain).await,
        }
    }

    /// Reread the information (keys changed), at most once a minute.
    pub async fn refresh(&self, domain: &str) -> Result<RemoteServer, FedError> {
        match self.cached(domain) {
            Some(s) if now_ms() - s.fetched_at < REFRESH_MIN_MS => Ok(s),
            _ => self.fetch(domain).await,
        }
    }

    async fn get<T: DeserializeOwned>(&self, url: String) -> Result<T, FedError> {
        let res = self
            .transport
            .send(OutRequest {
                method: Method::GET,
                url: url.clone(),
                headers: Vec::new(),
                body: Vec::new(),
                long: false,
            })
            .await
            .map_err(|e| FedError::Unavailable(format!("{url}: {e}")))?;
        if res.status != 200 {
            return Err(FedError::Unavailable(format!("{url}: HTTP {}", res.status)));
        }
        serde_json::from_slice(&res.body).map_err(|e| FedError::Unavailable(format!("{url}: {e}")))
    }

    pub async fn fetch(&self, domain: &str) -> Result<RemoteServer, FedError> {
        let wk: WellKnown = self
            .get(format!("https://{domain}/.well-known/koksha"))
            .await?;
        if !wk.domain.eq_ignore_ascii_case(domain) {
            return Err(FedError::Unavailable(format!(
                ".well-known {domain} reports another domain"
            )));
        }
        let api = wk.api.trim_end_matches('/').to_owned();
        // Another host must have a certificate: otherwise a stranger could point us at services of
        // the internal network.
        if !api.starts_with("https://") && api != format!("http://{domain}") {
            return Err(FedError::Unavailable(format!(
                ".well-known {domain}: invalid API address"
            )));
        }
        let keys: ServerKeys = self.get(format!("{api}{PREFIX}/keys")).await?;
        if !keys.domain.eq_ignore_ascii_case(domain)
            || !keys.keys.iter().any(|k| k.key == wk.server_key)
            // A server behind a relay: its domain label is a hash of one of its keys (spec 10
            // §10.4).
            || !koksha_proto::relay::domain_matches_keys(
                domain,
                keys.keys.iter().map(|k| k.key.as_str()),
            )
        {
            return Err(FedError::Unavailable(format!(
                "keys of {domain} do not match .well-known"
            )));
        }
        if keys.keys.len() > KEYS_MAX {
            return Err(FedError::Unavailable(format!("too many keys of {domain}")));
        }
        let registration = serde_json::to_value(wk.registration)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "closed".into());
        let server = RemoteServer {
            api,
            keys,
            registration,
            offers: wk.offers,
            fetched_at: now_ms(),
        };
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(domain.to_owned(), server.clone());
        Ok(server)
    }
}

//! Federation: exchange with other servers (spec 04).
//!
//! The only place from which the server contacts other servers:
//! - [`resolver`]: where a server's API is and what keys it has (`.well-known`, `/keys`, cache);
//! - [`Federation::call`]: a signed request to another server;
//! - [`Federation::verify_incoming`]: checking the signature of an incoming request;
//! - [`outbox`]: delivery queue with retries (through the scheduler);
//! - [`remote`]: profiles, search and keys of other servers' users.
//!
//! Whether a server may be contacted is decided by the policy (`Policy::can_federate`).

pub mod outbox;
pub mod remote;
pub mod resolver;
pub mod transport;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, Method};
use koksha_proto::discovery::Offers;
use koksha_proto::federation::{
    HEADER_DATE, HEADER_DESTINATION, HEADER_KEY, HEADER_ORIGIN, HEADER_SIGNATURE,
    MAX_CLOCK_SKEW_MS, REPLAY_WINDOW_MS, RequestToSign, Transaction,
};
use koksha_proto::{ApiError, ErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::clock::now_ms;
use crate::config::Config;
use crate::identity::ServerIdentity;
use crate::policy::Policy;
use crate::storage::Storage;
use futures_util::StreamExt;
use resolver::Resolver;
use transport::{BodyStream, OutRequest, Transport};

/// Error of contacting another server.
#[derive(Debug, Clone, thiserror::Error)]
pub enum FedError {
    /// The exchange is forbidden by the policy or federation is off.
    #[error("{}", .0.message)]
    Denied(ApiError),
    /// The other server answered with a protocol error (for example, `not_found`).
    #[error("{}", .0.message)]
    Remote(ApiError),
    /// Not reached, or the answer is not understood.
    #[error("{0}")]
    Unavailable(String),
}

impl FedError {
    /// Error for the answer to our own client.
    pub fn into_api(self) -> ApiError {
        match self {
            Self::Denied(e) | Self::Remote(e) => e,
            Self::Unavailable(m) => ApiError::new(
                ErrorCode::Unavailable,
                format!("the other server is unavailable: {m}"),
            ),
        }
    }
}

struct Inner {
    config: Arc<Config>,
    storage: Storage,
    identity: ServerIdentity,
    policy: Policy,
    transport: Arc<dyn Transport>,
    resolver: Resolver,
    /// Recent signatures of incoming requests → when to forget them.
    replay: Mutex<HashMap<String, i64>>,
    /// Servers that are being delivered to right now.
    in_flight: Mutex<HashSet<String>>,
}

/// Federation. Cheap to clone.
#[derive(Clone)]
pub struct Federation {
    inner: Arc<Inner>,
}

/// Percent-encoding of a part of an address (everything except `A-Z a-z 0-9 - . _ ~ @`). An error
/// from a non-2xx answer of another server. An internal error on that side means unavailability for
/// us (we retry later).
fn error_of(status: u16, body: &[u8]) -> FedError {
    match serde_json::from_slice::<ApiError>(body) {
        Ok(e) if status < 500 => FedError::Remote(e),
        Ok(e) => FedError::Unavailable(e.message),
        Err(_) => FedError::Unavailable(format!("HTTP {status}")),
    }
}

pub fn pct(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl Federation {
    pub fn new(
        config: Arc<Config>,
        storage: Storage,
        identity: ServerIdentity,
        policy: Policy,
        transport: Arc<dyn Transport>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                resolver: Resolver::new(transport.clone()),
                config,
                storage,
                identity,
                policy,
                transport,
                replay: Mutex::new(HashMap::new()),
                in_flight: Mutex::new(HashSet::new()),
            }),
        }
    }

    /// Transport to other servers (the tunnel to a relay uses it too). Fresh information about
    /// another server (`.well-known` and keys), bypassing the cache.
    pub async fn server(&self, domain: &str) -> Result<resolver::RemoteServer, FedError> {
        self.inner.resolver.fetch(domain).await
    }

    /// What another server offers (from the cache); nothing if it is out of reach.
    pub async fn offers(&self, domain: &str) -> Offers {
        self.inner
            .resolver
            .server(domain)
            .await
            .map(|s| s.offers)
            .unwrap_or_default()
    }

    pub fn transport(&self) -> Arc<dyn Transport> {
        self.inner.transport.clone()
    }

    fn config(&self) -> &Config {
        &self.inner.config
    }

    fn storage(&self) -> &Storage {
        &self.inner.storage
    }

    /// Whether the server may be contacted.
    pub fn allowed(&self, domain: &str) -> Result<(), FedError> {
        self.inner
            .policy
            .can_federate(self.config(), domain)
            .map_err(FedError::Denied)
    }

    /// A signed request to server `destination`. `path_and_query` starts from `/federation/v0/…`
    /// and is already encoded. An empty answer (204) is parsed as `null`.
    pub async fn call<B: Serialize, T: DeserializeOwned>(
        &self,
        destination: &str,
        method: Method,
        path_and_query: &str,
        body: Option<&B>,
    ) -> Result<T, FedError> {
        let body = match body {
            Some(b) => serde_json::to_vec(b).map_err(|e| FedError::Unavailable(e.to_string()))?,
            None => Vec::new(),
        };
        let (destination, registration, req) = self
            .prepare(destination, method, path_and_query, body, false)
            .await?;
        let res = self
            .inner
            .transport
            .send(req)
            .await
            .map_err(|e| self.unreachable(&destination, e))?;
        if (200..300).contains(&res.status) {
            let _ = self
                .storage()
                .fed_ok(&destination, Some(&registration), now_ms());
            let bytes: &[u8] = if res.body.is_empty() {
                b"null"
            } else {
                &res.body
            };
            return serde_json::from_slice(bytes)
                .map_err(|e| FedError::Unavailable(format!("answer: {e}")));
        }
        Err(error_of(res.status, &res.body))
    }

    /// Not reached: forget the API address, it may have changed (the direct address of a PC server
    /// is gone, spec 10 §10.3); the next attempt asks `.well-known` again.
    fn unreachable(&self, destination: &str, e: String) -> FedError {
        self.inner.resolver.forget(destination);
        FedError::Unavailable(e)
    }

    /// A signed request to server `destination`: (domain, registration mode, request).
    async fn prepare(
        &self,
        destination: &str,
        method: Method,
        path_and_query: &str,
        body: Vec<u8>,
        long: bool,
    ) -> Result<(String, String, OutRequest), FedError> {
        let destination = destination.to_ascii_lowercase();
        self.allowed(&destination)?;
        let server = self.inner.resolver.server(&destination).await?;
        let date = now_ms();
        let origin = self.config().domain.clone();
        let signature = RequestToSign {
            method: method.as_str(),
            path_and_query,
            origin: &origin,
            destination: &destination,
            date,
            body: &body,
        }
        .sign(self.inner.identity.signing_key());
        let mut headers = vec![
            (HEADER_ORIGIN, origin),
            (HEADER_DESTINATION, destination.clone()),
            (HEADER_DATE, date.to_string()),
            (HEADER_KEY, self.inner.identity.public_key_string()),
            (HEADER_SIGNATURE, signature),
        ];
        if !body.is_empty() {
            headers.push(("content-type", "application/json".into()));
        }
        let req = OutRequest {
            method,
            url: format!("{}{path_and_query}", server.api),
            headers,
            body,
            long,
        };
        Ok((destination, server.registration, req))
    }

    /// A signed `GET` with a streamed answer body (files). A non-2xx answer is an error.
    pub async fn fetch(
        &self,
        destination: &str,
        path_and_query: &str,
    ) -> Result<BodyStream, FedError> {
        let (destination, registration, req) = self
            .prepare(destination, Method::GET, path_and_query, Vec::new(), true)
            .await?;
        let res = self
            .inner
            .transport
            .stream(req)
            .await
            .map_err(|e| self.unreachable(&destination, e))?;
        if (200..300).contains(&res.status) {
            let _ = self
                .storage()
                .fed_ok(&destination, Some(&registration), now_ms());
            return Ok(res.body);
        }
        let mut raw = Vec::new();
        let mut body = res.body;
        while let Some(Ok(chunk)) = body.next().await {
            raw.extend_from_slice(&chunk);
            if raw.len() > 64 * 1024 {
                break;
            }
        }
        Err(error_of(res.status, &raw))
    }

    /// Ephemeral events (typing): one attempt, no queue and no retries.
    pub async fn send_ephemeral(&self, destination: &str, ephemeral: Vec<serde_json::Value>) {
        let txn = Transaction {
            ephemeral,
            ..Transaction::default()
        };
        let txn_id = format!("e{}", crate::crypto::new_token());
        let txn_id: String = txn_id.chars().take(40).collect();
        let path = format!("{}/send/{txn_id}", koksha_proto::federation::PREFIX);
        if let Err(e) = self
            .call::<_, serde_json::Value>(destination, Method::PUT, &path, Some(&txn))
            .await
        {
            tracing::debug!(%destination, "ephemeral item not delivered: {e}");
        }
    }

    /// The domain a request claims to come from, before its signature is checked.
    pub fn claimed_origin(headers: &HeaderMap) -> Option<String> {
        let origin = headers.get(HEADER_ORIGIN)?.to_str().ok()?.trim();
        (!origin.is_empty()).then(|| origin.to_ascii_lowercase())
    }

    /// Whether the keys of a server are already at hand.
    pub fn knows(&self, domain: &str) -> bool {
        self.inner.resolver.knows(domain)
    }

    pub async fn verify_incoming(
        &self,
        method: &Method,
        path_and_query: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<String, ApiError> {
        let unauthorized = |m: &str| ApiError::new(ErrorCode::Unauthorized, m);
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| unauthorized("no federation signature headers"))
        };
        let origin = header(HEADER_ORIGIN)?.to_ascii_lowercase();
        let destination = header(HEADER_DESTINATION)?;
        let date: i64 = header(HEADER_DATE)?
            .parse()
            .map_err(|_| unauthorized("Koksha-Date: time in ms expected"))?;
        let key = header(HEADER_KEY)?;
        let signature = header(HEADER_SIGNATURE)?;

        if !destination.eq_ignore_ascii_case(&self.config().domain) {
            return Err(unauthorized("the request is addressed to another server"));
        }
        let now = now_ms();
        if (now - date).abs() > MAX_CLOCK_SKEW_MS {
            return Err(unauthorized(
                "the request time differs from the server clock by more than 5 minutes",
            ));
        }
        self.inner.policy.can_federate(self.config(), &origin)?;

        let request = RequestToSign {
            method: method.as_str(),
            path_and_query,
            origin: &origin,
            destination,
            date,
            body,
        };
        let verifying = koksha_proto::encoding::parse_ed25519(key)
            .map_err(|_| unauthorized("Koksha-Key: ed25519:… expected"))?;
        request
            .verify(signature, &verifying)
            .map_err(|_| unauthorized("the request signature does not match"))?;

        // The key must be among the valid keys of the sending server.
        let unknown = |e: FedError| {
            tracing::warn!(%origin, "server keys: {e}");
            unauthorized("could not get the keys of the sending server")
        };
        let mut server = self.inner.resolver.server(&origin).await.map_err(unknown)?;
        if !server.keys.is_valid(key, now) {
            server = self
                .inner
                .resolver
                .refresh(&origin)
                .await
                .map_err(unknown)?;
            if !server.keys.is_valid(key, now) {
                return Err(unauthorized(
                    "the key does not belong to the sending server",
                ));
            }
        }

        // A repeat of the same signature is rejected.
        {
            let mut seen = self.inner.replay.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len() > 10_000 {
                seen.retain(|_, until| *until > now);
            }
            if seen.get(signature).is_some_and(|until| *until > now) {
                return Err(unauthorized("repeated request"));
            }
            seen.insert(signature.to_owned(), now + REPLAY_WINDOW_MS);
        }
        let _ = self
            .storage()
            .fed_ok(&origin, Some(&server.registration), now);
        Ok(origin)
    }
}

//! The relay side (spec 10 §10.4): tunnels from PC servers, the domain check for on-demand
//! certificates and the proxy of requests to `pc-….<relay domain>`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use hyper_util::rt::TokioIo;
use koksha_proto::relay::{TunnelAuth, label_for, relay_label};
use serde::Deserialize;
use tokio_util::compat::FuturesAsyncReadCompatExt;

use super::io::WsIo;
use super::mux::{self, Opener};
use crate::AppState;
use crate::clock::now_ms;

/// How long to wait for a stream from a PC server.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Open tunnels: label → stream to the PC server.
#[derive(Clone, Default)]
pub struct Tunnels(Arc<Mutex<HashMap<String, (u64, Opener)>>>);

impl Tunnels {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u64, Opener)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn get(&self, label: &str) -> Option<Opener> {
        self.lock()
            .get(label)
            .filter(|(_, o)| !o.is_closed())
            .map(|(_, o)| o.clone())
    }

    pub fn is_open(&self, label: &str) -> bool {
        self.get(label).is_some()
    }

    /// Labels of open tunnels.
    pub fn labels(&self) -> Vec<String> {
        self.lock()
            .iter()
            .filter(|(_, (_, o))| !o.is_closed())
            .map(|(l, _)| l.clone())
            .collect()
    }

    fn count(&self) -> usize {
        self.lock().values().filter(|(_, o)| !o.is_closed()).count()
    }

    /// A new tunnel with the same label replaces the old one (the PC reconnected).
    fn insert(&self, label: String, id: u64, opener: Opener) {
        self.lock().insert(label, (id, opener));
    }

    fn remove(&self, label: &str, id: u64) {
        let mut map = self.lock();
        if map.get(label).is_some_and(|(i, _)| *i == id) {
            map.remove(label);
        }
    }
}

/// `GET /relay/v0/tunnel?key=…&ts=…&sig=…`: a PC server opens a tunnel.
pub async fn tunnel(
    State(state): State<AppState>,
    Query(auth): Query<TunnelAuth>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(relay) = state.config.relay.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(key) = auth.verify(&relay.domain, now_ms()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let label = label_for(&key);
    if !state.tunnels.is_open(&label) && state.tunnels.count() >= relay.max {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    ws.on_upgrade(move |socket| async move {
        let id = u64::from_le_bytes(crate::crypto::random_bytes::<8>());
        let (opener, _inbound, task) = mux::spawn(WsIo::new(socket), yamux::Mode::Client);
        tracing::info!(%label, "relay: tunnel opened");
        state.tunnels.insert(label.clone(), id, opener);
        let _ = task.await;
        state.tunnels.remove(&label, id);
        tracing::info!(%label, "relay: tunnel closed");
    })
}

#[derive(Deserialize)]
pub struct AllowedQuery {
    domain: String,
}

/// `GET /relay/v0/allowed?domain=…`: whether to issue a certificate for a domain (Caddy
/// `on_demand_tls ask`): only for an open tunnel.
pub async fn allowed(State(state): State<AppState>, Query(q): Query<AllowedQuery>) -> StatusCode {
    match label_of(&state, &q.domain) {
        Some(label) if state.tunnels.is_open(&label) => StatusCode::OK,
        _ => StatusCode::NOT_FOUND,
    }
}

/// The label, if the domain is `pc-….<relay domain>` of this relay.
fn label_of(state: &AppState, host: &str) -> Option<String> {
    label_in(host, &state.config.relay.as_ref()?.domain)
}

/// The label, if `host` (possibly with a port) is `pc-….<relay_domain>`.
pub(super) fn label_in(host: &str, relay_domain: &str) -> Option<String> {
    let host = host.split(':').next()?.to_ascii_lowercase();
    let label = relay_label(&host)?;
    (host.len() == label.len() + 1 + relay_domain.len() && host.ends_with(relay_domain))
        .then(|| label.to_owned())
}

fn host_of(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::HOST)?.to_str().ok()
}

/// A layer before the router: requests to `pc-….<relay domain>` go into the tunnel, the others to
/// ordinary handlers.
pub async fn proxy_layer(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let label = host_of(req.headers()).and_then(|h| label_of(&state, h));
    match label {
        Some(label) => proxy(&state, &label, req).await,
        None => next.run(req).await,
    }
}

async fn proxy(state: &AppState, label: &str, mut req: Request) -> Response {
    let Some(opener) = state.tunnels.get(label) else {
        return (StatusCode::BAD_GATEWAY, "the server is offline now").into_response();
    };
    let stream = match tokio::time::timeout(OPEN_TIMEOUT, opener.open()).await {
        Ok(Ok(s)) => s,
        _ => return (StatusCode::BAD_GATEWAY, "the server does not answer").into_response(),
    };
    let (mut send, conn) =
        match hyper::client::conn::http1::handshake(TokioIo::new(stream.compat())).await {
            Ok(x) => x,
            Err(_) => {
                return (StatusCode::BAD_GATEWAY, "the server does not answer").into_response();
            }
        };
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });

    // WebSocket and other upgrades: both sides switch, bytes are copied as they are.
    let client_upgrade = req
        .headers()
        .contains_key(header::UPGRADE)
        .then(|| hyper::upgrade::on(&mut req));
    let mut res = match send.send_request(req).await {
        Ok(r) => r,
        Err(_) => return (StatusCode::BAD_GATEWAY, "the server does not answer").into_response(),
    };
    if res.status() == StatusCode::SWITCHING_PROTOCOLS
        && let Some(client_upgrade) = client_upgrade
    {
        let server_upgrade = hyper::upgrade::on(&mut res);
        tokio::spawn(async move {
            if let (Ok(c), Ok(s)) = (client_upgrade.await, server_upgrade.await) {
                let _ =
                    tokio::io::copy_bidirectional(&mut TokioIo::new(c), &mut TokioIo::new(s)).await;
            }
        });
    }
    res.map(Body::new)
}

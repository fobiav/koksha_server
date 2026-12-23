//! The PC server's side (spec 10 §10.4): keep a tunnel to the relay and answer requests from it
//! with the ordinary router. Reconnect when the link is lost.

use std::net::SocketAddr;
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::{Extension, Router};
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use koksha_proto::ServerInfo;
use koksha_proto::relay::{TUNNEL_PATH, TunnelAuth};
use tokio_util::compat::FuturesAsyncReadCompatExt;

use super::io::WsIo;
use super::mux;
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::pct;
use crate::federation::transport::OutRequest;

/// Pause between attempts: from 2 s to 2 min.
const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(120);

/// Keeps the tunnel until the task is stopped.
pub async fn run(state: AppState, router: Router, via: String) {
    let mut wait = RETRY_MIN;
    loop {
        match connect_once(&state, router.clone(), &via).await {
            Ok(()) => wait = RETRY_MIN,
            Err(e) => tracing::warn!("relay {via}: {e}"),
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(RETRY_MAX);
    }
}

/// The relay's domain from its `/api/info`.
async fn relay_domain(state: &AppState, via: &str) -> Result<String, String> {
    let res = state
        .federation
        .transport()
        .send(OutRequest {
            method: axum::http::Method::GET,
            url: format!("{via}/api/info"),
            headers: Vec::new(),
            body: Vec::new(),
            long: false,
        })
        .await?;
    if res.status != 200 {
        return Err(format!("/api/info: HTTP {}", res.status));
    }
    let info: ServerInfo = serde_json::from_slice(&res.body).map_err(|e| e.to_string())?;
    info.relay
        .map(|r| r.domain)
        .ok_or_else(|| "the server does not work as a relay".to_owned())
}

async fn connect_once(state: &AppState, router: Router, via: &str) -> Result<(), String> {
    let domain = relay_domain(state, via).await?;
    let auth = TunnelAuth::new(state.identity.signing_key(), &domain, now_ms());
    let query = format!(
        "key={}&ts={}&sig={}",
        pct(&auth.key),
        auth.ts,
        pct(&auth.sig)
    );
    let ws_url = format!(
        "{}{TUNNEL_PATH}?{query}",
        via.replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1)
    );
    let (ws, _) = tokio_tungstenite::connect_async(ws_url)
        .await
        .map_err(|e| e.to_string())?;
    tracing::info!(%via, "relay: tunnel opened");
    let (_opener, mut inbound, task) = mux::spawn(WsIo::new(ws), yamux::Mode::Server);
    // The relay names the client's address in `X-Forwarded-For`, like a web server nearby.
    let relay = SocketAddr::from(([127, 0, 0, 1], 0));
    let router = router.layer(Extension(ConnectInfo(relay)));
    while let Some(stream) = inbound.recv().await {
        let service = TowerToHyperService::new(router.clone());
        tokio::spawn(async move {
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream.compat()), service)
                .with_upgrades()
                .await;
        });
    }
    let _ = task.await;
    tracing::info!(%via, "relay: tunnel closed");
    Ok(())
}

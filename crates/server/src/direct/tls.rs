//! HTTPS of direct access: a Let's Encrypt certificate by TLS-ALPN-01 on the same port as ordinary
//! requests (spec 10 §10.3).

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::{Extension, Router};
use futures_util::StreamExt;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use rustls::ServerConfig;
use rustls_acme::caches::DirCache;
use rustls_acme::{AcmeConfig, EventOk, is_tls_alpn_challenge};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_rustls::LazyConfigAcceptor;

/// TLS settings for the current name: for the Let's Encrypt check and for everyone else.
#[derive(Clone)]
struct Configs {
    challenge: Arc<ServerConfig>,
    default: Arc<ServerConfig>,
}

/// How getting a certificate ended.
#[derive(Clone, Debug, PartialEq)]
enum CertState {
    Waiting,
    /// Ready; `true` — just issued.
    Ready(bool),
    Failed(String),
}

pub struct Tls {
    port: u16,
    cache: PathBuf,
    configs: Arc<RwLock<Option<Configs>>>,
    host: Option<String>,
    cert: Option<watch::Receiver<CertState>>,
    acme: Option<JoinHandle<()>>,
    /// The certificate has already been reported as ready.
    reported: bool,
    accept: JoinHandle<()>,
}

impl Drop for Tls {
    fn drop(&mut self) {
        self.accept.abort();
        if let Some(a) = &self.acme {
            a.abort();
        }
    }
}

impl Tls {
    /// Starts listening on `port` (0 — any free one). Connections are closed until there is a
    /// certificate.
    pub async fn start(data_dir: &Path, port: u16, router: Router) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("0.0.0.0", port)).await?;
        let port = listener.local_addr()?.port();
        let configs: Arc<RwLock<Option<Configs>>> = Arc::default();
        let accept = tokio::spawn(accept_loop(listener, configs.clone(), router));
        Ok(Self {
            port,
            cache: data_dir.join("acme"),
            configs,
            host: None,
            cert: None,
            acme: None,
            reported: false,
            accept,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Have a certificate for `host`. `Ok(true)` — just issued.
    pub async fn ensure(&mut self, host: &str, wait: Duration) -> Result<bool, String> {
        if self.host.as_deref() != Some(host) {
            self.switch(host);
        }
        let rx = self.cert.as_mut().ok_or("no certificate")?;
        let state = tokio::time::timeout(wait, rx.wait_for(|s| *s != CertState::Waiting))
            .await
            .map_err(|_| "Let's Encrypt did not answer in time".to_owned())?
            .map_err(|_| "getting a certificate stopped".to_owned())?
            .clone();
        match state {
            CertState::Ready(fresh) => {
                // "Just issued" counts once.
                let first = !self.reported;
                self.reported = true;
                Ok(fresh && first)
            }
            CertState::Failed(e) => {
                // The next attempt starts anew.
                self.host = None;
                Err(format!("certificate: {e}"))
            }
            CertState::Waiting => unreachable!(),
        }
    }

    /// Start getting a certificate for a new name.
    fn switch(&mut self, host: &str) {
        if let Some(a) = self.acme.take() {
            a.abort();
        }
        let mut state = AcmeConfig::new([host])
            .cache(DirCache::new(self.cache.clone()))
            .directory_lets_encrypt(true)
            .state();
        *self.configs.write().unwrap_or_else(|e| e.into_inner()) = Some(Configs {
            challenge: state.challenge_rustls_config(),
            default: state.default_rustls_config(),
        });
        let (tx, rx) = watch::channel(CertState::Waiting);
        let name = host.to_owned();
        self.acme = Some(tokio::spawn(async move {
            while let Some(event) = state.next().await {
                match event {
                    Ok(EventOk::DeployedNewCert) => {
                        tracing::info!(host = %name, "certificate received");
                        let _ = tx.send(CertState::Ready(true));
                    }
                    Ok(EventOk::DeployedCachedCert) => {
                        let _ = tx.send(CertState::Ready(false));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(host = %name, "certificate: {e}");
                        // A renewal error does not cancel a working certificate.
                        if *tx.borrow() == CertState::Waiting {
                            let _ = tx.send(CertState::Failed(e.to_string()));
                        }
                    }
                }
            }
        }));
        self.cert = Some(rx);
        self.reported = false;
        self.host = Some(host.to_owned());
    }
}

async fn accept_loop(listener: TcpListener, configs: Arc<RwLock<Option<Configs>>>, router: Router) {
    loop {
        let Ok((tcp, peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Some(cfg) = configs.read().unwrap_or_else(|e| e.into_inner()).clone() else {
            continue;
        };
        let service = TowerToHyperService::new(router.clone().layer(Extension(ConnectInfo(peer))));
        tokio::spawn(async move {
            let handshake = tokio::time::timeout(
                Duration::from_secs(10),
                LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tcp),
            );
            let Ok(Ok(start)) = handshake.await else {
                return;
            };
            if is_tls_alpn_challenge(&start.client_hello()) {
                tracing::debug!("Let's Encrypt check");
                if let Ok(mut tls) = start.into_stream(cfg.challenge).await {
                    let _ = tokio::io::AsyncWriteExt::shutdown(&mut tls).await;
                }
                return;
            }
            let Ok(tls) = start.into_stream(cfg.default).await else {
                return;
            };
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(tls), service)
                .with_upgrades()
                .await;
        });
    }
}

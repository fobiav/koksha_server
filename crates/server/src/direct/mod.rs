//! Direct access to a server on a PC (spec 10 §10.3).
//!
//! A server behind a relay tries to forward the router's external port 443 to its local HTTPS port
//! ([`mapper`]: UPnP IGD, then PCP/NAT-PMP), gets a Let's Encrypt certificate for `<ip with
//! dashes>.sslip.io` ([`tls`], TLS-ALPN-01) and, when the address answers, announces it in
//! `.well-known` as `api`. User addresses do not change: the domain stays `pc-….<relay domain>`.
//! The mapping is renewed; if it is lost or the IP changes, `api` goes through the relay again.

pub mod mapper;
mod tls;

use std::future::Future;
use std::net::Ipv4Addr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Router;
use koksha_proto::discovery::WellKnown;

use crate::AppState;
use crate::federation::transport::OutRequest;

/// External port: Let's Encrypt checks TLS-ALPN-01 only on 443.
pub const EXTERNAL_PORT: u16 = 443;
/// Lifetime of the mapping on the router.
const LEASE_SECS: u32 = 3600;
/// How often to renew the mapping.
const RENEW: Duration = Duration::from_secs(20 * 60);
/// Pause after a failure: from 5 minutes to an hour.
const RETRY_MIN: Duration = Duration::from_secs(5 * 60);
const RETRY_MAX: Duration = Duration::from_secs(3600);
/// How long to wait for a certificate.
const CERT_WAIT: Duration = Duration::from_secs(180);

/// The current direct address (`https://…`), if any. Served by `.well-known`.
#[derive(Clone, Default)]
pub struct DirectApi(Arc<RwLock<Option<String>>>);

impl DirectApi {
    pub fn get(&self) -> Option<String> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, api: Option<String>) {
        let mut cur = self.0.write().unwrap_or_else(|e| e.into_inner());
        if *cur != api {
            match &api {
                Some(a) => tracing::info!(api = %a, "direct access is on"),
                None if cur.is_some() => tracing::info!("direct access is gone, back to the relay"),
                None => {}
            }
            *cur = api;
        }
    }
}

/// A name for an external IP: `1-2-3-4.sslip.io`.
pub fn sslip_host(ip: Ipv4Addr) -> String {
    let [a, b, c, d] = ip.octets();
    format!("{a}-{b}-{c}-{d}.sslip.io")
}

/// Whether this address can be reached from the internet. With a private address on the router
/// (double NAT, CGNAT `100.64.0.0/10`) forwarding is useless.
pub fn is_public(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    let cgnat = a == 100 && (64..128).contains(&b);
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || cgnat
        || a == 0
        || a >= 240)
}

/// Steps of one round. Separated from the network to test the logic.
pub(crate) trait Steps {
    /// Forward the port and return the router's external IP.
    fn map(&mut self) -> impl Future<Output = Result<Ipv4Addr, String>> + Send;
    /// Have a certificate for `host`. `Ok(true)`: it was just issued (so Let's Encrypt has reached
    /// us).
    fn cert(&mut self, host: &str) -> impl Future<Output = Result<bool, String>> + Send;
    /// Whether `https://host` is answered by this server (may fail through the router if it has no
    /// NAT loopback).
    fn check(&mut self, host: &str) -> impl Future<Output = bool> + Send;
}

/// What the loop remembers between rounds.
#[derive(Default)]
pub(crate) struct Round {
    /// The name for which the address is already checked.
    verified: Option<String>,
    wait: Option<Duration>,
}

impl Round {
    /// One round: forward, get a certificate, check, announce. Returns the pause before the next
    /// round.
    pub(crate) async fn step<S: Steps>(&mut self, steps: &mut S, direct: &DirectApi) -> Duration {
        match self.try_step(steps).await {
            Ok(host) => {
                direct.set(Some(format!("https://{host}")));
                self.wait = None;
                RENEW
            }
            Err(e) => {
                tracing::info!("direct access: {e}");
                direct.set(None);
                self.verified = None;
                let wait = self.wait.map_or(RETRY_MIN, |w| (w * 2).min(RETRY_MAX));
                self.wait = Some(wait);
                wait
            }
        }
    }

    async fn try_step<S: Steps>(&mut self, steps: &mut S) -> Result<String, String> {
        let ip = steps.map().await?;
        if !is_public(ip) {
            return Err(format!(
                "the router has a private address {ip} (double NAT)"
            ));
        }
        let host = sslip_host(ip);
        if self.verified.as_deref() == Some(host.as_str()) {
            return Ok(host);
        }
        let fresh = steps.cert(&host).await?;
        if fresh || steps.check(&host).await {
            self.verified = Some(host.clone());
            Ok(host)
        } else {
            Err(format!("https://{host} does not answer"))
        }
    }
}

/// The real steps: router, Let's Encrypt, HTTPS.
struct Live {
    state: AppState,
    local_port: u16,
    tls: tls::Tls,
}

impl Steps for Live {
    async fn map(&mut self) -> Result<Ipv4Addr, String> {
        mapper::map(self.local_port, EXTERNAL_PORT, LEASE_SECS).await
    }

    async fn cert(&mut self, host: &str) -> Result<bool, String> {
        self.tls.ensure(host, CERT_WAIT).await
    }

    async fn check(&mut self, host: &str) -> bool {
        let res = self
            .state
            .federation
            .transport()
            .send(OutRequest {
                method: axum::http::Method::GET,
                url: format!("https://{host}/.well-known/koksha"),
                headers: Vec::new(),
                body: Vec::new(),
                long: false,
            })
            .await;
        let Ok(res) = res else { return false };
        serde_json::from_slice::<WellKnown>(&res.body)
            .is_ok_and(|wk| wk.server_key == self.state.identity.public_key_string())
    }
}

/// Keeps direct access until the task is stopped. `port` is the local HTTPS port (0 — any).
pub async fn run(state: AppState, router: Router, port: u16) {
    let tls = match tls::Tls::start(&state.config.data_dir, port, router).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!("direct access: HTTPS port {port}: {e}");
            return;
        }
    };
    let direct = state.direct.clone();
    let mut live = Live {
        local_port: tls.port(),
        state,
        tls,
    };
    let mut round = Round::default();
    loop {
        let wait = round.step(&mut live, &direct).await;
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_public_ranges() {
        assert_eq!(
            sslip_host(Ipv4Addr::new(93, 184, 216, 34)),
            "93-184-216-34.sslip.io"
        );
        assert!(is_public(Ipv4Addr::new(93, 184, 216, 34)));
        for ip in [
            [10, 0, 0, 1],
            [192, 168, 1, 1],
            [172, 16, 0, 1],
            [100, 64, 0, 1],
            [100, 127, 255, 254],
            [127, 0, 0, 1],
            [169, 254, 1, 1],
            [0, 0, 0, 0],
            [255, 255, 255, 255],
        ] {
            assert!(!is_public(Ipv4Addr::from(ip)), "{ip:?}");
        }
        assert!(is_public(Ipv4Addr::new(100, 128, 0, 1)));
    }

    struct Fake {
        ip: Result<Ipv4Addr, String>,
        fresh: bool,
        reachable: bool,
        certs: Vec<String>,
    }

    impl Steps for Fake {
        async fn map(&mut self) -> Result<Ipv4Addr, String> {
            self.ip.clone()
        }
        async fn cert(&mut self, host: &str) -> Result<bool, String> {
            self.certs.push(host.to_owned());
            Ok(self.fresh)
        }
        async fn check(&mut self, _host: &str) -> bool {
            self.reachable
        }
    }

    fn fake(ip: Result<Ipv4Addr, String>, fresh: bool, reachable: bool) -> Fake {
        Fake {
            ip,
            fresh,
            reachable,
            certs: Vec::new(),
        }
    }

    #[tokio::test]
    async fn publishes_after_fresh_cert_and_keeps_it() {
        let direct = DirectApi::default();
        let mut round = Round::default();
        let mut f = fake(Ok(Ipv4Addr::new(8, 8, 4, 4)), true, false);
        assert_eq!(round.step(&mut f, &direct).await, RENEW);
        assert_eq!(direct.get().as_deref(), Some("https://8-8-4-4.sslip.io"));
        // Renewal with the same IP does not ask for a certificate again.
        round.step(&mut f, &direct).await;
        assert_eq!(f.certs.len(), 1);
        // The IP changed: a new certificate and a new address.
        f.ip = Ok(Ipv4Addr::new(8, 8, 8, 8));
        round.step(&mut f, &direct).await;
        assert_eq!(direct.get().as_deref(), Some("https://8-8-8-8.sslip.io"));
        assert_eq!(f.certs.len(), 2);
    }

    #[tokio::test]
    async fn cached_cert_needs_reachability() {
        let direct = DirectApi::default();
        let mut round = Round::default();
        let mut f = fake(Ok(Ipv4Addr::new(8, 8, 4, 4)), false, false);
        assert_eq!(round.step(&mut f, &direct).await, RETRY_MIN);
        assert_eq!(direct.get(), None);
        f.reachable = true;
        round.step(&mut f, &direct).await;
        assert!(direct.get().is_some());
    }

    #[tokio::test]
    async fn lost_mapping_falls_back_with_growing_pause() {
        let direct = DirectApi::default();
        let mut round = Round::default();
        let mut f = fake(Ok(Ipv4Addr::new(8, 8, 4, 4)), true, true);
        round.step(&mut f, &direct).await;
        assert!(direct.get().is_some());
        f.ip = Err("no router with UPnP".into());
        assert_eq!(round.step(&mut f, &direct).await, RETRY_MIN);
        assert_eq!(direct.get(), None);
        assert_eq!(round.step(&mut f, &direct).await, RETRY_MIN * 2);
        f.ip = Ok(Ipv4Addr::new(10, 0, 0, 2));
        assert_eq!(round.step(&mut f, &direct).await, RETRY_MIN * 4);
        assert_eq!(direct.get(), None);
    }
}

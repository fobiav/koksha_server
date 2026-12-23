//! The address a request came from: the only place where it is found out (spec 06 §6.7).
//!
//! The server usually stands behind a web server on the same machine or in the same Docker network,
//! and servers on PCs behind a relay. Such a neighbour (a loopback or private address) is trusted
//! to name the real address in `X-Forwarded-For`; from anyone else the header is ignored.

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{Extensions, HeaderMap, HeaderValue};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::AppState;
use crate::api::AppError;
use crate::ratelimit;

const FORWARDED_FOR: &str = "x-forwarded-for";

/// Who is asking, for limits. IPv6 addresses are cut to `/64`: one subscriber gets a whole such
/// network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClientIp(IpAddr);

impl std::fmt::Display for ClientIp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl From<IpAddr> for ClientIp {
    fn from(ip: IpAddr) -> Self {
        Self(match ip.to_canonical() {
            IpAddr::V6(v6) => {
                let s = v6.segments();
                IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
            v4 => v4,
        })
    }
}

impl ClientIp {
    /// The address found by [`layer`]. `None`: unknown (a neighbour that did not name it).
    pub fn of(extensions: &Extensions) -> Option<Self> {
        extensions.get::<Self>().copied()
    }
}

/// Whether a web server or a relay tunnel can be at this address.
fn is_neighbour(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

/// The real address. The last one in `X-Forwarded-For` counts: it was added by the neighbour
/// itself, the ones before it could have been made up by the client.
fn resolve(peer: IpAddr, headers: &HeaderMap) -> Option<IpAddr> {
    if !is_neighbour(peer) {
        return Some(peer);
    }
    let named = headers
        .get_all(FORWARDED_FOR)
        .iter()
        .next_back()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .and_then(|v| v.trim().parse().ok());
    // A program on the same machine is not limited as a whole: it may be a web server that does
    // not name addresses.
    named.or_else(|| (!peer.to_canonical().is_loopback()).then_some(peer))
}

/// The outermost layer: finds the address, limits all requests from it and passes the checked
/// address on (a relay hands the request over to a server on a PC).
pub async fn layer(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .and_then(|peer| resolve(peer.0.ip(), req.headers()));
    req.headers_mut().remove(FORWARDED_FOR);
    if let Some(ip) = ip {
        if let Ok(v) = HeaderValue::from_str(&ip.to_string()) {
            req.headers_mut().insert(FORWARDED_FOR, v);
        }
        let client = ClientIp::from(ip);
        if let Err(wait) = state
            .limits
            .hit(&format!("ip:{client}"), ratelimit::REQUESTS)
        {
            return AppError::RateLimited(wait).into_response();
        }
        req.extensions_mut().insert(client);
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().expect("address")
    }

    fn headers(values: &[&'static str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append(FORWARDED_FOR, HeaderValue::from_static(v));
        }
        h
    }

    #[test]
    fn only_neighbours_name_the_address() {
        let forged = headers(&["9.9.9.9"]);
        assert_eq!(resolve(ip("8.8.8.8"), &forged), Some(ip("8.8.8.8")));
        assert_eq!(resolve(ip("172.17.0.1"), &forged), Some(ip("9.9.9.9")));
        assert_eq!(
            resolve(ip("::ffff:127.0.0.1"), &forged),
            Some(ip("9.9.9.9"))
        );
    }

    #[test]
    fn the_last_address_counts() {
        let list = headers(&["1.1.1.1", "2.2.2.2, 3.3.3.3"]);
        assert_eq!(resolve(ip("127.0.0.1"), &list), Some(ip("3.3.3.3")));
    }

    #[test]
    fn a_silent_neighbour() {
        let none = HeaderMap::new();
        assert_eq!(resolve(ip("127.0.0.1"), &none), None);
        assert_eq!(resolve(ip("192.168.1.5"), &none), Some(ip("192.168.1.5")));
        assert_eq!(resolve(ip("127.0.0.1"), &headers(&["nonsense"])), None);
    }

    #[test]
    fn ipv6_is_cut_to_a_network() {
        assert_eq!(
            ClientIp::from(ip("2001:db8:1:2:3:4:5:6")),
            ClientIp::from(ip("2001:db8:1:2::1"))
        );
        assert_ne!(
            ClientIp::from(ip("2001:db8:1:2::1")),
            ClientIp::from(ip("2001:db8:1:3::1"))
        );
    }
}

//! Port forwarding on the router: UPnP IGD, then PCP/NAT-PMP (spec 10 §10.3).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU16;
use std::time::Duration;

use crab_nat::{InternetProtocol, PortMapping, PortMappingOptions, PortMappingType, TimeoutConfig};
use igd_next::{PortMappingProtocol, SearchOptions};

/// How the router is searched for and how long to wait.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(5);
const DESCRIPTION: &str = "Koksha";

/// Own address in the home network and the router's address.
struct Lan {
    local: Ipv4Addr,
    gateway: Option<Ipv4Addr>,
}

fn lan() -> Result<Lan, String> {
    let iface = netdev::get_default_interface()?;
    let local = iface
        .ipv4
        .first()
        .map(|n| n.addr())
        .ok_or("the network interface has no IPv4")?;
    let gateway = iface.gateway.and_then(|g| g.ipv4.first().copied());
    Ok(Lan { local, gateway })
}

/// Forwards external TCP port `external` to `local_port` of this computer for `lease` seconds.
/// Returns the router's external IP.
pub async fn map(local_port: u16, external: u16, lease: u32) -> Result<Ipv4Addr, String> {
    let lan = tokio::task::spawn_blocking(lan)
        .await
        .map_err(|e| e.to_string())??;
    let upnp = match igd(&lan, local_port, external, lease).await {
        Ok(ip) => return Ok(ip),
        Err(e) => e,
    };
    let Some(gateway) = lan.gateway else {
        return Err(format!("UPnP: {upnp}; the router address is unknown"));
    };
    pcp(gateway, lan.local, local_port, external, lease)
        .await
        .map_err(|e| format!("UPnP: {upnp}; PCP/NAT-PMP: {e}"))
}

async fn igd(lan: &Lan, local_port: u16, external: u16, lease: u32) -> Result<Ipv4Addr, String> {
    let mut options = SearchOptions::default();
    options.timeout = Some(SEARCH_TIMEOUT);
    let gw = igd_next::aio::tokio::search_gateway(options)
        .await
        .map_err(|e| e.to_string())?;
    let local = SocketAddr::new(IpAddr::V4(lan.local), local_port);
    gw.add_port(
        PortMappingProtocol::TCP,
        external,
        local,
        lease,
        DESCRIPTION,
    )
    .await
    .map_err(|e| e.to_string())?;
    match gw.get_external_ip().await.map_err(|e| e.to_string())? {
        IpAddr::V4(ip) => Ok(ip),
        IpAddr::V6(ip) => Err(format!("external address is IPv6 {ip}")),
    }
}

async fn pcp(
    gateway: Ipv4Addr,
    local: Ipv4Addr,
    local_port: u16,
    external: u16,
    lease: u32,
) -> Result<Ipv4Addr, String> {
    let internal = NonZeroU16::new(local_port).ok_or("port 0")?;
    let timeouts = TimeoutConfig {
        initial_timeout: Duration::from_millis(250),
        max_retries: 3,
        max_retry_timeout: Some(Duration::from_secs(2)),
    };
    let mapping = PortMapping::new(
        gateway.into(),
        IpAddr::V4(local),
        InternetProtocol::Tcp,
        internal,
        PortMappingOptions {
            external_port: NonZeroU16::new(external),
            lifetime_seconds: Some(lease),
            timeout_config: Some(timeouts),
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    if mapping.external_port().get() != external {
        let got = mapping.external_port();
        let _ = mapping.try_drop().await;
        return Err(format!("the router gave port {got} instead of {external}"));
    }
    match mapping.mapping_type() {
        PortMappingType::Pcp {
            external_ip: IpAddr::V4(ip),
            ..
        } => Ok(ip),
        PortMappingType::Pcp { external_ip, .. } => Err(format!("external address {external_ip}")),
        PortMappingType::NatPmp => {
            crab_nat::natpmp::external_address(gateway.into(), Some(timeouts))
                .await
                .map_err(|e| e.to_string())
        }
    }
}

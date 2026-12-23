//! Relay for servers without a public IP (spec 10 §10.4): address label derived from the server key
//! and the signature that opens a tunnel.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::encoding::{b64_decode_exact, b64_encode, format_ed25519, parse_ed25519};

/// Start of the label of a server behind a relay.
pub const LABEL_PREFIX: &str = "pc-";
/// How many bytes of the key hash are in the label (24 base32 characters).
const LABEL_BYTES: usize = 15;
/// Tunnel path on the relay.
pub const TUNNEL_PATH: &str = "/relay/v0/tunnel";
/// Path of the domain check for on-demand certificates (Caddy `on_demand_tls ask`).
pub const ALLOWED_PATH: &str = "/relay/v0/allowed";
/// How far the time in a tunnel signature may be off.
pub const TUNNEL_SKEW_MS: i64 = 5 * 60 * 1000;

/// Server label: `pc-` + base32 (lowercase, no `=`) of the first 15 bytes of SHA-256 of the key.
pub fn label_for(key: &VerifyingKey) -> String {
    let hash = Sha256::digest(key.as_bytes());
    format!("{LABEL_PREFIX}{}", base32(&hash[..LABEL_BYTES]))
}

/// Domain of a server behind the relay.
pub fn relay_domain_for(key: &VerifyingKey, relay_domain: &str) -> String {
    format!("{}.{}", label_for(key), relay_domain.to_ascii_lowercase())
}

/// Label of a domain if it is an address behind a relay (`pc-….relay`).
pub fn relay_label(domain: &str) -> Option<&str> {
    let first = domain.split('.').next()?;
    (first.starts_with(LABEL_PREFIX)
        && first.len() == LABEL_PREFIX.len() + 24
        && domain.contains('.'))
    .then_some(first)
}

/// A domain behind a relay must match one of the server's keys (spec 10 §10.4): this way a relay
/// cannot pose as a server it serves.
pub fn domain_matches_keys<'a>(domain: &str, keys: impl IntoIterator<Item = &'a str>) -> bool {
    let Some(label) = relay_label(domain) else {
        return true;
    };
    keys.into_iter()
        .filter_map(|k| parse_ed25519(k).ok())
        .any(|k| label_for(&k).eq_ignore_ascii_case(label))
}

fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in bytes {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Opening a tunnel: query of `GET /relay/v0/tunnel?…`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelAuth {
    /// Server key (`ed25519:…`).
    pub key: String,
    /// Time of signing, ms.
    pub ts: i64,
    /// Signature of the string `koksha-relay:<relay domain>:<ts>` (base64url).
    pub sig: String,
}

fn tunnel_payload(relay_domain: &str, ts: i64) -> String {
    format!("koksha-relay:{}:{ts}", relay_domain.to_ascii_lowercase())
}

impl TunnelAuth {
    pub fn new(key: &SigningKey, relay_domain: &str, ts: i64) -> Self {
        let sig = key.sign(tunnel_payload(relay_domain, ts).as_bytes());
        Self {
            key: format_ed25519(&key.verifying_key()),
            ts,
            sig: b64_encode(&sig.to_bytes()),
        }
    }

    /// Checks the signature and the time. Returns the server key.
    pub fn verify(&self, relay_domain: &str, now: i64) -> Option<VerifyingKey> {
        if (now - self.ts).abs() > TUNNEL_SKEW_MS {
            return None;
        }
        let key = parse_ed25519(&self.key).ok()?;
        let sig = Signature::from_bytes(&b64_decode_exact::<64>(&self.sig).ok()?);
        key.verify(tunnel_payload(relay_domain, self.ts).as_bytes(), &sig)
            .ok()
            .map(|()| key)
    }
}

/// Relay in `/api/info` (spec 10 §10.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayInfo {
    /// Relay domain: servers behind it have addresses `pc-….<domain>`.
    pub domain: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_is_stable_and_checked() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let other = SigningKey::from_bytes(&[8; 32]);
        let domain = relay_domain_for(&key.verifying_key(), "Relay.Example");
        assert!(domain.ends_with(".relay.example"));
        assert_eq!(relay_label(&domain).map(str::len), Some(27));
        let k = format_ed25519(&key.verifying_key());
        let o = format_ed25519(&other.verifying_key());
        assert!(domain_matches_keys(&domain, [o.as_str(), k.as_str()]));
        assert!(!domain_matches_keys(&domain, [o.as_str()]));
        // Ordinary domains are not checked.
        assert!(domain_matches_keys("koksha.space", [o.as_str()]));
    }

    #[test]
    fn tunnel_auth() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let a = TunnelAuth::new(&key, "relay.example", 1000);
        assert_eq!(a.verify("relay.example", 2000), Some(key.verifying_key()));
        assert_eq!(a.verify("other.example", 2000), None);
        assert_eq!(a.verify("relay.example", 1000 + TUNNEL_SKEW_MS + 1), None);
    }

    #[test]
    fn base32_known() {
        assert_eq!(base32(b"foobar"), "mzxw6ytboi");
    }
}

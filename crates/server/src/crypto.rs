//! Server-side cryptography in one place: random values, tokens, password hashes (auth_secret),
//! fake salts.
//!
//! The server does not encrypt conversations (clients do), this is only what accounts and
//! federation signatures need.

use argon2::{Algorithm, Argon2, Params, Version};
use hmac::{Hmac, KeyInit, Mac};
use koksha_proto::encoding::{b64_decode, b64_encode};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Random bytes from the system source.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("the system random source is available");
    b
}

/// A new session token (32 random bytes, base64url).
pub fn new_token() -> String {
    b64_encode(&random_bytes::<32>())
}

/// SHA-256 in base64url, for storing tokens (the database has only the hash).
pub fn sha256_b64(data: &[u8]) -> String {
    b64_encode(&Sha256::digest(data))
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// SHA-256 in hex, the same as `id` of files.
pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// HMAC-SHA256, the first `N` bytes.
pub fn hmac_prefix<const N: usize>(key: &[u8], data: &[u8]) -> [u8; N] {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC accepts a key of any length");
    mac.update(data);
    let full = mac.finalize().into_bytes();
    let mut out = [0u8; N];
    out.copy_from_slice(&full[..N]);
    out
}

// auth_secret already has high entropy (Argon2id output on the client), so the server's Argon2id is
// light: 19 MiB, 2 passes, as OWASP recommends and easy on a VPS with 1 GB.
const SERVER_M_KIB: u32 = 19 * 1024;
const SERVER_T: u32 = 2;

fn argon2() -> Argon2<'static> {
    let params =
        Params::new(SERVER_M_KIB, SERVER_T, 1, Some(32)).expect("Argon2 parameters are valid");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// Hash of `auth_secret` for storage: `argon2id$<salt>$<hash>`.
pub fn hash_auth_secret(secret: &[u8]) -> String {
    let salt = random_bytes::<16>();
    let mut out = [0u8; 32];
    argon2()
        .hash_password_into(secret, &salt, &mut out)
        .expect("Argon2 with a valid salt");
    format!("argon2id${}${}", b64_encode(&salt), b64_encode(&out))
}

/// Checks `auth_secret` against the stored hash (in constant time).
pub fn verify_auth_secret(secret: &[u8], stored: &str) -> bool {
    let mut parts = stored.split('$');
    let (Some("argon2id"), Some(salt), Some(hash), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let (Ok(salt), Ok(hash)) = (b64_decode(salt), b64_decode(hash)) else {
        return false;
    };
    let mut out = vec![0u8; hash.len()];
    if argon2()
        .hash_password_into(secret, &salt, &mut out)
        .is_err()
    {
        return false;
    }
    out.ct_eq(&hash).into()
}

/// LiveKit join token (spec 07 §7.4): JWT HS256.
pub fn livekit_token(
    key: &str,
    secret: &str,
    identity: &str,
    name: &str,
    room: &str,
    now_secs: i64,
    ttl_secs: i64,
) -> String {
    let header = b64_encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let claims = serde_json::json!({
        "iss": key,
        "sub": identity,
        "name": name,
        "nbf": now_secs - 10,
        "exp": now_secs + ttl_secs,
        "video": {
            "room": room,
            "roomJoin": true,
            "canPublish": true,
            "canSubscribe": true,
            "canPublishData": true,
        },
    });
    let payload = b64_encode(claims.to_string().as_bytes());
    let signing_input = format!("{header}.{payload}");
    let sig = hmac_prefix::<32>(secret.as_bytes(), signing_input.as_bytes());
    format!("{signing_input}.{}", b64_encode(&sig))
}

/// LiveKit room name for a Koksha room: `koksha_` + 32 hex digits of SHA-256.
pub fn livekit_room(room_id: &str) -> String {
    let digest = Sha256::digest(room_id.as_bytes());
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("koksha_{hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_secret_roundtrip() {
        let h = hash_auth_secret(b"secret");
        assert!(verify_auth_secret(b"secret", &h));
        assert!(!verify_auth_secret(b"other", &h));
        assert!(!verify_auth_secret(b"secret", "garbage"));
    }

    #[test]
    fn hmac_is_deterministic() {
        assert_eq!(
            hmac_prefix::<16>(b"k", b"bob"),
            hmac_prefix::<16>(b"k", b"bob")
        );
        assert_ne!(
            hmac_prefix::<16>(b"k", b"bob"),
            hmac_prefix::<16>(b"k", b"alice")
        );
    }

    #[test]
    fn livekit_token_is_signed_jwt() {
        let t = livekit_token("key", "secret", "u@a|DEV", "u@a", "koksha_x", 1000, 3600);
        let parts: Vec<&str> = t.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value =
            serde_json::from_slice(&b64_decode(parts[1]).expect("b64")).expect("json");
        assert_eq!(claims["iss"], "key");
        assert_eq!(claims["sub"], "u@a|DEV");
        assert_eq!(claims["exp"], 4600);
        assert_eq!(claims["video"]["room"], "koksha_x");
        let sig = hmac_prefix::<32>(b"secret", format!("{}.{}", parts[0], parts[1]).as_bytes());
        assert_eq!(parts[2], b64_encode(&sig));
        assert_eq!(livekit_room("!r@a").len(), 39);
    }
}

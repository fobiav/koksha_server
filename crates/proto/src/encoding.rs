//! Encoding of binary data and keys (spec 06 §6.1).
//!
//! Binary data is base64url without `=`. Keys are strings with an algorithm prefix:
//! `ed25519:<base64url>`.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::VerifyingKey;

/// Error of parsing an encoded value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EncodingError {
    #[error("invalid base64url")]
    Base64,
    #[error("expected the prefix \"{0}:\"")]
    Prefix(&'static str),
    #[error("wrong length: {expected} bytes needed")]
    Length { expected: usize },
    #[error("invalid ed25519 key")]
    InvalidKey,
}

pub fn b64_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64_decode(s: &str) -> Result<Vec<u8>, EncodingError> {
    URL_SAFE_NO_PAD.decode(s).map_err(|_| EncodingError::Base64)
}

/// base64url of an exact length.
pub fn b64_decode_exact<const N: usize>(s: &str) -> Result<[u8; N], EncodingError> {
    b64_decode(s)?
        .try_into()
        .map_err(|_| EncodingError::Length { expected: N })
}

const ED25519: &str = "ed25519";

/// `ed25519:<base64url>` → key.
pub fn parse_ed25519(s: &str) -> Result<VerifyingKey, EncodingError> {
    let body = s
        .strip_prefix(ED25519)
        .and_then(|r| r.strip_prefix(':'))
        .ok_or(EncodingError::Prefix(ED25519))?;
    let bytes = b64_decode_exact::<32>(body)?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| EncodingError::InvalidKey)
}

/// Key → `ed25519:<base64url>`.
pub fn format_ed25519(key: &VerifyingKey) -> String {
    format!("{ED25519}:{}", b64_encode(key.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    #[test]
    fn key_roundtrip() {
        let key = SigningKey::from_bytes(&[7; 32]).verifying_key();
        let s = format_ed25519(&key);
        assert!(s.starts_with("ed25519:"));
        assert_eq!(parse_ed25519(&s).expect("parse"), key);
    }

    #[test]
    fn rejects_wrong_prefix_and_length() {
        assert_eq!(
            parse_ed25519("x25519:AAAA"),
            Err(EncodingError::Prefix("ed25519"))
        );
        assert_eq!(
            parse_ed25519("ed25519:AAAA"),
            Err(EncodingError::Length { expected: 32 })
        );
    }
}

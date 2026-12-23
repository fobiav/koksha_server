//! Signed list of servers for registration (spec 02 §2.4, spec 10 §10.6).
//!
//! The publisher (a server with `KOKSHA_DIRECTORY=on`) checks known servers hourly and signs the
//! list with its key. A client trusts the list if the publisher's key is the seed's key from its
//! `.well-known` or is built into the client, and compares each listed server's key with that
//! server's `.well-known`.

use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};

use crate::discovery::RegistrationMode;
use crate::encoding::{EncodingError, format_ed25519, parse_ed25519};
use crate::signing::{SignatureError, sign_object, verify_object};

pub const DIRECTORY_PATH: &str = "/federation/v0/directory";
/// Value of the `type` field.
pub const DIRECTORY: &str = "directory";
/// How long a list lives after signing.
pub const DIRECTORY_TTL_MS: i64 = 7 * 24 * 3600 * 1000;
/// Largest number of servers in a list.
pub const DIRECTORY_MAX: usize = 500;

/// A server in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryEntry {
    pub domain: String,
    /// Server key at the time of the check, `ed25519:…`.
    pub server_key: String,
    pub registration: RegistrationMode,
    /// When the publisher last saw the server alive (ms).
    pub checked_at: i64,
}

/// Response of `GET /federation/v0/directory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Directory {
    #[serde(rename = "type")]
    pub kind: String,
    /// Publisher's domain.
    pub publisher: String,
    /// Publisher's key, `ed25519:…`.
    pub key: String,
    pub issued_at: i64,
    pub expires_at: i64,
    pub servers: Vec<DirectoryEntry>,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DirectoryError {
    #[error("server list: invalid fields")]
    Fields,
    #[error("server list has expired")]
    Expired,
    #[error("server list is signed with an unknown key")]
    Untrusted,
    #[error("publisher key: {0}")]
    Key(#[from] EncodingError),
    #[error("server list signature: {0}")]
    Signature(#[from] SignatureError),
}

impl Directory {
    /// Signs the list with the publisher's key.
    pub fn signed(
        publisher: &str,
        issued_at: i64,
        mut servers: Vec<DirectoryEntry>,
        key: &SigningKey,
    ) -> Result<Self, SignatureError> {
        servers.truncate(DIRECTORY_MAX);
        let mut d = Self {
            kind: DIRECTORY.into(),
            publisher: publisher.to_ascii_lowercase(),
            key: format_ed25519(&key.verifying_key()),
            issued_at,
            expires_at: issued_at + DIRECTORY_TTL_MS,
            servers,
            signature: String::new(),
        };
        d.signature = sign_object(&d, key)?;
        Ok(d)
    }

    /// Checks the fields, the term, that the publisher's key is among `trusted` (`ed25519:…`) and
    /// the signature.
    pub fn verify(&self, trusted: &[&str], now: i64) -> Result<(), DirectoryError> {
        if self.kind != DIRECTORY
            || self.servers.len() > DIRECTORY_MAX
            || self.issued_at > self.expires_at
            || self.issued_at > now + 5 * 60 * 1000
        {
            return Err(DirectoryError::Fields);
        }
        if now > self.expires_at {
            return Err(DirectoryError::Expired);
        }
        if !trusted.contains(&self.key.as_str()) {
            return Err(DirectoryError::Untrusted);
        }
        let key = parse_ed25519(&self.key)?;
        verify_object(self, &self.signature, &key)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(domain: &str) -> DirectoryEntry {
        DirectoryEntry {
            domain: domain.into(),
            server_key: "ed25519:x".into(),
            registration: RegistrationMode::Open,
            checked_at: 1,
        }
    }

    #[test]
    fn signed_list_verifies_only_with_trusted_key_and_in_time() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let d = Directory::signed("A.org", 1000, vec![entry("b.org")], &key).expect("sign");
        assert_eq!(d.publisher, "a.org");
        let k = d.key.clone();
        d.verify(&[&k], 2000).expect("ok");
        assert_eq!(
            d.verify(&["ed25519:other"], 2000),
            Err(DirectoryError::Untrusted)
        );
        assert_eq!(
            d.verify(&[&k], d.expires_at + 1),
            Err(DirectoryError::Expired)
        );

        let mut forged = d.clone();
        forged.servers.push(entry("evil.org"));
        assert!(matches!(
            forged.verify(&[&k], 2000),
            Err(DirectoryError::Signature(_))
        ));
    }
}

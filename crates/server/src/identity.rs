//! The server's own keys: the signing key (federation, `.well-known`) and the secret for fake
//! salts. Created on the first start and stored in the database.

use ed25519_dalek::{SigningKey, VerifyingKey};
use koksha_proto::encoding::{b64_decode_exact, b64_encode, format_ed25519};

use crate::crypto::random_bytes;
use crate::storage::{Storage, StorageError};

const KV_SIGNING_KEY: &str = "server.signing_key";
const KV_SECRET: &str = "server.secret";
/// Since when the signing key is valid (ms).
const KV_SIGNING_FROM: &str = "server.signing_key_from";

#[derive(Clone)]
pub struct ServerIdentity {
    signing_key: SigningKey,
    signing_from: i64,
    secret: [u8; 32],
}

impl ServerIdentity {
    /// Loads the keys from the database or creates new ones.
    pub fn load_or_create(storage: &Storage) -> Result<Self, StorageError> {
        let existed = storage.kv_get(KV_SIGNING_KEY)?.is_some();
        let signing = Self::load_or_create_bytes(storage, KV_SIGNING_KEY)?;
        if !existed {
            storage.kv_set(KV_SIGNING_FROM, &crate::clock::now_ms().to_string())?;
        }
        let signing_from = storage
            .kv_get(KV_SIGNING_FROM)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let secret = Self::load_or_create_bytes(storage, KV_SECRET)?;
        Ok(Self {
            signing_key: SigningKey::from_bytes(&signing),
            signing_from,
            secret,
        })
    }

    fn load_or_create_bytes(storage: &Storage, key: &str) -> Result<[u8; 32], StorageError> {
        if let Some(v) = storage.kv_get(key)?
            && let Ok(bytes) = b64_decode_exact::<32>(&v)
        {
            return Ok(bytes);
        }
        let bytes = random_bytes::<32>();
        storage.kv_set(key, &b64_encode(&bytes))?;
        tracing::info!(key, "new server key created");
        Ok(bytes)
    }

    /// Key for signing federation requests.
    pub fn signing_key(&self) -> &SigningKey {
        &self.signing_key
    }

    /// Since when the key is valid (for `/federation/v0/keys`).
    pub fn signing_from(&self) -> i64 {
        self.signing_from
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    /// The server's public key as `ed25519:…`.
    pub fn public_key_string(&self) -> String {
        format_ed25519(&self.verifying_key())
    }

    /// The server's secret (for the HMAC of fake salts).
    pub fn secret(&self) -> &[u8; 32] {
        &self.secret
    }
}

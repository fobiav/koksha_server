//! Registration, sign-in, sessions (spec 03 §3.1, 01 §1.4).

use serde::{Deserialize, Serialize};

use crate::user::SignedProfile;

/// Parameters of deriving a key from the password on the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    /// Always `argon2id` in version 0.
    pub alg: String,
    /// Memory, KiB.
    pub m: u32,
    /// Number of passes.
    pub t: u32,
    /// Parallelism.
    pub p: u32,
}

impl Default for KdfParams {
    /// Values from the specification: 64 MB, 3 passes, 1 thread.
    fn default() -> Self {
        Self {
            alg: "argon2id".into(),
            m: 65536,
            t: 3,
            p: 1,
        }
    }
}

impl KdfParams {
    /// Whether the parameters are at least the allowed minimum (protects from a "lightened"
    /// registration).
    pub fn is_acceptable(&self) -> bool {
        self.alg == "argon2id"
            && self.m >= 19456
            && self.t >= 2
            && self.p >= 1
            && self.m <= 1 << 20
            && self.t <= 10
    }
}

/// Encrypted copy of the identity key (XChaCha20-Poly1305 with a key from the password).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBackup {
    pub nonce: String,
    pub ciphertext: String,
}

/// A valid `device_id`: 1–64 characters `A–Z a–z 0–9 _ -`.
pub fn is_device_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A new device at registration or sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDevice {
    pub device_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreloginRequest {
    pub username: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreloginResponse {
    /// base64url, 16 bytes.
    pub salt: String,
    pub kdf: KdfParams,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<String>,
    pub salt: String,
    pub kdf: KdfParams,
    /// base64url, 32 bytes.
    pub auth_secret: String,
    pub key_backup: KeyBackup,
    pub profile: SignedProfile,
    pub device: NewDevice,
    /// Restoring from the mirror on this (backup) server (spec 09 §9.3): no invite needed, the
    /// identity key must match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<crate::migration::RestoreProof>,
}

/// Response to registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthResponse {
    pub token: String,
    /// Address `name@domain`.
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub auth_secret: String,
    pub device: NewDevice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginResponse {
    pub token: String,
    pub user: String,
    pub key_backup: KeyBackup,
    pub profile: SignedProfile,
}

/// A session (sign-in on a device).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    /// The session this request was made with.
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsResponse {
    pub sessions: Vec<SessionInfo>,
}

/// Password change: checked with the old secret; new salt, secret and key copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub auth_secret: String,
    pub new_salt: String,
    pub new_kdf: KdfParams,
    pub new_auth_secret: String,
    pub key_backup: KeyBackup,
}

/// Recovery phrase (spec 09 §9.1): a secret for the server and a key copy under the phrase key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverySetup {
    /// base64url, 32 bytes.
    pub recovery_auth: String,
    pub recovery_backup: KeyBackup,
}

/// `PUT /account/recovery`: enable, replace (`Some`) or disable (`None`) the phrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetRecoveryRequest {
    /// Current password.
    pub auth_secret: String,
    pub recovery: Option<RecoverySetup>,
}

/// `POST /auth/recover/begin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverBeginRequest {
    pub username: String,
    pub recovery_auth: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverBeginResponse {
    pub recovery_backup: KeyBackup,
}

/// `POST /auth/recover`: a new password by the phrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverRequest {
    pub username: String,
    pub recovery_auth: String,
    pub new_salt: String,
    pub new_kdf: KdfParams,
    pub new_auth_secret: String,
    pub key_backup: KeyBackup,
    pub device: NewDevice,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_kdf_is_acceptable_and_weak_is_not() {
        assert!(KdfParams::default().is_acceptable());
        assert!(
            !KdfParams {
                m: 1024,
                ..KdfParams::default()
            }
            .is_acceptable()
        );
        assert!(
            !KdfParams {
                alg: "pbkdf2".into(),
                ..KdfParams::default()
            }
            .is_acceptable()
        );
    }
}

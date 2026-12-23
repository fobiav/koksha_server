//! Moving an account (spec 09 §9.4).

use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};

use crate::encoding::{EncodingError, parse_ed25519};
use crate::signing::{SignatureError, sign_object, verify_object};
use crate::user::split_address;

/// Value of the `type` field of a move record.
pub const MOVED: &str = "moved";

/// "I have moved from `from` to `to`", signed with the identity key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveRecord {
    #[serde(rename = "type")]
    pub kind: String,
    pub from: String,
    pub to: String,
    /// Identity key, `ed25519:…`: the same for both addresses.
    pub identity_key: String,
    /// When signed (ms). A newer record for the same `from` replaces an older one.
    pub at: i64,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MoveError {
    #[error("move record: invalid fields")]
    Fields,
    #[error("identity key: {0}")]
    Key(#[from] EncodingError),
    #[error("move record signature: {0}")]
    Signature(#[from] SignatureError),
}

impl MoveRecord {
    /// A new record signed with the identity key (in the client and in tests).
    pub fn signed(
        from: &str,
        to: &str,
        at: i64,
        identity: &SigningKey,
    ) -> Result<Self, SignatureError> {
        let mut r = Self {
            kind: MOVED.into(),
            from: from.to_ascii_lowercase(),
            to: to.to_ascii_lowercase(),
            identity_key: crate::encoding::format_ed25519(&identity.verifying_key()),
            at,
            signature: String::new(),
        };
        r.signature = sign_object(&r, identity)?;
        Ok(r)
    }

    /// Checks the fields and the signature with the key from the record itself. That the key
    /// matches the one known for `from` is checked by the recipient.
    pub fn verify(&self) -> Result<(), MoveError> {
        let ok = self.kind == MOVED
            && split_address(&self.from).is_some()
            && split_address(&self.to).is_some()
            && self.from != self.to
            && self.from == self.from.to_ascii_lowercase()
            && self.to == self.to.to_ascii_lowercase();
        if !ok {
            return Err(MoveError::Fields);
        }
        let key = parse_ed25519(&self.identity_key)?;
        verify_object(self, &self.signature, &key)?;
        Ok(())
    }
}

/// `PUT /account/moved_from` and `PUT /account/moved`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedRequest {
    pub record: MoveRecord,
}

/// `POST /account/announce_move`: whom to send the record to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnounceMoveRequest {
    pub record: MoveRecord,
    /// Addresses of contacts, chat partners and group members (up to 5000).
    pub notify: Vec<String>,
}

/// Account mirror on the backup server (spec 09 §9.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mirror {
    pub user: String,
    pub identity_key: String,
    pub salt: String,
    pub kdf: crate::auth::KdfParams,
    /// Argon2id of `auth_secret`, the same as the home server stores.
    pub auth_hash: String,
    pub key_backup: crate::auth::KeyBackup,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<MirrorRecovery>,
    pub profile: crate::user::SignedProfile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<crate::account::AccountBackup>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorRecovery {
    pub auth_hash: String,
    pub recovery_backup: crate::auth::KeyBackup,
}

/// `POST /auth/restore/prelogin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorePreloginRequest {
    /// Old address `name@domain`.
    pub user: String,
}

/// How a person proves the account is theirs: by the password or the phrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreProof {
    /// Old address.
    #[serde(alias = "from")]
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_auth: Option<String>,
}

/// Response of `POST /auth/restore/begin`: a key copy under the password or the phrase and a copy
/// of account data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreBeginResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_backup: Option<crate::auth::KeyBackup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_backup: Option<crate::auth::KeyBackup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<crate::account::AccountBackup>,
    /// Profile of the old address (name, avatar).
    pub profile: crate::user::SignedProfile,
}

/// Largest mirror (JSON), bytes.
pub const MIRROR_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Largest number of addresses in `announce_move`.
pub const ANNOUNCE_MAX: usize = 5000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_record_verifies_and_tamper_fails() {
        let key = SigningKey::from_bytes(&[3; 32]);
        let r = MoveRecord::signed("a@old.example", "a@new.example", 1, &key).expect("sign");
        r.verify().expect("valid");
        let mut forged = r.clone();
        forged.to = "evil@new.example".into();
        assert!(forged.verify().is_err());
        let same = MoveRecord::signed("a@x.example", "a@x.example", 1, &key).expect("sign");
        assert!(matches!(same.verify(), Err(MoveError::Fields)));
        let json = serde_json::to_value(&r).expect("json");
        assert_eq!(json["type"], "moved");
    }
}

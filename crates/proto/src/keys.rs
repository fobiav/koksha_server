//! Device encryption keys, to-device messages, room key backup (spec 03 §3.6, 05).

use std::collections::BTreeMap;

use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::signing::{SignatureError, verify_object};

/// How many one-time keys can be uploaded at once.
pub const ONE_TIME_UPLOAD_MAX: usize = 100;
/// How many one-time keys the server keeps per device.
pub const ONE_TIME_STORE_MAX: u32 = 200;
/// Below this stock the server sends `keys_low`.
pub const ONE_TIME_LOW: u32 = 10;
/// Largest to-device message (bytes of JSON).
pub const TO_DEVICE_MAX_BYTES: usize = 64 * 1024;
/// Largest room key backup (bytes of JSON).
pub const KEY_BACKUP_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Recipient "all devices of the user" in `to-device`.
pub const ALL_DEVICES: &str = "*";

/// Device keys for Olm, signed with its signing key from the profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceKeys {
    pub user: String,
    pub device_id: String,
    /// `curve25519:…`: Olm identity key.
    pub curve25519: String,
    /// `ed25519:…`: Olm signing key.
    pub ed25519: String,
    pub signature: String,
}

impl DeviceKeys {
    /// Checks the signature with the device's signing key (from the user's profile).
    pub fn verify(&self, device_signing_key: &VerifyingKey) -> Result<(), SignatureError> {
        verify_object(self, &self.signature, device_signing_key)
    }
}

/// A one-time (or fallback) key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneTimeKey {
    pub key_id: String,
    /// `curve25519:…`.
    pub key: String,
}

/// `POST /keys/one-time`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneTimeKeysUpload {
    #[serde(default)]
    pub keys: Vec<OneTimeKey>,
    /// A fallback key: given out when one-time keys are over, not deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<OneTimeKey>,
}

/// Response of `POST /keys/one-time`: how many one-time keys the device has on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneTimeKeysCount {
    pub count: u32,
}

/// `POST /keys/query`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysQueryRequest {
    pub users: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysQueryResponse {
    /// Address → keys of all its devices. Unknown addresses are absent.
    pub devices: BTreeMap<String, Vec<DeviceKeys>>,
}

/// `POST /keys/claim`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysClaimRequest {
    /// Address → devices.
    pub devices: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysClaimResponse {
    /// Address → device → key. Devices without keys are skipped.
    pub keys: BTreeMap<String, BTreeMap<String, OneTimeKey>>,
}

/// `PUT /to-device/{txn_id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToDeviceRequest {
    /// Address → device (or `*`) → content (encrypted with Olm).
    pub messages: BTreeMap<String, BTreeMap<String, Value>>,
}

/// Room key backup encrypted with `backup_key` (spec 05 §5.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBackupBlob {
    /// Grows with every write; a write with a version not above the current one is rejected.
    pub version: i64,
    pub algorithm: String,
    /// base64url of the ciphertext.
    pub data: String,
}

//! Signatures of JSON objects (spec 06 §6.1, 01 §1.5).
//!
//! What is signed is the canonical JSON of the object without the `signature` field: keys sorted,
//! no spaces. Values in the protocol are strings, integers, booleans, arrays and objects, so
//! sorting keys is enough to match JCS (RFC 8785).
//!
//! The same code signs in the client and verifies on the server.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::Serialize;
use serde_json::Value;

use crate::encoding::{EncodingError, b64_decode_exact, b64_encode};

/// Name of the signature field.
pub const SIGNATURE_FIELD: &str = "signature";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignatureError {
    #[error("the object cannot be represented as a JSON object")]
    NotAnObject,
    #[error("no signature")]
    Missing,
    #[error("signature: {0}")]
    Encoding(#[from] EncodingError),
    #[error("the signature does not match")]
    Invalid,
}

/// Canonical JSON of a value: object keys sorted, no spaces.
pub fn canonical_json(value: &Value) -> String {
    // serde_json without `preserve_order` keeps objects in a BTreeMap, so keys are already sorted,
    // and compact output adds no spaces.
    value.to_string()
}

/// Bytes to sign: canonical JSON of the object without the `signature` field.
pub fn signing_payload<T: Serialize>(object: &T) -> Result<Vec<u8>, SignatureError> {
    let mut v = serde_json::to_value(object).map_err(|_| SignatureError::NotAnObject)?;
    let map = v.as_object_mut().ok_or(SignatureError::NotAnObject)?;
    map.remove(SIGNATURE_FIELD);
    Ok(canonical_json(&v).into_bytes())
}

/// Signature of an object (base64url), on the key owner's side.
pub fn sign_object<T: Serialize>(object: &T, key: &SigningKey) -> Result<String, SignatureError> {
    let payload = signing_payload(object)?;
    Ok(b64_encode(&key.sign(&payload).to_bytes()))
}

/// Verification of an object's signature.
pub fn verify_object<T: Serialize>(
    object: &T,
    signature: &str,
    key: &VerifyingKey,
) -> Result<(), SignatureError> {
    if signature.is_empty() {
        return Err(SignatureError::Missing);
    }
    let sig = Signature::from_bytes(&b64_decode_exact::<64>(signature)?);
    let payload = signing_payload(object)?;
    key.verify(&payload, &sig)
        .map_err(|_| SignatureError::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_sorts_keys() {
        let v = json!({"b": 1, "a": {"d": [1, 2], "c": "x"}});
        assert_eq!(canonical_json(&v), r#"{"a":{"c":"x","d":[1,2]},"b":1}"#);
    }

    #[test]
    fn sign_verify_ignores_signature_field() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let mut obj = json!({"user": "a@b", "n": 1, "signature": ""});
        let sig = sign_object(&obj, &key).expect("sign");
        obj["signature"] = json!(sig.clone());
        verify_object(&obj, &sig, &key.verifying_key()).expect("verify");

        obj["n"] = json!(2);
        assert_eq!(
            verify_object(&obj, &sig, &key.verifying_key()),
            Err(SignatureError::Invalid)
        );
    }
}

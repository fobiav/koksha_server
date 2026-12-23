//! Files (spec 03 §3.5, 05 §5.7). The server stores only ciphertext.

use serde::{Deserialize, Serialize};

/// Scheme of a file address: `koksha-file://<domain>/<id>`.
pub const FILE_URI_SCHEME: &str = "koksha-file://";

/// Response of `POST /files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadResponse {
    /// `koksha-file://<domain>/<id>`, where `id` is the SHA-256 of the ciphertext (hex).
    pub uri: String,
    pub size: u64,
}

/// One own uploaded file in `GET /files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MyFile {
    pub uri: String,
    pub size: u64,
    /// When uploaded, ms.
    pub created_at: i64,
}

/// Response of `GET /files`: own uploads, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MyFiles {
    pub files: Vec<MyFile>,
    /// Bytes used in total.
    pub used: u64,
    /// How much may be used; `None` — no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<u64>,
}

/// File address.
pub fn file_uri(domain: &str, id: &str) -> String {
    format!("{FILE_URI_SCHEME}{domain}/{id}")
}

/// Splits `koksha-file://<domain>/<id>` into the domain and the id.
pub fn parse_file_uri(uri: &str) -> Option<(&str, &str)> {
    let (domain, id) = uri.strip_prefix(FILE_URI_SCHEME)?.split_once('/')?;
    (!domain.is_empty() && is_file_id(id)).then_some((domain, id))
}

/// A file `id` is 64 lowercase hex digits (SHA-256).
pub fn is_file_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_roundtrip() {
        let id = "a".repeat(64);
        let uri = file_uri("koksha.space", &id);
        assert_eq!(parse_file_uri(&uri), Some(("koksha.space", id.as_str())));
        assert_eq!(parse_file_uri("koksha-file://x/ABC"), None);
        assert_eq!(parse_file_uri("https://x/aaa"), None);
    }
}

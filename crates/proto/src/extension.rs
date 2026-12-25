//! The catalogue of extensions (spec 03 §3.13).
//!
//! The server only keeps files. What can be installed and by whom it may be updated is decided by
//! signatures: the owner signs versions and the list of helpers, a helper signs versions. The same
//! checks run on the server and in the client, so a server cannot replace the code.

use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::encoding::{EncodingError, format_ed25519, parse_ed25519};
use crate::signing::{SignatureError, sign_object, verify_object};
use crate::user::split_address;

/// The file of an extension.
pub const EXTENSION_SOURCE_MAX: usize = 1 << 20;
/// The card of an extension in the list.
pub const EXTENSION_CARD_MAX: usize = 16 << 10;
/// Published by one person.
pub const EXTENSIONS_PER_USER: usize = 50;
pub const EXTENSION_HELPERS_MAX: usize = 20;

pub const EXTENSION: &str = "extension";
pub const EXTENSION_TEAM: &str = "extension_team";

const OPENING: &str = "/* koksha-extension";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExtensionError {
    #[error("extension record: invalid fields")]
    Fields,
    #[error("identity key: {0}")]
    Key(#[from] EncodingError),
    #[error("extension signature: {0}")]
    Signature(#[from] SignatureError),
    #[error("signed by someone who may not update this extension")]
    Stranger,
    #[error("the file does not match the record")]
    File,
    #[error("the file has no header of an extension")]
    Header,
}

/// `name` of an extension: 2-40 characters `a-z`, `0-9`, `-`, not beginning with `-`.
pub fn is_extension_name(s: &str) -> bool {
    (2..=40).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
}

/// `1.2.3` as numbers.
pub fn extension_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut parts = v.split('.').map(|p| {
        let digits = !p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| p.parse().ok()).flatten()
    });
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

fn is_lower_address(a: &str) -> bool {
    split_address(a).is_some() && a == a.to_ascii_lowercase()
}

/// "This file is version `version` of the extension `name` by `owner`", signed by the owner or a
/// helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionRecord {
    #[serde(rename = "type")]
    pub kind: String,
    /// Address of the person it belongs to.
    pub owner: String,
    pub name: String,
    pub version: String,
    /// SHA-256 of the file, hex.
    pub sha256: String,
    pub size: u64,
    /// When signed, ms.
    pub at: i64,
    /// Address of whoever has published this version.
    pub signer: String,
    /// The signer's identity key, `ed25519:…`.
    pub identity_key: String,
    pub signature: String,
}

/// What a new [`ExtensionRecord`] is made of.
pub struct NewVersion<'a> {
    pub owner: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub sha256: &'a str,
    pub size: u64,
    pub at: i64,
}

impl ExtensionRecord {
    pub fn signed(v: &NewVersion, signer: &str, key: &SigningKey) -> Result<Self, SignatureError> {
        let mut r = Self {
            kind: EXTENSION.into(),
            owner: v.owner.to_owned(),
            name: v.name.to_owned(),
            version: v.version.to_owned(),
            sha256: v.sha256.to_owned(),
            size: v.size,
            at: v.at,
            signer: signer.to_owned(),
            identity_key: format_ed25519(&key.verifying_key()),
            signature: String::new(),
        };
        r.signature = sign_object(&r, key)?;
        Ok(r)
    }

    /// Checks that whoever signed it may publish versions: the owner themselves (`owner_key` is
    /// their identity key) or someone from the list signed by the owner.
    pub fn verify(
        &self,
        owner_key: &str,
        team: Option<&ExtensionTeam>,
    ) -> Result<(), ExtensionError> {
        let ok = self.kind == EXTENSION
            && is_lower_address(&self.owner)
            && is_lower_address(&self.signer)
            && is_extension_name(&self.name)
            && extension_version(&self.version).is_some()
            && crate::files::is_file_id(&self.sha256)
            && (1..=EXTENSION_SOURCE_MAX as u64).contains(&self.size);
        if !ok {
            return Err(ExtensionError::Fields);
        }
        verify_object(self, &self.signature, &parse_ed25519(&self.identity_key)?)?;
        if self.signer == self.owner {
            return if self.identity_key == owner_key {
                Ok(())
            } else {
                Err(ExtensionError::Stranger)
            };
        }
        let team = team.ok_or(ExtensionError::Stranger)?;
        team.verify(owner_key)?;
        let helper = team.owner == self.owner
            && team.name == self.name
            && team
                .helpers
                .iter()
                .any(|h| h.user == self.signer && h.identity_key == self.identity_key);
        if helper {
            Ok(())
        } else {
            Err(ExtensionError::Stranger)
        }
    }

    /// Whether these bytes are what was signed. `sha256` is counted by the caller.
    pub fn verify_file(&self, sha256: &str, size: usize) -> Result<(), ExtensionError> {
        if self.sha256 == sha256 && self.size == size as u64 {
            Ok(())
        } else {
            Err(ExtensionError::File)
        }
    }
}

/// Someone who may publish new versions besides the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionHelper {
    pub user: String,
    pub identity_key: String,
}

/// The list of helpers of one extension, signed by its owner. A newer list replaces the older one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionTeam {
    #[serde(rename = "type")]
    pub kind: String,
    pub owner: String,
    pub name: String,
    pub helpers: Vec<ExtensionHelper>,
    pub at: i64,
    pub signature: String,
}

impl ExtensionTeam {
    pub fn signed(
        owner: &str,
        name: &str,
        helpers: Vec<ExtensionHelper>,
        at: i64,
        key: &SigningKey,
    ) -> Result<Self, SignatureError> {
        let mut t = Self {
            kind: EXTENSION_TEAM.into(),
            owner: owner.to_owned(),
            name: name.to_owned(),
            helpers,
            at,
            signature: String::new(),
        };
        t.signature = sign_object(&t, key)?;
        Ok(t)
    }

    pub fn verify(&self, owner_key: &str) -> Result<(), ExtensionError> {
        let ok = self.kind == EXTENSION_TEAM
            && is_lower_address(&self.owner)
            && is_extension_name(&self.name)
            && self.helpers.len() <= EXTENSION_HELPERS_MAX
            && self
                .helpers
                .iter()
                .all(|h| is_lower_address(&h.user) && parse_ed25519(&h.identity_key).is_ok());
        if !ok {
            return Err(ExtensionError::Fields);
        }
        verify_object(self, &self.signature, &parse_ed25519(owner_key)?)?;
        Ok(())
    }
}

/// One extension in the catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueEntry {
    pub record: ExtensionRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<ExtensionTeam>,
    /// `name`, `description`, `icon`, `permissions` and `hosts` of the header, to show in the list.
    /// The client reads the header of the file itself before asking the person.
    #[serde(default)]
    pub card: Value,
    /// Taken away by a server administrator: not installed any more and turned off where it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
}

/// Response of `GET /extensions` and `GET /federation/v0/extensions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalogue {
    pub extensions: Vec<CatalogueEntry>,
}

/// Response of `GET /extensions/{owner}/{name}/source`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionFile {
    pub entry: CatalogueEntry,
    pub source: String,
}

/// `PUT /extensions/{owner}/{name}`: the first version or a new one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishExtension {
    pub record: ExtensionRecord,
    pub source: String,
}

/// `PUT /extensions/{owner}/{name}/team`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetExtensionTeam {
    pub team: ExtensionTeam,
}

/// The JSON header of a file: from the first line to the end of the comment.
pub fn extension_header(source: &str) -> Result<Value, ExtensionError> {
    let header = source
        .trim_start_matches('\u{feff}')
        .trim_start()
        .strip_prefix(OPENING)
        .and_then(|s| s.split_once("*/"))
        .map(|(h, _)| h)
        .ok_or(ExtensionError::Header)?;
    serde_json::from_str(header).map_err(|_| ExtensionError::Header)
}

/// What the list shows of a file; checks that the header says the same as the record.
pub fn extension_card(source: &str, record: &ExtensionRecord) -> Result<Value, ExtensionError> {
    let header = extension_header(source)?;
    if header["id"] != record.name.as_str() || header["version"] != record.version.as_str() {
        return Err(ExtensionError::Header);
    }
    let card: serde_json::Map<String, Value> =
        ["name", "description", "icon", "permissions", "hosts"]
            .into_iter()
            .filter_map(|k| Some((k.to_owned(), header.get(k)?.clone())))
            .collect();
    let card = Value::Object(card);
    if card.to_string().len() > EXTENSION_CARD_MAX {
        return Err(ExtensionError::Header);
    }
    Ok(card)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "anna@a.test";
    const HELPER: &str = "bob@b.test";

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn public(n: u8) -> String {
        format_ed25519(&key(n).verifying_key())
    }

    fn record(signer: &str, k: u8) -> ExtensionRecord {
        let sha = "a".repeat(64);
        let v = NewVersion {
            owner: OWNER,
            name: "clown",
            version: "1.0.0",
            sha256: &sha,
            size: 10,
            at: 1,
        };
        ExtensionRecord::signed(&v, signer, &key(k)).expect("signs")
    }

    fn team(helper_key: u8, signed_by: u8) -> ExtensionTeam {
        let helpers = vec![ExtensionHelper {
            user: HELPER.into(),
            identity_key: public(helper_key),
        }];
        ExtensionTeam::signed(OWNER, "clown", helpers, 1, &key(signed_by)).expect("signs")
    }

    #[test]
    fn only_the_owner_and_appointed_helpers() {
        assert_eq!(record(OWNER, 1).verify(&public(1), None), Ok(()));
        // The key of someone else under the owner's address.
        assert_eq!(
            record(OWNER, 3).verify(&public(1), None),
            Err(ExtensionError::Stranger)
        );
        let by_helper = record(HELPER, 2);
        assert!(by_helper.verify(&public(1), None).is_err());
        assert_eq!(by_helper.verify(&public(1), Some(&team(2, 1))), Ok(()));
        // Another key of the helper, a list not from the owner.
        assert!(by_helper.verify(&public(1), Some(&team(3, 1))).is_err());
        assert!(by_helper.verify(&public(1), Some(&team(2, 2))).is_err());
        let mut other = team(2, 1);
        other.name = "other".into();
        assert!(by_helper.verify(&public(1), Some(&other)).is_err());
    }

    #[test]
    fn a_changed_record_is_refused() {
        let mut r = record(OWNER, 1);
        r.version = "2.0.0".into();
        assert!(r.verify(&public(1), None).is_err());
        assert!(record(OWNER, 1).verify_file(&"b".repeat(64), 10).is_err());
    }

    #[test]
    fn a_card_repeats_the_header() {
        let file = |version: &str| {
            format!(
                "/* koksha-extension\n{{\"id\": \"clown\", \"version\": \"{version}\", \
                 \"name\": \"Clown\", \"settings\": [], \"hosts\": [\"a.b\"]}}\n*/\ncode"
            )
        };
        let card = extension_card(&file("1.0.0"), &record(OWNER, 1)).expect("reads");
        assert_eq!(card, serde_json::json!({"name": "Clown", "hosts": ["a.b"]}));
        assert!(extension_card(&file("1.0.1"), &record(OWNER, 1)).is_err());
        assert!(extension_card("alert(1)", &record(OWNER, 1)).is_err());
    }
}

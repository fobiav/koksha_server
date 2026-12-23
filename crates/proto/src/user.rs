//! User addresses and the signed profile (spec 01 §1.2, §1.5).

use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};

use crate::encoding::{EncodingError, parse_ed25519};
use crate::signing::{SignatureError, sign_object, verify_object};

/// Minimum and maximum username length.
pub const USERNAME_LEN: std::ops::RangeInclusive<usize> = 3..=32;

/// Checks a username by the rules of §1.2 and lowercases it.
pub fn normalize_username(input: &str) -> Option<String> {
    let name = input.trim().to_ascii_lowercase();
    let ok_len = USERNAME_LEN.contains(&name.len());
    let mut chars = name.chars();
    let ok_first = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let ok_rest = name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'));
    (ok_len && ok_first && ok_rest).then_some(name)
}

/// Address `name@domain`.
pub fn address(username: &str, domain: &str) -> String {
    format!("{username}@{domain}")
}

/// Splits an address into the name and the domain.
pub fn split_address(address: &str) -> Option<(&str, &str)> {
    let (name, domain) = address.split_once('@')?;
    (!name.is_empty() && !domain.is_empty() && !domain.contains('@')).then_some((name, domain))
}

/// A device in a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDevice {
    pub device_id: String,
    /// Device signing key, `ed25519:…`.
    pub signing_key: String,
    pub name: String,
}

/// Public card of a user signed with their identity key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedProfile {
    pub user: String,
    /// Identity key, `ed25519:…`.
    pub identity_key: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// Birthday `MM-DD` without a year; absent — not shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birthday: Option<String>,
    /// Name color `#rrggbb`; absent — derived from the address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Asks not to show common groups and spaces to others.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_common: bool,
    pub devices: Vec<ProfileDevice>,
    pub updated_at: i64,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("identity key: {0}")]
    Key(#[from] EncodingError),
    #[error("profile signature: {0}")]
    Signature(#[from] SignatureError),
    #[error("display name: 1 to 64 characters")]
    DisplayName,
    #[error("birthday: MM-DD expected")]
    Birthday,
    #[error("name color: #rrggbb expected")]
    Color,
}

/// A `#rrggbb` color.
pub fn is_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// Checks a birthday `MM-DD` (February 29 is allowed).
pub fn is_birthday(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 5
        || b[2] != b'-'
        || !s[..2]
            .bytes()
            .chain(s[3..].bytes())
            .all(|c| c.is_ascii_digit())
    {
        return false;
    }
    let (Ok(m), Ok(d)) = (s[..2].parse::<u32>(), s[3..].parse::<u32>()) else {
        return false;
    };
    let max = match m {
        2 => 29,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return false,
    };
    (1..=max).contains(&d)
}

impl SignedProfile {
    /// Checks the signature with the identity key from the profile itself and the basic fields.
    pub fn verify(&self) -> Result<(), ProfileError> {
        let n = self.display_name.trim().chars().count();
        if n == 0 || n > 64 {
            return Err(ProfileError::DisplayName);
        }
        if self.birthday.as_deref().is_some_and(|b| !is_birthday(b)) {
            return Err(ProfileError::Birthday);
        }
        if self.color.as_deref().is_some_and(|c| !is_color(c)) {
            return Err(ProfileError::Color);
        }
        for d in &self.devices {
            parse_ed25519(&d.signing_key)?;
        }
        let key = parse_ed25519(&self.identity_key)?;
        verify_object(self, &self.signature, &key)?;
        Ok(())
    }

    /// Signs the profile (in the client and in tests).
    pub fn sign(mut self, identity: &SigningKey) -> Result<Self, SignatureError> {
        self.signature = String::new();
        self.signature = sign_object(&self, identity)?;
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::format_ed25519;

    fn profile(key: &SigningKey) -> SignedProfile {
        SignedProfile {
            user: "sergey@example.org".into(),
            identity_key: format_ed25519(&key.verifying_key()),
            display_name: "Alex".into(),
            avatar: None,
            birthday: None,
            color: None,
            hide_common: false,
            devices: vec![ProfileDevice {
                device_id: "DEV_1".into(),
                signing_key: format_ed25519(&SigningKey::from_bytes(&[2; 32]).verifying_key()),
                name: "Windows".into(),
            }],
            updated_at: 1,
            signature: String::new(),
        }
    }

    #[test]
    fn username_rules() {
        assert_eq!(
            normalize_username(" Sergey.K ").as_deref(),
            Some("sergey.k")
        );
        assert_eq!(normalize_username("ab"), None);
        assert_eq!(normalize_username("_abc"), None);
        assert_eq!(normalize_username("ñame"), None);
        assert_eq!(normalize_username("a b c"), None);
    }

    #[test]
    fn birthday_format() {
        assert!(is_birthday("02-29") && is_birthday("12-31") && is_birthday("01-01"));
        assert!(!is_birthday("02-30") && !is_birthday("13-01") && !is_birthday("00-10"));
        assert!(!is_birthday("1-01") && !is_birthday("01/01") && !is_birthday("+1-01"));
        let key = SigningKey::from_bytes(&[1; 32]);
        let mut p = profile(&key);
        p.birthday = Some("04-31".into());
        let p = p.sign(&key).expect("sign");
        assert!(matches!(p.verify(), Err(ProfileError::Birthday)));
        assert!(is_color("#5a9BD4") && !is_color("#5a9b") && !is_color("5a9bd4#"));
    }

    #[test]
    fn address_split() {
        assert_eq!(split_address("a@b.org"), Some(("a", "b.org")));
        assert_eq!(split_address("a@"), None);
        assert_eq!(split_address("a@b@c"), None);
    }

    #[test]
    fn signed_profile_verifies_and_detects_tampering() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let mut p = profile(&key).sign(&key).expect("sign");
        p.verify().expect("valid");
        p.display_name = "Not Alex".into();
        assert!(matches!(
            p.verify(),
            Err(ProfileError::Signature(SignatureError::Invalid))
        ));
    }
}

//! Contacts, contact requests, blocks, search (spec 03 §3.2).

use serde::{Deserialize, Serialize};

use crate::user::SignedProfile;

/// Longest note in a contact request (characters).
pub const NOTE_MAX_CHARS: usize = 250;

/// A contact: address and when added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    pub user: String,
    pub added_at: i64,
}

/// A contact request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactRequest {
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: i64,
}

/// Response of `GET /contacts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactsResponse {
    pub contacts: Vec<Contact>,
    pub incoming: Vec<ContactRequest>,
    pub outgoing: Vec<ContactRequest>,
    /// Blocked addresses.
    pub blocked: Vec<String>,
}

/// `POST /contacts/requests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewContactRequest {
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Personal invite code of `to`: makes you contacts at once, without an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Personal invite: `GET|POST /account/invite`. The code works both for registration
/// (`RegisterRequest::invite`) and for a contact request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalInvite {
    pub code: String,
}

/// What became of a contact request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactRequestOutcome {
    /// The request waits for an answer.
    Pending,
    /// You are contacts already (or now), for example a counter-request was accepted at once.
    Accepted,
}

/// Response of `POST /contacts/requests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewContactResponse {
    pub outcome: ContactRequestOutcome,
}

/// Response of `GET /users/search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSearchResponse {
    pub users: Vec<SignedProfile>,
}

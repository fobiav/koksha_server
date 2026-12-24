//! One error format for the client API and federation.
//!
//! Every API error comes as `{"code": "...", "message": "..."}`. The client decides what to show by
//! `code`; `message` is for logs and debugging.

use serde::{Deserialize, Serialize};

/// Machine-readable kind of error. The server derives the HTTP status from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Invalid input.
    BadRequest,
    /// Authorization is needed or the token is invalid.
    Unauthorized,
    /// Authorized, but the access policy forbids the action.
    Forbidden,
    /// The object is not found (or hidden by the policy).
    NotFound,
    /// Conflict: the name is taken, the object already exists.
    Conflict,
    /// Too many requests.
    RateLimited,
    /// Internal server error.
    Internal,
    /// Another server that is needed is unavailable or answered with an error (federation).
    Unavailable,
    /// The account has moved (spec 09 §9.4; the move record is in `moved`) or is deleted (§9.5).
    Gone,
}

/// Body of an error response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    /// For `gone`: the signed move record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved: Option<Box<crate::migration::MoveRecord>>,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            moved: None,
        }
    }

    /// `gone` with a move record.
    pub fn gone(record: crate::migration::MoveRecord) -> Self {
        Self {
            code: ErrorCode::Gone,
            message: format!("the account has moved to {}", record.to),
            moved: Some(Box::new(record)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_json_shape() {
        let e = ApiError::new(ErrorCode::NotFound, "no such chat");
        let json = serde_json::to_value(&e).expect("serialize");
        assert_eq!(json["code"], "not_found");
        assert_eq!(json["message"], "no such chat");
    }
}

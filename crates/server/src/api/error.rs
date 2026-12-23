//! Turning errors into HTTP responses of one format (`koksha_proto::ApiError`).

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use koksha_proto::{ApiError, ErrorCode};

use crate::storage::StorageError;

/// Result of a handler.
pub type ApiResult<T> = Result<T, AppError>;

/// Handler error: an answer to the client, a rate limit or an internal error (details only in the
/// log).
#[derive(Debug)]
pub enum AppError {
    Api(ApiError),
    /// Too often; try again in this many seconds.
    RateLimited(u64),
    Internal(String),
}

impl AppError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::Api(ApiError::new(ErrorCode::BadRequest, message))
    }
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::Api(ApiError::new(ErrorCode::Unauthorized, message))
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::Api(ApiError::new(ErrorCode::Forbidden, message))
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::Api(ApiError::new(ErrorCode::NotFound, message))
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Api(ApiError::new(ErrorCode::Conflict, message))
    }
}

impl From<ApiError> for AppError {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl From<StorageError> for AppError {
    fn from(e: StorageError) -> Self {
        Self::Internal(e.to_string())
    }
}

impl From<crate::policy::PolicyError> for AppError {
    fn from(e: crate::policy::PolicyError) -> Self {
        match e {
            crate::policy::PolicyError::Denied(e) => Self::Api(e),
            crate::policy::PolicyError::Storage(e) => e.into(),
        }
    }
}

impl From<crate::federation::FedError> for AppError {
    fn from(e: crate::federation::FedError) -> Self {
        Self::Api(e.into_api())
    }
}

impl From<tokio::task::JoinError> for AppError {
    fn from(e: tokio::task::JoinError) -> Self {
        Self::Internal(format!("background task: {e}"))
    }
}

/// The HTTP status of every error code is defined only here.
fn status_of(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::BadRequest => StatusCode::BAD_REQUEST,
        ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
        ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::Conflict => StatusCode::CONFLICT,
        ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        ErrorCode::Unavailable => StatusCode::BAD_GATEWAY,
        ErrorCode::Gone => StatusCode::GONE,
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (body, retry_after) = match self {
            Self::Api(e) => (e, None),
            Self::RateLimited(secs) => (
                ApiError::new(ErrorCode::RateLimited, "too many attempts"),
                Some(secs),
            ),
            Self::Internal(detail) => {
                tracing::error!(%detail, "internal error");
                (
                    ApiError::new(ErrorCode::Internal, "internal server error"),
                    None,
                )
            }
        };
        let mut res = (status_of(body.code), Json(body)).into_response();
        if let Some(secs) = retry_after
            && let Ok(v) = HeaderValue::from_str(&secs.to_string())
        {
            res.headers_mut().insert(header::RETRY_AFTER, v);
        }
        res
    }
}

/// Answer to an unknown path.
pub async fn not_found() -> AppError {
    AppError::not_found("no such path")
}

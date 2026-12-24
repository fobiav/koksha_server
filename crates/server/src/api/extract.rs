//! Extracting request input, the same for all handlers:
//! - [`ApiJson`]: a JSON body; a parsing error is returned in the protocol's format;
//! - [`CurrentUser`]: the user signed in with the `Authorization: Bearer` token;
//! - [`Signed`]: a request of another server with a verified signature (federation).

use axum::extract::{FromRequest, FromRequestParts, OriginalUri, Request};
use axum::http::header;
use axum::http::request::Parts;
use serde::de::DeserializeOwned;

use super::AppError;
use crate::AppState;
use crate::client_ip::ClientIp;
use crate::clock::now_ms;
use crate::crypto::sha256_b64;
use crate::federation::Federation;
use crate::policy::UserCtx;
use crate::ratelimit;

/// A JSON request body.
pub struct ApiJson<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for ApiJson<T> {
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(v)) => Ok(Self(v)),
            Err(e) => Err(AppError::bad_request(e.body_text())),
        }
    }
}

/// A request of another server: the sender's domain and the body (JSON; empty is `null`). The
/// signature is checked before parsing the body (spec 04 §4.1).
pub struct Signed<T> {
    pub origin: String,
    pub body: T,
}

impl<T: DeserializeOwned> FromRequest<AppState> for Signed<T> {
    type Rejection = AppError;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        let (parts, body) = req.into_parts();
        // Inside a nested router `uri` has no prefix, while the full path is signed.
        let uri = parts
            .extensions
            .get::<OriginalUri>()
            .map_or_else(|| parts.uri.clone(), |u| u.0.clone());
        let path_and_query = uri.path_and_query().map_or("/", |p| p.as_str());
        let ip = ClientIp::of(&parts.extensions);
        // Before reading the body: the sender is not known yet, only its address.
        let _place = match ip {
            Some(ip) => {
                let key = format!("fed-ip:{ip}");
                state
                    .limits
                    .hit(&key, ratelimit::FEDERATION_ADDRESS)
                    .map_err(AppError::RateLimited)?;
                Some(
                    state
                        .limits
                        .hold(&key, ratelimit::FEDERATION_AT_ONCE)
                        .ok_or(AppError::RateLimited(1))?,
                )
            }
            None => None,
        };
        let bytes = axum::body::to_bytes(body, FED_BODY_LIMIT)
            .await
            .map_err(|_| AppError::bad_request("the request body is too large"))?;
        if let (Some(ip), Some(origin)) = (ip, Federation::claimed_origin(&parts.headers))
            && !state.federation.knows(&origin)
        {
            state
                .limits
                .hit(&format!("fed-new:{ip}"), ratelimit::NEW_SERVER)
                .map_err(AppError::RateLimited)?;
        }
        let origin = state
            .federation
            .verify_incoming(&parts.method, path_and_query, &parts.headers, &bytes)
            .await?;
        // Servers of one owner exchange as much as they need (spec 04 §4.8).
        if !state.policy.trusts(&state.config, &origin) {
            state
                .limits
                .hit(&format!("fed:{origin}"), ratelimit::FEDERATION)
                .map_err(AppError::RateLimited)?;
            state
                .limits
                .spend(
                    &format!("fed-bytes:{origin}"),
                    bytes.len(),
                    ratelimit::FEDERATION_BYTES,
                )
                .map_err(AppError::RateLimited)?;
        }
        let json: &[u8] = if bytes.is_empty() { b"null" } else { &bytes };
        let body = serde_json::from_slice(json)
            .map_err(|e| AppError::bad_request(format!("body: {e}")))?;
        Ok(Self { origin, body })
    }
}

/// A signed-in user.
pub struct CurrentUser(pub UserCtx);

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| AppError::unauthorized("sign-in required"))?;
        Ok(Self(user_by_token(state, token)?))
    }
}

/// Largest body of a signed federation request (an account mirror is up to 2 MB).
const FED_BODY_LIMIT: usize = koksha_proto::migration::MIRROR_MAX_BYTES + 64 * 1024;

/// The signed-in user by a session token (a header or the first WebSocket message).
pub fn user_by_token(state: &AppState, token: &str) -> Result<UserCtx, AppError> {
    let session = state
        .storage
        .session_by_token_hash(&sha256_b64(token.as_bytes()), now_ms())?
        .ok_or_else(|| AppError::unauthorized("the session is not valid"))?;
    let user = state
        .storage
        .user_by_id(session.user_id)?
        .ok_or_else(|| AppError::unauthorized("the session is not valid"))?;
    let address = state.address_of(&user.username);
    super::migration::check_not_moved(state, &address)?;
    Ok(UserCtx {
        user_id: user.id,
        address,
        username: user.username,
        session_id: session.id,
        device_id: session.device_id,
    })
}

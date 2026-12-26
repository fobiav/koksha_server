//! Files: upload and download (spec 03 §3.5). The bytes are already encrypted by the client.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use koksha_proto::federation::PREFIX;
use koksha_proto::files::{MyFile, MyFiles, UploadResponse, file_uri, is_file_id};
use koksha_proto::{ApiError, ErrorCode};
use tokio_util::io::ReaderStream;

use super::extract::CurrentUser;
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::files::{FileError, FileStore};
use crate::ratelimit;
use crate::storage::Storage;

/// `POST /api/v0/files`: the request body is the file.
pub async fn upload(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    req: Request,
) -> ApiResult<Json<UploadResponse>> {
    let max = state.config.file_max_bytes;
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    // The declared size cannot be exceeded; without one the file counts as a large one.
    let (kind, rule) = match declared {
        Some(n) if n <= ratelimit::SMALL_FILE => ("upload_small", ratelimit::UPLOAD_SMALL),
        _ => ("upload", ratelimit::UPLOAD),
    };
    state
        .limits
        .hit(&format!("{kind}:{}", me.user_id), rule)
        .map_err(AppError::RateLimited)?;
    if declared.is_some_and(|n| n > max) {
        return Err(AppError::bad_request(format!(
            "the file is larger than {} MB",
            max / 1024 / 1024
        )));
    }
    let quota = state.config.file_quota_bytes;
    let fits = |size: u64| -> ApiResult<bool> {
        Ok(quota == 0 || state.storage.files_used(me.user_id)?.saturating_add(size) <= quota)
    };
    if !fits(declared.unwrap_or(1))? {
        return Err(over_quota(quota));
    }
    let stored = state
        .files
        .put(req.into_body().into_data_stream(), max)
        .await
        .map_err(|e| match e {
            FileError::TooLarge => {
                AppError::bad_request(format!("the file is larger than {} MB", max / 1024 / 1024))
            }
            FileError::NoSpace => AppError::forbidden(e.to_string()),
            FileError::Empty => AppError::bad_request("empty file"),
            FileError::Body(e) => AppError::bad_request(format!("upload interrupted: {e}")),
            FileError::Io(e) => AppError::Internal(format!("file: {e}")),
        })?;
    // Counted anew: other uploads of the same person could have ended meanwhile.
    if !fits(stored.size)? && state.storage.file_size(&stored.id)?.is_none() {
        if state.storage.cached_file(&stored.id, now_ms())?.is_none() {
            let _ = state.files.remove(&stored.id).await;
        }
        return Err(over_quota(quota));
    }
    state
        .storage
        .add_file(&stored.id, stored.size, me.user_id, now_ms())?;
    Ok(Json(UploadResponse {
        uri: file_uri(&state.config.domain, &stored.id),
        size: stored.size,
    }))
}

fn over_quota(quota: u64) -> AppError {
    AppError::Api(ApiError::new(
        ErrorCode::Forbidden,
        format!(
            "no space left for files ({} MB): delete old ones",
            quota / 1024 / 1024
        ),
    ))
}

/// `GET /api/v0/files`: own uploads and used space.
pub async fn mine(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<MyFiles>> {
    let domain = &state.config.domain;
    let files: Vec<MyFile> = state
        .storage
        .files_of(me.user_id)?
        .into_iter()
        .map(|(id, size, created_at)| MyFile {
            uri: file_uri(domain, &id),
            size,
            created_at,
        })
        .collect();
    let used = files.iter().map(|f| f.size).sum();
    let quota = Some(state.config.file_quota_bytes).filter(|&q| q > 0);
    Ok(Json(MyFiles { files, used, quota }))
}

/// `DELETE /api/v0/files/{id}`: delete an own upload. Copies in the caches of other servers go away
/// by themselves (30 days without use).
pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if !is_file_id(&id) {
        return Err(not_found());
    }
    match state.storage.remove_file(&id, me.user_id)? {
        None => Err(not_found()),
        Some(erase) => {
            if erase && let Err(e) = state.files.remove(&id).await {
                tracing::error!(%id, "deleting a file: {e}");
            }
            Ok(StatusCode::NO_CONTENT)
        }
    }
}

/// How long an unused file of another server stays in the cache.
pub const FILE_CACHE_KEEP_MS: i64 = 30 * 24 * 3600 * 1000;

/// `GET /api/v0/files/{domain}/{id}`.
///
/// `id` is the hash of ciphertext with a random key and cannot be guessed; only those who saw the
/// message know it. So being signed in is enough. Our server downloads a file of another server
/// into its cache and serves it from there.
pub async fn download(
    State(state): State<AppState>,
    CurrentUser(_me): CurrentUser,
    Path((domain, id)): Path<(String, String)>,
) -> ApiResult<Response> {
    if !is_file_id(&id) {
        return Err(not_found());
    }
    let domain = domain.to_ascii_lowercase();
    if domain == state.config.domain {
        return serve_local(&state, &id).await;
    }
    let size = match state.storage.file_size(&id)? {
        Some(size) => Some(size),
        None => state.storage.cached_file(&id, now_ms())?,
    };
    if let Some(size) = size
        && let Ok(res) = serve(&state, &id, size).await
    {
        return Ok(res);
    }
    let size = fetch_remote(&state, &domain, &id).await?;
    serve(&state, &id, size).await
}

/// Downloads a file of another server into the cache. Returns its size.
async fn fetch_remote(state: &AppState, domain: &str, id: &str) -> ApiResult<u64> {
    let body = state
        .federation
        .fetch(domain, &format!("{PREFIX}/files/{id}"))
        .await?;
    // The bytes are checked by hash: `id` is the SHA-256 of the content.
    let stored = state
        .files
        .put(body, state.config.file_max_bytes)
        .await
        .map_err(|e| match e {
            FileError::Io(e) => AppError::Internal(format!("file: {e}")),
            other => unavailable(format!("the file was not downloaded: {other}")),
        })?;
    if stored.id != id {
        if state.storage.file_size(&stored.id)?.is_none()
            && state.storage.cached_file(&stored.id, now_ms())?.is_none()
        {
            let _ = state.files.remove(&stored.id).await;
        }
        return Err(unavailable("the other server returned a wrong file".into()));
    }
    state
        .storage
        .cache_file(id, domain, stored.size, now_ms())?;
    Ok(stored.size)
}

fn unavailable(message: String) -> AppError {
    AppError::Api(ApiError::new(ErrorCode::Unavailable, message))
}

fn not_found() -> AppError {
    AppError::not_found("no such file")
}

/// Serves an own file (uploaded to this server).
pub(super) async fn serve_local(state: &AppState, id: &str) -> ApiResult<Response> {
    let size = state.storage.file_size(id)?.ok_or_else(not_found)?;
    serve(state, id, size).await
}

async fn serve(state: &AppState, id: &str, size: u64) -> ApiResult<Response> {
    let path = state.files.path(id).ok_or_else(not_found)?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| not_found())?;
    let mut res = Body::from_stream(ReaderStream::new(file)).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    Ok(res)
}

/// Scheduled task: erase cached files of other servers not used since `before` (normally `now −
/// FILE_CACHE_KEEP_MS`).
pub async fn prune_cache(storage: &Storage, files: &FileStore, before: i64) {
    match storage.prune_file_cache(before) {
        Ok(ids) => {
            for id in &ids {
                if let Err(e) = files.remove(id).await {
                    tracing::error!(%id, "file cache: {e}");
                }
            }
            if !ids.is_empty() {
                tracing::debug!(removed = ids.len(), "file cache of other servers");
            }
        }
        Err(e) => tracing::error!("file cache: {e}"),
    }
}

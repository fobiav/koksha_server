//! Checks of the whole HTTP API through the router, without a network.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use koksha_proto::{ApiError, ErrorCode, PROTOCOL_VERSION, ServerInfo};
use koksha_server::config::Config;
use koksha_server::storage::Storage;
use koksha_server::{AppState, api};
use tower::ServiceExt;

fn app() -> axum::Router {
    let config = Config::for_tests(std::env::temp_dir());
    let storage = Storage::in_memory().expect("storage");
    api::router(AppState::new(config, storage).expect("state"))
}

async fn get(path: &str) -> (StatusCode, bytes::Bytes) {
    let res = app()
        .oneshot(Request::get(path).body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = res.status();
    (
        status,
        res.into_body().collect().await.expect("body").to_bytes(),
    )
}

#[tokio::test]
async fn info_reports_protocol() {
    let (status, body) = get("/api/info").await;
    assert_eq!(status, StatusCode::OK);
    let info: ServerInfo = serde_json::from_slice(&body).expect("json");
    assert_eq!(info.protocol, PROTOCOL_VERSION);
    assert_eq!(info.software, "koksha");
    assert_eq!(info.file_max, 100 * 1024 * 1024);
    assert_eq!(info.stun.len(), 2);
}

#[tokio::test]
async fn unknown_path_uses_error_format() {
    let (status, body) = get("/api/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let err: ApiError = serde_json::from_slice(&body).expect("json");
    assert_eq!(err.code, ErrorCode::NotFound);
}

//! Protection from floods (spec 06 §6.6): limits for an address, password guessing, crowds at the
//! sign-in, disk space, strangers from other servers.

mod common;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::{Account, Net, TestServer};
use http_body_util::BodyExt;
use koksha_proto::ErrorCode;
use koksha_server::ratelimit;
use serde::Serialize;
use tower::ServiceExt;

/// A request through a web server on the same machine, which names the client's address.
async fn from(
    s: &TestServer,
    ip: &str,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: impl Serialize,
) -> (StatusCode, Option<ErrorCode>) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("x-forwarded-for", ip)
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 5000))));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let req = req
        .body(Body::from(serde_json::to_vec(&body).expect("json")))
        .expect("request");
    let res = s.app.clone().oneshot(req).await.expect("response");
    let status = res.status();
    let bytes = res.into_body().collect().await.expect("body").to_bytes();
    let code = serde_json::from_slice::<koksha_proto::ApiError>(&bytes)
        .ok()
        .map(|e| e.code);
    (status, code)
}

#[tokio::test]
async fn a_stranger_cannot_lock_the_owner_out() {
    let s = TestServer::new();
    let alice = Account::new("alice", 1);
    alice.register(&s).await;
    let mut wrong = alice.login_request("DEV_X");
    wrong.auth_secret = Account::new("alice", 7).secret;

    for _ in 0..ratelimit::LOGIN.limit {
        let (status, _) = from(
            &s,
            "9.9.9.9",
            Method::POST,
            "/api/v0/auth/login",
            &[],
            &wrong,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _) = from(
        &s,
        "9.9.9.9",
        Method::POST,
        "/api/v0/auth/login",
        &[],
        &wrong,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

    let right = alice.login_request("DEV_B");
    let (status, _) = from(
        &s,
        "5.5.5.5",
        Method::POST,
        "/api/v0/auth/login",
        &[],
        &right,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the owner signs in from another address"
    );
}

#[tokio::test]
async fn one_address_cannot_try_many_names() {
    let s = TestServer::new();
    let mut last = StatusCode::OK;
    for i in 0..=ratelimit::LOGIN_ADDRESS.limit {
        let req = Account::new(&format!("user{i}"), 1).login_request("DEV_X");
        last = from(&s, "9.9.9.9", Method::POST, "/api/v0/auth/login", &[], &req)
            .await
            .0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn registrations_from_one_address_are_limited() {
    let s = TestServer::new();
    let try_from = async |ip: &str, i: u32| {
        let a = Account::new(&format!("user{i}"), i as u8 + 1);
        from(
            &s,
            ip,
            Method::POST,
            "/api/v0/auth/register",
            &[],
            a.register_request(),
        )
        .await
        .0
    };
    for i in 0..ratelimit::REGISTER.limit {
        assert_eq!(try_from("9.9.9.9", i).await, StatusCode::OK);
    }
    assert_eq!(try_from("9.9.9.9", 50).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(try_from("5.5.5.5", 51).await, StatusCode::OK);
}

#[tokio::test]
async fn a_flood_from_one_address_is_refused() {
    let s = TestServer::new();
    for _ in 0..ratelimit::REQUESTS.limit {
        let (status, _) = from(&s, "9.9.9.9", Method::GET, "/api/info", &[], ()).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, code) = from(&s, "9.9.9.9", Method::GET, "/api/info", &[], ()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(code, Some(ErrorCode::RateLimited));
    let (status, _) = from(&s, "5.5.5.5", Method::GET, "/api/info", &[], ()).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn invented_servers_are_refused_before_they_are_looked_up() {
    let net = Net::default();
    let s = TestServer::federated(&net, "home.example", |_| {});
    let mut last = None;
    for i in 0..=ratelimit::NEW_SERVER.limit {
        let origin = format!("s{i}.evil.example");
        let now = koksha_server::clock::now_ms().to_string();
        let headers = [
            ("koksha-origin", origin.as_str()),
            ("koksha-destination", "home.example"),
            ("koksha-date", now.as_str()),
            ("koksha-key", "ed25519:x"),
            ("koksha-signature", "x"),
        ];
        let (status, code) = from(
            &s,
            "9.9.9.9",
            Method::GET,
            "/federation/v0/users/search?q=alice",
            &headers,
            (),
        )
        .await;
        if i < ratelimit::NEW_SERVER.limit {
            assert_ne!(status, StatusCode::TOO_MANY_REQUESTS);
        }
        last = code;
    }
    assert_eq!(last, Some(ErrorCode::RateLimited));
}

#[tokio::test]
async fn files_leave_room_for_the_database() {
    let s = TestServer::with(|c| c.disk_reserve_bytes = u64::MAX);
    let token = Account::new("alice", 1).register(&s).await;
    let reply = s.upload(&token, vec![1; 1000]).await;
    assert_eq!(reply.error(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn small_files_do_not_use_up_the_limit_of_large_ones() {
    let s = TestServer::new();
    let token = Account::new("alice", 1).register(&s).await;
    // A sticker pack: 120 pictures and the pack itself, more than large files are allowed.
    for i in 0..=ratelimit::UPLOAD.limit {
        let reply = s.upload(&token, i.to_be_bytes().to_vec()).await;
        assert_eq!(reply.status, StatusCode::OK, "file {i}");
    }
    let large = vec![1; ratelimit::SMALL_FILE as usize + 1];
    let reply = s.upload(&token, large).await;
    assert_eq!(reply.status, StatusCode::OK);
}

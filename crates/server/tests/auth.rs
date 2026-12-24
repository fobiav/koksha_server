//! Accounts over HTTP: registration, sign-in, sessions, password, profile, preferences.

mod common;

use axum::http::{Method, StatusCode};
use common::{Account, TestServer};
use koksha_proto::ErrorCode;
use koksha_proto::account::MeResponse;
use koksha_proto::auth::{
    ChangePasswordRequest, KdfParams, LoginRequest, LoginResponse, PreloginRequest,
    PreloginResponse, SessionsResponse,
};
use koksha_proto::discovery::{RegistrationMode, WellKnown};
use koksha_proto::encoding::b64_encode;
use koksha_proto::user::SignedProfile;
use serde_json::json;

#[tokio::test]
async fn register_then_login_returns_backup_and_profile() {
    let s = TestServer::new();
    let a = Account::new("sergey", 1);
    let token = a.register(&s).await;

    let me: MeResponse = s.get("/api/v0/me", Some(&token)).await.json();
    assert_eq!(me.user, "sergey@test.local");
    assert_eq!(me.profile.display_name, "Tester");
    assert_eq!(me.prefs, json!({}));

    let r = s
        .post("/api/v0/auth/login", None, a.login_request("DEV_B"))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let login: LoginResponse = r.json();
    assert_eq!(login.key_backup, Account::backup(1));
    assert_eq!(login.profile, me.profile);
    assert_ne!(login.token, token);
}

#[tokio::test]
async fn duplicate_and_case_insensitive_names_conflict() {
    let s = TestServer::new();
    Account::new("sergey", 1).register(&s).await;
    let mut req = Account::new("sergey", 2).register_request();
    req.username = "Sergey".into();
    let r = s.post("/api/v0/auth/register", None, req).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.error(), ErrorCode::Conflict);
}

#[tokio::test]
async fn register_rejects_bad_input() {
    let s = TestServer::new();
    let a = Account::new("anna", 3);

    let mut weak = a.register_request();
    weak.kdf.m = 1024;
    let mut forged = a.register_request();
    forged.profile.display_name = "Forged".into();
    let mut foreign = a.register_request();
    foreign.profile = Account::new("other", 3).profile("Tester", 1);
    let mut no_device = a.register_request();
    no_device.device.device_id = "DEV_Z".into();
    let mut bad_name = a.register_request();
    bad_name.username = "é".into();

    for req in [weak, forged, foreign, no_device, bad_name] {
        let r = s.post("/api/v0/auth/register", None, req).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        assert_eq!(r.error(), ErrorCode::BadRequest);
    }
}

#[tokio::test]
async fn invite_and_closed_registration() {
    let s = TestServer::with(|c| {
        c.registration = RegistrationMode::Invite;
        c.invite_code = Some("secret-code".into());
    });
    let a = Account::new("anna", 3);
    let r = s
        .post("/api/v0/auth/register", None, a.register_request())
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let mut req = a.register_request();
    req.invite = Some("secret-code".into());
    assert_eq!(
        s.post("/api/v0/auth/register", None, req).await.status,
        StatusCode::OK
    );

    let closed = TestServer::with(|c| c.registration = RegistrationMode::Closed);
    let r = closed
        .post("/api/v0/auth/register", None, a.register_request())
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn wrong_password_and_unknown_user_look_the_same() {
    let s = TestServer::new();
    let a = Account::new("sergey", 1);
    a.register(&s).await;

    let mut wrong = a.login_request("DEV_B");
    wrong.auth_secret = b64_encode(&[0; 32]);
    let unknown = Account::new("nobody", 5).login_request("DEV_B");
    for req in [wrong, unknown] {
        let r = s.post("/api/v0/auth/login", None, req).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert_eq!(r.error(), ErrorCode::Unauthorized);
    }
}

#[tokio::test]
async fn prelogin_hides_whether_user_exists() {
    let s = TestServer::new();
    let a = Account::new("sergey", 1);
    a.register(&s).await;

    let ask = |name: &str| PreloginRequest {
        username: name.into(),
    };
    let real: PreloginResponse = s
        .post("/api/v0/auth/prelogin", None, ask("Sergey"))
        .await
        .json();
    assert_eq!(real.salt, a.salt);

    let fake1: PreloginResponse = s
        .post("/api/v0/auth/prelogin", None, ask("ghost"))
        .await
        .json();
    let fake2: PreloginResponse = s
        .post("/api/v0/auth/prelogin", None, ask("ghost"))
        .await
        .json();
    let other: PreloginResponse = s
        .post("/api/v0/auth/prelogin", None, ask("ghost2"))
        .await
        .json();
    assert_eq!(fake1, fake2, "the fake salt is constant");
    assert_ne!(fake1.salt, other.salt);
    assert_eq!(fake1.kdf, KdfParams::default());
}

#[tokio::test]
async fn sessions_list_revoke_and_logout() {
    let s = TestServer::new();
    let a = Account::new("sergey", 1);
    let first = a.register(&s).await;
    let second: LoginResponse = s
        .post("/api/v0/auth/login", None, a.login_request("DEV_B"))
        .await
        .json();

    let list: SessionsResponse = s.get("/api/v0/auth/sessions", Some(&first)).await.json();
    assert_eq!(list.sessions.len(), 2);
    let current: Vec<_> = list.sessions.iter().filter(|x| x.current).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].device_id, "DEV_A");
    let other = list.sessions.iter().find(|x| !x.current).expect("other");

    let r = s
        .delete(&format!("/api/v0/auth/sessions/{}", other.id), &first)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        s.get("/api/v0/me", Some(&second.token)).await.status,
        StatusCode::UNAUTHORIZED
    );

    let r = s
        .call(Method::POST, "/api/v0/auth/logout", Some(&first), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        s.get("/api/v0/me", Some(&first)).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn foreign_session_cannot_be_revoked() {
    let s = TestServer::new();
    let a = Account::new("sergey", 1).register(&s).await;
    let b = Account::new("anna", 3).register(&s).await;
    let b_sessions: SessionsResponse = s.get("/api/v0/auth/sessions", Some(&b)).await.json();
    let r = s
        .delete(
            &format!("/api/v0/auth/sessions/{}", b_sessions.sessions[0].id),
            &a,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(s.get("/api/v0/me", Some(&b)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn change_password_revokes_other_sessions() {
    let s = TestServer::new();
    let a = Account::new("sergey", 1);
    let first = a.register(&s).await;
    let second: LoginResponse = s
        .post("/api/v0/auth/login", None, a.login_request("DEV_B"))
        .await
        .json();

    let new_secret = b64_encode(&[77; 32]);
    let change = |old: &str| ChangePasswordRequest {
        auth_secret: old.into(),
        new_salt: b64_encode(&[7; 16]),
        new_kdf: KdfParams::default(),
        new_auth_secret: new_secret.clone(),
        key_backup: Account::backup(2),
    };
    let wrong = b64_encode(&[0; 32]);
    let r = s
        .put("/api/v0/account/password", &first, change(&wrong))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let r = s
        .put("/api/v0/account/password", &first, change(&a.secret))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        s.get("/api/v0/me", Some(&first)).await.status,
        StatusCode::OK
    );
    assert_eq!(
        s.get("/api/v0/me", Some(&second.token)).await.status,
        StatusCode::UNAUTHORIZED
    );

    let old = s
        .post("/api/v0/auth/login", None, a.login_request("DEV_C"))
        .await;
    assert_eq!(old.status, StatusCode::UNAUTHORIZED);
    let mut req = a.login_request("DEV_C");
    req.auth_secret = new_secret;
    let login: LoginResponse = s.post("/api/v0/auth/login", None, req).await.json();
    assert_eq!(login.key_backup, Account::backup(2));
    let pre: PreloginResponse = s
        .post(
            "/api/v0/auth/prelogin",
            None,
            PreloginRequest {
                username: "sergey".into(),
            },
        )
        .await
        .json();
    assert_eq!(pre.salt, b64_encode(&[7; 16]));
}

#[tokio::test]
async fn profile_update_rules() {
    let s = TestServer::new();
    let a = Account::new("sergey", 1);
    let token = a.register(&s).await;

    let r = s
        .put("/api/v0/me/profile", &token, a.profile("New name", 2))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let me: MeResponse = s.get("/api/v0/me", Some(&token)).await.json();
    assert_eq!(me.profile.display_name, "New name");

    // A replay of the old profile.
    let r = s
        .put("/api/v0/me/profile", &token, a.profile("Tester", 1))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    // A replaced identity key.
    let mut other = Account::new("sergey", 2).profile("Foreign", 10);
    other.user = a.address();
    let r = s.put("/api/v0/me/profile", &token, other).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // A broken signature.
    let mut bad = a.profile("Name", 11);
    bad.display_name = "Another".into();
    let r = s.put("/api/v0/me/profile", &token, bad).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Birthday: MM-DD, a wrong one is refused.
    let mut bday = a.profile("Name", 12);
    bday.birthday = Some("02-29".into());
    let bday = bday.sign(&a.identity).expect("sign");
    let r = s.put("/api/v0/me/profile", &token, &bday).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let me: MeResponse = s.get("/api/v0/me", Some(&token)).await.json();
    assert_eq!(me.profile.birthday.as_deref(), Some("02-29"));
    let mut wrong = a.profile("Name", 13);
    wrong.birthday = Some("02-30".into());
    let wrong = wrong.sign(&a.identity).expect("sign");
    let r = s.put("/api/v0/me/profile", &token, wrong).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn prefs_roundtrip_and_limits() {
    let s = TestServer::new();
    let token = Account::new("sergey", 1).register(&s).await;

    let prefs = json!({"theme": "night", "pinned": [1, 2]});
    let r = s.put("/api/v0/me/prefs", &token, &prefs).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let me: MeResponse = s.get("/api/v0/me", Some(&token)).await.json();
    assert_eq!(me.prefs, prefs);
    // Other devices learn about the change from the stream.
    let sync: koksha_proto::event::SyncResponse =
        s.get("/api/v0/sync?since=0", Some(&token)).await.json();
    assert!(
        sync.items
            .iter()
            .any(|i| matches!(i.event, koksha_proto::Event::Prefs))
    );

    let r = s.put("/api/v0/me/prefs", &token, json!([1, 2])).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let big = json!({"x": "a".repeat(260 * 1024)});
    let r = s.put("/api/v0/me/prefs", &token, big).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn user_profile_lookup() {
    let s = TestServer::new();
    let a = Account::new("sergey", 1);
    let token = a.register(&s).await;
    Account::new("anna", 3).register(&s).await;

    let r = s.get("/api/v0/users/anna@test.local", Some(&token)).await;
    assert_eq!(r.status, StatusCode::OK);
    let p: SignedProfile = r.json();
    p.verify().expect("the signature is intact");
    assert_eq!(p.user, "anna@test.local");

    assert_eq!(
        s.get("/api/v0/users/ghost@test.local", Some(&token))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.get("/api/v0/users/anna@test.local", None).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn well_known_describes_server() {
    let s = TestServer::new();
    let r = s.get("/.well-known/koksha", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let wk: WellKnown = r.json();
    assert_eq!(wk.domain, "test.local");
    assert!(wk.server_key.starts_with("ed25519:"));
    assert_eq!(wk.registration, RegistrationMode::Open);
    // The server key does not change between requests.
    let again: WellKnown = s.get("/.well-known/koksha", None).await.json();
    assert_eq!(wk.server_key, again.server_key);
}

#[tokio::test]
async fn login_is_rate_limited() {
    let s = TestServer::new();
    // An invalid secret: the attempt counts, but Argon2 does not run.
    let attempt = || LoginRequest {
        username: "sergey".into(),
        auth_secret: "x".into(),
        device: Account::device("DEV_A"),
    };
    for _ in 0..10 {
        let r = s.post("/api/v0/auth/login", None, attempt()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    let r = s.post("/api/v0/auth/login", None, attempt()).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.error(), ErrorCode::RateLimited);
}

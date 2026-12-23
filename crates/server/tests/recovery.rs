//! Recovery phrase and copy of account data (spec 09 §9.1, §9.2).

mod common;

use axum::http::StatusCode;
use common::{Account, TestServer};
use koksha_proto::ErrorCode;
use koksha_proto::account::{AccountBackup, MeResponse};
use koksha_proto::auth::{
    KdfParams, LoginRequest, LoginResponse, RecoverBeginRequest, RecoverBeginResponse,
    RecoverRequest, RecoverySetup, SetRecoveryRequest,
};
use koksha_proto::encoding::b64_encode;

fn phrase_secret() -> String {
    b64_encode(&[42; 32])
}

fn recover_request(a: &Account, phrase: &str) -> RecoverRequest {
    RecoverRequest {
        username: a.name.clone(),
        recovery_auth: phrase.into(),
        new_salt: b64_encode(&[9; 16]),
        new_kdf: KdfParams::default(),
        new_auth_secret: b64_encode(&[99; 32]),
        key_backup: Account::backup(5),
        device: Account::device("DEV_NEW"),
    }
}

#[tokio::test]
async fn phrase_resets_password_and_revokes_sessions() {
    let s = TestServer::new();
    let a = Account::new("sergey", 1);
    let token = a.register(&s).await;

    // Cannot recover without a phrase.
    let begin = RecoverBeginRequest {
        username: "sergey".into(),
        recovery_auth: phrase_secret(),
    };
    let r = s.post("/api/v0/auth/recover/begin", None, &begin).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // The phrase can be enabled only with the current password.
    let setup = |secret: &str| SetRecoveryRequest {
        auth_secret: secret.into(),
        recovery: Some(RecoverySetup {
            recovery_auth: phrase_secret(),
            recovery_backup: Account::backup(4),
        }),
    };
    let r = s
        .put(
            "/api/v0/account/recovery",
            &token,
            setup(&b64_encode(&[0; 32])),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = s
        .put("/api/v0/account/recovery", &token, setup(&a.secret))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let me: MeResponse = s.get("/api/v0/me", Some(&token)).await.json();
    assert!(me.recovery);

    let r = s.post("/api/v0/auth/recover/begin", None, &begin).await;
    assert_eq!(r.status, StatusCode::OK);
    let got: RecoverBeginResponse = r.json();
    assert_eq!(got.recovery_backup, Account::backup(4));

    // A wrong phrase.
    let r = s
        .post(
            "/api/v0/auth/recover",
            None,
            recover_request(&a, &b64_encode(&[1; 32])),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.error(), ErrorCode::Unauthorized);

    let r = s
        .post(
            "/api/v0/auth/recover",
            None,
            recover_request(&a, &phrase_secret()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let login: LoginResponse = r.json();
    assert_eq!(login.user, "sergey@test.local");
    assert_eq!(login.key_backup, Account::backup(5));

    // The old session ended, the old password does not work, the new one does.
    assert_eq!(
        s.get("/api/v0/me", Some(&token)).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        s.get("/api/v0/me", Some(&login.token)).await.status,
        StatusCode::OK
    );
    let r = s
        .post("/api/v0/auth/login", None, a.login_request("DEV_B"))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = s
        .post(
            "/api/v0/auth/login",
            None,
            LoginRequest {
                username: "sergey".into(),
                auth_secret: b64_encode(&[99; 32]),
                device: Account::device("DEV_C"),
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let me: MeResponse = s.get("/api/v0/me", Some(&login.token)).await.json();
    assert!(me.recovery, "the phrase still works");

    // Disable the phrase (with the new password already).
    let r = s
        .put(
            "/api/v0/account/recovery",
            &login.token,
            SetRecoveryRequest {
                auth_secret: b64_encode(&[99; 32]),
                recovery: None,
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = s.post("/api/v0/auth/recover/begin", None, &begin).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn unknown_user_recovery_is_unauthorized() {
    let s = TestServer::new();
    let r = s
        .post(
            "/api/v0/auth/recover/begin",
            None,
            RecoverBeginRequest {
                username: "nobody".into(),
                recovery_auth: phrase_secret(),
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn account_backup_versions_grow() {
    let s = TestServer::new();
    let token = Account::new("anna", 2).register(&s).await;
    assert_eq!(
        s.get("/api/v0/account/backup", Some(&token)).await.status,
        StatusCode::NOT_FOUND
    );
    let v = |version: i64, data: &str| AccountBackup {
        version,
        data: data.into(),
    };
    let r = s.put("/api/v0/account/backup", &token, v(1, "AAAA")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = s.put("/api/v0/account/backup", &token, v(1, "BBBB")).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = s
        .put("/api/v0/account/backup", &token, v(2, "not base64!"))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = s.put("/api/v0/account/backup", &token, v(3, "CCCC")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let got: AccountBackup = s.get("/api/v0/account/backup", Some(&token)).await.json();
    assert_eq!(got, v(3, "CCCC"));
}

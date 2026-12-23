//! Backup server and restoring from a mirror (spec 09 §9.3).

mod common;

use axum::http::StatusCode;
use common::{Account, Net, TestServer};
use koksha_proto::account::{AccountBackup, MeResponse, SetBackupServerRequest};
use koksha_proto::auth::{PreloginResponse, RecoverySetup, SetRecoveryRequest};
use koksha_proto::discovery::RegistrationMode;
use koksha_proto::encoding::b64_encode;
use koksha_proto::migration::{RestoreBeginResponse, RestorePreloginRequest, RestoreProof};

const A: &str = "a.test";
const B: &str = "b.test";
const C: &str = "c.test";

fn proof(secret: Option<String>, phrase: Option<String>) -> RestoreProof {
    RestoreProof {
        user: "alice@a.test".into(),
        auth_secret: secret,
        recovery_auth: phrase,
    }
}

#[tokio::test]
async fn backup_server_keeps_mirror_and_restores_account() {
    let net = Net::default();
    let a = TestServer::federated(&net, A, |_| {});
    let b = TestServer::federated(&net, B, |c| c.registration = RegistrationMode::Closed);
    let _c = TestServer::federated(&net, C, |c| c.mirrors = false);
    let acc = Account::new("alice", 1).on(A);
    let alice = acc.register(&a).await;
    let r = a
        .put(
            "/api/v0/account/recovery",
            &alice,
            SetRecoveryRequest {
                auth_secret: acc.secret.clone(),
                recovery: Some(RecoverySetup {
                    recovery_auth: b64_encode(&[42; 32]),
                    recovery_backup: Account::backup(4),
                }),
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let data = |version| AccountBackup {
        version,
        data: b64_encode(format!("copy {version}").as_bytes()),
    };
    a.put("/api/v0/account/backup", &alice, data(1)).await;

    // A server that does not keep copies cannot be chosen.
    let r = a
        .put(
            "/api/v0/account/backup_server",
            &alice,
            SetBackupServerRequest {
                server: Some(C.into()),
                ..Default::default()
            },
        )
        .await;
    assert_ne!(r.status, StatusCode::NO_CONTENT);
    let me: MeResponse = a.get("/api/v0/me", Some(&alice)).await.json();
    assert!(me.backup_server.is_none());

    let r = a
        .put(
            "/api/v0/account/backup_server",
            &alice,
            SetBackupServerRequest {
                server: Some(B.into()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    let me: MeResponse = a.get("/api/v0/me", Some(&alice)).await.json();
    let info = me.backup_server.expect("backup server");
    assert_eq!(info.server, B);
    assert!(info.synced_at.is_some());

    // A change of the data copy reaches the mirror by the scheduled task.
    a.put("/api/v0/account/backup", &alice, data(2)).await;
    koksha_server::api::sync_mirrors(&a.state).await;

    // On the backup server: the salt from the mirror, a wrong password, the right password, the
    // phrase.
    let pre: PreloginResponse = b
        .post(
            "/api/v0/auth/restore/prelogin",
            None,
            RestorePreloginRequest {
                user: "alice@a.test".into(),
            },
        )
        .await
        .json();
    assert_eq!(pre.salt, acc.salt);
    let r = b
        .post(
            "/api/v0/auth/restore/begin",
            None,
            proof(Some(b64_encode(&[0; 32])), None),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let got: RestoreBeginResponse = b
        .post(
            "/api/v0/auth/restore/begin",
            None,
            proof(Some(acc.secret.clone()), None),
        )
        .await
        .json();
    assert_eq!(got.key_backup, Some(Account::backup(1)));
    assert_eq!(got.backup, Some(data(2)));
    assert_eq!(got.profile.user, "alice@a.test");
    let got: RestoreBeginResponse = b
        .post(
            "/api/v0/auth/restore/begin",
            None,
            proof(None, Some(b64_encode(&[42; 32]))),
        )
        .await
        .json();
    assert_eq!(got.recovery_backup, Some(Account::backup(4)));
    assert!(got.key_backup.is_none());

    // The home server is gone. Registration on the backup one (closed) by the mirror.
    net.set_online(A, false);
    let mut other_key = Account::new("alice", 7).on(B).register_request();
    other_key.restore = Some(proof(Some(acc.secret.clone()), None));
    let r = b.post("/api/v0/auth/register", None, other_key).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "the key must match");

    let plain = Account::new("alice", 1).on(B).register_request();
    let r = b.post("/api/v0/auth/register", None, plain.clone()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "registration is closed");

    let mut restored = plain;
    restored.restore = Some(proof(Some(acc.secret.clone()), None));
    let r = b.post("/api/v0/auth/register", None, restored).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    // The mirror is used and deleted.
    let r = b
        .post(
            "/api/v0/auth/restore/begin",
            None,
            proof(Some(acc.secret.clone()), None),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn mirror_only_from_users_home_server() {
    let net = Net::default();
    let a = TestServer::federated(&net, A, |_| {});
    let b = TestServer::federated(&net, B, |_| {});
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    a.put(
        "/api/v0/account/backup_server",
        &alice,
        SetBackupServerRequest {
            server: Some(B.into()),
            ..Default::default()
        },
    )
    .await;
    // Giving up the backup server deletes the mirror.
    let r = a
        .put(
            "/api/v0/account/backup_server",
            &alice,
            SetBackupServerRequest {
                server: None,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(
        b.state
            .storage
            .mirror("alice@a.test")
            .expect("db")
            .is_none()
    );
    let r = a
        .put(
            "/api/v0/account/backup_server",
            &alice,
            SetBackupServerRequest {
                server: Some(A.into()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "a server is not its own backup"
    );
}

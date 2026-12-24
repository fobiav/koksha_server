//! The admin panel, automatic backup servers and Telegram through another server.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use axum::http::StatusCode;
use axum::{Json, Router, routing::get};
use common::{Account, Net, TestServer};
use koksha_proto::account::{MeResponse, SetBackupServerRequest};
use koksha_proto::admin::{
    AddServerRequest, KnownServers, ServerSettings, ServerUsers, SetServerSettings, SetServerUser,
    SettingKind,
};
use koksha_proto::telegram::TelegramStickerSet;
use koksha_server::api;
use serde_json::json;

const A: &str = "a.test";
const B: &str = "b.test";
const C: &str = "c.test";

fn seeds(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

#[tokio::test]
async fn settings_and_users_are_for_admins_only() {
    let s = TestServer::new();
    let first = Account::new("first", 1).register(&s).await;
    let acc = Account::new("second", 2);
    let second = acc.register(&s).await;

    let r = s.get("/api/v0/admin/settings", Some(&second)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let all: ServerSettings = s.get("/api/v0/admin/settings", Some(&first)).await.json();
    let token = all
        .settings
        .iter()
        .find(|x| x.key == "KOKSHA_TELEGRAM_TOKEN")
        .expect("token");
    assert_eq!(token.kind, SettingKind::Secret);
    assert!(!all.settings.iter().any(|x| x.key == "KOKSHA_DOMAIN"));

    let set = |k: &str, v: &str| SetServerSettings {
        values: BTreeMap::from([(k.to_owned(), Some(v.to_owned()))]),
    };
    for (k, v) in [
        ("KOKSHA_FILE_MAX_MB", "lots"),
        ("KOKSHA_DOMAIN", "x.test"),
        ("KOKSHA_NAME", "a\nKOKSHA_DOMAIN=x"),
    ] {
        let r = s.put("/api/v0/admin/settings", &first, set(k, v)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{k}");
    }
    let r = s
        .put("/api/v0/admin/settings", &first, set("KOKSHA_NAME", "Home"))
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    tokio::time::timeout(Duration::from_secs(5), s.state.restart.notified())
        .await
        .expect("restart requested");
    let saved = api::saved_settings(&s.state.storage).expect("saved");
    let next = s.state.config.with_overrides(&saved).expect("config");
    assert_eq!(next.server_name, "Home");

    // Appointing another admin does not take the rights from the first one.
    let change = |admin, disabled| SetServerUser {
        admin,
        disabled,
        can_invite: None,
    };
    let r = s
        .put(
            "/api/v0/admin/users/second",
            &first,
            change(Some(true), None),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let users: ServerUsers = s.get("/api/v0/admin/users", Some(&second)).await.json();
    assert!(users.users.iter().all(|u| u.admin && !u.disabled));
    let r = s
        .put(
            "/api/v0/admin/users/first",
            &first,
            change(Some(false), None),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "not to yourself");
    let r = s
        .put(
            "/api/v0/admin/users/second",
            &first,
            change(None, Some(true)),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "still an admin");

    // Disabled: the session is over and there is no way back in until enabled.
    let r = s
        .put(
            "/api/v0/admin/users/second",
            &first,
            change(Some(false), Some(true)),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = s.get("/api/v0/me", Some(&second)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(acc.login(&s).await.status, StatusCode::FORBIDDEN);
    s.put(
        "/api/v0/admin/users/second",
        &first,
        change(None, Some(false)),
    )
    .await;
    assert_eq!(acc.login(&s).await.status, StatusCode::OK);
}

#[tokio::test]
async fn backup_server_is_assigned_and_replaced() {
    let net = Net::default();
    // `a` knows only `b`; `c` it learns about from `b`.
    let a = TestServer::federated(&net, A, |c| c.seeds = seeds(&[B]));
    let b = TestServer::federated(&net, B, |c| {
        c.seeds = seeds(&[C]);
        c.mirrors = false;
    });
    let c = TestServer::federated(&net, C, |_| {});
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    let me = async || -> MeResponse { a.get("/api/v0/me", Some(&alice)).await.json() };
    assert!(me().await.backup_auto);

    api::refresh_peers(&b.state).await;
    api::refresh_peers(&a.state).await;
    let info = me().await.backup_server.expect("assigned");
    assert_eq!(info.server, C, "b keeps no copies");
    assert!(
        c.state
            .storage
            .mirror("alice@a.test")
            .expect("ok")
            .is_some()
    );
    let known: KnownServers = a.get("/api/v0/admin/servers", Some(&alice)).await.json();
    assert_eq!(known.backed_up, 1);
    assert!(known.servers.iter().any(|s| s.domain == C && s.mirrors));

    // The backup server has been silent for days: another one takes over.
    let d = TestServer::federated(&net, "d.test", |_| {});
    let r = a
        .post(
            "/api/v0/admin/servers",
            Some(&alice),
            AddServerRequest {
                domain: "D.test".into(),
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    net.set_online(C, false);
    a.state.storage.fed_down(C, 1).expect("down");
    api::refresh_peers(&a.state).await;
    assert_eq!(me().await.backup_server.expect("replaced").server, "d.test");
    assert!(
        d.state
            .storage
            .mirror("alice@a.test")
            .expect("ok")
            .is_some()
    );

    // The choice of the user is not touched any more.
    let none = SetBackupServerRequest::default();
    a.put("/api/v0/account/backup_server", &alice, none).await;
    api::refresh_peers(&a.state).await;
    let now = me().await;
    assert!(now.backup_server.is_none() && !now.backup_auto);
    let auto = SetBackupServerRequest {
        server: None,
        auto: true,
    };
    a.put("/api/v0/account/backup_server", &alice, auto).await;
    assert_eq!(me().await.backup_server.expect("again").server, "d.test");
}

#[tokio::test]
async fn telegram_through_another_server() {
    let net = Net::default();
    let token = "/bot1:AA";
    net.add(
        "api.telegram.org",
        Router::new()
            .route(
                &format!("{token}/getStickerSet"),
                get(|| async {
                    Json(
                        json!({"ok": true, "result": {"name": "cats", "title": "Cats",
                        "stickers": [{"file_id": "f1", "file_unique_id": "u1", "emoji": "🐱"}]}}),
                    )
                }),
            )
            .route(
                &format!("{token}/getFile"),
                get(|| async { Json(json!({"ok": true, "result": {"file_path": "s/1.webp"}})) }),
            )
            .route(&format!("/file{token}/s/1.webp"), get(|| async { "cat" })),
    );
    let a = TestServer::federated(&net, A, |c| c.seeds = seeds(&[B, C]));
    let _b = TestServer::federated(&net, B, |c| {
        c.telegram_token = Some("1:AA".into());
        c.telegram_share = true;
    });
    // Has a bot but does not lend it.
    let c = TestServer::federated(&net, C, |c| c.telegram_token = Some("1:AA".into()));
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    // `b` was restarting when `a` greeted everyone: it is greeted again when needed.
    net.set_online(B, false);
    api::refresh_peers(&a.state).await;
    assert!(a.state.peers.with_telegram().is_empty());
    net.set_online(B, true);
    let set: TelegramStickerSet = a
        .get("/api/v0/telegram/stickers/cats", Some(&alice))
        .await
        .json();
    assert_eq!(set.stickers[0].file_id, "f1@b.test");
    assert_eq!(set.stickers[0].unique_id, "u1");
    let r = a
        .get("/api/v0/telegram/files/f1@b.test", Some(&alice))
        .await;
    assert_eq!(&r.body[..], b"cat");
    let r = a
        .get("/api/v0/telegram/files/f1@c.test", Some(&alice))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(c.state.peers.with_telegram().is_empty());
}

#[tokio::test]
async fn trusted_servers_come_first() {
    let net = Net::default();
    // `b` keeps no copies for others but trusts `a`; `c` offers them to everyone.
    let a = TestServer::federated(&net, A, |c| {
        c.federation.trusted = seeds(&[B, "typo.test"]);
        c.federation.allow = seeds(&[C]);
        c.seeds = seeds(&[C]);
    });
    let b = TestServer::federated(&net, B, |c| {
        c.federation.trusted = seeds(&[A]);
        c.mirrors = false;
    });
    let c = TestServer::federated(&net, C, |_| {});
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    api::refresh_peers(&a.state).await;

    let known: KnownServers = a.get("/api/v0/admin/servers", Some(&alice)).await.json();
    let row = |d: &str| known.servers.iter().find(|s| s.domain == d).expect("known");
    assert!(row(B).trusted && row(B).mirrors, "it keeps copies for us");
    assert!(row("typo.test").last_ok_at.is_none(), "never answered");
    assert!(!row(C).trusted && row(C).mirrors);
    let me: MeResponse = a.get("/api/v0/me", Some(&alice)).await.json();
    assert_eq!(me.backup_server.expect("assigned").server, B);
    let mirror = |s: &TestServer| s.state.storage.mirror("alice@a.test").expect("ok");
    assert!(mirror(&b).is_some() && mirror(&c).is_none());

    // The rate limit is for the others.
    for _ in 0..=koksha_server::ratelimit::FEDERATION.limit {
        let greeting: Result<serde_json::Value, _> = a
            .state
            .federation
            .call(
                B,
                axum::http::Method::GET,
                "/federation/v0/hello",
                None::<&()>,
            )
            .await;
        greeting.expect("no limit");
    }
    let config = &b.state.config;
    assert!(b.state.policy.trusts(config, "A.test"));
    assert!(!b.state.policy.trusts(config, C));
}

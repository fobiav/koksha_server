//! Moving an account between servers (spec 09 §9.4).

mod common;

use axum::http::StatusCode;
use common::{Account, Net, TestServer};
use ed25519_dalek::SigningKey;
use koksha_proto::contacts::ContactsResponse;
use koksha_proto::error::ApiError;
use koksha_proto::event::SyncResponse;
use koksha_proto::migration::{AnnounceMoveRequest, MoveRecord, MovedRequest};
use koksha_proto::room::{Membership, Role, RoomState, RoomSummary, RoomsResponse};
use koksha_proto::{ErrorCode, Event};
use koksha_server::clock::now_ms;
use serde_json::json;

const A: &str = "a.test";
const B: &str = "b.test";
const C: &str = "c.test";

async fn pump_all(servers: &[&TestServer]) {
    for _ in 0..3 {
        for s in servers {
            for t in servers {
                if s.state.config.domain != t.state.config.domain {
                    s.state.federation.deliver(&t.state.config.domain).await;
                }
            }
        }
    }
}

async fn contacts(s: &TestServer, token: &str) -> ContactsResponse {
    s.get("/api/v0/contacts", Some(token)).await.json()
}

async fn connect(
    all: &[&TestServer],
    sx: &TestServer,
    tx: &str,
    sy: &TestServer,
    ty: &str,
    y: &str,
) {
    sx.post("/api/v0/contacts/requests", Some(tx), json!({"to": y}))
        .await;
    pump_all(all).await;
    let id = contacts(sy, ty).await.incoming[0].id.clone();
    let r = sy
        .post(
            &format!("/api/v0/contacts/requests/{id}/accept"),
            Some(ty),
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    pump_all(all).await;
}

async fn group(s: &TestServer, token: &str, name: &str, members: &[&str]) -> String {
    let r = s
        .post(
            "/api/v0/rooms",
            Some(token),
            json!({"kind": "group", "name": name, "members": members}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    r.json::<RoomSummary>().room_id
}

fn membership(st: &RoomState, user: &str) -> Option<(Membership, Role)> {
    st.members
        .iter()
        .find(|m| m.user == user)
        .map(|m| (m.membership, m.role))
}

fn identity() -> SigningKey {
    SigningKey::from_bytes(&[1; 32])
}

#[tokio::test]
async fn move_carries_contacts_and_groups() {
    let net = Net::default();
    let a = TestServer::federated(&net, A, |_| {});
    let b = TestServer::federated(&net, B, |_| {});
    let c = TestServer::federated(&net, C, |_| {});
    let all = [&a, &b, &c];
    let alice_old = Account::new("alice", 1).on(A).register(&a).await;
    let bob = Account::new("bob", 2).on(A).register(&a).await;
    let carol = Account::new("carol", 3).on(C).register(&c).await;
    connect(&all, &a, &alice_old, &a, &bob, "bob@a.test").await;
    connect(&all, &a, &alice_old, &c, &carol, "carol@c.test").await;
    let g_a = group(&a, &bob, "On a", &["alice@a.test"]).await;
    let g_c = group(&c, &carol, "On c", &["alice@a.test"]).await;
    pump_all(&all).await;
    // Alice is an administrator of the group on a.
    let r = a
        .put(
            &format!("/api/v0/rooms/{g_a}/members/alice@a.test/role"),
            &bob,
            json!({"role": "admin"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);

    // The same identity key, a new address on b.
    let alice = Account::new("alice", 1).on(B).register(&b).await;
    let record =
        MoveRecord::signed("alice@a.test", "alice@b.test", now_ms(), &identity()).expect("sign");

    // A foreign key and a foreign address are not accepted.
    let forged = MoveRecord::signed(
        "alice@a.test",
        "alice@b.test",
        now_ms(),
        &SigningKey::from_bytes(&[9; 32]),
    )
    .expect("sign");
    let r = b
        .put(
            "/api/v0/account/moved_from",
            &alice,
            MovedRequest { record: forged },
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let wrong_to =
        MoveRecord::signed("alice@a.test", "other@b.test", now_ms(), &identity()).expect("sign");
    let r = b
        .put(
            "/api/v0/account/moved_from",
            &alice,
            MovedRequest { record: wrong_to },
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let r = b
        .put(
            "/api/v0/account/moved_from",
            &alice,
            MovedRequest {
                record: record.clone(),
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    let r = a
        .put(
            "/api/v0/account/moved",
            &alice_old,
            MovedRequest {
                record: record.clone(),
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    pump_all(&all).await;

    // Contacts on a (own server) and on c (over federation) are updated.
    for (s, t) in [(&a, &bob), (&c, &carol)] {
        let list: Vec<String> = contacts(s, t)
            .await
            .contacts
            .into_iter()
            .map(|c| c.user)
            .collect();
        assert!(list.contains(&"alice@b.test".to_owned()), "{list:?}");
        assert!(!list.contains(&"alice@a.test".to_owned()), "{list:?}");
        let events: Vec<Event> = s
            .get("/api/v0/sync?limit=1000", Some(t))
            .await
            .json::<SyncResponse>()
            .items
            .into_iter()
            .map(|i| i.event)
            .collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Moved { to, .. } if to == "alice@b.test"))
        );
    }

    // Groups: the new address joined with the same role, the old one left.
    let st: RoomState = a
        .get(&format!("/api/v0/rooms/{g_a}"), Some(&bob))
        .await
        .json();
    assert_eq!(
        membership(&st, "alice@b.test"),
        Some((Membership::Join, Role::Admin))
    );
    assert_eq!(
        membership(&st, "alice@a.test").map(|m| m.0),
        Some(Membership::Leave)
    );
    let st: RoomState = c
        .get(&format!("/api/v0/rooms/{g_c}"), Some(&carol))
        .await
        .json();
    assert_eq!(
        membership(&st, "alice@b.test").map(|m| m.0),
        Some(Membership::Join)
    );
    let rooms: RoomsResponse = b.get("/api/v0/rooms", Some(&alice)).await.json();
    let ids: Vec<&str> = rooms.rooms.iter().map(|r| r.room_id.as_str()).collect();
    assert!(
        ids.contains(&g_a.as_str()) && ids.contains(&g_c.as_str()),
        "{ids:?}"
    );

    // The old address: sign-in, the old session and the profile answer `gone` with the record.
    let r = a
        .post(
            "/api/v0/auth/login",
            None,
            Account::new("alice", 1).on(A).login_request("DEV_X"),
        )
        .await;
    assert_eq!(r.status, StatusCode::GONE);
    let e: ApiError = r.json();
    assert_eq!(e.code, ErrorCode::Gone);
    assert_eq!(e.moved.expect("record").to, "alice@b.test");
    assert_eq!(
        a.get("/api/v0/me", Some(&alice_old)).await.status,
        StatusCode::GONE
    );
    assert_eq!(
        a.get("/api/v0/users/alice@a.test", Some(&bob)).await.status,
        StatusCode::GONE
    );

    // An announcement from the new server: a repeat breaks nothing.
    let r = b
        .post(
            "/api/v0/account/announce_move",
            Some(&alice),
            AnnounceMoveRequest {
                record,
                notify: vec!["bob@a.test".into(), "carol@c.test".into()],
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    pump_all(&all).await;
    let list = contacts(&a, &bob).await.contacts;
    assert_eq!(
        list.iter().filter(|c| c.user.starts_with("alice@")).count(),
        1
    );
}

#[tokio::test]
async fn announce_reaches_contacts_when_old_server_is_gone() {
    let net = Net::default();
    let a = TestServer::federated(&net, A, |_| {});
    let b = TestServer::federated(&net, B, |_| {});
    let c = TestServer::federated(&net, C, |_| {});
    let all = [&a, &b, &c];
    let alice_old = Account::new("alice", 1).on(A).register(&a).await;
    let carol = Account::new("carol", 3).on(C).register(&c).await;
    connect(&all, &a, &alice_old, &c, &carol, "carol@c.test").await;

    // The old server is gone.
    net.set_online(A, false);
    let alice = Account::new("alice", 1).on(B).register(&b).await;
    let record =
        MoveRecord::signed("alice@a.test", "alice@b.test", now_ms(), &identity()).expect("sign");
    b.put(
        "/api/v0/account/moved_from",
        &alice,
        MovedRequest {
            record: record.clone(),
        },
    )
    .await;
    let r = b
        .post(
            "/api/v0/account/announce_move",
            Some(&alice),
            AnnounceMoveRequest {
                record,
                notify: vec!["carol@c.test".into()],
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    pump_all(&[&b, &c]).await;
    let list: Vec<String> = contacts(&c, &carol)
        .await
        .contacts
        .into_iter()
        .map(|c| c.user)
        .collect();
    assert_eq!(list, vec!["alice@b.test".to_owned()]);
}

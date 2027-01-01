//! Federation: keys and signatures, profiles, search and keys of other servers' users, to-device
//! messages through the delivery queue (spec 04).

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use common::{Account, Net, TestServer};
use ed25519_dalek::SigningKey;
use http_body_util::BodyExt;
use koksha_proto::contacts::UserSearchResponse;
use koksha_proto::directory::Directory;
use koksha_proto::encoding::{b64_encode, format_ed25519};
use koksha_proto::event::SyncResponse;
use koksha_proto::federation::{PeersResponse, RequestToSign, ServerKeys};
use koksha_proto::keys::{DeviceKeys, KeysClaimResponse, KeysQueryResponse, OneTimeKey};
use koksha_proto::room::{Role, RoomKind};
use koksha_proto::signing::sign_object;
use koksha_proto::user::SignedProfile;
use koksha_proto::{ErrorCode, Event};
use koksha_server::clock::now_ms;
use koksha_server::storage::NewRoom;
use serde_json::json;
use tower::ServiceExt;

const A: &str = "a.test";
const B: &str = "b.test";

struct World {
    net: Net,
    a: TestServer,
    b: TestServer,
    alice: String,
    bob: String,
}

async fn world() -> World {
    let net = Net::default();
    let a = TestServer::federated(&net, A, |_| {});
    let b = TestServer::federated(&net, B, |_| {});
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    let bob = Account::new("bob", 2).on(B).register(&b).await;
    World {
        net,
        a,
        b,
        alice,
        bob,
    }
}

fn device_keys(user: &str) -> DeviceKeys {
    let mut k = DeviceKeys {
        user: user.into(),
        device_id: "DEV_A".into(),
        curve25519: format!("curve25519:{}", b64_encode(&[5; 32])),
        ed25519: format_ed25519(&SigningKey::from_bytes(&[6; 32]).verifying_key()),
        signature: String::new(),
    };
    k.signature = sign_object(&k, &SigningKey::from_bytes(&[9; 32])).expect("sign");
    k
}

/// A shared room of both users on both servers (created by hand).
fn share_room(w: &World) {
    let members = [
        ("alice@a.test".to_owned(), Role::Member),
        ("bob@b.test".to_owned(), Role::Member),
    ];
    for s in [&w.a, &w.b] {
        s.state
            .storage
            .create_room(&NewRoom {
                id: "!shared@a.test",
                kind: RoomKind::Dm,
                name: None,
                dm_key: None,
                members: &members,
                channel: None,
                now: now_ms(),
            })
            .expect("room");
    }
}

async fn sync_events(s: &TestServer, token: &str) -> Vec<Event> {
    s.get("/api/v0/sync?limit=1000", Some(token))
        .await
        .json::<SyncResponse>()
        .items
        .into_iter()
        .map(|i| i.event)
        .collect()
}

#[tokio::test]
async fn public_keys_and_peers() {
    let w = world().await;
    let keys: ServerKeys = w.a.get("/federation/v0/keys", None).await.json();
    assert_eq!(keys.domain, A);
    assert_eq!(keys.keys[0].key, w.a.state.identity.public_key_string());

    // After the exchange the servers know each other.
    let r = w.a.get("/api/v0/users/bob@b.test", Some(&w.alice)).await;
    assert_eq!(r.status, StatusCode::OK);
    let peers: PeersResponse = w.a.get("/federation/v0/peers", None).await.json();
    assert_eq!(peers.peers.len(), 1);
    assert_eq!(peers.peers[0].domain, B);
    let peers: PeersResponse = w.b.get("/federation/v0/peers", None).await.json();
    assert_eq!(
        peers.peers[0].domain, A,
        "the recipient also remembered the sender"
    );
}

#[tokio::test]
async fn signed_directory_of_open_servers() {
    let net = Net::default();
    let a = TestServer::federated(&net, A, |c| c.directory = true);
    let b = TestServer::federated(&net, B, |_| {});
    let c = TestServer::federated(&net, "c.test", |c| {
        c.registration = koksha_proto::discovery::RegistrationMode::Closed;
    });
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    Account::new("bob", 2).on(B).register(&b).await;
    // Before the first check there is no list; B does not publish one at all.
    assert_eq!(
        a.get("/federation/v0/directory", None).await.error(),
        ErrorCode::NotFound
    );
    for who in ["bob@b.test", "carol@c.test"] {
        a.get(&format!("/api/v0/users/{who}"), Some(&alice)).await;
    }

    koksha_server::api::rebuild_directory(&a.state).await;
    koksha_server::api::rebuild_directory(&b.state).await;
    let d: Directory = a.get("/federation/v0/directory", None).await.json();
    let a_key = a.state.identity.public_key_string();
    d.verify(&[&a_key], now_ms()).expect("signature");
    let listed: Vec<(&str, &str)> = d
        .servers
        .iter()
        .map(|e| (e.domain.as_str(), e.server_key.as_str()))
        .collect();
    let b_key = b.state.identity.public_key_string();
    assert_eq!(
        listed,
        [(A, a_key.as_str()), (B, b_key.as_str())],
        "the closed C is not listed"
    );
    assert_eq!(
        b.get("/federation/v0/directory", None).await.error(),
        ErrorCode::NotFound
    );

    // B went offline: the next check does not list it.
    net.set_online(B, false);
    koksha_server::api::rebuild_directory(&a.state).await;
    let d: Directory = a.get("/federation/v0/directory", None).await.json();
    assert_eq!(d.servers.len(), 1);
    let _ = c;
}

#[tokio::test]
async fn pc_server_searches_its_relay() {
    let net = Net::default();
    // A PC server behind relay B: no exchange yet, but B is its neighbour.
    let a = TestServer::federated(&net, A, |c| c.relay_via = Some(format!("https://{B}")));
    let b = TestServer::federated(&net, B, |_| {});
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    let bob = Account::new("bob", 2).on(B).register(&b).await;
    b.put("/api/v0/me/prefs", &bob, json!({"discoverable": true}))
        .await;
    let found: UserSearchResponse = a
        .get("/api/v0/users/search?q=bo", Some(&alice))
        .await
        .json();
    assert_eq!(found.users.len(), 1);
    assert_eq!(found.users[0].user, "bob@b.test");
}

#[tokio::test]
async fn remote_profile_and_search() {
    let w = world().await;
    let p: SignedProfile =
        w.a.get("/api/v0/users/bob@b.test", Some(&w.alice))
            .await
            .json();
    assert_eq!(p.user, "bob@b.test");
    p.verify().expect("profile signature");

    let r = w.a.get("/api/v0/users/nobody@b.test", Some(&w.alice)).await;
    assert_eq!(r.error(), ErrorCode::NotFound);

    // An exact address is always found; by name only those who allowed search.
    let found: UserSearchResponse =
        w.a.get("/api/v0/users/search?q=bob@b.test", Some(&w.alice))
            .await
            .json();
    assert_eq!(found.users.len(), 1);
    let found: UserSearchResponse =
        w.a.get("/api/v0/users/search?q=bo", Some(&w.alice))
            .await
            .json();
    assert!(found.users.is_empty());
    w.b.put("/api/v0/me/prefs", &w.bob, json!({"discoverable": true}))
        .await;
    let found: UserSearchResponse =
        w.a.get("/api/v0/users/search?q=bo", Some(&w.alice))
            .await
            .json();
    assert_eq!(found.users.len(), 1);
    assert_eq!(found.users[0].user, "bob@b.test");

    // The server is unavailable: the profile comes from the cache; for an unknown person the error
    // is "unavailable".
    w.net.set_online(B, false);
    let r = w.a.get("/api/v0/users/bob@b.test", Some(&w.alice)).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = w.a.get("/api/v0/users/carol@b.test", Some(&w.alice)).await;
    assert_eq!(r.error(), ErrorCode::Unavailable);
}

#[tokio::test]
async fn remote_device_keys() {
    let w = world().await;
    let r =
        w.b.put("/api/v0/keys/device", &w.bob, device_keys("bob@b.test"))
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    let otk = OneTimeKey {
        key_id: "k1".into(),
        key: format!("curve25519:{}", b64_encode(&[7; 32])),
    };
    w.b.post(
        "/api/v0/keys/one-time",
        Some(&w.bob),
        json!({"keys": [otk]}),
    )
    .await;

    let q: KeysQueryResponse =
        w.a.post(
            "/api/v0/keys/query",
            Some(&w.alice),
            json!({"users": ["bob@b.test", "alice@a.test"]}),
        )
        .await
        .json();
    assert_eq!(q.devices["bob@b.test"][0].device_id, "DEV_A");
    assert!(q.devices.contains_key("alice@a.test"));

    let c: KeysClaimResponse =
        w.a.post(
            "/api/v0/keys/claim",
            Some(&w.alice),
            json!({"devices": {"bob@b.test": ["DEV_A"]}}),
        )
        .await
        .json();
    assert_eq!(c.keys["bob@b.test"]["DEV_A"].key_id, "k1");

    // Someone who blocked you gives no keys.
    w.b.post(
        "/api/v0/keys/one-time",
        Some(&w.bob),
        json!({"keys": [{"key_id": "k2", "key": otk.key}]}),
    )
    .await;
    w.b.call(
        Method::PUT,
        "/api/v0/blocks/alice@a.test",
        Some(&w.bob),
        None,
    )
    .await;
    let c: KeysClaimResponse =
        w.a.post(
            "/api/v0/keys/claim",
            Some(&w.alice),
            json!({"devices": {"bob@b.test": ["DEV_A"]}}),
        )
        .await
        .json();
    assert!(c.keys.is_empty());
}

#[tokio::test]
async fn to_device_through_outbox_with_retries() {
    let w = world().await;
    let msg = json!({"messages": {"bob@b.test": {"DEV_A": {"ciphertext": "x"}}}});

    // Not possible without a shared room.
    let r = w.a.put("/api/v0/to-device/t1", &w.alice, msg.clone()).await;
    assert_eq!(r.error(), ErrorCode::Forbidden);

    share_room(&w);
    let r = w.a.put("/api/v0/to-device/t2", &w.alice, msg.clone()).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    w.a.state.federation.deliver(B).await;
    let got = sync_events(&w.b, &w.bob).await;
    assert!(
        got.iter()
            .any(|e| matches!(e, Event::ToDevice { sender, .. } if sender == "alice@a.test")),
        "{got:?}"
    );

    // The receiving server is down: the message waits in the queue and leaves when it is back.
    w.net.set_online(B, false);
    let r =
        w.a.put(
            "/api/v0/to-device/t3",
            &w.alice,
            json!({"messages": {"bob@b.test": {"*": {"n": 3}}}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    w.a.state.federation.deliver(B).await;
    assert_eq!(w.a.state.storage.outbox_len(B).expect("len"), 1);
    let srv =
        w.a.state
            .storage
            .fed_server(B)
            .expect("row")
            .expect("known");
    assert!(srv.failures >= 1 && srv.next_try_at > now_ms());

    w.net.set_online(B, true);
    w.a.state.federation.deliver(B).await;
    assert_eq!(w.a.state.storage.outbox_len(B).expect("len"), 0);
    let got = sync_events(&w.b, &w.bob).await;
    let n = got
        .iter()
        .filter(|e| matches!(e, Event::ToDevice { content, .. } if content["n"] == 3))
        .count();
    assert_eq!(n, 1);
}

/// A signed request to `to` on behalf of server `from_key` with domain `origin`.
fn signed(
    method: &str,
    path: &str,
    origin: &str,
    to: &str,
    key: &SigningKey,
    body: &[u8],
) -> Request<Body> {
    let date = now_ms();
    let sig = RequestToSign {
        method,
        path_and_query: path,
        origin,
        destination: to,
        date,
        body,
    }
    .sign(key);
    Request::builder()
        .method(method)
        .uri(path)
        .header("koksha-origin", origin)
        .header("koksha-destination", to)
        .header("koksha-date", date.to_string())
        .header("koksha-key", format_ed25519(&key.verifying_key()))
        .header("koksha-signature", sig)
        .header("content-type", "application/json")
        .body(Body::from(body.to_vec()))
        .expect("request")
}

async fn status(s: &TestServer, req: Request<Body>) -> StatusCode {
    let res = s.app.clone().oneshot(req).await.expect("response");
    let st = res.status();
    let _ = res.into_body().collect().await;
    st
}

#[tokio::test]
async fn signatures_replays_and_deny_list() {
    let net = Net::default();
    let a = TestServer::federated(&net, A, |_| {});
    let b = TestServer::federated(&net, B, |c| c.federation.deny = vec!["evil.test".into()]);
    let _evil = TestServer::federated(&net, "evil.test", |_| {});
    Account::new("bob", 2).on(B).register(&b).await;
    let key = a.state.identity.signing_key().clone();
    let path = "/federation/v0/users/bob@b.test/profile";

    assert_eq!(
        status(&b, signed("GET", path, A, B, &key, b"")).await,
        StatusCode::OK
    );

    // No signature, a foreign key, a wrong server.
    let plain = Request::builder()
        .uri(path)
        .body(Body::empty())
        .expect("req");
    assert_eq!(status(&b, plain).await, StatusCode::UNAUTHORIZED);
    let stranger = SigningKey::from_bytes(&[42; 32]);
    assert_eq!(
        status(&b, signed("GET", path, A, B, &stranger, b"")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(&b, signed("GET", path, A, "c.test", &key, b"")).await,
        StatusCode::UNAUTHORIZED
    );

    // A repeat of the same signature.
    let req = signed("GET", path, A, B, &key, b"");
    let again = Request::builder()
        .uri(path)
        .header("koksha-origin", req.headers()["koksha-origin"].clone())
        .header(
            "koksha-destination",
            req.headers()["koksha-destination"].clone(),
        )
        .header("koksha-date", req.headers()["koksha-date"].clone())
        .header("koksha-key", req.headers()["koksha-key"].clone())
        .header(
            "koksha-signature",
            req.headers()["koksha-signature"].clone(),
        )
        .body(Body::empty())
        .expect("req");
    assert_eq!(status(&b, req).await, StatusCode::OK);
    assert_eq!(status(&b, again).await, StatusCode::UNAUTHORIZED);

    // The body was replaced after signing.
    let mut tampered = signed("PUT", "/federation/v0/send/x1", A, B, &key, b"{}");
    *tampered.body_mut() = Body::from(r#"{"events":[]}"#);
    assert_eq!(status(&b, tampered).await, StatusCode::UNAUTHORIZED);

    // A blocked server.
    let evil_key = _evil.state.identity.signing_key().clone();
    assert_eq!(
        status(&b, signed("GET", path, "evil.test", B, &evil_key, b"")).await,
        StatusCode::FORBIDDEN
    );

    // A repeated transaction gets the same answer.
    let body = br#"{"events":[{"event_id":"$1@a.test"}]}"#;
    assert_eq!(
        status(
            &b,
            signed("PUT", "/federation/v0/send/t9", A, B, &key, body)
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        status(
            &b,
            signed("PUT", "/federation/v0/send/t9", A, B, &key, body)
        )
        .await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn federation_off() {
    let net = Net::default();
    let a = TestServer::federated(&net, A, |c| c.federation.enabled = false);
    let _b = TestServer::federated(&net, B, |_| {});
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    let r = a.get("/api/v0/users/bob@b.test", Some(&alice)).await;
    assert_eq!(r.error(), ErrorCode::Forbidden);
}

// --- contacts and direct chats between servers ----------------------------------

use koksha_proto::contacts::{ContactRequestOutcome, ContactsResponse, NewContactResponse};
use koksha_proto::room::{EventsPage, RoomSummary, RoomsResponse, SendEventResponse};

/// Delivers everything queued in both directions (answers create new events).
async fn pump(w: &World) {
    for _ in 0..3 {
        w.a.state.federation.deliver(B).await;
        w.b.state.federation.deliver(A).await;
    }
}

async fn contacts(s: &TestServer, token: &str) -> ContactsResponse {
    s.get("/api/v0/contacts", Some(token)).await.json()
}

async fn befriend(w: &World) {
    let r: NewContactResponse =
        w.a.post(
            "/api/v0/contacts/requests",
            Some(&w.alice),
            json!({"to": "bob@b.test", "note": "hello"}),
        )
        .await
        .json();
    assert_eq!(r.outcome, ContactRequestOutcome::Pending);
    pump(w).await;
    let c = contacts(&w.b, &w.bob).await;
    assert_eq!(c.incoming.len(), 1, "{c:?}");
    assert_eq!(c.incoming[0].from, "alice@a.test");
    assert_eq!(c.incoming[0].note.as_deref(), Some("hello"));
    let id = c.incoming[0].id.clone();
    let r =
        w.b.post(
            &format!("/api/v0/contacts/requests/{id}/accept"),
            Some(&w.bob),
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    pump(w).await;
}

async fn send_text(s: &TestServer, token: &str, room: &str, txn: &str, text: &str) -> String {
    let r = s
        .put(
            &format!("/api/v0/rooms/{room}/send/{txn}"),
            token,
            json!({"type": "message", "content": {"ciphertext": text}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    r.json::<SendEventResponse>().event_id
}

async fn history(s: &TestServer, token: &str, room: &str) -> Vec<koksha_proto::room::RoomEvent> {
    let p: EventsPage = s
        .get(&format!("/api/v0/rooms/{room}/events"), Some(token))
        .await
        .json();
    p.events
}

#[tokio::test]
async fn contact_request_across_servers() {
    let w = world().await;
    befriend(&w).await;
    let a = contacts(&w.a, &w.alice).await;
    let b = contacts(&w.b, &w.bob).await;
    assert!(a.outgoing.is_empty() && b.incoming.is_empty());
    assert_eq!(a.contacts.len(), 1, "{a:?}");
    assert_eq!(b.contacts.len(), 1, "{b:?}");
}

#[tokio::test]
async fn crossing_requests_become_mutual_and_decline_works() {
    let w = world().await;
    w.a.post(
        "/api/v0/contacts/requests",
        Some(&w.alice),
        json!({"to": "bob@b.test"}),
    )
    .await;
    w.b.post(
        "/api/v0/contacts/requests",
        Some(&w.bob),
        json!({"to": "alice@a.test"}),
    )
    .await;
    pump(&w).await;
    assert_eq!(contacts(&w.a, &w.alice).await.contacts.len(), 1);
    assert_eq!(contacts(&w.b, &w.bob).await.contacts.len(), 1);
    assert!(contacts(&w.a, &w.alice).await.outgoing.is_empty());

    // A declined request disappears on both sides.
    let carol = Account::new("carol", 3).on(A).register(&w.a).await;
    w.a.post(
        "/api/v0/contacts/requests",
        Some(&carol),
        json!({"to": "bob@b.test"}),
    )
    .await;
    pump(&w).await;
    let req = contacts(&w.b, &w.bob).await.incoming[0].id.clone();
    w.b.post(
        &format!("/api/v0/contacts/requests/{req}/decline"),
        Some(&w.bob),
        json!({}),
    )
    .await;
    pump(&w).await;
    assert!(contacts(&w.a, &carol).await.outgoing.is_empty());

    // A request to someone who blocked you does not arrive.
    let dave = Account::new("dave", 4).on(A).register(&w.a).await;
    w.b.call(
        Method::PUT,
        "/api/v0/blocks/dave@a.test",
        Some(&w.bob),
        None,
    )
    .await;
    w.a.post(
        "/api/v0/contacts/requests",
        Some(&dave),
        json!({"to": "bob@b.test"}),
    )
    .await;
    pump(&w).await;
    assert!(contacts(&w.b, &w.bob).await.incoming.is_empty());
}

#[tokio::test]
async fn dm_across_servers() {
    let w = world().await;

    // Without a contact a direct chat cannot be created: the other server refuses.
    let r =
        w.a.post(
            "/api/v0/rooms",
            Some(&w.alice),
            json!({"kind": "dm", "members": ["bob@b.test"]}),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::Forbidden);

    befriend(&w).await;
    let room: RoomSummary =
        w.a.post(
            "/api/v0/rooms",
            Some(&w.alice),
            json!({"kind": "dm", "members": ["bob@b.test"]}),
        )
        .await
        .json();
    assert!(room.room_id.ends_with("@a.test"));
    // A repeat and a counter-creation give the same room.
    let again: RoomSummary =
        w.b.post(
            "/api/v0/rooms",
            Some(&w.bob),
            json!({"kind": "dm", "members": ["alice@a.test"]}),
        )
        .await
        .json();
    assert_eq!(again.room_id, room.room_id);
    let rooms: RoomsResponse = w.b.get("/api/v0/rooms", Some(&w.bob)).await.json();
    assert_eq!(rooms.rooms[0].peer.as_deref(), Some("alice@a.test"));

    let m1 = send_text(&w.a, &w.alice, &room.room_id, "t1", "hello").await;
    pump(&w).await;
    let b_hist = history(&w.b, &w.bob, &room.room_id).await;
    assert!(b_hist.iter().any(|e| e.event_id == m1), "{b_hist:?}");
    assert!(
        b_hist.iter().filter(|e| e.kind == "member").count() == 2,
        "members came from the creator's copy"
    );

    let m2 = send_text(&w.b, &w.bob, &room.room_id, "t1", "and you").await;
    w.b.put(
        &format!("/api/v0/rooms/{}/send/r1", room.room_id),
        &w.bob,
        json!({"type": "reaction", "content": {"target": m1, "key": "👍"}}),
    )
    .await;
    w.b.put(
        &format!("/api/v0/rooms/{}/send/d1", room.room_id),
        &w.bob,
        json!({"type": "redact", "content": {"target": m2}}),
    )
    .await;
    pump(&w).await;
    let a_hist = history(&w.a, &w.alice, &room.room_id).await;
    let reply = a_hist
        .iter()
        .find(|e| e.event_id == m2)
        .expect("the reply arrived");
    assert!(reply.redacted, "the redaction was applied in the copy too");
    assert!(a_hist.iter().any(|e| e.kind == "reaction"));

    // Reading: the mark arrives and is translated to the local seq.
    w.b.post(
        &format!("/api/v0/rooms/{}/read", room.room_id),
        Some(&w.bob),
        json!({"event_id": m1}),
    )
    .await;
    pump(&w).await;
    let my_seq = a_hist.iter().find(|e| e.event_id == m1).expect("m1").seq;
    let got = sync_events(&w.a, &w.alice).await;
    assert!(
        got.iter().any(
            |e| matches!(e, Event::Read { user, seq, .. } if user == "bob@b.test" && *seq == my_seq)
        ),
        "{got:?}"
    );

    // A foreign event cannot be passed off as own: server b cannot send an event from alice.
    w.b.call(
        Method::PUT,
        "/api/v0/blocks/alice@a.test",
        Some(&w.bob),
        None,
    )
    .await;
    let m3 = send_text(&w.a, &w.alice, &room.room_id, "t3", "are you there?").await;
    pump(&w).await;
    let b_hist = history(&w.b, &w.bob, &room.room_id).await;
    assert!(
        !b_hist.iter().any(|e| e.event_id == m3),
        "someone who blocked you gets no messages"
    );
}

// --- groups with members from different servers ---------------------------------

use koksha_proto::room::{Membership, RoomState};

/// Mutual contacts `x@sx` and `y@sy` (through a request and accepting it).
async fn connect(
    net_pump: &[&TestServer],
    sx: &TestServer,
    tx: &str,
    sy: &TestServer,
    ty: &str,
    y_addr: &str,
) {
    sx.post("/api/v0/contacts/requests", Some(tx), json!({"to": y_addr}))
        .await;
    pump_all(net_pump).await;
    let id = contacts(sy, ty).await.incoming[0].id.clone();
    sy.post(
        &format!("/api/v0/contacts/requests/{id}/accept"),
        Some(ty),
        json!({}),
    )
    .await;
    pump_all(net_pump).await;
}

/// Delivers the queues of all servers to each other.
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

#[tokio::test]
async fn group_across_three_servers() {
    let net = Net::default();
    let a = TestServer::federated(&net, A, |_| {});
    let b = TestServer::federated(&net, B, |_| {});
    let c = TestServer::federated(&net, "c.test", |_| {});
    let all = [&a, &b, &c];
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    let bob = Account::new("bob", 2).on(B).register(&b).await;
    let carol = Account::new("carol", 3).on("c.test").register(&c).await;
    connect(&all, &a, &alice, &b, &bob, "bob@b.test").await;
    connect(&all, &a, &alice, &c, &carol, "carol@c.test").await;

    // A group on a.test with members from b and c.
    let room: RoomSummary = a
        .post(
            "/api/v0/rooms",
            Some(&alice),
            json!({"kind": "group", "name": "Three of us", "members": ["bob@b.test", "carol@c.test"]}),
        )
        .await
        .json();
    let id = room.room_id.clone();
    pump_all(&all).await;
    let st: RoomState = b
        .get(&format!("/api/v0/rooms/{id}"), Some(&bob))
        .await
        .json();
    assert_eq!(st.name.as_deref(), Some("Three of us"));
    assert_eq!(
        st.members
            .iter()
            .filter(|m| m.membership == Membership::Join)
            .count(),
        3,
        "{st:?}"
    );

    // A message of a member from b is accepted by the owner and sent to everyone.
    let m = send_text(&b, &bob, &id, "g1", "hello all").await;
    assert!(
        m.ends_with("@a.test"),
        "the id was issued by the owner: {m}"
    );
    pump_all(&all).await;
    for (s, t) in [(&a, &alice), (&c, &carol)] {
        assert!(history(s, t, &id).await.iter().any(|e| e.event_id == m));
    }
    // A repeat with the same txn_id is the same event.
    assert_eq!(send_text(&b, &bob, &id, "g1", "hello all").await, m);

    // Reading from c reaches a.
    c.post(
        &format!("/api/v0/rooms/{id}/read"),
        Some(&carol),
        json!({"event_id": m}),
    )
    .await;
    pump_all(&all).await;
    assert!(
        sync_events(&a, &alice)
            .await
            .iter()
            .any(|e| matches!(e, Event::Read { user, .. } if user == "carol@c.test"))
    );

    // Renaming reaches all copies; a member without rights cannot do it.
    let r = b
        .call(
            Method::PATCH,
            &format!("/api/v0/rooms/{id}"),
            Some(&bob),
            Some(json!({"name": "Hacked"})),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::Forbidden);
    a.call(
        Method::PATCH,
        &format!("/api/v0/rooms/{id}"),
        Some(&alice),
        Some(json!({"name": "Trio"})),
    )
    .await;
    pump_all(&all).await;
    let st: RoomState = c
        .get(&format!("/api/v0/rooms/{id}"), Some(&carol))
        .await
        .json();
    assert_eq!(st.name.as_deref(), Some("Trio"));

    // A member from b leaves: the copies learn about it, they get room_removed.
    let r = b
        .delete(&format!("/api/v0/rooms/{id}/members/bob@b.test"), &bob)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    pump_all(&all).await;
    let st: RoomState = c
        .get(&format!("/api/v0/rooms/{id}"), Some(&carol))
        .await
        .json();
    assert!(
        st.members
            .iter()
            .any(|m| m.user == "bob@b.test" && m.membership == Membership::Leave)
    );
    assert!(
        sync_events(&b, &bob)
            .await
            .iter()
            .any(|e| matches!(e, Event::RoomRemoved { .. }))
    );
    let r = b
        .put(
            &format!("/api/v0/rooms/{id}/send/g2"),
            &bob,
            json!({"type": "message", "content": {}}),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::NotFound);

    // The owner is unavailable: sending from a copy answers "unavailable", the history is in place.
    net.set_online(A, false);
    let r = c
        .put(
            &format!("/api/v0/rooms/{id}/send/g3"),
            &carol,
            json!({"type": "message", "content": {}}),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::Unavailable);
    assert!(
        history(&c, &carol, &id)
            .await
            .iter()
            .any(|e| e.event_id == m)
    );
}

// --- calls, typing and files between servers ------------------------------------

use koksha_proto::call::{CallResponse, JoinCallResponse};
use koksha_proto::files::{UploadResponse, parse_file_uri};
use koksha_server::config::LivekitConfig;

/// Two servers with a direct chat alice@a ↔ bob@b. a has LiveKit, each has its own data directory.
async fn dm_world() -> (World, String) {
    let net = Net::default();
    let dir = |d: &str| {
        std::env::temp_dir().join(format!(
            "koksha-fed-{d}-{}",
            koksha_server::crypto::new_token().replace(['-', '_'], "")
        ))
    };
    let (da, db) = (dir(A), dir(B));
    let a = TestServer::federated(&net, A, |c| {
        c.data_dir = da;
        c.livekit = Some(LivekitConfig {
            url: "wss://lk.a.test".into(),
            key: "key".into(),
            secret: "secret".into(),
        });
    });
    let b = TestServer::federated(&net, B, |c| c.data_dir = db);
    let alice = Account::new("alice", 1).on(A).register(&a).await;
    let bob = Account::new("bob", 2).on(B).register(&b).await;
    let w = World {
        net,
        a,
        b,
        alice,
        bob,
    };
    befriend(&w).await;
    let room: RoomSummary =
        w.a.post(
            "/api/v0/rooms",
            Some(&w.alice),
            json!({"kind": "dm", "members": ["bob@b.test"]}),
        )
        .await
        .json();
    pump(&w).await;
    (w, room.room_id)
}

fn calls_in(events: &[Event]) -> Vec<Option<usize>> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Call { call, .. } => Some(call.as_ref().map(|c| c.members.len())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn call_across_servers() {
    let (w, room) = dm_world().await;
    assert!(room.ends_with("@a.test"));

    // b has no LiveKit of its own, but a runs the call: bob gets access to a's LiveKit.
    let joined: JoinCallResponse =
        w.b.post(
            &format!("/api/v0/rooms/{room}/call/join"),
            Some(&w.bob),
            json!({}),
        )
        .await
        .json();
    assert_eq!(joined.livekit.url, "wss://lk.a.test");
    assert_eq!(joined.call.members[0].user, "bob@b.test");
    pump(&w).await;

    // Alice sees the call on her server, bob on his (a copy of the state).
    assert_eq!(calls_in(&sync_events(&w.a, &w.alice).await), [Some(1)]);
    assert_eq!(calls_in(&sync_events(&w.b, &w.bob).await), [Some(1)]);
    let got: CallResponse =
        w.b.get(&format!("/api/v0/rooms/{room}/call"), Some(&w.bob))
            .await
            .json();
    assert_eq!(
        got.call.map(|c| c.call_id),
        Some(joined.call.call_id.clone())
    );

    // Alice joins, bob sends ping through his server.
    w.a.post(
        &format!("/api/v0/rooms/{room}/call/join"),
        Some(&w.alice),
        json!({}),
    )
    .await;
    let r =
        w.b.post(
            &format!("/api/v0/rooms/{room}/call/ping"),
            Some(&w.bob),
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    // The stream of bob goes through the channel of a.
    let r =
        w.b.post(
            &format!("/api/v0/rooms/{room}/call/stream"),
            Some(&w.bob),
            json!({ "kbps": 200_000 }),
        )
        .await;
    let load: koksha_proto::call::StreamLoad = r.json();
    assert_eq!(load.kbps, Some(85_000));
    pump(&w).await;
    assert_eq!(
        calls_in(&sync_events(&w.b, &w.bob).await),
        [Some(1), Some(2)]
    );

    // Both leave: the call ended on both servers.
    w.b.post(
        &format!("/api/v0/rooms/{room}/call/leave"),
        Some(&w.bob),
        json!({}),
    )
    .await;
    w.a.post(
        &format!("/api/v0/rooms/{room}/call/leave"),
        Some(&w.alice),
        json!({}),
    )
    .await;
    pump(&w).await;
    assert_eq!(
        calls_in(&sync_events(&w.b, &w.bob).await).last(),
        Some(&None)
    );
    let got: CallResponse =
        w.b.get(&format!("/api/v0/rooms/{room}/call"), Some(&w.bob))
            .await
            .json();
    assert!(got.call.is_none());

    // Bob declining alice's call reaches a.
    let started: JoinCallResponse =
        w.a.post(
            &format!("/api/v0/rooms/{room}/call/join"),
            Some(&w.alice),
            json!({}),
        )
        .await
        .json();
    pump(&w).await;
    let r =
        w.b.post(
            &format!("/api/v0/rooms/{room}/call/decline"),
            Some(&w.bob),
            json!({"call_id": started.call.call_id}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    assert!(
        sync_events(&w.a, &w.alice)
            .await
            .iter()
            .any(|e| matches!(e, Event::CallDeclined { user, .. } if user == "bob@b.test"))
    );

    // A foreign server cannot announce a call of a room whose calls it does not run.
    let before = calls_in(&sync_events(&w.a, &w.alice).await).len();
    let fake = koksha_proto::federation::FedEvent::Call {
        room_id: room.clone(),
        call: None,
    };
    w.b.state
        .federation
        .enqueue(
            A,
            &koksha_server::federation::outbox::OutboxItem::Event {
                event: serde_json::to_value(&fake).expect("json"),
            },
        )
        .expect("enqueue");
    pump(&w).await;
    assert_eq!(calls_in(&sync_events(&w.a, &w.alice).await).len(), before);

    // The call's server is unavailable: the error is unavailable.
    w.net.set_online(A, false);
    let r =
        w.b.post(
            &format!("/api/v0/rooms/{room}/call/join"),
            Some(&w.bob),
            json!({}),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::Unavailable);
}

#[tokio::test]
async fn typing_across_servers() {
    let (w, room) = dm_world().await;
    let mut rx = w.b.state.events.subscribe();
    w.a.state
        .federation
        .send_ephemeral(
            B,
            vec![json!({"t": "typing", "room_id": room, "user": "alice@a.test", "on": true})],
        )
        .await;
    let d = rx.try_recv().expect("typing arrived");
    assert!(matches!(&*d.event, Event::Typing { user, on: true, .. } if user == "alice@a.test"));

    // Forgery: a cannot type on behalf of a user of b.
    w.a.state
        .federation
        .send_ephemeral(
            B,
            vec![json!({"t": "typing", "room_id": room, "user": "bob@b.test", "on": true})],
        )
        .await;
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn files_across_servers() {
    let (w, _room) = dm_world().await;
    let data = b"encrypted file bytes".to_vec();
    let up: UploadResponse = w.a.upload(&w.alice, data.clone()).await.json();
    let (domain, id) = parse_file_uri(&up.uri).expect("uri");
    assert_eq!(domain, A);
    let path = format!("/api/v0/files/{domain}/{id}");

    // Bob downloads through his server; the second time from the cache, even without a.
    let r = w.b.get(&path, Some(&w.bob)).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body.as_ref(), data.as_slice());
    w.net.set_online(A, false);
    let r = w.b.get(&path, Some(&w.bob)).await;
    assert_eq!(r.body.as_ref(), data.as_slice());

    // An unknown file of an unavailable server is unavailable, of an available one not_found.
    let missing = format!("/api/v0/files/{A}/{}", "0".repeat(64));
    assert_eq!(
        w.b.get(&missing, Some(&w.bob)).await.error(),
        ErrorCode::Unavailable
    );
    w.net.set_online(A, true);
    assert_eq!(
        w.b.get(&missing, Some(&w.bob)).await.error(),
        ErrorCode::NotFound
    );

    // An outdated cache is erased.
    koksha_server::api::prune_file_cache(&w.b.state.storage, &w.b.state.files, i64::MAX).await;
    w.net.set_online(A, false);
    assert_eq!(
        w.b.get(&path, Some(&w.bob)).await.error(),
        ErrorCode::Unavailable
    );
}

#[tokio::test]
async fn presence_across_servers() {
    let w = world().await;
    befriend(&w).await;
    let bob_id =
        w.b.state
            .storage
            .user_by_name("bob")
            .expect("db")
            .expect("bob")
            .id;
    let ask = || async {
        let r: serde_json::Value =
            w.a.post(
                "/api/v0/presence",
                Some(&w.alice),
                json!({"users": ["bob@b.test", "ghost@b.test"]}),
            )
            .await
            .json();
        r["presence"].clone()
    };
    assert_eq!(
        ask().await,
        json!([{"user": "bob@b.test", "activity": "offline"}])
    );
    let (_conn, changed) =
        w.b.state
            .online
            .connect(bob_id, koksha_server::presence::Device::Active, false);
    assert!(changed);
    assert_eq!(
        ask().await,
        json!([{"user": "bob@b.test", "activity": "online", "status": "online"}])
    );

    // A change of Bob's status reaches Alice at once, as an ephemeral message through her server.
    let mut rx = w.a.state.events.subscribe();
    let r =
        w.b.put("/api/v0/me/prefs", &w.bob, json!({"status": "dnd"}))
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let delivery = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("in time")
        .expect("delivery");
    match &*delivery.event {
        Event::Presence { presence } => {
            assert_eq!(presence.user, "bob@b.test");
            assert_eq!(presence.status, Some(koksha_proto::presence::Status::Dnd));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(delivery.recipients.len(), 1);
}

#[tokio::test]
async fn pins_and_profile_changes_across_servers() {
    let (w, room) = dm_world().await;
    let msg = send_text(&w.a, &w.alice, &room, "pm", "important").await;
    let r =
        w.a.put(
            &format!("/api/v0/rooms/{room}/send/pin1"),
            &w.alice,
            json!({"type": "pin", "content": {"target": msg, "on": true}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    pump(&w).await;
    let r: serde_json::Value =
        w.b.get(&format!("/api/v0/rooms/{room}/pins"), Some(&w.bob))
            .await
            .json();
    assert_eq!(r["events"][0]["event_id"], json!(msg));

    // The ephemeral "profile changed" reaches those who know the person, and only from the person's
    // server.
    let mut rx = w.b.state.events.subscribe();
    w.a.state
        .federation
        .send_ephemeral(
            "b.test",
            vec![
                json!({"t": "profile", "user": "eve@c.test", "to": ["bob@b.test"]}),
                json!({"t": "profile", "user": "alice@a.test", "to": ["bob@b.test"]}),
            ],
        )
        .await;
    loop {
        let d = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("in time")
            .expect("delivery");
        if let Event::Profile { user } = &*d.event {
            assert_eq!(user, "alice@a.test");
            assert_eq!(d.recipients.len(), 1);
            break;
        }
    }
}

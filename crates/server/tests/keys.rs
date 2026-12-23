//! Files, device keys, to-device messages, room key backup.

mod common;

use axum::http::StatusCode;
use common::{Account, TestServer};
use ed25519_dalek::SigningKey;
use koksha_proto::contacts::NewContactRequest;
use koksha_proto::encoding::{b64_encode, format_ed25519};
use koksha_proto::event::SyncResponse;
use koksha_proto::files::{MyFiles, UploadResponse, parse_file_uri};
use koksha_proto::keys::{
    DeviceKeys, KeyBackupBlob, KeysClaimResponse, KeysQueryResponse, OneTimeKey, OneTimeKeysCount,
    OneTimeKeysUpload,
};
use koksha_proto::room::{CreateRoomRequest, RoomKind};
use koksha_proto::signing::sign_object;
use koksha_proto::{ErrorCode, Event};
use serde_json::json;

const ANNA: &str = "anna@test.local";
const SERGEY: &str = "sergey@test.local";

fn curve(seed: u8) -> String {
    format!("curve25519:{}", b64_encode(&[seed; 32]))
}

/// Keys of device DEV_A signed with its key from the profile (`[9; 32]` in tests).
fn device_keys(user: &str, device: &str, sign_with: u8) -> DeviceKeys {
    let mut k = DeviceKeys {
        user: user.into(),
        device_id: device.into(),
        curve25519: curve(5),
        ed25519: format_ed25519(&SigningKey::from_bytes(&[6; 32]).verifying_key()),
        signature: String::new(),
    };
    k.signature = sign_object(&k, &SigningKey::from_bytes(&[sign_with; 32])).expect("sign");
    k
}

fn otk(id: &str, seed: u8) -> OneTimeKey {
    OneTimeKey {
        key_id: id.into(),
        key: curve(seed),
    }
}

async fn sync(s: &TestServer, token: &str) -> Vec<Event> {
    s.get("/api/v0/sync?limit=1000", Some(token))
        .await
        .json::<SyncResponse>()
        .items
        .into_iter()
        .map(|i| i.event)
        .collect()
}

#[tokio::test]
async fn file_upload_download_and_limits() {
    let s = TestServer::with(|c| c.file_max_bytes = 1024);
    let token = Account::new("sergey", 1).register(&s).await;
    let data = b"encrypted bytes".to_vec();

    let r = s.upload(&token, data.clone()).await;
    assert_eq!(r.status, StatusCode::OK);
    let up: UploadResponse = r.json();
    assert_eq!(up.size, data.len() as u64);
    let (domain, id) = parse_file_uri(&up.uri).expect("uri");
    assert_eq!(domain, "test.local");

    let again: UploadResponse = s.upload(&token, data.clone()).await.json();
    assert_eq!(again.uri, up.uri, "equal bytes are one file");

    let path = format!("/api/v0/files/{domain}/{id}");
    let r = s.get(&path, Some(&token)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body.as_ref(), data.as_slice());
    assert_eq!(s.get(&path, None).await.status, StatusCode::UNAUTHORIZED);

    let missing = format!("/api/v0/files/test.local/{}", "0".repeat(64));
    assert_eq!(
        s.get(&missing, Some(&token)).await.status,
        StatusCode::NOT_FOUND
    );
    // The server downloads another server's file by itself; here that server is unavailable.
    let foreign = format!("/api/v0/files/other.org/{}", "1".repeat(64));
    assert_eq!(
        s.get(&foreign, Some(&token)).await.error(),
        ErrorCode::Unavailable
    );
    let bad = "/api/v0/files/test.local/..%2F..%2Fetc";
    assert_eq!(s.get(bad, Some(&token)).await.status, StatusCode::NOT_FOUND);

    let r = s.upload(&token, vec![7; 2048]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = s.upload(&token, Vec::new()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn my_files_delete_and_quota() {
    let s = TestServer::with(|c| c.file_quota_bytes = 100);
    let sergey = Account::new("sergey", 1).register(&s).await;
    let anna = Account::new("anna", 2).register(&s).await;

    let a: UploadResponse = s.upload(&sergey, vec![1; 40]).await.json();
    let b: UploadResponse = s.upload(&sergey, vec![2; 50]).await.json();
    let r = s.upload(&sergey, vec![3; 20]).await;
    assert_eq!(r.error(), ErrorCode::Forbidden, "above the quota");

    let mine: MyFiles = s.get("/api/v0/files", Some(&sergey)).await.json();
    assert_eq!(mine.used, 90);
    assert_eq!(mine.quota, Some(100));
    let uris: Vec<_> = mine.files.iter().map(|f| f.uri.as_str()).collect();
    assert_eq!(uris.len(), 2);
    assert!(uris.contains(&a.uri.as_str()) && uris.contains(&b.uri.as_str()));
    let other: MyFiles = s.get("/api/v0/files", Some(&anna)).await.json();
    assert!(other.files.is_empty() && other.used == 0);

    let (_, id) = parse_file_uri(&a.uri).expect("uri");
    let path = format!("/api/v0/files/{id}");
    assert_eq!(
        s.delete(&path, &anna).await.status,
        StatusCode::NOT_FOUND,
        "foreign"
    );
    assert_eq!(
        s.delete(&path, &sergey).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(s.delete(&path, &sergey).await.status, StatusCode::NOT_FOUND);
    let gone = format!("/api/v0/files/test.local/{id}");
    assert_eq!(
        s.get(&gone, Some(&sergey)).await.status,
        StatusCode::NOT_FOUND
    );

    let mine: MyFiles = s.get("/api/v0/files", Some(&sergey)).await.json();
    assert_eq!(mine.used, 50);
    assert_eq!(s.upload(&sergey, vec![3; 20]).await.status, StatusCode::OK);
}

#[tokio::test]
async fn device_keys_are_checked_against_profile() {
    let s = TestServer::new();
    let sergey = Account::new("sergey", 1).register(&s).await;
    let anna = Account::new("anna", 2).register(&s).await;

    let forged = device_keys(SERGEY, "DEV_A", 8);
    let r = s.put("/api/v0/keys/device", &sergey, forged).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "signed with a wrong key");
    let other_device = device_keys(SERGEY, "DEV_B", 9);
    let r = s.put("/api/v0/keys/device", &sergey, other_device).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "not one's own device");

    let good = device_keys(SERGEY, "DEV_A", 9);
    let r = s.put("/api/v0/keys/device", &sergey, &good).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    let q: KeysQueryResponse = s
        .post(
            "/api/v0/keys/query",
            Some(&anna),
            json!({"users": [SERGEY, "ghost@test.local", "x@other.org"]}),
        )
        .await
        .json();
    assert_eq!(q.devices.len(), 1);
    let got = &q.devices[SERGEY][0];
    assert_eq!(got, &good);
    got.verify(&SigningKey::from_bytes(&[9; 32]).verifying_key())
        .expect("the client can check the signature itself");
}

#[tokio::test]
async fn one_time_keys_claim_fallback_and_low() {
    let s = TestServer::new();
    let sergey = Account::new("sergey", 1).register(&s).await;
    let anna = Account::new("anna", 2).register(&s).await;

    let upload = OneTimeKeysUpload {
        keys: vec![otk("k1", 11), otk("k2", 12)],
        fallback: Some(otk("fb", 13)),
    };
    let c: OneTimeKeysCount = s
        .post("/api/v0/keys/one-time", Some(&sergey), &upload)
        .await
        .json();
    assert_eq!(c.count, 2);
    let bad = OneTimeKeysUpload {
        keys: vec![OneTimeKey {
            key_id: "x".into(),
            key: "curve25519:short".into(),
        }],
        fallback: None,
    };
    let r = s.post("/api/v0/keys/one-time", Some(&sergey), bad).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let claim = || async {
        s.post(
            "/api/v0/keys/claim",
            Some(&anna),
            json!({"devices": {SERGEY: ["DEV_A"]}}),
        )
        .await
        .json::<KeysClaimResponse>()
        .keys[SERGEY]["DEV_A"]
            .key_id
            .clone()
    };
    let first = claim().await;
    let second = claim().await;
    assert_ne!(first, second);
    assert_eq!(
        claim().await,
        "fb",
        "one-time keys are over: the fallback one"
    );
    assert_eq!(claim().await, "fb", "the fallback key is not deleted");

    let low = sync(&s, &sergey)
        .await
        .into_iter()
        .filter(|e| matches!(e, Event::KeysLow { .. }))
        .count();
    assert!(low >= 1, "the owner got keys_low");
}

#[tokio::test]
async fn to_device_needs_shared_room_and_dedups() {
    let s = TestServer::new();
    let sergey = Account::new("sergey", 1).register(&s).await;
    let anna = Account::new("anna", 2).register(&s).await;
    let msg = json!({"messages": {ANNA: {"*": {"algorithm": "olm.v1", "ciphertext": "…"}}}});

    let r = s.put("/api/v0/to-device/t1", &sergey, &msg).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Become contacts and open a direct chat.
    for (from, to) in [(&sergey, ANNA), (&anna, SERGEY)] {
        s.post(
            "/api/v0/contacts/requests",
            Some(from),
            NewContactRequest {
                to: to.into(),
                note: None,
                code: None,
            },
        )
        .await;
    }
    let r = s
        .post(
            "/api/v0/rooms",
            Some(&sergey),
            CreateRoomRequest {
                kind: RoomKind::Dm,
                members: vec![ANNA.into()],
                name: None,
                parent: None,
                voice: false,
                private: false,
            },
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);

    for _ in 0..2 {
        let r = s.put("/api/v0/to-device/t1", &sergey, &msg).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT);
    }
    let got: Vec<Event> = sync(&s, &anna)
        .await
        .into_iter()
        .filter(|e| matches!(e, Event::ToDevice { .. }))
        .collect();
    assert_eq!(got.len(), 1, "a repeated txn_id is not delivered twice");
    match &got[0] {
        Event::ToDevice {
            sender,
            sender_device,
            device_id,
            content,
        } => {
            assert_eq!(sender, SERGEY);
            assert_eq!(sender_device, "DEV_A");
            assert_eq!(device_id, "*");
            assert_eq!(content["algorithm"], "olm.v1");
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn key_backup_versions() {
    let s = TestServer::new();
    let token = Account::new("sergey", 1).register(&s).await;
    assert_eq!(
        s.get("/api/v0/keys/backup", Some(&token)).await.status,
        StatusCode::NOT_FOUND
    );
    let blob = |version| KeyBackupBlob {
        version,
        algorithm: "xchacha20poly1305".into(),
        data: b64_encode(b"room keys"),
    };
    let r = s.put("/api/v0/keys/backup", &token, blob(1)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = s.put("/api/v0/keys/backup", &token, blob(1)).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = s.put("/api/v0/keys/backup", &token, blob(2)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let got: KeyBackupBlob = s.get("/api/v0/keys/backup", Some(&token)).await.json();
    assert_eq!(got, blob(2));
}

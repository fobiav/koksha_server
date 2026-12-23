//! The relay (spec 10 §10.4) for real: two servers on ports, a tunnel from the "PC" to the relay,
//! HTTP and WebSocket to `pc-….relay.test` through the relay.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use koksha_server::config::{Config, RelayConfig};
use koksha_server::{relay, run};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// HTTP/1.0 GET with a Host header: status and body.
async fn get(addr: SocketAddr, host: &str, path: &str) -> (u16, String) {
    let mut s = tokio::net::TcpStream::connect(addr).await.expect("connect");
    s.write_all(format!("GET {path} HTTP/1.0\r\nHost: {host}\r\n\r\n").as_bytes())
        .await
        .expect("write");
    let mut out = String::new();
    s.read_to_string(&mut out).await.expect("read");
    let (head, body) = out.split_once("\r\n\r\n").unwrap_or((&out, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, body.to_owned())
}

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("koksha-relay-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pc_server_works_through_relay() {
    // The relay.
    let mut rc = Config::for_tests(dir("relay"));
    rc.bind = "127.0.0.1:0".parse().expect("addr");
    rc.domain = "relay.test".into();
    rc.relay = Some(RelayConfig {
        domain: "relay.test".into(),
        max: 5,
    });
    let relay_srv = run::start(rc).await.expect("relay");
    let raddr = relay_srv.addr;

    // The server on the "PC": its domain comes from its key, it works through the relay.
    let pc_dir = dir("pc");
    let pc_domain = relay::host_domain(&pc_dir, "relay.test").expect("domain");
    assert!(pc_domain.starts_with("pc-") && pc_domain.ends_with(".relay.test"));
    let mut pc = Config::for_tests(pc_dir);
    pc.bind = "127.0.0.1:0".parse().expect("addr");
    pc.domain = pc_domain.clone();
    pc.public_url = format!("https://{pc_domain}");
    pc.server_name = "Home".into();
    pc.relay_via = Some(format!("http://{raddr}"));
    let pc_srv = run::start(pc).await.expect("pc");

    // Wait for the tunnel: the relay allows a certificate only for an open one.
    let allowed = format!("/relay/v0/allowed?domain={pc_domain}");
    let mut open = false;
    for _ in 0..100 {
        if get(raddr, "relay.test", &allowed).await.0 == 200 {
            open = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(open, "the tunnel did not open");
    assert_eq!(
        get(
            raddr,
            "relay.test",
            "/relay/v0/allowed?domain=pc-aaaaaaaaaaaaaaaaaaaaaaaa.relay.test"
        )
        .await
        .0,
        404
    );

    // HTTP through the relay is answered by the "PC".
    let (status, body) = get(raddr, &pc_domain, "/api/info").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Home"), "{body}");
    let (_, wk) = get(raddr, &pc_domain, "/.well-known/koksha").await;
    assert!(wk.contains(&pc_domain), "{wk}");
    // The relay itself answers with its own.
    let (_, own) = get(raddr, "relay.test", "/.well-known/koksha").await;
    assert!(own.contains("\"domain\":\"relay.test\""), "{own}");

    // WebSocket through the relay: the connection switches, the "PC" server closes it after a wrong
    // first message.
    let mut req = format!("ws://{raddr}/api/v0/ws")
        .into_client_request()
        .expect("req");
    req.headers_mut()
        .insert("host", pc_domain.parse().expect("host"));
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.expect("ws");
    ws.send(Message::text("not auth")).await.expect("send");
    let reply = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("timeout");
    assert!(
        matches!(reply, Some(Ok(Message::Close(_))) | None),
        "{reply:?}"
    );

    // The relay itself contacts its PC server through the tunnel (the pc-… address leads back to
    // the relay from outside and is often unreachable from inside): the server keys are read.
    let remote = relay_srv
        .state
        .federation
        .server(&pc_domain)
        .await
        .expect("keys of the PC server through the tunnel");
    assert_eq!(remote.api, format!("https://{pc_domain}"));
    // Search by name on the relay also looks into open tunnels.
    let label = pc_domain.trim_end_matches(".relay.test");
    assert_eq!(relay_srv.state.tunnels.labels(), vec![label.to_owned()]);

    // The PC stopped: the relay says the server is offline.
    pc_srv.stop().await;
    let mut gone = false;
    for _ in 0..100 {
        if get(raddr, &pc_domain, "/api/info").await.0 == 502 {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone);
    relay_srv.stop().await;
}

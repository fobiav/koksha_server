//! The whole server through `run::start` (this is how the client embeds it, spec 10 §10.1): a real
//! port, `/api/info`, the invite page, stopping.

use std::net::SocketAddr;

use koksha_server::config::Config;
use koksha_server::run;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A simple HTTP/1.0 GET: status and body.
async fn get(addr: SocketAddr, path: &str) -> (String, String) {
    let mut s = tokio::net::TcpStream::connect(addr).await.expect("connect");
    s.write_all(format!("GET {path} HTTP/1.0\r\nHost: x\r\n\r\n").as_bytes())
        .await
        .expect("write");
    let mut out = String::new();
    s.read_to_string(&mut out).await.expect("read");
    let (head, body) = out.split_once("\r\n\r\n").expect("http");
    (
        head.lines().next().unwrap_or_default().to_owned(),
        body.to_owned(),
    )
}

#[tokio::test]
async fn starts_serves_and_stops() {
    let dir = std::env::temp_dir().join(format!("koksha-run-{}", std::process::id()));
    let mut config = Config::for_tests(dir.clone());
    config.bind = "127.0.0.1:0".parse().expect("addr");
    config.public_url = "http://höme.lan:3000".into();
    config.server_name = "Home <test>".into();
    let running = run::start(config).await.expect("start");
    let (status, _) = get(running.addr, "/api/info").await;
    assert!(status.contains("200"), "{status}");

    let (_, page) = get(running.addr, "/join").await;
    assert!(page.contains("Home &lt;test&gt;"));
    assert!(page.contains("koksha://join?server=http%3A%2F%2F"));

    let addr = running.addr;
    running.stop().await;
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
    let _ = std::fs::remove_dir_all(dir);
}

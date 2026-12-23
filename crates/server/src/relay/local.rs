//! Requests of the relay to its own PC servers (`pc-….<relay domain>`) go straight into the tunnel,
//! not over the internet: from outside this address leads back to the relay, and from a container
//! or behind a provider's NAT one's own external address is often unreachable. Other requests use
//! the ordinary transport.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{Request, Uri, header};
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use tokio_util::compat::FuturesAsyncReadCompatExt;

use super::Tunnels;
use crate::federation::transport::{BoxFuture, InStream, OutRequest, STREAM_TIMEOUT, Transport};

/// How long to wait for an answer to an ordinary (not long) request, same as the HTTPS transport.
const TIMEOUT: Duration = Duration::from_secs(20);

pub struct LocalRelayTransport {
    inner: Arc<dyn Transport>,
    tunnels: Tunnels,
    relay_domain: String,
}

impl LocalRelayTransport {
    pub fn new(inner: Arc<dyn Transport>, tunnels: Tunnels, relay_domain: String) -> Self {
        Self {
            inner,
            tunnels,
            relay_domain,
        }
    }

    /// Tunnel label, if the request is to a server behind this relay.
    fn label(&self, url: &Uri) -> Option<String> {
        super::server::label_in(url.host()?, &self.relay_domain)
    }

    async fn via_tunnel(&self, label: &str, uri: Uri, req: OutRequest) -> Result<InStream, String> {
        let opener = self
            .tunnels
            .get(label)
            .ok_or_else(|| "the server behind the relay is offline".to_owned())?;
        let limit = if req.long { STREAM_TIMEOUT } else { TIMEOUT };
        let work = async {
            let stream = opener.open().await?;
            let (mut send, conn) =
                hyper::client::conn::http1::handshake(TokioIo::new(stream.compat()))
                    .await
                    .map_err(|e| e.to_string())?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
            let mut builder = Request::builder()
                .method(req.method)
                .uri(path)
                .header(header::HOST, uri.host().unwrap_or_default());
            for (k, v) in req.headers {
                builder = builder.header(k, v);
            }
            let request = builder
                .body(Full::new(Bytes::from(req.body)))
                .map_err(|e| e.to_string())?;
            let res = send
                .send_request(request)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(res)
        };
        let res = tokio::time::timeout(limit, work)
            .await
            .map_err(|_| "the server behind the relay does not answer".to_owned())??;
        let status = res.status().as_u16();
        let body = res
            .into_body()
            .into_data_stream()
            .map(|r| r.map_err(|e| e.to_string()));
        Ok(InStream {
            status,
            body: Box::pin(body),
        })
    }
}

impl Transport for LocalRelayTransport {
    fn stream(&self, req: OutRequest) -> BoxFuture<'_, Result<InStream, String>> {
        Box::pin(async move {
            let uri: Uri = req.url.parse().map_err(|_| "bad address".to_owned())?;
            match self.label(&uri) {
                Some(label) if self.tunnels.is_open(&label) => {
                    self.via_tunnel(&label, uri, req).await
                }
                _ => self.inner.stream(req).await,
            }
        })
    }
}

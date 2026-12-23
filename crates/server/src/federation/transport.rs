//! How bytes get to another server. The usual way is HTTPS ([`HttpsTransport`]); tests use their
//! own transport (servers in memory).

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::Method;
use futures_util::{Stream, StreamExt};

/// A request to another server.
#[derive(Debug, Clone)]
pub struct OutRequest {
    pub method: Method,
    /// Full address: `https://domain/path?query`.
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
    /// A long request (downloading a file): wait up to [`STREAM_TIMEOUT`] instead of 20 s.
    pub long: bool,
}

/// Answer of another server.
#[derive(Debug, Clone)]
pub struct InResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Answer body in chunks (large files are not kept in memory whole).
pub type BodyStream = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

/// Answer of another server with a streamed body.
pub struct InStream {
    pub status: u16,
    pub body: BodyStream,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Sending a request. The error is a string for the log (network, TLS, timeout). Only
/// [`Transport::stream`] has to be implemented; `send` collects the whole body.
pub trait Transport: Send + Sync {
    fn stream(&self, req: OutRequest) -> BoxFuture<'_, Result<InStream, String>>;

    fn send(&self, req: OutRequest) -> BoxFuture<'_, Result<InResponse, String>> {
        Box::pin(async move {
            let InStream { status, mut body } = self.stream(req).await?;
            let mut out = Vec::new();
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                if out.len() + chunk.len() > RESPONSE_MAX {
                    return Err("the answer is too large".into());
                }
                out.extend_from_slice(&chunk);
            }
            Ok(InResponse { status, body: out })
        })
    }
}

/// Largest answer of another server, except files.
const RESPONSE_MAX: usize = 4 * 1024 * 1024;
/// How long downloading a whole file may take.
pub const STREAM_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// HTTPS through reqwest (rustls, system root certificates).
pub struct HttpsTransport {
    client: reqwest::Client,
}

impl HttpsTransport {
    /// `proxy` — `socks5h://…` or `http://…`; `None` — straight.
    pub fn new(proxy: Option<&str>) -> Result<Self, String> {
        // The rustls crypto provider is ring: it builds without cmake (aws-lc-rs needs it). ring
        // has no post-quantum key exchange, which is not critical for federation.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut client = reqwest::Client::builder();
        if let Some(p) = proxy {
            client = client.proxy(reqwest::Proxy::all(p).map_err(|e| e.to_string())?);
        }
        let client = client
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("koksha-server/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { client })
    }
}

impl Transport for HttpsTransport {
    fn stream(&self, req: OutRequest) -> BoxFuture<'_, Result<InStream, String>> {
        Box::pin(async move {
            let mut r = self.client.request(req.method, &req.url).body(req.body);
            if req.long {
                r = r.timeout(STREAM_TIMEOUT);
            }
            for (k, v) in req.headers {
                r = r.header(k, v);
            }
            let res = r.send().await.map_err(|e| e.to_string())?;
            let status = res.status().as_u16();
            // After an error the stream ends (`None` in the state).
            let body = futures_util::stream::unfold(Some(res), |res| async move {
                let mut res = res?;
                match res.chunk().await {
                    Ok(Some(chunk)) => Some((Ok(chunk), Some(res))),
                    Ok(None) => None,
                    Err(e) => Some((Err(e.to_string()), None)),
                }
            });
            Ok(InStream {
                status,
                body: Box::pin(body),
            })
        })
    }
}

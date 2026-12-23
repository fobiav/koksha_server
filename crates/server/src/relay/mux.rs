//! yamux over a byte stream: one task runs the connection, the others ask it for new outgoing
//! streams and receive incoming ones.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::task::Poll;

use futures_util::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use yamux::{Config, Connection, Mode, Stream};

type OpenReply = oneshot::Sender<Result<Stream, String>>;

/// Opens outgoing streams. An error if the connection is closed.
#[derive(Clone)]
pub struct Opener(mpsc::Sender<OpenReply>);

impl Opener {
    pub async fn open(&self) -> Result<Stream, String> {
        let (tx, rx) = oneshot::channel();
        self.0
            .send(tx)
            .await
            .map_err(|_| "the tunnel is closed".to_owned())?;
        rx.await.map_err(|_| "the tunnel is closed".to_owned())?
    }

    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

/// Starts the connection. The task ends when the connection is closed; incoming streams come to
/// `inbound`.
pub fn spawn<T>(io: T, mode: Mode) -> (Opener, mpsc::Receiver<Stream>, tokio::task::JoinHandle<()>)
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (open_tx, mut open_rx) = mpsc::channel::<OpenReply>(64);
    let (in_tx, in_rx) = mpsc::channel::<Stream>(64);
    let task = tokio::spawn(async move {
        let mut conn = Connection::new(io, Config::default(), mode);
        let mut waiting: VecDeque<OpenReply> = VecDeque::new();
        poll_fn(|cx| {
            loop {
                let mut progress = false;
                while let Poll::Ready(Some(r)) = open_rx.poll_recv(cx) {
                    waiting.push_back(r);
                    progress = true;
                }
                if !waiting.is_empty()
                    && let Poll::Ready(res) = conn.poll_new_outbound(cx)
                {
                    if let Some(reply) = waiting.pop_front() {
                        let _ = reply.send(res.map_err(|e| e.to_string()));
                    }
                    progress = true;
                }
                match conn.poll_next_inbound(cx) {
                    Poll::Ready(Some(Ok(s))) => {
                        // Nobody listens or the queue is full: the stream is closed.
                        let _ = in_tx.try_send(s);
                        progress = true;
                    }
                    Poll::Ready(Some(Err(e))) => {
                        tracing::debug!("tunnel: {e}");
                        return Poll::Ready(());
                    }
                    Poll::Ready(None) => return Poll::Ready(()),
                    Poll::Pending => {}
                }
                if !progress {
                    return Poll::Pending;
                }
            }
        })
        .await;
        for r in waiting {
            let _ = r.send(Err("the tunnel is closed".into()));
        }
    });
    (Opener(open_tx), in_rx, task)
}

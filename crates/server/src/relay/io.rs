//! WebSocket (axum on the relay, tungstenite on the PC) as a byte stream for yamux.

use std::io;
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures_util::io::{AsyncRead, AsyncWrite};
use futures_util::{Sink, Stream};

/// A WebSocket message: binary data, a service one or the end.
pub enum Frame {
    Data(Vec<u8>),
    Control,
    Close,
}

/// Common view of messages of the two WebSocket libraries.
pub trait WsMessage: Sized {
    fn frame(self) -> Frame;
    fn binary(data: Vec<u8>) -> Self;
}

impl WsMessage for axum::extract::ws::Message {
    fn frame(self) -> Frame {
        use axum::extract::ws::Message as M;
        match self {
            M::Binary(b) => Frame::Data(b.to_vec()),
            M::Close(_) => Frame::Close,
            _ => Frame::Control,
        }
    }
    fn binary(data: Vec<u8>) -> Self {
        Self::Binary(data.into())
    }
}

impl WsMessage for tokio_tungstenite::tungstenite::Message {
    fn frame(self) -> Frame {
        use tokio_tungstenite::tungstenite::Message as M;
        match self {
            M::Binary(b) => Frame::Data(b.to_vec()),
            M::Close(_) => Frame::Close,
            _ => Frame::Control,
        }
    }
    fn binary(data: Vec<u8>) -> Self {
        Self::Binary(data.into())
    }
}

/// A byte stream over a WebSocket with messages of type `M`.
pub struct WsIo<S, M> {
    ws: S,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
    _msg: PhantomData<fn() -> M>,
}

impl<S, M> WsIo<S, M> {
    pub fn new(ws: S) -> Self {
        Self {
            ws,
            buf: Vec::new(),
            pos: 0,
            eof: false,
            _msg: PhantomData,
        }
    }
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

impl<S, M, E> AsyncRead for WsIo<S, M>
where
    S: Stream<Item = Result<M, E>> + Unpin,
    M: WsMessage,
    E: std::fmt::Display,
{
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            if self.pos < self.buf.len() {
                let n = out.len().min(self.buf.len() - self.pos);
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                return Poll::Ready(Ok(n));
            }
            if self.eof {
                return Poll::Ready(Ok(0));
            }
            match ready!(Pin::new(&mut self.ws).poll_next(cx)) {
                None => self.eof = true,
                Some(Err(e)) => return Poll::Ready(Err(other(e))),
                Some(Ok(m)) => match m.frame() {
                    Frame::Data(d) => {
                        self.buf = d;
                        self.pos = 0;
                    }
                    Frame::Control => {}
                    Frame::Close => self.eof = true,
                },
            }
        }
    }
}

impl<S, M, E> AsyncWrite for WsIo<S, M>
where
    S: Sink<M, Error = E> + Unpin,
    M: WsMessage,
    E: std::fmt::Display,
{
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        ready!(Pin::new(&mut self.ws).poll_ready(cx)).map_err(other)?;
        Pin::new(&mut self.ws)
            .start_send(M::binary(data.to_vec()))
            .map_err(other)?;
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.ws).poll_flush(cx).map_err(other)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.ws).poll_close(cx).map_err(other)
    }
}

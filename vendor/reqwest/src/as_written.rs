//! Sniper: an HTTP/1 connection that carries the caller's own bytes.
//!
//! hyper writes a request out of a map of valid names and values, and puts its
//! framing right. A request that a tester wrote may be neither. hyper still
//! runs the exchange, with a request that goes nowhere, and reads the answer.

use bytes::{Buf, Bytes};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::client::legacy::connect::{Connected, Connection};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{ready, Context, Poll};

/// How much of an answer is kept as it came.
const ANSWER_KEPT: usize = 256;

#[derive(Clone)]
pub(crate) struct AsWritten {
    pub(crate) request: Bytes,
    pub(crate) answer: Arc<Mutex<Vec<u8>>>,
}

pub(crate) struct AsWrittenConn<T> {
    pub(crate) inner: T,
    pub(crate) sent: AsWritten,
    /// Whether hyper has a request on the connection.
    pub(crate) started: bool,
}

impl<T: Connection> Connection for AsWrittenConn<T> {
    fn connected(&self) -> Connected {
        self.inner.connected()
    }
}

#[cfg(feature = "__tls")]
impl<T: crate::connect::TlsInfoFactory> crate::connect::TlsInfoFactory for AsWrittenConn<T> {
    fn tls_info(&self) -> Option<crate::tls::TlsInfo> {
        self.inner.tls_info()
    }
}

impl<T: Read + Unpin> Read for AsWrittenConn<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        // SAFETY: Passing to a ReadBuf will never de-initialize any bytes.
        let mut read = hyper::rt::ReadBuf::uninit(unsafe { buf.as_mut() });
        ready!(Pin::new(&mut self.inner).poll_read(cx, read.unfilled()))?;
        let came = read.filled();
        let mut answer = self.sent.answer.lock().unwrap_or_else(|e| e.into_inner());
        let room = ANSWER_KEPT.saturating_sub(answer.len()).min(came.len());
        answer.extend_from_slice(&came[..room]);
        let len = came.len();
        // SAFETY: The two cursors are for the same buffer, which `poll_read`
        // filled this far.
        unsafe { buf.advance(len) };
        Poll::Ready(Ok(()))
    }
}

impl<T: Write + Unpin> Write for AsWrittenConn<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.started = true;
        // hyper hangs up once it has an answer and has written its request.
        let _ = ready!(self.as_mut().poll_flush(cx));
        Poll::Ready(Ok(buf.len()))
    }

    /// Keeps the body in a queue of hyper's own, where it counts as unwritten.
    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if !this.started {
            return Pin::new(&mut this.inner).poll_flush(cx);
        }
        // A server may answer and hang up before it has read everything, and
        // that answer is still to be read: an error here would drop it.
        while this.sent.request.has_remaining() {
            match ready!(Pin::new(&mut this.inner).poll_write(cx, &this.sent.request)) {
                Ok(0) | Err(_) => this.sent.request.clear(),
                Ok(written) => this.sent.request.advance(written),
            }
        }
        let _ = ready!(Pin::new(&mut this.inner).poll_flush(cx));
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

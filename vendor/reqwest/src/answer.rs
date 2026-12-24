//! Sniper: an HTTP/1 connection that keeps how the last answer on it began.
//!
//! hyper refuses an answer whose head is not clean, and throws away what it
//! read of it. `Error::answer_began` gives it back.

use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::client::legacy::connect::{Connected, Connection};
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{ready, Context, Poll};

/// How much of an answer is kept as it came.
const KEPT: usize = 16 * 1024;

/// How an answer began, for whoever has the connection's `Connected`.
#[derive(Clone, Default)]
pub(crate) struct Began(Arc<Mutex<Vec<u8>>>);

impl Began {
    pub(crate) fn bytes(&self) -> Vec<u8> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Puts what came at the end of what is kept of an answer, up to its limit.
pub(crate) fn keep(answer: &Mutex<Vec<u8>>, came: &[u8]) {
    let mut answer = answer.lock().unwrap_or_else(|e| e.into_inner());
    let room = KEPT.saturating_sub(answer.len()).min(came.len());
    answer.extend_from_slice(&came[..room]);
}

pub(crate) struct AnswerConn<T> {
    inner: T,
    began: Began,
    /// Whether something came since the last write. What is written then is
    /// the next request, and what comes after it another answer.
    answered: bool,
}

impl<T> AnswerConn<T> {
    pub(crate) fn new(inner: T) -> Self {
        Self {
            inner,
            began: Began::default(),
            answered: false,
        }
    }

    fn writes(&mut self) {
        if std::mem::take(&mut self.answered) {
            self.began.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }
}

impl<T: Connection> Connection for AnswerConn<T> {
    fn connected(&self) -> Connected {
        self.inner.connected().extra(self.began.clone())
    }
}

#[cfg(feature = "__tls")]
impl<T: crate::connect::TlsInfoFactory> crate::connect::TlsInfoFactory for AnswerConn<T> {
    fn tls_info(&self) -> Option<crate::tls::TlsInfo> {
        self.inner.tls_info()
    }
}

impl<T: Read + Unpin> Read for AnswerConn<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        // SAFETY: Passing to a ReadBuf will never de-initialize any bytes.
        let mut read = hyper::rt::ReadBuf::uninit(unsafe { buf.as_mut() });
        ready!(Pin::new(&mut self.inner).poll_read(cx, read.unfilled()))?;
        let came = read.filled();
        keep(&self.began.0, came);
        self.answered = true;
        let len = came.len();
        // SAFETY: The two cursors are for the same buffer, which `poll_read`
        // filled this far.
        unsafe { buf.advance(len) };
        Poll::Ready(Ok(()))
    }
}

impl<T: Write + Unpin> Write for AnswerConn<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.writes();
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.writes();
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

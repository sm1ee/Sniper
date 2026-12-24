//! Sniper: a connection that keeps back a part of what is written on it.
//!
//! The caller says what goes out when, and this puts it on the wire. hyper
//! takes all of it for written, and waits for the answer.

use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::client::legacy::connect::{Connected, Connection};
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};

/// Says what of one connection's bytes goes out. An error ends the connection.
pub trait Holds: Send + Sync + Unpin + 'static {
    /// Takes what was written, and puts at the end of `out` what may go by now.
    /// Wakes `cx` when more may go.
    fn poll_out(
        &mut self,
        cx: &mut Context<'_>,
        written: &[u8],
        out: &mut Vec<u8>,
    ) -> io::Result<()>;
    /// All that it let out has gone, also when that was nothing.
    fn went(&mut self);
    /// Sees what came back.
    fn came(&mut self, read: &[u8]);
}

/// Makes one for a connection, by whether TLS chose HTTP/2 for it.
pub type HoldsEach = Arc<dyn Fn(bool) -> Box<dyn Holds> + Send + Sync>;

pub(crate) struct HeldConn<T> {
    inner: T,
    holds: Box<dyn Holds>,
    out: Vec<u8>,
}

impl<T: Write + Unpin> HeldConn<T> {
    pub(crate) fn new(inner: T, holds: Box<dyn Holds>) -> Self {
        Self {
            inner,
            holds,
            out: Vec::new(),
        }
    }

    fn poll_send(&mut self, cx: &mut Context<'_>, written: &[u8]) -> Poll<io::Result<()>> {
        self.holds.poll_out(cx, written, &mut self.out)?;
        while !self.out.is_empty() {
            match ready!(Pin::new(&mut self.inner).poll_write(cx, &self.out)) {
                Ok(went @ 1..) => drop(self.out.drain(..went)),
                // The other side hung up. No error, or the answer that it gave
                // before would not be read; the read says what became of it.
                _ => {
                    self.out.clear();
                    return Poll::Ready(Ok(()));
                }
            }
        }
        if ready!(Pin::new(&mut self.inner).poll_flush(cx)).is_ok() {
            self.holds.went();
        }
        Poll::Ready(Ok(()))
    }
}

impl<T: Connection> Connection for HeldConn<T> {
    fn connected(&self) -> Connected {
        self.inner.connected()
    }
}

#[cfg(feature = "__tls")]
impl<T: crate::connect::TlsInfoFactory> crate::connect::TlsInfoFactory for HeldConn<T> {
    fn tls_info(&self) -> Option<crate::tls::TlsInfo> {
        self.inner.tls_info()
    }
}

impl<T: Read + Write + Unpin> Read for HeldConn<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        // hyper always reads, and writes only when it has something new. So
        // what was kept back goes out from here.
        if let Poll::Ready(Err(error)) = self.poll_send(cx, &[]) {
            return Poll::Ready(Err(error));
        }
        // SAFETY: Passing to a ReadBuf will never de-initialize any bytes.
        let mut read = hyper::rt::ReadBuf::uninit(unsafe { buf.as_mut() });
        ready!(Pin::new(&mut self.inner).poll_read(cx, read.unfilled()))?;
        self.holds.came(read.filled());
        let len = read.filled().len();
        // SAFETY: The two cursors are for the same buffer, which `poll_read`
        // filled this far.
        unsafe { buf.advance(len) };
        Poll::Ready(Ok(()))
    }
}

impl<T: Write + Unpin> Write for HeldConn<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        // Nothing more is taken before what was let out has gone.
        ready!(self.poll_send(cx, &[]))?;
        match self.poll_send(cx, buf) {
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            _ => Poll::Ready(Ok(buf.len())),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_send(cx, &[])
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

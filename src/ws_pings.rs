//! The pings of a relayed WebSocket, which are for its other side.
//!
//! The library that reads the frames answers a ping where it came from, and
//! cannot be told not to: the server got no ping, and the client a pong from
//! nobody. A pong it only hands over. So each ping is made a pong before the
//! library reads it, and a ping again when it is handed over.

use std::{
    collections::VecDeque,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{ready, Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_tungstenite::{
    tungstenite::{
        protocol::{Role, WebSocketConfig},
        Message,
    },
    WebSocketStream,
};

const PING: u8 = 9;
const PONG: u8 = 10;

/// Of each pong that the library has yet to hand over, whether it was a ping.
#[derive(Clone, Default)]
pub(crate) struct Pings(Arc<Mutex<VecDeque<bool>>>);

impl Pings {
    fn of_these(&self) -> std::sync::MutexGuard<'_, VecDeque<bool>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The message that was sent, of one that the library handed over.
    pub(crate) fn as_sent(&self, message: Message) -> Message {
        match message {
            Message::Pong(payload) if self.of_these().pop_front() == Some(true) => {
                Message::Ping(payload)
            }
            message => message,
        }
    }
}

/// What Sniper takes of a WebSocket. The library's own 16 MiB for one frame ends
/// a connection whose two sides agree on more. There is a limit since the head of
/// a frame claims a length, and the library makes room for that before any of it
/// comes.
pub(crate) fn frames_config() -> WebSocketConfig {
    WebSocketConfig::default().max_frame_size(Some(64 << 20))
}

/// One side of a relay. `read` is what came of its frames already.
pub(crate) async fn side_of_a_relay<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    mut read: Vec<u8>,
    role: Role,
) -> (WebSocketStream<PingsAsPongs<S>>, Pings) {
    let pings = Pings::default();
    let mut stream = PingsAsPongs {
        stream,
        pings: pings.clone(),
        head: Vec::with_capacity(10),
        rest: 0,
    };
    stream.pass(&mut read);
    let side =
        WebSocketStream::from_partially_read(stream, read, role, Some(frames_config())).await;
    (side, pings)
}

pub(crate) struct PingsAsPongs<S> {
    stream: S,
    pings: Pings,
    /// What came of the head of a frame: its two bytes and its longer length.
    head: Vec<u8>,
    /// How much of the frame's mask and payload is still to come.
    rest: u64,
}

impl<S> PingsAsPongs<S> {
    /// Goes through what was read, from the head of one frame to the next.
    fn pass(&mut self, mut read: &mut [u8]) {
        while !read.is_empty() {
            if self.rest > 0 {
                let past = usize::try_from(self.rest).map_or(read.len(), |it| it.min(read.len()));
                self.rest -= past as u64;
                read = &mut read[past..];
                continue;
            }
            if self.head.is_empty() && [PING, PONG].contains(&(read[0] & 0x0f)) {
                self.pings.of_these().push_back(read[0] & 0x0f == PING);
                read[0] = read[0] & 0xf0 | PONG;
            }
            self.head.push(read[0]);
            read = &mut read[1..];
            let Some(second) = self.head.get(1) else {
                continue;
            };
            let long = match second & 0x7f {
                126 => 2,
                127 => 8,
                _ => 0,
            };
            if self.head.len() == 2 + long {
                let length = match long {
                    0 => u64::from(second & 0x7f),
                    _ => (self.head[2..].iter()).fold(0, |all, byte| all << 8 | u64::from(*byte)),
                };
                let mask = if second & 0x80 == 0 { 0 } else { 4 };
                self.rest = length.saturating_add(mask);
                self.head.clear();
            }
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PingsAsPongs<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        read: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = read.filled().len();
        ready!(Pin::new(&mut self.stream).poll_read(context, read))?;
        self.pass(&mut read.filled_mut()[before..]);
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PingsAsPongs<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A frame can come in any pieces, and its payload can look like a ping.
    #[test]
    fn a_ping_is_told_from_what_looks_like_one() {
        let long = [&[0x82, 127, 0, 0, 0, 0, 0, 1, 0, 0][..], &[0x89; 65_536]].concat();
        let masked = [&[0x82, 0xfe, 0, 200, 1, 2, 3, 4][..], &[0x89; 200]].concat();
        let sent = [
            &[0x89, 2, 0x89, 0x8a][..],
            &masked,
            &[0x8a, 0],
            &long,
            &[0x01, 1, 0x89],
            &[0x89, 0x80, 9, 9, 9, 9],
            &[0x80, 1, 0x89],
            &[0x89, 0],
        ];
        let mut wanted = sent.map(<[u8]>::to_vec);
        for ping in [0, 5, 7] {
            wanted[ping][0] = 0x8a;
        }
        for size in [1, 2, 3, 7, 1000, 100_000] {
            let mut side = PingsAsPongs {
                stream: (),
                pings: Pings::default(),
                head: Vec::new(),
                rest: 0,
            };
            let mut read = sent.concat();
            for piece in read.chunks_mut(size) {
                side.pass(piece);
            }
            assert!(read == wanted.concat(), "in pieces of {size}");
            let pings = side.pings.of_these();
            assert_eq!(*pings, [true, false, true, true], "in pieces of {size}");
        }
    }
}

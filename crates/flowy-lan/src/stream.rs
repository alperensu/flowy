//! Response plumbing shared by the host and the loopback gateway: a streamed body fed from a
//! blocking reader, and an I/O wrapper that drops a peer that stops reading.

use std::future::Future;
use std::io::{self, Read};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;

/// A response body. A stream keeps `_hold` (a quota permit, for instance) until hyper drops the
/// body: fully sent, or the connection went away.
pub(crate) enum HostBody {
    Empty,
    Full(Option<Bytes>),
    /// Complete bytes that are sent only while `cancel` is still clear: a revoke that lands
    /// after the check but before the first byte aborts the response (no protected bytes).
    Guarded {
        bytes: Option<Bytes>,
        cancel: Arc<AtomicBool>,
        /// What the bytes were checked against (publish scope, permissions): each (live epoch,
        /// checked epoch).
        scopes: Vec<(Arc<AtomicU64>, u64)>,
    },
    Stream {
        rx: mpsc::Receiver<io::Result<Bytes>>,
        _hold: Option<Box<dyn Send>>,
    },
    /// Complete bytes whose `hold` learns the moment they are handed to the connection
    /// (`handed_over`); dropped before that (connection closed, host stopped) it can undo what
    /// the response was about.
    Held {
        bytes: Option<Bytes>,
        hold: Option<Box<dyn Hold>>,
    },
}

/// Something kept alive until a response body is handed to the connection.
pub(crate) trait Hold: Send {
    fn handed_over(&mut self);
}

impl HostBody {
    pub(crate) fn stream(
        rx: mpsc::Receiver<io::Result<Bytes>>,
        hold: Option<Box<dyn Send>>,
    ) -> Self {
        HostBody::Stream { rx, _hold: hold }
    }
}

impl Body for HostBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match &mut *self {
            HostBody::Empty => Poll::Ready(None),
            HostBody::Full(b) => Poll::Ready(b.take().map(|b| Ok(Frame::data(b)))),
            HostBody::Guarded {
                bytes,
                cancel,
                scopes,
            } => {
                let moved =
                    |(live, seen): &(Arc<AtomicU64>, u64)| live.load(Ordering::SeqCst) != *seen;
                if cancel.load(Ordering::SeqCst) || scopes.iter().any(moved) {
                    *bytes = None;
                    return Poll::Ready(Some(Err(io::Error::other("revoked"))));
                }
                Poll::Ready(bytes.take().map(|b| Ok(Frame::data(b))))
            }
            HostBody::Stream { rx, .. } => rx.poll_recv(cx).map(|o| o.map(|r| r.map(Frame::data))),
            HostBody::Held { bytes, hold } => {
                let frame = bytes.take().map(|b| Ok(Frame::data(b)));
                if frame.is_some()
                    && let Some(mut h) = hold.take()
                {
                    h.handed_over();
                }
                Poll::Ready(frame)
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            HostBody::Empty => true,
            HostBody::Full(b) => b.is_none(),
            HostBody::Guarded { bytes, .. } => bytes.is_none(),
            HostBody::Stream { .. } => false,
            HostBody::Held { bytes, .. } => bytes.is_none(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            HostBody::Full(Some(b)) => SizeHint::with_exact(b.len() as u64),
            HostBody::Guarded { bytes: Some(b), .. } => SizeHint::with_exact(b.len() as u64),
            HostBody::Guarded { bytes: None, .. } => SizeHint::with_exact(0),
            HostBody::Held { bytes: Some(b), .. } => SizeHint::with_exact(b.len() as u64),
            HostBody::Held { bytes: None, .. } => SizeHint::with_exact(0),
            HostBody::Empty | HostBody::Full(None) => SizeHint::with_exact(0),
            HostBody::Stream { .. } => SizeHint::default(),
        }
    }
}

/// Wraps a connection so a write that makes no progress for `stall` fails with `TimedOut`:
/// a peer that stopped reading cannot hold a stream slot or a socket forever.
pub(crate) struct TimedIo<T> {
    inner: T,
    stall: Duration,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<T> TimedIo<T> {
    pub(crate) fn new(inner: T, stall: Duration) -> Self {
        Self {
            inner,
            stall,
            deadline: None,
        }
    }

    fn pending(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let stall = self.stall;
        let d = self
            .deadline
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(stall)));
        if d.as_mut().poll(cx).is_ready() {
            self.deadline = None;
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "yazma ilerlemedi",
            )));
        }
        Poll::Pending
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for TimedIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for TimedIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Ready(r) => {
                self.deadline = None;
                Poll::Ready(r)
            }
            Poll::Pending => match self.pending(cx) {
                Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
                _ => Poll::Pending,
            },
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Ready(r) => {
                self.deadline = None;
                Poll::Ready(r)
            }
            Poll::Pending => match self.pending(cx) {
                Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
                _ => Poll::Pending,
            },
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Reads `count` bytes from `r` and feeds the body channel. Ends early (so the connection is
/// cut and the client sees a short body) when cancelled, when the consumer stalls, or when the
/// source turns out shorter than agreed.
pub(crate) fn pump_reader(
    mut r: impl Read,
    count: u64,
    tx: &mpsc::Sender<io::Result<Bytes>>,
    cancel: &[Arc<AtomicBool>],
    stall: Duration,
) {
    let mut left = count;
    let mut buf = vec![0u8; 64 * 1024];
    while left > 0 {
        if cancel.iter().any(|c| c.load(Ordering::SeqCst)) {
            let _ = tx.try_send(Err(io::Error::other("cut")));
            return;
        }
        let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let n = match r.read(&mut buf[..want]) {
            Ok(0) => {
                let _ = tx.try_send(Err(io::Error::other("source ended early")));
                return;
            }
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                let _ = tx.try_send(Err(io::Error::other("read")));
                return;
            }
        };
        left -= n as u64;
        let mut chunk = Some(Ok(Bytes::copy_from_slice(&buf[..n])));
        let started = Instant::now();
        while let Some(c) = chunk.take() {
            if cancel.iter().any(|c| c.load(Ordering::SeqCst)) {
                return;
            }
            match tx.try_send(c) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => return,
                Err(mpsc::error::TrySendError::Full(c)) => {
                    if started.elapsed() >= stall {
                        return;
                    }
                    chunk = Some(c);
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}

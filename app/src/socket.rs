//! The socket of a client.

use std::future::poll_fn;
use std::io::{self, ErrorKind, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWriteExt, Interest, ReadBuf};
use tokio::net::TcpStream;
use tsr_wire::head::MAX_HEAD;

pub struct Socket {
    stream: TcpStream,
    /// What was read and not used yet.
    pub buffer: Vec<u8>,
}

impl Socket {
    pub fn new(stream: TcpStream) -> Socket {
        let buffer = Vec::new();
        Socket { stream, buffer }
    }

    /// Reads more into the buffer. 0 is the end.
    pub async fn read(&mut self) -> io::Result<usize> {
        poll_fn(|cx| self.poll_read(cx)).await
    }

    fn poll_read(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        let mut part = [0; 4096];
        let mut part = ReadBuf::new(&mut part);
        ready!(Pin::new(&mut self.stream).poll_read(cx, &mut part))?;
        self.buffer.extend_from_slice(part.filled());
        Poll::Ready(Ok(part.filled().len()))
    }

    pub async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stream.write_all(bytes).await
    }

    /// Says that nothing more will come.
    pub async fn finish(&mut self) -> io::Result<()> {
        self.stream.shutdown().await
    }

    /// Waits until the client is gone. What it sends meanwhile is kept: its next requests.
    pub async fn gone(&mut self) -> io::Error {
        poll_fn(|cx| self.poll_gone(cx)).await
    }

    fn poll_gone(&mut self, cx: &mut Context<'_>) -> Poll<io::Error> {
        while self.buffer.len() < MAX_HEAD {
            match ready!(self.poll_read(cx)) {
                Ok(0) => return Poll::Ready(ErrorKind::ConnectionAborted.into()),
                Ok(_) => {}
                Err(error) => return Poll::Ready(error),
            }
        }
        Poll::Pending
    }

    /// Waits until the client takes more, or is gone.
    pub async fn room(&mut self) -> io::Result<()> {
        poll_fn(|cx| {
            if let Poll::Ready(error) = self.poll_gone(cx) {
                return Poll::Ready(Err(error));
            }
            self.stream.poll_write_ready(cx)
        })
        .await
    }

    /// Hands over as much as the client takes now, and says how much that was.
    pub fn give(&mut self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
        let count = self.stream.try_write_vectored(parts)?;
        if count < parts.iter().map(|part| part.len()).sum() {
            // The socket is full: this has tokio wait without another write to be told so.
            let full = || Err::<(), _>(ErrorKind::WouldBlock.into());
            let _ = self.stream.try_io(Interest::WRITABLE, full);
        }
        Ok(count)
    }
}

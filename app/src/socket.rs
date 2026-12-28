//! The socket of a client, with TLS or without.

use std::future::poll_fn;
use std::io::{self, ErrorKind, IoSlice, Write};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWriteExt, Interest, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;
use tsr_wire::head::MAX_HEAD;

/// What is encrypted ahead of a slow client.
const AHEAD: usize = 256 << 10;

enum Stream {
    Plain(TcpStream),
    Secret(Box<TlsStream<TcpStream>>),
}

pub struct Socket {
    stream: Stream,
    /// What was read and not used yet.
    pub buffer: Vec<u8>,
}

impl Socket {
    pub fn plain(stream: TcpStream) -> Socket {
        Socket {
            stream: Stream::Plain(stream),
            buffer: Vec::new(),
        }
    }

    pub fn secret(mut stream: TlsStream<TcpStream>) -> Socket {
        stream.get_mut().1.set_buffer_limit(Some(AHEAD));
        Socket {
            stream: Stream::Secret(Box::new(stream)),
            buffer: Vec::new(),
        }
    }

    pub fn is_secret(&self) -> bool {
        matches!(self.stream, Stream::Secret(_))
    }

    /// Reads more into the buffer. 0 is the end.
    pub async fn read(&mut self) -> io::Result<usize> {
        poll_fn(|cx| self.poll_read(cx)).await
    }

    fn poll_read(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        let mut part = [0; 4096];
        let mut part = ReadBuf::new(&mut part);
        ready!(match &mut self.stream {
            Stream::Plain(stream) => Pin::new(stream).poll_read(cx, &mut part),
            Stream::Secret(stream) => Pin::new(stream).poll_read(cx, &mut part),
        })?;
        self.buffer.extend_from_slice(part.filled());
        Poll::Ready(Ok(part.filled().len()))
    }

    pub async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        match &mut self.stream {
            Stream::Plain(stream) => stream.write_all(bytes).await,
            Stream::Secret(stream) => {
                stream.write_all(bytes).await?;
                stream.flush().await
            }
        }
    }

    /// Says that nothing more will come.
    pub async fn finish(&mut self) -> io::Result<()> {
        match &mut self.stream {
            Stream::Plain(stream) => stream.shutdown().await,
            Stream::Secret(stream) => stream.shutdown().await,
        }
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
            match &mut self.stream {
                Stream::Plain(stream) => stream.poll_write_ready(cx),
                Stream::Secret(stream) => stream.get_ref().0.poll_write_ready(cx),
            }
        })
        .await
    }

    /// Hands over as much as the client takes now, and says how much that was.
    pub fn give(&mut self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
        match &mut self.stream {
            Stream::Plain(stream) => send(stream, parts),
            // The records are made straight from the parts, and only when those before them are
            // gone: that bounds what a slow client costs.
            Stream::Secret(stream) => {
                let (stream, session) = stream.get_mut();
                while session.wants_write() {
                    session.write_tls(&mut Raw(stream))?;
                }
                let count = session.writer().write_vectored(parts)?;
                if count == 0 {
                    return Err(ErrorKind::WriteZero.into());
                }
                while session.wants_write() {
                    match session.write_tls(&mut Raw(stream)) {
                        // The parts are taken all the same.
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        sent => sent?,
                    };
                }
                Ok(count)
            }
        }
    }

    /// Sends what [`Socket::give`] has left behind.
    pub async fn flush(&mut self) -> io::Result<()> {
        match &mut self.stream {
            Stream::Plain(_) => Ok(()),
            Stream::Secret(stream) => stream.flush().await,
        }
    }
}

/// Writes without waiting.
struct Raw<'a>(&'a TcpStream);

impl Write for Raw<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        send(self.0, &[IoSlice::new(bytes)])
    }

    fn write_vectored(&mut self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
        send(self.0, parts)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn send(stream: &TcpStream, parts: &[IoSlice<'_>]) -> io::Result<usize> {
    let count = stream.try_write_vectored(parts)?;
    if count < parts.iter().map(|part| part.len()).sum() {
        // The socket is full: this has tokio wait without another write to be told so.
        let full = || Err::<(), _>(ErrorKind::WouldBlock.into());
        let _ = stream.try_io(Interest::WRITABLE, full);
    }
    Ok(count)
}

//! Reading an HTTP/1.1 response off a stream: its head, then a body framed by `Content-Length`, by
//! chunked coding, or by the end of the connection.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader, ReadBuf};
use tsr_wire::chunked::{Chunked, Next};
use tsr_wire::head::Response;

/// Reads a response head.
pub async fn read_head(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Response> {
    let (mut buffer, mut seen) = (Vec::new(), 0);
    loop {
        let part = reader.fill_buf().await?;
        if part.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let (before, taken) = (buffer.len(), part.len());
        buffer.extend_from_slice(part);
        match Response::parse(&buffer, &mut seen).map_err(|error| invalid(error.to_string()))? {
            Some((head, used)) => {
                reader.consume(used - before);
                return Ok(head);
            }
            None => reader.consume(taken),
        }
    }
}

/// What frames the rest of the stream.
enum Framing {
    /// `Content-Length` bytes to go.
    Length(u64),
    /// Chunked coding.
    Chunked(Chunked),
    /// Until the connection ends.
    Close,
    /// Nothing left.
    Done,
}

/// The body of an HTTP/1.1 response as it arrives: a reader over the connection and the framing
/// the head gave it, so a large body is not collected before the caller sees it. `max` bounds
/// the whole body, so a hostile `Content-Length` or chunk size cannot choose the allocation.
pub struct Body<R> {
    reader: BufReader<R>,
    framing: Framing,
    max: u64,
    /// How many body bytes have been returned so far.
    read: u64,
}

impl<R: AsyncRead + Unpin> Body<R> {
    pub fn new(reader: BufReader<R>, head: &Response, max: u64) -> io::Result<Body<R>> {
        let framing = framing(head, max)?;
        Ok(Body {
            reader,
            framing,
            max,
            read: 0,
        })
    }
}

/// One coding, and that `chunked`, which overrides a length; lengths that differ or carry a sign
/// are refused, whatever frames the body.
fn framing(head: &Response, max: u64) -> io::Result<Framing> {
    let mut codings = head.header_all("transfer-encoding");
    let chunked = match (codings.next(), codings.next()) {
        (None, _) => false,
        (Some(coding), None) if coding.eq_ignore_ascii_case(b"chunked") => true,
        _ => return Err(invalid("unsupported transfer encoding")),
    };
    let mut lengths = head.header_all("content-length");
    let length = match lengths.next() {
        None => None,
        Some(first) => Some(
            std::str::from_utf8(first)
                .ok()
                .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|text| text.parse::<u64>().ok())
                .filter(|_| lengths.all(|other| other == first))
                .ok_or_else(|| invalid("bad Content-Length"))?,
        ),
    };
    if matches!(head.status, 100..=199 | 204 | 304) {
        return Ok(Framing::Done);
    }
    if chunked {
        return Ok(Framing::Chunked(Chunked::default()));
    }
    match length {
        None => Ok(Framing::Close),
        Some(length) if length > max => Err(invalid(format!(
            "response body of {length} bytes exceeds the {max}-byte limit"
        ))),
        Some(length) => Ok(Framing::Length(length)),
    }
}

fn invalid(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.into())
}

impl<R: AsyncRead + Unpin> AsyncRead for Body<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let eof = || io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF");
        let over = |max| invalid(format!("response body exceeds the {max}-byte limit"));
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let left = loop {
            match &mut this.framing {
                Framing::Done | Framing::Length(0) => return Poll::Ready(Ok(())),
                Framing::Length(left) => break *left,
                Framing::Close => break u64::MAX,
                Framing::Chunked(chunked) => match chunked.next() {
                    Next::End => return Poll::Ready(Ok(())),
                    // `read` never exceeds `max`; adding a size the peer chose could overflow.
                    Next::Data(left) if left > this.max - this.read => {
                        return Poll::Ready(Err(over(this.max)));
                    }
                    Next::Data(left) => break left,
                    Next::Framing => {
                        let input = ready!(Pin::new(&mut this.reader).poll_fill_buf(cx))?;
                        if input.is_empty() {
                            return Poll::Ready(Err(eof()));
                        }
                        let used = chunked.feed(input).map_err(invalid)?;
                        Pin::new(&mut this.reader).consume(used);
                    }
                },
            }
        };
        let want = left.min(buf.remaining() as u64) as usize;
        let mut part = ReadBuf::new(buf.initialize_unfilled_to(want));
        ready!(Pin::new(&mut this.reader).poll_read(cx, &mut part))?;
        let n = part.filled().len();
        match &mut this.framing {
            Framing::Close if n == 0 => this.framing = Framing::Done,
            Framing::Close if n as u64 > this.max - this.read => {
                return Poll::Ready(Err(over(this.max)));
            }
            _ if n == 0 => return Poll::Ready(Err(eof())),
            Framing::Length(left) => *left -= n as u64,
            Framing::Chunked(chunked) => chunked.took(n as u64),
            Framing::Close | Framing::Done => {}
        }
        this.read += n as u64;
        buf.advance(n);
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    const LIMIT: u64 = 1000;

    /// Reads a response that arrives `step` bytes at a time.
    async fn read(wire: &[u8], step: usize) -> io::Result<(Response, Vec<u8>)> {
        let (mut near, far) = duplex(step);
        let write = async {
            // The reader may leave first, when it refuses the response.
            let _ = near.write_all(wire).await;
            drop(near);
        };
        let read = async {
            let mut reader = BufReader::with_capacity(step, far);
            let head = read_head(&mut reader).await?;
            let mut body = Vec::new();
            Body::new(reader, &head, LIMIT)?
                .read_to_end(&mut body)
                .await?;
            Ok((head, body))
        };
        tokio::join!(read, write).0
    }

    async fn response(rest: &str) -> io::Result<Vec<u8>> {
        let wire = format!("HTTP/1.1 200 OK\r\n{rest}");
        read(wire.as_bytes(), 4096).await.map(|(_, body)| body)
    }

    #[tokio::test]
    async fn bodies_are_framed_whatever_the_reads_cut() {
        for (wire, status, expected) in [
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello, next",
                200,
                "hello",
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;a=b\r\nhello\r\n6 \r\n world\r\n0\r\nA: b\r\n\r\n",
                200,
                "hello world",
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
                200,
                "hello",
            ),
            ("HTTP/1.0 200 OK\r\n\r\nuntil the end", 200, "until the end"),
            (
                "HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello",
                200,
                "5\r\nhello",
            ),
            ("HTTP/1.1 304 Not Modified\r\n\r\n", 304, ""),
        ] {
            for step in 1..=wire.len() {
                let (head, body) = read(wire.as_bytes(), step).await.unwrap();
                assert_eq!(
                    (head.status, &*body),
                    (status, expected.as_bytes()),
                    "{wire:?}, step {step}"
                );
            }
        }
    }

    #[tokio::test]
    async fn ambiguous_or_broken_framing_is_refused() {
        for rest in [
            "Content-Length: 10\r\n\r\nshort",
            "Content-Length: x\r\n\r\n",
            "Content-Length:\r\n\r\n",
            "Content-Length: +5\r\n\r\nhello",
            "Content-Length: 5\r\nContent-Length: 6\r\n\r\nhello",
            "Transfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: gzip\r\n\r\n0\r\n\r\n",
            "Transfer-Encoding: chunked\r\nContent-Length: +5\r\n\r\n0\r\n\r\n",
            "Transfer-Encoding: chunked\r\n\r\n+5\r\nhello\r\n0\r\n\r\n",
            "Transfer-Encoding: chunked\r\n\r\n5\r\nhello\n0\r\n\r\n",
            "Transfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
        ] {
            assert!(response(rest).await.is_err(), "{rest:?}");
        }
        assert!(read(b"HTTP/1.1 200 OK\r\nA: b\r\n", 9).await.is_err());
    }

    /// Neither a length the server names nor one it does not may choose how much is read.
    #[tokio::test]
    async fn bodies_are_bounded() {
        let full = "x".repeat(LIMIT as usize);
        assert_eq!(response(&format!("\r\n{full}")).await.unwrap().len(), 1000);
        for rest in [
            format!("\r\n{full}x"),
            "Content-Length: 1001\r\n\r\n".to_string(),
            "Transfer-Encoding: chunked\r\n\r\n3e9\r\n".to_string(),
            "Transfer-Encoding: chunked\r\n\r\n5\r\nhello\r\nffffffffffffffff\r\n".to_string(),
        ] {
            let error = response(&rest).await.unwrap_err().to_string();
            assert!(error.ends_with("exceeds the 1000-byte limit"), "{error}");
        }
        let endless = format!("X: {}", "x".repeat(tsr_wire::head::MAX_HEAD));
        let error = response(&endless).await.unwrap_err().to_string();
        assert_eq!(error, "HTTP head too large");
    }
}

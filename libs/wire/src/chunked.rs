//! HTTP/1.1's chunked coding as Go's `net/http` reads it: lines end in CRLF and nothing else, a
//! size is bare hexadecimal digits, and extensions and trailers are dropped but bounded.

/// Longest line, and the longest trailer section, with the line ending.
const MAX_LINE: usize = 4096;
/// Framing beyond 16 bytes a chunk and twice its data that a sender may add up.
const MAX_EXCESS: u64 = 16 * 1024;

/// What the body goes on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Framing, for [`Chunked::feed`].
    Framing,
    /// This many bytes of data, for [`Chunked::took`].
    Data(u64),
    /// Nothing: the body has ended.
    End,
}

#[derive(Clone, Copy, Debug, Default)]
enum State {
    #[default]
    Size,
    Space,
    Extension,
    SizeLf,
    Data,
    DataCr,
    DataLf,
    /// At the start of a trailer line.
    Trailer,
    TrailerName,
    TrailerValue,
    TrailerLf,
    EndLf,
    End,
}

/// A decoder of the framing; the data between goes past it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Chunked {
    state: State,
    /// What is left of the chunk.
    size: u64,
    /// Bytes of the line, or of the trailer section, so far.
    line: usize,
    excess: u64,
}

impl Chunked {
    pub fn next(&self) -> Next {
        match self.state {
            State::Data => Next::Data(self.size),
            State::End => Next::End,
            _ => Next::Framing,
        }
    }

    /// Takes framing off the front of `input`, up to where data starts or the body ends, and
    /// gives its length. An error leaves the decoder unusable.
    pub fn feed(&mut self, input: &[u8]) -> Result<usize, &'static str> {
        for (at, &byte) in input.iter().enumerate() {
            if self.next() != Next::Framing {
                return Ok(at);
            }
            self.push(byte)?;
        }
        Ok(input.len())
    }

    /// `n` bytes of the chunk's data were read, no more than [`Next::Data`] gave.
    pub fn took(&mut self, n: u64) {
        self.size -= n;
        if self.size == 0 {
            self.state = State::DataCr;
        }
    }

    fn push(&mut self, byte: u8) -> Result<(), &'static str> {
        self.line += 1;
        if self.line > MAX_LINE {
            return Err("chunked line too long");
        }
        // In `Size` the line is digits alone.
        let sized = self.line > 1;
        self.state = match (self.state, byte) {
            (State::Size | State::Space, b' ' | b'\t') if sized => State::Space,
            (State::Size | State::Space, b'\r') if sized => State::SizeLf,
            (State::Size, b';') if sized => State::Extension,
            (State::Size, _) => {
                let digit = char::from(byte).to_digit(16);
                let digit = digit.ok_or("invalid byte in chunk length")?;
                if self.line > 16 {
                    return Err("http chunk length too large");
                }
                self.size = (self.size << 4) | u64::from(digit);
                State::Size
            }
            (State::Space, _) => return Err("invalid byte in chunk length"),
            (State::Extension, b'\r') => State::SizeLf,
            (State::Extension, b'\n') => return Err("chunked line ends with bare LF"),
            (State::Extension, _) => State::Extension,
            (State::SizeLf, b'\n') => {
                self.excess = (self.excess + self.line as u64)
                    .saturating_sub(self.size.saturating_mul(2).saturating_add(16));
                if self.excess > MAX_EXCESS {
                    return Err("chunked encoding contains too much non-data");
                }
                self.line = 0;
                if self.size == 0 {
                    State::Trailer
                } else {
                    State::Data
                }
            }
            (State::SizeLf, _) => return Err("invalid CR in chunked line"),
            (State::DataCr, b'\r') => State::DataLf,
            (State::DataLf, b'\n') => {
                self.line = 0;
                State::Size
            }
            (State::Trailer, b'\r') => State::EndLf,
            (State::EndLf, b'\n') => State::End,
            (State::TrailerName, b':') => State::TrailerValue,
            (State::Trailer | State::TrailerName, _) if byte.is_ascii_graphic() && byte != b':' => {
                State::TrailerName
            }
            (State::TrailerValue, b'\r') => State::TrailerLf,
            (State::TrailerLf, b'\n') => State::Trailer,
            (State::TrailerValue, _) if byte != b'\n' => State::TrailerValue,
            (State::Trailer | State::TrailerName | State::TrailerValue, _)
            | (State::TrailerLf | State::EndLf, _) => return Err("malformed trailer"),
            (State::DataCr | State::DataLf | State::Data | State::End, _) => {
                return Err("malformed chunked encoding");
            }
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The data of `wire` read in pieces of `step` bytes, and what is left past the body's end.
    fn decode(wire: &[u8], step: usize) -> Result<(Vec<u8>, usize), &'static str> {
        let (mut chunked, mut data, mut at) = (Chunked::default(), Vec::new(), 0);
        for piece in wire.chunks(step) {
            let mut piece = piece;
            loop {
                let used = match chunked.next() {
                    Next::End => return Ok((data, wire.len() - at)),
                    Next::Data(n) => {
                        let n = piece.len().min(usize::try_from(n).unwrap_or(usize::MAX));
                        data.extend_from_slice(&piece[..n]);
                        chunked.took(n as u64);
                        n
                    }
                    Next::Framing => chunked.feed(piece)?,
                };
                at += used;
                piece = &piece[used..];
                if piece.is_empty() {
                    break;
                }
            }
        }
        match chunked.next() {
            Next::End => Ok((data, wire.len() - at)),
            _ => Err("unexpected EOF"),
        }
    }

    #[test]
    fn bodies_are_read_whatever_the_reads_cut() {
        let long = format!("1;{}\r\nx\r\n0\r\n\r\n", "e".repeat(4092));
        for (case, wire, data, rest) in [
            ("empty", &b"0\r\n\r\n"[..], &b""[..], 0),
            (
                "chunks",
                b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
                b"hello world",
                0,
            ),
            (
                "hex",
                b"A\r\n0123456789\r\na\r\n0123456789\r\n0\r\n\r\n",
                b"01234567890123456789",
                0,
            ),
            (
                "extension",
                b"5;a=\"b;c\"\r\nhello\r\n0;z\r\n\r\n",
                b"hello",
                0,
            ),
            (
                "space at the end",
                b"5 \t\r\nhello\r\n0\r\n\r\n",
                b"hello",
                0,
            ),
            (
                "leading zeros",
                b"0000000000000005\r\nhello\r\n000\r\n\r\n",
                b"hello",
                0,
            ),
            ("trailers", b"1\r\nx\r\n0\r\nA: b\r\nC:\r\n\r\n", b"x", 0),
            ("next message", b"1\r\nx\r\n0\r\n\r\nGET /", b"x", 5),
            ("longest line", long.as_bytes(), b"x", 0),
        ] {
            for step in 1..=wire.len().min(64) {
                assert_eq!(
                    decode(wire, step),
                    Ok((data.to_vec(), rest)),
                    "{case}, step {step}"
                );
            }
        }
    }

    #[test]
    fn what_two_readers_could_frame_differently_is_refused() {
        let line = format!("1;{}\r\nx\r\n0\r\n\r\n", "e".repeat(4093));
        let trailers = format!("0\r\n{}\r\n", "A: b\r\n".repeat(683));
        let padded = format!("1;{}\r\nx\r\n", "e".repeat(2000)).repeat(9) + "0\r\n\r\n";
        for (case, wire, error) in [
            ("no size", &b"\r\n"[..], "invalid byte in chunk length"),
            (
                "only an extension",
                b";a\r\n",
                "invalid byte in chunk length",
            ),
            (
                "sign",
                b"+5\r\nhello\r\n0\r\n\r\n",
                "invalid byte in chunk length",
            ),
            (
                "prefix",
                b"0x5\r\nhello\r\n0\r\n\r\n",
                "invalid byte in chunk length",
            ),
            (
                "space before",
                b" 5\r\nhello\r\n0\r\n\r\n",
                "invalid byte in chunk length",
            ),
            (
                "space inside",
                b"5 ;a\r\nhello\r\n0\r\n\r\n",
                "invalid byte in chunk length",
            ),
            (
                "not UTF-8",
                b"5\xff\r\nhello\r\n0\r\n\r\n",
                "invalid byte in chunk length",
            ),
            (
                "17 digits",
                b"00000000000000005\r\n",
                "http chunk length too large",
            ),
            (
                "LF after a size",
                b"5\nhello\r\n0\r\n\r\n",
                "invalid byte in chunk length",
            ),
            (
                "LF in an extension",
                b"5;a\nhello\r\n0\r\n\r\n",
                "chunked line ends with bare LF",
            ),
            (
                "CR in a line",
                b"5;a\rb\r\nhello\r\n0\r\n\r\n",
                "invalid CR in chunked line",
            ),
            (
                "LF after data",
                b"5\r\nhello\n0\r\n\r\n",
                "malformed chunked encoding",
            ),
            (
                "CR alone after data",
                b"5\r\nhello\r0\r\n\r\n",
                "malformed chunked encoding",
            ),
            (
                "longer data",
                b"5\r\nhelloX\r\n0\r\n\r\n",
                "malformed chunked encoding",
            ),
            ("LF for the end", b"0\r\n\n", "malformed trailer"),
            ("LF in a trailer", b"0\r\nA: b\n\r\n", "malformed trailer"),
            (
                "trailer without a colon",
                b"0\r\nGET / HTTP/1.1\r\n\r\n",
                "malformed trailer",
            ),
            (
                "trailer without a name",
                b"0\r\n: b\r\n\r\n",
                "malformed trailer",
            ),
            ("long line", line.as_bytes(), "chunked line too long"),
            (
                "long trailers",
                trailers.as_bytes(),
                "chunked line too long",
            ),
            (
                "mostly extensions",
                padded.as_bytes(),
                "chunked encoding contains too much non-data",
            ),
            ("cut size", b"5", "unexpected EOF"),
            ("cut data", b"5\r\nhel", "unexpected EOF"),
            ("cut trailers", b"0\r\nA: b\r\n", "unexpected EOF"),
        ] {
            for step in 1..=wire.len().min(64) {
                assert_eq!(decode(wire, step), Err(error), "{case}, step {step}");
            }
        }
    }
}

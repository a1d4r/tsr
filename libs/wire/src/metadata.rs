//! The exchange of the info dictionary between peers, `ut_metadata` (BEP 9).

use crate::bencode::{self, Value};
use crate::torrent;

/// The info dictionary is exchanged in pieces of this size; the last may be shorter.
pub const PIECE: usize = 16 << 10;

/// The payload of an extended message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    /// Asks for a piece.
    Request(u32),
    /// A piece, as long as its place in `total_size` bytes makes it.
    Data {
        piece: u32,
        /// The length of the info dictionary, between 1 and [`torrent::MAX_SIZE`].
        total_size: u32,
        data: &'a [u8],
    },
    /// The peer does not have the piece or will not give it.
    Reject(u32),
    /// Of a type not known here; to be ignored.
    Unknown,
}

impl<'a> Message<'a> {
    pub fn parse(payload: &'a [u8]) -> Result<Message<'a>, &'static str> {
        let (value, data) = bencode::parse_prefix(payload)?;
        let dict = value.dict().ok_or("malformed metadata message")?;
        let number = |key| dict.get(key).and_then(Value::int);
        let kind = number("msg_type").ok_or("metadata message without a type")?;
        if !(0..=2).contains(&kind) {
            return Ok(Message::Unknown);
        }
        let piece = number("piece")
            .and_then(|piece| u32::try_from(piece).ok())
            .ok_or("metadata message without a valid piece")?;
        Ok(match kind {
            0 => Message::Request(piece),
            2 => Message::Reject(piece),
            _ => {
                let total_size = number("total_size")
                    .and_then(|size| u32::try_from(size).ok())
                    .filter(|size| (1..=torrent::MAX_SIZE as u32).contains(size))
                    .ok_or("metadata of a bad size")?;
                if place(total_size as usize, piece).map(|place| place.len()) != Some(data.len()) {
                    return Err("metadata piece of a wrong length");
                }
                Message::Data {
                    piece,
                    total_size,
                    data,
                }
            }
        })
    }

    /// The answer to a request, from an info dictionary of ours.
    pub fn answer(info: &'a [u8], piece: u32) -> Message<'a> {
        match place(info.len(), piece) {
            Some(place) => Message::Data {
                piece,
                total_size: info.len() as u32,
                data: &info[place],
            },
            None => Message::Reject(piece),
        }
    }

    /// Appends the payload. [`Message::Unknown`] writes nothing.
    pub fn encode(&self, out: &mut Vec<u8>) {
        let (kind, piece, total_size, data) = match *self {
            Message::Request(piece) => (0, piece, None, &[][..]),
            Message::Data {
                piece,
                total_size,
                data,
            } => (1, piece, Some(total_size), data),
            Message::Reject(piece) => (2, piece, None, &[][..]),
            Message::Unknown => return,
        };
        out.extend_from_slice(b"d8:msg_type");
        bencode::put_int(out, kind);
        out.extend_from_slice(b"5:piece");
        bencode::put_int(out, piece.into());
        if let Some(size) = total_size {
            out.extend_from_slice(b"10:total_size");
            bencode::put_int(out, size.into());
        }
        out.push(b'e');
        out.extend_from_slice(data);
    }
}

/// Where a piece stands in an info dictionary of `size` bytes.
fn place(size: usize, piece: u32) -> Option<std::ops::Range<usize>> {
    let start = usize::try_from(piece).ok()?.checked_mul(PIECE)?;
    (start < size).then(|| start..size.min(start + PIECE))
}

/// An info dictionary that arrives. Peers may lie about its size, so there is one of these for
/// each size they name.
#[derive(Clone, Debug)]
pub struct Assembler {
    info_hash: [u8; 20],
    bytes: Vec<u8>,
    /// Which pieces are there.
    have: Vec<bool>,
}

impl Assembler {
    /// `size` is what the handshake of a peer says.
    pub fn new(info_hash: [u8; 20], size: u32) -> Result<Assembler, &'static str> {
        let size = size as usize;
        if !(1..=torrent::MAX_SIZE).contains(&size) {
            return Err("metadata of a bad size");
        }
        Ok(Assembler {
            info_hash,
            // Zeroed memory of this size costs nothing until it is written.
            bytes: vec![0; size],
            have: vec![false; size.div_ceil(PIECE)],
        })
    }

    pub fn size(&self) -> u32 {
        self.bytes.len() as u32
    }

    /// How many pieces have come, and how many there are.
    pub fn progress(&self) -> (usize, usize) {
        let have = self.have.iter().filter(|have| **have);
        (have.count(), self.have.len())
    }

    /// The pieces to ask for.
    pub fn missing(&self) -> impl Iterator<Item = u32> {
        (0..)
            .zip(&self.have)
            .filter(|(_, have)| !**have)
            .map(|(piece, _)| piece)
    }

    /// Takes what a [`Message::Data`] brings; a piece that is there already stays. Fails if it is
    /// not of this dictionary. Says whether all pieces are there.
    pub fn add(&mut self, piece: u32, total_size: u32, data: &[u8]) -> Result<bool, &'static str> {
        let place = place(self.bytes.len(), piece)
            .filter(|place| total_size == self.size() && place.len() == data.len())
            .ok_or("metadata piece of another size")?;
        let have = &mut self.have[piece as usize];
        if !*have {
            *have = true;
            self.bytes[place].copy_from_slice(data);
        }
        Ok(self.have.iter().all(|have| *have))
    }

    /// Gives the info dictionary. If it is not the one asked for, somebody who sent a piece lied.
    pub fn finish(self) -> Result<Vec<u8>, &'static str> {
        if torrent::info_hash(&self.bytes) != self.info_hash {
            return Err("metadata does not match the info hash");
        }
        Ok(self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_reads_back() {
        let info = vec![5; PIECE + 3];
        for (message, wire) in [
            (Message::Request(7), &b"d8:msg_typei0e5:piecei7ee"[..]),
            (Message::Reject(7), b"d8:msg_typei2e5:piecei7ee"),
            (
                Message::answer(&info, 1),
                b"d8:msg_typei1e5:piecei1e10:total_sizei16387ee\x05\x05\x05",
            ),
            (Message::answer(&info, 2), b"d8:msg_typei2e5:piecei2ee"),
            (
                Message::answer(&info, u32::MAX),
                b"d8:msg_typei2e5:piecei4294967295ee",
            ),
        ] {
            let mut out = Vec::new();
            message.encode(&mut out);
            assert_eq!(out, wire);
            assert_eq!(Message::parse(wire), Ok(message));
        }
    }

    #[test]
    fn numbers_a_peer_makes_up_are_refused() {
        for wire in [
            "",
            "le",
            "de",
            "d8:msg_typei0ee",
            "d8:msg_typei0e5:piecei-1ee",
            "d8:msg_typei0e5:piecei4294967296ee",
            "d8:msg_typei1e5:piecei-1e10:total_sizei1eex",
            "d8:msg_typei1e5:piecei0eex",
            "d8:msg_typei1e5:piecei0e10:total_sizei0ee",
            "d8:msg_typei1e5:piecei0e10:total_sizei-1eex",
            "d8:msg_typei1e5:piecei0e10:total_sizei4294967297eex",
            "d8:msg_typei1e5:piecei0e10:total_sizei2eex",
            "d8:msg_typei1e5:piecei0e10:total_sizei2eexxx",
            "d8:msg_typei1e5:piecei1e10:total_sizei16384ee",
            "d8:msg_typei1e5:piecei4294967295e10:total_sizei1eex",
        ] {
            assert!(Message::parse(wire.as_bytes()).is_err(), "{wire}");
        }
        let large = [
            &b"d8:msg_typei1e5:piecei0e10:total_sizei10485761ee"[..],
            &[0; PIECE],
        ];
        assert!(Message::parse(&large.concat()).is_err());
        assert_eq!(
            Message::parse(b"d8:msg_typei3e5:piecei-1ee"),
            Ok(Message::Unknown)
        );
    }

    #[test]
    fn a_dictionary_is_put_together() {
        let info: Vec<u8> = (0..PIECE * 2 + 100).map(|at| (at % 251) as u8).collect();
        let size = info.len() as u32;
        let mut parts = Assembler::new(torrent::info_hash(&info), size).unwrap();
        assert_eq!(parts.progress(), (0, 3));
        for (piece, last) in [(2, false), (0, false), (2, false), (1, true)] {
            let message = Message::answer(&info, piece);
            let Message::Data { data, .. } = message else {
                panic!("{message:?}");
            };
            assert_eq!(parts.add(piece, size, data), Ok(last));
        }
        assert_eq!(parts.missing().next(), None);
        // A piece that came twice counts once.
        assert_eq!(parts.progress(), (3, 3));
        assert_eq!(parts.finish(), Ok(info));
    }

    #[test]
    fn foreign_pieces_change_nothing() {
        let mut parts = Assembler::new([0; 20], 20_000).unwrap();
        for (piece, size, length) in [
            (0, 20_001, PIECE),
            (0, 20_000, PIECE - 1),
            (1, 20_000, PIECE),
            (2, 20_000, 0),
            (u32::MAX, 20_000, PIECE),
        ] {
            assert!(parts.add(piece, size, &vec![1; length]).is_err());
        }
        assert!(parts.missing().eq([0, 1]));
        assert_eq!(parts.add(0, 20_000, &[1; PIECE]), Ok(false));
        assert_eq!(parts.add(1, 20_000, &[1; 20_000 - PIECE]), Ok(true));
        assert!(parts.finish().is_err());
        for size in [0, torrent::MAX_SIZE as u32 + 1, u32::MAX] {
            assert!(Assembler::new([0; 20], size).is_err());
        }
    }
}

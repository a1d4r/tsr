//! The peer protocol over a stream: the handshake and the messages of BEP 3, the fast extension
//! (BEP 6) and the envelope of the extension protocol (BEP 10, [`crate::extension`]).

use crate::torrent::{BLOCK, Info};

/// The longest message taken, a block aside. A bitfield of the largest torrent takes 64 KiB.
pub const MAX_MESSAGE: usize = 256 << 10;
/// What stands before the data of a block, its length prefix included.
pub const PIECE_HEADER: usize = 13;
/// The longest block a peer may ask for: 16 KiB is what everyone asks, some old clients more.
const MAX_REQUEST: u32 = 128 << 10;

const PROTOCOL: &[u8; 20] = b"\x13BitTorrent protocol";
const FAST: (usize, u8) = (7, 0x04);
const EXTENDED: (usize, u8) = (5, 0x10);
const DHT: (usize, u8) = (7, 0x01);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handshake {
    reserved: [u8; 8],
    pub info_hash: [u8; 20],
    pub peer_id: [u8; 20],
}

impl Handshake {
    pub const LEN: usize = 68;

    /// Ours: it offers the fast extension and the extension protocol, and asks for the DHT node of
    /// the peer.
    pub fn new(info_hash: [u8; 20], peer_id: [u8; 20]) -> Handshake {
        let mut reserved = [0; 8];
        for (at, bit) in [FAST, EXTENDED, DHT] {
            reserved[at] |= bit;
        }
        Handshake {
            reserved,
            info_hash,
            peer_id,
        }
    }

    pub fn parse(input: &[u8; Handshake::LEN]) -> Result<Handshake, &'static str> {
        let field = |at: usize| std::array::from_fn(|i| input[at + i]);
        if input[..20] != *PROTOCOL {
            return Err("not a BitTorrent handshake");
        }
        Ok(Handshake {
            reserved: std::array::from_fn(|i| input[20 + i]),
            info_hash: field(28),
            peer_id: field(48),
        })
    }

    pub fn encode(&self) -> [u8; Handshake::LEN] {
        let mut out = [0; Handshake::LEN];
        out[..20].copy_from_slice(PROTOCOL);
        out[20..28].copy_from_slice(&self.reserved);
        out[28..48].copy_from_slice(&self.info_hash);
        out[48..].copy_from_slice(&self.peer_id);
        out
    }

    /// Whether the peer speaks the fast extension.
    pub fn fast(&self) -> bool {
        self.reserved[FAST.0] & FAST.1 != 0
    }

    /// Whether the peer speaks the extension protocol.
    pub fn extended(&self) -> bool {
        self.reserved[EXTENDED.0] & EXTENDED.1 != 0
    }
}

/// A part of a piece, as requests and what cancels or refuses them name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Block {
    pub index: u32,
    pub begin: u32,
    pub length: u32,
}

impl Block {
    /// Whether the torrent has this block. Nothing a peer names may be used before this check.
    pub fn is_in(&self, info: &Info) -> bool {
        self.length > 0
            && info.piece_size(self.index).is_some_and(|size| {
                self.begin
                    .checked_add(self.length)
                    .is_some_and(|end| end <= size)
            })
    }
}

/// A message without the data of a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    KeepAlive,
    Choke,
    Unchoke,
    Interested,
    NotInterested,
    Have(u32),
    /// See [`bitfield_fits`].
    Bitfield(&'a [u8]),
    Request(Block),
    Cancel(Block),
    /// The UDP port of the peer's DHT node (BEP 5).
    Port(u16),
    Suggest(u32),
    HaveAll,
    HaveNone,
    Reject(Block),
    AllowedFast(u32),
    /// `id` is 0 for the extension handshake, else one the receiver chose in its own.
    Extended {
        id: u8,
        payload: &'a [u8],
    },
    /// Of an extension not known here; to be ignored.
    Unknown(u8),
}

/// What a peer's stream starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    /// The rest of a message is missing: it takes this many bytes from the start of the input,
    /// or more if that is not enough to tell.
    More(usize),
    /// A message, and how many bytes it took.
    Message(Message<'a>, usize),
    /// A block: its data, `length` bytes, starts [`PIECE_HEADER`] bytes into the input and need
    /// not be there yet.
    Piece(Block),
}

/// Reads the message `input` starts with. An error is final for the connection.
pub fn parse(input: &[u8]) -> Result<Frame<'_>, &'static str> {
    let Some((prefix, rest)) = input.split_first_chunk::<4>() else {
        return Ok(Frame::More(4));
    };
    let length = u32::from_be_bytes(*prefix) as usize;
    if length == 0 {
        return Ok(Frame::Message(Message::KeepAlive, 4));
    }
    if length > MAX_MESSAGE {
        return Err("peer message too long");
    }
    let Some((&id, rest)) = rest.split_first() else {
        return Ok(Frame::More(5));
    };
    if id == 7 {
        let data = (length as u32)
            .checked_sub(9)
            .filter(|data| (1..=BLOCK).contains(data))
            .ok_or("block of a size never requested")?;
        let Some((head, _)) = rest.split_first_chunk::<8>() else {
            return Ok(Frame::More(PIECE_HEADER));
        };
        return Ok(Frame::Piece(Block {
            index: word(head, 0),
            begin: word(head, 4),
            length: data,
        }));
    }
    // A message of a fixed size is not waited for when its length is wrong.
    let fixed = match id {
        0..=3 | 14 | 15 => Some(1),
        4 | 13 | 17 => Some(5),
        6 | 8 | 16 => Some(13),
        9 => Some(3),
        _ => None,
    };
    if fixed.is_some_and(|fixed| fixed != length) {
        return Err("peer message of a wrong length");
    }
    let Some(body) = rest.get(..length - 1) else {
        return Ok(Frame::More(4 + length));
    };
    let block = || {
        let block = Block {
            index: word(body, 0),
            begin: word(body, 4),
            length: word(body, 8),
        };
        match block.length {
            1..=MAX_REQUEST => Ok(block),
            _ => Err("request of a bad size"),
        }
    };
    let message = match id {
        0 => Message::Choke,
        1 => Message::Unchoke,
        2 => Message::Interested,
        3 => Message::NotInterested,
        4 => Message::Have(word(body, 0)),
        5 => Message::Bitfield(body),
        6 => Message::Request(block()?),
        8 => Message::Cancel(block()?),
        9 => Message::Port(u16::from_be_bytes([body[0], body[1]])),
        13 => Message::Suggest(word(body, 0)),
        14 => Message::HaveAll,
        15 => Message::HaveNone,
        16 => Message::Reject(block()?),
        17 => Message::AllowedFast(word(body, 0)),
        20 => {
            let (&id, payload) = body.split_first().ok_or("extended message without an id")?;
            Message::Extended { id, payload }
        }
        id => Message::Unknown(id),
    };
    Ok(Frame::Message(message, 4 + length))
}

/// The big-endian number at `at`, which the caller has checked to be there.
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(std::array::from_fn(|i| bytes[at + i]))
}

/// Whether `bits` is a bitfield for this many pieces: long enough and no longer, no bit set past
/// the last piece.
pub fn bitfield_fits(bits: &[u8], pieces: usize) -> bool {
    let spare = bits.len() * 8;
    bits.len() == pieces.div_ceil(8)
        && bits
            .last()
            .is_none_or(|last| last.trailing_zeros() as usize >= spare - pieces)
}

impl Message<'_> {
    /// Appends the message as sent. [`Message::Unknown`] writes nothing.
    pub fn encode(&self, out: &mut Vec<u8>) {
        let mut put = |id: u8, parts: &[&[u8]]| {
            let length = 1 + parts.iter().map(|part| part.len()).sum::<usize>();
            out.extend_from_slice(&(length as u32).to_be_bytes());
            out.push(id);
            for part in parts {
                out.extend_from_slice(part);
            }
        };
        let block = |block: &Block| {
            let mut out = [0; 12];
            out[..4].copy_from_slice(&block.index.to_be_bytes());
            out[4..8].copy_from_slice(&block.begin.to_be_bytes());
            out[8..].copy_from_slice(&block.length.to_be_bytes());
            out
        };
        match self {
            Message::KeepAlive => out.extend_from_slice(&[0; 4]),
            Message::Choke => put(0, &[]),
            Message::Unchoke => put(1, &[]),
            Message::Interested => put(2, &[]),
            Message::NotInterested => put(3, &[]),
            Message::Have(index) => put(4, &[&index.to_be_bytes()]),
            Message::Bitfield(bits) => put(5, &[bits]),
            Message::Request(request) => put(6, &[&block(request)]),
            Message::Cancel(request) => put(8, &[&block(request)]),
            Message::Port(port) => put(9, &[&port.to_be_bytes()]),
            Message::Suggest(index) => put(13, &[&index.to_be_bytes()]),
            Message::HaveAll => put(14, &[]),
            Message::HaveNone => put(15, &[]),
            Message::Reject(request) => put(16, &[&block(request)]),
            Message::AllowedFast(index) => put(17, &[&index.to_be_bytes()]),
            Message::Extended { id, payload } => put(20, &[&[*id], payload]),
            Message::Unknown(_) => {}
        }
    }
}

/// What goes before the data of a block we send.
pub fn piece_header(block: &Block) -> [u8; PIECE_HEADER] {
    let mut out = [0; PIECE_HEADER];
    out[..4].copy_from_slice(&(9 + block.length).to_be_bytes());
    out[4] = 7;
    out[5..9].copy_from_slice(&block.index.to_be_bytes());
    out[9..].copy_from_slice(&block.begin.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASKED: Block = Block {
        index: 1,
        begin: 2,
        length: 3,
    };

    #[test]
    fn handshakes_carry_the_extensions() {
        let ours = Handshake::new([1; 20], [2; 20]);
        let mut wire = ours.encode();
        assert_eq!(&wire[..20], b"\x13BitTorrent protocol");
        assert_eq!(wire[20..28], [0, 0, 0, 0, 0, 0x10, 0, 0x05]);
        assert_eq!(Handshake::parse(&wire), Ok(ours));
        assert!(ours.fast() && ours.extended());
        wire[20..28].copy_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xef, 0xff, 0xfb]);
        let plain = Handshake::parse(&wire).unwrap();
        assert!(!plain.fast() && !plain.extended());
        wire[19] = b'L';
        assert!(Handshake::parse(&wire).is_err());
    }

    #[test]
    fn messages_are_laid_out_as_specified() {
        for (message, wire) in [
            (Message::KeepAlive, &b"\0\0\0\0"[..]),
            (Message::Choke, b"\0\0\0\x01\x00"),
            (Message::Unchoke, b"\0\0\0\x01\x01"),
            (Message::Interested, b"\0\0\0\x01\x02"),
            (Message::NotInterested, b"\0\0\0\x01\x03"),
            (Message::Have(258), b"\0\0\0\x05\x04\0\0\x01\x02"),
            (Message::Bitfield(b"\xf0\x80"), b"\0\0\0\x03\x05\xf0\x80"),
            (
                Message::Request(ASKED),
                b"\0\0\0\x0d\x06\0\0\0\x01\0\0\0\x02\0\0\0\x03",
            ),
            (
                Message::Cancel(ASKED),
                b"\0\0\0\x0d\x08\0\0\0\x01\0\0\0\x02\0\0\0\x03",
            ),
            (Message::Port(6881), b"\0\0\0\x03\x09\x1a\xe1"),
            (Message::Suggest(7), b"\0\0\0\x05\x0d\0\0\0\x07"),
            (Message::HaveAll, b"\0\0\0\x01\x0e"),
            (Message::HaveNone, b"\0\0\0\x01\x0f"),
            (
                Message::Reject(ASKED),
                b"\0\0\0\x0d\x10\0\0\0\x01\0\0\0\x02\0\0\0\x03",
            ),
            (Message::AllowedFast(7), b"\0\0\0\x05\x11\0\0\0\x07"),
            (
                Message::Extended {
                    id: 3,
                    payload: b"de",
                },
                b"\0\0\0\x04\x14\x03de",
            ),
        ] {
            let mut out = Vec::new();
            message.encode(&mut out);
            assert_eq!(out, wire, "{message:?}");
            out.extend_from_slice(b"next");
            assert_eq!(parse(&out), Ok(Frame::Message(message, wire.len())));
            for end in 0..wire.len() {
                let Ok(Frame::More(needed)) = parse(&wire[..end]) else {
                    panic!("{message:?} cut at {end}");
                };
                assert!(needed > end && needed <= wire.len().max(5), "{message:?}");
            }
        }
        assert_eq!(
            parse(b"\0\0\0\x03\x63ab"),
            Ok(Frame::Message(Message::Unknown(0x63), 7))
        );
    }

    #[test]
    fn a_block_is_announced_before_its_data_arrives() {
        let block = Block {
            index: 5,
            begin: 16384,
            length: 16384,
        };
        let wire = piece_header(&block);
        assert_eq!(wire, *b"\0\0\x40\x09\x07\0\0\0\x05\0\0\x40\0");
        assert_eq!(parse(&wire), Ok(Frame::Piece(block)));
        for end in 5..wire.len() {
            assert_eq!(parse(&wire[..end]), Ok(Frame::More(PIECE_HEADER)));
        }
    }

    #[test]
    fn bad_lengths_are_refused_before_the_message_is_waited_for() {
        for (case, wire) in [
            ("endless", &b"\xff\xff\xff\xff\x05"[..]),
            ("above the limit", b"\0\x04\0\x01\x14"),
            ("choke with a body", b"\0\0\0\x02\x00"),
            ("short have", b"\0\0\0\x04\x04"),
            ("long request", b"\0\0\0\x0e\x06"),
            ("port", b"\0\0\0\x05\x09"),
            ("block without a header", b"\0\0\0\x08\x07"),
            ("block without data", b"\0\0\0\x09\x07"),
            ("block above 16 KiB", b"\0\0\x40\x0a\x07"),
            ("extended without an id", b"\0\0\0\x01\x14"),
            (
                "request for nothing",
                b"\0\0\0\x0d\x06\0\0\0\x01\0\0\0\x02\0\0\0\0",
            ),
            (
                "request for 4 GiB",
                b"\0\0\0\x0d\x06\0\0\0\x01\0\0\0\x02\xff\xff\xff\xff",
            ),
        ] {
            assert!(parse(wire).is_err(), "{case}");
        }
    }

    #[test]
    fn blocks_are_checked_against_the_torrent() {
        let info = Info {
            name: String::new(),
            length: 40_000,
            piece_length: 32768,
            pieces: Box::new([[0; 20]; 2]),
            files: Vec::new(),
            private: false,
        };
        for (index, begin, length, expected) in [
            (0, 0, 16384, true),
            (0, 16384, 16384, true),
            (0, 16385, 16384, false),
            (1, 0, 7232, true),
            (1, 0, 7233, false),
            (1, 7231, 1, true),
            (1, 7232, 0, false),
            (2, 0, 1, false),
            (0, u32::MAX, 2, false),
            (u32::MAX, 0, 1, false),
        ] {
            let block = Block {
                index,
                begin,
                length,
            };
            assert_eq!(block.is_in(&info), expected, "{block:?}");
        }
    }

    #[test]
    fn bitfields_have_no_spare_bits_set() {
        for (bits, pieces, expected) in [
            (&[0xff, 0x80][..], 9, true),
            (&[0xff, 0xc0], 9, false),
            (&[0xff], 8, true),
            (&[0xff], 9, false),
            (&[0xff, 0x00], 8, false),
            (&[0x00], 1, true),
            (&[], 0, true),
            (&[], 1, false),
        ] {
            assert_eq!(bitfield_fits(bits, pieces), expected, "{bits:?} {pieces}");
        }
    }
}

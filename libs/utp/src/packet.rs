//! The datagram of BEP 29: a header, extensions, and for data what it carries.

/// The header without extensions.
pub const HEADER: usize = 20;
/// The most a selective acknowledgment can carry: whole words, their length in one byte.
pub const MAX_SACK: usize = 252;

const VERSION: u8 = 1;
const SACK: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Data,
    Fin,
    State,
    Reset,
    Syn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    pub id: u16,
    /// When it was sent, in microseconds of the sender's own clock.
    pub timestamp: u32,
    /// How long the last packet the other way took, by the difference of the two clocks.
    pub delay: u32,
    /// How many bytes the sender can still take.
    pub window: u32,
    pub seq: u16,
    pub ack: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    pub header: Header,
    /// Bit `i`, the lowest of the first byte being 0, tells that `ack + 2 + i` has arrived.
    pub sack: Option<&'a [u8]>,
    pub payload: &'a [u8],
}

/// Reads a datagram; `None` is not uTP or is broken.
pub fn parse(datagram: &[u8]) -> Option<Packet<'_>> {
    let (head, mut rest) = datagram.split_first_chunk::<HEADER>()?;
    let kind = match (head[0] >> 4, head[0] & 15) {
        (0, VERSION) => Kind::Data,
        (1, VERSION) => Kind::Fin,
        (2, VERSION) => Kind::State,
        (3, VERSION) => Kind::Reset,
        (4, VERSION) => Kind::Syn,
        _ => return None,
    };
    let half = |at| u16::from_be_bytes([head[at], head[at + 1]]);
    let word = |at| u32::from_be_bytes(std::array::from_fn(|i| head[at + i]));
    let (mut extension, mut sack) = (head[1], None);
    while extension != 0 {
        let (&[next, length], after) = rest.split_first_chunk()?;
        let (body, after) = after.split_at_checked(length.into())?;
        if extension == SACK {
            // The specification asks for whole words, but libtorrent sends any length.
            sack = sack.or(Some(body));
        }
        (extension, rest) = (next, after);
    }
    Some(Packet {
        header: Header {
            kind,
            id: half(2),
            timestamp: word(4),
            delay: word(8),
            window: word(12),
            seq: half(16),
            ack: half(18),
        },
        sack,
        payload: rest,
    })
}

impl Header {
    pub fn encode(&self) -> [u8; HEADER] {
        let mut out = [0; HEADER];
        out[0] = (self.kind as u8) << 4 | VERSION;
        out[2..4].copy_from_slice(&self.id.to_be_bytes());
        out[4..8].copy_from_slice(&self.timestamp.to_be_bytes());
        out[8..12].copy_from_slice(&self.delay.to_be_bytes());
        out[12..16].copy_from_slice(&self.window.to_be_bytes());
        out[16..18].copy_from_slice(&self.seq.to_be_bytes());
        out[18..].copy_from_slice(&self.ack.to_be_bytes());
        out
    }

    /// The header with a selective acknowledgment of up to [`MAX_SACK`] bytes, whole words.
    pub fn encode_with_sack(&self, sack: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER + 2 + sack.len());
        out.extend(self.encode());
        out[1] = SACK;
        out.extend([0, sack.len() as u8]);
        out.extend(sack);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: Header = Header {
        kind: Kind::State,
        id: 0x0102,
        timestamp: 0x0304_0506,
        delay: 0x0708_090a,
        window: 0x0b0c_0d0e,
        seq: 0x0f10,
        ack: 0x1112,
    };

    #[test]
    fn a_header_has_the_layout_of_the_specification() {
        let wire: Vec<u8> = [0x21, 0].into_iter().chain(1..=0x12).collect();
        assert_eq!(HEAD.encode()[..], wire);
        let mut datagram = wire;
        datagram.extend(b"body");
        let packet = parse(&datagram).unwrap();
        assert_eq!((packet.header, packet.payload), (HEAD, &b"body"[..]));
        assert_eq!(packet.sack, None);
    }

    #[test]
    fn extensions_are_walked_and_unknown_ones_skipped() {
        let mut datagram = HEAD.encode_with_sack(&[1, 2, 3]);
        assert_eq!(parse(&datagram).unwrap().sack, Some(&[1, 2, 3][..]));
        datagram[1] = 9;
        datagram[HEADER] = 8;
        datagram.extend([0, 2, 7, 7]);
        datagram.extend(b"body");
        let packet = parse(&datagram).unwrap();
        assert_eq!(packet.sack, None);
        assert_eq!(packet.payload, b"body");
    }

    #[test]
    fn broken_datagrams_are_refused() {
        let good = HEAD.encode_with_sack(&[0; 8]);
        for end in 0..good.len() {
            assert_eq!(parse(&good[..end]), None, "cut at {end}");
        }
        for (at, value) in [(0, 0x20), (0, 0x22), (0, 0x51)] {
            let mut bad = good.clone();
            bad[at] = value;
            assert_eq!(parse(&bad), None, "byte {at} is {value:#x}");
        }
    }
}

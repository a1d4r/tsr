//! The handshake of the extension protocol (BEP 10): which extensions a peer takes and under
//! which message ids. With it the smallest of them, `lt_donthave` (BEP 54).

use crate::bencode::{self, Value};
use crate::torrent;

/// The ids peers send us the messages of an extension under.
pub const UT_METADATA: u8 = 1;
pub const UT_PEX: u8 = 2;
pub const LT_DONTHAVE: u8 = 3;
pub const UT_HOLEPUNCH: u8 = 4;

/// The most requests taken or kept in flight, whatever a peer says it queues.
pub const MAX_REQUESTS: u32 = 250;

/// What a handshake says. A peer may send another later: what is `None` in it has not changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Handshake<'a> {
    /// The ids the peer wants the messages of an extension under; 0 if it takes none any more.
    pub ut_metadata: Option<u8>,
    pub ut_pex: Option<u8>,
    pub lt_donthave: Option<u8>,
    pub ut_holepunch: Option<u8>,
    /// The length of the info dictionary, between 1 and [`torrent::MAX_SIZE`].
    pub metadata_size: Option<u32>,
    /// The port where the sender takes connections. Peers tell it to others.
    pub port: Option<u16>,
    /// How many requests the peer queues, between 1 and [`MAX_REQUESTS`].
    pub reqq: Option<u32>,
    /// The name and version of the client, in no particular encoding.
    pub client: Option<&'a [u8]>,
}

impl<'a> Handshake<'a> {
    pub fn parse(payload: &'a [u8]) -> Result<Handshake<'a>, &'static str> {
        // Some clients pad the dictionary.
        let (value, _) = bencode::parse_prefix(payload)?;
        let dict = value.dict().ok_or("malformed extension handshake")?;
        let mut out = Handshake::default();
        for (name, id) in dict
            .get("m")
            .and_then(Value::dict)
            .into_iter()
            .flat_map(|ids| ids.iter())
        {
            let id = id.int().and_then(|id| u8::try_from(id).ok());
            match name {
                b"ut_metadata" => out.ut_metadata = id,
                b"ut_pex" => out.ut_pex = id,
                b"lt_donthave" => out.lt_donthave = id,
                b"ut_holepunch" => out.ut_holepunch = id,
                _ => {}
            }
        }
        out.metadata_size = dict
            .get("metadata_size")
            .and_then(Value::int)
            .filter(|size| (1..=torrent::MAX_SIZE as i64).contains(size))
            .map(|size| size as u32);
        out.port = dict
            .get("p")
            .and_then(Value::int)
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port != 0);
        out.reqq = dict
            .get("reqq")
            .and_then(Value::int)
            .map(|count| count.clamp(1, i64::from(MAX_REQUESTS)) as u32);
        out.client = dict.get("v").and_then(Value::bytes);
        Ok(out)
    }

    /// Appends the payload of the message with id 0.
    pub fn encode(&self, out: &mut Vec<u8>) {
        // Keys go in order.
        out.extend_from_slice(b"d1:md");
        for (name, id) in [
            ("lt_donthave", self.lt_donthave),
            ("ut_holepunch", self.ut_holepunch),
            ("ut_metadata", self.ut_metadata),
            ("ut_pex", self.ut_pex),
        ] {
            if let Some(id) = id {
                bencode::put_bytes(out, name.as_bytes());
                bencode::put_int(out, id.into());
            }
        }
        out.push(b'e');
        for (name, number) in [
            ("metadata_size", self.metadata_size),
            ("p", self.port.map(u32::from)),
            ("reqq", self.reqq),
        ] {
            if let Some(number) = number {
                bencode::put_bytes(out, name.as_bytes());
                bencode::put_int(out, number.into());
            }
        }
        if let Some(client) = self.client {
            bencode::put_bytes(out, b"v");
            bencode::put_bytes(out, client);
        }
        out.push(b'e');
    }
}

/// Reads the payload of `lt_donthave`: the piece the peer no longer has.
pub fn parse_donthave(payload: &[u8]) -> Result<u32, &'static str> {
    let index = payload.try_into().map_err(|_| "malformed lt_donthave")?;
    Ok(u32::from_be_bytes(index))
}

/// The payload that says a piece is no longer here.
pub fn donthave(index: u32) -> [u8; 4] {
    index.to_be_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_reads_back() {
        let ours = Handshake {
            ut_metadata: Some(UT_METADATA),
            ut_pex: Some(UT_PEX),
            lt_donthave: Some(LT_DONTHAVE),
            ut_holepunch: Some(UT_HOLEPUNCH),
            metadata_size: Some(31235),
            port: Some(6881),
            reqq: Some(250),
            client: Some(b"TSR 0.1.0"),
        };
        let mut wire = Vec::new();
        ours.encode(&mut wire);
        assert_eq!(
            wire,
            b"d1:md11:lt_donthavei3e12:ut_holepunchi4e11:ut_metadatai1e6:ut_pexi2ee13:metadata_sizei31235e1:pi6881e4:reqqi250e1:v9:TSR 0.1.0e"
        );
        assert_eq!(Handshake::parse(&wire), Ok(ours));
        let none = Handshake::default();
        wire.clear();
        none.encode(&mut wire);
        assert_eq!(Handshake::parse(&wire), Ok(none));
    }

    #[test]
    fn numbers_a_peer_makes_up_are_bounded() {
        for (wire, metadata_size, reqq) in [
            ("d13:metadata_sizei0ee", None, None),
            ("d13:metadata_sizei-1ee", None, None),
            ("d13:metadata_sizei10485760ee", Some(10 << 20), None),
            ("d13:metadata_sizei10485761ee", None, None),
            ("d13:metadata_sizei4294967297ee", None, None),
            ("d4:reqqi0ee", None, Some(1)),
            ("d4:reqqi-5ee", None, Some(1)),
            ("d4:reqqi9223372036854775807ee", None, Some(250)),
            ("d4:reqq1:9e", None, None),
        ] {
            let read = Handshake::parse(wire.as_bytes()).unwrap();
            assert_eq!(
                (read.metadata_size, read.reqq),
                (metadata_size, reqq),
                "{wire}"
            );
        }
    }

    #[test]
    fn odd_handshakes_are_read_as_far_as_they_go() {
        let read = Handshake::parse(b"d1:md11:ut_metadatai0e6:ut_pexi256e1:xi9eee\0\0").unwrap();
        assert_eq!((read.ut_metadata, read.ut_pex), (Some(0), None));
        for wire in ["d1:mi1ee", "d1:pi0ee", "d1:pi65536ee", "d1:p2:80e"] {
            let read = Handshake::parse(wire.as_bytes());
            assert_eq!(read, Ok(Handshake::default()), "{wire}");
        }
        for wire in ["", "le", "i1e", "d1:m", "d1:v99999999999999999:x"] {
            assert!(Handshake::parse(wire.as_bytes()).is_err(), "{wire:?}");
        }
    }

    #[test]
    fn a_lost_piece_is_named() {
        assert_eq!(donthave(0x0102_0304), [1, 2, 3, 4]);
        assert_eq!(parse_donthave(&[1, 2, 3, 4]), Ok(0x0102_0304));
        for wire in [&[][..], &[0; 3], &[0; 5]] {
            assert!(parse_donthave(wire).is_err());
        }
    }
}

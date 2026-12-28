//! Peer exchange, `ut_pex` (BEP 11).

use std::net::SocketAddr;

use crate::bencode::{self, Value};
use crate::tracker::{compact_v4, compact_v6};

/// The most peers of one family taken from a message.
pub const MAX_PEERS: usize = 50;

/// Reads the peers a message adds; of those that left nobody needs to know. None has the port 0.
/// Where the addresses lead is not checked.
pub fn parse(payload: &[u8]) -> Result<Vec<SocketAddr>, &'static str> {
    let (value, _) = bencode::parse_prefix(payload)?;
    let dict = value.dict().ok_or("malformed peer exchange")?;
    let bytes = |key| dict.get(key).and_then(Value::bytes).unwrap_or_default();
    Ok(compact_v4(bytes("added"))
        .take(MAX_PEERS)
        .chain(compact_v6(bytes("added6")).take(MAX_PEERS))
        .filter(|peer| peer.port() != 0)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_peers_are_read() {
        let v6 = [&[0x20, 1, 0xd, 0xb8][..], &[0; 11], &[1, 0x1a, 0xe1]].concat();
        let wire = [
            b"d5:added13:\x01\x02\x03\x04\x1a\xe1\x05\x06\x07\x08\0\0x7:added.f2:\0\x026:added618:",
            &v6[..],
            b"7:dropped6:\x01\x01\x01\x01\x01\x01e",
        ]
        .concat();
        let peers = ["1.2.3.4:6881", "[2001:db8::1]:6881"].map(|peer| peer.parse().unwrap());
        assert_eq!(parse(&wire), Ok(peers.to_vec()));
    }

    #[test]
    fn odd_messages_do_no_harm() {
        for wire in ["de", "d5:addedi1ee", "d5:addedle6:added65:abcdee"] {
            assert_eq!(parse(wire.as_bytes()), Ok(Vec::new()), "{wire}");
        }
        for wire in ["", "le", "d5:added99999999999999999:x"] {
            assert!(parse(wire.as_bytes()).is_err(), "{wire}");
        }
        let many = [
            b"d5:added6000:",
            &[1; 6000][..],
            b"6:added618000:",
            &[1; 18000],
            b"e",
        ];
        assert_eq!(parse(&many.concat()).unwrap().len(), 2 * MAX_PEERS);
    }
}

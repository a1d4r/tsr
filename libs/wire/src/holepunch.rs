//! `ut_holepunch` (BEP 55): two peers behind routers get through if they call each other at once,
//! and one that both know tells them when.

use std::net::SocketAddr;

use crate::tracker::{compact_v4, compact_v6};

const CONNECT: u8 = 1;

/// Reads whom to call now, over uTP and from the port the peers of the swarm know. `None` is a
/// message of another kind. Where the address leads is not checked.
pub fn parse(payload: &[u8]) -> Result<Option<SocketAddr>, &'static str> {
    let (&[kind, family], rest) = payload
        .split_first_chunk()
        .ok_or("malformed holepunch message")?;
    if kind != CONNECT {
        return Ok(None);
    }
    let address = match family {
        0 => compact_v4(rest).next(),
        1 => compact_v6(rest).next(),
        _ => None,
    };
    let address = address.filter(|address| address.port() != 0);
    address.map(Some).ok_or("malformed holepunch message")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_read_and_the_rest_passed_over() {
        let v4 = b"\x01\x00\x01\x02\x03\x04\x1a\xe1";
        let peer = Ok(Some("1.2.3.4:6881".parse().unwrap()));
        assert_eq!(parse(v4), peer);
        // Some send the field for errors with every message.
        assert_eq!(parse(&[&v4[..], &[0; 4]].concat()), peer);
        let v6 = [&[1, 1, 0x20, 1, 0xd, 0xb8][..], &[0; 11], &[1, 0x1a, 0xe1]].concat();
        let peer = "[2001:db8::1]:6881".parse().unwrap();
        assert_eq!(parse(&v6), Ok(Some(peer)));
        for kind in [0, 2, 3, 255] {
            let message = [&[kind], &v4[1..]].concat();
            assert_eq!(parse(&message), Ok(None));
        }
    }

    #[test]
    fn broken_calls_are_refused() {
        for message in [
            &b""[..],
            b"\x01",
            b"\x01\x00",
            b"\x01\x00\x01\x02\x03\x04\x1a",
            b"\x01\x01\x01\x02\x03\x04\x1a\xe1",
            b"\x01\x02\x01\x02\x03\x04\x1a\xe1",
            b"\x01\x00\x01\x02\x03\x04\x00\x00",
        ] {
            assert!(parse(message).is_err(), "{message:?}");
        }
    }
}

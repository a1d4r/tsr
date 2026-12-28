//! What was read of a datagram is in it, and a header written again is the same bytes.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_utp::packet::{HEADER, parse};

fuzz_target!(|data: &[u8]| {
    let Some(packet) = parse(data) else {
        return;
    };
    let mut expected: [u8; HEADER] = data[..HEADER].try_into().unwrap();
    expected[1] = 0;
    assert_eq!(packet.header.encode(), expected);
    assert!(data.ends_with(packet.payload));
    if let Some(sack) = packet.sack {
        assert!(sack.len() + packet.payload.len() + HEADER + 2 <= data.len());
        let again = packet.header.encode_with_sack(sack);
        let again = parse(&again).unwrap();
        assert_eq!((again.header, again.sack), (packet.header, packet.sack));
    }
});

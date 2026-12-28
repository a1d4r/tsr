//! Whom to call is an address with a port, taken from the bytes of the message.

#![no_main]

use std::net::IpAddr;

use libfuzzer_sys::fuzz_target;
use tsr_wire::holepunch::parse;

fuzz_target!(|data: &[u8]| {
    if let Ok(Some(peer)) = parse(data) {
        let ip = match peer.ip() {
            IpAddr::V4(ip) => ip.octets().to_vec(),
            IpAddr::V6(ip) => ip.octets().to_vec(),
        };
        assert_ne!(peer.port(), 0);
        assert!(data[2..].starts_with(&[&ip[..], &peer.port().to_be_bytes()].concat()));
    }
});

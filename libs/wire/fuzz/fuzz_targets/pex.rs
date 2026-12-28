//! Peers are few, have ports and take up the bytes they came in.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::pex::{MAX_PEERS, parse};

fuzz_target!(|data: &[u8]| {
    if let Ok(peers) = parse(data) {
        assert!(peers.len() <= 2 * MAX_PEERS && peers.len() * 6 <= data.len());
        assert!(peers.iter().all(|peer| peer.port() != 0));
    }
});

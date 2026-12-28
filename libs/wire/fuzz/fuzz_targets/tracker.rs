//! Whatever a tracker answers, peers are few and have ports, and an error stays one line.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::tracker::{Answer, MAX_PEERS};

fuzz_target!(|data: &[u8]| {
    match Answer::parse(data) {
        Ok(answer) => {
            assert!(answer.peers.len() <= MAX_PEERS);
            assert!(answer.peers.iter().all(|peer| peer.port() != 0));
        }
        Err(error) => assert!(!error.contains(char::is_control)),
    }
});

//! Whatever a tracker answers over HTTP or UDP, peers are few and have ports, and an error stays
//! one line.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::tracker::{Answer, MAX_PEERS, parse_udp_connect};

fuzz_target!(|data: &[u8]| {
    check(Answer::parse(data));
    let transaction = data
        .get(4..8)
        .map_or(0, |id| u32::from_be_bytes(std::array::from_fn(|at| id[at])));
    assert!(Answer::parse_udp(data, transaction ^ 1, false).is_none());
    for v6 in [false, true] {
        if let Some(answer) = Answer::parse_udp(data, transaction, v6) {
            assert!(data.len() >= 8);
            check(answer);
        }
    }
    if let Some(Err(error)) = parse_udp_connect(data, transaction) {
        assert!(!error.contains(char::is_control));
    }
});

fn check(answer: Result<Answer, String>) {
    match answer {
        Ok(answer) => {
            assert!(answer.peers.len() <= MAX_PEERS);
            assert!(answer.peers.iter().all(|peer| peer.port() != 0));
        }
        Err(error) => assert!(!error.contains(char::is_control)),
    }
}

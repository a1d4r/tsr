//! What a link names is bounded and safe to show, and any text is a list of trackers or none.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::magnet::Magnet;
use tsr_wire::tracker::{Tracker, parse_list};

fuzz_target!(|text: &str| {
    if let Ok(magnet) = Magnet::parse(text) {
        assert!(magnet.trackers.len() <= 100 && magnet.peers.len() <= 100);
        assert!(magnet.peers.iter().all(|peer| peer.port() != 0));
        if let Some(name) = magnet.name {
            assert!(!name.contains(|c: char| c.is_control() || matches!(c, '/' | '\\')));
            assert!(!matches!(name.as_str(), "" | "." | ".."));
        }
    }
    let list = parse_list(text);
    assert!(list.len() <= 100);
    assert!(list.iter().all(|url| Tracker::parse(url).is_ok()));
});

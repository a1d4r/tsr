//! A handshake written from what was read reads the same.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::extension::Handshake;

fuzz_target!(|data: &[u8]| {
    let Ok(read) = Handshake::parse(data) else {
        return;
    };
    let mut out = Vec::new();
    read.encode(&mut out);
    assert_eq!(Handshake::parse(&out), Ok(read));
});

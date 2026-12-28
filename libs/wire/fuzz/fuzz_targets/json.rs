//! What was written from a document reads as the same document.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::json::parse;

fuzz_target!(|data: &[u8]| {
    let Ok(value) = parse(data) else {
        return;
    };
    let mut out = String::new();
    value.write(&mut out);
    assert_eq!(parse(out.as_bytes()), Ok(value));
});

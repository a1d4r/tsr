//! A part is never empty and never outside of the file.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::range::{Answer, parse};

fuzz_target!(|input: (u64, &[u8])| {
    let (length, header) = input;
    if let Answer::Part(range) = parse(header, length) {
        assert!(range.start < range.end && range.end <= length);
    }
});

//! The parts of a form lie in it one after another.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::multipart::parse;

fuzz_target!(|data: &[u8]| {
    let _ = parse(data, b"--x\r\nContent-Disposition: form-data; name=a\r\n\r\n\r\n--x--");
    let mut from = data.as_ptr();
    for part in parse(b"multipart/form-data; boundary=x", data).unwrap_or_default() {
        let range = part.data.as_ptr_range();
        assert!(from <= range.start && range.end <= data.as_ptr_range().end);
        from = range.end;
    }
});

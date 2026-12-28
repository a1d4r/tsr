//! Input cut anywhere is framed as input that comes at once.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::chunked::{Chunked, Next};

fn decode(wire: &[u8], step: usize) -> Result<(Vec<u8>, bool), &'static str> {
    let (mut chunked, mut data) = (Chunked::default(), Vec::new());
    for mut piece in wire.chunks(step) {
        while !piece.is_empty() {
            let used = match chunked.next() {
                Next::End => return Ok((data, true)),
                Next::Data(n) => {
                    let n = piece.len().min(usize::try_from(n).unwrap_or(usize::MAX));
                    data.extend_from_slice(&piece[..n]);
                    chunked.took(n as u64);
                    n
                }
                Next::Framing => chunked.feed(piece)?,
            };
            piece = &piece[used..];
        }
    }
    Ok((data, chunked.next() == Next::End))
}

fuzz_target!(|data: &[u8]| {
    let whole = decode(data, usize::MAX);
    for step in [1, 7] {
        assert_eq!(decode(data, step), whole, "step {step}");
    }
});

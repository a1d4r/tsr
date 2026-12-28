//! A message written from what was read reads the same, and no message harms the dictionary that
//! is put together.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::metadata::{Assembler, Message, PIECE};

fuzz_target!(|data: &[u8]| {
    let Ok(message) = Message::parse(data) else {
        return;
    };
    let mut out = Vec::new();
    message.encode(&mut out);
    assert!(message == Message::Unknown || Message::parse(&out) == Ok(message));
    match message {
        Message::Data {
            piece,
            total_size,
            data,
        } => {
            let mut parts = Assembler::new([0; 20], total_size).unwrap();
            assert_eq!(
                parts.missing().count(),
                (total_size as usize).div_ceil(PIECE)
            );
            let last = parts.add(piece, total_size, data).unwrap();
            assert_eq!(last, total_size as usize <= PIECE);
            assert!(!parts.missing().any(|missing| missing == piece));
            assert!(parts.finish().is_err());
            let mut others = Assembler::new([0; 20], 20_000).unwrap();
            assert!(others.add(piece, total_size, data).is_err() || total_size == 20_000);
        }
        Message::Request(piece) => {
            let answer = Message::answer(data, piece);
            assert_eq!(matches!(answer, Message::Data { .. }), piece == 0);
        }
        _ => {}
    }
});

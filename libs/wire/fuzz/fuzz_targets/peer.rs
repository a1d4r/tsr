//! A message written from what was read is the same bytes, and a part of one asks for more.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::peer::{Frame, Handshake, Message, PIECE_HEADER, parse, piece_header};

fuzz_target!(|data: &[u8]| {
    if let Some(Ok(handshake)) = data.first_chunk().map(Handshake::parse) {
        assert_eq!(handshake.encode(), data[..Handshake::LEN]);
    }
    let mut rest = data;
    loop {
        let used = match parse(rest) {
            Err(_) => return,
            Ok(Frame::More(needed)) => {
                assert!(needed > rest.len());
                return;
            }
            Ok(Frame::Message(message, used)) => {
                let mut out = Vec::new();
                message.encode(&mut out);
                assert!(matches!(message, Message::Unknown(_)) || out == rest[..used]);
                used
            }
            Ok(Frame::Piece(block)) => {
                assert_eq!(piece_header(&block), rest[..PIECE_HEADER]);
                PIECE_HEADER
            }
        };
        for end in 0..used.min(32) {
            match parse(&rest[..end]) {
                Ok(Frame::More(needed)) => assert!(needed > end && needed <= used),
                other => panic!("{end} of {used} bytes read as {other:?}"),
            }
        }
        rest = &rest[used..];
    }
});

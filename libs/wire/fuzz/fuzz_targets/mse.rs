//! Whatever a peer chooses, the handshake ends within its bound, and takes the same bytes however
//! they arrive.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sha1::{Digest, Sha1};
use tsr_wire::mse::{KEY, MAX_CHOICE, Rc4, begin};
use tsr_wire::peer::Handshake;

fuzz_target!(|data: &[u8]| {
    let Some((&pad, rest)) = data.split_first_chunk() else {
        return;
    };
    let Some((pad, answer)) = rest.split_at_checked(u16::from_be_bytes(pad).into()) else {
        return;
    };
    // The secret both sides get to from this key is 1.
    let mut key = [0; KEY];
    key[KEY - 1] = 1;
    let ours = Handshake::new([7; 20], [8; 20]);
    let (offered, _) = begin([1; 20], &[]).0.answer(&key, &ours, true, &[]);
    let hash = Sha1::new()
        .chain_update(b"keyB")
        .chain_update(key)
        .chain_update([7; 20]);
    let mut cipher = Rc4::new(&hash.finalize().into());
    let mut sealed = [&[0; 8], answer].concat();
    cipher.apply(&mut sealed);
    let wire = [pad, &sealed].concat();

    let whole = offered.finish(&wire);
    match &whole {
        Ok(None) => assert!(wire.len() < MAX_CHOICE),
        Ok(Some(agreed)) => {
            assert!(agreed.used <= wire.len().min(MAX_CHOICE));
            assert!(offered.finish(&wire[..agreed.used - 1]).unwrap().is_none());
            let part = offered.finish(&wire[..agreed.used]).unwrap().unwrap();
            assert_eq!(
                (part.used, part.cipher.is_some()),
                (agreed.used, agreed.cipher.is_some())
            );
            if let Some(mut cipher) = part.cipher {
                let mut stream = wire[agreed.used..].to_vec();
                cipher.receive.apply(&mut stream);
                assert_eq!(stream, &answer[agreed.used - pad.len() - 8..]);
            }
        }
        Err(_) => {}
    }
});

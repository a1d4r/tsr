//! Whatever a peer offers, its handshake ends within its bound, and takes the same bytes however
//! they arrive.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sha1::{Digest, Sha1};
use tsr_wire::mse::{KEY, MAX_OFFER, Rc4, accept};

const TORRENT: [u8; 20] = [7; 20];

fuzz_target!(|data: &[u8]| {
    let Some((&pad, rest)) = data.split_first_chunk() else {
        return;
    };
    let Some((pad, offer)) = rest.split_at_checked(u16::from_be_bytes(pad).into()) else {
        return;
    };
    // The secret both sides get to from this key is 1.
    let mut key = [0; KEY];
    key[KEY - 1] = 1;
    let hash = |parts: &[&[u8]]| -> [u8; 20] { Sha1::digest(parts.concat()).into() };
    let mask = hash(&[b"req3", &key]);
    let which = hash(&[b"req2", &TORRENT]);
    let which: Vec<u8> = which.iter().zip(mask).map(|(a, b)| a ^ b).collect();
    let mut sealed = [&[0; 8], offer].concat();
    Rc4::new(&hash(&[b"keyA", &key, &TORRENT])).apply(&mut sealed);
    let wire = [pad, &hash(&[b"req1", &key]), &which, &sealed].concat();

    let (begun, _) = accept([1; 20], &key, &[]);
    let finish = |input: &[u8]| begun.finish(input, [[8; 20], TORRENT], true, &[]);
    match finish(&wire) {
        Ok(None) => assert!(wire.len() < MAX_OFFER),
        Ok(Some(whole)) => {
            let used = whole.agreed.used;
            assert_eq!(whole.info_hash, TORRENT);
            assert!(used <= wire.len().min(MAX_OFFER));
            assert!(finish(&wire[..used - 1]).unwrap().is_none());
            let part = finish(&wire[..used]).unwrap().unwrap();
            assert_eq!((part.agreed.used, &part.first), (used, &whole.first));
            let start = pad.len() + 40;
            let end = used - start - 8;
            assert_eq!(whole.first, &offer[end - whole.first.len()..end]);
            if let Some(mut cipher) = whole.agreed.cipher {
                let mut stream = wire[used..].to_vec();
                cipher.receive.apply(&mut stream);
                assert_eq!(stream, &offer[end..]);
            }
        }
        Err(_) => {}
    }
});

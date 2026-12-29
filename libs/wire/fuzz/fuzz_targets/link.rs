//! The hash known from a link is the one its magnet leads to, and a link made of a hash is as good.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::link::{Link, decode, hex};
use tsr_wire::magnet::Magnet;

fuzz_target!(|text: &str| {
    let decoded = decode(text);
    // A byte that is not UTF-8 becomes a character of three.
    assert!(decoded.len() <= text.len());
    for text in [text, &*decoded] {
        match Link::parse(text) {
            Ok(Link::Magnet(hash, magnet)) => {
                assert_eq!(Magnet::parse(&magnet).map(|magnet| magnet.info_hash), Ok(hash));
                let bare = Link::parse(&hex(&hash));
                assert!(matches!(bare, Ok(Link::Magnet(other, _)) if other == hash));
            }
            Ok(Link::Url(url)) => assert_eq!(Link::parse(&url), Ok(Link::Url(url))),
            Err(_) => {}
        }
    }
});

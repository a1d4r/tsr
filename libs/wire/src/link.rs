//! What clients name torrents by.

use std::borrow::Cow;
use std::fmt::Write;

use crate::magnet::{Magnet, parse_hash, percent};

#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    /// A magnet link, or a hash made into one.
    Magnet([u8; 20], String),
    /// The address of a torrent file.
    Url(String),
}

impl Link {
    pub fn parse(text: &str) -> Result<Link, String> {
        let text = text.trim();
        if let Some(hash) = parse_hash(text) {
            return Ok(Link::Magnet(
                hash,
                format!("magnet:?xt=urn:btih:{}", hex(&hash)),
            ));
        }
        let scheme = text.split_once(':').map(|(scheme, _)| scheme);
        match scheme.map(str::to_ascii_lowercase).as_deref() {
            Some("http" | "https") => Ok(Link::Url(text.to_string())),
            Some("magnet") => Magnet::parse(text)
                .map(|magnet| Link::Magnet(magnet.info_hash, text.to_string()))
                .map_err(|error| format!("error parse link: {error}")),
            Some(scheme) => Err(format!("error parse link: unknown scheme {scheme:?}")),
            None => Err("error parse link: neither a hash nor an address".to_string()),
        }
    }
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// A value of a query without its percent encoding. A `%` that encodes nothing stays.
pub fn decode(text: &str) -> Cow<'_, str> {
    if !text.contains(['%', '+']) {
        return Cow::Borrowed(text);
    }
    let bytes = percent(&text.replace('+', " "));
    Cow::Owned(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "8fd482f8af1da3d5c7528769505aaf6fe00f779b";

    #[test]
    fn torrents_are_named_in_many_ways() {
        let hash = parse_hash(HEX).unwrap();
        assert_eq!(hex(&hash), HEX);
        let bare = Link::Magnet(hash, format!("magnet:?xt=urn:btih:{HEX}"));
        for text in [
            HEX,
            &HEX.to_uppercase(),
            &format!(" {HEX}\n"),
            "R7KIF6FPDWR5LR2SQ5UVAWVPN7QA6543",
            "r7kif6fpdwr5lr2sq5uvawvpn7qa6543",
        ] {
            assert_eq!(Link::parse(text).as_ref(), Ok(&bare), "{text}");
        }
        for magnet in [
            format!("magnet:?xt=urn:btih:{HEX}&dn=a"),
            format!("MAGNET:?dn=a&xt=urn%3Abtih%3A{HEX}&tr=http://a/?b"),
            format!("magnet:?xt.1=urn:btmh:1220aa&xt.2=URN:BTIH:{HEX}"),
        ] {
            assert_eq!(Link::parse(&magnet), Ok(Link::Magnet(hash, magnet)));
        }
        let url = "HTTPS://a/b.torrent?c=d:e";
        assert_eq!(Link::parse(url), Ok(Link::Url(url.to_string())));
        for wrong in [
            "",
            "abc",
            &HEX[1..],
            &HEX.replace('a', "g"),
            "0189abcdefghijklmnopqrstuvwxyz01",
            "file:///etc/passwd",
            "magnet:",
            "magnet:?xt=urn:btih:abc",
            "magnet:?xt=ф",
        ] {
            assert!(Link::parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn encoded_values_are_read() {
        for (text, expected) in [
            ("a", "a"),
            ("a+b%20c", "a b c"),
            ("%D0%A4%d0%b8", "Фи"),
            ("100% Pure", "100% Pure"),
            ("%", "%"),
            ("%4", "%4"),
            ("%zz%41", "%zzA"),
            ("%ff", "\u{fffd}"),
        ] {
            assert_eq!(decode(text), expected, "{text}");
        }
    }
}

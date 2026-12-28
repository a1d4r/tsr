//! What clients name torrents by.

use std::borrow::Cow;

use tsr_engine::InfoHash;

#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    /// A magnet link, or a hash made into one.
    Magnet(InfoHash, String),
    /// The address of a torrent file.
    Url(String),
}

impl Link {
    pub fn parse(text: &str) -> Result<Link, String> {
        let text = text.trim();
        if let Some(hash) = hash(text) {
            return Ok(Link::Magnet(
                hash,
                format!("magnet:?xt=urn:btih:{}", hex(&hash)),
            ));
        }
        let scheme = text.split_once(':').map(|(scheme, _)| scheme);
        match scheme.map(str::to_ascii_lowercase).as_deref() {
            Some("http" | "https") => Ok(Link::Url(text.to_string())),
            Some("magnet") => btih(text)
                .map(|hash| Link::Magnet(hash, text.to_string()))
                .ok_or("error parse link: magnet without a hash".to_string()),
            Some(scheme) => Err(format!("error parse link: unknown scheme {scheme:?}")),
            None => Err("error parse link: neither a hash nor an address".to_string()),
        }
    }
}

/// The hash of the torrent in a magnet link (BEP 9).
fn btih(magnet: &str) -> Option<InfoHash> {
    let (_, query) = magnet.split_once('?')?;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        if key != "xt" && !key.starts_with("xt.") {
            return None;
        }
        let value = decode(value);
        let topic = value.get(..9)?;
        topic
            .eq_ignore_ascii_case("urn:btih:")
            .then(|| hash(&value[9..]))?
    })
}

/// A hash in hexadecimal or, as old links have it, in base32.
pub fn hash(text: &str) -> Option<InfoHash> {
    let bits = match text.len() {
        40 => 4,
        32 => 5,
        _ => return None,
    };
    let mut hash = [0; 20];
    let (mut value, mut have, mut at) = (0u32, 0, 0);
    for byte in text.bytes() {
        let digit = match (bits, byte.to_ascii_lowercase()) {
            (4, digit) => char::from(digit).to_digit(16)?,
            (_, letter @ b'a'..=b'z') => u32::from(letter - b'a'),
            (_, digit @ b'2'..=b'7') => u32::from(digit - b'2') + 26,
            _ => return None,
        };
        value = value << bits | digit;
        have += bits;
        if have >= 8 {
            have -= 8;
            hash[at] = (value >> have) as u8;
            at += 1;
        }
    }
    Some(hash)
}

pub fn hex(hash: &InfoHash) -> String {
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A value of a query without its percent encoding. A `%` that encodes nothing stays.
pub fn decode(text: &str) -> Cow<'_, str> {
    if !text.contains(['%', '+']) {
        return Cow::Borrowed(text);
    }
    let mut rest = text.as_bytes();
    let mut out = Vec::with_capacity(rest.len());
    let digit = |byte: u8| char::from(byte).to_digit(16);
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        match (byte, after) {
            (b'+', _) => out.push(b' '),
            (b'%', &[high, low, ..]) => match (digit(high), digit(low)) {
                (Some(high), Some(low)) => {
                    out.push((high << 4 | low) as u8);
                    rest = &after[2..];
                }
                _ => out.push(byte),
            },
            _ => out.push(byte),
        }
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "8fd482f8af1da3d5c7528769505aaf6fe00f779b";

    #[test]
    fn torrents_are_named_in_many_ways() {
        let hash = hash(HEX).unwrap();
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

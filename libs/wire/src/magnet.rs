//! Magnet links (BEP 9).

use std::net::SocketAddr;

use crate::torrent::{MAX_TRACKERS, component, tracker_url};

const MAX_PEERS: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Magnet {
    pub info_hash: [u8; 20],
    /// What to call the torrent until its info dictionary is there; safe as one path component.
    pub name: Option<String>,
    /// As written: the URLs are not checked.
    pub trackers: Vec<String>,
    /// Where the link says peers are, those given by a host name left out. None has the port 0;
    /// where the addresses lead is not checked.
    pub peers: Vec<SocketAddr>,
}

impl Magnet {
    pub fn parse(text: &str) -> Result<Magnet, &'static str> {
        let query = strip_prefix(text.trim(), "magnet:?").ok_or("not a magnet link")?;
        let mut info_hash = None;
        let mut missing = "magnet link without an info hash";
        let (mut name, mut trackers, mut peers) = (None, Vec::new(), Vec::new());
        for (key, value) in query.split('&').filter_map(|pair| pair.split_once('=')) {
            // Of several values each may have a number: `tr.1`.
            let key = key.trim_end_matches(|c: char| c == '.' || c.is_ascii_digit());
            match key.to_ascii_lowercase().as_str() {
                "xt" if info_hash.is_none() => {
                    let topic = String::from_utf8_lossy(&percent(value)).into_owned();
                    if let Some(hash) = strip_prefix(&topic, "urn:btih:") {
                        info_hash = parse_hash(hash);
                        missing = "malformed info hash in the magnet link";
                    } else if strip_prefix(&topic, "urn:btmh:").is_some() {
                        missing = "torrents of version 2 alone are not supported";
                    }
                }
                "dn" if name.is_none() && !value.is_empty() => {
                    name = Some(component(&percent(&value.replace('+', " "))));
                }
                "tr" if trackers.len() < MAX_TRACKERS => {
                    let url = tracker_url(&percent(value));
                    trackers.extend(url.filter(|url| !trackers.contains(url)));
                }
                "x.pe" if peers.len() < MAX_PEERS => {
                    let peer = String::from_utf8(percent(value)).ok();
                    let peer = peer.and_then(|peer| peer.parse::<SocketAddr>().ok());
                    peers.extend(peer.filter(|peer| peer.port() != 0));
                }
                _ => {}
            }
        }
        Ok(Magnet {
            info_hash: info_hash.ok_or(missing)?,
            name,
            trackers,
            peers,
        })
    }
}

/// Reads an info hash of 40 hexadecimal digits or of 32 in base 32.
pub fn parse_hash(text: &str) -> Option<[u8; 20]> {
    let bits = match text.len() {
        40 => 4,
        32 => 5,
        _ => return None,
    };
    let mut out = [0; 20];
    let (mut buffer, mut held, mut at) = (0u32, 0, 0);
    for digit in text.bytes() {
        let value = match digit {
            _ if bits == 4 => char::from(digit).to_digit(16)?,
            b'a'..=b'z' => u32::from(digit - b'a'),
            b'A'..=b'Z' => u32::from(digit - b'A'),
            b'2'..=b'7' => u32::from(digit - b'2') + 26,
            _ => return None,
        };
        buffer = buffer << bits | value;
        held += bits;
        if held >= 8 {
            held -= 8;
            out[at] = (buffer >> held) as u8;
            at += 1;
        }
    }
    Some(out)
}

/// `text` without `prefix`, which may be in either case.
fn strip_prefix<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let (start, rest) = text.split_at_checked(prefix.len())?;
    start.eq_ignore_ascii_case(prefix).then_some(rest)
}

/// Replaces `%XX`. A percent sign without two digits stands for itself, as people paste it.
pub(crate) fn percent(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let digit = |at: usize| char::from(*after.get(at)?).to_digit(16);
        let (byte, left) = match (first, digit(0), digit(1)) {
            (b'%', Some(high), Some(low)) => ((high << 4 | low) as u8, &after[2..]),
            _ => (first, after),
        };
        rest = left;
        out.push(byte);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "08ada5a7a6183aae1e09d831df6748d566095a10";
    const HASH: [u8; 20] = [
        0x08, 0xad, 0xa5, 0xa7, 0xa6, 0x18, 0x3a, 0xae, 0x1e, 0x09, 0xd8, 0x31, 0xdf, 0x67, 0x48,
        0xd5, 0x66, 0x09, 0x5a, 0x10,
    ];

    #[test]
    fn links_are_read() {
        let link = format!(
            "magnet:?xt=urn:btih:{HEX}&dn=%D0%A4%D0%B8%D0%BB%D1%8C%D0%BC+100%&xl=5\
             &tr=udp%3A%2F%2Fa.example%3A6969&tr=http://b/ann?k=1%262&tr=udp%3a%2f%2Fa.example:6969\
             &tr=&x.pe=1.2.3.4:5&x.pe=%5B2001:db8::1%5D:6&x.pe=host:7&x.pe=1.2.3.4:0&novalue&=&"
        );
        assert_eq!(
            Magnet::parse(&link),
            Ok(Magnet {
                info_hash: HASH,
                name: Some("Фильм 100%".to_string()),
                trackers: vec![
                    "udp://a.example:6969".to_string(),
                    "http://b/ann?k=1&2".to_string()
                ],
                peers: vec![
                    "1.2.3.4:5".parse().unwrap(),
                    "[2001:db8::1]:6".parse().unwrap()
                ],
            })
        );
    }

    #[test]
    fn hashes_come_in_either_base_and_case() {
        for link in [
            format!("magnet:?xt=urn:btih:{HEX}"),
            format!("MAGNET:?dn=x&XT.1=URN:BTIH:{}", HEX.to_uppercase()),
            "magnet:?xt=urn:btih:BCW2LJ5GDA5K4HQJ3AY56Z2I2VTASWQQ".to_string(),
            "magnet:?xt=urn%3Abtih%3Abcw2lj5gda5k4hqj3ay56z2i2vtaswqq".to_string(),
            format!("magnet:?xt=urn:btmh:1220aa&xt=urn:btih:{HEX}&xt=urn:btih:junk"),
        ] {
            let magnet = Magnet::parse(&link).unwrap();
            assert_eq!(magnet.info_hash, HASH, "{link}");
        }
    }

    #[test]
    fn what_names_no_torrent_is_refused() {
        for (link, error) in [
            ("", "not a magnet link"),
            ("http://a/?xt=urn:btih:", "not a magnet link"),
            ("magnet:?п", "magnet link without an info hash"),
            ("magnet:?dn=x", "magnet link without an info hash"),
            (
                "magnet:?xt=urn:btmh:1220aa",
                "torrents of version 2 alone are not supported",
            ),
            (
                "magnet:?xt=urn:btih:1234",
                "malformed info hash in the magnet link",
            ),
        ] {
            assert_eq!(Magnet::parse(link), Err(error), "{link}");
        }
        for bad in ["1", "+", "-", " ", "0", "8", "é"] {
            assert_eq!(parse_hash(&bad.repeat(32 / bad.len())), None, "{bad}");
        }
        assert_eq!(parse_hash(&"g".repeat(40)), None);
        assert_eq!(parse_hash(&"é".repeat(20)), None);
    }

    #[test]
    fn names_are_safe_and_lists_bounded() {
        let link = |rest: &str| Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX}{rest}")).unwrap();
        assert_eq!(link("&dn=..").name.as_deref(), Some("_"));
        assert_eq!(
            link("&dn=a%2Fb%0D%FF").name.as_deref(),
            Some("a_b_\u{fffd}")
        );
        assert_eq!(link("&dn=").name, None);
        let many: String = (1..2000)
            .map(|at| format!("&tr=http://{at}&x.pe=1.1.1.1:{at}"))
            .collect();
        let magnet = link(&many);
        assert_eq!(
            (magnet.trackers.len(), magnet.peers.len()),
            (MAX_TRACKERS, MAX_PEERS)
        );
    }
}

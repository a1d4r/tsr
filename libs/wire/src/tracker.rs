//! Announces to trackers over HTTP (BEP 3, 7, 23) and UDP (BEP 15, 41).
//!
//! Over UDP the tracker first gives a connection id for [`udp_connect`]. It may be used for a
//! minute, by announces of any torrent.

use std::fmt::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::bencode::{self, Value};
use crate::torrent::{MAX_TRACKERS, tracker_url};
use crate::url::Url;

/// The largest response read.
pub const MAX_RESPONSE: usize = 256 << 10;
/// The most peers taken from one response, and asked for.
pub const MAX_PEERS: usize = 200;
/// The largest datagram worth reading from a tracker.
pub const MAX_DATAGRAM: usize = UDP_ANSWER + MAX_PEERS * 18;

/// What an answer to a UDP announce holds before the peers.
const UDP_ANSWER: usize = 20;
const CONNECT: u32 = 0;
const ANNOUNCE: u32 = 1;
const ERROR: u32 = 3;

/// The address of a tracker, by how it is asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tracker {
    Http(Url),
    /// The host, port and target count; the scheme does not.
    Udp(Url),
}

impl Tracker {
    pub fn parse(url: &str) -> Result<Tracker, String> {
        match url.split_at_checked(6) {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("udp://") => {
                Url::parse(&format!("http://{rest}")).map(Tracker::Udp)
            }
            _ => Url::parse(url).map(Tracker::Http),
        }
    }
}

/// Reads a list of trackers, a URL on a line. What is no address of an HTTP or UDP tracker is
/// passed over: public lists have comments and WebSocket trackers in them.
pub fn parse_list(text: &str) -> Vec<String> {
    let mut list = Vec::new();
    // Editors on Windows start a file with a byte order mark.
    let text = text.trim_start_matches('\u{feff}');
    for url in text.lines().filter_map(|line| tracker_url(line.as_bytes())) {
        if list.len() == MAX_TRACKERS {
            break;
        }
        if !list.contains(&url) && Tracker::parse(&url).is_ok() {
            list.push(url);
        }
    }
    list
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Started,
    Stopped,
    /// One of the announces in between.
    Regular,
}

/// What a tracker is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Announce {
    pub info_hash: [u8; 20],
    pub peer_id: [u8; 20],
    pub port: u16,
    pub uploaded: u64,
    pub downloaded: u64,
    pub left: u64,
    pub event: Event,
}

/// What a tracker answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    /// Seconds until the next announce, as the tracker has them: not checked.
    pub interval: Option<u32>,
    /// None has the port 0. Where the addresses lead is not checked.
    pub peers: Vec<SocketAddr>,
    /// How many have all of the torrent and how many do not, if the tracker says.
    pub seeds: Option<u32>,
    pub leechers: Option<u32>,
}

impl Announce {
    /// The request target of an announce to a tracker whose URL has the target `target`.
    pub fn target(&self, target: &str) -> String {
        let mut out = String::from(target);
        out.push(if target.contains('?') { '&' } else { '?' });
        for (name, bytes) in [("info_hash", self.info_hash), ("peer_id", self.peer_id)] {
            let _ = write!(out, "{name}=");
            for byte in bytes {
                match byte {
                    b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'-' | b'.' | b'_' | b'~' => {
                        out.push(char::from(byte));
                    }
                    _ => {
                        let _ = write!(out, "%{byte:02X}");
                    }
                }
            }
            out.push('&');
        }
        let _ = write!(
            out,
            "port={}&uploaded={}&downloaded={}&left={}&compact=1&numwant={}",
            self.port,
            self.uploaded,
            self.downloaded,
            self.left,
            if self.event == Event::Stopped {
                0
            } else {
                MAX_PEERS
            },
        );
        out.push_str(match self.event {
            Event::Started => "&event=started",
            Event::Stopped => "&event=stopped",
            Event::Regular => "",
        });
        out
    }

    /// The datagram of an announce over UDP. `connection` is from [`parse_udp_connect`] and
    /// `transaction` a random number; `target` is that of the tracker's URL.
    pub fn udp(&self, connection: u64, transaction: u32, target: &str) -> Vec<u8> {
        let [.., a, b, c, d] = self.peer_id;
        let (event, wanted) = match self.event {
            Event::Regular => (0u32, MAX_PEERS as u32),
            Event::Started => (2, MAX_PEERS as u32),
            Event::Stopped => (3, 0),
        };
        let mut out = Vec::with_capacity(98 + target.len() + 2);
        out.extend_from_slice(&connection.to_be_bytes());
        out.extend_from_slice(&ANNOUNCE.to_be_bytes());
        out.extend_from_slice(&transaction.to_be_bytes());
        out.extend_from_slice(&self.info_hash);
        out.extend_from_slice(&self.peer_id);
        for count in [self.downloaded, self.left, self.uploaded] {
            out.extend_from_slice(&count.to_be_bytes());
        }
        out.extend_from_slice(&event.to_be_bytes());
        // Our address is what the tracker sees.
        out.extend_from_slice(&[0; 4]);
        // The key that tells us from others at that address.
        out.extend_from_slice(&[a, b, c, d]);
        out.extend_from_slice(&wanted.to_be_bytes());
        out.extend_from_slice(&self.port.to_be_bytes());
        if target != "/" {
            for part in target.as_bytes().chunks(255) {
                out.extend_from_slice(&[2, part.len() as u8]);
                out.extend_from_slice(part);
            }
        }
        out
    }
}

/// The datagram that asks a UDP tracker for a connection id. `transaction` is a random number.
pub fn udp_connect(transaction: u32) -> [u8; 16] {
    let mut out = [0; 16];
    out[..8].copy_from_slice(&0x0417_2710_1980u64.to_be_bytes());
    out[8..12].copy_from_slice(&CONNECT.to_be_bytes());
    out[12..].copy_from_slice(&transaction.to_be_bytes());
    out
}

/// Reads the connection id. `None` if the datagram does not answer that request: it is to be
/// ignored, as anyone may have sent it. The error is in the tracker's words.
pub fn parse_udp_connect(packet: &[u8], transaction: u32) -> Option<Result<u64, String>> {
    let body = match udp_body(packet, CONNECT, transaction)? {
        Ok(body) => body,
        Err(error) => return Some(Err(error)),
    };
    Some(Ok(u64::from_be_bytes(*body.first_chunk()?)))
}

/// What follows the action and the transaction in an answer.
fn udp_body(packet: &[u8], action: u32, transaction: u32) -> Option<Result<&[u8], String>> {
    let (got, rest) = packet.split_first_chunk()?;
    let (id, body) = rest.split_first_chunk()?;
    if u32::from_be_bytes(*id) != transaction {
        return None;
    }
    match u32::from_be_bytes(*got) {
        ERROR => Some(Err(reason(body))),
        got if got == action => Some(Ok(body)),
        _ => None,
    }
}

/// Why a tracker refuses, as one line of a bounded length.
fn reason(text: &[u8]) -> String {
    String::from_utf8_lossy(&text[..text.len().min(200)]).replace(char::is_control, " ")
}

impl Answer {
    /// Reads the body of a response over HTTP. The error may be the tracker's own words.
    pub fn parse(body: &[u8]) -> Result<Answer, String> {
        if body.len() > MAX_RESPONSE {
            return Err("tracker response too large".to_string());
        }
        let (value, _) = bencode::parse_prefix(body)?;
        let dict = value.dict().ok_or("malformed tracker response")?;
        if let Some(reason) = dict.get("failure reason").and_then(Value::bytes) {
            return Err(self::reason(reason));
        }
        let mut peers = Vec::new();
        match dict.get("peers") {
            Some(Value::Bytes(compact)) => peers.extend(compact_v4(compact)),
            Some(Value::List(list)) => peers.extend(list.iter().filter_map(|peer| {
                let peer = peer.dict()?;
                let ip = std::str::from_utf8(peer.get("ip")?.bytes()?).ok()?;
                let port = u16::try_from(peer.get("port")?.int()?).ok()?;
                Some(SocketAddr::new(ip.parse().ok()?, port))
            })),
            _ => {}
        }
        if let Some(Value::Bytes(compact)) = dict.get("peers6") {
            peers.extend(compact_v6(compact));
        }
        peers.retain(|peer| peer.port() != 0);
        peers.truncate(MAX_PEERS);
        let number = |name| {
            let number = dict.get(name).and_then(Value::int);
            number.and_then(|number| u32::try_from(number).ok())
        };
        Ok(Answer {
            interval: number("interval"),
            peers,
            seeds: number("complete"),
            leechers: number("incomplete"),
        })
    }

    /// Reads the answer to a UDP announce, as [`parse_udp_connect`] does. `v6` says that the
    /// tracker was asked over IPv6: it then gives such peers.
    pub fn parse_udp(packet: &[u8], transaction: u32, v6: bool) -> Option<Result<Answer, String>> {
        let body = match udp_body(packet, ANNOUNCE, transaction)? {
            Ok(body) => body,
            Err(error) => return Some(Err(error)),
        };
        let (interval, rest) = body.split_first_chunk()?;
        let (leechers, rest) = rest.split_first_chunk()?;
        let (seeds, compact) = rest.split_first_chunk()?;
        let mut peers: Vec<_> = if v6 {
            compact_v6(compact).take(MAX_PEERS).collect()
        } else {
            compact_v4(compact).take(MAX_PEERS).collect()
        };
        peers.retain(|peer| peer.port() != 0);
        Some(Ok(Answer {
            interval: Some(u32::from_be_bytes(*interval)),
            peers,
            seeds: Some(u32::from_be_bytes(*seeds)),
            leechers: Some(u32::from_be_bytes(*leechers)),
        }))
    }
}

/// Addresses of 6 bytes each, as trackers and peers list them. A cut one at the end is ignored.
pub fn compact_v4(bytes: &[u8]) -> impl Iterator<Item = SocketAddr> {
    let (peers, _) = bytes.as_chunks::<6>();
    peers.iter().map(|&[a, b, c, d, high, low]| {
        let ip = IpAddr::V4(Ipv4Addr::new(a, b, c, d));
        SocketAddr::new(ip, u16::from_be_bytes([high, low]))
    })
}

/// Addresses of 18 bytes each.
pub fn compact_v6(bytes: &[u8]) -> impl Iterator<Item = SocketAddr> {
    let (peers, _) = bytes.as_chunks::<18>();
    peers.iter().map(|peer| {
        let ip: [u8; 16] = std::array::from_fn(|at| peer[at]);
        let port = u16::from_be_bytes([peer[16], peer[17]]);
        SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip)), port)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announces_name_the_torrent_in_the_query() {
        let mut announce = Announce {
            info_hash: *b"\0\x01 &=?/%az09-._~\xffAZ!",
            peer_id: *b"-TS0010-abcdefghijkl",
            port: 50000,
            uploaded: 1,
            downloaded: 2,
            left: 3,
            event: Event::Started,
        };
        assert_eq!(
            announce.target("/announce?key=1"),
            "/announce?key=1&info_hash=%00%01%20%26%3D%3F%2F%25az09-._~%FFAZ%21\
             &peer_id=-TS0010-abcdefghijkl&port=50000&uploaded=1&downloaded=2&left=3\
             &compact=1&numwant=200&event=started"
        );
        announce.event = Event::Regular;
        let target = announce.target("/a");
        assert!(target.starts_with("/a?info_hash="), "{target}");
        assert!(!target.contains("event"), "{target}");
    }

    #[test]
    fn peers_come_compact_or_in_a_list() {
        let v6 = [&[0x20, 1, 0xd, 0xb8][..], &[0; 11], &[1, 0x1a, 0xe1]].concat();
        let wire = [
            b"d8:intervali1800e5:peers13:\x01\x02\x03\x04\x1a\xe1\x05\x06\x07\x08\0\0x6:peers618:",
            &v6[..],
            b"e",
        ]
        .concat();
        let answer = Answer::parse(&wire).unwrap();
        assert_eq!(answer.interval, Some(1800));
        assert_eq!((answer.seeds, answer.leechers), (None, None));
        let counted = Answer::parse(b"d8:completei7e10:incompletei2ee").unwrap();
        assert_eq!((counted.seeds, counted.leechers), (Some(7), Some(2)));
        // The one with the port 0 is left out.
        let peers: Vec<SocketAddr> = ["1.2.3.4:6881", "[2001:db8::1]:6881"]
            .map(|peer| peer.parse().unwrap())
            .into();
        assert_eq!(answer.peers, peers);
        let list = b"d5:peersld2:ip7:1.2.3.44:porti6881eed2:ip4:host4:porti1eed2:ip7:1.2.3.44:porti65536eeee";
        let answer = Answer::parse(list).unwrap();
        assert_eq!((answer.interval, answer.peers), (None, peers[..1].to_vec()));
    }

    #[test]
    fn broken_and_hostile_answers_do_no_harm() {
        for (wire, error) in [
            (&b""[..], "bencode cut short"),
            (b"<html>", "not a bencoded value"),
            (b"le", "malformed tracker response"),
            (b"d14:failure reason7:no\r\nyoue", "no  you"),
        ] {
            assert_eq!(Answer::parse(wire).unwrap_err(), error);
        }
        let many = vec![1; 6 * 5000];
        let wire = [b"d8:intervali-5e5:peers30000:", &many[..], b"e"].concat();
        let answer = Answer::parse(&wire).unwrap();
        assert_eq!((answer.interval, answer.peers.len()), (None, MAX_PEERS));
        assert!(Answer::parse(&vec![b'd'; MAX_RESPONSE + 1]).is_err());
    }

    #[test]
    fn trackers_are_told_apart() {
        let Ok(Tracker::Udp(url)) = Tracker::parse("UDP://[2001:db8::1]:6969/announce?k=1") else {
            panic!("not a UDP tracker");
        };
        assert_eq!(
            (url.host.as_str(), url.port, url.target.as_str()),
            ("2001:db8::1", 6969, "/announce?k=1")
        );
        assert!(matches!(Tracker::parse("https://a/b"), Ok(Tracker::Http(url)) if url.https));
        for url in ["wss://a", "udp://", "udp://:1", "udp://a:x", "a:80", "é"] {
            assert!(Tracker::parse(url).is_err(), "{url}");
        }
    }

    #[test]
    fn lists_have_a_tracker_on_a_line() {
        let text = "\u{feff}udp://a:1/announce\r\n\n# udp://b\n  http://c/a \nwss://d\njunk\nudp://a:1/announce\n\
                    https://e";
        assert_eq!(
            parse_list(text),
            ["udp://a:1/announce", "http://c/a", "https://e"]
        );
        let many: String = (0..1000).map(|at| format!("udp://{at}\n")).collect();
        assert_eq!(parse_list(&many).len(), MAX_TRACKERS);
    }

    #[test]
    fn announces_over_udp_are_laid_out_as_bep_15_says() {
        assert_eq!(
            udp_connect(0x0102_0304),
            [
                0, 0, 4, 0x17, 0x27, 0x10, 0x19, 0x80, 0, 0, 0, 0, 1, 2, 3, 4
            ]
        );
        let mut announce = Announce {
            info_hash: [b'h'; 20],
            peer_id: *b"-TS0010-abcdefghijkl",
            port: 0x1234,
            uploaded: 1,
            downloaded: 2,
            left: 3,
            event: Event::Started,
        };
        let head = [
            &[0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0, 1, 0, 0, 0, 7][..],
            b"hhhhhhhhhhhhhhhhhhhh-TS0010-abcdefghijkl",
            &[0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 3],
            &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 0],
            b"ijkl\0\0\0\xc8\x12\x34",
        ]
        .concat();
        assert_eq!(head.len(), 98);
        assert_eq!(announce.udp(9, 7, "/"), head);
        assert_eq!(
            announce.udp(9, 7, "/a?b"),
            [&head[..], b"\x02\x04/a?b"].concat()
        );
        let long = format!("/{}", "x".repeat(299));
        let packet = announce.udp(9, 7, &long);
        assert_eq!(packet.len(), 98 + 2 + 255 + 2 + 45);
        assert_eq!(
            (packet[98..100].to_vec(), packet[355..357].to_vec()),
            (vec![2, 255], vec![2, 45])
        );
        announce.event = Event::Stopped;
        let packet = announce.udp(9, 7, "/");
        assert_eq!((packet[83], &packet[92..96]), (3, &[0; 4][..]));
    }

    #[test]
    fn answers_over_udp_are_matched_and_read() {
        let packet = |action: u8, body: &[u8]| [&[0, 0, 0, action, 0, 0, 0, 7][..], body].concat();
        let connected = packet(0, &[0, 0, 0, 0, 0, 0, 1, 2]);
        assert_eq!(parse_udp_connect(&connected, 7), Some(Ok(0x0102)));
        assert_eq!(parse_udp_connect(&connected, 8), None);
        assert_eq!(parse_udp_connect(&packet(1, &[0; 8]), 7), None);
        let refused = packet(3, b"no\nyou");
        assert_eq!(
            parse_udp_connect(&refused, 7),
            Some(Err("no you".to_string()))
        );
        assert_eq!(
            Answer::parse_udp(&refused, 7, false),
            Some(Err("no you".to_string()))
        );
        assert_eq!(Answer::parse_udp(&refused, 8, false), None);

        let numbers = [0, 0, 7, 8, 0, 0, 0, 1, 0, 0, 0, 2];
        let v4 = b"\x01\x02\x03\x04\x1a\xe1\x05\x06\x07\x08\0\0x";
        let v6 = [&[0x20, 1, 0xd, 0xb8][..], &[0; 11], &[1, 0x1a, 0xe1]].concat();
        for (compact, v6, peer) in [
            (&v4[..], false, "1.2.3.4:6881"),
            (&v6, true, "[2001:db8::1]:6881"),
        ] {
            let packet = packet(1, &[&numbers, compact].concat());
            let answer = Answer {
                interval: Some(1800),
                peers: vec![peer.parse().unwrap()],
                seeds: Some(2),
                leechers: Some(1),
            };
            assert_eq!(Answer::parse_udp(&packet, 7, v6), Some(Ok(answer)));
            for end in 0..UDP_ANSWER {
                assert_eq!(Answer::parse_udp(&packet[..end], 7, v6), None);
                assert_eq!(parse_udp_connect(&connected[..end.min(15)], 7), None);
            }
        }
        let many = packet(1, &[1; 60_000]);
        let answer = Answer::parse_udp(&many, 7, false).unwrap().unwrap();
        assert_eq!(answer.peers.len(), MAX_PEERS);
    }
}

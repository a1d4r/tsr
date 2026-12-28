//! Announces to trackers over HTTP (BEP 3, 7, 23) and UDP (BEP 15).

use std::fmt::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::bencode::{self, Value};

/// The largest response read.
pub const MAX_RESPONSE: usize = 1 << 20;
/// The most peers taken from one response, and asked for.
pub const MAX_PEERS: usize = 200;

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
            let reason = String::from_utf8_lossy(&reason[..reason.len().min(200)]);
            return Err(reason.replace(char::is_control, " "));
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
        Ok(Answer {
            interval: dict
                .get("interval")
                .and_then(Value::int)
                .and_then(|seconds| u32::try_from(seconds).ok()),
            peers,
        })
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
}

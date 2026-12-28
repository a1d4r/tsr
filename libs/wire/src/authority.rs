//! `host:port` as URLs and the `Host` header write it. An IPv6 address stands in brackets when a
//! port follows it.

use std::net::Ipv6Addr;

/// Splits `host`, `host:port`, `[host]` or `[host]:port` into the host, out of its brackets, and
/// the port as written. Without brackets the port is what follows the last colon, and a host
/// with a colon of its own must be an IPv6 address: `2001:db8::1` is refused as Go's
/// `net.SplitHostPort` refuses it, while `::ffff:192.0.2.7:80` is that address at port 80. So is
/// a host with a bracket left in it, and here one with a space or a control character too.
pub fn split(text: &str) -> Result<(&str, Option<&str>), &'static str> {
    let (host, port) = split_port(text)?;
    if host
        .bytes()
        .any(|byte| byte <= b' ' || matches!(byte, 0x7f | b'[' | b']'))
    {
        return Err("bracket, space or control character in the host");
    }
    Ok((host, port))
}

fn split_port(text: &str) -> Result<(&str, Option<&str>), &'static str> {
    if let Some(bracketed) = text.strip_prefix('[') {
        let (host, after) = bracketed.split_once(']').ok_or("missing ']'")?;
        return match after {
            "" => Ok((host, None)),
            after => match after.strip_prefix(':') {
                Some(port) => Ok((host, Some(port))),
                None => Err("unexpected text after ']'"),
            },
        };
    }
    match text.rsplit_once(':') {
        Some((host, _)) if host.contains(':') && host.parse::<Ipv6Addr>().is_err() => {
            Err("too many colons")
        }
        Some((host, port)) => Ok((host, Some(port))),
        None => Ok((text, None)),
    }
}

/// The port `text` names: decimal digits and nothing else, so no sign, space or empty port.
pub fn port(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_ports_are_told_apart() {
        for (text, host, port) in [
            ("a", "a", None),
            ("a:80", "a", Some("80")),
            ("a:", "a", Some("")),
            ("[::1]", "::1", None),
            ("[::1]:80", "::1", Some("80")),
            ("::ffff:192.0.2.7:80", "::ffff:192.0.2.7", Some("80")),
        ] {
            assert_eq!(split(text), Ok((host, port)), "{text}");
        }
        for text in ["2001:db8::1", "[::1", "[::1]80", "a:b:80"] {
            assert!(split(text).is_err(), "{text}");
        }
        assert_eq!(
            ["80", "65536", "+80", "", " 80"].map(port),
            [Some(80), None, None, None, None]
        );
    }

    #[test]
    fn a_host_no_name_can_be_is_refused() {
        for byte in (0..=b' ').chain([0x7f, b'[', b']']) {
            let byte = char::from(byte);
            for text in [format!("a{byte}b:80"), format!("a{byte}b")] {
                assert!(split(&text).is_err(), "{text:?}");
            }
            let text = format!("[a{byte}b]:80");
            assert!(split(&text).is_err(), "{text:?}");
        }
        for name in ["_srv._tcp.example", "a*b", "пример.рф", "fe80::1%eth0"] {
            let text = format!("[{name}]:80");
            assert_eq!(split(&text), Ok((name, Some("80"))));
        }
    }
}

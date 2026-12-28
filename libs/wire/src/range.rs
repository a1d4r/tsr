//! The `Range` header of HTTP (RFC 9110, section 14), one range of bytes.

use std::ops::Range;

/// What a request with a `Range` header is answered with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// `200` and everything: the header asks for nothing we would give as a part.
    Whole,
    /// `206` and these bytes, never none.
    Part(Range<u64>),
    /// `416`.
    Unsatisfiable,
}

/// Reads a `Range` header for a file of `length` bytes. A header with several ranges is ignored,
/// as RFC 9110 allows and as no player minds.
pub fn parse(header: &[u8], length: u64) -> Answer {
    let Some(spec) = spec(header) else {
        return Answer::Whole;
    };
    let range = match spec {
        // Players ask for a range of any file, and an empty one has none to give.
        _ if length == 0 => return Answer::Whole,
        (Some(first), Some(last)) if first > last => return Answer::Whole,
        (Some(first), last) => {
            first..last.map_or(length, |last| last.saturating_add(1).min(length))
        }
        (None, Some(suffix)) => length.saturating_sub(suffix)..length,
        (None, None) => return Answer::Whole,
    };
    match range.is_empty() {
        true => Answer::Unsatisfiable,
        false => Answer::Part(range),
    }
}

/// The numbers around the `-` of a single range.
fn spec(header: &[u8]) -> Option<(Option<u64>, Option<u64>)> {
    let (unit, range) = header.split_once(|&byte| byte == b'=')?;
    if !unit.trim_ascii().eq_ignore_ascii_case(b"bytes") {
        return None;
    }
    let (first, last) = range.split_once(|&byte| byte == b'-')?;
    Some((position(first)?, position(last)?))
}

/// `Some(None)` for no number at all. One too large for 64 bits is past the end of any file.
fn position(text: &[u8]) -> Option<Option<u64>> {
    let digits = text.trim_ascii();
    if digits.is_empty() {
        return Some(None);
    }
    digits
        .iter()
        .try_fold(0u64, |value, byte| {
            let digit = byte.is_ascii_digit().then(|| u64::from(byte - b'0'))?;
            Some(value.saturating_mul(10).saturating_add(digit))
        })
        .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_read_as_players_send_them() {
        use Answer::{Part, Unsatisfiable, Whole};
        for (header, expected) in [
            ("bytes=0-", Part(0..1000)),
            ("bytes=0-0", Part(0..1)),
            ("bytes=10-19", Part(10..20)),
            ("bytes=999-", Part(999..1000)),
            ("bytes=990-5000", Part(990..1000)),
            ("bytes=0-18446744073709551615", Part(0..1000)),
            ("bytes=0-99999999999999999999999", Part(0..1000)),
            ("bytes=-1", Part(999..1000)),
            ("bytes=-5000", Part(0..1000)),
            ("Bytes = 1 - 2 ", Part(1..3)),
            ("bytes=1000-", Unsatisfiable),
            ("bytes=1000-2000", Unsatisfiable),
            ("bytes=99999999999999999999999-", Unsatisfiable),
            ("bytes=-0", Unsatisfiable),
            ("bytes=5-4", Whole),
            ("bytes=-", Whole),
            ("bytes=", Whole),
            ("bytes", Whole),
            ("", Whole),
            ("items=0-1", Whole),
            ("bytes=0-1,5-6", Whole),
            ("bytes=a-b", Whole),
            ("bytes=+1-2", Whole),
            ("bytes=1--2", Whole),
            ("bytes=0x1-2", Whole),
        ] {
            assert_eq!(parse(header.as_bytes(), 1000), expected, "{header:?}");
        }
    }

    #[test]
    fn an_empty_file_is_given_whole() {
        for header in ["bytes=0-", "bytes=-1", "bytes=5-9"] {
            assert_eq!(parse(header.as_bytes(), 0), Answer::Whole, "{header:?}");
        }
    }
}

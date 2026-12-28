//! Bencode (BEP 3), read without copying or allocating: a document is checked as a whole once,
//! and a value then is a slice of it.
//!
//! Integers and lengths have one spelling, and the depth is bounded. Keys out of order are
//! taken, as every client takes them: trackers and torrent editors write such dictionaries. Of
//! equal keys the first counts.

/// How deep lists and dictionaries may nest.
pub const MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(List<'a>),
    Dict(Dict<'a>),
}

/// The bytes of a checked list, from its `l` to its `e`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct List<'a>(&'a [u8]);

/// The bytes of a checked dictionary, from its `d` to its `e`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dict<'a>(&'a [u8]);

/// Reads the one value `input` is.
pub fn parse(input: &[u8]) -> Result<Value<'_>, &'static str> {
    match parse_prefix(input)? {
        (value, []) => Ok(value),
        _ => Err("data after the bencoded value"),
    }
}

/// Reads the value `input` starts with, and gives what follows it.
pub fn parse_prefix(input: &[u8]) -> Result<(Value<'_>, &[u8]), &'static str> {
    // What each open list or dictionary takes next.
    let mut open = [Expect::Item; MAX_DEPTH];
    let mut depth = 0usize;
    let mut rest = input;
    loop {
        let (token, after) = token(rest)?;
        rest = after;
        if let Some(top) = depth.checked_sub(1) {
            open[top] = match (open[top], token) {
                (Expect::Item, _) => Expect::Item,
                (Expect::Key, Token::Bytes(_)) => Expect::Value,
                (Expect::Key, Token::End) => Expect::Key,
                (Expect::Key, _) => return Err("a dictionary key is not a string"),
                (Expect::Value, Token::End) => return Err("a dictionary key without a value"),
                (Expect::Value, _) => Expect::Key,
            };
        }
        let inside = match token {
            Token::List => Some(Expect::Item),
            Token::Dict => Some(Expect::Key),
            Token::End => {
                depth = depth.checked_sub(1).ok_or("an end without a start")?;
                None
            }
            Token::Int(_) | Token::Bytes(_) => None,
        };
        if let Some(inside) = inside {
            *open.get_mut(depth).ok_or("bencode nested too deep")? = inside;
            depth += 1;
        }
        if depth == 0 {
            return next(input).ok_or("malformed bencode");
        }
    }
}

#[derive(Clone, Copy)]
enum Expect {
    Item,
    Key,
    Value,
}

#[derive(Clone, Copy)]
enum Token<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List,
    Dict,
    End,
}

fn token(input: &[u8]) -> Result<(Token<'_>, &[u8]), &'static str> {
    let (&first, rest) = input.split_first().ok_or("bencode cut short")?;
    match first {
        b'l' => Ok((Token::List, rest)),
        b'd' => Ok((Token::Dict, rest)),
        b'e' => Ok((Token::End, rest)),
        b'i' => {
            let (negative, digits) = match rest {
                [b'-', digits @ ..] => (true, digits),
                _ => (false, rest),
            };
            let (magnitude, rest) = number(digits, b'e')?;
            let value = match negative {
                true if magnitude == 0 => return Err("bencoded minus zero"),
                true => 0i64.checked_sub_unsigned(magnitude),
                false => i64::try_from(magnitude).ok(),
            };
            Ok((Token::Int(value.ok_or("bencoded integer too large")?), rest))
        }
        b'0'..=b'9' => {
            let (length, rest) = number(input, b':')?;
            let (bytes, rest) = usize::try_from(length)
                .ok()
                .and_then(|length| rest.split_at_checked(length))
                .ok_or("bencoded string longer than its input")?;
            Ok((Token::Bytes(bytes), rest))
        }
        _ => Err("not a bencoded value"),
    }
}

/// Decimal digits up to `end`, without leading zeros.
fn number(input: &[u8], end: u8) -> Result<(u64, &[u8]), &'static str> {
    let mut value = 0u64;
    for (at, &byte) in input.iter().enumerate() {
        match byte {
            b'0'..=b'9' if at == 1 && input[0] == b'0' => {
                return Err("bencoded number with a leading zero");
            }
            b'0'..=b'9' => {
                value = value
                    .checked_mul(10)
                    .and_then(|value| value.checked_add(u64::from(byte - b'0')))
                    .ok_or("bencoded number too large")?;
            }
            _ if byte == end && at > 0 => return Ok((value, &input[at + 1..])),
            _ => return Err("malformed bencoded number"),
        }
    }
    Err("bencode cut short")
}

/// The value checked `input` starts with, and what follows it; `None` at the end of the list or
/// dictionary around it.
fn next(input: &[u8]) -> Option<(Value<'_>, &[u8])> {
    let (first, mut rest) = token(input).ok()?;
    match first {
        Token::Int(value) => return Some((Value::Int(value), rest)),
        Token::Bytes(bytes) => return Some((Value::Bytes(bytes), rest)),
        Token::End => return None,
        Token::List | Token::Dict => {}
    }
    let mut depth = 1;
    while depth > 0 {
        let (token, after) = token(rest).ok()?;
        rest = after;
        match token {
            Token::List | Token::Dict => depth += 1,
            Token::End => depth -= 1,
            Token::Int(_) | Token::Bytes(_) => {}
        }
    }
    let raw = &input[..input.len() - rest.len()];
    match first {
        Token::Dict => Some((Value::Dict(Dict(raw)), rest)),
        _ => Some((Value::List(List(raw)), rest)),
    }
}

impl<'a> Value<'a> {
    pub fn int(self) -> Option<i64> {
        match self {
            Value::Int(value) => Some(value),
            _ => None,
        }
    }

    pub fn bytes(self) -> Option<&'a [u8]> {
        match self {
            Value::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub fn list(self) -> Option<List<'a>> {
        match self {
            Value::List(list) => Some(list),
            _ => None,
        }
    }

    pub fn dict(self) -> Option<Dict<'a>> {
        match self {
            Value::Dict(dict) => Some(dict),
            _ => None,
        }
    }
}

impl<'a> List<'a> {
    pub fn iter(self) -> impl Iterator<Item = Value<'a>> {
        let mut rest = &self.0[1..];
        std::iter::from_fn(move || {
            let (value, after) = next(rest)?;
            rest = after;
            Some(value)
        })
    }
}

impl<'a> Dict<'a> {
    /// The dictionary as it was written: a torrent is named by the hash of these bytes.
    pub fn raw(self) -> &'a [u8] {
        self.0
    }

    pub fn iter(self) -> impl Iterator<Item = (&'a [u8], Value<'a>)> {
        let mut rest = &self.0[1..];
        std::iter::from_fn(move || {
            let (key, after) = next(rest)?;
            let (value, after) = next(after)?;
            rest = after;
            Some((key.bytes()?, value))
        })
    }

    /// Walks the dictionary: a caller that wants most of its keys iterates once instead.
    pub fn get(self, name: &str) -> Option<Value<'a>> {
        self.iter()
            .find(|(key, _)| *key == name.as_bytes())
            .map(|(_, value)| value)
    }
}

pub fn put_int(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(format!("i{value}e").as_bytes());
}

pub fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(format!("{}:", bytes.len()).as_bytes());
    out.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_in_place() {
        let input = b"d1:ai-5e1:bl3:abci0e0:e1:cd1:xi9223372036854775807eee";
        let dict = parse(input).unwrap().dict().unwrap();
        assert_eq!(dict.raw(), input);
        assert_eq!(dict.get("a"), Some(Value::Int(-5)));
        assert_eq!(
            dict.get("b")
                .unwrap()
                .list()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            [Value::Bytes(b"abc"), Value::Int(0), Value::Bytes(b"")]
        );
        let inner = dict.get("c").unwrap().dict().unwrap();
        assert_eq!(inner.raw(), b"d1:xi9223372036854775807ee");
        assert_eq!(inner.get("x"), Some(Value::Int(i64::MAX)));
        assert_eq!(dict.get("d"), None);
        assert_eq!(dict.iter().count(), 3);
    }

    #[test]
    fn a_value_may_be_followed_by_data() {
        let (value, rest) = parse_prefix(b"d5:piecei0eepayload").unwrap();
        assert_eq!(value.dict().unwrap().get("piece"), Some(Value::Int(0)));
        assert_eq!(rest, b"payload");
        assert!(parse(b"i1ei2e").is_err());
    }

    #[test]
    fn keys_may_be_out_of_order_and_the_first_counts() {
        let dict = parse(b"d1:bi1e1:ai2e1:bi3ee").unwrap().dict().unwrap();
        assert_eq!(dict.get("a"), Some(Value::Int(2)));
        assert_eq!(dict.get("b"), Some(Value::Int(1)));
    }

    #[test]
    fn malformed_input_is_refused() {
        for input in [
            "",
            "i",
            "ie",
            "i-e",
            "i-0e",
            "i01e",
            "i-01e",
            "i+1e",
            "i1",
            "i1.5e",
            "i 1e",
            "i9223372036854775808e",
            "i-9223372036854775809e",
            "i99999999999999999999999e",
            "1:",
            "01:a",
            "4294967296:a",
            "99999999999999999:a",
            "99999999999999999999999:a",
            "-1:a",
            "3abc",
            "e",
            "l",
            "li1e",
            "d",
            "d1:a",
            "d1:ae",
            "di1ei2ee",
            "dl1:aei2ee",
            "d1:ai1e",
            "x",
            "i1ee",
        ] {
            assert!(parse(input.as_bytes()).is_err(), "{input:?}");
        }
        assert_eq!(parse(b"i-9223372036854775808e"), Ok(Value::Int(i64::MIN)));
    }

    #[test]
    fn nesting_is_bounded() {
        let nested = |depth: usize| "l".repeat(depth) + &"e".repeat(depth);
        assert!(parse(nested(MAX_DEPTH).as_bytes()).is_ok());
        assert!(parse(nested(MAX_DEPTH + 1).as_bytes()).is_err());
        assert!(parse("l".repeat(1 << 20).as_bytes()).is_err());
    }

    #[test]
    fn what_is_written_reads_back() {
        let mut out = b"l".to_vec();
        put_int(&mut out, i64::MIN);
        put_bytes(&mut out, b"a:b");
        put_bytes(&mut out, b"");
        out.push(b'e');
        assert_eq!(
            parse(&out)
                .unwrap()
                .list()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            [
                Value::Int(i64::MIN),
                Value::Bytes(b"a:b"),
                Value::Bytes(b"")
            ]
        );
    }
}

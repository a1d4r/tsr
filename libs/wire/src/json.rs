//! JSON (RFC 8259), read into a tree and written compact.

/// How deep arrays and objects may nest.
pub const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    /// The literal as written: what an integer is depends on who reads it.
    Number(Box<str>),
    String(String),
    Array(Vec<Value>),
    /// In the order written, duplicates included.
    Object(Vec<(String, Value)>),
}

impl From<u64> for Value {
    fn from(value: u64) -> Value {
        Value::Number(value.to_string().into())
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Value {
        Value::String(value.to_string())
    }
}

/// Reads one JSON document.
pub fn parse(input: &[u8]) -> Result<Value, &'static str> {
    let mut parser = Parser {
        input,
        pos: 0,
        depth: 0,
    };
    let value = parser.value()?;
    parser.skip_space();
    match parser.peek() {
        None => Ok(value),
        Some(_) => Err("data after the JSON value"),
    }
}

struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    /// Takes `byte`, past any space before it.
    fn take(&mut self, byte: u8) -> bool {
        self.skip_space();
        let found = self.peek() == Some(byte);
        self.pos += usize::from(found);
        found
    }

    fn value(&mut self) -> Result<Value, &'static str> {
        self.skip_space();
        match self.peek() {
            Some(b'{') => self.nested(Self::object),
            Some(b'[') => self.nested(Self::array),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b't') => self.literal(b"true", Value::Bool(true)),
            Some(b'f') => self.literal(b"false", Value::Bool(false)),
            Some(b'n') => self.literal(b"null", Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err("not a JSON value"),
            None => Err("JSON cut short"),
        }
    }

    fn nested(
        &mut self,
        read: fn(&mut Self) -> Result<Value, &'static str>,
    ) -> Result<Value, &'static str> {
        if self.depth == MAX_DEPTH {
            return Err("JSON nested too deep");
        }
        self.depth += 1;
        self.pos += 1;
        let value = read(self)?;
        self.depth -= 1;
        Ok(value)
    }

    fn object(&mut self) -> Result<Value, &'static str> {
        let mut members = Vec::new();
        if self.take(b'}') {
            return Ok(Value::Object(members));
        }
        loop {
            self.skip_space();
            if self.peek() != Some(b'"') {
                return Err("a JSON object without a key");
            }
            let key = self.string()?;
            if !self.take(b':') {
                return Err("a JSON key without a value");
            }
            members.push((key, self.value()?));
            if self.take(b'}') {
                return Ok(Value::Object(members));
            }
            if !self.take(b',') {
                return Err("a JSON object without an end");
            }
        }
    }

    fn array(&mut self) -> Result<Value, &'static str> {
        let mut items = Vec::new();
        if self.take(b']') {
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value()?);
            if self.take(b']') {
                return Ok(Value::Array(items));
            }
            if !self.take(b',') {
                return Err("a JSON array without an end");
            }
        }
    }

    fn literal(&mut self, text: &[u8], value: Value) -> Result<Value, &'static str> {
        if !self.input[self.pos..].starts_with(text) {
            return Err("not a JSON value");
        }
        self.pos += text.len();
        Ok(value)
    }

    fn number(&mut self) -> Result<Value, &'static str> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            _ => self.digits()?,
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.digits()?;
        }
        // The literal is ASCII by construction.
        let literal = String::from_utf8_lossy(&self.input[start..self.pos]);
        Ok(Value::Number(literal.into()))
    }

    fn digits(&mut self) -> Result<(), &'static str> {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        match self.pos > start {
            true => Ok(()),
            false => Err("malformed JSON number"),
        }
    }

    fn string(&mut self) -> Result<String, &'static str> {
        self.pos += 1;
        let mut out = String::new();
        let mut run = self.pos;
        loop {
            match self.peek() {
                None => return Err("JSON cut short"),
                Some(b'"') => {
                    push_lossy(&mut out, &self.input[run..self.pos]);
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    push_lossy(&mut out, &self.input[run..self.pos]);
                    self.escape(&mut out)?;
                    run = self.pos;
                }
                Some(c) if c < 0x20 => return Err("control character in a JSON string"),
                Some(_) => self.pos += 1,
            }
        }
    }

    fn escape(&mut self, out: &mut String) -> Result<(), &'static str> {
        self.pos += 1;
        let c = self.peek().ok_or("JSON cut short")?;
        self.pos += 1;
        out.push(match c {
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let first = hex4(&self.input[self.pos..]).ok_or("malformed JSON escape")?;
                self.pos += 4;
                // As Go: a valid surrogate pair is one character, and anything else becomes
                // U+FFFD, a following escape being decoded on its own.
                let low = self.input[self.pos..]
                    .strip_prefix(b"\\u")
                    .and_then(hex4)
                    .filter(|low| (0xD800..0xDC00).contains(&first) && low & 0xFC00 == 0xDC00);
                let code = match low {
                    Some(low) => {
                        self.pos += 6;
                        0x10000 + ((first - 0xD800) << 10) + (low - 0xDC00)
                    }
                    None => first,
                };
                char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
            }
            _ => return Err("malformed JSON escape"),
        });
        Ok(())
    }
}

fn hex4(input: &[u8]) -> Option<u32> {
    input.get(..4)?.iter().try_fold(0, |value, &byte| {
        Some(value * 16 + char::from(byte).to_digit(16)?)
    })
}

// Go replaces every byte of an invalid UTF-8 sequence with U+FFFD.
fn push_lossy(out: &mut String, bytes: &[u8]) {
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        for _ in chunk.invalid() {
            out.push(char::REPLACEMENT_CHARACTER);
        }
    }
}

impl Value {
    /// The member `key` of an object.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(members) => members
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// Appends the value as compact text. As Go's encoder does, `<`, `>` and `&` are escaped, so
    /// the text is safe inside HTML.
    pub fn write(&self, out: &mut String) {
        match self {
            Value::Null => out.push_str("null"),
            Value::Bool(true) => out.push_str("true"),
            Value::Bool(false) => out.push_str("false"),
            Value::Number(literal) => out.push_str(literal),
            Value::String(text) => write_string(out, text),
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Value::Object(members) => {
                out.push('{');
                for (i, (key, value)) in members.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(out, key);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_string(out: &mut String, text: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' | '>' | '&' | '\u{0}'..='\u{1f}' | '\u{2028}' | '\u{2029}' => {
                let code = c as u32;
                out.push_str("\\u");
                for shift in [12, 8, 4, 0] {
                    out.push(char::from(HEX[((code >> shift) & 0xf) as usize]));
                }
            }
            _ => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(input: &[u8]) -> String {
        match parse(input) {
            Ok(Value::String(text)) => text,
            other => panic!("not a string: {other:?}"),
        }
    }

    #[test]
    fn documents_read_and_write_back() {
        let text = r#"{"a":[1,"x\u003c",{}],"b":{"c":null,"d":[]},"e":-1.5e3,"f":[true,false]}"#;
        let value = parse(text.as_bytes()).unwrap();
        let mut out = "before ".to_string();
        value.write(&mut out);
        assert_eq!(out, format!("before {text}"));
        assert_eq!(value.get("e"), Some(&Value::Number("-1.5e3".into())));
        assert_eq!(value.get("x"), None);
        assert_eq!(parse(b" [ 1 , 2 ] \r\n"), parse(b"[1,2]"));
        assert_eq!(parse(b"7"), Ok(Value::from(7)));
    }

    #[test]
    fn malformed_documents_are_refused() {
        for text in [
            "",
            " ",
            "{,}",
            "[,]",
            "[1,]",
            "[1,,2]",
            "[1 2]",
            "[1",
            "{",
            "{\"a\"",
            "{\"a\":",
            "{\"a\":1",
            "{\"a\":1,}",
            "{\"a\" 1}",
            "{a:1}",
            "{1:1}",
            "{} x",
            "{}{}",
            "// x\n1",
            "01",
            "1.",
            "1e",
            "1e+",
            "+1",
            "-",
            ".5",
            "tru",
            "nul",
            "'a'",
            "\"a",
            "\"a\\",
            "\"a\nb\"",
            "\"\\x\"",
            "\"\\u12\"",
            "\"\\u12",
            "\"\\u+123\"",
            "\u{feff}{}",
        ] {
            assert!(parse(text.as_bytes()).is_err(), "{text:?}");
        }
    }

    #[test]
    fn strings_decode_as_in_go() {
        for (text, expected) in [
            (&br#""a\"\\\/\b\f\n\r\t""#[..], "a\"\\/\u{8}\u{c}\n\r\t"),
            (br#""\u00e9\ud83d\ude00""#, "é😀"),
            (br#""\ud83d""#, "\u{FFFD}"),
            (br#""\ud83dx""#, "\u{FFFD}x"),
            (br#""\ude00\ud83d\ude00""#, "\u{FFFD}😀"),
            (br#""\ud83d\u0041""#, "\u{FFFD}A"),
            (b"\"a\xff\xe2\x82b\"", "a\u{FFFD}\u{FFFD}\u{FFFD}b"),
        ] {
            assert_eq!(string(text), expected);
        }
    }

    #[test]
    fn strings_are_escaped_as_in_go() {
        let mut out = String::new();
        Value::from("<a&b>\"\\\u{1}\u{8}\u{c}\n\r\t\u{2028}\u{2029}é😀").write(&mut out);
        assert_eq!(
            out,
            "\"\\u003ca\\u0026b\\u003e\\\"\\\\\\u0001\\b\\f\\n\\r\\t\\u2028\\u2029é😀\""
        );
    }

    #[test]
    fn nesting_is_bounded() {
        let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
        assert!(parse(nested(MAX_DEPTH).as_bytes()).is_ok());
        assert!(parse(nested(MAX_DEPTH + 1).as_bytes()).is_err());
        assert!(parse("[".repeat(1 << 20).as_bytes()).is_err());
    }
}

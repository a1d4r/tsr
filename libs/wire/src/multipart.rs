//! Forms with files in them, `multipart/form-data` (RFC 7578), read from a whole body.

/// The most parts a form may have.
const MAX_PARTS: usize = 100;
/// The longest boundary RFC 2046 allows.
const MAX_BOUNDARY: usize = 70;

/// A field of a form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part<'a> {
    pub name: String,
    /// It is a file, whatever it is called.
    pub file: bool,
    pub data: &'a [u8],
}

/// Reads the body of a request with this `Content-Type`.
pub fn parse<'a>(content_type: &[u8], body: &'a [u8]) -> Result<Vec<Part<'a>>, &'static str> {
    let kind = content_type.split(|&byte| byte == b';').next();
    if !kind.is_some_and(|kind| {
        kind.trim_ascii()
            .eq_ignore_ascii_case(b"multipart/form-data")
    }) {
        return Err("not a multipart form");
    }
    let boundary = parameter(content_type, "boundary")
        .filter(|boundary| (1..=MAX_BOUNDARY).contains(&boundary.len()))
        .ok_or("multipart form without a boundary")?;
    let delimiter = [b"\r\n--", &boundary[..]].concat();
    // The first boundary may stand at the very start, with no line before it to end.
    let mut rest = match body.strip_prefix(&delimiter[2..]) {
        Some(rest) => rest,
        None => {
            split(body, &delimiter)
                .ok_or("multipart form without its boundary")?
                .1
        }
    };
    let mut parts = Vec::new();
    while !rest.starts_with(b"--") {
        if parts.len() == MAX_PARTS {
            return Err("too many parts in a multipart form");
        }
        let line = rest.iter().position(|byte| !matches!(byte, b' ' | b'\t'));
        rest = &rest[line.unwrap_or(rest.len())..];
        // The line end after the boundary stays: with no headers it is a part of the empty line.
        if !rest.starts_with(b"\r\n") {
            return Err("malformed boundary in a multipart form");
        }
        let (part, after) = split(rest, &delimiter).ok_or("multipart form cut short")?;
        let (head, data) =
            split(part, b"\r\n\r\n").ok_or("part of a form without an end of its head")?;
        rest = after;
        let disposition = head.split(|&byte| byte == b'\n').find_map(|line| {
            let (name, value) = line.split_once(|&byte| byte == b':')?;
            name.eq_ignore_ascii_case(b"content-disposition")
                .then_some(value)
        });
        let disposition = disposition.ok_or("part of a form without a name")?;
        let name = parameter(disposition, "name").ok_or("part of a form without a name")?;
        parts.push(Part {
            name: String::from_utf8_lossy(&name).into_owned(),
            file: parameter(disposition, "filename").is_some()
                || parameter(disposition, "filename*").is_some(),
            data,
        });
    }
    Ok(parts)
}

/// What stands before the first `mark`, and after it.
fn split<'a>(input: &'a [u8], mark: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let (&first, others) = mark.split_first()?;
    let mut from = 0;
    loop {
        let at = from + input[from..].iter().position(|&byte| byte == first)?;
        if input[at + 1..].starts_with(others) {
            return Some((&input[..at], &input[at + mark.len()..]));
        }
        from = at + 1;
    }
}

/// The parameter `name` of a header value like `form-data; name="a"; filename=b`.
fn parameter(value: &[u8], name: &str) -> Option<Vec<u8>> {
    let mut rest = value.split_once(|&byte| byte == b';')?.1;
    loop {
        let (key, after) = rest.split_once(|&byte| byte == b'=')?;
        let (text, after) = text(after.trim_ascii_start())?;
        if key.trim_ascii().eq_ignore_ascii_case(name.as_bytes()) {
            return Some(text);
        }
        rest = after.split_once(|&byte| byte == b';')?.1;
    }
}

/// A token or a quoted string, and what follows it.
fn text(input: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let Some(quoted) = input.strip_prefix(b"\"") else {
        let end = input
            .iter()
            .position(|&byte| byte == b';')
            .unwrap_or(input.len());
        return Some((input[..end].trim_ascii_end().to_vec(), &input[end..]));
    };
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        match (*quoted.get(at)?, quoted.get(at + 1)) {
            (b'"', _) => return Some((out, &quoted[at + 1..])),
            // Only a quote is escaped: browsers of old sent whole Windows paths.
            (b'\\', Some(b'"')) => {
                out.push(b'"');
                at += 2;
            }
            (byte, _) => {
                out.push(byte);
                at += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: &[u8] = b"multipart/form-data; boundary=\"x y\"";

    fn part<'a>(name: &str, file: bool, data: &'a [u8]) -> Part<'a> {
        let name = name.to_string();
        Part { name, file, data }
    }

    #[test]
    fn fields_and_files_are_told_apart() {
        let body = b"preamble\r\n--x y\r\n\
            Content-Disposition: form-data; name=\"save\"\r\n\r\ntrue\r\n\
            --x y \t\r\nContent-Type: a/b; name=no\r\ncontent-disposition: form-data; \
            filename=\"C:\\a;\\\"b.torrent\"; name=file1\r\n\r\nd1:a\r\n--x \r\n1:be\r\n\
            --x y\r\nContent-Disposition: form-data; name=\"\"; filename=\"\"\r\n\r\n\r\n\
            --x y--\r\nepilogue";
        assert_eq!(
            parse(KIND, body).unwrap(),
            [
                part("save", false, b"true"),
                part("file1", true, b"d1:a\r\n--x \r\n1:be"),
                part("", true, b""),
            ]
        );
        assert_eq!(
            parse(b"Multipart/Form-Data;BOUNDARY=x", b"--x--"),
            Ok(vec![])
        );
    }

    #[test]
    fn broken_forms_are_refused() {
        for kind in [
            &b""[..],
            b"text/plain; boundary=x",
            b"multipart/form-data",
            b"multipart/form-data; boundary=",
            b"multipart/form-data; boundary=\"x",
        ] {
            assert!(parse(kind, b"--x--").is_err(), "{kind:?}");
        }
        assert!(
            parse(
                &[b"multipart/form-data; boundary=", &[b'x'; 71][..]].concat(),
                b""
            )
            .is_err()
        );
        let whole = b"--x y\r\nContent-Disposition: form-data; name=a\r\n\r\ndata\r\n--x y--";
        assert!(parse(KIND, whole).is_ok());
        for end in 0..whole.len() {
            assert!(parse(KIND, &whole[..end]).is_err(), "cut at {end}");
        }
        for body in [
            &b"--x y\r\nContent-Disposition: form-data\r\n\r\ndata\r\n--x y--"[..],
            b"--x y\r\n\r\ndata\r\n--x y--",
            b"--x yz\r\nContent-Disposition: form-data; name=a\r\n\r\ndata\r\n--x y--",
        ] {
            assert!(
                parse(KIND, body).is_err(),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        let many = b"--x y\r\nContent-Disposition: form-data; name=a\r\n\r\n\r\n".repeat(101);
        assert!(parse(KIND, &[&many[..], b"--x y--"].concat()).is_err());
    }
}

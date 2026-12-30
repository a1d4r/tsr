//! What it takes of S3 to store files: requests signed by AWS Signature Version 4, buckets in the
//! path.

use std::fmt::Write as _;
use std::io::{self, ErrorKind};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::{digest, hmac};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;
use tsr_wire::head::Response;
use tsr_wire::url::Url;
use tsr_wire::xml;

use crate::address::Rules;
use crate::fetch::{Stream, connect, tls};
use crate::http1::{Body, read_head};

/// How long the server may take to answer, or to take more of a body.
const STEP: Duration = Duration::from_secs(60);
/// The same for putting the parts of a file together.
const COMPLETE: Duration = Duration::from_secs(600);
/// The longest answer that is not a file: a list of a thousand parts.
const MAX_ANSWER: u64 = 4 << 20;
/// Lists of parts come in as many pages at most: there are no more than 10 000 parts.
const MAX_PAGES: usize = 100;
/// The most of what a server says of an error that is shown.
const MAX_SHOWN: usize = 300;

/// Where files go in S3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bucket {
    /// `http://` or `https://`, and the host.
    pub endpoint: String,
    pub region: String,
    pub name: String,
    /// What the names of all objects begin with; without slashes around it.
    pub prefix: String,
}

#[derive(Clone, Default)]
pub struct Keys {
    pub access: String,
    pub secret: String,
}

type Reader = BufReader<Box<dyn Stream>>;

/// A part of a file, or a whole one, on its way.
pub struct Upload {
    stream: Box<dyn Stream>,
}

/// A part the server has.
pub struct Part {
    pub number: u32,
    pub size: u64,
    tag: String,
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// A text as a part of a path or a query, with `slash` as it is or not.
fn encode(text: &str, slash: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(byte));
            }
            b'/' if slash => out.push('/'),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// The time as S3 has it, `20130524T000000Z`.
fn date(since: u64) -> String {
    let (days, seconds) = (since / 86400, since % 86400);
    // Years that begin in March end with the day that not all have.
    let shifted = days + 719_468;
    let (era, day) = (shifted / 146_097, shifted % 146_097);
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// What a request is signed for.
struct Signed<'a> {
    method: &'a str,
    /// Both encoded, the query in the order of its names.
    path: &'a str,
    query: &'a str,
    host: &'a str,
    date: &'a str,
    /// The hash of the body.
    body: &'a str,
}

impl Signed<'_> {
    /// The `Authorization` header.
    fn sign(&self, region: &str, keys: &Keys) -> String {
        const HEADERS: &str = "host;x-amz-content-sha256;x-amz-date";
        let Signed {
            method,
            path,
            query,
            host,
            date,
            body,
        } = self;
        let request = format!(
            "{method}\n{path}\n{query}\nhost:{host}\nx-amz-content-sha256:{body}\n\
             x-amz-date:{date}\n\n{HEADERS}\n{body}"
        );
        let day = &date[..8];
        let scope = format!("{day}/{region}/s3/aws4_request");
        let request = digest::digest(&digest::SHA256, request.as_bytes());
        let text = format!(
            "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
            hex(request.as_ref())
        );
        let sign = |key: &[u8], text: &str| {
            hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), text.as_bytes())
        };
        let mut key = sign(format!("AWS4{}", keys.secret).as_bytes(), day);
        for text in [region, "s3", "aws4_request"] {
            key = sign(key.as_ref(), text);
        }
        let signature = hex(sign(key.as_ref(), &text).as_ref());
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={HEADERS}, Signature={signature}",
            keys.access
        )
    }
}

fn query(pairs: &[(&str, &str)]) -> String {
    let pairs = pairs
        .iter()
        .map(|(name, value)| format!("{name}={}", encode(value, false)));
    pairs.collect::<Vec<_>>().join("&")
}

pub async fn within<T>(
    patience: Duration,
    work: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    let late = |_| io::Error::new(ErrorKind::TimedOut, "S3 does not answer");
    timeout(patience, work).await.map_err(late)?
}

/// All of the body of an answer.
async fn body(reader: Reader, head: &Response) -> io::Result<String> {
    let mut bytes = Vec::new();
    Body::new(reader, head, MAX_ANSWER)?
        .read_to_end(&mut bytes)
        .await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// What a server says is wrong.
fn failure(status: u16, answer: &str) -> io::Error {
    let kind = match status {
        404 => ErrorKind::NotFound,
        _ => ErrorKind::Other,
    };
    let code = xml::text(answer, "Code").unwrap_or_else(|| format!("status {status}"));
    let mut text = match xml::text(answer, "Message") {
        Some(message) => format!("S3: {code}: {message}"),
        None => format!("S3: {code}"),
    };
    text.truncate(text.floor_char_boundary(MAX_SHOWN));
    io::Error::new(kind, text.replace(char::is_control, " "))
}

impl Bucket {
    /// Whether requests can be made of it.
    pub fn check(endpoint: &str) -> Result<(), String> {
        let url = Url::parse(endpoint)?;
        match url.target.contains('?') {
            true => Err("a query has no place here".to_string()),
            false => Ok(()),
        }
    }

    /// The name of an object as people have it.
    pub fn shown(&self, key: &str) -> String {
        format!("s3://{}/{}", self.name, self.key(key))
    }

    fn key(&self, name: &str) -> String {
        match self.prefix.as_str() {
            "" => name.to_string(),
            prefix => format!("{prefix}/{name}"),
        }
    }

    /// Sends the head of a request. The body is `length` bytes with this hash, or not signed.
    async fn start(
        &self,
        keys: &Keys,
        method: &str,
        path: &str,
        query: &str,
        more: &str,
        content: Option<(u64, &str)>,
    ) -> io::Result<Box<dyn Stream>> {
        let url = Url::parse(&self.endpoint).map_err(io::Error::other)?;
        let base = url.target.trim_end_matches('/');
        let path = format!("{base}/{}{path}", encode(&self.name, false));
        let host = url.authority();
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let date = date(since.map_or(0, |since| since.as_secs()));
        let empty;
        let (length, hash) = match content {
            Some((length, hash)) => (format!("Content-Length: {length}\r\n"), hash),
            None => {
                empty = hex(digest::digest(&digest::SHA256, b"").as_ref());
                (String::new(), empty.as_str())
            }
        };
        let signed = Signed {
            method,
            path: &path,
            query,
            host: &host,
            date: &date,
            body: hash,
        };
        let authorization = signed.sign(&self.region, keys);
        let mark = if query.is_empty() { "" } else { "?" };
        let head = format!(
            "{method} {path}{mark}{query} HTTP/1.1\r\nHost: {host}\r\n\
             User-Agent: TSR/{}\r\nx-amz-content-sha256: {hash}\r\nx-amz-date: {date}\r\n\
             Authorization: {authorization}\r\n{length}{more}Connection: close\r\n\r\n",
            env!("CARGO_PKG_VERSION"),
        );
        // The owner of this server has named it, so it may well be at home.
        let rules = Rules {
            private: true,
            loopback: true,
            v4_only: false,
        };
        let unreachable =
            |error: io::Error| io::Error::new(error.kind(), format!("S3 at {host}: {error}"));
        let work = async {
            let mut stream = connect(&url, rules, tls()).await?;
            stream.write_all(head.as_bytes()).await?;
            stream.flush().await?;
            Ok(stream)
        };
        within(STEP, work).await.map_err(unreachable)
    }

    /// Asks for something with a small body or none. The answer may be an error.
    async fn ask(
        &self,
        keys: &Keys,
        method: &str,
        path: &str,
        query: &str,
        content: Option<&str>,
        patience: Duration,
    ) -> io::Result<(Response, String)> {
        let hash = content
            .map(|content| hex(digest::digest(&digest::SHA256, content.as_bytes()).as_ref()));
        let sized = content.zip(hash.as_deref());
        let sized = sized.map(|(content, hash)| (content.len() as u64, hash));
        let mut stream = self.start(keys, method, path, query, "", sized).await?;
        within(patience, async {
            stream
                .write_all(content.unwrap_or_default().as_bytes())
                .await?;
            stream.flush().await?;
            let mut reader = BufReader::new(stream);
            let head = read_head(&mut reader).await?;
            let answer = match method {
                "HEAD" => String::new(),
                _ => body(reader, &head).await?,
            };
            Ok((head, answer))
        })
        .await
    }

    fn path(&self, name: &str) -> String {
        format!("/{}", encode(&self.key(name), true))
    }

    /// The length of an object, if there is one.
    pub async fn length(&self, keys: &Keys, name: &str) -> io::Result<Option<u64>> {
        let path = self.path(name);
        let (head, _) = self.ask(keys, "HEAD", &path, "", None, STEP).await?;
        match head.status {
            200 => {
                let length = head.header("content-length");
                let length = length.and_then(|length| std::str::from_utf8(length).ok());
                Ok(length.and_then(|length| length.parse().ok()))
            }
            404 => Ok(None),
            // There is no text with it.
            403 => Err(io::Error::other(
                "S3: access denied: the keys are wrong or may not do this",
            )),
            status => Err(failure(status, "")),
        }
    }

    /// Whether there are objects whose names begin so.
    pub async fn has_any(&self, keys: &Keys, start: &str) -> io::Result<bool> {
        let query = query(&[
            ("list-type", "2"),
            ("max-keys", "1"),
            ("prefix", &self.key(start)),
        ]);
        let (head, answer) = self.ask(keys, "GET", "", &query, None, STEP).await?;
        match head.status {
            200 => Ok(xml::elements(&answer, "Contents").next().is_some()),
            status => Err(failure(status, &answer)),
        }
    }

    /// Starts a file that comes in parts. Gives what the parts are to name.
    pub async fn begin(&self, keys: &Keys, name: &str) -> io::Result<String> {
        let path = self.path(name);
        let asked = self.ask(keys, "POST", &path, "uploads=", Some(""), STEP);
        let (head, answer) = asked.await?;
        match (head.status, xml::text(&answer, "UploadId")) {
            (200, Some(id)) => Ok(id),
            (status, _) => Err(failure(status, &answer)),
        }
    }

    /// The parts that came of a file. An error of [`ErrorKind::NotFound`] if it is not one that
    /// comes in parts any more.
    pub async fn parts(&self, keys: &Keys, name: &str, id: &str) -> io::Result<Vec<Part>> {
        let path = self.path(name);
        let mut parts = Vec::new();
        let mut marker = String::from("0");
        for _ in 0..MAX_PAGES {
            let query = query(&[("part-number-marker", &marker), ("uploadId", id)]);
            let (head, answer) = self.ask(keys, "GET", &path, &query, None, STEP).await?;
            if head.status != 200 {
                return Err(failure(head.status, &answer));
            }
            let number = |xml: &str, name| xml::text(xml, name)?.parse::<u64>().ok();
            for part in xml::elements(&answer, "Part") {
                parts.extend((|| {
                    Some(Part {
                        number: number(part, "PartNumber")?.try_into().ok()?,
                        size: number(part, "Size")?,
                        tag: xml::text(part, "ETag")?,
                    })
                })());
            }
            let next = xml::text(&answer, "NextPartNumberMarker");
            match next.filter(|_| xml::text(&answer, "IsTruncated").as_deref() == Some("true")) {
                Some(next) if next != marker => marker = next,
                _ => return Ok(parts),
            }
        }
        Err(io::Error::other("S3: a list of parts without an end"))
    }

    /// Makes a file of its parts.
    pub async fn complete(
        &self,
        keys: &Keys,
        name: &str,
        id: &str,
        parts: &[Part],
    ) -> io::Result<()> {
        let mut list = String::from("<CompleteMultipartUpload>");
        for Part { number, tag, .. } in parts {
            let tag = xml::escape(tag);
            let _ = write!(
                list,
                "<Part><PartNumber>{number}</PartNumber><ETag>{tag}</ETag></Part>"
            );
        }
        list.push_str("</CompleteMultipartUpload>");
        let (path, query) = (self.path(name), query(&[("uploadId", id)]));
        let asked = self.ask(keys, "POST", &path, &query, Some(&list), COMPLETE);
        let (head, answer) = asked.await?;
        // It may fail after it has begun to answer.
        match head.status == 200 && xml::text(&answer, "Code").is_none() {
            true => Ok(()),
            false => Err(failure(head.status, &answer)),
        }
    }

    /// Drops the parts of a file. Says whether there were any.
    pub async fn abort(&self, keys: &Keys, name: &str, id: &str) -> io::Result<bool> {
        let (path, query) = (self.path(name), query(&[("uploadId", id)]));
        let (head, answer) = self.ask(keys, "DELETE", &path, &query, None, STEP).await?;
        match head.status {
            200..=299 => Ok(true),
            404 => Ok(false),
            status => Err(failure(status, &answer)),
        }
    }

    pub async fn delete(&self, keys: &Keys, name: &str) -> io::Result<()> {
        let path = self.path(name);
        let (head, answer) = self.ask(keys, "DELETE", &path, "", None, STEP).await?;
        match head.status {
            200..=299 | 404 => Ok(()),
            status => Err(failure(status, &answer)),
        }
    }

    /// Whether what is sent is to be hashed before: TLS sees to it that it comes as it was.
    pub fn wants_hash(&self) -> bool {
        !self.endpoint.starts_with("https:")
    }

    /// Starts to send a file, or a part of one.
    pub async fn put(
        &self,
        keys: &Keys,
        name: &str,
        part: Option<(u32, &str)>,
        length: u64,
        hash: Option<digest::Digest>,
    ) -> io::Result<Upload> {
        let query = match part {
            Some((number, id)) => query(&[("partNumber", &number.to_string()), ("uploadId", id)]),
            None => String::new(),
        };
        let hash = hash.map_or("UNSIGNED-PAYLOAD".to_string(), |hash| hex(hash.as_ref()));
        let content = Some((length, hash.as_str()));
        let path = self.path(name);
        let start = self.start(keys, "PUT", &path, &query, "", content);
        let stream = start.await?;
        Ok(Upload { stream })
    }

    /// Opens an object from a place in it on.
    pub async fn get(
        &self,
        keys: &Keys,
        name: &str,
        from: u64,
        length: u64,
    ) -> io::Result<Body<Box<dyn Stream>>> {
        let range = format!("Range: bytes={from}-{}\r\n", length - 1);
        let path = self.path(name);
        let stream = self.start(keys, "GET", &path, "", &range, None).await?;
        within(STEP, async {
            let mut reader = BufReader::new(stream);
            let head = read_head(&mut reader).await?;
            let whole = format!("bytes {from}-{}/{length}", length - 1);
            if head.status == 206 && head.header("content-range") == Some(whole.as_bytes()) {
                return Body::new(reader, &head, u64::MAX);
            }
            match head.status {
                // It is not the file that was stored there.
                200 | 206 | 416 => Err(ErrorKind::NotFound.into()),
                status => Err(failure(status, &body(reader, &head).await?)),
            }
        })
        .await
    }
}

impl Upload {
    /// Sends more. If the server takes no more, it has said why.
    pub async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        within(STEP, self.stream.write_all(bytes)).await
    }

    /// Waits until the server has all of it.
    pub async fn finish(mut self) -> io::Result<()> {
        within(STEP, async {
            // An error shows in what the server says, if it was sent.
            let _ = self.stream.flush().await;
            let mut reader = BufReader::new(self.stream);
            let head = read_head(&mut reader).await?;
            match head.status {
                200 => Ok(()),
                status => Err(failure(status, &body(reader, &head).await?)),
            }
        })
        .await
    }
}

/// Reads more of a file into `out`.
pub async fn read(body: &mut Body<Box<dyn Stream>>, out: &mut [u8]) -> io::Result<()> {
    within(STEP, body.read_exact(out)).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples of the documentation of AWS.
    #[test]
    fn requests_are_signed_as_documented() {
        let keys = Keys {
            access: "AKIAIOSFODNN7EXAMPLE".to_string(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
        };
        for (query, signature) in [
            (
                "lifecycle=",
                "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543",
            ),
            (
                "max-keys=2&prefix=J",
                "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7",
            ),
        ] {
            let signed = Signed {
                method: "GET",
                path: "/",
                query,
                host: "examplebucket.s3.amazonaws.com",
                date: "20130524T000000Z",
                body: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            };
            let actual = signed.sign("us-east-1", &keys);
            assert!(actual.ends_with(signature), "{query}: {actual}");
        }
    }

    #[test]
    fn times_are_written_as_dates() {
        for (since, expected) in [
            (0, "19700101T000000Z"),
            (951_782_400, "20000229T000000Z"),
            (1_369_353_600, "20130524T000000Z"),
            (1_798_761_599, "20261231T235959Z"),
            (4_107_542_400, "21000301T000000Z"),
        ] {
            assert_eq!(date(since), expected);
        }
    }

    #[test]
    fn names_are_encoded_byte_by_byte() {
        assert_eq!(encode("a b/я~+", true), "a%20b/%D1%8F~%2B");
        assert_eq!(encode("a/b", false), "a%2Fb");
    }
}

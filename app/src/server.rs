//! The HTTP/1.1 server: connections, requests and their limits, and sending what a reader has.

use std::cell::Cell;
use std::fmt::Write as _;
use std::io::{self, ErrorKind};
use std::rc::Rc;
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};
use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};
use tsr_engine::{Config, Engine, Reader};
use tsr_wire::head::{Error, Request};

use crate::api::{self, App};
use crate::options::Options;

/// A player has two or three connections, a page of Lampa a few more.
const MAX_CONNECTIONS: usize = 64;
/// How long a head may take to come, and how long a connection may wait for the next one.
const HEAD: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(120);
/// How long a body or a short response may take between two parts of it.
const STEP: Duration = Duration::from_secs(30);
/// How long a client may take to read an error before the connection is closed.
const LINGER: Duration = Duration::from_secs(1);
/// How many bytes a client may send before the response to its request is sent. Its leaving is seen
/// only while it stays below this.
const AHEAD: usize = 16 << 10;
/// A client that has said nothing for so long is asked by the system whether it is still there,
/// and then so often. One that waits for data would otherwise be waited on forever.
const PROBE: (Duration, Duration) = (Duration::from_secs(60), Duration::from_secs(10));
/// After so many bytes without a pause others get their turn.
const TURN: usize = 4 << 20;

pub async fn serve(options: &Options) -> Result<(), String> {
    let listener = TcpListener::bind(options.listen)
        .await
        .map_err(|error| format!("cannot listen on {}: {error}", options.listen))?;
    // Connections have it from here.
    let probe = TcpKeepalive::new()
        .with_time(PROBE.0)
        .with_interval(PROBE.1);
    SockRef::from(&listener)
        .set_tcp_keepalive(&probe)
        .map_err(|error| format!("cannot set keepalive: {error}"))?;
    let engine = Engine::new(Config {
        cache: options.cache,
        allow_loopback: options.allow_loopback,
    });
    eprintln!(
        "tsr {} serves http://{}",
        env!("CARGO_PKG_VERSION"),
        options.listen
    );
    accept(listener, Rc::new(App::new(engine))).await
}

/// Takes connections forever.
pub async fn accept(listener: TcpListener, app: Rc<App>) -> ! {
    let open = Rc::new(Cell::new(0));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                // Mostly there are no descriptors left: some may be by then.
                eprintln!("cannot take a connection: {error}");
                sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if open.get() >= MAX_CONNECTIONS {
            let _ = stream.try_write(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            continue;
        }
        let place = Place::take(&open);
        let app = Rc::clone(&app);
        tokio::task::spawn_local(async move {
            let _place = place;
            // The client is gone or was told what is wrong.
            let _ = Connection::new(stream).run(&app).await;
        });
    }
}

/// One of the connections allowed, until dropped.
struct Place(Rc<Cell<usize>>);

impl Place {
    fn take(open: &Rc<Cell<usize>>) -> Place {
        open.set(open.get() + 1);
        Place(Rc::clone(open))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// A response but for its body.
pub struct Head {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    /// The length of the body, sent or not.
    pub length: u64,
}

impl Head {
    pub fn new(status: u16) -> Head {
        Head {
            status,
            headers: Vec::new(),
            length: 0,
        }
    }

    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Head {
        self.headers.push((name, value.into()));
        self
    }
}

pub struct Connection {
    stream: TcpStream,
    /// What was read and not used yet.
    buffer: Vec<u8>,
    /// The connection stays after the current request.
    keep: bool,
    /// The current request was made by `HEAD`: no body is sent.
    bodiless: bool,
    /// How much of the body of the current request was not read yet.
    body: u64,
}

impl Connection {
    fn new(stream: TcpStream) -> Connection {
        Connection {
            stream,
            buffer: Vec::new(),
            keep: true,
            bodiless: false,
            body: 0,
        }
    }

    async fn run(&mut self, app: &App) -> io::Result<()> {
        self.stream.set_nodelay(true)?;
        while self.keep {
            let Some(request) = self.request().await? else {
                break;
            };
            api::answer(app, self, &request).await?;
            // The rest of a body nobody read would pass for the next request.
            self.keep &= self.body == 0;
        }
        self.stream.shutdown().await?;
        // Closing at once would destroy the response while the client still sends.
        let drain = async {
            let mut trash = [0; 4096];
            while self
                .stream
                .read(&mut trash)
                .await
                .is_ok_and(|count| count > 0)
            {}
        };
        let _ = timeout(LINGER, drain).await;
        Ok(())
    }

    /// Reads the next request but for its body. `None` when the connection is over, a bad request
    /// answered.
    async fn request(&mut self) -> io::Result<Option<Request>> {
        if self.buffer.is_empty() {
            self.buffer = Vec::new();
            match timeout(IDLE, self.stream.read_buf(&mut self.buffer)).await {
                Ok(Ok(count)) if count > 0 => {}
                _ => return Ok(None),
            }
        }
        let mut seen = 0;
        let head = async {
            loop {
                match Request::parse(&self.buffer, &mut seen) {
                    Ok(None) => {}
                    other => return other,
                }
                match self.stream.read_buf(&mut self.buffer).await {
                    Ok(count) if count > 0 => {}
                    _ => return Ok(None),
                }
            }
        };
        let parsed = match timeout(HEAD, head).await {
            Ok(parsed) => parsed,
            Err(_) => return self.refuse(408, "request takes too long").await,
        };
        let request = match parsed {
            Ok(Some((request, used))) => {
                self.buffer.drain(..used);
                request
            }
            Ok(None) => return Ok(None),
            Err(error) => {
                let status = match error {
                    Error::TooLarge => 431,
                    Error::BadVersion => 505,
                    _ => 400,
                };
                return self.refuse(status, &error.to_string()).await;
            }
        };
        self.keep = request.keep_alive();
        self.bodiless = request.method == "HEAD";
        if request.header("transfer-encoding").is_some() {
            return self.refuse(411, "a body needs a Content-Length").await;
        }
        self.body = match content_length(&request) {
            Some(length) => length,
            None => return self.refuse(400, "bad Content-Length").await,
        };
        Ok(Some(request))
    }

    async fn refuse(&mut self, status: u16, text: &str) -> io::Result<Option<Request>> {
        self.keep = false;
        self.bodiless = false;
        self.text(status, text).await?;
        Ok(None)
    }

    /// Reads the body of the current request, up to `max` bytes. `None` after telling the client
    /// that it is longer.
    pub async fn body(&mut self, request: &Request, max: u64) -> io::Result<Option<Vec<u8>>> {
        if self.body > max {
            self.keep = false;
            self.text(413, "request too large").await?;
            return Ok(None);
        }
        let length = self.body as usize;
        if self.buffer.len() < length && request.has_token("expect", "100-continue") {
            self.write(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        }
        while self.buffer.len() < length {
            if timeout(STEP, self.stream.read_buf(&mut self.buffer)).await?? == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
        }
        self.body = 0;
        let rest = self.buffer.split_off(length);
        Ok(Some(std::mem::replace(&mut self.buffer, rest)))
    }

    /// A response with a line of text.
    pub async fn text(&mut self, status: u16, text: &str) -> io::Result<()> {
        let head = Head::new(status).header("Content-Type", "text/plain; charset=utf-8");
        self.respond(head, text.as_bytes()).await
    }

    /// A response with a body that is in memory.
    pub async fn respond(&mut self, mut head: Head, body: &[u8]) -> io::Result<()> {
        head.length = body.len() as u64;
        self.keep &= self.body == 0;
        let mut wire = self.encode(&head).into_bytes();
        if !self.bodiless {
            wire.extend_from_slice(body);
        }
        self.write(&wire).await
    }

    /// A response with only a head: to `HEAD`, or one that has no body.
    pub async fn respond_head(&mut self, head: &Head) -> io::Result<()> {
        self.keep &= self.body == 0;
        let wire = self.encode(head);
        self.write(wire.as_bytes()).await
    }

    /// A response with everything `reader` has to give.
    pub async fn stream(&mut self, mut head: Head, mut reader: Reader) -> io::Result<()> {
        head.length = reader.left();
        self.respond_head(&head).await?;
        send(&self.stream, &mut self.buffer, &mut reader).await
    }

    fn encode(&self, head: &Head) -> String {
        let reason = match head.status {
            200 => "OK",
            206 => "Partial Content",
            304 => "Not Modified",
            400 => "Bad Request",
            404 => "Not Found",
            405 => "Method Not Allowed",
            408 => "Request Timeout",
            411 => "Length Required",
            413 => "Content Too Large",
            416 => "Range Not Satisfiable",
            431 => "Request Header Fields Too Large",
            503 => "Service Unavailable",
            505 => "HTTP Version Not Supported",
            _ => "Unknown",
        };
        let mut out = format!("HTTP/1.1 {} {reason}\r\n", head.status);
        for (name, value) in &head.headers {
            let _ = write!(out, "{name}: {value}\r\n");
        }
        if head.status != 304 {
            let _ = write!(out, "Content-Length: {}\r\n", head.length);
        }
        let connection = if self.keep { "keep-alive" } else { "close" };
        let _ = write!(out, "Connection: {connection}\r\n\r\n");
        out
    }

    async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        timeout(STEP, self.stream.write_all(bytes)).await?
    }
}

/// The length of the body, 0 without one. `None` if it is not a number or there are several.
fn content_length(request: &Request) -> Option<u64> {
    let named = |(name, _): &&(String, Vec<u8>)| name.eq_ignore_ascii_case("content-length");
    let mut lengths = request.headers.iter().filter(named);
    let Some((_, length)) = lengths.next() else {
        return Some(0);
    };
    let digits = !length.is_empty() && length.iter().all(u8::is_ascii_digit);
    let single = lengths.all(|(_, other)| other == length);
    let text = std::str::from_utf8(length).ok()?;
    (digits && single).then(|| text.parse().ok())?
}

/// Sends what a reader has as the client takes it. A client may take nothing for as long as it
/// likes: that is a pause.
async fn send(stream: &TcpStream, buffer: &mut Vec<u8>, reader: &mut Reader) -> io::Result<()> {
    let mut burst = 0;
    while reader.left() > 0 {
        tokio::select! {
            biased;
            ready = reader.ready() => ready?,
            error = left(stream, buffer) => return Err(error),
        }
        let given = reader.give(|parts| {
            let count = stream.try_write_vectored(parts)?;
            if count < parts.iter().map(|part| part.len()).sum() {
                // The socket is full: this has tokio wait without another write to be told so.
                let full = || Err::<(), _>(ErrorKind::WouldBlock.into());
                let _ = stream.try_io(Interest::WRITABLE, full);
            }
            Ok(count)
        });
        match given {
            Ok(count) => {
                burst += count;
                if burst >= TURN {
                    burst = 0;
                    tokio::task::yield_now().await;
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                tokio::select! {
                    biased;
                    writable = stream.writable() => writable?,
                    () = reader.closed() => return Err(ErrorKind::ConnectionAborted.into()),
                    error = left(stream, buffer) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Waits until the client is gone. Keeps what it sends meanwhile: that is its next request.
async fn left(stream: &TcpStream, buffer: &mut Vec<u8>) -> io::Error {
    while buffer.len() < AHEAD {
        if let Err(error) = stream.readable().await {
            return error;
        }
        match stream.try_read_buf(buffer) {
            Ok(0) => return ErrorKind::ConnectionAborted.into(),
            Err(error) if error.kind() != ErrorKind::WouldBlock => return error,
            _ => {}
        }
    }
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::runtime::{Builder, LocalOptions};
    use tokio::task::spawn_local;
    use tsr_wire::peer::{Frame, Handshake, Message, parse, piece_header};
    use tsr_wire::torrent::{Torrent, info_hash};

    const LENGTH: usize = 300_000;
    /// Pieces of one length, all alike: only this app checks where bytes go.
    const PIECE: usize = 16384 * 8;

    fn run(test: impl Future<Output = ()>) {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build_local(LocalOptions::default())
            .unwrap();
        let test = async { timeout(Duration::from_secs(20), test).await };
        runtime.block_on(test).expect("the test hangs");
    }

    fn film() -> Vec<u8> {
        (0..LENGTH as u32 / 4).flat_map(u32::to_be_bytes).collect()
    }

    /// Two episodes that make up the film, the second of them first.
    fn torrent() -> Vec<u8> {
        // The hash of a torrent is the SHA-1 at hand here.
        let pieces: Vec<u8> = film().chunks(PIECE).flat_map(info_hash).collect();
        let mut out = b"d4:infod5:filesl".to_vec();
        for (name, length) in [("e10.mkv", 100_000), ("e9.mp4", LENGTH - 100_000)] {
            let file = format!("d6:lengthi{length}e4:pathl{}:{name}ee", name.len());
            out.extend(file.into_bytes());
        }
        out.extend(format!("e4:name4:Show12:piece lengthi{PIECE}e6:pieces60:").into_bytes());
        out.extend(pieces);
        out.extend(b"ee");
        out
    }

    fn form(file: &[u8]) -> Vec<u8> {
        let mut body =
            b"--x\r\nContent-Disposition: form-data; name=f; filename=t\r\n\r\n".to_vec();
        body.extend(file);
        body.extend(b"\r\n--x--\r\n");
        let mut out = format!(
            "POST /torrent/upload HTTP/1.1\r\nHost: a\r\nContent-Type: multipart/form-data; boundary=x\r\n\
             Content-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend(body);
        out
    }

    /// Gives every block it is asked for.
    async fn seed(listener: TcpListener) -> io::Result<()> {
        let film = film();
        let (mut stream, _) = listener.accept().await?;
        let mut hello = [0; Handshake::LEN];
        stream.read_exact(&mut hello).await?;
        let theirs = Handshake::parse(&hello).unwrap();
        let mut out = Handshake::new(theirs.info_hash, [7; 20]).encode().to_vec();
        Message::HaveAll.encode(&mut out);
        Message::Unchoke.encode(&mut out);
        let mut input = Vec::new();
        loop {
            stream.write_all(&out).await?;
            out.clear();
            if stream.read_buf(&mut input).await? == 0 {
                return Ok(());
            }
            while let Frame::Message(message, used) = parse(&input).unwrap() {
                if let Message::Request(block) = message {
                    let start = block.index as usize * PIECE + block.begin as usize;
                    out.extend(piece_header(&block));
                    out.extend(&film[start..start + block.length as usize]);
                }
                input.drain(..used);
            }
        }
    }

    /// A server with the torrent, and the query that names it.
    async fn start() -> (SocketAddr, String) {
        let peers = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let started = start_with(peers.local_addr().unwrap()).await;
        spawn_local(seed(peers));
        started
    }

    async fn start_with(peer: SocketAddr) -> (SocketAddr, String) {
        let engine = Engine::new(Config {
            cache: 16 << 20,
            allow_loopback: true,
        });
        let file = torrent();
        let hash = engine.add(&file).unwrap();
        assert_eq!(hash, Torrent::parse(&file).unwrap().info_hash);
        engine.add_peers(&hash, [peer]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        spawn_local(async move { accept(listener, Rc::new(App::new(engine))).await });
        let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        (address, format!("link={hash}"))
    }

    struct Client {
        stream: TcpStream,
        input: Vec<u8>,
    }

    impl Client {
        async fn new(address: SocketAddr) -> Client {
            let stream = TcpStream::connect(address).await.unwrap();
            let input = Vec::new();
            Client { stream, input }
        }

        async fn send(&mut self, request: impl AsRef<[u8]>) {
            self.stream.write_all(request.as_ref()).await.unwrap();
        }

        /// The head of the next response, in lower case but for its first line.
        async fn head(&mut self) -> String {
            loop {
                if let Some(end) = self.input.windows(4).position(|end| end == b"\r\n\r\n") {
                    let head: Vec<u8> = self.input.drain(..end + 4).collect();
                    return String::from_utf8(head).unwrap();
                }
                assert!(self.stream.read_buf(&mut self.input).await.unwrap() > 0);
            }
        }

        async fn body(&mut self, length: usize) -> Vec<u8> {
            while self.input.len() < length {
                assert!(self.stream.read_buf(&mut self.input).await.unwrap() > 0);
            }
            self.input.drain(..length).collect()
        }

        async fn is_closed(&mut self) -> bool {
            self.input.is_empty()
                && !self
                    .stream
                    .read_buf(&mut self.input)
                    .await
                    .is_ok_and(|n| n > 0)
        }
    }

    fn length(head: &str) -> usize {
        let line = head
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length: "));
        line.map_or(0, |length| length.parse().unwrap())
    }

    #[test]
    fn parts_of_files_are_given_over_one_connection() {
        run(async {
            let (address, link) = start().await;
            let mut client = Client::new(address).await;
            let film = film();
            let etag = {
                client
                    .send(format!(
                        "HEAD /stream/a.mkv?{link}&index=1&play HTTP/1.1\r\n\r\n"
                    ))
                    .await;
                let head = client.head().await;
                assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
                // The ninth episode comes before the tenth.
                assert_eq!(length(&head), LENGTH - 100_000);
                for line in [
                    "Content-Type: video/mp4",
                    "Accept-Ranges: bytes",
                    "Connection: keep-alive",
                ] {
                    assert!(head.contains(line), "{line}: {head}");
                }
                head.lines()
                    .find_map(|line| line.strip_prefix("ETag: "))
                    .unwrap()
                    .to_string()
            };
            let first = 100_000..LENGTH;
            let second = 0..100_000;
            for (index, headers, status, range) in [
                (1, String::new(), "200 OK", Some(first.clone())),
                (2, String::new(), "200 OK", Some(second.clone())),
                (1, "Range: bytes=0-".to_string(), "206", Some(first.clone())),
                (
                    1,
                    "Range: bytes=70000-140000".to_string(),
                    "206",
                    Some(170_000..240_001),
                ),
                (
                    2,
                    "Range: bytes=-1".to_string(),
                    "206",
                    Some(99_999..100_000),
                ),
                (
                    1,
                    format!("Range: bytes=5-6\r\nIf-Range: {etag}"),
                    "206",
                    Some(100_005..100_007),
                ),
                (
                    1,
                    "Range: bytes=5-6\r\nIf-Range: \"old\"".to_string(),
                    "200",
                    Some(first),
                ),
                (2, "Range: bytes=100000-".to_string(), "416", Some(0..0)),
                (1, format!("If-None-Match: {etag}"), "304", None),
                (3, String::new(), "404", None),
            ] {
                let request =
                    format!("GET /stream?{link}&index={index}&play HTTP/1.1\r\n{headers}\r\n\r\n")
                        .replace("\r\n\r\n\r\n", "\r\n\r\n");
                client.send(&request).await;
                let head = client.head().await;
                assert!(
                    head.starts_with(&format!("HTTP/1.1 {status}")),
                    "{request}{head}"
                );
                let body = client.body(length(&head)).await;
                if let Some(range) = range {
                    assert!(body == film[range.clone()], "{request}{head}");
                    let start = if index == 1 { 100_000 } else { 0 };
                    let total = if index == 1 {
                        LENGTH - 100_000
                    } else {
                        100_000
                    };
                    let shown = match status {
                        "206" => {
                            format!("{}-{}/{total}", range.start - start, range.end - 1 - start)
                        }
                        "416" => format!("*/{total}"),
                        _ => continue,
                    };
                    assert!(
                        head.contains(&format!("Content-Range: bytes {shown}\r\n")),
                        "{head}"
                    );
                }
            }
        });
    }

    #[test]
    fn requests_are_answered_in_the_order_they_come() {
        run(async {
            let (address, link) = start().await;
            let mut client = Client::new(address).await;
            let get = |range| {
                format!("GET /stream?{link}&index=2&play HTTP/1.1\r\nRange: bytes={range}\r\n\r\n")
            };
            // The next request is there before the first is done with, and then half of a third.
            client.send([get("0-79999"), get("8-11")].concat()).await;
            client.send(&get("4-7")[..40]).await;
            let film = film();
            for range in [0..80_000, 8..12] {
                let head = client.head().await;
                assert!(client.body(length(&head)).await == film[range]);
            }
            client.send(&get("4-7")[40..]).await;
            let head = client.head().await;
            assert_eq!(client.body(length(&head)).await, film[4..8]);
        });
    }

    #[test]
    fn a_torrent_is_added_by_a_form() {
        run(async {
            let (address, link) = start().await;
            let mut client = Client::new(address).await;
            client.send(form(&torrent())).await;
            let head = client.head().await;
            assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
            let body = String::from_utf8(client.body(length(&head)).await).unwrap();
            assert_eq!(
                body,
                format!(
                    "{{\"title\":\"Show\",\"name\":\"Show\",\"hash\":\"{}\",\"torrent_size\":{LENGTH},\
                     \"file_stats\":[{{\"id\":1,\"path\":\"Show/e9.mp4\",\"length\":200000}},\
                     {{\"id\":2,\"path\":\"Show/e10.mkv\",\"length\":100000}}]}}",
                    &link[5..]
                )
            );
            client.send(form(b"d4:infodee")).await;
            let head = client.head().await;
            assert!(head.starts_with("HTTP/1.1 400"), "{head}");
            assert!(client.body(length(&head)).await.starts_with(b"{\"error\":"));
            // A client that waits for leave to send the body gets it.
            let form = form(&torrent());
            let split = form.windows(4).position(|end| end == b"\r\n\r\n").unwrap();
            client.send(&form[..split]).await;
            client.send("\r\nExpect: 100-continue\r\n\r\n").await;
            assert_eq!(client.head().await, "HTTP/1.1 100 Continue\r\n\r\n");
            client.send(&form[split + 4..]).await;
            assert!(client.head().await.starts_with("HTTP/1.1 200 OK\r\n"));
        });
    }

    #[test]
    fn bad_requests_are_told_apart() {
        run(async {
            let (address, link) = start().await;
            for (request, status, stays) in [
                ("GET / HTTP/1.1\r\n\r\n".to_string(), 404, true),
                ("GET / HTTP/1.0\r\n\r\n".to_string(), 404, false),
                (
                    "GET / HTTP/1.1\r\nConnection: close\r\n\r\n".to_string(),
                    404,
                    false,
                ),
                (
                    "GET / HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello".to_string(),
                    404,
                    false,
                ),
                ("PUT /stream HTTP/1.1\r\n\r\n".to_string(), 405, true),
                (
                    "GET /torrent/upload HTTP/1.1\r\n\r\n".to_string(),
                    405,
                    true,
                ),
                ("GET /stream?play HTTP/1.1\r\n\r\n".to_string(), 400, true),
                (
                    format!("GET /stream?{link}&play HTTP/1.1\r\n\r\n"),
                    400,
                    true,
                ),
                (
                    format!("GET /stream?link={}&play HTTP/1.1\r\n\r\n", "0".repeat(40)),
                    404,
                    true,
                ),
                ("GET / HTTP/2.0\r\n\r\n".to_string(), 505, false),
                ("GET /\r\n\r\n".to_string(), 400, false),
                (
                    "GET / HTTP/1.1\r\nContent-Length: x\r\n\r\n".to_string(),
                    400,
                    false,
                ),
                (
                    "GET / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n".to_string(),
                    400,
                    false,
                ),
                (
                    "POST /torrent/upload HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"
                        .to_string(),
                    411,
                    false,
                ),
                (
                    "POST /torrent/upload HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n".to_string(),
                    413,
                    false,
                ),
                (
                    "POST /torrent/upload HTTP/1.1\r\nContent-Length: 1\r\n\r\nx".to_string(),
                    400,
                    true,
                ),
                (
                    format!("GET /{} HTTP/1.1\r\n\r\n", "x".repeat(40 << 10)),
                    431,
                    false,
                ),
            ] {
                let mut client = Client::new(address).await;
                client.send(&request).await;
                let head = client.head().await;
                let shown = &request[..request.len().min(80)];
                assert!(
                    head.starts_with(&format!("HTTP/1.1 {status} ")),
                    "{shown}\n{head}"
                );
                client.body(length(&head)).await;
                let connection = if stays { "keep-alive" } else { "close" };
                assert!(
                    head.contains(&format!("Connection: {connection}\r\n")),
                    "{shown}\n{head}"
                );
                match stays {
                    true => {
                        client.send("GET / HTTP/1.1\r\n\r\n").await;
                        assert!(client.head().await.starts_with("HTTP/1.1 404"), "{shown}");
                    }
                    false => assert!(client.is_closed().await, "{shown}"),
                }
            }
        });
    }

    #[test]
    fn clients_that_leave_while_they_wait_are_noticed() {
        run(async {
            // Nobody has the torrent.
            let (address, link) = start_with(([127, 9, 9, 9], 1).into()).await;
            let mut waiting = Vec::new();
            for _ in 0..MAX_CONNECTIONS {
                let mut client = Client::new(address).await;
                let request = format!("GET /stream?{link}&index=1&play HTTP/1.1\r\n\r\n");
                client.send(&request).await;
                client.head().await;
                client.send(&request).await;
                waiting.push(client);
            }
            sleep(Duration::from_millis(100)).await;
            drop(waiting);
            sleep(Duration::from_millis(200)).await;
            let mut client = Client::new(address).await;
            client.send("GET / HTTP/1.1\r\n\r\n").await;
            assert!(client.head().await.starts_with("HTTP/1.1 404"));
        });
    }

    #[test]
    fn clients_that_take_nothing_hold_up_nobody() {
        run(async {
            let (address, link) = start().await;
            let mut idle = Vec::new();
            for _ in 0..MAX_CONNECTIONS - 1 {
                let mut client = Client::new(address).await;
                client
                    .send(format!("GET /stream?{link}&index=1&play HTTP/1.1\r\n\r\n"))
                    .await;
                idle.push(client);
            }
            let mut client = Client::new(address).await;
            client
                .send(format!("GET /stream?{link}&index=2&play HTTP/1.1\r\n\r\n"))
                .await;
            let head = client.head().await;
            assert!(client.body(length(&head)).await == film()[..100_000]);
            let mut one_more = Client::new(address).await;
            assert!(one_more.head().await.starts_with("HTTP/1.1 503"));
            drop(idle);
            sleep(Duration::from_millis(200)).await;
            let mut client = Client::new(address).await;
            client.send("GET / HTTP/1.1\r\n\r\n").await;
            assert!(client.head().await.starts_with("HTTP/1.1 404"));
        });
    }
}

//! The HTTP/1.1 server: connections, requests and their limits, and sending what a reader has.

use std::collections::BTreeMap;
use std::fmt::{Arguments, Write as _};
use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use socket2::{SockRef, TcpKeepalive};
use tokio::net::{TcpListener, TcpSocket};
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsAcceptor;
use tsr_engine::fetch::cryptography;
use tsr_engine::{Engine, Keys, Reader, Rules};
use tsr_wire::chunked::{Chunked, Next};
use tsr_wire::head::{Error, Request};

use crate::access::Accounts;
use crate::api::{self, App};
use crate::config::Config;
use crate::file;
use crate::library::Library;
use crate::settings::Settings;
use crate::socket::Socket;

/// A player has two or three connections, a page of Lampa a few more.
const MAX_CONNECTIONS: usize = 64;
/// How long a head may take to come, and how long a connection may wait: for the first one as
/// long, for the next ones longer.
const HEAD: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(120);
/// How long a body or a short response may take between two parts of it.
const STEP: Duration = Duration::from_secs(30);
/// How long all of a body may take.
const BODY: Duration = Duration::from_secs(60);
/// How often it is said that no connection can be taken.
const AGAIN: Duration = Duration::from_secs(60);
/// How long a client may take to read an error before the connection is closed.
const LINGER: Duration = Duration::from_secs(1);
/// A client that has said nothing for so long is asked by the system whether it is still there,
/// and then so often. One that waits for data would otherwise be waited on forever.
const PROBE: (Duration, Duration) = (Duration::from_secs(60), Duration::from_secs(10));
/// What may wait in a socket besides what is on its way.
#[cfg(target_os = "linux")]
const UNSENT: u32 = 128 << 10;
/// Asked about every torrent that is not private: the public trackers that answered at the end of
/// 2026, and the one some providers run for their own networks.
const TRACKERS: [&str; 10] = [
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://open.stealth.si:80/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://tracker.bittor.pw:1337/announce",
    "udp://tracker.theoks.net:6969/announce",
    "udp://tracker.dler.com:6969/announce",
    "http://tracker.internetwarriors.net:1337/announce",
    "http://tracker2.itzmx.com:6961/announce",
    "http://tracker.opentrackr.org:1337/announce",
    "http://retracker.local/announce",
];
/// How long the trackers have to hear that we leave.
const FAREWELL: Duration = Duration::from_secs(2);
/// After so many bytes without a pause others get their turn.
const TURN: usize = 4 << 20;
/// How much of a response is written at a time.
const PART: usize = 64 << 10;

/// Serves until the system or a user asks it to stop.
pub async fn serve(
    directory: &Path,
    config: Config,
    accounts: Accounts,
    keys: Keys,
) -> Result<(), String> {
    let mut stop = signals().map_err(|error| format!("cannot wait for signals: {error}"))?;
    let settings = config.settings();
    let open = |address| listen(address).map_err(|error| error.to_string());
    let listener = open(settings.listen)?;
    let secret = match &settings.tls {
        Some(tls) => {
            let listener = open(tls.listen)?;
            let acceptor = acceptor(&tls.certificate, &tls.key);
            let acceptor = acceptor.map_err(|error| format!("cert and key: {error}"))?;
            Some((listener, acceptor))
        }
        None => None,
    };
    let engine = Engine::new(tsr_engine::Config {
        limits: settings.limits(),
        allow_loopback: config.allow_loopback,
        trackers: trackers(&settings, config.allow_loopback),
    });
    let rules = Rules {
        // Whoever has a password may have a server of torrent files at home.
        private: accounts.required(),
        loopback: config.allow_loopback,
        v4_only: false,
    };
    let library = Library::open(engine, directory, rules)
        .map_err(|error| format!("cannot use the directory {}: {error}", directory.display()))?;
    library.account.keys.replace(keys);
    let app = Rc::new(App::new(library, accounts, config));
    app.library.resume();
    tsr_engine::info!(
        "tsr {} serves http://{}",
        env!("CARGO_PKG_VERSION"),
        settings.listen
    );
    if let Some(tls) = &settings.tls {
        tsr_engine::info!("and https://{}", tls.listen);
    }
    let secret = secret.map(|(listener, acceptor)| {
        let app = Rc::clone(&app);
        tokio::task::spawn_local(async move { accept(listener, Some(acceptor), app).await })
    });
    tokio::select! {
        never = accept(listener, None, Rc::clone(&app)) => never,
        () = stop() => {}
    }
    if let Some(secret) = secret {
        secret.abort();
    }
    tsr_engine::info!("stopping");
    tokio::select! {
        () = finish(&app) => {}
        // Whoever asks twice does not want to wait.
        () = stop() => {}
    }
    Ok(())
}

/// What waits for the next request to stop.
#[cfg(unix)]
fn signals() -> io::Result<impl AsyncFnMut()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move || {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

/// What waits for the next request to stop. Once its window is closed the program has five seconds.
#[cfg(windows)]
fn signals() -> io::Result<impl AsyncFnMut()> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};
    let (mut interrupt, mut terminate, mut close) = (ctrl_c()?, ctrl_break()?, ctrl_close()?);
    Ok(async move || {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = close.recv() => {}
        }
    })
}

/// The trackers asked about every torrent that is not private.
pub fn trackers(settings: &Settings, allow_loopback: bool) -> Vec<String> {
    match &settings.trackers {
        Some(trackers) => trackers.clone(),
        // A test stand asks nobody outside.
        None if allow_loopback => Vec::new(),
        None => TRACKERS.map(str::to_string).into(),
    }
}

/// Ends all work in good order: what was to be saved is, and the trackers know that we are gone.
async fn finish(app: &App) {
    app.stopping.set(true);
    let _settled = tokio::join!(app.library.settle(), app.config.settle());
    // Else those who ask for a torrent again and again would open it anew.
    app.connections.borrow_mut().close();
    app.library.stop();
    let engine = &app.library.engine;
    let torrents = engine.list();
    for torrent in &torrents {
        engine.remove(&torrent.hash);
    }
    if torrents.iter().any(|torrent| torrent.open) {
        sleep(FAREWELL).await;
    }
}

pub fn listen(address: SocketAddr) -> io::Result<TcpListener> {
    let listen = || {
        let socket = match address {
            SocketAddr::V4(_) => TcpSocket::new_v4()?,
            SocketAddr::V6(_) => TcpSocket::new_v6()?,
        };
        // On Windows this would let another program take the port over, and restarts do not need it.
        socket.set_reuseaddr(cfg!(unix))?;
        if address.is_ipv6() {
            // Windows, unlike Linux, would leave IPv4 out of `[::]`.
            SockRef::from(&socket).set_only_v6(false)?;
        }
        // Connections have it from here.
        let probe = TcpKeepalive::new()
            .with_time(PROBE.0)
            .with_interval(PROBE.1);
        SockRef::from(&socket).set_tcp_keepalive(&probe)?;
        socket.bind(address)?;
        socket.listen(1024)
    };
    listen().map_err(|error: io::Error| {
        io::Error::new(error.kind(), format!("cannot listen on {address}: {error}"))
    })
}

/// Reads a certificate, with those that vouch for it, and its key, all in PEM.
pub fn acceptor(certificate: &Path, key: &Path) -> Result<TlsAcceptor, String> {
    let shown = |path: &Path, error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
    let read = |path| file::read(path).map_err(|error| shown(path, &error));
    let chain = CertificateDer::pem_slice_iter(&read(certificate)?)
        .collect::<Result<_, _>>()
        .map_err(|error| shown(certificate, &error))?;
    let private = PrivateKeyDer::from_pem_slice(&read(key)?).map_err(|error| shown(key, &error))?;
    let mut config = ServerConfig::builder_with_provider(cryptography())
        .with_safe_default_protocol_versions()
        .and_then(|config| {
            config
                .with_no_client_auth()
                .with_single_cert(chain, private)
        })
        .map_err(|error| shown(certificate, &error))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Takes connections forever.
pub async fn accept(listener: TcpListener, tls: Option<TlsAcceptor>, app: Rc<App>) -> ! {
    let mut told = None::<Instant>;
    // It goes on for as long as somebody asks.
    let mut tell = |text: Arguments<'_>| {
        if told.is_none_or(|told| told.elapsed() >= AGAIN) {
            told = Some(Instant::now());
            tsr_engine::warning!("cannot take a connection: {text}");
        }
    };
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                // Mostly there are no descriptors left: some may be by then.
                tell(format_args!("{error}"));
                sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let full = app.connections.borrow_mut().make_room().is_err();
        if full {
            tell(format_args!("all {MAX_CONNECTIONS} are taken"));
            if tls.is_none() {
                let _ = stream.try_write(
                    b"HTTP/1.1 503 Service Unavailable\r\n\
                      Content-Type: application/json; charset=utf-8\r\n\
                      Content-Length: 32\r\nConnection: close\r\n\r\n\
                      {\"error\":\"too many connections\"}",
                );
            }
            continue;
        }
        let place = Place::new(&app);
        let id = place.id;
        let (served, tls) = (Rc::clone(&app), tls.clone());
        let task = tokio::task::spawn_local(async move {
            let _ = stream.set_nodelay(true);
            // The kernel would copy megabytes for a player that takes its time.
            #[cfg(target_os = "linux")]
            let _ = SockRef::from(&stream).set_tcp_notsent_lowat(UNSENT);
            let socket = match tls {
                None => Socket::plain(stream),
                Some(tls) => match timeout(HEAD, tls.accept(stream)).await {
                    Ok(Ok(stream)) => Socket::secret(stream),
                    _ => return,
                },
            };
            // The client is gone or was told what is wrong.
            let _ = Connection::new(socket, place).run(&served).await;
        });
        let mut connections = app.connections.borrow_mut();
        connections.next = id + 1;
        let since = Some(Instant::now());
        connections.open.insert(id, (since, task.abort_handle()));
    }
}

/// The connections there are: since when each has had nothing asked, if so, and its task.
#[derive(Default)]
pub struct Connections {
    next: u64,
    pub open: BTreeMap<u64, (Option<Instant>, AbortHandle)>,
}

impl Connections {
    fn close(&mut self) {
        for (_, task) in self.open.values() {
            task.abort();
        }
    }

    /// Sees to it that there may be one more. The one that has asked for nothing the longest makes
    /// way for it: else whoever can connect could keep all others out by saying nothing.
    fn make_room(&mut self) -> Result<(), ()> {
        if self.open.len() < MAX_CONNECTIONS {
            return Ok(());
        }
        let silent = self.open.iter();
        let silent = silent.filter_map(|(&id, (since, _))| Some(((*since)?, id)));
        let (_, id) = silent.min().ok_or(())?;
        if let Some((_, task)) = self.open.remove(&id) {
            task.abort();
        }
        Ok(())
    }
}

/// One of the connections, until dropped.
struct Place {
    app: Rc<App>,
    id: u64,
}

impl Place {
    fn new(app: &Rc<App>) -> Place {
        let id = app.connections.borrow().next;
        let app = Rc::clone(app);
        Place { app, id }
    }

    /// Says whether the client is one that has asked for nothing.
    fn set_silent(&self, silent: bool) {
        let mut connections = self.app.connections.borrow_mut();
        if let Some((since, _)) = connections.open.get_mut(&self.id) {
            *since = silent.then(Instant::now);
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.app.connections.borrow_mut().open.remove(&self.id);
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

/// How much of the body of a request was not read yet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unread {
    Length(u64),
    Chunked,
}

pub struct Connection {
    socket: Socket,
    place: Place,
    /// The connection stays after the current request.
    keep: bool,
    /// The current request was made by `HEAD`: no body is sent.
    bodiless: bool,
    /// Pages of other sites may read the answer to it.
    pub open_to_sites: bool,
    /// A page made it that asks its user for the password itself.
    pub has_form: bool,
    body: Unread,
}

impl Connection {
    fn new(socket: Socket, place: Place) -> Connection {
        Connection {
            socket,
            place,
            keep: true,
            bodiless: false,
            open_to_sites: true,
            has_form: false,
            body: Unread::Length(0),
        }
    }

    pub fn is_secret(&self) -> bool {
        self.socket.is_secret()
    }

    async fn run(&mut self, app: &App) -> io::Result<()> {
        let mut patience = HEAD;
        while self.keep {
            self.place.set_silent(true);
            let Some(request) = self.request(patience).await? else {
                break;
            };
            self.place.set_silent(false);
            patience = IDLE;
            api::answer(app, self, &request).await?;
            // The rest of a body nobody read would pass for the next request.
            self.keep &= self.body == Unread::Length(0);
        }
        self.socket.finish().await?;
        // Closing at once would destroy the response while the client still sends.
        let drain = async {
            while self.socket.read().await.is_ok_and(|count| count > 0) {
                self.socket.buffer.clear();
            }
        };
        let _ = timeout(LINGER, drain).await;
        Ok(())
    }

    /// Keeps the client waiting, as one that makes way for others.
    pub async fn delay(&mut self, time: Duration) {
        self.place.set_silent(true);
        sleep(time).await;
        self.place.set_silent(false);
    }

    /// Waits for `work`, but not longer than the client does.
    pub async fn wait<T>(&mut self, work: impl Future<Output = T>) -> io::Result<T> {
        tokio::select! {
            biased;
            done = work => Ok(done),
            error = self.socket.gone() => Err(error),
        }
    }

    /// Reads the next request but for its body. `None` when the connection is over, a bad request
    /// answered.
    async fn request(&mut self, patience: Duration) -> io::Result<Option<Request>> {
        if self.socket.buffer.is_empty() {
            self.socket.buffer = Vec::new();
            match timeout(patience, self.socket.read()).await {
                Ok(Ok(count)) if count > 0 => {}
                _ => return Ok(None),
            }
        }
        let mut seen = 0;
        let head = async {
            loop {
                match Request::parse(&self.socket.buffer, &mut seen) {
                    Ok(None) => {}
                    other => return other,
                }
                match self.socket.read().await {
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
            Ok(Some((mut request, used))) => {
                self.socket.buffer.drain(..used);
                split_target(&mut request);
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
        let mut codings = request
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("transfer-encoding"));
        self.body = match (codings.next(), codings.next()) {
            (None, _) => match content_length(&request) {
                Some(length) => Unread::Length(length),
                None => return self.refuse(400, "bad Content-Length").await,
            },
            (Some((_, coding)), None) if coding.eq_ignore_ascii_case(b"chunked") => Unread::Chunked,
            _ => return self.refuse(501, "unknown transfer coding").await,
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
    /// that it is longer, or malformed.
    pub async fn body(&mut self, request: &Request, max: u64) -> io::Result<Option<Vec<u8>>> {
        timeout(BODY, self.read_body(request, max)).await?
    }

    /// Whether the body of the current request may be longer than this.
    pub fn may_exceed(&self, length: u64) -> bool {
        match self.body {
            Unread::Length(left) => left > length,
            Unread::Chunked => true,
        }
    }

    async fn read_body(&mut self, request: &Request, max: u64) -> io::Result<Option<Vec<u8>>> {
        let (mut chunked, mut left) = match self.body {
            Unread::Length(length) => (None, length),
            Unread::Chunked => (Some(Chunked::default()), 0),
        };
        let mut body = Vec::new();
        if left <= max && request.has_token("expect", "100-continue") {
            self.write(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        }
        loop {
            if let Some(chunked) = &mut chunked {
                left = match chunked.next() {
                    Next::Data(left) => left,
                    Next::Framing => {
                        self.fill().await?;
                        match chunked.feed(&self.socket.buffer) {
                            Ok(used) => self.socket.buffer.drain(..used),
                            Err(error) => {
                                self.text(400, error).await?;
                                return Ok(None);
                            }
                        };
                        continue;
                    }
                    Next::End => break,
                };
            }
            if left > max - body.len() as u64 {
                self.text(413, "request too large").await?;
                return Ok(None);
            }
            if left == 0 {
                break;
            }
            self.fill().await?;
            let part = left.min(self.socket.buffer.len() as u64);
            body.extend(self.socket.buffer.drain(..part as usize));
            left -= part;
            if let Some(chunked) = &mut chunked {
                chunked.took(part);
            }
        }
        self.body = Unread::Length(0);
        Ok(Some(body))
    }

    /// Reads more of a body, unless there is some.
    async fn fill(&mut self) -> io::Result<()> {
        if self.socket.buffer.is_empty() && timeout(STEP, self.socket.read()).await?? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    /// A response with a line of text.
    pub async fn text(&mut self, status: u16, text: &str) -> io::Result<()> {
        let head = Head::new(status).header("Content-Type", "text/plain; charset=utf-8");
        self.respond(head, text.as_bytes()).await
    }

    /// A response with a body that is in memory.
    pub async fn respond(&mut self, mut head: Head, body: &[u8]) -> io::Result<()> {
        head.length = body.len() as u64;
        self.keep &= self.body == Unread::Length(0);
        let body = if self.bodiless { &[] } else { body };
        let (first, rest) = body.split_at(body.len().min(PART));
        let mut wire = self.encode(&head).into_bytes();
        wire.extend_from_slice(first);
        self.write(&wire).await?;
        self.write(rest).await
    }

    /// A response with only a head: to `HEAD`, or one that has no body.
    pub async fn respond_head(&mut self, head: &Head) -> io::Result<()> {
        self.keep &= self.body == Unread::Length(0);
        let wire = self.encode(head);
        self.write(wire.as_bytes()).await
    }

    /// A response with everything `reader` has to give.
    pub async fn stream(&mut self, mut head: Head, mut reader: Reader) -> io::Result<()> {
        head.length = reader.left();
        self.respond_head(&head).await?;
        send(&mut self.socket, &mut reader).await
    }

    /// A response with so many zeros.
    pub async fn zeros(&mut self, mut left: u64) -> io::Result<()> {
        static ZEROS: [u8; 64 << 10] = [0; 64 << 10];
        let mut head = Head::new(200).header("Content-Type", "application/octet-stream");
        head.length = left;
        self.respond_head(&head).await?;
        while left > 0 && !self.bodiless {
            let part = left.min(ZEROS.len() as u64);
            self.write(&ZEROS[..part as usize]).await?;
            left -= part;
        }
        Ok(())
    }

    fn encode(&self, head: &Head) -> String {
        let reason = match head.status {
            200 => "OK",
            204 => "No Content",
            206 => "Partial Content",
            304 => "Not Modified",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            408 => "Request Timeout",
            409 => "Conflict",
            413 => "Content Too Large",
            415 => "Unsupported Media Type",
            416 => "Range Not Satisfiable",
            431 => "Request Header Fields Too Large",
            500 => "Internal Server Error",
            501 => "Not Implemented",
            503 => "Service Unavailable",
            505 => "HTTP Version Not Supported",
            _ => "Unknown",
        };
        let mut out = format!("HTTP/1.1 {} {reason}\r\n", head.status);
        for (name, value) in &head.headers {
            let _ = write!(out, "{name}: {value}\r\n");
        }
        if !matches!(head.status, 204 | 304) {
            let _ = write!(out, "Content-Length: {}\r\n", head.length);
        }
        let connection = if self.keep { "keep-alive" } else { "close" };
        // Lampa is a page of another site to us, and has to read errors too.
        if self.open_to_sites {
            out.push_str("Access-Control-Allow-Origin: *\r\n");
        }
        let _ = write!(out, "Connection: {connection}\r\n\r\n");
        out
    }

    async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        for part in bytes.chunks(PART) {
            timeout(STEP, self.socket.write(part)).await??;
        }
        Ok(())
    }
}

/// A request may name the host in its first line, and then that goes before `Host` (RFC 9112,
/// section 3.2.2).
fn split_target(request: &mut Request) {
    let Some((scheme, rest)) = request.target.split_once("://") else {
        return;
    };
    if !["http", "https"].contains(&scheme.to_ascii_lowercase().as_str()) {
        return;
    }
    let (host, target) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let (host, slash) = (host.into(), if target.starts_with('/') { "" } else { "/" });
    let target = format!("{slash}{target}");
    let headers = &mut request.headers;
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("host"));
    headers.push(("Host".to_string(), host));
    request.target = target;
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
async fn send(socket: &mut Socket, reader: &mut Reader) -> io::Result<()> {
    let mut burst = 0;
    while reader.left() > 0 {
        tokio::select! {
            biased;
            ready = reader.ready() => ready?,
            error = socket.gone() => return Err(error),
        }
        match reader.give(|parts| socket.give(parts)) {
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
                    room = socket.room() => room?,
                    () = reader.closed() => return Err(ErrorKind::ConnectionAborted.into()),
                }
            }
            Err(error) => return Err(error),
        }
    }
    socket.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stand::{Client, Directory, LENGTH, Server, film, form, length, run, show, start};
    use rustls::pki_types::ServerName;
    use rustls::{ClientConfig, RootCertStore};
    use tokio::net::TcpStream;
    use tokio_rustls::TlsConnector;
    use tsr_wire::link::hex;

    #[test]
    fn parts_of_files_are_given_over_one_connection() {
        run(async {
            let (server, link) = start().await;
            let address = server.address;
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

    /// Lampa asks for `/` to show in its settings whether the server is there.
    #[test]
    fn the_root_says_that_the_server_is_here() {
        run(async {
            let (server, _) = start().await;
            let (head, _) = server
                .ask("GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .await;
            assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        });
    }

    #[test]
    fn the_first_line_may_name_the_host() {
        run(async {
            let (server, link) = start().await;
            for (target, host, status) in [
                ("http://127.0.0.1/echo", "evil.example", 200),
                ("HTTP://nas.lan:80/echo", "nas.lan", 200),
                ("http://nas", "nas", 200),
                ("http://nas?a", "nas", 200),
                ("http://evil.example/echo", "127.0.0.1", 403),
                ("ftp://nas/echo", "nas", 404),
                ("http:/echo", "nas", 404),
            ] {
                let request = format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n");
                let (head, _) = server.ask(&request).await;
                let status = format!("HTTP/1.1 {status} ");
                assert!(head.starts_with(&status), "{request}{head}");
            }
            let list = format!("GET http://nas:1/stream?{link}&m3u HTTP/1.1\r\nHost: b\r\n\r\n");
            let list = String::from_utf8(server.ask(&list).await.1).unwrap();
            assert!(list.contains("\nhttp://nas:1/stream/e9.mp4?"), "{list}");
        });
    }

    #[test]
    fn the_speed_can_be_measured() {
        run(async {
            let server = Server::new(Directory::new(), Some("me:x"));
            let mut client = Client::new(server.address).await;
            for (method, path, account, status, sent) in [
                ("GET", "/download/3", "bWU6eA==", 200, 3 << 20),
                ("HEAD", "/download/17592186044415", "bWU6eA==", 200, 0),
                ("GET", "/download/0", "bWU6eA==", 200, 0),
                ("GET", "/download/17592186044416", "bWU6eA==", 400, 43),
                ("GET", "/download/-1", "bWU6eA==", 400, 43),
                ("GET", "/download/3", "", 401, 0),
            ] {
                let account = match account {
                    "" => String::new(),
                    account => format!("Authorization: Basic {account}\r\n"),
                };
                client
                    .send(format!("{method} {path} HTTP/1.1\r\n{account}\r\n"))
                    .await;
                let head = client.head().await;
                let status = format!("HTTP/1.1 {status} ");
                assert!(head.starts_with(&status), "{path} {head}");
                let body = client.body(sent).await;
                assert!(status != "HTTP/1.1 200 " || body.iter().all(|&byte| byte == 0));
            }
        });
    }

    #[test]
    fn silent_connections_do_not_keep_a_client_out() {
        run(async {
            let (server, link) = start().await;
            // Not silent for long, though it came first.
            let mut player = Client::new(server.address).await;
            let mut silent = Vec::new();
            for number in 0..MAX_CONNECTIONS - 1 {
                let mut client = Client::new(server.address).await;
                // Neither is a head that does not end a request.
                if number % 2 == 0 {
                    client.send("GET /echo HTTP/1.1\r\n").await;
                }
                silent.push(client);
            }
            let play = format!("GET /stream?{link}&index=1&play HTTP/1.1\r\n\r\n");
            player.send(&play).await;
            player.head().await;
            for _ in 0..3 {
                let (head, _) = server
                    .ask("GET /echo HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                    .await;
                assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
            }
            assert!(player.body(200_000).await == film()[100_000..]);
            assert!(silent[0].is_closed().await);
        });
    }

    #[test]
    fn forms_that_do_not_come_do_not_hold_up_another() {
        run(async {
            let (server, _) = start().await;
            let form = form(&[], &show());
            let mut stuck = Vec::new();
            for _ in 0..2 {
                let mut client = Client::new(server.address).await;
                client.send(&form[..form.len() - 1]).await;
                stuck.push(client);
            }
            tokio::task::yield_now().await;
            let asked = timeout(Duration::from_secs(5), server.ask(&form)).await;
            let (head, _) = asked.expect("the form waits for those of others");
            assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        });
    }

    #[test]
    fn guessing_a_password_takes_long_for_the_guesser_alone() {
        run(async {
            let server = Server::new(Directory::new(), Some("me:x"));
            let list = r#"{"action":"list"}"#;
            let ask = |header: &str| {
                let length = list.len();
                let head = format!("POST /torrents HTTP/1.1\r\nContent-Length: {length}\r\n");
                format!("{head}{header}\r\n{list}")
            };
            let mut guesser = Client::new(server.address).await;
            let start = Instant::now();
            guesser.send(ask("Authorization: Basic bWU6eQ==\r\n")).await;
            sleep(Duration::from_millis(50)).await;
            // Neither is one that has yet to ask its user.
            for (header, status) in [("Authorization: Basic bWU6eA==\r\n", 200), ("", 401)] {
                let (head, _) = server.ask(ask(header)).await;
                assert!(head.starts_with(&format!("HTTP/1.1 {status} ")), "{head}");
            }
            assert!(start.elapsed() < api::WRONG);
            assert!(guesser.head().await.starts_with("HTTP/1.1 401 "));
            assert!(start.elapsed() >= api::WRONG);
        });
    }

    #[test]
    fn the_end_is_told_to_trackers_and_clients() {
        run(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let tracker = format!("http://{}/a", listener.local_addr().unwrap());
            let (told, mut events) = tokio::sync::mpsc::unbounded_channel();
            tokio::task::spawn_local(async move {
                loop {
                    let mut client = Client::over(listener.accept().await.unwrap().0);
                    told.send(client.head().await).unwrap();
                    let answer = "d8:intervali1800e5:peers0:e";
                    client
                        .send(format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{answer}",
                            answer.len()
                        ))
                        .await;
                }
            });
            let server = Server::new(Directory::new(), None);
            let magnet = format!("magnet:?xt=urn:btih:{}&tr={tracker}", "0".repeat(40));
            let mut client = Client::new(server.address).await;
            client
                .send(format!(
                    "GET /stream?link={}&stat HTTP/1.1\r\n\r\n",
                    magnet.replace('&', "%26")
                ))
                .await;
            let first = events.recv().await.unwrap();
            assert!(first.contains("event=started"), "{first}");
            // The answer is on its way to the engine.
            sleep(Duration::from_millis(50)).await;
            finish(&server.app).await;
            let last = events.try_recv().unwrap();
            assert!(last.contains("event=stopped"), "{last}");
            assert!(client.is_closed().await);
            assert!(server.engine.list().is_empty());
        });
    }

    #[test]
    fn requests_are_answered_in_the_order_they_come() {
        run(async {
            let (server, link) = start().await;
            let address = server.address;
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
            let (server, _) = start().await;
            let mut client = Client::new(server.address).await;
            client.send(form(&[], &show())).await;
            let head = client.head().await;
            assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
            client.body(length(&head)).await;
            client.send(form(&[], b"d4:infodee")).await;
            let head = client.head().await;
            assert!(head.starts_with("HTTP/1.1 400"), "{head}");
            assert!(client.body(length(&head)).await.starts_with(b"{\"error\":"));
            // A client that waits for leave to send the body gets it.
            let form = form(&[], &show());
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
            let (server, link) = start().await;
            let address = server.address;
            for (request, status, stays) in [
                ("GET /x HTTP/1.1\r\n\r\n".to_string(), 404, true),
                ("GET /x HTTP/1.0\r\n\r\n".to_string(), 404, false),
                (
                    "GET /x HTTP/1.1\r\nConnection: close\r\n\r\n".to_string(),
                    404,
                    false,
                ),
                (
                    "GET /x HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello".to_string(),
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
                    format!("GET /play/{}/1 HTTP/1.1\r\n\r\n", "0".repeat(40)),
                    404,
                    true,
                ),
                ("GET /x HTTP/2.0\r\n\r\n".to_string(), 505, false),
                ("GET /\r\n\r\n".to_string(), 400, false),
                (
                    "GET /x HTTP/1.1\r\nContent-Length: x\r\n\r\n".to_string(),
                    400,
                    false,
                ),
                (
                    "GET /x HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n".to_string(),
                    400,
                    false,
                ),
                (
                    "POST /torrent/upload HTTP/1.1\r\nTransfer-Encoding: gzip\r\n\r\n".to_string(),
                    501,
                    false,
                ),
                (
                    "POST /torrents HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nx\r\n".to_string(),
                    400,
                    false,
                ),
                (
                    "POST /torrents HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nfffffff\r\n".to_string(),
                    413,
                    false,
                ),
                (
                    "POST /torrents HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n".to_string(),
                    400,
                    true,
                ),
                (
                    "GET /echo HTTP/1.1\r\nHost: evil.example\r\n\r\n".to_string(),
                    403,
                    true,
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
                        client.send("GET /x HTTP/1.1\r\n\r\n").await;
                        assert!(client.head().await.starts_with("HTTP/1.1 404"), "{shown}");
                    }
                    false => assert!(client.is_closed().await, "{shown}"),
                }
            }
        });
    }

    /// What comes after a request is mostly the next one, but may be all there is.
    #[test]
    fn clients_that_leave_while_they_wait_are_noticed() {
        run(async {
            let server = Server::new(Directory::new(), None);
            // Nobody has this torrent: there will be no data to send.
            let (head, _) = server.ask(form(&[], &show())).await;
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            let hash = hex(&server.engine.list()[0].hash);
            let play = format!("GET /play/{hash}/1 HTTP/1.1\r\n\r\n");
            for _ in 0..3 {
                let mut client = Client::new(server.address).await;
                client.send(&play).await;
                assert_eq!(length(&client.head().await), 200_000);
                client.send("G").await;
                assert!(!server.app.connections.borrow().open.is_empty());
            }
            while !server.app.connections.borrow().open.is_empty() {
                sleep(Duration::from_millis(10)).await;
            }
        });
    }

    #[test]
    fn files_are_given_over_tls() {
        run(async {
            let (server, link) = start().await;
            let pem = Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../tests/localhost.pem"
            ));
            let tls = acceptor(pem, pem).unwrap();
            let listener = listen("127.0.0.1:0".parse().unwrap()).unwrap();
            let address = listener.local_addr().unwrap();
            let app = Rc::clone(&server.app);
            tokio::task::spawn_local(async move { accept(listener, Some(tls), app).await });

            let mut roots = RootCertStore::empty();
            roots
                .add(CertificateDer::from_pem_file(pem).unwrap())
                .unwrap();
            let config = ClientConfig::builder_with_provider(cryptography())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
            let connector = TlsConnector::from(Arc::new(config));
            // One that says nothing does not keep the others waiting.
            let _silent = TcpStream::connect(address).await.unwrap();
            let stream = TcpStream::connect(address).await.unwrap();
            let name = ServerName::try_from("localhost").unwrap();
            let mut client = Client::over(connector.connect(name, stream).await.unwrap());
            for (index, range) in [(1, 100_000..LENGTH), (2, 0..100_000)] {
                let request = format!(
                    "GET /stream?{link}&index={index}&play HTTP/1.1\r\nRange: bytes=1-\r\n\r\n"
                );
                client.send(&request).await;
                let head = client.head().await;
                assert!(head.starts_with("HTTP/1.1 206"), "{head}");
                let body = client.body(length(&head)).await;
                assert!(body == film()[range.start + 1..range.end], "{index}");
            }
            client
                .send(format!(
                    "GET /stream?{link}&m3u HTTP/1.1\r\nHost: a.lan:1\r\n\r\n"
                ))
                .await;
            let head = client.head().await;
            let list = String::from_utf8(client.body(length(&head)).await).unwrap();
            assert!(list.contains("\nhttps://a.lan:1/stream/e9.mp4?"), "{list}");
        });
    }

    #[test]
    fn clients_that_take_nothing_hold_up_nobody() {
        run(async {
            let (server, link) = start().await;
            let address = server.address;
            // More than fits on the way to a client.
            let much = "GET /download/99 HTTP/1.1\r\n\r\n";
            let mut idle = Vec::new();
            for _ in 0..MAX_CONNECTIONS - 1 {
                let mut client = Client::new(address).await;
                client
                    .send(format!(
                        "GET /stream?{link}&index=1&play HTTP/1.1\r\n\r\n{much}"
                    ))
                    .await;
                idle.push(client);
            }
            let mut client = Client::new(address).await;
            client
                .send(format!("GET /stream?{link}&index=2&play HTTP/1.1\r\n\r\n"))
                .await;
            let head = client.head().await;
            assert!(client.body(length(&head)).await == film()[..100_000]);
            client.send(much).await;
            client.head().await;
            let mut one_more = Client::new(address).await;
            let head = one_more.head().await;
            assert!(head.starts_with("HTTP/1.1 503"));
            let body = one_more.body(length(&head)).await;
            assert_eq!(body, br#"{"error":"too many connections"}"#);
            drop(idle);
            sleep(Duration::from_millis(200)).await;
            let mut client = Client::new(address).await;
            client.send("GET /x HTTP/1.1\r\n\r\n").await;
            assert!(client.head().await.starts_with("HTTP/1.1 404"));
        });
    }
}

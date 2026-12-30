//! What the server can be asked, by the paths of TorrServer.

mod torrserver;

use std::cell::{Cell, RefCell};
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio::task::spawn_local;
use tsr_engine::{Delete, Engine, InfoHash, OpenError, Place, Rules};
use tsr_wire::head::Request;
use tsr_wire::json::{self, Value};
use tsr_wire::link::{Link, decode, hex};
use tsr_wire::magnet::parse_hash;
use tsr_wire::range::{self, Answer};
use tsr_wire::{multipart, torrent};

use crate::access::{self, Accounts};
use crate::apply::{self, Doors};
use crate::config::{Config, Failure};
use crate::files::{self, Files};
use crate::http::{Connection, Head};
use crate::library::{Details, Library};
use crate::listen::Connections;
use crate::page::Page;
use crate::settings::{Invalid, KEYS, Settings};
use crate::{memory, playlist, preload, status, viewed};

/// A form with a torrent file of the largest size, and the rest of the form.
const MAX_FORM: u64 = torrent::MAX_SIZE as u64 + (1 << 20);
/// Lampa describes a whole film in `data`.
const MAX_JSON: u64 = 1 << 20;
/// How long the answer to a wrong password takes.
pub const WRONG: Duration = Duration::from_secs(1);
/// Clients look for `MatriX` and the number of the version whose API they may use.
const VERSION: &str = concat!("MatriX.153 TSR/", env!("CARGO_PKG_VERSION"));

/// A browser lets any page send the commands of TorrServer, but the clients on such pages know
/// nothing of the disk.
const FOREIGN: &str = "a page of another site may not store or delete files";

const OWN: &str = "the folder for downloads is the one with the list of torrents";

pub struct App {
    pub library: Rc<Library>,
    pub accounts: RefCell<Accounts>,
    pub config: Config,
    page: Page,
    /// Forms are read into memory, so not many large ones at a time.
    uploads: Semaphore,
    pub connections: RefCell<Connections>,
    pub doors: RefCell<Doors>,
    /// The server is about to end.
    pub stopping: Cell<bool>,
}

/// Why a request is not done: a status, and what is told with it.
struct Refusal(u16, String);

type Outcome<T> = Result<T, Refusal>;

fn refuse<T>(status: u16, text: impl Into<String>) -> Outcome<T> {
    Err(Refusal(status, text.into()))
}

impl App {
    /// Starts all there is and takes the addresses.
    pub fn open(directory: &Path, config: Config) -> Result<Rc<App>, String> {
        let settings = config.settings();
        let ready = apply::prepare(&settings, |_| true, &Doors::default());
        let ready = ready.map_err(|error| error.to_string())?;
        let engine = Engine::new(tsr_engine::Config {
            limits: settings.limits(),
            allow_loopback: config.allow_loopback,
            trackers: settings.trackers(config.allow_loopback),
        });
        let rules = Rules {
            private: false,
            loopback: config.allow_loopback,
            v4_only: false,
        };
        let library = Library::open(engine, directory, rules).map_err(|error| {
            format!("cannot use the directory {}: {error}", directory.display())
        })?;
        let app = Rc::new(App {
            library: Rc::new(library),
            accounts: RefCell::default(),
            config,
            page: Page::new(),
            uploads: Semaphore::new(2),
            connections: RefCell::default(),
            doors: RefCell::default(),
            stopping: Cell::new(false),
        });
        apply::apply(&app, &settings, ready);
        Ok(app)
    }

    /// Asked once more after a pause: there may be another password since the request began, or its
    /// address may be closed.
    fn still_admits(&self, to: &Connection, request: &Request) -> bool {
        to.is_welcome() && self.accounts.borrow().admit(request)
    }

    /// Changes settings in what runs, and in the file where that has a say. `null` is as if nobody
    /// had set one; those of `reset` are again what the flags, the variables and the file say.
    async fn configure(
        self: &Rc<App>,
        to: &Connection,
        request: &Request,
        changes: &[(String, Value)],
        reset: &[String],
    ) -> Result<(), Failure> {
        // Until all is done: another change is to come upon all of this one or nothing.
        let _turn = self.config.settle().await;
        if !self.still_admits(to, request) {
            return Err(Failure::Unauthorized);
        }
        let mut draft = self.config.draft(changes, reset)?;
        let asked = |names: &[&str]| {
            names.iter().any(|name| {
                changes.iter().any(|(changed, _)| changed == name)
                    || self.config.is_changed(&draft, name)
            })
        };
        self.check(changes, draft.settings())?;
        let ready = apply::prepare(draft.settings(), asked, &self.doors.borrow())?;
        self.config.save(&mut draft).await?;
        // Those of a file edited by hand are among them.
        let changed = KEYS.iter().map(|key| key.name);
        let changed: Vec<_> = changed
            .filter(|name| self.config.is_changed(&draft, name))
            .collect();
        self.config.adopt(draft);
        let named = changed.iter().map(|name| match self.config.origin(name) {
            "session" => format!("{name} until a restart"),
            _ => (*name).to_string(),
        });
        let named = named.collect::<Vec<_>>().join(", ");
        if !named.is_empty() {
            tsr_engine::info!("settings changed: {named}");
        }
        apply::apply(self, &self.config.settings(), ready);
        Ok(())
    }

    /// What a start puts up with, for the sake of servers that run, but no change is to bring about.
    fn check(&self, changes: &[(String, Value)], new: &Settings) -> Result<(), Invalid> {
        let set = changes.iter().filter(|(_, value)| *value != Value::Null);
        let is_changed = |name| set.clone().any(|(changed, _)| changed == name);
        let most = memory::most_cache();
        if is_changed("cache") && new.cache > self.config.settings().cache && new.cache > most {
            let text = format!("there is memory for {} MiB at most", most >> 20);
            return Err(Invalid::new("cache", text));
        }
        if is_changed("downloads") && self.library.is_own(&new.downloads) {
            return Err(Invalid::new("downloads", OWN));
        }
        Ok(())
    }

    /// Where a client wants a torrent stored, if at all.
    fn place(&self, name: &str) -> Result<Option<Place>, String> {
        let settings = self.config.settings();
        match name {
            "" => Ok(None),
            "folder" if self.library.is_own(&settings.downloads) => Err(OWN.to_string()),
            "folder" => Ok(Some(Place::Folder(settings.downloads.clone()))),
            "s3" => match &settings.s3 {
                Some(bucket) => Ok(Some(Place::S3(bucket.clone()))),
                None => Err("S3 is not set up".to_string()),
            },
            other => Err(format!("unknown storage: {other:?}")),
        }
    }
}

/// Answers one request.
pub async fn answer(app: &Rc<App>, to: &mut Connection, request: &Request) -> io::Result<()> {
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((&request.target, ""));
    let interface = path.starts_with("/api/");
    to.open_to_sites = !interface;
    let asked_by_page = request.header("x-requested-with") == Some(b"tsr");
    to.has_form = interface || asked_by_page;
    // Those that ask know neither the password nor a name of ours, and learn nothing.
    if matches!(path, "/healthz" | "/readyz") && matches!(request.method.as_str(), "GET" | "HEAD") {
        return match path == "/readyz" && app.stopping.get() {
            true => to.text(503, "stopping").await,
            false => to.text(200, "ok").await,
        };
    }
    if !app.accounts.borrow().required() && !access::is_ours(request, &app.config.settings().hosts)
    {
        let text = "this name may be a stranger's: use the IP address of the server, \
                    or start it with --auth, or with this name in --hosts";
        return to.text(403, text).await;
    }
    if interface {
        return interface_settings(app, to, request, path).await;
    }
    // Browsers ask for leave without the password, so before it is looked at.
    if request.method == "OPTIONS" {
        let head = Head::new(204)
            .header("Access-Control-Allow-Methods", "GET, HEAD, POST, OPTIONS")
            // Not `X-TSR`: only our page may send that.
            .header(
                "Access-Control-Allow-Headers",
                "Accept, Authorization, Content-Type, Origin, Range, X-Requested-With",
            )
            .header("Access-Control-Allow-Private-Network", "true")
            .header("Access-Control-Max-Age", "43200");
        return to.respond_head(&head).await;
    }
    let under = |place: &str| {
        let rest = path.strip_prefix(place)?;
        (rest.is_empty() || rest.starts_with('/')).then_some(rest)
    };
    let command = match path {
        "/torrents" | "/torrent/upload" | "/settings" | "/cache" | "/viewed" => true,
        _ if matches!(path, "/" | "/echo")
            || under("/stream").is_some()
            || under("/play").is_some()
            || under("/playlist").is_some()
            || under("/download").is_some() =>
        {
            false
        }
        _ => return to.text(404, "not found").await,
    };
    let (allowed, wanted) = match command {
        true => ("POST", request.method == "POST"),
        false => (
            "GET, HEAD",
            matches!(request.method.as_str(), "GET" | "HEAD"),
        ),
    };
    if !wanted {
        let head = Head::new(405).header("Allow", allowed);
        return to.respond(head, b"").await;
    }
    let admitted = app.accounts.borrow().admit(request);
    if !admitted && request.header("authorization").is_some() {
        to.delay(WRONG).await;
    }
    if command && !admitted {
        return unauthorized(to).await;
    }
    if path == "/torrent/upload" {
        return upload(app, to, request).await;
    }
    if command {
        let Some(body) = to.body(request, MAX_JSON).await? else {
            return Ok(());
        };
        if !app.still_admits(to, request) {
            return unauthorized(to).await;
        }
        // Lampa sends JSON without saying so: the type is not looked at.
        let outcome = match json::parse(&body) {
            Ok(body) => match path {
                "/torrents" if text(&body, "action") == "list" => {
                    let list = list_torrents(&app.library, is_brief(&body));
                    return raw(to, Head::new(200), &list).await;
                }
                "/torrents" => torrents(app, request, &body).await,
                "/settings" => settings(app, to, request, &body).await,
                "/cache" => cache(app, &body),
                _ => viewed(app, &body).await,
            },
            Err(text) => refuse(400, text),
        };
        return match outcome {
            Ok(Some(value)) => json(to, 200, &value).await,
            Ok(None) => to.respond(Head::new(200), b"").await,
            Err(refusal) => tell(to, refusal).await,
        };
    }
    if path == "/echo" {
        return to.text(200, VERSION).await;
    }
    // Lampa looks here to show in its settings whether there is a server.
    if path == "/" {
        return app.page.answer(to, request).await;
    }
    // Lampa and TorrServe measure the speed by it. The size is in MiB.
    if let Some(size) = under("/download") {
        if !admitted {
            return unauthorized(to).await;
        }
        let size = size.trim_start_matches('/').parse::<u64>().ok();
        return match size.and_then(|size| size.checked_mul(1 << 20)) {
            Some(size) => to.zeros(size).await,
            None => error(to, 400, "the size is not a number of MiB").await,
        };
    }
    if let Some(rest) = under("/playlist") {
        return playlist(app, to, request, rest, query).await;
    }
    if let Some(rest) = under("/play") {
        let (hash, number) = rest
            .trim_start_matches('/')
            .split_once('/')
            .unwrap_or_default();
        return play(app, to, request, hash, number, admitted).await;
    }
    let name = under("/stream").unwrap_or_default();
    stream(app, to, request, name, query, admitted).await
}

async fn json(to: &mut Connection, status: u16, value: &Value) -> io::Result<()> {
    let mut body = String::new();
    value.write(&mut body);
    raw(to, Head::new(status), &body).await
}

async fn raw(to: &mut Connection, head: Head, body: &str) -> io::Result<()> {
    let head = head.header("Content-Type", "application/json; charset=utf-8");
    to.respond(head, body.as_bytes()).await
}

async fn error(to: &mut Connection, status: u16, text: &str) -> io::Result<()> {
    fail(to, Head::new(status), text).await
}

async fn fail(to: &mut Connection, head: Head, text: &str) -> io::Result<()> {
    let mut body = String::new();
    Value::Object(vec![("error".to_string(), text.into())]).write(&mut body);
    raw(to, head, &body).await
}

async fn tell(to: &mut Connection, Refusal(status, text): Refusal) -> io::Result<()> {
    match status {
        401 => unauthorized(to).await,
        _ if text.is_empty() => to.respond(Head::new(status), b"").await,
        _ => error(to, status, &text).await,
    }
}

async fn unauthorized(to: &mut Connection) -> io::Result<()> {
    let mut head = Head::new(401);
    // With this the browser would open a form of its own.
    if !to.has_form {
        head = head.header(
            "WWW-Authenticate",
            "Basic realm=\"Authorization Required\", charset=\"UTF-8\"",
        );
    }
    to.respond(head, b"").await
}

/// A text of a request, empty when there is none.
fn text(body: &Value, name: &str) -> String {
    match body.get(name) {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// Whether only what changes is asked for: our own page asks again and again.
fn is_brief(body: &Value) -> bool {
    body.get("brief") == Some(&Value::Bool(true))
}

fn details(body: &Value) -> Details {
    Details {
        title: text(body, "title"),
        category: text(body, "category"),
        poster: text(body, "poster"),
        data: text(body, "data"),
    }
}

/// The torrent a command is about.
fn named(body: &Value) -> Outcome<Option<InfoHash>> {
    match text(body, "hash").as_str() {
        "" => refuse(400, "hash is empty"),
        hash => Ok(parse_hash(hash)),
    }
}

/// All torrents as JSON. Together they may be large, so each is written before the next is made.
fn list_torrents(library: &Library, brief: bool) -> String {
    let mut out = "[".to_string();
    for (hash, open) in library.list() {
        if let Some(torrent) = status::torrent(library, &hash, open.as_ref(), brief) {
            if out.len() > 1 {
                out.push(',');
            }
            torrent.write(&mut out);
        }
    }
    out.push(']');
    out
}

async fn torrents(app: &App, request: &Request, body: &Value) -> Outcome<Option<Value>> {
    let library = &app.library;
    let files = body.get("delete_files") == Some(&Value::Bool(true));
    // Clients of TorrServer do not say, and nobody else would tell their users of what is left.
    let deleted = match body.get("delete_files") {
        Some(Value::Bool(false)) => None,
        _ if files => Some(Delete::All),
        _ => Some(Delete::Uploads),
    };
    let place = text(body, "storage");
    if (files || !place.is_empty()) && access::is_foreign(request) {
        return refuse(403, FOREIGN);
    }
    let failed = |text| Refusal(500, text);
    match text(body, "action").as_str() {
        "add" => {
            let link = text(body, "link").replace("&amp;", "&");
            if link.is_empty() {
                return refuse(400, "link is empty");
            }
            let bad = |text| Refusal(400, text);
            let link = Link::parse(&link).map_err(bad)?;
            // Clients that have the word from a form send it as a text.
            let save = match body.get("save_to_db") {
                Some(Value::String(text)) => text == "true",
                save => save == Some(&Value::Bool(true)),
            };
            let place = app.place(&place).map_err(bad)?;
            let added = library.add_link(link, details(body), save, place).await;
            Ok(status::full(library, &added.map_err(bad)?, false))
        }
        "get" => {
            let Some(hash) = named(body)? else {
                return refuse(404, "");
            };
            match library.wake(&hash).await.map_err(failed)? {
                true => Ok(status::full(library, &hash, is_brief(body))),
                false => refuse(404, ""),
            }
        }
        "set" => {
            if let Some(hash) = named(body)? {
                library.set(&hash, details(body)).await.map_err(failed)?;
            }
            Ok(None)
        }
        "rem" => {
            if let Some(hash) = named(body)? {
                library.remove(&[hash], deleted).await.map_err(failed)?;
            }
            Ok(None)
        }
        "drop" => {
            if let Some(hash) = named(body)? {
                library.close(&hash);
            }
            Ok(None)
        }
        "wipe" => library.wipe().await.map(|()| None).map_err(failed),
        other => refuse(400, format!("unknown action: {other:?}")),
    }
}

/// The settings as TorrServer has them.
async fn settings(
    app: &Rc<App>,
    to: &Connection,
    request: &Request,
    body: &Value,
) -> Outcome<Option<Value>> {
    let now = torrserver::settings(&app.config.settings());
    let action = text(body, "action");
    if action == "get" {
        return Ok(Some(now));
    }
    // Any page can send such a request, and a browser that knows the password adds it by itself.
    if matches!(action.as_str(), "set" | "def") && access::is_foreign(request) {
        return refuse(403, "a page of another site may not change settings");
    }
    let changes = match action.as_str() {
        "set" => match body.get("sets") {
            Some(sets @ Value::Object(_)) => {
                let chosen = matches!(app.config.origin("preload"), "file" | "session");
                torrserver::changes(sets, &now, chosen, memory::most_cache() >> 20)
            }
            _ => return refuse(400, "sets is empty"),
        },
        "def" => {
            let names = torrserver::SETTINGS.into_iter();
            let names = names.filter(|name| !app.config.is_fixed(name));
            Ok(names.map(|name| (name.to_string(), Value::Null)).collect())
        }
        _ => return refuse(400, "action is empty"),
    };
    let reset = match action.as_str() {
        "def" => torrserver::SETTINGS.map(str::to_string).to_vec(),
        _ => Vec::new(),
    };
    let done = match changes {
        Ok(changes) => app.configure(to, request, &changes, &reset).await,
        Err(invalid) => Err(invalid.into()),
    };
    match done {
        Ok(()) => Ok(None),
        Err(failure) => {
            let (status, Invalid { key, text }) = explain(failure);
            refuse(
                status,
                if key.is_empty() {
                    text
                } else {
                    format!("{key}: {text}")
                },
            )
        }
    }
}

/// A status, and which setting is to blame for what.
fn explain(failure: Failure) -> (u16, Invalid) {
    match failure {
        Failure::Invalid(invalid) => (400, invalid),
        Failure::Unauthorized => (401, Invalid::new("", "")),
        Failure::Io(text) => (500, Invalid::new("", text)),
    }
}

/// `/api/settings`, for our own page alone.
async fn interface_settings(
    app: &Rc<App>,
    to: &mut Connection,
    request: &Request,
    path: &str,
) -> io::Result<()> {
    if path != "/api/settings" {
        return error(to, 404, "not found").await;
    }
    if !matches!(request.method.as_str(), "GET" | "PUT") {
        return to
            .respond(Head::new(405).header("Allow", "GET, PUT"), b"")
            .await;
    }
    if !app.accounts.borrow().admit(request) {
        if request.header("authorization").is_some() {
            to.delay(WRONG).await;
        }
        return unauthorized(to).await;
    }
    if request.method == "PUT" {
        // Pages of other sites cannot send this type without asking first, and are not let.
        let kind = request.header("content-type").unwrap_or_default();
        let kind = kind.split(|&byte| byte == b';').next().unwrap_or_default();
        if !kind.trim_ascii().eq_ignore_ascii_case(b"application/json") {
            return error(to, 415, "Content-Type is not application/json").await;
        }
        let Some(body) = to.body(request, MAX_JSON).await? else {
            return Ok(());
        };
        let mut changes = match json::parse(&body) {
            Ok(Value::Object(changes)) => changes,
            Ok(_) => return error(to, 400, "not a JSON object").await,
            Err(text) => return error(to, 400, text).await,
        };
        let mut reset = Vec::new();
        if let Some(at) = changes.iter().position(|(name, _)| name == "reset") {
            let names = match changes.remove(at).1 {
                Value::Array(names) => names,
                _ => return error(to, 400, "reset is not a list of settings").await,
            };
            for name in names {
                match name {
                    Value::String(name) => reset.push(name),
                    _ => return error(to, 400, "reset is not a list of settings").await,
                }
            }
        }
        if let Err(failure) = app.configure(to, request, &changes, &reset).await {
            let (status, Invalid { key, text }) = explain(failure);
            if status == 401 {
                return unauthorized(to).await;
            }
            let mut members = vec![("error".to_string(), text.as_str().into())];
            if !key.is_empty() {
                members.push(("key".to_string(), key.as_str().into()));
            }
            return json(to, status, &Value::Object(members)).await;
        }
    }
    json(to, 200, &app.config.document()).await
}

fn cache(app: &App, body: &Value) -> Outcome<Option<Value>> {
    if text(body, "action") != "get" {
        return refuse(400, "");
    }
    match named(body)?.filter(|hash| app.library.knows(hash)) {
        Some(hash) => Ok(Some(status::cache(&app.library, &hash, is_brief(body)))),
        None => refuse(404, ""),
    }
}

/// What was watched, and where it was left.
async fn viewed(app: &App, body: &Value) -> Outcome<Option<Value>> {
    let library = &app.library;
    let viewed = &library.viewed;
    let action = text(body, "action");
    match action.as_str() {
        "list" => match text(body, "hash").as_str() {
            "" => return Ok(Some(viewed.list(None))),
            hash => {
                let list = parse_hash(hash).map(|hash| viewed.list(Some(&hash)));
                return Ok(Some(list.unwrap_or(Value::Array(Vec::new()))));
            }
        },
        "set" | "rem" => {}
        _ => return Ok(None),
    }
    let Some(hash) = named(body)? else {
        return Ok(None);
    };
    let rem = action == "rem";
    let number = match body.get("file_index") {
        None | Some(Value::Null) => Some(0),
        Some(Value::Number(number)) if rem && &**number == "-1" => None,
        Some(Value::Number(number)) => match number.parse() {
            Ok(number) => Some(number),
            Err(_) => return refuse(400, "\"file_index\" is wrong"),
        },
        Some(_) => return refuse(400, "\"file_index\" is wrong"),
    };
    let failed = |text| Refusal(500, text);
    match number {
        Some(number) if !rem => {
            let time = match body.get("timecode") {
                None | Some(Value::Null) => 0.0,
                Some(time) => match viewed::time(time) {
                    Some(time) => time,
                    None => return refuse(400, "\"timecode\" is wrong"),
                },
            };
            viewed.set(&hash, number, Some(time)).map_err(failed)?;
        }
        number => viewed.remove(&hash, number),
    }
    library.save_viewed().await.map(|()| None).map_err(failed)
}

/// Adds the torrent files of a form.
async fn upload(app: &App, to: &mut Connection, request: &Request) -> io::Result<()> {
    // Few torrents are larger than that, and those have only each other to wait for.
    let _turn = match to.may_exceed(MAX_JSON) {
        true => Some(to.wait(app.uploads.acquire()).await?),
        false => None,
    };
    let Some(body) = to.body(request, MAX_FORM).await? else {
        return Ok(());
    };
    if !app.still_admits(to, request) {
        return unauthorized(to).await;
    }
    let kind = request.header("content-type").unwrap_or_default();
    let parts = match multipart::parse(kind, &body) {
        Ok(parts) => parts,
        Err(text) => return error(to, 400, text).await,
    };
    let field = |name: &str| {
        let mut fields = parts.iter().filter(|part| !part.file);
        let field = fields.find(|part| part.name == name)?;
        Some(String::from_utf8_lossy(field.data).into_owned())
    };
    let details = Details {
        title: field("title").unwrap_or_default(),
        category: field("category").unwrap_or_default(),
        poster: field("poster").unwrap_or_default(),
        data: field("data").unwrap_or_default(),
    };
    let save = field("save").is_some();
    let place = field("storage").unwrap_or_default();
    if !place.is_empty() && access::is_foreign(request) {
        return error(to, 403, FOREIGN).await;
    }
    let place = match app.place(&place) {
        Ok(place) => place,
        Err(text) => return error(to, 400, &text).await,
    };
    let mut added = Vec::new();
    let mut failed = "a form without a file".to_string();
    for part in parts.iter().filter(|part| part.file) {
        let library = &app.library;
        let hash = library.add_file(part.data, details.clone(), save, place.clone());
        match hash.await {
            Ok(hash) => added.extend(status::full(&app.library, &hash, false)),
            Err(text) => failed = text,
        }
    }
    match added.len() {
        0 => error(to, 400, &failed).await,
        1 => json(to, 200, &added[0]).await,
        _ => json(to, 200, &Value::Array(added)).await,
    }
}

/// The value of a parameter of a query; it may be there without one.
fn parameter<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == name).then_some(value)
    })
}

/// The file a playlist is to start from.
fn first(library: &Library, query: &str, hash: &InfoHash) -> Option<usize> {
    match parameter(query, "index").filter(|index| !index.is_empty()) {
        Some(index) => index.parse().ok(),
        None => parameter(query, "fromlast")
            .and_then(|_| library.viewed.last(hash))
            .map(|number| number as usize),
    }
}

/// Waits for the files of a torrent.
async fn ready(library: &Rc<Library>, hash: InfoHash) -> Outcome<(InfoHash, Rc<Files>)> {
    match library.wake(&hash).await {
        Ok(true) => match library.ready(&hash).await {
            Some(files) => Ok((hash, files)),
            None => refuse(500, "torrent connection timeout"),
        },
        Ok(false) => refuse(404, "torrent not found"),
        Err(error) => refuse(500, error),
    }
}

/// Finds the torrent a link names, adding it if it is new, and waits for its files.
async fn find(
    library: Rc<Library>,
    link: Link,
    details: Details,
) -> Outcome<(InfoHash, Rc<Files>)> {
    let known = match &link {
        Link::Magnet(hash, _) => Some(*hash).filter(|hash| library.knows(hash)),
        // Players ask again for every jump: the file is not fetched each time.
        Link::Url(address) => library.at(address),
    };
    let hash = match known {
        Some(hash) => hash,
        None => {
            let added = library.add_link(link, details, false, None).await;
            added.map_err(|error| Refusal(400, error))?
        }
    };
    ready(&library, hash).await
}

/// `/stream`: plays a file, preloads it, lists the files or tells how the torrent is doing.
async fn stream(
    app: &App,
    to: &mut Connection,
    request: &Request,
    name: &str,
    query: &str,
    admitted: bool,
) -> io::Result<()> {
    let has = |name| parameter(query, name).is_some();
    let value = |name| decode(parameter(query, name).unwrap_or_default()).into_owned();
    let link = value("link");
    if link.is_empty() {
        return error(to, 400, "link should not be empty").await;
    }
    let link = match Link::parse(&link) {
        Ok(link) => link,
        // Some clients encode the link twice.
        Err(text) => match Link::parse(&decode(&link)) {
            Ok(link) => link,
            Err(_) => return error(to, 400, &text).await,
        },
    };
    if !admitted {
        // Players have no password, so what is known already can be read without it.
        let known = matches!(&link, Link::Magnet(hash, _) if app.library.knows(hash));
        if !known || has("stat") || !(has("play") || has("m3u")) {
            return unauthorized(to).await;
        }
    }
    let details = Details {
        title: value("title"),
        category: value("category"),
        poster: value("poster"),
        data: String::new(),
    };
    let index = parameter(query, "index").and_then(|number| number.parse::<usize>().ok());
    let found = find(Rc::clone(&app.library), link, details);
    let found = match has("preload") && admitted {
        // It goes on when the client hangs up, and clients do so on purpose.
        true => {
            let (library, settings) = (Rc::clone(&app.library), app.config.settings());
            let task = spawn_local(async move {
                let (hash, files) = found.await?;
                let number = if files.len() == 1 { Some(1) } else { index };
                let file = files.position(number.unwrap_or(1));
                if let Some(file) = file
                    && let Some(task) = preload::start(&library, hash, &files, file, &settings)
                {
                    let _ = task.await;
                }
                Ok((hash, files))
            });
            to.wait(task).await?.map_err(io::Error::from)?
        }
        false => to.wait(found).await?,
    };
    let (hash, files) = match found {
        Ok(found) => found,
        Err(refusal) => return tell(to, refusal).await,
    };
    if has("save")
        && admitted
        && let Err(text) = app.library.save(&hash).await
    {
        return error(to, 500, &text).await;
    }
    if has("stat") {
        return match status::full(&app.library, &hash, false) {
            Some(value) => json(to, 200, &value).await,
            None => error(to, 404, "torrent not found").await,
        };
    }
    if has("m3u") {
        let from = first(&app.library, query, &hash);
        return list(to, request, name, &hash, &files, from).await;
    }
    if !has("play") {
        return to.respond(Head::new(200), b"").await;
    }
    // TorrServer needs no number for the only file.
    let number = if files.len() == 1 { Some(1) } else { index };
    match number {
        Some(number) => give(app, to, request, &hash, &files, number).await,
        None => error(to, 400, "\"index\" is empty or wrong").await,
    }
}

/// `/play/hash/number`: a file of a known torrent.
async fn play(
    app: &App,
    to: &mut Connection,
    request: &Request,
    hash: &str,
    number: &str,
    admitted: bool,
) -> io::Result<()> {
    let hash = match parse_hash(hash).filter(|hash| app.library.knows(hash)) {
        Some(hash) => hash,
        None if !admitted => return unauthorized(to).await,
        None => return error(to, 404, "torrent not found").await,
    };
    let files = match to.wait(ready(&app.library, hash)).await? {
        Ok((_, files)) => files,
        Err(refusal) => return tell(to, refusal).await,
    };
    let number = if files.len() == 1 {
        Ok(1)
    } else {
        number.parse()
    };
    match number {
        Ok(number) => give(app, to, request, &hash, &files, number).await,
        Err(_) => error(to, 400, "file \"index\" is wrong").await,
    }
}

/// `/playlist?hash=`: the files of a known torrent, to anyone, as in TorrServer.
async fn playlist(
    app: &App,
    to: &mut Connection,
    request: &Request,
    name: &str,
    query: &str,
) -> io::Result<()> {
    let hash = parameter(query, "hash").unwrap_or_default();
    if hash.is_empty() {
        return error(to, 400, "hash is empty").await;
    }
    let Some(hash) = parse_hash(hash).filter(|hash| app.library.knows(hash)) else {
        return error(to, 404, "torrent not found").await;
    };
    match to.wait(ready(&app.library, hash)).await? {
        Ok((_, files)) => {
            let from = first(&app.library, query, &hash);
            list(to, request, name, &hash, &files, from).await
        }
        Err(refusal) => tell(to, refusal).await,
    }
}

async fn list(
    to: &mut Connection,
    request: &Request,
    name: &str,
    hash: &InfoHash,
    files: &Files,
    from: Option<usize>,
) -> io::Result<()> {
    let origin = playlist::origin(request, to.is_secret());
    let body = playlist::write(files, &hex(hash), &origin, from);
    let name = decode(name).replace(|c: char| c == '/' || c == '"' || c.is_control(), "");
    let name = match name.to_ascii_lowercase() {
        lower if lower.is_empty() => format!("{}.m3u", files.info.name.replace('"', "")),
        lower if lower.ends_with(".m3u") || lower.ends_with(".m3u8") => name,
        _ => format!("{name}.m3u"),
    };
    let head = Head::new(200)
        .header("Content-Type", "audio/x-mpegurl")
        // The links are as the client has asked, others may reach us by another name.
        .header("Cache-Control", "no-store")
        .header(
            "Content-Disposition",
            format!("attachment; filename=\"{name}\""),
        );
    to.respond(head, body.as_bytes()).await
}

/// Gives a file, or a part of it, as it comes from the peers.
async fn give(
    app: &App,
    to: &mut Connection,
    request: &Request,
    hash: &InfoHash,
    files: &Files,
    number: usize,
) -> io::Result<()> {
    let Some(at) = files.position(number) else {
        let text = format!("file with id {number} not found");
        return to.text(404, &text).await;
    };
    let file = &files.info.files[at];
    let tag = format!("\"{}-{number}\"", hex(hash));
    let common = |status| {
        Head::new(status)
            .header("Accept-Ranges", "bytes")
            .header("ETag", tag.as_str())
    };
    let known = request.header("if-none-match");
    if known.is_some_and(|known| known == b"*" || known == tag.as_bytes()) {
        return to.respond_head(&common(304)).await;
    }
    // A part is only of use next to parts of the same file.
    let same = request
        .header("if-range")
        .is_none_or(|known| known == tag.as_bytes());
    let answer = match request.header("range").filter(|_| same) {
        Some(header) => range::parse(header, file.length),
        None => Answer::Whole,
    };
    let (head, part) = match answer {
        Answer::Whole => (common(200), 0..file.length),
        Answer::Part(part) => {
            let shown = format!("bytes {}-{}/{}", part.start, part.end - 1, file.length);
            (common(206).header("Content-Range", shown), part)
        }
        Answer::Unsatisfiable => {
            let head = common(416).header("Content-Range", format!("bytes */{}", file.length));
            return to.respond(head, b"").await;
        }
    };
    let mut head = head.header("Content-Type", files::content_type(&file.path));
    if request.method == "HEAD" {
        head.length = part.end - part.start;
        return to.respond_head(&head).await;
    }
    match to.wait(app.library.engine.open(hash, at, part)).await? {
        Ok(reader) => {
            app.library.watched(hash, number as u32);
            to.stream(head, reader).await
        }
        Err(OpenError::NotFound) => error(to, 404, "torrent not found").await,
        Err(OpenError::TooLarge) => error(to, 500, &OpenError::TooLarge.to_string()).await,
        Err(OpenError::Busy) => {
            let head = Head::new(503).header("Retry-After", "5");
            fail(to, head, &OpenError::Busy.to_string()).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stand::{
        Directory, LENGTH, Server, film, form, length, post, put, run, show, start, torrent,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::sleep;
    use tsr_wire::torrent::{Torrent, info_hash};

    /// The torrent TorrServer was asked about.
    fn season() -> Vec<u8> {
        torrent(
            "Show 100% Pure",
            &[
                ("s1/Show S01E10.mkv", 100_000),
                ("s1/Show S01E1.mkv", 120_000),
                ("s1/Show S01E1.rus.mka", 20_000),
                ("s1/Show S01E2.mp4", 50_000),
                ("readme.txt", 10_000),
            ],
        )
    }

    /// A site with one torrent file. Gives its address.
    async fn site(file: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        spawn_local(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    stream.read_buf(&mut head).await.unwrap();
                }
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", file.len());
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&file).await.unwrap();
            }
        });
        format!("http://{address}")
    }

    fn field<'a>(value: &'a Value, name: &str) -> &'a str {
        match value.get(name) {
            Some(Value::String(text)) => text,
            other => panic!("{name}: {other:?}"),
        }
    }

    /// Numbers that say how the stand does, not what the server is.
    const VARIES: [&str; 25] = [
        "timestamp",
        "stat",
        "stat_string",
        "loaded_size",
        "preloaded_bytes",
        "preload_size",
        "download_speed",
        "upload_speed",
        "total_peers",
        "pending_peers",
        "active_peers",
        "connected_seeders",
        "half_open_peers",
        "bytes_read",
        "bytes_read_data",
        "bytes_read_useful_data",
        "bytes_written",
        "bytes_written_data",
        "chunks_read",
        "chunks_read_useful",
        "pieces_dirtied_good",
        "Capacity",
        "Filled",
        "Size",
        "Priority",
    ];

    /// Whether ours says all that theirs says, in values of the same kinds, and adds no name that
    /// is not one of theirs.
    fn same(theirs: &Value, ours: &Value, at: &str) {
        match (theirs, ours) {
            (Value::Object(want), Value::Object(have)) => {
                for (name, value) in want {
                    let at = format!("{at}.{name}");
                    match ours.get(name) {
                        Some(ours) if VARIES.contains(&name.as_str()) => {
                            let kind = std::mem::discriminant::<Value>;
                            assert_eq!(kind(ours), kind(value), "{at}");
                        }
                        Some(ours) => same(value, ours, &at),
                        // Which pieces are there depends on what was read.
                        None => assert!(
                            VARIES.contains(&name.as_str()) || at.contains(".Pieces."),
                            "{at} is missing"
                        ),
                    }
                }
                for (name, _) in have {
                    let named = theirs.get(name).is_some() || VARIES.contains(&name.as_str());
                    assert!(named, "{at}.{name} is ours alone");
                }
            }
            (Value::Array(theirs), Value::Array(ours)) => {
                assert_eq!(theirs.len(), ours.len(), "{at}");
                for (theirs, ours) in theirs.iter().zip(ours) {
                    same(theirs, ours, at);
                }
            }
            _ => assert_eq!(theirs, ours, "{at}"),
        }
    }

    /// Asks what TorrServer was once asked and compares the answers with those it gave.
    async fn replay(recorded: &str, account: Option<&str>) {
        let Ok(Value::Array(exchanges)) = json::parse(recorded.as_bytes()) else {
            panic!("the record cannot be read");
        };
        let server = Server::new(Directory::new(), account);
        let file = season();
        let info = info_hash(Torrent::parse(&file).unwrap().info_bytes);
        let hash = hex(&info);
        let site = site(file.clone()).await;
        let tag = RefCell::new(String::new());
        for exchange in &exchanges {
            let Some(Value::Array(request)) = exchange.get("request") else {
                panic!("an exchange without a request");
            };
            let [
                Value::String(method),
                Value::String(target),
                Value::Array(headers),
                body,
            ] = &request[..]
            else {
                panic!("malformed request");
            };
            let fill = |text: &str| {
                text.replace("HASH", &hash)
                    .replace("SITE", &site)
                    .replace("ETAG", &tag.borrow())
                    .replace("HOST", &server.address.to_string())
            };
            let shown = format!("{method} {target} {headers:?} {body:?}");
            let wire = match body {
                Value::String(body) if body == "torrent" => {
                    let fields = [
                        ("save", "true"),
                        ("title", "My show"),
                        ("category", "tv"),
                        ("data", "{\"a\":\"<b>\"}"),
                    ];
                    form(&fields, &file)
                }
                _ => {
                    let mut wire = format!("{method} {} HTTP/1.1\r\n", fill(target));
                    wire += &format!("Host: {}\r\n", server.address);
                    let mut chunked = false;
                    for header in headers {
                        let Value::String(header) = header else {
                            panic!("malformed header");
                        };
                        chunked |= header.starts_with("Transfer");
                        wire += &format!("{}\r\n", fill(header));
                    }
                    let body = match body {
                        Value::String(body) => fill(body),
                        _ => String::new(),
                    };
                    if !chunked {
                        wire += &format!("Content-Length: {}\r\n", body.len());
                    }
                    format!("{wire}\r\n{body}").into_bytes()
                }
            };
            let (head, body) = server.ask(&wire).await;
            server.meet_peer(&info).await;
            let ours = exchange.get("ours");
            let status = ours.unwrap_or(exchange).get("status").unwrap();
            let Value::Number(status) = status else {
                panic!("malformed status");
            };
            assert!(
                head.starts_with(&format!("HTTP/1.1 {status} ")),
                "{shown}\n{head}"
            );
            let header = |name: &str| {
                head.lines().find_map(|line| {
                    let (key, value) = line.split_once(": ")?;
                    key.eq_ignore_ascii_case(name).then_some(value)
                })
            };
            if let Some(found) = header("etag") {
                tag.replace(found.to_string());
            }
            if ours.is_some() {
                continue;
            }
            let good = matches!(&**status, "200" | "206" | "204");
            let Some(Value::Object(headers)) = exchange.get("headers") else {
                panic!("an answer without headers");
            };
            for (name, value) in headers {
                let Value::String(value) = value else {
                    panic!("malformed header");
                };
                match name.as_str() {
                    "www-authenticate" => assert!(header(name).is_some(), "{shown}\n{head}"),
                    // What an error says is for people.
                    "content-type" | "content-length" if !good => {}
                    "content-type" if target == "/echo" => {}
                    "content-length" if target == "/echo" => {}
                    _ => assert_eq!(header(name), Some(value.as_str()), "{shown}\n{head}"),
                }
            }
            let text = || String::from_utf8(body.clone()).unwrap();
            match exchange.get("body").unwrap() {
                Value::String(theirs) => {
                    if let Some(sum) = theirs.strip_prefix("sha1 ") {
                        let ours = format!("{} {}", hex(&info_hash(&body)), body.len());
                        assert_eq!(sum, ours, "{shown}");
                    } else if target == "/echo" {
                        assert!(text().starts_with(theirs.as_str()), "{}", text());
                    } else if good {
                        assert_eq!(text(), fill(theirs), "{shown}");
                    }
                }
                theirs => {
                    let ours = json::parse(&body);
                    let ours = ours.unwrap_or_else(|_| panic!("{shown}\n{}", text()));
                    let mut wanted = String::new();
                    theirs.write(&mut wanted);
                    let theirs = json::parse(fill(&wanted).as_bytes()).unwrap();
                    if theirs.get("error").is_some() {
                        assert!(ours.get("error").is_some(), "{shown}\n{}", text());
                    } else if target == "/settings" {
                        let Value::Object(ours) = &ours else {
                            panic!("{}", text());
                        };
                        for (name, value) in ours {
                            let theirs = theirs.get(name).map(std::mem::discriminant);
                            let ours = std::mem::discriminant(value);
                            assert_eq!(theirs, Some(ours), "{name}");
                        }
                    } else {
                        same(&theirs, &ours, &shown);
                    }
                }
            }
        }
    }

    #[test]
    fn answers_are_those_of_torrserver() {
        run(replay(include_str!("../tests/torrserver.json"), None));
        let recorded = include_str!("../tests/torrserver-auth.json");
        run(replay(recorded, Some("me:se:cret")));
    }

    async fn command(server: &Server, path: &str, body: &str) -> Value {
        let (head, body) = server.ask(post(path, body)).await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        match body.is_empty() {
            true => Value::Null,
            false => json::parse(&body).unwrap(),
        }
    }

    fn number(value: &Value, name: &str) -> u64 {
        match value.get(name) {
            None => 0,
            Some(Value::Number(number)) => number.parse().unwrap(),
            other => panic!("{name}: {other:?}"),
        }
    }

    #[test]
    fn a_preload_goes_on_without_its_client() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let file = show();
            let (head, _) = server.ask(form(&[], &file)).await;
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            let info = info_hash(Torrent::parse(&file).unwrap().info_bytes);
            let link = format!("/stream/a?link={}&index=1", hex(&info));
            // No peer has come yet, so the client leaves before anything is there.
            let mut client = crate::stand::Client::new(server.address).await;
            let request = format!("GET {link}&preload HTTP/1.1\r\n\r\n");
            client.send(&request).await;
            sleep(Duration::from_millis(50)).await;
            drop(client);
            let stat = format!("GET {link}&stat HTTP/1.1\r\n\r\n");
            let (_, body) = server.ask(&stat).await;
            let status = json::parse(&body).unwrap();
            assert_eq!(number(&status, "stat"), 2);
            assert_eq!(number(&status, "preload_size"), LENGTH as u64 - 100_000);
            assert_eq!(number(&status, "preloaded_bytes"), 0);
            // A second preload has nothing to wait for.
            let (head, body) = server.ask(&request).await;
            assert!(
                head.starts_with("HTTP/1.1 200") && body.is_empty(),
                "{head}"
            );
            server.meet_peer(&info).await;
            loop {
                let (_, body) = server.ask(&stat).await;
                let status = json::parse(&body).unwrap();
                if number(&status, "stat") == 3 {
                    let ready = number(&status, "preloaded_bytes");
                    assert!(ready >= number(&status, "preload_size"), "{ready}");
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        });
    }

    #[test]
    fn saved_torrents_outlive_the_server() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let hash = {
                let fields = [
                    ("save", ""),
                    ("title", "Мой <show>"),
                    ("poster", "http://p/1"),
                ];
                let (_, body) = server.ask(form(&fields, &show())).await;
                field(&json::parse(&body).unwrap(), "hash").to_string()
            };
            let (_, other) = server.ask(form(&[], &season())).await;
            let other = json::parse(&other).unwrap();
            let directory = &server.directory.0;
            let file = directory.join(&hash).with_extension("torrent");
            let bytes = std::fs::read(&file).unwrap();
            let saved = Torrent::parse(&bytes).unwrap();
            assert_eq!(saved.trackers, [["http://127.0.0.1:1/announce?key"]]);
            // What does not belong there does no harm.
            for (name, bytes) in [
                ("a.torrent", &b"junk"[..]),
                ("b.torrent", &bytes[..]),
                ("c.torrent.tmp", &bytes[..100]),
                (&format!("{}.torrent", "0".repeat(40)), &bytes[..200]),
            ] {
                std::fs::write(directory.join(name), bytes).unwrap();
            }

            let again = Server::new(Directory(directory.clone()), None);
            let list = r#"{"action":"list"}"#;
            let shown = command(&again, "/torrents", list).await;
            let Value::Array(shown) = &shown else {
                panic!("{shown:?}");
            };
            assert_eq!(shown.len(), 1, "{shown:?}");
            assert_eq!(field(&shown[0], "hash"), hash);
            assert_eq!(field(&shown[0], "title"), "Мой <show>");
            assert_eq!(field(&shown[0], "poster"), "http://p/1");
            assert!(field(&shown[0], "data").starts_with(r#"{"TorrServer":{"Files":[{"id":1,"#));
            assert_eq!(number(&shown[0], "stat"), 5);
            assert_eq!(number(&shown[0], "torrent_size"), LENGTH as u64);
            assert!(
                again.engine.list().is_empty(),
                "nobody has asked for it yet"
            );

            let set = format!(r#"{{"action":"set","hash":"{hash}","category":"tv"}}"#);
            command(&again, "/torrents", &set).await;
            assert!(again.engine.list().is_empty());
            let get = format!(r#"{{"action":"get","hash":"{hash}"}}"#);
            let status = command(&again, "/torrents", &get).await;
            assert_eq!(field(&status, "title"), "Show");
            assert_eq!(field(&status, "category"), "tv");
            assert!(
                matches!(status.get("file_stats"), Some(Value::Array(files)) if files.len() == 2)
            );
            // Our own page asks for less.
            for (path, action, brief) in [
                ("/torrents", "get", false),
                ("/torrents", "get", true),
                ("/torrents", "list", false),
                ("/torrents", "list", true),
                ("/cache", "get", false),
                ("/cache", "get", true),
            ] {
                let body = format!(r#"{{"action":"{action}","hash":"{hash}","brief":{brief}}}"#);
                let told = match command(&again, path, &body).await {
                    Value::Array(list) => list[0].clone(),
                    told => told,
                };
                for name in ["data", "file_stats", "Torrent"] {
                    let expected = !brief && (path == "/cache") == (name == "Torrent");
                    assert_eq!(told.get(name).is_some(), expected, "{path} {brief} {name}");
                }
            }
            let get = format!(r#"{{"action":"get","hash":"{}"}}"#, field(&other, "hash"));
            let (head, _) = again.ask(post("/torrents", &get)).await;
            assert!(head.starts_with("HTTP/1.1 404"), "{head}");

            let info = parse_hash(&hash).unwrap();
            again.meet_peer(&info).await;
            let play = format!("GET /play/{hash}/2 HTTP/1.1\r\nRange: bytes=0-7\r\n\r\n");
            let (_, body) = again.ask(play).await;
            assert_eq!(body, [0, 0, 0, 0, 0, 0, 0, 1]);

            let remove = format!(r#"{{"action":"rem","hash":"{hash}"}}"#);
            command(&again, "/torrents", &remove).await;
            assert!(!file.exists());
            assert_eq!(
                command(&again, "/torrents", list).await,
                Value::Array(Vec::new())
            );
        });
    }

    #[test]
    fn a_magnet_link_is_saved_once_its_files_are_known() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let info = info_hash(Torrent::parse(&show()).unwrap().info_bytes);
            let hash = hex(&info);
            let tracker = "http://127.0.0.1:1/a";
            let add = format!(
                r#"{{"action":"add","save_to_db":true,
                    "link":"magnet:?xt=urn:btih:{hash}&dn=My_show&tr={tracker}"}}"#
            );
            let status = command(&server, "/torrents", &add).await;
            assert_eq!(number(&status, "stat"), 1);
            assert_eq!(field(&status, "title"), "My show");
            assert_eq!(status.get("file_stats"), None);
            // The player comes before the peers do.
            let mut client = crate::stand::Client::new(server.address).await;
            let play = format!(
                "GET /stream?link={hash}&index=2&play HTTP/1.1\r\nRange: bytes=0-7\r\n\r\n"
            );
            client.send(play).await;
            sleep(Duration::from_millis(50)).await;
            let file = server.directory.0.join(&hash).with_extension("torrent");
            let saved = || Torrent::parse(&std::fs::read(&file).unwrap()).is_ok();
            assert!(!saved(), "nobody has given the files");
            server.meet_peer(&info).await;
            let head = client.head().await;
            assert!(head.starts_with("HTTP/1.1 206"), "{head}");
            assert_eq!(client.body(8).await, [0, 0, 0, 0, 0, 0, 0, 1]);
            while !saved() {
                sleep(Duration::from_millis(10)).await;
            }
            let saved = std::fs::read(&file).unwrap();
            let saved = Torrent::parse(&saved).unwrap();
            assert_eq!(
                (saved.info_hash, saved.trackers),
                (info, vec![vec![tracker.to_string()]])
            );
        });
    }

    #[test]
    fn the_length_of_a_link_is_told_to_our_page_too() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let add = async |hash: &str| {
                let add = format!(r#"{{"action":"add","save_to_db":true,"link":"{hash}"}}"#);
                command(&server, "/torrents", &add).await;
            };
            // Nobody has these, and no more are looked for at a time.
            for at in 0..4 {
                add(&format!("{at:040x}")).await;
            }
            let hash = info_hash(Torrent::parse(&show()).unwrap().info_bytes);
            add(&hex(&hash)).await;
            let get = format!(r#"{{"action":"get","brief":true,"hash":"{}"}}"#, hex(&hash));
            command(&server, "/torrents", &get).await;
            server.meet_peer(&hash).await;
            while number(&command(&server, "/torrents", &get).await, "torrent_size") == 0 {
                sleep(Duration::from_millis(10)).await;
            }
        });
    }

    #[test]
    fn a_torrent_file_tells_the_files_of_a_magnet_link() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let hash = hex(&info_hash(Torrent::parse(&show()).unwrap().info_bytes));
            let tracker = "http://127.0.0.1:1/a";
            let add = format!(
                r#"{{"action":"add","save_to_db":true,
                    "link":"magnet:?xt=urn:btih:{hash}&tr={tracker}"}}"#
            );
            let status = command(&server, "/torrents", &add).await;
            assert_eq!(status.get("file_stats"), None);
            let own = Torrent::parse(&show()).unwrap().trackers;
            let (head, body) = server.ask(form(&[("save", "")], &show())).await;
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            assert!(json::parse(&body).unwrap().get("file_stats").is_some());
            let file = server.directory.0.join(&hash).with_extension("torrent");
            let saved = std::fs::read(&file).unwrap();
            let saved = Torrent::parse(&saved).unwrap();
            assert_eq!(hex(&saved.info_hash), hash);
            assert!(saved.trackers.contains(&vec![tracker.to_string()]));
            assert!(own.iter().all(|tier| saved.trackers.contains(tier)));
        });
    }

    #[test]
    fn what_was_watched_is_remembered() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let (_, body) = server.ask(form(&[("save", "")], &show())).await;
            let hash = field(&json::parse(&body).unwrap(), "hash").to_string();
            server.meet_peer(&parse_hash(&hash).unwrap()).await;
            let list = format!(r#"{{"action":"list","hash":"{hash}"}}"#);
            let play = |method: &str, number: u32| {
                format!(
                    "{method} /stream?link={hash}&index={number}&play HTTP/1.1\r\n\
                     Range: bytes=0-7\r\n\r\n"
                )
            };
            server.ask(play("HEAD", 1)).await;
            let none = Value::Array(Vec::new());
            assert_eq!(command(&server, "/viewed", &list).await, none);
            for _ in 0..2 {
                server.ask(play("GET", 1)).await;
            }
            let set = |time| {
                format!(r#"{{"action":"set","hash":"{hash}","file_index":2,"timecode":{time}}}"#)
            };
            for time in ["-1", "1e9", "\"5\""] {
                let (head, _) = server.ask(post("/viewed", &set(time))).await;
                assert!(head.starts_with("HTTP/1.1 400"), "{head}");
            }
            command(&server, "/viewed", &set("754.25")).await;
            // Players read a file again and again, and know nothing of times.
            server.ask(play("GET", 2)).await;

            let again = Server::new(Directory(server.directory.0.clone()), None);
            let marks = command(&again, "/viewed", r#"{"action":"list"}"#).await;
            let wanted = [(1, "0"), (2, "754.25")].map(|(number, time)| {
                format!(r#"{{"hash":"{hash}","file_index":{number},"timecode":{time}}}"#)
            });
            let wanted = format!("[{}]", wanted.join(","));
            assert_eq!(marks, json::parse(wanted.as_bytes()).unwrap());
            for (query, links) in [("fromlast", 1), ("index=1&fromlast", 2), ("", 2)] {
                for path in [
                    format!("/playlist?hash={hash}&{query}"),
                    format!("/stream?link={hash}&m3u&{query}"),
                ] {
                    let ask = format!("GET {path} HTTP/1.1\r\n\r\n");
                    let (_, body) = again.ask(ask).await;
                    let text = String::from_utf8(body).unwrap();
                    assert_eq!(text.matches("#EXTINF").count(), links, "{path}");
                }
            }
            for index in ["-1", "1.5", "\"1\""] {
                let set = format!(r#"{{"action":"set","hash":"{hash}","file_index":{index}}}"#);
                let (head, _) = again.ask(post("/viewed", &set)).await;
                assert!(head.starts_with("HTTP/1.1 400"), "{head}");
            }

            command(&again, "/torrents", r#"{"action":"wipe"}"#).await;
            let list = r#"{"action":"list"}"#;
            for path in ["/viewed", "/torrents"] {
                assert_eq!(command(&again, path, list).await, none);
            }
            let left = std::fs::read(again.directory.0.join("viewed.json")).unwrap();
            assert_eq!(left, b"{}");
            // The other is that of the settings.
            assert_eq!(std::fs::read_dir(&again.directory.0).unwrap().count(), 2);
        });
    }

    #[test]
    fn torrents_nobody_uses_or_saved_are_forgotten() {
        run(async {
            let (server, link) = start().await;
            let hash = parse_hash(&link["link=".len()..]).unwrap();
            // The engine does so once nobody has asked for a while.
            server.engine.close(&hash);
            let list = r#"{"action":"list"}"#;
            let shown = command(&server, "/torrents", list).await;
            assert_eq!(shown, Value::Array(Vec::new()));
            // A player that was paused comes back to it all the same.
            let play =
                format!("GET /stream?{link}&index=2&play HTTP/1.1\r\nRange: bytes=4-7\r\n\r\n");
            assert_eq!(server.ask(&play).await.1, [0, 0, 0, 1]);
            server.engine.close(&hash);
            server.ask(form(&[], &season())).await;
            assert_eq!(server.engine.list().len(), 1);
            let play = format!("GET /play/{}/1 HTTP/1.1\r\n\r\n", hex(&hash));
            assert!(server.ask(&play).await.0.starts_with("HTTP/1.1 404"));
        });
    }

    #[test]
    fn few_links_are_fetched_at_a_time() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let site = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = site.local_addr().unwrap();
            for at in 0..20 {
                let mut client = crate::stand::Client::new(server.address).await;
                let link = format!("link=http://{address}/{at}&preload");
                client
                    .send(format!("GET /stream?{link} HTTP/1.1\r\n\r\n"))
                    .await;
                // The client hangs up, and the preload goes on.
                sleep(Duration::from_millis(5)).await;
            }
            let mut asked = Vec::new();
            let wait = Duration::from_millis(300);
            while let Ok(stream) = tokio::time::timeout(wait, site.accept()).await {
                asked.push(stream.unwrap());
            }
            assert_eq!(asked.len(), 4);
            asked.clear();
            assert!(site.accept().await.is_ok(), "the next has its turn");
        });
    }

    #[test]
    fn descriptions_have_a_limit() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let long = "x".repeat(300 << 10);
            let (head, body) = server.ask(form(&[("data", &long)], &show())).await;
            assert!(head.starts_with("HTTP/1.1 400"), "{head}");
            assert!(json::parse(&body).unwrap().get("error").is_some());
            let hash = "ab".repeat(20);
            let add = |data: &str| {
                let link = format!("magnet:?xt=urn:btih:{hash}");
                let body = format!(r#"{{"action":"add","link":"{link}","data":"{data}"}}"#);
                post("/torrents", &body)
            };
            let (head, _) = server.ask(add(&long)).await;
            assert!(head.starts_with("HTTP/1.1 400"), "{head}");
            assert!(server.engine.list().is_empty());
            let (head, _) = server.ask(add("short")).await;
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            let set = format!(r#"{{"action":"set","hash":"{hash}","data":"{long}"}}"#);
            let (head, _) = server.ask(post("/torrents", &set)).await;
            assert!(head.starts_with("HTTP/1.1 500"), "{head}");
            let list = command(&server, "/torrents", r#"{"action":"list"}"#).await;
            let Value::Array(list) = list else { panic!() };
            assert_eq!(field(&list[0], "data"), "short");
        });
    }

    #[test]
    fn a_link_to_a_file_is_fetched_once() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let site = site(season()).await;
            let query = format!("link={}&index=1&play", site.replace(':', "%3A"));
            let head = format!("HEAD /stream?{query} HTTP/1.1\r\n\r\n");
            let (answer, _) = server.ask(&head).await;
            assert_eq!(length(&answer), 10_000, "{answer}");
            let hash = server.engine.list()[0].hash;
            let library = |link: &str| {
                let request = format!("GET /stream?link={link}&stat HTTP/1.1\r\n\r\n");
                server.ask(request)
            };
            let twice = site.replace(':', "%253A").replace('/', "%252F");
            for link in [&site, &twice, &hex(&hash)] {
                let (_, body) = library(link).await;
                let status = json::parse(&body).unwrap();
                assert_eq!(field(&status, "hash"), hex(&hash));
            }
            for link in ["http://127.0.0.1:1/", "http://192.168.1.1/a.torrent"] {
                let (head, _) = library(link).await;
                assert!(head.starts_with("HTTP/1.1 400"), "{head}");
            }
        });
    }

    fn setting<'a>(document: &'a Value, name: &str) -> &'a Value {
        document.get("settings").unwrap().get(name).unwrap()
    }

    #[test]
    fn settings_are_changed_and_kept() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let get = "GET /api/settings HTTP/1.1\r\n\r\n";
            let (head, body) = server.ask(get).await;
            assert!(!head.contains("Access-Control"), "{head}");
            let document = json::parse(&body).unwrap();
            assert_eq!(document.get("writable"), Some(&Value::Bool(true)));
            assert_eq!(field(setting(&document, "cache"), "source"), "flag");
            assert_eq!(number(setting(&document, "preload"), "value"), 8);

            let change = r#"{"upload_limit":5,"hosts":["tv.example"],"dht":null}"#;
            let (head, body) = server.ask(put(change)).await;
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            let document = json::parse(&body).unwrap();
            assert_eq!(field(setting(&document, "upload_limit"), "source"), "file");
            assert_eq!(field(setting(&document, "dht"), "source"), "default");
            let file = server.directory.0.join("config.json");
            let saved = "{\n  \"hosts\": [\"tv.example\"],\n  \"listen\": \"127.0.0.1:0\",\n  \
                         \"upload_limit\": 5\n}\n";
            assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);

            let own = format!(r#"{{"downloads":{:?}}}"#, server.directory.0);
            for (change, key) in [
                (r#"{"connections":4}"#, "connections"),
                (r#"{"upload_limit":6,"cahce":1}"#, "cahce"),
                (r#"{"reset":["cahce"]}"#, "cahce"),
                (r#"{"listen":"0.0.0.0:1","auth":null}"#, "auth"),
                (
                    r#"{"listen_tls":"[::1]:1","cert":"/dev/zero","key":"no"}"#,
                    "cert",
                ),
                (
                    r#"{"listen":"127.0.0.1:4001","listen_tls":"0.0.0.0:4001","cert":"no","key":"no"}"#,
                    "listen_tls",
                ),
                (r#"{"auth":"@/dev/zero"}"#, "auth"),
                (r#"{"auth":"***"}"#, "auth"),
                (r#"{"s3_secret_key":"***"}"#, "s3_secret_key"),
                (r#"{"s3_secret_key":"@/dev/zero"}"#, "s3_secret_key"),
                (r#"{"listen":"192.0.2.1:4001","no_auth":true}"#, "listen"),
                (r#"{"download_limit":0}"#, "download_limit"),
                (r#"{"cache":1073741824}"#, "cache"),
                (&own, "downloads"),
            ] {
                let (head, body) = server.ask(put(change)).await;
                assert!(head.starts_with("HTTP/1.1 400 "), "{change}: {head}");
                assert_eq!(field(&json::parse(&body).unwrap(), "key"), key);
            }
            let plain = put("{}").replace("application/json", "text/plain");
            assert!(server.ask(plain).await.0.starts_with("HTTP/1.1 415"));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);

            // Clients of TorrServer send back all they were given.
            let sets = |from: &str, to: &str| {
                let sets = torrserver::settings(&server.app.config.settings());
                let mut body = String::new();
                sets.write(&mut body);
                assert!(body.contains(from), "{body}");
                let body = format!(r#"{{"action":"set","sets":{}}}"#, body.replace(from, to));
                post("/settings", &body)
            };
            let limit = sets("\"UploadRateLimit\":5", "\"UploadRateLimit\":0");
            let stranger = limit.replace("\r\n\r\n", "\r\nHost: nas\r\nOrigin: http://a\r\n\r\n");
            assert!(server.ask(stranger).await.0.starts_with("HTTP/1.1 403"));
            assert!(server.ask(limit).await.0.starts_with("HTTP/1.1 200"));
            let settings = server.app.config.settings();
            assert_eq!((settings.upload_limit, settings.cache), (None, 16 << 20));
            let sets = sets("\"DisableUTP\":false", "\"DisableUTP\":true");
            assert!(server.ask(sets).await.0.starts_with("HTTP/1.1 200"));
            assert!(!server.app.config.settings().utp);
            let sets = |now| {
                let mut body = String::new();
                torrserver::settings(&server.app.config.settings()).write(&mut body);
                let body = body.replace("\"ForceEncrypt\":false", now);
                post("/settings", &format!(r#"{{"action":"set","sets":{body}}}"#))
            };
            let encrypt = sets("\"ForceEncrypt\":true");
            let encrypt = encrypt.replace("\"ReaderReadAHead\":75", "\"ReaderReadAHead\":3 ");
            assert!(server.ask(encrypt).await.0.starts_with("HTTP/1.1 200"));
            let settings = server.app.config.settings();
            assert!(settings.encryption == tsr_engine::Mode::Always && !settings.utp);
            assert_eq!(settings.read_ahead, 5);
            assert_eq!(settings.ipv6, tsr_engine::Mode::Auto);
            let body = r#"{"action":"set","sets":{"EnableIPv6":false}}"#;
            command(&server, "/settings", body).await;
            let settings = server.app.config.settings();
            assert_eq!(settings.ipv6, tsr_engine::Mode::Never);
            let body = r#"{"action":"set","sets":{"PreloadCache":100}}"#;
            command(&server, "/settings", body).await;
            let settings = server.app.config.settings();
            assert_eq!(settings.preload, settings.cache);
            let now = torrserver::settings(&settings);
            assert_eq!(number(&now, "PreloadCache"), 100);
            // One that nobody chose goes on being half of it, whatever that is.
            command(&server, "/settings", r#"{"action":"def"}"#).await;
            let body = r#"{"action":"set","sets":{"CacheSize":67108864}}"#;
            command(&server, "/settings", body).await;
            assert_eq!(server.app.config.origin("preload"), "default");
            // The preload stays the same share of the cache, which the memory there is bounds.
            let half = put(r#"{"reset":["cache"],"preload":8}"#);
            assert!(server.ask(half).await.0.starts_with("HTTP/1.1 200"));
            let body = r#"{"action":"set","sets":{"CacheSize":67108864}}"#;
            command(&server, "/settings", body).await;
            let settings = server.app.config.settings();
            assert_eq!((settings.cache, settings.preload), (64 << 20, 32 << 20));
            let body = r#"{"action":"set","sets":{"CacheSize":1125899906842624}}"#;
            command(&server, "/settings", body).await;
            let most = memory::most_cache() >> 20 << 20;
            assert_eq!(server.app.config.settings().cache, most);
            command(&server, "/settings", r#"{"action":"def"}"#).await;
            assert!(server.app.config.settings().utp);
            let kept = std::fs::read_to_string(&file).unwrap();
            assert!(kept.contains("listen") && !kept.contains("limit"), "{kept}");
        });
    }

    #[test]
    fn our_page_asks_for_the_password_itself() {
        run(async {
            let server = Server::new(Directory::new(), Some("me:x"));
            let list = post("/torrents", r#"{"action":"list"}"#);
            let page = list.replace("\r\n\r\n", "\r\nX-Requested-With: tsr\r\n\r\n");
            for (request, status, browser) in [
                (list.as_str(), 401, true),
                (&page, 401, false),
                ("GET /api/settings HTTP/1.1\r\n\r\n", 401, false),
                ("GET /healthz HTTP/1.1\r\n\r\n", 200, false),
                ("GET /readyz HTTP/1.1\r\n\r\n", 200, false),
                ("GET / HTTP/1.1\r\n\r\n", 200, false),
            ] {
                let (head, _) = server.ask(request).await;
                assert!(head.starts_with(&format!("HTTP/1.1 {status} ")), "{head}");
                assert_eq!(
                    head.contains("WWW-Authenticate"),
                    browser,
                    "{request}{head}"
                );
            }
            let known = "\r\nAuthorization: Basic bWU6eA==\r\nOrigin: http://a\r\n\r\n";
            let stranger = post("/settings", r#"{"action":"def"}"#).replace("\r\n\r\n", known);
            assert!(server.ask(stranger).await.0.starts_with("HTTP/1.1 403"));
            server.app.stopping.set(true);
            let ready = "GET /readyz HTTP/1.1\r\n\r\n";
            assert!(server.ask(ready).await.0.starts_with("HTTP/1.1 503"));
        });
    }

    /// Waits until all of a torrent is stored and gives what is told of it.
    async fn stored(server: &Server) -> Value {
        loop {
            let (_, list) = server.ask(post("/torrents", r#"{"action":"list"}"#)).await;
            let Ok(Value::Array(list)) = json::parse(&list) else {
                panic!("not a list");
            };
            let all = Value::from(LENGTH as u64);
            if list.first().and_then(|first| first.get("stored_size")) == Some(&all) {
                return list[0].clone();
            }
            sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn our_page_is_known_behind_a_proxy() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let hash = "0".repeat(40);
            let delete = format!(r#"{{"action":"rem","hash":"{hash}","delete_files":true}}"#);
            for (header, status) in [("A: b", 403), ("X-TSR: 1", 200)] {
                let headers = format!("\r\nHost: a\r\nOrigin: http://b\r\n{header}\r\n");
                let request = post("/torrents", &delete).replacen("\r\n", &headers, 1);
                let (head, _) = server.ask(request).await;
                assert!(head.starts_with(&format!("HTTP/1.1 {status} ")), "{head}");
            }
            // Browsers let other sites send only these.
            let (head, _) = server.ask("OPTIONS /torrents HTTP/1.1\r\n\r\n").await;
            assert!(!head.to_lowercase().contains("x-tsr"), "{head}");
        });
    }

    #[test]
    fn a_torrent_is_stored_in_a_folder_and_played_from_there() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let downloads = server.directory.0.join("downloads");
            std::fs::create_dir_all(downloads.join("Show")).unwrap();
            let bad = server.ask(form(&[("storage", "s3")], &show())).await;
            assert!(bad.0.starts_with("HTTP/1.1 400"), "{}", bad.0);
            for body in [
                r#"{"action":"add","link":"magnet:","storage":"folder"}"#,
                r#"{"action":"rem","hash":"1","delete_files":true}"#,
            ] {
                let request = post("/torrents", body);
                let request = request.replacen("\r\n", "\r\nHost: a\r\nOrigin: http://b\r\n", 1);
                let bad = server.ask(request).await;
                assert!(bad.0.starts_with("HTTP/1.1 403"), "{}", bad.0);
            }
            server.ask(form(&[("storage", "folder")], &show())).await;
            let hash = info_hash(Torrent::parse(&show()).unwrap().info_bytes);
            server.meet_peer(&hash).await;
            let about = stored(&server).await;
            let folder = downloads.join(format!("Show [{}]", &hex(&hash)[..8]));
            assert_eq!(text(&about, "storage"), "folder");
            assert_eq!(text(&about, "storage_path"), folder.to_str().unwrap());
            let film = film();
            let read = |name: &str| std::fs::read(folder.join(name)).unwrap();
            assert!(read("e10.mkv") == film[..100_000] && read("e9.mp4") == film[100_000..]);

            // Another server has no peers, and the folder is enough for it.
            let library = &server.app.library;
            let is_whole = |entry: &mut crate::library::Entry| {
                entry.storage.as_ref().is_some_and(|it| it.is_whole())
            };
            while library.with(&hash, is_whole) != Some(true) {
                sleep(Duration::from_millis(10)).await;
            }
            server.engine.remove(&hash);
            let engine = library.engine.clone();
            let again = Library::open(engine, &server.directory.0, library_rules()).unwrap();
            let again = Rc::new(again);
            let play = async || {
                assert_eq!(again.wake(&hash).await, Ok(true));
                let mut reader = again.engine.open(&hash, 1, 50_000..200_000).await.unwrap();
                let mut got = Vec::new();
                while reader.left() > 0 {
                    reader.ready().await.unwrap();
                    let give = reader.give(|parts| {
                        parts.iter().for_each(|part| got.extend_from_slice(part));
                        Ok(parts.iter().map(|part| part.len()).sum())
                    });
                    give.unwrap();
                }
                assert!(got == film[150_000..]);
            };
            play().await;
            assert_eq!(again.engine.cache(&hash).unwrap().filled, 0);

            // Somebody has cut a file: the rest comes from peers, and is stored anew.
            std::fs::write(folder.join("e9.mp4"), &film[100_000..100_010]).unwrap();
            server.meet_peer(&hash).await;
            play().await;
            while read("e9.mp4") != film[100_000..] {
                sleep(Duration::from_millis(10)).await;
            }

            std::fs::write(folder.join("mine"), "").unwrap();
            again.remove(&[hash], Some(Delete::All)).await.unwrap();
            let left: Vec<_> = std::fs::read_dir(&folder).unwrap().collect();
            assert_eq!(left.len(), 1);
            assert!(!library_file(&server, &hash, "pieces").exists());
        });
    }

    #[test]
    fn files_are_deleted_only_when_that_is_asked_for() {
        run(async {
            let server = Server::new(Directory::new(), None);
            let film = server.directory.0.join("downloads/Show/e9.mp4");
            let info = info_hash(Torrent::parse(&show()).unwrap().info_bytes);
            let hash = hex(&info);
            for (command, stays) in [
                (r#"{"action":"rem","hash":"HASH"}"#, true),
                (
                    r#"{"action":"rem","hash":"HASH","delete_files":false}"#,
                    true,
                ),
                (
                    r#"{"action":"rem","hash":"HASH","delete_files":true}"#,
                    false,
                ),
                (r#"{"action":"wipe"}"#, true),
            ] {
                server.ask(form(&[("storage", "folder")], &show())).await;
                server.meet_peer(&info).await;
                stored(&server).await;
                assert!(film.exists());
                self::command(&server, "/torrents", &command.replace("HASH", &hash)).await;
                assert!(!server.app.library.knows(&info), "{command}");
                assert_eq!(film.exists(), stays, "{command}");
                let _ = std::fs::remove_dir_all(film.parent().unwrap());
            }
        });
    }

    fn library_rules() -> tsr_engine::Rules {
        tsr_engine::Rules {
            private: false,
            loopback: true,
            v4_only: false,
        }
    }

    fn library_file(server: &Server, hash: &InfoHash, extension: &str) -> std::path::PathBuf {
        server.directory.0.join(hex(hash)).with_extension(extension)
    }
}

//! What the server can be asked, by the paths of TorrServer.

use std::io;

use tokio::sync::Semaphore;
use tsr_engine::{Engine, InfoHash, OpenError, Source, Status};
use tsr_wire::head::Request;
use tsr_wire::json::Value;
use tsr_wire::range::{self, Answer};
use tsr_wire::{multipart, torrent};

use crate::files;
use crate::server::{Connection, Head};

/// A form with a torrent file of the largest size, and the rest of the form.
const MAX_FORM: u64 = torrent::MAX_SIZE as u64 + (1 << 20);

pub struct App {
    engine: Engine,
    /// Forms are read into memory, so not many at a time.
    uploads: Semaphore,
}

impl App {
    pub fn new(engine: Engine) -> App {
        App {
            engine,
            uploads: Semaphore::new(2),
        }
    }
}

/// Answers one request.
pub async fn answer(app: &App, to: &mut Connection, request: &Request) -> io::Result<()> {
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((&request.target, ""));
    let (allowed, wanted) = match path {
        "/torrent/upload" => ("POST", request.method == "POST"),
        _ if path == "/stream" || path.starts_with("/stream/") => (
            "GET, HEAD",
            matches!(request.method.as_str(), "GET" | "HEAD"),
        ),
        _ => return to.text(404, "not found").await,
    };
    if !wanted {
        let head = Head::new(405).header("Allow", allowed);
        return to.respond(head, b"").await;
    }
    match path {
        "/torrent/upload" => upload(app, to, request).await,
        _ => stream(app, to, request, query).await,
    }
}

async fn json(to: &mut Connection, status: u16, value: &Value) -> io::Result<()> {
    let mut body = String::new();
    value.write(&mut body);
    let head = Head::new(status).header("Content-Type", "application/json; charset=utf-8");
    to.respond(head, body.as_bytes()).await
}

async fn error(to: &mut Connection, status: u16, text: &str) -> io::Result<()> {
    let members = vec![("error".to_string(), text.into())];
    json(to, status, &Value::Object(members)).await
}

/// Adds the torrent files of a form.
async fn upload(app: &App, to: &mut Connection, request: &Request) -> io::Result<()> {
    let _turn = app.uploads.acquire().await;
    let Some(body) = to.body(request, MAX_FORM).await? else {
        return Ok(());
    };
    let kind = request.header("content-type").unwrap_or_default();
    let parts = match multipart::parse(kind, &body) {
        Ok(parts) => parts,
        Err(text) => return error(to, 400, text).await,
    };
    let mut added = Vec::new();
    let mut failed = "a form without a file".to_string();
    for part in parts.iter().filter(|part| part.file) {
        match app.engine.add(Source::File(part.data)) {
            Ok(hash) => added.extend(app.engine.status(&hash).as_ref().and_then(describe)),
            Err(text) => failed = text,
        }
    }
    match added.len() {
        0 => error(to, 400, &failed).await,
        1 => json(to, 200, &added[0]).await,
        _ => json(to, 200, &Value::Array(added)).await,
    }
}

/// A torrent as clients of TorrServer know it.
fn describe(status: &Status) -> Option<Value> {
    let info = status.info.as_ref()?;
    let files = files::order(info)
        .into_iter()
        .zip(1u64..)
        .map(|(file, id)| {
            let file = &info.files[file];
            let path = match info.files.len() {
                1 => file.path.clone(),
                _ => format!("{}/{}", info.name, file.path),
            };
            Value::Object(vec![
                ("id".to_string(), id.into()),
                ("path".to_string(), Value::String(path)),
                ("length".to_string(), file.length.into()),
            ])
        });
    Some(Value::Object(vec![
        ("title".to_string(), info.name.as_str().into()),
        ("name".to_string(), info.name.as_str().into()),
        ("hash".to_string(), Value::String(hex(&status.hash))),
        ("torrent_size".to_string(), info.length.into()),
        ("file_stats".to_string(), Value::Array(files.collect())),
    ]))
}

fn hex(hash: &InfoHash) -> String {
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<InfoHash> {
    let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
        return None;
    };
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let mut hash = [0; 20];
    if pairs.len() != hash.len() {
        return None;
    }
    for (byte, &[high, low]) in hash.iter_mut().zip(pairs) {
        *byte = (digit(high)? << 4 | digit(low)?) as u8;
    }
    Some(hash)
}

/// The value of a parameter of a query; it may be there without one.
fn parameter<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == name).then_some(value)
    })
}

/// Gives a file, or a part of it, as it comes from the peers.
async fn stream(app: &App, to: &mut Connection, request: &Request, query: &str) -> io::Result<()> {
    let Some(hash) = parameter(query, "link").and_then(unhex) else {
        return error(to, 400, "link is empty or wrong").await;
    };
    let Some(status) = app.engine.status(&hash) else {
        return error(to, 404, "torrent not found").await;
    };
    let Some(info) = &status.info else {
        return error(to, 404, "torrent not found").await;
    };
    let order = files::order(info);
    // TorrServer needs no number for the only file.
    let number = match order.len() {
        1 => Some(1),
        _ => parameter(query, "index").and_then(|number| number.parse::<usize>().ok()),
    };
    let Some(number) = number else {
        return error(to, 400, "\"index\" is empty or wrong").await;
    };
    let Some(&at) = number.checked_sub(1).and_then(|at| order.get(at)) else {
        return error(to, 404, "file not found").await;
    };
    if parameter(query, "play").is_none() {
        return to.respond(Head::new(200), b"").await;
    }
    let file = &info.files[at];
    let tag = format!("\"{}-{number}\"", hex(&hash));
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
    match app.engine.open(&hash, at, part).await {
        Ok(reader) => to.stream(head, reader).await,
        Err(OpenError::NotFound) => error(to, 404, "torrent not found").await,
        Err(OpenError::Busy) => {
            let head = Head::new(503).header("Retry-After", "5");
            to.respond(head, OpenError::Busy.to_string().as_bytes())
                .await
        }
    }
}

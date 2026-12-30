//! Storing in S3 and reading from it, with an S3 that is all in memory.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::future::poll_fn;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{LocalSet, spawn_local, yield_now};
use tokio::time::{Instant, sleep};
use tsr_wire::link::decode;
use tsr_wire::torrent::{File, Info};
use tsr_wire::xml;

use super::{ANSWER, Account, Bucket, Delete, GIVE_UP, Keys, Layout, Place, Record, Storage};
use crate::{Config, Engine, Limits, Source};

const MIB: u64 = 1 << 20;

#[derive(Default)]
struct Stand {
    objects: RefCell<BTreeMap<String, Vec<u8>>>,
    uploads: RefCell<BTreeMap<String, BTreeMap<u32, Vec<u8>>>>,
    asked: RefCell<Vec<String>>,
    /// The next object asked for ends here.
    cut: Cell<Option<usize>>,
    /// What begins so gets no answer.
    silent: Cell<Option<&'static str>>,
    /// Hangs up on whoever comes.
    fails: Cell<bool>,
}

impl Stand {
    async fn listen() -> (Rc<Stand>, Place) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let place = Place::S3(Bucket {
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
            region: "us-east-1".to_string(),
            name: "films".to_string(),
            prefix: String::new(),
        });
        let stand = Rc::<Stand>::default();
        let server = Rc::clone(&stand);
        spawn_local(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                spawn_local(Rc::clone(&server).answer(stream));
            }
        });
        (stand, place)
    }

    async fn answer(self: Rc<Self>, stream: TcpStream) {
        if self.fails.get() {
            return;
        }
        let mut stream = BufReader::new(stream);
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            match line.trim_end() {
                "" => break,
                line => lines.push(line.to_string()),
            }
        }
        self.asked.borrow_mut().push(lines[0].clone());
        let silent = self.silent.get();
        if silent.is_some_and(|silent| lines[0].starts_with(silent)) {
            return std::future::pending().await;
        }
        let header = |name: &str| lines.iter().find_map(|line| line.strip_prefix(name));
        let length = header("Content-Length: ").map_or(0, |length| length.parse().unwrap());
        let mut body = vec![0; length];
        let key = header("Authorization: ").unwrap();
        let is_right = key.contains("Credential=right/");
        // Others are cut short, but on Windows the answer would be lost then. Who has no more to
        // send has given up.
        if (is_right || cfg!(windows)) && stream.read_exact(&mut body).await.is_err() {
            return;
        }
        let (head, body) = match is_right {
            true => self.serve(&lines[0], header("Range: "), body),
            false => error(403, "InvalidAccessKeyId"),
        };
        let length = match lines[0].starts_with("HEAD ") {
            true => 0,
            false => self.cut.take().unwrap_or(body.len()).min(body.len()),
        };
        let head = format!(
            "HTTP/1.1 {head}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(&body[..length]).await;
    }

    fn serve(&self, line: &str, range: Option<&str>, body: Vec<u8>) -> (String, Vec<u8>) {
        let mut line = line.split(' ');
        let (method, target) = (line.next().unwrap(), line.next().unwrap());
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let name = decode(path.strip_prefix("/films").unwrap());
        let name = name.trim_start_matches('/');
        let asked = |name: &str| {
            let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
            pairs.find_map(|(key, value)| (key == name).then(|| decode(value)))
        };
        let ok = |text: String| ("200 OK\r\n".to_string(), text.into_bytes());
        let mut objects = self.objects.borrow_mut();
        let mut uploads = self.uploads.borrow_mut();
        if let Some(id) = asked("uploadId") {
            let Some(parts) = uploads.get_mut(&*id) else {
                return error(404, "NoSuchUpload");
            };
            match method {
                "PUT" => {
                    let number = asked("partNumber").unwrap().parse().unwrap();
                    parts.insert(number, body);
                }
                "POST" => {
                    let parts = uploads.remove(&*id).unwrap();
                    objects.insert(name.to_string(), parts.into_values().flatten().collect());
                }
                "DELETE" => drop(uploads.remove(&*id)),
                _ => {
                    let part = |(number, bytes): (&u32, &Vec<u8>)| {
                        let size = bytes.len();
                        format!(
                            "<Part><PartNumber>{number}</PartNumber><Size>{size}</Size>\
                             <ETag>\"a\"</ETag></Part>"
                        )
                    };
                    return ok(parts.iter().map(part).collect());
                }
            }
            return ok(String::new());
        }
        match (method, asked("prefix")) {
            ("GET", Some(prefix)) => {
                let first = objects.keys().find(|key| key.starts_with(&*prefix));
                let first = first.map(|key| xml::escape(key));
                return ok(first.map_or(String::new(), |key| {
                    format!("<Contents><Key>{key}</Key></Contents>")
                }));
            }
            ("POST", _) => {
                let id = format!("id{}", self.asked.borrow().len());
                uploads.insert(id.clone(), BTreeMap::new());
                return ok(format!("<UploadId>{id}</UploadId>"));
            }
            ("PUT", _) => drop(objects.insert(name.to_string(), body)),
            ("DELETE", _) => drop(objects.remove(name)),
            _ => {
                let Some(object) = objects.get(name) else {
                    return error(404, "NoSuchKey");
                };
                if method == "HEAD" {
                    return ("200 OK\r\n".to_string(), object.clone());
                }
                let whole = object.len();
                let from = range.map_or(0, |range| {
                    let range = range.strip_prefix("bytes=").unwrap();
                    range.split_once('-').unwrap().0.parse().unwrap()
                });
                let last = whole - 1;
                let head = format!(
                    "206 Partial Content\r\nContent-Range: bytes {from}-{last}/{whole}\r\n"
                );
                return (head, object[from..].to_vec());
            }
        }
        ok(String::new())
    }
}

fn error(status: u16, code: &str) -> (String, Vec<u8>) {
    let text = format!("<Error><Code>{code}</Code><Message>No.</Message></Error>");
    (format!("{status} Error\r\n"), text.into_bytes())
}

fn keys(access: &str) -> Keys {
    Keys {
        access: access.to_string(),
        secret: String::new(),
    }
}

fn open(place: &Place, notes: &Path) -> (Rc<Account>, Rc<Storage>) {
    let account = Rc::<Account>::default();
    account.set_keys(keys("right"));
    let storage = Storage::open(place.clone(), notes.to_path_buf(), Rc::clone(&account));
    (account, Rc::new(storage.unwrap()))
}

fn notes(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("tsr-{name}-{}", std::process::id()));
    let _ = fs::remove_file(&path);
    path
}

fn torrent(piece_length: u32, files: &[(&str, u64)]) -> (Rc<Info>, Vec<u8>) {
    let mut length = 0;
    let files = files.iter().map(|&(path, size)| {
        let offset = length;
        length += size;
        File {
            path: path.to_string(),
            offset,
            length: size,
        }
    });
    let files: Vec<_> = files.collect();
    let info = Info {
        name: "Кино + 100%".to_string(),
        length,
        piece_length,
        pieces: vec![[0; 20]; length.div_ceil(piece_length.into()) as usize].into(),
        files,
        private: false,
    };
    (
        Rc::new(info),
        (0..length).map(|at| (at % 251) as u8).collect(),
    )
}

async fn read(
    storage: &Rc<Storage>,
    layout: &Rc<Layout>,
    bytes: Range<u64>,
) -> std::io::Result<Vec<u8>> {
    let mut reading = storage.read(Rc::clone(layout), bytes);
    let mut all = Vec::new();
    while let Some(read) = poll_fn(|cx| reading.poll(cx)).await {
        all.extend(read?);
    }
    Ok(all)
}

#[tokio::test(flavor = "current_thread")]
async fn a_torrent_is_stored_in_s3_goes_on_after_a_crash_and_is_read() {
    let test = async {
        let (stand, place) = Stand::listen().await;
        let files = [("b.srt", 5), ("Серия 1 & 2.mkv", 11 * MIB), ("empty", 0)];
        let (info, film) = torrent(1 << 20, &files);
        let source =
            |bytes: Range<u64>| Some(film[bytes.start as usize..bytes.end as usize].to_vec());
        let notes = notes("s3");
        {
            let (account, storage) = open(&place, &notes);
            account.set_keys(keys("wrong"));
            let refused = storage.prepare(&info, &[0; 20]).await.err().unwrap();
            assert_eq!(refused.to_string(), "S3: InvalidAccessKeyId: No.");
            account.set_keys(keys("right"));
            let (layout, saved, _) = storage.prepare(&info, &[0; 20]).await.unwrap();
            assert_eq!(saved, [false; 4]);
            for unit in 0..2 {
                assert!(storage.write(&layout, unit, source).await.unwrap());
            }
            account.set_keys(keys("wrong"));
            for unit in [0, 2] {
                let refused = storage.write(&layout, unit, source).await.unwrap_err();
                assert_eq!(refused.to_string(), "S3: InvalidAccessKeyId: No.");
            }
            account.set_keys(keys("right"));
            let half = |bytes: Range<u64>| source(bytes.clone()).filter(|_| bytes.end < 8 * MIB);
            assert!(!storage.write(&layout, 2, half).await.unwrap());
        }
        assert_eq!(stand.objects.borrow().len(), 1);
        let before = fs::read(&notes).unwrap();
        for parts in stand.uploads.borrow_mut().values_mut() {
            parts.insert(2, b"cut short".to_vec());
        }

        let (_, storage) = open(&place, &notes);
        let (layout, saved, readable) = storage.prepare(&info, &[0; 20]).await.unwrap();
        assert_eq!(saved, [true, true, false, false]);
        assert_eq!(readable, [false; 12]);
        for unit in 2..4 {
            assert!(storage.write(&layout, unit, source).await.unwrap());
        }
        storage.finish(&layout).await.unwrap();
        assert!(storage.is_whole() && stand.uploads.borrow().is_empty());
        assert!(storage.record.borrow().uploads.is_empty());
        let film_name = "Кино + 100%/Серия 1 & 2.mkv";
        let names = ["Кино + 100%/b.srt", "Кино + 100%/empty", film_name];
        assert!(stand.objects.borrow().keys().eq(&names));

        let all = read(&storage, &layout, 0..info.length).await.unwrap();
        assert!(all == film);
        stand.cut.set(Some(300_000));
        let part = read(&storage, &layout, 7 * MIB..9 * MIB).await.unwrap();
        assert!(part == film[7 << 20..9 << 20] && stand.cut.take().is_none());

        // Its parts are gone, and so is the file.
        drop(storage);
        let whole = stand.objects.borrow_mut().remove(film_name).unwrap();
        fs::write(&notes, &before).unwrap();
        let (_, storage) = open(&place, &notes);
        let (_, saved, _) = storage.prepare(&info, &[0; 20]).await.unwrap();
        assert_eq!(saved, [true, false, false, false]);

        // It was put together right before a crash.
        drop(storage);
        let whole = (film_name.to_string(), whole);
        stand.objects.borrow_mut().extend([whole]);
        fs::write(&notes, before).unwrap();
        let (_, storage) = open(&place, &notes);
        let (layout, saved, _) = storage.prepare(&info, &[0; 20]).await.unwrap();
        assert_eq!(saved, [true; 4]);

        for other in [Some(vec![1; 9]), None] {
            stand.objects.borrow_mut().remove(film_name);
            let other = other.map(|other| (film_name.to_string(), other));
            stand.objects.borrow_mut().extend(other);
            let lost = read(&storage, &layout, 0..9).await.unwrap_err();
            assert!(storage.is_lost(&lost), "{lost}");
        }
        storage.doubt(9);
        let (_, saved, _) = storage.prepare(&info, &[0; 20]).await.unwrap();
        assert_eq!(saved, [true, false, false, false]);
        fs::remove_file(&notes).unwrap();
    };
    LocalSet::new().run_until(test).await;
}

#[tokio::test(flavor = "current_thread")]
async fn names_taken_in_s3_are_left_alone() {
    let test = async {
        let (stand, place) = Stand::listen().await;
        let (film, show) = (&[("a & b", 5)][..], &[("a", 5), ("b", 5)][..]);
        for (files, there, wanted) in [
            (film, "a & b.srt", "s3://films/a & b"),
            (film, "a & b", "s3://films/a & b [00000000]"),
            (show, "Кино + 100%.srt", "s3://films/Кино + 100%"),
            (show, "Кино + 100%/a", "s3://films/Кино + 100% [00000000]"),
        ] {
            let (info, _) = torrent(1 << 20, files);
            let there = (there.to_string(), Vec::new());
            stand.objects.borrow_mut().extend([there]);
            let notes = notes("s3-names");
            let (_, storage) = open(&place, &notes);
            storage.prepare(&info, &[0; 20]).await.unwrap();
            assert_eq!(storage.location(), wanted);
            fs::remove_file(notes).unwrap();
        }
        let second = ("a & b [00000000]".to_string(), Vec::new());
        stand.objects.borrow_mut().extend([second]);
        let (info, _) = torrent(1 << 20, film);
        let (_, storage) = open(&place, &notes("s3-names"));
        let taken = storage.prepare(&info, &[0; 20]).await.err().unwrap();
        let expected = "s3://films/a & b [00000000] is taken: delete";
        assert!(taken.to_string().starts_with(expected), "{taken}");
    };
    LocalSet::new().run_until(test).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_name_in_s3_is_not_taken_by_an_attempt_cut_short() {
    let test = async {
        let (stand, place) = Stand::listen().await;
        let (info, _) = torrent(1 << 20, &[("a", 5)]);
        stand.silent.set(Some(""));
        let (account, storage) = open(&place, &notes("s3-cut"));
        let asked = async {
            while stand.asked.borrow().is_empty() {
                yield_now().await;
            }
        };
        tokio::select! {
            _ = storage.prepare(&info, &[0; 20]) => panic!("it was answered"),
            () = asked => {}
        }
        assert!(account.names.borrow().is_empty());
    };
    LocalSet::new().run_until(test).await;
}

#[tokio::test(flavor = "current_thread")]
async fn uploads_that_are_not_whole_go_without_the_files_that_are() {
    let test = async {
        let (stand, place) = Stand::listen().await;
        let (info, _) = torrent(1 << 20, &[("whole", 5), ("half", 5), ("none", 5)]);
        let record = Record {
            name: Some("Show".to_string()),
            part: 5 << 20,
            saved: vec![true, false, false],
            made: vec![true, false, false],
            uploads: BTreeMap::from([(1, "id".to_string())]),
            ..Record::default()
        };
        let notes = notes("s3-uploads");
        fs::write(&notes, record.encode(5, false)).unwrap();
        let (_, storage) = open(&place, &notes);
        let half = "DELETE /films/Show/half?uploadId=id HTTP/1.1";
        let whole = "DELETE /films/Show/whole HTTP/1.1";
        for (what, wanted) in [
            (Delete::Uploads, &[half][..]),
            (Delete::All, &[whole, half]),
        ] {
            let there = ("id".to_string(), BTreeMap::new());
            stand.uploads.borrow_mut().extend([there]);
            storage.delete(&info, what).await.unwrap();
            assert_eq!(stand.asked.take(), wanted, "{what:?}");
        }
        fs::remove_file(notes).unwrap();
    };
    LocalSet::new().run_until(test).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_s3_that_says_nothing_is_an_error_after_a_minute() {
    let test = async {
        let (stand, place) = Stand::listen().await;
        let (info, film) = torrent(32 << 20, &[("a", 32 * MIB)]);
        let source =
            |bytes: Range<u64>| Some(film[bytes.start as usize..bytes.end as usize].to_vec());
        let notes = notes("s3-silent");
        let (_, storage) = open(&place, &notes);
        stand.silent.set(Some("GET"));
        let start = Instant::now();
        let error = storage.prepare(&info, &[0; 20]).await.err().unwrap();
        assert!(error.to_string().ends_with(": no answer"), "{error}");
        assert_eq!(start.elapsed().as_secs(), 60);
        stand.silent.set(Some("PUT"));
        let (layout, ..) = storage.prepare(&info, &[0; 20]).await.unwrap();
        let start = Instant::now();
        let error = storage.write(&layout, 0, source).await.unwrap_err();
        assert!(error.to_string().ends_with(": no answer"), "{error}");
        assert_eq!(start.elapsed().as_secs(), 60);
        fs::remove_file(notes).unwrap();
    };
    LocalSet::new().run_until(test).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn new_settings_end_a_wait() {
    let test = async {
        let (stand, place) = Stand::listen().await;
        let engine = Engine::new(Config {
            limits: Limits::default(),
            allow_loopback: true,
            trackers: Vec::new(),
        });
        let file = b"d4:infod6:lengthi5e4:name1:a12:piece lengthi16384e6:pieces20:\
                     aaaaaaaaaaaaaaaaaaaaee";
        let hash = engine.add(Source::File(file)).unwrap();
        let notes = notes("s3-wait");
        let (account, storage) = open(&place, &notes);
        account.set_keys(keys("wrong"));
        engine.store(&hash, Rc::clone(&storage));
        sleep(Duration::from_secs(1)).await;
        assert!(storage.error().is_some());
        assert_eq!(stand.asked.take().len(), 1);
        account.set_keys(keys("right"));
        sleep(Duration::from_secs(1)).await;
        assert_eq!(stand.asked.borrow().len(), 1);
        engine.remove(&hash);
        let _ = fs::remove_file(notes);
    };
    LocalSet::new().run_until(test).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_player_outlasts_a_short_outage_and_does_not_wait_long_for_more() {
    let test = async {
        let (stand, place) = Stand::listen().await;
        let (info, film) = torrent(1 << 20, &[("a", MIB)]);
        let source =
            |bytes: Range<u64>| Some(film[bytes.start as usize..bytes.end as usize].to_vec());
        let notes = notes("s3-player");
        let (account, storage) = open(&place, &notes);
        let (layout, ..) = storage.prepare(&info, &[0; 20]).await.unwrap();
        assert!(storage.write(&layout, 0, source).await.unwrap());

        stand.fails.set(true);
        let start = Instant::now();
        let outage = async {
            sleep(Duration::from_secs(20)).await;
            stand.fails.set(false);
        };
        let (all, ()) = tokio::join!(read(&storage, &layout, 0..MIB), outage);
        assert!(all.unwrap() == film);
        assert!(start.elapsed().as_secs() < 25, "{:?}", start.elapsed());

        stand.silent.set(Some("GET"));
        let start = Instant::now();
        let error = read(&storage, &layout, 0..MIB).await.unwrap_err();
        assert!(error.to_string().ends_with(": no answer"), "{error}");
        let waited = start.elapsed();
        assert!(waited >= GIVE_UP && waited < GIVE_UP + ANSWER, "{waited:?}");

        stand.silent.set(None);
        account.set_keys(keys("wrong"));
        let start = Instant::now();
        assert!(read(&storage, &layout, 0..MIB).await.is_err());
        assert_eq!(start.elapsed().as_secs(), 0);
        fs::remove_file(notes).unwrap();
    };
    LocalSet::new().run_until(test).await;
}

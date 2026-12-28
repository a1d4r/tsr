//! The engine against peers and trackers on the loopback, some of them hostile.

mod fronts;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, LocalOptions};
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};
use tsr_engine::{Config, Engine, InfoHash, OpenError, Reader, Source};
use tsr_wire::peer::{Block, Frame, Handshake, Message, parse, piece_header};

const PIECE: usize = 64 << 10;
const LENGTH: usize = 40 * PIECE + 12_345;

/// Runs a test the way the program runs, and not forever.
fn run(test: impl Future<Output = ()>) {
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build_local(LocalOptions::default())
        .unwrap();
    let test = async { timeout(Duration::from_secs(20), test).await };
    runtime.block_on(test).expect("the test hangs");
}

fn film() -> Rc<[u8]> {
    let word = |at: u64| (at + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes();
    let mut film: Vec<u8> = (0..LENGTH as u64 / 8 + 1).flat_map(word).collect();
    film.truncate(LENGTH);
    film.into()
}

fn torrent(film: &[u8], tracker: &str) -> Vec<u8> {
    let hashes: Vec<u8> = film.chunks(PIECE).flat_map(Sha1::digest).collect();
    let mut out = format!(
        "d8:announce{}:{tracker}4:infod6:lengthi{}e4:name4:film12:piece lengthi{PIECE}e6:pieces{}:",
        tracker.len(),
        film.len(),
        hashes.len()
    )
    .into_bytes();
    out.extend(hashes);
    out.extend(b"ee");
    out
}

fn engine(cache: usize) -> Engine {
    Engine::new(Config {
        cache,
        allow_loopback: true,
    })
}

/// What a peer does out of the ordinary.
#[derive(Clone, Copy, Default)]
struct Manner {
    /// It sends blocks in two parts with a pause between them.
    halves: Option<Duration>,
    /// It chokes for a moment after every so many blocks, forgetting the requests.
    chokes_every: usize,
    /// With the fast extension it refuses every such request once.
    rejects_every: usize,
    /// It hangs up in the middle of this block.
    hangs_up_at: usize,
    /// It changes a byte in every block.
    lies: bool,
    /// Bytes per second it sends, without limit if none.
    slow: usize,
    /// The time before it answers a request.
    far: Duration,
    /// It says over and over that it does not choke, and sends nothing.
    repeats_unchoke: bool,
    /// Before that it chokes every time.
    flaps: bool,
    /// It hangs up when it was asked for nothing for this long.
    impatient: Option<Duration>,
    /// The only piece it has not.
    lacks: Option<u32>,
    /// It sends nothing for this long after so many blocks, once.
    hiccup: Option<(usize, Duration)>,
}

/// Starts a peer that has all of the film. It counts its connections.
async fn seed(film: &Rc<[u8]>, manner: Manner) -> (SocketAddr, Rc<Cell<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let film = Rc::clone(film);
    let count = Rc::new(Cell::new(0));
    let connections = Rc::clone(&count);
    spawn_local(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            connections.set(connections.get() + 1);
            let film = Rc::clone(&film);
            spawn_local(async move {
                let _ = serve(stream, &film, manner).await;
            });
        }
    });
    (address, count)
}

async fn greet(stream: &mut TcpStream) -> io::Result<()> {
    let mut hello = [0; Handshake::LEN];
    stream.read_exact(&mut hello).await?;
    let theirs = Handshake::parse(&hello).unwrap();
    let ours = Handshake::new(theirs.info_hash, [7; 20]);
    stream.write_all(&ours.encode()).await
}

async fn serve(mut stream: TcpStream, film: &[u8], manner: Manner) -> io::Result<()> {
    stream.set_nodelay(true)?;
    greet(&mut stream).await?;
    let mut out = Vec::new();
    match manner.lacks {
        None => Message::HaveAll.encode(&mut out),
        Some(lacking) => {
            let pieces = (film.len().div_ceil(PIECE) as u32).next_multiple_of(8);
            let has = |piece| piece != lacking && (piece as usize) < film.len().div_ceil(PIECE);
            let bits: Vec<u8> = (0..pieces / 8)
                .map(|at| (0..8).fold(0, |byte, bit| byte << 1 | u8::from(has(at * 8 + bit))))
                .collect();
            Message::Bitfield(&bits).encode(&mut out);
        }
    }
    Message::Unchoke.encode(&mut out);
    stream.write_all(&out).await?;
    if manner.repeats_unchoke {
        out.clear();
        if manner.flaps {
            Message::Choke.encode(&mut out);
        }
        Message::Unchoke.encode(&mut out);
        loop {
            sleep(Duration::from_millis(20)).await;
            stream.write_all(&out).await?;
            let _ = stream.try_read(&mut [0; 4096]);
        }
    }
    let (mut input, mut queue) = (Vec::new(), VecDeque::<Block>::new());
    let mut sent = 0;
    loop {
        // Requests are read as they come; one block is sent between two looks at them.
        let wait = if queue.is_empty() {
            manner.impatient.unwrap_or(Duration::from_secs(60))
        } else {
            Duration::ZERO
        };
        match timeout(wait, stream.read_buf(&mut input)).await {
            Ok(count) => {
                if count? == 0 {
                    return Ok(());
                }
            }
            Err(_) if queue.is_empty() => return Ok(()),
            Err(_) => {}
        }
        loop {
            let used = match parse(&input).unwrap() {
                Frame::Message(message, used) => {
                    match message {
                        Message::Request(block) => queue.push_back(block),
                        Message::Cancel(block) => queue.retain(|queued| *queued != block),
                        _ => {}
                    }
                    used
                }
                Frame::More(_) => break,
                Frame::Piece(_) => panic!("a block for a seed"),
            };
            input.drain(..used);
        }
        let Some(block) = queue.pop_front() else {
            continue;
        };
        sleep(manner.far).await;
        sent += 1;
        if let Some((_, pause)) = manner.hiccup.filter(|&(at, _)| at == sent) {
            sleep(pause).await;
            queue.push_front(block);
            // What was cancelled meanwhile is read before anything is sent.
            input.reserve(1 << 16);
            continue;
        }
        let nth = |every: usize| every > 0 && sent % every == 0;
        out.clear();
        if nth(manner.rejects_every) {
            Message::Reject(block).encode(&mut out);
            stream.write_all(&out).await?;
            continue;
        }
        if nth(manner.chokes_every) {
            Message::Choke.encode(&mut out);
            for block in queue.drain(..).chain([block]) {
                Message::Reject(block).encode(&mut out);
            }
            Message::Unchoke.encode(&mut out);
            stream.write_all(&out).await?;
            continue;
        }
        let start = block.index as usize * PIECE + block.begin as usize;
        let mut data = film[start..start + block.length as usize].to_vec();
        data[1000] ^= u8::from(manner.lies);
        out.extend(piece_header(&block));
        out.extend(data);
        if sent == manner.hangs_up_at {
            return stream.write_all(&out[..out.len() / 2]).await;
        }
        if let Some(pause) = manner.halves {
            let half = out.len() / 2;
            stream.write_all(&out[..half]).await?;
            sleep(pause).await;
            out.drain(..half);
        }
        if manner.slow > 0 {
            for part in out.chunks(manner.slow.div_ceil(20)) {
                stream.write_all(part).await?;
                sleep(Duration::from_millis(50)).await;
            }
            continue;
        }
        stream.write_all(&out).await?;
    }
}

/// Reads up to `size` bytes, checking every one.
async fn read(reader: &mut Reader, film: &[u8], at: usize, size: usize) -> io::Result<()> {
    let mut got = 0;
    while got < size && reader.left() > 0 {
        reader.ready().await?;
        got += reader.give(|parts| {
            let mut place = at + got;
            for part in parts {
                assert!(film[place..].starts_with(part), "wrong bytes at {place}");
                place += part.len();
            }
            Ok(place - at - got)
        })?;
    }
    Ok(())
}

async fn open(engine: &Engine, hash: &InfoHash, range: Range<usize>) -> Reader {
    let range = range.start as u64..range.end as u64;
    engine.open(hash, 0, range).await.unwrap()
}

#[test]
fn a_file_comes_whole_from_odd_peers() {
    run(async {
        let film = film();
        for manner in [
            Manner::default(),
            Manner {
                chokes_every: 7,
                rejects_every: 5,
                ..Manner::default()
            },
            Manner {
                hangs_up_at: 30,
                ..Manner::default()
            },
        ] {
            let engine = engine(4 * PIECE);
            let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
            let (peer, _) = seed(&film, manner).await;
            engine.add_peers(&hash, [peer]);
            let mut reader = open(&engine, &hash, 0..LENGTH).await;
            read(&mut reader, &film, 0, LENGTH).await.unwrap();
            assert_eq!(reader.left(), 0);
            let status = engine.status(&hash).unwrap();
            assert!(status.downloaded >= LENGTH as u64);
            assert_eq!((status.peers.connected, status.peers.seeds), (1, 1));
            let cache = engine.cache(&hash).unwrap();
            assert!(cache.filled <= cache.capacity, "{cache:?}");
        }
    });
}

#[test]
fn half_a_block_does_not_get_into_a_piece_started_over() {
    run(async {
        let film = film();
        let engine = engine(2 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let halves = Some(Duration::from_millis(30));
        for _ in 0..4 {
            let manner = Manner {
                halves,
                ..Manner::default()
            };
            engine.add_peers(&hash, [seed(&film, manner).await.0]);
        }
        for i in 0..12 {
            let (here, there) = (i * 3 * PIECE + 100, (39 - i) * PIECE);
            for (at, time) in [(here, 15), (there, 5)] {
                let reader = open(&engine, &hash, at..LENGTH).await;
                sleep(Duration::from_millis(time)).await;
                drop(reader);
            }
            let mut reader = open(&engine, &hash, here..LENGTH).await;
            read(&mut reader, &film, here, PIECE).await.unwrap();
        }
    });
}

#[test]
fn a_liar_is_left_and_its_reader_told() {
    run(async {
        let film = film();
        let engine = engine(8 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let liar = Manner {
            lies: true,
            ..Manner::default()
        };
        let (peer, connections) = seed(&film, liar).await;
        engine.add_peers(&hash, [peer]);
        let mut reader = open(&engine, &hash, 0..LENGTH).await;
        // The start is given before it can be checked, to nobody who would compare it here.
        let error = loop {
            match reader.ready().await {
                Ok(()) => reader.give(|parts| Ok(parts.iter().map(|part| part.len()).sum())),
                Err(error) => break error,
            }
            .unwrap();
        };
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        assert!(
            reader.left() >= (LENGTH - PIECE) as u64,
            "a wrong piece was given whole"
        );
        engine.add_peers(&hash, [seed(&film, Manner::default()).await.0]);
        let mut reader = open(&engine, &hash, 0..LENGTH).await;
        read(&mut reader, &film, 0, LENGTH).await.unwrap();
        sleep(Duration::from_millis(1500)).await;
        assert_eq!(connections.get(), 1, "the liar is asked again");
    });
}

/// Whatever a peer says, the others go on.
#[test]
fn hostile_messages_end_only_their_connection() {
    run(async {
        let film = film();
        let engine = engine(8 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let block = |index, begin, length| {
            piece_header(&Block {
                index,
                begin,
                length,
            })
            .to_vec()
        };
        let message = |message: Message<'_>| {
            let mut out = Vec::new();
            message.encode(&mut out);
            out
        };
        let hostile = [
            b"\xff\xff\xff\xff\x05".to_vec(),
            message(Message::Bitfield(&[0xff; 6])),
            message(Message::Bitfield(&[0xff; 5])),
            message(Message::Have(41)),
            message(Message::Have(u32::MAX)),
            [message(Message::HaveAll), message(Message::HaveNone)].concat(),
            block(41, 0, 16384),
            block(0, u32::MAX - 5, 16384),
            block(40, 0, 16384),
            message(Message::Extended {
                id: 0,
                payload: b"d1:m",
            }),
            [block(0, 0, 16384), vec![0; 16384]].concat().repeat(300),
        ];
        let still = Rc::new(RefCell::new(vec![true; hostile.len()]));
        for (at, bytes) in hostile.into_iter().enumerate() {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            engine.add_peers(&hash, [listener.local_addr().unwrap()]);
            let still = Rc::clone(&still);
            spawn_local(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                greet(&mut stream).await.unwrap();
                let _ = stream.write_all(&bytes).await;
                while stream
                    .read(&mut [0; 1024])
                    .await
                    .is_ok_and(|count| count > 0)
                {}
                still.borrow_mut()[at] = false;
            });
        }
        while still.borrow().contains(&true) {
            sleep(Duration::from_millis(10)).await;
        }
        engine.add_peers(&hash, [seed(&film, Manner::default()).await.0]);
        let mut reader = open(&engine, &hash, 0..LENGTH).await;
        read(&mut reader, &film, 0, LENGTH).await.unwrap();
    });
}

#[test]
fn trackers_are_asked_through_redirects() {
    run(async {
        let film = film();
        let (peer, _) = seed(&film, Manner::default()).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tracker = format!("http://{}/a?key=1", listener.local_addr().unwrap());
        let asked = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&asked);
        spawn_local(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    stream.read_buf(&mut request).await.unwrap();
                }
                let line = String::from_utf8(request).unwrap();
                let line = line.lines().next().unwrap().to_string();
                let mut answer = b"HTTP/1.1 302 Found\r\nLocation: /b?c\r\n\r\n".to_vec();
                if line.starts_with("GET /b?c ") {
                    answer = b"HTTP/1.0 200 OK\r\n\r\nd8:intervali1800e5:peers6:".to_vec();
                    let SocketAddr::V4(peer) = peer else {
                        panic!("{peer}");
                    };
                    answer.extend(peer.ip().octets());
                    answer.extend(peer.port().to_be_bytes());
                    answer.push(b'e');
                }
                log.borrow_mut().push(line);
                stream.write_all(&answer).await.unwrap();
            }
        });
        let engine = engine(8 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, &tracker))).unwrap();
        let mut reader = open(&engine, &hash, 1000..LENGTH).await;
        read(&mut reader, &film, 1000, LENGTH).await.unwrap();
        assert!(asked.borrow()[0].starts_with("GET /a?key=1&info_hash="));
        assert!(asked.borrow()[0].contains("&event=started"));
        engine.close(&hash);
        assert!(!engine.list()[0].open);
        assert_eq!(engine.cache(&hash).unwrap().filled, 0);
        assert!(reader.left() == 0 || reader.ready().await.is_err());
        while !asked
            .borrow()
            .iter()
            .any(|line| line.contains("&event=stopped"))
        {
            sleep(Duration::from_millis(10)).await;
        }
    });
}

#[test]
fn what_cannot_be_read_is_refused() {
    run(async {
        let film = film();
        let small = engine(PIECE - 1);
        let error = small.add(Source::File(&torrent(&film, ""))).unwrap_err();
        assert!(error.contains("--cache"), "{error}");
        let engine = engine(PIECE);
        assert!(engine.add(Source::File(b"d4:infodee")).is_err());
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let end = LENGTH as u64;
        for (hash, file, range) in [
            (&[0; 20], 0, 0..1),
            (&hash, 1, 0..1),
            (&hash, 0, 0..end + 1),
        ] {
            let refused = engine.open(hash, file, range).await.err();
            assert_eq!(refused, Some(OpenError::NotFound));
        }
        let empty = engine.open(&hash, 0, end..end).await.unwrap();
        assert_eq!(empty.left(), 0);
        // One piece fits, and the first reader has it for as long as it goes on waiting for data.
        let mut first = open(&engine, &hash, 0..LENGTH).await;
        let waits = async { first.ready().await };
        let second = engine.open(&hash, 0, end / 2..end);
        tokio::select! {
            ready = waits => panic!("{ready:?}"),
            second = second => assert_eq!(second.err(), Some(OpenError::Busy)),
        }
        // The torrent may go away while a reader waits for room.
        let (second, ()) = tokio::join!(engine.open(&hash, 0, end / 2..end), async {
            sleep(Duration::from_millis(50)).await;
            engine.close(&hash);
        });
        assert_eq!(second.err(), Some(OpenError::NotFound));
        assert!(first.ready().await.is_err());
        assert!(engine.remove(&hash) && !engine.remove(&hash));
        assert!(engine.list().is_empty());
    });
}

async fn swarm(film: &Rc<[u8]>, engine: &Engine, hash: &InfoHash, peers: &[Manner]) {
    for &manner in peers {
        engine.add_peers(hash, [seed(film, manner).await.0]);
    }
    sleep(Duration::from_millis(300)).await;
}

#[test]
fn many_slow_peers_are_worth_something() {
    run(async {
        let film = film();
        let engine = engine(8 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let slow = Manner {
            slow: 6000,
            ..Manner::default()
        };
        swarm(&film, &engine, &hash, &[slow; 30]).await;
        // Together they give 180 KB/s: this is two seconds of it.
        let mut reader = open(&engine, &hash, 0..LENGTH).await;
        read(&mut reader, &film, 0, 5 * PIECE).await.unwrap();
    });
}

#[test]
fn a_peer_that_repeats_unchoke_does_not_get_every_request() {
    run(async {
        let film = film();
        let engine = engine(8 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let far = Duration::from_millis(10);
        let good = Manner {
            far,
            ..Manner::default()
        };
        let idle = Manner {
            repeats_unchoke: true,
            ..Manner::default()
        };
        let flaps = Manner {
            flaps: true,
            ..idle
        };
        swarm(&film, &engine, &hash, &[good, good, good, idle, flaps]).await;
        let mut reader = open(&engine, &hash, 0..LENGTH).await;
        let all = read(&mut reader, &film, 0, LENGTH);
        timeout(Duration::from_secs(8), all).await.unwrap().unwrap();
    });
}

#[test]
fn a_liar_among_honest_peers_is_left_alone() {
    run(async {
        let film = film();
        let engine = engine(8 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let far = Duration::from_millis(5);
        let good = Manner {
            far,
            ..Manner::default()
        };
        let liar = Manner { lies: true, ..good };
        let (peer, connections) = seed(&film, liar).await;
        engine.add_peers(&hash, [peer]);
        swarm(&film, &engine, &hash, &[good; 4]).await;
        // Not all that comes before the liar is found is right, so the bytes are looked at after.
        let mut at = 0;
        let mut cut = 0;
        while at < LENGTH {
            let mut reader = open(&engine, &hash, at..LENGTH).await;
            while reader.left() > 0 && reader.ready().await.is_ok() {
                at += reader
                    .give(|parts| Ok(parts.iter().map(|part| part.len()).sum()))
                    .unwrap();
            }
            cut += usize::from(at < LENGTH);
        }
        assert!(cut <= 3, "cut off {cut} times");
        sleep(Duration::from_millis(1200)).await;
        assert_eq!(connections.get(), 1, "the liar is asked again");
        assert_eq!(engine.status(&hash).unwrap().peers.connected, 4);
        let mut reader = open(&engine, &hash, 0..LENGTH).await;
        read(&mut reader, &film, 0, LENGTH).await.unwrap();
    });
}

#[test]
fn peers_that_left_an_idle_player_are_back_at_once() {
    run(async {
        let film = film();
        let engine = engine(4 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let impatient = Manner {
            impatient: Some(Duration::from_millis(100)),
            ..Manner::default()
        };
        swarm(&film, &engine, &hash, &[impatient; 2]).await;
        let mut reader = open(&engine, &hash, 0..LENGTH).await;
        read(&mut reader, &film, 0, PIECE).await.unwrap();
        // They were connected to again and left again, and are given a rest.
        sleep(Duration::from_secs(3)).await;
        assert_eq!(engine.status(&hash).unwrap().peers.connected, 0);
        let rest = read(&mut reader, &film, PIECE, LENGTH);
        timeout(Duration::from_secs(4), rest)
            .await
            .unwrap()
            .unwrap();
    });
}

#[test]
fn a_near_peer_that_refuses_does_not_keep_others_from_the_last_blocks() {
    run(async {
        let film = film();
        let engine = engine(8 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let good = Manner {
            far: Duration::from_millis(120),
            ..Manner::default()
        };
        let refuses = Manner {
            rejects_every: 1,
            far: Duration::from_millis(30),
            ..Manner::default()
        };
        swarm(&film, &engine, &hash, &[refuses, good, good]).await;
        let start = 40 * PIECE;
        let mut reader = open(&engine, &hash, start..LENGTH).await;
        let end = read(&mut reader, &film, start, LENGTH - start);
        timeout(Duration::from_secs(5), end).await.unwrap().unwrap();
    });
}

#[test]
fn a_peer_that_paused_is_asked_again_for_what_only_it_has() {
    run(async {
        let film = film();
        let engine = engine(64 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let without = Manner {
            lacks: Some(20),
            ..Manner::default()
        };
        let pauses = Manner {
            hiccup: Some((2, Duration::from_secs(3))),
            ..Manner::default()
        };
        swarm(&film, &engine, &hash, &[without, pauses]).await;
        let mut reader = open(&engine, &hash, 0..LENGTH).await;
        let all = read(&mut reader, &film, 0, LENGTH);
        timeout(Duration::from_secs(8), all).await.unwrap().unwrap();
    });
}

#[test]
fn new_addresses_are_tried_after_many_dead_ones() {
    run(async {
        let film = film();
        let engine = engine(8 * PIECE);
        let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
        let dead = (1..=500).map(|port| SocketAddr::from(([127, 9, 9, 9], port)));
        engine.add_peers(&hash, dead);
        swarm(&film, &engine, &hash, &[Manner::default()]).await;
        let mut reader = open(&engine, &hash, 0..LENGTH).await;
        let some = read(&mut reader, &film, 0, PIECE);
        timeout(Duration::from_secs(10), some)
            .await
            .unwrap()
            .unwrap();
    });
}

#[test]
fn a_torrent_is_removed_while_it_is_read() {
    run(async {
        let film = film();
        let engine = engine(8 * PIECE);
        let (peer, _) = seed(&film, Manner::default()).await;
        for round in 0..40 {
            let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
            engine.add_peers(&hash, [peer]);
            let readers: Vec<_> = (0..4)
                .map(|at| {
                    let (film, engine) = (Rc::clone(&film), engine.clone());
                    spawn_local(async move {
                        let start = at * 9 * PIECE + round;
                        let range = start as u64..LENGTH as u64;
                        match engine.open(&hash, 0, range).await {
                            Ok(mut reader) => {
                                while reader.left() > 0 {
                                    let at = LENGTH - reader.left() as usize;
                                    if read(&mut reader, &film, at, 70_000).await.is_err() {
                                        break;
                                    }
                                    tokio::task::yield_now().await;
                                }
                            }
                            Err(error) => assert_eq!(error, OpenError::NotFound),
                        }
                    })
                })
                .collect();
            sleep(Duration::from_millis(round as u64 / 2)).await;
            assert!(engine.remove(&hash));
            for reader in readers {
                reader.await.unwrap();
            }
            assert!(engine.status(&hash).is_none());
        }
    });
}

#[test]
fn peers_are_reached_whatever_they_speak() {
    run(async {
        let film = film();
        for (utp, method) in [
            (false, Some(fronts::RC4)),
            (false, Some(fronts::PLAIN)),
            (true, None),
            (true, Some(fronts::RC4)),
        ] {
            let engine = engine(8 * PIECE);
            let hash = engine.add(Source::File(&torrent(&film, ""))).unwrap();
            let (mut peer, mut refused) = (seed(&film, Manner::default()).await.0, None);
            if let Some(method) = method {
                let (front, count) = fronts::encrypted(peer, hash, method).await;
                (peer, refused) = (front, Some(count));
            }
            if utp {
                peer = fronts::utp(peer).await;
            }
            // The second time the way is known.
            for _ in 0..2 {
                engine.add_peers(&hash, [peer]);
                let mut reader = open(&engine, &hash, 0..LENGTH).await;
                read(&mut reader, &film, 0, LENGTH).await.unwrap();
                assert_eq!(engine.status(&hash).unwrap().peers.connected, 1);
                engine.close(&hash);
                assert_eq!(refused.as_ref().map_or(1, |count| count.get()), 1);
            }
        }
    });
}

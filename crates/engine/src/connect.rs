//! Getting through to a peer: over TCP or uTP, in the open or with an encrypted handshake.

use std::cell::RefCell;
use std::io::{self, ErrorKind};
use std::iter;
use std::net::SocketAddr;
use std::pin::pin;
use std::time::Duration;

use tokio::net::TcpSocket;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tsr_wire::mse::{self, KEY, MAX_CHOICE, MAX_OFFER, MAX_PAD};
use tsr_wire::peer::Handshake;

use crate::cache::TorrentId;
use crate::state::{Shared, Torrent, random};
use crate::transport::{Stream, Transport};

/// Most addresses are dead, and one that is not answers sooner.
const CONNECT: Duration = Duration::from_secs(2);
const HANDSHAKE: Duration = Duration::from_secs(5);
/// Requests wait behind the blocks that are in the socket already. The system doubles this.
const SEND_BUFFER: u32 = 64 << 10;

/// A way to reach a peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Way {
    pub utp: bool,
    pub encrypted: bool,
}

/// A peer that has answered with its handshake.
pub struct Met {
    pub transport: Transport,
    pub theirs: Handshake,
    /// What came right after the handshake.
    pub rest: Vec<u8>,
    pub way: Way,
}

/// Goes the way that worked the last time. If none is known, tries TCP and uTP at once, as a
/// third of the peers has only one of them, and takes the first to answer.
pub async fn meet(
    shared: &Shared,
    peer: SocketAddr,
    ours: &Handshake,
    known: Option<Way>,
) -> io::Result<Met> {
    let forced = shared.state.borrow().limits.force_encryption;
    if let Some(mut way) = known {
        way.encrypted |= forced;
        let stream = connect(shared, peer, ours, way.utp).await?;
        return greet(stream, ours, way, forced).await?;
    }
    // Some clients take the second of two handshakes and hang up on the first, while we do the
    // reverse: whichever gets through later waits until the other has failed.
    let turn = Mutex::new(());
    let mut tcp = pin!(persuade(shared, peer, ours, false, forced, &turn));
    let mut utp = pin!(persuade(shared, peer, ours, true, forced, &turn));
    tokio::select! {
        Ok(met) = &mut tcp => Ok(met),
        Ok(met) = &mut utp => Ok(met),
        else => Err(ErrorKind::HostUnreachable.into()),
    }
}

/// Few peers want encryption, and it costs both sides: only those that hang up on an open
/// handshake are offered it.
async fn persuade(
    shared: &Shared,
    peer: SocketAddr,
    ours: &Handshake,
    utp: bool,
    forced: bool,
    turn: &Mutex<()>,
) -> io::Result<Met> {
    let way = |encrypted| Way { utp, encrypted };
    let stream = connect(shared, peer, ours, utp).await?;
    let _turn = turn.lock().await;
    match greet(stream, ours, way(forced), forced).await? {
        Err(error) if !forced && error.kind() != ErrorKind::InvalidData => {
            let stream = connect(shared, peer, ours, utp).await?;
            greet(stream, ours, way(true), forced).await?
        }
        met => met,
    }
}

async fn connect(
    shared: &Shared,
    peer: SocketAddr,
    ours: &Handshake,
    utp: bool,
) -> io::Result<Stream> {
    timeout(CONNECT, async {
        let stream = match utp {
            false => {
                let socket = match peer.is_ipv6() {
                    true => TcpSocket::new_v6()?,
                    false => TcpSocket::new_v4()?,
                };
                socket.set_send_buffer_size(SEND_BUFFER)?;
                let stream = socket.connect(peer).await?;
                stream.set_nodelay(true)?;
                Stream::Tcp(stream)
            }
            true if !shared.state.borrow().limits.utp => {
                return Err(ErrorKind::Unsupported.into());
            }
            true => Stream::Utp(shared.utp(peer.is_ipv6())?.connect(peer).await?),
        };
        shared.reached(&ours.info_hash, peer);
        Ok(stream)
    })
    .await?
}

/// The outer error is that of a peer that did not answer, the inner of one that hung up or
/// answered something else.
async fn greet(
    stream: Stream,
    ours: &Handshake,
    way: Way,
    forced: bool,
) -> io::Result<io::Result<Met>> {
    let shake = shake_hands(Transport::new(stream), ours, way, forced);
    Ok(timeout(HANDSHAKE, shake).await?)
}

async fn shake_hands(
    mut transport: Transport,
    ours: &Handshake,
    way: Way,
    forced: bool,
) -> io::Result<Met> {
    let mut input = Vec::new();
    if way.encrypted {
        input = encrypt(&mut transport, ours, forced).await?;
    } else {
        transport.write_all(&ours.encode()).await?;
    }
    while input.len() < Handshake::LEN {
        transport.read_more(&mut input, Handshake::LEN).await?;
    }
    let rest = input.split_off(Handshake::LEN);
    let theirs = input.first_chunk().map(Handshake::parse);
    let theirs = theirs.unwrap_or(Err("no handshake")).map_err(invalid)?;
    if theirs.info_hash != ours.info_hash {
        return Err(invalid("another torrent"));
    }
    if theirs.peer_id == ours.peer_id {
        return Err(invalid("connected to ourselves"));
    }
    Ok(Met {
        transport,
        theirs,
        rest,
        way,
    })
}

/// Shakes hands with a peer that has connected to us, and tells which torrent it is for.
pub async fn answer(shared: &Shared, stream: tsr_utp::Stream) -> io::Result<(TorrentId, Met)> {
    timeout(HANDSHAKE, async {
        let peer = stream.peer_addr();
        let mut transport = Transport::new(Stream::Utp(stream));
        let mut input = Vec::new();
        while input.len() < Handshake::LEN {
            transport.read_more(&mut input, KEY).await?;
        }
        let encrypted = !input.starts_with(b"\x13BitTorrent protocol");
        let forced = shared.state.borrow().limits.force_encryption;
        if forced && !encrypted {
            return Err(invalid("not encrypted"));
        }
        if encrypted {
            input = decrypt(shared, &mut transport, input, forced).await?;
        }
        while input.len() < Handshake::LEN {
            transport.read_more(&mut input, Handshake::LEN).await?;
        }
        let rest = input.split_off(Handshake::LEN);
        let theirs = input.first_chunk().map(Handshake::parse);
        let theirs = theirs.unwrap_or(Err("no handshake")).map_err(invalid)?;
        let id = {
            let state = shared.state.borrow();
            let mut torrents = state.torrents.iter();
            let ours = |(_, torrent): &(&TorrentId, &Torrent)| {
                torrent.open && torrent.hash == theirs.info_hash
            };
            let torrent = torrents.find(ours);
            *torrent.ok_or_else(|| invalid("another torrent"))?.0
        };
        if theirs.peer_id == shared.peer_id {
            shared.met_ourselves(id, peer);
            return Err(invalid("connected to ourselves"));
        }
        // Once we have answered, the peer drops its side of ours.
        if shared.keeps_own(id, peer, &theirs.peer_id) {
            return Err(invalid("a call that crosses ours"));
        }
        let mut ours = Handshake::new(theirs.info_hash, shared.peer_id).encode();
        transport.seal(&mut ours);
        transport.write_all(&ours).await?;
        let way = Way {
            utp: true,
            encrypted,
        };
        let met = Met {
            transport,
            theirs,
            rest,
            way,
        };
        Ok((id, met))
    })
    .await?
}

/// Goes through the encrypted handshake of a peer. Gives what has come of its stream.
async fn decrypt(
    shared: &Shared,
    transport: &mut Transport,
    mut input: Vec<u8>,
    forced: bool,
) -> io::Result<Vec<u8>> {
    let key = loop {
        if let Some(key) = input.first_chunk::<KEY>() {
            break *key;
        }
        transport.read_more(&mut input, KEY).await?;
    };
    let (accepting, hello) = mse::accept(secret(), &key, &pad());
    transport.write_all(&hello).await?;
    input.clear();
    let pad = pad();
    let accepted = loop {
        transport.read_more(&mut input, MAX_OFFER).await?;
        let hashes: Vec<_> = {
            let state = shared.state.borrow();
            let open = state.torrents.values().filter(|torrent| torrent.open);
            open.map(|torrent| torrent.hash).collect()
        };
        let accepted = accepting.finish(&input, hashes, !forced, &pad);
        if let Some(accepted) = accepted.map_err(invalid)? {
            break accepted;
        }
    };
    transport.write_all(&accepted.reply).await?;
    let mut stream = input.split_off(accepted.agreed.used);
    if let Some(mut cipher) = accepted.agreed.cipher {
        cipher.receive.apply(&mut stream);
        transport.cipher = Some(Box::new(RefCell::new(cipher)));
    }
    Ok([accepted.first, stream].concat())
}

fn noise(length: usize) -> Vec<u8> {
    let bytes = iter::repeat_with(random).flat_map(u64::to_ne_bytes);
    bytes.take(length).collect()
}

fn pad() -> Vec<u8> {
    noise(random() as usize % (MAX_PAD + 1))
}

fn secret() -> [u8; 20] {
    std::array::from_fn(|_| random() as u8)
}

/// Sends our handshake encrypted. Gives what has come of the peer's stream after its choice.
async fn encrypt(transport: &mut Transport, ours: &Handshake, forced: bool) -> io::Result<Vec<u8>> {
    let (begun, hello) = mse::begin(secret(), &pad());
    transport.write_all(&hello).await?;
    let mut input = Vec::new();
    let key = loop {
        if let Some(key) = input.first_chunk::<KEY>() {
            break *key;
        }
        transport.read_more(&mut input, KEY).await?;
    };
    let (offered, offer) = begun.answer(&key, ours, !forced, &pad());
    transport.write_all(&offer).await?;
    input.clear();
    let agreed = loop {
        transport.read_more(&mut input, MAX_CHOICE).await?;
        if let Some(agreed) = offered.finish(&input).map_err(invalid)? {
            break agreed;
        }
    };
    let mut stream = input.split_off(agreed.used);
    if let Some(mut cipher) = agreed.cipher {
        cipher.receive.apply(&mut stream);
        transport.cipher = Some(Box::new(RefCell::new(cipher)));
    }
    Ok(stream)
}

pub fn invalid(text: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, text)
}

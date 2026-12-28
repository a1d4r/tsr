//! A connection to a peer, from the first attempt to the last byte.

use std::io::{self, ErrorKind, IoSlice, IoSliceMut};
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::time::timeout;
use tsr_wire::extension::{self, MAX_REQUESTS};
use tsr_wire::peer::{Block, Frame, Handshake, Message, PIECE_HEADER, bitfield_fits, parse};

use crate::cache::{Filled, PeerId, Ticket, TorrentId};
use crate::pool::SLOT;
use crate::schedule::Pieces;
use crate::state::{Shared, State};
use crate::transport::Transport;

/// Most addresses are dead, and one that is not answers sooner.
const CONNECT: Duration = Duration::from_secs(3);
const HANDSHAKE: Duration = Duration::from_secs(5);
/// Peers say something every two minutes.
const QUIET: Duration = Duration::from_secs(150);
const KEEP_ALIVE: Duration = Duration::from_secs(100);
/// The buffer all connections read into in turns: room for the longest message, kept in part, and
/// a read on top.
pub const SCRATCH: usize = 128 << 10;
/// How much is read at once: when a block is expected, all of it, and what may follow one.
const FRESH: usize = SLOT + PIECE_HEADER;
const TAIL: usize = 4 << 10;
/// The longest message taken, if the bitfield is not longer.
const MAX_MESSAGE: usize = 32 << 10;
/// Unsent bytes a peer may leave us with.
const MAX_UNSENT: usize = 64 << 10;
/// Blocks a peer may send that it was never asked for.
const MAX_UNASKED: u32 = 256;

/// Leaves the swarm however the task ends: by an error, a panic, or being stopped.
struct Member {
    shared: Rc<Shared>,
    torrent: TorrentId,
    address: SocketAddr,
    attempt: u64,
    peer: Option<PeerId>,
}

impl Drop for Member {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.state.try_borrow_mut() {
            let now = Instant::now();
            state.leave(self.torrent, self.address, self.attempt, self.peer, now);
        }
    }
}

pub async fn run(shared: Rc<Shared>, torrent: TorrentId, address: SocketAddr, attempt: u64) {
    let mut member = Member {
        shared: Rc::clone(&shared),
        torrent,
        address,
        attempt,
        peer: None,
    };
    // Why a peer left is of no use to anyone: another takes its place.
    let _ = talk(&shared, &mut member).await;
}

async fn talk(shared: &Rc<Shared>, member: &mut Member) -> io::Result<()> {
    let stream = timeout(CONNECT, TcpStream::connect(member.address)).await??;
    stream.set_nodelay(true)?;
    let transport = Rc::new(Transport::Tcp(stream));
    let hash = match shared.state.borrow().torrents.get(&member.torrent) {
        Some(torrent) => torrent.hash,
        None => return Ok(()),
    };
    let ours = Handshake::new(hash, shared.peer_id);
    let theirs = timeout(HANDSHAKE, shake_hands(&transport, &ours)).await??;
    let mut connection = {
        let mut state = shared.state.borrow_mut();
        let Some(peer) = state.join(member.torrent, member.address, Rc::clone(&transport)) else {
            return Ok(());
        };
        member.peer = Some(peer);
        let connection = Connection {
            torrent: member.torrent,
            peer,
            fast: theirs.fast(),
            rest: Vec::new(),
            block: None,
            fed: false,
            introduced: false,
            unasked: 0,
        };
        connection.greet(&mut state, &theirs);
        connection
    };
    connection.converse(shared, &transport).await
}

async fn shake_hands(transport: &Transport, ours: &Handshake) -> io::Result<Handshake> {
    let hello = ours.encode();
    let mut sent = 0;
    while sent < hello.len() {
        transport.writable().await?;
        match transport.try_write_vectored(&[IoSlice::new(&hello[sent..])]) {
            Ok(count) => sent += count,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    let mut answer = [0; Handshake::LEN];
    let mut got = 0;
    while got < answer.len() {
        transport.readable().await?;
        match transport.try_read_vectored(&mut [IoSliceMut::new(&mut answer[got..])]) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(count) => got += count,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    let theirs = Handshake::parse(&answer).map_err(invalid)?;
    if theirs.info_hash != ours.info_hash {
        return Err(invalid("another torrent"));
    }
    if theirs.peer_id == ours.peer_id {
        return Err(invalid("connected to ourselves"));
    }
    Ok(theirs)
}

fn invalid(text: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, text)
}

/// The block that is arriving.
struct Incoming {
    block: Block,
    /// Nothing if the block has no use.
    ticket: Option<Ticket>,
    got: usize,
}

struct Connection {
    torrent: TorrentId,
    peer: PeerId,
    fast: bool,
    /// The start of a message that is not whole yet.
    rest: Vec<u8>,
    block: Option<Incoming>,
    /// A block has come since the peer was last asked for more.
    fed: bool,
    /// The peer has said which pieces it has.
    introduced: bool,
    unasked: u32,
}

impl Connection {
    /// The first messages.
    fn greet(&self, state: &mut State, theirs: &Handshake) {
        let Some(torrent) = state.torrents.get_mut(&self.torrent) else {
            return;
        };
        let Some(link) = torrent.links.get_mut(&self.peer) else {
            return;
        };
        if theirs.fast() {
            Message::HaveNone.encode(&mut link.out);
        }
        if theirs.extended() {
            let ours = extension::Handshake {
                reqq: Some(MAX_REQUESTS),
                client: Some(concat!("TSR ", env!("CARGO_PKG_VERSION")).as_bytes()),
                ..Default::default()
            };
            let mut payload = Vec::new();
            ours.encode(&mut payload);
            let id = 0;
            Message::Extended {
                id,
                payload: &payload,
            }
            .encode(&mut link.out);
        }
        Message::Interested.encode(&mut link.out);
        torrent.send();
    }

    async fn converse(&mut self, shared: &Shared, transport: &Transport) -> io::Result<()> {
        let stuck = {
            let state = shared.state.borrow();
            let torrent = state.torrents.get(&self.torrent);
            let link = torrent.and_then(|torrent| torrent.links.get(&self.peer));
            match link {
                Some(link) => Rc::clone(&link.stuck),
                None => return Ok(()),
            }
        };
        let mut heard = Instant::now();
        let mut spoke = heard;
        let mut sending = false;
        let mut clock = tokio::time::interval(Duration::from_secs(10));
        loop {
            tokio::select! {
                biased;
                ready = transport.readable() => {
                    ready?;
                    if self.receive(shared, transport)? {
                        heard = Instant::now();
                    }
                }
                () = stuck.notified() => sending = true,
                ready = transport.writable(), if sending => {
                    ready?;
                    let mut state = shared.state.borrow_mut();
                    let torrent = state.torrents.get_mut(&self.torrent);
                    let link = torrent.and_then(|torrent| torrent.links.get_mut(&self.peer));
                    sending = link.is_some_and(|link| !link.flush());
                }
                _ = clock.tick() => {
                    if heard.elapsed() > QUIET {
                        return Err(ErrorKind::TimedOut.into());
                    }
                    if spoke.elapsed() > KEEP_ALIVE {
                        spoke = Instant::now();
                        let mut state = shared.state.borrow_mut();
                        if let Some(torrent) = state.torrents.get_mut(&self.torrent) {
                            if let Some(link) = torrent.links.get_mut(&self.peer) {
                                Message::KeepAlive.encode(&mut link.out);
                            }
                            torrent.send();
                        }
                    }
                }
            }
        }
    }

    /// Reads once and acts on what came. Says whether anything did.
    fn receive(&mut self, shared: &Shared, transport: &Transport) -> io::Result<bool> {
        let now = Instant::now();
        let mut state = shared.state.borrow_mut();
        let state = &mut *state;
        let mut scratch = shared.scratch.borrow_mut();
        let kept = self.rest.len();
        let read = match &self.block {
            Some(incoming) => {
                let length = incoming.block.length as usize;
                let (trash, tail) = scratch.split_at_mut(SLOT);
                let ticket = incoming.ticket.as_ref();
                let slot = match ticket.and_then(|ticket| state.cache.buffer(ticket)) {
                    Some(slot) => slot,
                    None => trash,
                };
                // The start of the next message comes with the end of the block, by one call.
                transport.try_read_vectored(&mut [
                    IoSliceMut::new(&mut slot[incoming.got..length]),
                    IoSliceMut::new(&mut tail[..TAIL]),
                ])
            }
            None => {
                scratch[..kept].copy_from_slice(&self.rest);
                transport.try_read_vectored(&mut [IoSliceMut::new(&mut scratch[kept..][..FRESH])])
            }
        };
        let count = match read {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(error),
        };
        let mut input = &scratch[..kept + count];
        if let Some(incoming) = &mut self.block {
            let missing = incoming.block.length as usize - incoming.got;
            if count < missing {
                incoming.got += count;
                let torrent = state.torrents.get_mut(&self.torrent);
                let peer = torrent.and_then(|torrent| torrent.peers.get_mut(&self.peer));
                if let Some(peer) = peer.filter(|_| incoming.ticket.is_some()) {
                    peer.heard(now);
                }
                return Ok(true);
            }
            input = &scratch[SLOT..][..count - missing];
            self.finish(state, now);
        }
        let used = self.messages(state, input, now)?;
        self.rest.clear();
        self.rest.extend_from_slice(&input[used..]);
        if let Some(torrent) = state.torrents.get_mut(&self.torrent) {
            if std::mem::take(&mut self.fed) {
                let mut swarm = torrent.swarm(self.torrent, &mut state.cache, now);
                swarm.fill(self.peer);
            }
            torrent.send();
        }
        Ok(true)
    }

    /// Acts on the messages in `input`, up to a block or a message that is not whole. Says how
    /// much that took.
    fn messages(&mut self, state: &mut State, input: &[u8], now: Instant) -> io::Result<usize> {
        let mut at = 0;
        while self.block.is_none() {
            match parse(&input[at..]).map_err(invalid)? {
                Frame::More(length) => {
                    let torrent = state.torrents.get(&self.torrent);
                    let pieces = torrent.map_or(0, |torrent| torrent.info.pieces.len());
                    if length > MAX_MESSAGE.max(pieces.div_ceil(8) + 5) {
                        return Err(invalid("peer message too long"));
                    }
                    break;
                }
                Frame::Message(message, length) => {
                    self.message(state, message, now)?;
                    at += length;
                }
                Frame::Piece(block) => {
                    at += PIECE_HEADER;
                    let here = (input.len() - at).min(block.length as usize);
                    self.begin(state, block, &input[at..at + here], now)?;
                    at += here;
                    if here == block.length as usize {
                        self.finish(state, now);
                    }
                }
            }
        }
        Ok(at)
    }

    /// The header of a block has come, with the start of its data.
    fn begin(
        &mut self,
        state: &mut State,
        block: Block,
        data: &[u8],
        now: Instant,
    ) -> io::Result<()> {
        let Some(torrent) = state.torrents.get_mut(&self.torrent) else {
            return Err(invalid("the torrent is gone"));
        };
        if !block.is_in(&torrent.info) {
            return Err(invalid("a block that is not in the torrent"));
        }
        let mut ticket = None;
        let peer = torrent.peers.get(&self.peer);
        if peer.is_some_and(|peer| peer.asked(&block)) {
            let mut swarm = torrent.swarm(self.torrent, &mut state.cache, now);
            ticket = swarm.begin(self.peer, &block);
        } else {
            self.unasked += 1;
        }
        if self.unasked > MAX_UNASKED {
            return Err(invalid("blocks nobody asked for"));
        }
        if let Some(slot) = ticket
            .as_ref()
            .and_then(|ticket| state.cache.buffer(ticket))
        {
            slot[..data.len()].copy_from_slice(data);
        }
        self.block = Some(Incoming {
            block,
            ticket,
            got: data.len(),
        });
        Ok(())
    }

    /// All of a block has come.
    fn finish(&mut self, state: &mut State, now: Instant) {
        let Some(incoming) = self.block.take() else {
            return;
        };
        let Some(torrent) = state.torrents.get_mut(&self.torrent) else {
            return;
        };
        torrent.downloaded += u64::from(incoming.block.length);
        torrent.worked(self.peer);
        self.fed = true;
        let mut swarm = torrent.swarm(self.torrent, &mut state.cache, now);
        let liars = match swarm.finish(self.peer, &incoming.block, incoming.ticket.as_ref()) {
            Filled::Stale | Filled::Stored => return,
            Filled::Verified(_, liars) => liars,
            Filled::Corrupt(piece, senders) => {
                swarm.fill_all();
                eprintln!(
                    "piece {piece} of {:?} is wrong, sent by {} peers",
                    torrent.info.name,
                    senders.len()
                );
                if senders.len() == 1 {
                    senders
                } else {
                    Vec::new()
                }
            }
        };
        for &liar in &liars {
            torrent.ban(self.torrent, liar, &mut state.cache, now);
        }
        if !liars.is_empty() {
            state.plan(now);
        }
    }

    fn message(&mut self, state: &mut State, message: Message<'_>, now: Instant) -> io::Result<()> {
        let Some(torrent) = state.torrents.get_mut(&self.torrent) else {
            return Ok(());
        };
        let pieces = torrent.info.pieces.len() as u32;
        let introduced = self.introduced;
        self.introduced |= matches!(
            message,
            Message::Bitfield(_) | Message::HaveAll | Message::HaveNone
        );
        match message {
            Message::Bitfield(_) | Message::HaveAll | Message::HaveNone if introduced => {
                return Err(invalid("a second bitfield"));
            }
            Message::Bitfield(bits) if !bitfield_fits(bits, pieces as usize) => {
                return Err(invalid("a bitfield of another torrent"));
            }
            Message::Have(piece) if piece >= pieces => {
                return Err(invalid("a piece that is not in the torrent"));
            }
            Message::Request(block) if self.fast => {
                // Nothing is given yet, so the peer stays choked and is told so.
                if let Some(link) = torrent.links.get_mut(&self.peer) {
                    if link.out.len() > MAX_UNSENT {
                        return Err(invalid("a peer that does not read"));
                    }
                    Message::Reject(block).encode(&mut link.out);
                }
                return Ok(());
            }
            _ => {}
        }
        let has = match message {
            Message::Bitfield(bits) => Some(Pieces::new(bits)),
            Message::HaveAll => Some(Pieces::all(pieces)),
            _ => None,
        };
        let mut swarm = torrent.swarm(self.torrent, &mut state.cache, now);
        match message {
            Message::Choke => swarm.choke(self.peer, self.fast),
            Message::Unchoke => swarm.unchoke(self.peer),
            Message::Have(piece) => swarm.have(self.peer, piece, pieces),
            Message::Reject(block) => swarm.reject(self.peer, &block),
            Message::Extended { id: 0, payload } => {
                let theirs = extension::Handshake::parse(payload).map_err(invalid)?;
                if let (Some(peer), Some(limit)) = (swarm.peers.get_mut(&self.peer), theirs.reqq) {
                    peer.limit(limit);
                }
            }
            _ => {}
        }
        if let (Some(has), Some(peer)) = (has, swarm.peers.get_mut(&self.peer)) {
            peer.pieces = has;
        }
        Ok(())
    }
}

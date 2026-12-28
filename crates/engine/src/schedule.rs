//! Which peer is asked for which block. Functions of the cache, the peers and the time, with no
//! I/O: what they decide comes out as [`Order`]s.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::time::{Duration, Instant};

use tsr_wire::peer::Block;

use crate::cache::{Cache, PeerId, TorrentId, Want};

/// The fewest and the most blocks asked of a peer at a time.
const DEPTH: (u32, u32) = (2, 128);
const FIRST_DEPTH: u32 = 8;
/// The round trip and the time for a block of a peer that has not sent any.
const UNKNOWN: (Duration, Duration) = (Duration::from_millis(50), Duration::from_millis(20));
/// A block should wait about this long in the queue of a peer: longer, and an urgent one asked of
/// it comes late; shorter, and the peer runs dry.
const QUEUE: Duration = Duration::from_millis(500);
/// A peer that sends nothing for this long, or four round trips, loses what it was asked for.
const SILENCE: Duration = Duration::from_secs(2);
/// After this long its place goes to another peer.
const GONE: Duration = Duration::from_secs(30);
/// A request this old was lost, whatever else the peer sends.
const LOST: Duration = Duration::from_secs(10);
/// How many cancelled requests are remembered, as their blocks may still come.
const REMEMBERED: usize = 256;

/// The pieces a peer has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pieces {
    bits: Vec<u8>,
    count: u32,
}

impl Pieces {
    /// Of a bitfield, checked to fit the torrent.
    pub fn new(bits: &[u8]) -> Pieces {
        Pieces {
            bits: bits.to_vec(),
            count: bits.iter().map(|byte| byte.count_ones()).sum(),
        }
    }

    pub fn all(pieces: u32) -> Pieces {
        let mut bits = vec![0xff; pieces.div_ceil(8) as usize];
        if let Some(last) = bits.last_mut() {
            *last <<= (8 - pieces % 8) % 8;
        }
        Pieces {
            bits,
            count: pieces,
        }
    }

    pub fn has(&self, piece: u32) -> bool {
        let byte = self.bits.get(piece as usize / 8);
        byte.is_some_and(|byte| byte << (piece % 8) & 0x80 != 0)
    }

    /// Adds a piece of a torrent of `pieces`, which it is checked to be one of.
    pub fn add(&mut self, piece: u32, pieces: u32) {
        self.bits.resize(pieces.div_ceil(8) as usize, 0);
        self.count += u32::from(!self.has(piece));
        self.bits[piece as usize / 8] |= 0x80 >> (piece % 8);
    }

    pub fn count(&self) -> u32 {
        self.count
    }
}

#[derive(Clone, Copy, Debug)]
struct Request {
    want: Want,
    at: Instant,
    /// Not waited for any more, though the block may still come.
    cancelled: bool,
}

/// What the scheduler knows of a connected peer.
#[derive(Debug)]
pub struct Peer {
    pub pieces: Pieces,
    pub choked: bool,
    requests: VecDeque<Request>,
    /// Requests not cancelled.
    waiting: u32,
    /// How many of them there should be, and the most the peer takes.
    depth: u32,
    limit: u32,
    /// There was nothing to ask it for.
    starved: bool,
    /// It went silent and is given only what is needed last, unless all others did too.
    snubbed: bool,
    /// The shortest wait for a block.
    round_trip: Option<Duration>,
    /// The time between two blocks while it had more to send, and when the last one came.
    pace: Option<Duration>,
    last: Option<Instant>,
    /// It has owed us something and sent nothing since.
    silent: Option<Instant>,
    /// Bytes of blocks since the last [`Peer::measure`], and per second before.
    received: u32,
    rate: u32,
}

impl Default for Peer {
    fn default() -> Peer {
        Peer {
            pieces: Pieces::default(),
            choked: true,
            requests: VecDeque::new(),
            waiting: 0,
            depth: FIRST_DEPTH,
            limit: DEPTH.1,
            starved: false,
            snubbed: false,
            round_trip: None,
            pace: None,
            last: None,
            silent: None,
            received: 0,
            rate: 0,
        }
    }
}

pub type Peers = BTreeMap<PeerId, Peer>;

/// A message to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Request(PeerId, Block),
    Cancel(PeerId, Block),
}

/// A torrent as the scheduler sees it. `turn` only grows: readers take turns by it.
pub struct Swarm<'a> {
    pub torrent: TorrentId,
    pub peers: &'a mut Peers,
    pub cache: &'a mut Cache,
    pub turn: &'a mut usize,
    pub orders: &'a mut Vec<Order>,
    pub now: Instant,
}

impl Peer {
    /// The peer says how many requests it queues.
    pub fn limit(&mut self, requests: u32) {
        self.limit = requests.clamp(1, DEPTH.1);
    }

    /// Bytes per second. To be called once in every second.
    pub fn measure(&mut self) -> u32 {
        self.rate = (self.rate + std::mem::take(&mut self.received)) / 2;
        self.rate
    }

    /// Forgets the first request for this block that `which` holds for.
    fn take(&mut self, block: &Block, which: impl Fn(&Request) -> bool) -> Option<Request> {
        let same = |request: &Request| request.want.block == *block && which(request);
        let request = self.requests.remove(self.requests.iter().position(same)?)?;
        self.waiting -= u32::from(!request.cancelled);
        Some(request)
    }

    /// How many blocks it should be asked for, if there are too few now.
    fn lacks(&self) -> Option<u32> {
        let depth = self.depth.min(self.limit);
        (!self.choked && self.waiting <= depth / 2).then_some(depth)
    }

    /// How long one more block would take to come.
    fn due(&self) -> Duration {
        self.round_trip.unwrap_or(UNKNOWN.0) + self.pace.unwrap_or(UNKNOWN.1) * self.waiting
    }

    /// Whether the peer was asked for this block, cancelled since or not.
    pub fn asked(&self, block: &Block) -> bool {
        self.requests.iter().any(|r| r.want.block == *block)
    }

    /// The peer starts to send a block it was asked for. If it is of use, it goes into a piece of
    /// this generation, and from here on it is waited for even if it was cancelled: no other peer
    /// can send it now.
    pub fn begin(&mut self, block: &Block, generation: Option<u64>, now: Instant) {
        let Some(generation) = generation else {
            // Rather the answer to a request cancelled than to one made since.
            if self.take(block, |request| request.cancelled).is_none() {
                self.take(block, |_| true);
            }
            return;
        };
        let Some(mut request) = self.take(block, |_| true) else {
            return;
        };
        // It may have been asked for again after a cancel: one answer is enough for both.
        while self.take(block, |_| true).is_some() {}
        request.want.generation = generation;
        request.cancelled = false;
        self.requests.push_front(request);
        self.waiting += 1;
        self.silent.get_or_insert(now);
    }

    /// All of a block has come; `generation` is what it was begun with, if it was of use. The
    /// queue grows while blocks come soon after they are asked for.
    pub fn arrived(&mut self, block: &Block, generation: Option<u64>, now: Instant) {
        self.received = self.received.saturating_add(block.length);
        self.snubbed = false;
        let last = self.last.replace(now);
        let request = generation.and_then(|generation| {
            self.take(block, |request| request.want.generation == generation)
        });
        self.silent = (self.waiting > 0).then_some(now);
        let Some(request) = request.filter(|request| !request.cancelled) else {
            return;
        };
        let wait = now.saturating_duration_since(request.at);
        let round_trip = self.round_trip.map_or(wait, |known| known.min(wait));
        self.round_trip = Some(round_trip);
        if let Some(last) = last.filter(|&last| last > request.at) {
            let step = now.saturating_duration_since(last);
            self.pace = Some(self.pace.map_or(step, |pace| (pace * 3 + step) / 4));
        }
        let queued = wait - round_trip;
        if queued > QUEUE {
            self.depth -= 1;
        } else if queued < QUEUE / 2 && !self.starved {
            self.depth += 1;
        }
        self.depth = self.depth.clamp(DEPTH.0, DEPTH.1);
    }

    /// Gives what this peer was asked for to the others, as far as `which` holds.
    fn release(
        &mut self,
        id: PeerId,
        torrent: TorrentId,
        cache: &mut Cache,
        which: impl Fn(&Request) -> bool,
    ) -> Vec<Block> {
        let mut released = Vec::new();
        for request in &mut self.requests {
            if !request.cancelled && which(request) {
                cache.release(torrent, &request.want, id);
                request.cancelled = true;
                self.waiting -= 1;
                released.push(request.want.block);
            }
        }
        released
    }
}

impl Swarm<'_> {
    /// Asks a peer that has sent something for more, once half of what it should have is done.
    pub fn fill(&mut self, id: PeerId) {
        if let Some(depth) = self.peers.get(&id).and_then(Peer::lacks) {
            while self.peers[&id].waiting < depth && self.ask(id) {}
        }
    }

    /// Asks everyone for more. The next block always goes to the peer that would have it here
    /// first, so what a reader needs now does not wait at the end of a long queue.
    pub fn fill_all(&mut self) {
        let lacking = |(&id, peer): (&PeerId, &Peer)| {
            let depth = peer.lacks()?;
            Some((peer.snubbed, peer.due(), id, depth))
        };
        let lacking = self.peers.iter().filter_map(lacking).map(Reverse);
        let mut order: BinaryHeap<_> = lacking.collect();
        while let Some(Reverse((snubbed, _, id, depth))) = order.pop() {
            if self.ask(id) && self.peers[&id].waiting < depth {
                let due = self.peers[&id].due();
                order.push(Reverse((snubbed, due, id, depth)));
            }
        }
    }

    /// Asks a peer for one more block. Says whether there was one for it.
    fn ask(&mut self, id: PeerId) -> bool {
        let snubbed = |peer: &Peer| peer.choked || peer.snubbed;
        let alone = self.peers.values().all(snubbed);
        let Some(peer) = self.peers.get_mut(&id) else {
            return false;
        };
        let has = |piece| peer.pieces.has(piece);
        let want = match peer.snubbed && !alone {
            true => self.cache.pick_last(self.torrent, has),
            false => self.cache.pick(self.torrent, *self.turn, has),
        };
        peer.starved = want.is_none();
        let Some(want) = want else {
            return false;
        };
        *self.turn = self.turn.wrapping_add(1);
        peer.requests.push_back(Request {
            want,
            at: self.now,
            cancelled: false,
        });
        peer.waiting += 1;
        peer.silent.get_or_insert(self.now);
        self.orders.push(Order::Request(id, want.block));
        true
    }

    /// Cancels what is not wanted any more: a reader has moved.
    pub fn cancel(&mut self) {
        for (&id, peer) in self.peers.iter_mut() {
            for request in &mut peer.requests {
                if !request.cancelled && !self.cache.wants(self.torrent, &request.want) {
                    request.cancelled = true;
                    peer.waiting -= 1;
                    self.orders.push(Order::Cancel(id, request.want.block));
                }
            }
            while peer.requests.len() - peer.waiting as usize > REMEMBERED {
                let Some(at) = peer.requests.iter().position(|r| r.cancelled) else {
                    break;
                };
                peer.requests.remove(at);
            }
            if peer.waiting == 0 && !peer.snubbed {
                peer.silent = None;
            }
        }
    }

    /// The peer chokes us. Without the fast extension that drops every request.
    pub fn choke(&mut self, id: PeerId, fast: bool) {
        if let Some(peer) = self.peers.get_mut(&id) {
            peer.choked = true;
            peer.silent = None;
            if !fast {
                peer.release(id, self.torrent, self.cache, |_| true);
                peer.requests.clear();
            }
        }
    }

    pub fn unchoke(&mut self, id: PeerId) {
        if let Some(peer) = self.peers.get_mut(&id) {
            peer.choked = false;
            peer.silent = (peer.waiting > 0).then_some(self.now);
        }
        // Peers come one after another, and the first is not to take all that is needed first.
        // The next tick shares out the rest.
        for _ in 0..DEPTH.0 {
            self.ask(id);
        }
    }

    /// The peer will not send a block. It is not asked again before the next tick, or the two
    /// would go on forever.
    pub fn reject(&mut self, id: PeerId, block: &Block) {
        let Some(peer) = self.peers.get_mut(&id) else {
            return;
        };
        if peer.take(block, |request| request.cancelled).is_some() {
            return;
        }
        if let Some(request) = peer.take(block, |_| true) {
            self.cache.release(self.torrent, &request.want, id);
        }
    }

    /// Another piece a peer has.
    pub fn have(&mut self, id: PeerId, piece: u32, pieces: u32) {
        if let Some(peer) = self.peers.get_mut(&id) {
            peer.pieces.add(piece, pieces);
            if peer.starved {
                self.fill(id);
            }
        }
    }

    /// The connection to a peer is over.
    pub fn leave(&mut self, id: PeerId) {
        if let Some(mut peer) = self.peers.remove(&id) {
            peer.release(id, self.torrent, self.cache, |_| true);
        }
    }

    /// Takes back what silent peers were asked for, ten times a second. Returns the peers to be
    /// replaced.
    pub fn tick(&mut self) -> Vec<PeerId> {
        let mut gone = Vec::new();
        let now = self.now;
        let age = |at: Instant| now.saturating_duration_since(at);
        for (&id, peer) in self.peers.iter_mut() {
            peer.requests
                .retain(|request| !request.cancelled || age(request.at) < GONE);
            let patience = SILENCE.max(4 * peer.round_trip.unwrap_or_default());
            let silence = peer.silent.map_or(Duration::ZERO, age);
            if silence > GONE {
                gone.push(id);
            }
            let mut old = LOST;
            if silence > patience && peer.waiting > 0 {
                // One that fell silent long ago still has the time for a new request.
                old = if peer.snubbed {
                    patience
                } else {
                    Duration::ZERO
                };
                peer.snubbed = true;
                peer.depth = DEPTH.0;
            }
            let released = peer.release(id, self.torrent, self.cache, |request| {
                age(request.at) >= old
            });
            let cancels = released.into_iter().map(|block| Order::Cancel(id, block));
            self.orders.extend(cancels);
        }
        self.fill_all();
        gone
    }
}

#[cfg(test)]
impl Peer {
    /// The piece, generation and offset of every block waited for.
    pub fn owes(&self) -> impl Iterator<Item = (u32, u64, u32)> {
        let waited = self.requests.iter().filter(|request| !request.cancelled);
        waited.map(|request| {
            let Want { block, generation } = request.want;
            (block.index, generation, block.begin)
        })
    }
}

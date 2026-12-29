//! The pieces kept in memory, under one limit for the whole process, and the readers they are
//! kept for. No I/O and no clock: whoever calls says what time it is.
//!
//! What a reader stands on is always let in; room for it is made from what is farthest from every
//! reader, pieces ready ahead of one included. Anything else is let in only while it fits whole.

mod goal;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher, RandomState};
use std::io::IoSlice;
use std::ops::Range;
use std::rc::Rc;
use std::task::Waker;
use std::time::{Duration, Instant};

use sha1::{Digest, Sha1};
use tsr_wire::peer::Block;
use tsr_wire::torrent::{BLOCK, Info};

use crate::Time;
use crate::pool::{Pool, SLOT};
use crate::quota::Quota;

pub use goal::{Goal, pieces_of};

pub type TorrentId = u32;
pub type PeerId = u32;
pub type ReaderId = u64;

const _: () = assert!(SLOT == BLOCK as usize);

/// Kept behind a reader for a player that steps back a little.
const BEHIND: u64 = 2 << 20;
/// This much ahead of a reader is asked for before the start of the piece it has jumped into,
/// which only the hash needs.
const URGENT: u64 = 4 << 20;
/// The end of a file, once read, is kept: containers have their index there and players return.
const INDEX: u64 = 4 << 20;
/// How long a player takes nothing before its connection may be closed for one that waits.
const IDLE: Duration = Duration::from_secs(1);
/// Bytes per second a reader is taken to need at least when blocks are asked for: it is not known
/// what one that waits would.
const RATE: u64 = 4 << 20;
/// What a reader comes to within this time is urgent.
const ZONE: Duration = Duration::from_secs(3);
/// This part of the cache may hold pieces that are fetched only to be checked.
const CHECKED: u32 = 4;
/// Versions of the blocks of a wrong piece that are remembered, as many times all its blocks.
const ATTEMPTS: usize = 4;
/// Seconds the pace of a reader is averaged over, and after how many it is known.
const TERM: u32 = 32;
const KNOWN: u32 = 8;
/// A client that takes nothing for so many seconds is paused, which says nothing of its pace.
const PAUSE: u32 = 60;
/// A window by time is for this much until the pace is known, and never for less than that: peers
/// need something to be asked for.
const UNKNOWN: u64 = 64 << 20;
const FLOOR: u64 = 8 << 20;
/// The most blocks handed to one write.
pub const SLICES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    torrent: TorrentId,
    piece: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Missing,
    /// Requested from a peer.
    Asked,
    /// On its way from the peer `sender`: some of it may be here.
    Filling,
    /// Here, its piece not checked yet.
    Here,
    Verified,
}

#[derive(Clone, Copy)]
struct Slot {
    /// In the pool, from [`State::Filling`] on.
    place: u32,
    sender: PeerId,
    state: State,
    /// How many peers it is waited for from.
    copies: u8,
}

const EMPTY: Slot = Slot {
    place: u32::MAX,
    sender: 0,
    state: State::Missing,
    copies: 0,
};

/// What is known of a piece whose hash was wrong. Who lied shows for certain only when it comes
/// right; until then those who seem to are not asked for it.
struct Trial {
    /// The key of the prints, so that nobody can make two blocks with the same one.
    seal: RandomState,
    /// Every version of a block that came: its number, who sent it and its print.
    versions: Vec<(u32, PeerId, u64)>,
    suspects: Vec<PeerId>,
    /// The only peer asked, after comparing versions was not enough: if the piece is wrong again,
    /// it is known who lied.
    only: Option<PeerId>,
}

impl Trial {
    /// Takes note of a block. Says whether what the suspects sent is to be asked of others.
    fn hear(&mut self, block: u32, peer: PeerId, data: &[u8]) -> bool {
        let print = self.seal.hash_one(data);
        let differs = |&(at, _, other): &(u32, PeerId, u64)| at == block && other != print;
        let differs = self.versions.iter().any(differs);
        self.versions.push((block, peer, print));
        differs && self.suspect() || self.suspects.contains(&peer)
    }

    /// Suspects the fewest peers that explain all differences: first who takes part in most.
    fn suspect(&mut self) -> bool {
        let mut sorted = self.versions.clone();
        sorted.sort_unstable();
        let mut pairs = Vec::new();
        for same in sorted.chunk_by(|a, b| a.0 == b.0) {
            for (at, a) in same.iter().enumerate() {
                let others = same[at + 1..].iter().filter(|b| a.2 != b.2);
                pairs.extend(others.map(|b| (a.1, b.1)));
            }
        }
        let mut suspects = Vec::new();
        while !pairs.is_empty() {
            let mut counts = BTreeMap::new();
            for peer in pairs.iter().flat_map(|&(a, b)| [a, b]) {
                *counts.entry(peer).or_insert(0) += 1;
            }
            let most = counts.values().max().copied();
            let worst = counts.iter().filter(|&(_, count)| Some(*count) == most);
            suspects.extend(worst.map(|(&peer, _)| peer));
            pairs.retain(|(a, b)| !suspects.contains(a) && !suspects.contains(b));
        }
        let changed = suspects != self.suspects;
        self.suspects = suspects;
        changed
    }

    /// Who sent something else than what turned out to be right, which came last.
    fn liars(mut self) -> Vec<PeerId> {
        // Stable, so the versions of a block stay in the order they came in.
        self.versions.sort_by_key(|&(block, ..)| block);
        let mut liars = Vec::new();
        for same in self.versions.chunk_by(|a, b| a.0 == b.0) {
            let right = same[same.len() - 1].2;
            liars.extend(same.iter().filter(|one| one.2 != right).map(|one| one.1));
        }
        liars.sort_unstable();
        liars.dedup();
        liars
    }
}

struct Piece {
    /// Differs for every life of a piece: what was asked for an earlier one is told by it.
    generation: u64,
    blocks: Box<[Slot]>,
    /// How many blocks are [`State::Missing`], and the first that may be.
    missing: u32,
    first: u32,
    /// How many blocks have a slot.
    held: u32,
    hasher: Sha1,
    hashed: u32,
    /// Every block is here or to come. A piece is closed when its hash has matched, or when only
    /// what was read of it is worth keeping; from then on blocks may be let go.
    open: bool,
    /// When some of it was first given to a reader unchecked, as a number of [`Cache::last`].
    given: Option<u64>,
    trial: Option<Box<Trial>>,
}

impl Piece {
    fn new(generation: u64, blocks: u32) -> Piece {
        Piece {
            generation,
            blocks: vec![EMPTY; blocks as usize].into_boxed_slice(),
            missing: blocks,
            first: 0,
            held: 0,
            hasher: Sha1::new(),
            hashed: 0,
            open: true,
            given: None,
            trial: None,
        }
    }

    /// Whether this peer is one to ask for it.
    fn trusts(&self, peer: PeerId) -> bool {
        self.trial.as_ref().is_none_or(|trial| match trial.only {
            Some(only) => only == peer,
            None => !trial.suspects.contains(&peer),
        })
    }

    /// Whether a block may be given to a reader. What was wrong once is given only when checked.
    fn may_give(&self, slot: &Slot) -> bool {
        match slot.state {
            State::Verified => true,
            State::Here => self.trial.is_none(),
            _ => false,
        }
    }

    fn len(&self) -> u32 {
        self.blocks.len() as u32
    }

    /// The slots the piece may come to take.
    fn reserved(&self) -> u32 {
        match self.open {
            true => self.len(),
            false => self.held,
        }
    }

    fn is_verified(&self) -> bool {
        let left = |slot: &&Slot| slot.state != State::Missing;
        let first = self.blocks.iter().find(left);
        !self.open && first.is_some_and(|slot| slot.state == State::Verified)
    }

    /// Whether all of it is here and right.
    fn is_whole(&self) -> bool {
        self.missing == 0 && self.is_verified()
    }

    fn free(&mut self, block: usize, pool: &mut Pool) {
        let slot = std::mem::replace(&mut self.blocks[block], EMPTY);
        if slot.place != u32::MAX {
            pool.give(slot.place);
            self.held -= 1;
        }
        if slot.state != State::Missing {
            self.missing += 1;
        }
        self.first = self.first.min(block as u32);
    }

    /// Frees the unchecked blocks that `which` peers sent, and says which blocks that were.
    fn purge(&mut self, which: impl Fn(PeerId) -> bool, pool: &mut Pool) -> Vec<u32> {
        let mut purged = Vec::new();
        for block in 0..self.blocks.len() {
            let slot = self.blocks[block];
            if slot.state == State::Here && which(slot.sender) {
                self.free(block, pool);
                purged.push(block as u32);
            }
        }
        if purged.first().is_some_and(|&first| first < self.hashed) {
            self.hasher = Sha1::new();
            self.hashed = 0;
        }
        purged
    }
}

struct Reader {
    id: ReaderId,
    torrent: TorrentId,
    pos: u64,
    end: u64,
    /// Where the file ends, whatever the reader was asked for.
    file_end: u64,
    /// The start and end of its window, as last computed.
    window: Range<u64>,
    /// Where the windows were last computed for it.
    planned: u64,
    /// It wants data that is not here, since then.
    waiting: Option<Instant>,
    /// Its client takes no data, since then.
    blocked: Option<Instant>,
    /// Pieces it was given parts of before they were checked, with their generations and the
    /// first block given.
    unchecked: Vec<(u32, u64, u32)>,
    /// Bytes per second it takes, and where it was when that was last measured.
    rate: u64,
    measured: u64,
    /// Bytes per second of the film, over how many seconds that was seen, and for how many its
    /// client has taken nothing. `None` until the client once had enough: before that it fills
    /// itself as fast as it can.
    pace: Option<(u64, u32, u32)>,
    /// It had to wait in the last second, and how often its window by time was doubled for that.
    stalled: bool,
    doubled: u32,
    waker: Option<Waker>,
    closed: bool,
}

impl Reader {
    /// Notes how much it took in a second.
    fn pace(&mut self, taken: u64) {
        let Some((pace, known, still)) = &mut self.pace else {
            self.pace = self.blocked.map(|_| (0, 0, 0));
            return;
        };
        let stalled = *known >= KNOWN && self.waiting.is_some();
        self.doubled += u32::from(stalled && !self.stalled);
        self.stalled = stalled;
        if taken == 0 {
            *still += 1;
            return;
        }
        // Players take in bursts: the seconds before one belong to it.
        let span = std::mem::take(still) + 1;
        if span <= PAUSE && self.waiting.is_none() {
            let all = (*known + span).min(TERM);
            let new = span.min(all);
            let sum = *pace * u64::from(all - new) + taken / u64::from(span) * u64::from(new);
            (*pace, *known) = (sum / u64::from(all), all);
        }
    }

    /// Whether it still wants something.
    fn is_open(&self) -> bool {
        !self.closed && self.pos < self.end
    }

    /// How soon it comes to a place in the torrent.
    fn reaches(&self, at: u64) -> Duration {
        let rate = self.rate.max(RATE);
        Duration::from_millis(at.saturating_sub(self.pos).saturating_mul(1000) / rate)
    }

    /// How far it comes in a time.
    fn covers(&self, time: Duration) -> u64 {
        let rate = self.rate.max(RATE);
        rate.saturating_mul(time.as_millis() as u64) / 1000
    }

    fn wake(&mut self) {
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }
}

struct Contents {
    info: Rc<Info>,
    /// What has been read of the end of a file.
    index: Range<u64>,
    /// It is to be stored.
    goal: Option<Goal>,
}

/// Where a block that is arriving goes.
#[derive(Clone, Copy, Debug)]
pub struct Ticket {
    key: Key,
    generation: u64,
    block: u32,
    peer: PeerId,
}

impl Ticket {
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// A block to request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Want {
    pub block: Block,
    pub generation: u64,
}

/// A block that a peer may be asked for.
pub struct Found {
    key: Key,
    block: u32,
    /// How soon a reader comes to it.
    pub needed_in: Duration,
}

impl Found {
    pub fn piece(&self) -> u32 {
        self.key.piece
    }
}

/// What came of a whole block.
#[derive(Debug, PartialEq, Eq)]
pub enum Filled {
    /// The piece it was for is gone.
    Stale,
    Stored,
    /// It was the last of a piece that is right. These peers sent something else for it before.
    Verified(u32, Vec<PeerId>),
    /// The piece is wrong and starts over; these peers sent it. Readers that were given some of
    /// it are closed.
    Corrupt(u32, Vec<PeerId>),
}

/// What a new look at the windows changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shift {
    /// There are more blocks to request.
    pub added: bool,
    /// Blocks that were requested are not wanted any more.
    pub dropped: bool,
    /// There is a new reader: what it needs goes before what was requested for later.
    pub jumped: bool,
}

/// A piece of [`Cache::pieces`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PieceView {
    pub index: u32,
    pub held: u32,
    pub done: bool,
}

pub struct Cache {
    pool: Pool,
    /// In slots.
    limit: u32,
    /// What the pieces may come to take, never above the limit.
    reserved: u32,
    torrents: BTreeMap<TorrentId, Contents>,
    pieces: BTreeMap<Key, Piece>,
    readers: Vec<Reader>,
    /// Pieces no reader comes to any more, but some of which was given unchecked: they are fetched
    /// to the end to find out whether that was wrong, and by whom.
    doubtful: Vec<Key>,
    /// Pieces that are fetched or held to be stored.
    kept: BTreeSet<Key>,
    /// The slots readers have to leave to those of them not begun yet.
    awaited: u32,
    /// A reader waits for blocks that are coming: none are asked for to be stored.
    pub rush: bool,
    /// The last generation or reader id given out.
    last: u64,
    /// What has changed since the last plan was given.
    shift: Shift,
    /// Pieces that are not whole any more, for whoever told peers of them.
    pub lost: Vec<(TorrentId, u32)>,
    /// How much may be asked of peers.
    pub allowance: Quota,
    /// The percentage of its share a reader has for what it comes to. The rest keeps what it has
    /// passed.
    pub ahead: u8,
    /// Instead of that, for how long a film goes on with what a reader has.
    pub time: Option<Time>,
}

fn slots(bytes: usize) -> u32 {
    u32::try_from(bytes / SLOT).unwrap_or(u32::MAX)
}

impl Cache {
    /// A cache of at most `limit` bytes.
    pub fn new(limit: usize) -> Cache {
        Cache {
            pool: Pool::default(),
            limit: slots(limit),
            reserved: 0,
            torrents: BTreeMap::new(),
            pieces: BTreeMap::new(),
            readers: Vec::new(),
            doubtful: Vec::new(),
            kept: BTreeSet::new(),
            awaited: 0,
            rush: false,
            last: 0,
            shift: Shift::default(),
            lost: Vec::new(),
            allowance: Quota::new(None),
            ahead: 100,
            time: None,
        }
    }

    /// Changes how many bytes are kept. What has no room any more goes, the farthest from the
    /// readers first. The windows are to be looked at next.
    pub fn resize(&mut self, limit: usize) {
        self.limit = slots(limit);
        if self.reserved <= self.limit {
            return;
        }
        let mut order: Vec<_> = self.pieces.keys().map(|&key| self.far(key)).collect();
        order.sort_unstable();
        while self.reserved > self.limit
            && let Some((.., key)) = order.pop()
        {
            self.evict(key);
        }
        self.pool.trim();
    }

    pub fn limit(&self) -> u64 {
        u64::from(self.limit) * SLOT as u64
    }

    /// Whether a piece of this torrent can be held at all.
    pub fn fits(&self, info: &Info) -> Result<(), String> {
        if info.piece_length.div_ceil(BLOCK) <= self.limit {
            return Ok(());
        }
        let mib = |bytes: u64| bytes.div_ceil(1 << 20);
        Err(format!(
            "a piece of this torrent takes {} MiB and the cache has {} MiB: \
             it needs a larger --cache",
            mib(info.piece_length.into()),
            mib(self.limit()),
        ))
    }

    pub fn insert(&mut self, torrent: TorrentId, info: Rc<Info>) {
        let index = 0..0;
        let goal = None;
        self.torrents
            .insert(torrent, Contents { info, index, goal });
    }

    /// Forgets a torrent and gives its memory back to the system.
    pub fn remove(&mut self, torrent: TorrentId) {
        for reader in &mut self.readers {
            if reader.torrent == torrent {
                reader.closed = true;
                reader.wake();
            }
        }
        for key in self.keys(torrent) {
            self.evict(key);
        }
        self.lost.retain(|&(other, _)| other != torrent);
        self.torrents.remove(&torrent);
        self.pool.trim();
    }

    fn keys(&self, torrent: TorrentId) -> Vec<Key> {
        self.range(torrent, 0..u32::MAX)
            .map(|(&key, _)| key)
            .collect()
    }

    fn range(
        &self,
        torrent: TorrentId,
        pieces: Range<u32>,
    ) -> impl DoubleEndedIterator<Item = (&Key, &Piece)> {
        let key = |piece| Key { torrent, piece };
        self.pieces.range(key(pieces.start)..key(pieces.end))
    }

    fn evict(&mut self, key: Key) {
        let Some(mut piece) = self.pieces.remove(&key) else {
            return;
        };
        if piece.is_whole() {
            self.lost.push((key.torrent, key.piece));
        }
        self.shift.dropped |= piece.open;
        self.reserved -= piece.reserved();
        for block in 0..piece.blocks.len() {
            piece.free(block, &mut self.pool);
        }
        for reader in &mut self.readers {
            if reader.torrent == key.torrent {
                reader.unchecked.retain(|&(index, ..)| index != key.piece);
            }
        }
    }

    /// Adds a reader of `range`, which is not empty and lies in a file that ends at `file_end`.
    /// The windows are to be looked at next.
    pub fn open(&mut self, torrent: TorrentId, range: Range<u64>, file_end: u64) -> ReaderId {
        self.last += 1;
        let key = Key {
            torrent,
            piece: (range.start / self.piece_length(torrent)) as u32,
        };
        self.shift.jumped |= !self.reads(key);
        self.readers.push(Reader {
            id: self.last,
            torrent,
            pos: range.start,
            end: range.end,
            file_end,
            window: range.start..range.start,
            planned: range.start,
            waiting: None,
            blocked: None,
            unchecked: Vec::new(),
            rate: RATE,
            measured: range.start,
            pace: None,
            stalled: false,
            doubled: 0,
            waker: None,
            closed: false,
        });
        self.last
    }

    pub fn close(&mut self, reader: ReaderId) {
        self.readers.retain(|other| other.id != reader);
    }

    /// Notes how fast the readers go. To be called once in every second.
    pub fn measure(&mut self) {
        // After a change of the limit slabs with a few blocks left in them empty one by one.
        if self.pool.slabs() > (self.limit as usize).div_ceil(64) {
            self.pool.trim();
        }
        self.pool.settle();
        self.rotate();
        for reader in &mut self.readers {
            reader.pace(reader.pos - reader.measured);
            reader.rate = (reader.rate + reader.pos - reader.measured) / 2;
            reader.measured = reader.pos;
        }
    }

    fn reader(&self, id: ReaderId) -> Option<&Reader> {
        self.readers.iter().find(|reader| reader.id == id)
    }

    fn reader_mut(&mut self, id: ReaderId) -> Option<&mut Reader> {
        self.readers.iter_mut().find(|reader| reader.id == id)
    }

    /// Whether the reader is to be given up: its torrent is gone, it was given wrong bytes, or
    /// others needed its place while it took nothing.
    pub fn closed(&self, id: ReaderId) -> bool {
        self.reader(id).is_none_or(|reader| reader.closed)
    }

    /// Whether the piece the reader stands on has a place in the cache.
    pub fn admitted(&self, id: ReaderId) -> bool {
        self.reader(id)
            .is_some_and(|reader| !reader.closed && !self.homeless(reader))
    }

    /// What it stands on is not here, nor is there a place for it to come to.
    fn homeless(&self, reader: &Reader) -> bool {
        self.need(self.current(reader), &(reader.pos..reader.pos + 1)) > 0
    }

    /// Wakes this waker once when something changes for the reader.
    pub fn watch(&mut self, id: ReaderId, waker: &Waker) {
        if let Some(reader) = self.reader_mut(id) {
            match &mut reader.waker {
                Some(old) => old.clone_from(waker),
                empty => *empty = Some(waker.clone()),
            }
        }
    }

    /// Whether a reader waits for a piece that has no place yet.
    pub fn crowded(&self) -> bool {
        self.readers
            .iter()
            .any(|reader| reader.is_open() && reader.waiting.is_some() && self.homeless(reader))
    }

    pub fn readers(&self, torrent: TorrentId) -> impl Iterator<Item = (u64, Range<u64>)> {
        self.readers
            .iter()
            .filter(move |reader| reader.torrent == torrent && reader.is_open())
            .map(|reader| (reader.pos, reader.window.clone()))
    }

    pub fn pieces(&self, torrent: TorrentId) -> impl Iterator<Item = PieceView> {
        self.range(torrent, 0..u32::MAX)
            .map(|(key, piece)| PieceView {
                index: key.piece,
                held: piece.held,
                done: piece.is_verified(),
            })
    }

    /// The pieces that peers can be given.
    pub fn whole(&self, torrent: TorrentId) -> impl Iterator<Item = u32> {
        self.range(torrent, 0..u32::MAX)
            .filter(|(_, piece)| piece.is_whole())
            .map(|(key, _)| key.piece)
    }

    /// What a peer asks for, if its piece is whole. The block is one of the torrent and not longer
    /// than ours, but may start anywhere and so lie in two of them.
    pub fn checked(&self, torrent: TorrentId, block: &Block) -> Option<[&[u8]; 2]> {
        let piece = block.index;
        let piece = self.pieces.get(&Key { torrent, piece });
        let piece = piece.filter(|piece| piece.is_whole())?;
        let start = (block.begin % BLOCK) as usize;
        let length = block.length as usize;
        let mut slots = piece.blocks[(block.begin / BLOCK) as usize..].iter();
        let first = &self.pool.get(slots.next()?.place)[start..];
        Some(match length.checked_sub(first.len()) {
            None | Some(0) => [&first[..length], &[]],
            Some(rest) => [first, &self.pool.get(slots.next()?.place)[..rest]],
        })
    }

    fn piece_length(&self, torrent: TorrentId) -> u64 {
        u64::from(self.torrents[&torrent].info.piece_length)
    }

    fn current(&self, reader: &Reader) -> Key {
        Key {
            torrent: reader.torrent,
            // One that has read everything still stands on the last piece.
            piece: (reader.pos.min(reader.end - 1) / self.piece_length(reader.torrent)) as u32,
        }
    }

    /// The bytes of a piece in its torrent.
    fn span(&self, key: Key) -> Range<u64> {
        let info = &self.torrents[&key.torrent].info;
        let start = u64::from(key.piece) * u64::from(info.piece_length);
        start..(start + u64::from(info.piece_length)).min(info.length)
    }

    /// Gives every reader its share of the cache as a window and decides which pieces are in it.
    pub fn plan(&mut self, now: Instant) -> Shift {
        let beside = self.beside();
        let unused = self.share(beside);
        self.doubt();
        self.keep((beside + unused).min(self.limit / 2).max(beside));
        self.drop_unfinished();
        let mut victims = None;
        self.admit_current(&mut victims, now);
        self.awaited = self.awaited();
        self.admit_ahead(&mut victims);
        self.awaited = 0;
        self.admit_kept(&mut victims);
        if self.time.is_some() {
            self.leave();
        }
        std::mem::take(&mut self.shift)
    }

    /// How much of its share a reader needs, and how much of that is for what it has passed.
    fn portion(&self, reader: &Reader, share: u64) -> (u64, u64) {
        let Some(time) = self.time else {
            return (share, share * u64::from(100 - self.ahead.min(100)) / 100);
        };
        let (behind, all) = (u64::from(time.behind), u64::from(time.ahead + time.behind));
        let least = FLOOR.max(2 * self.piece_length(reader.torrent));
        let wanted = match reader.pace {
            Some((pace, known, _)) if known >= KNOWN => pace
                .saturating_mul(all)
                .saturating_mul(1 << reader.doubled.min(16)),
            _ => UNKNOWN,
        };
        let wanted = wanted.max(least).min(share);
        (wanted, wanted / all.max(1) * behind)
    }

    /// Lets go of what lies outside the windows: behind them, and ahead where nothing leads to it.
    /// What was fetched ahead of a reader stays when its window shrinks.
    fn leave(&mut self) {
        let mut near: Vec<Range<Key>> = Vec::new();
        for reader in self.readers.iter().filter(|reader| reader.is_open()) {
            let torrent = reader.torrent;
            let key = |piece| Key { torrent, piece };
            // One without a pace may fetch for those to come.
            let mut pieces = 0..u32::MAX;
            if reader.pace.is_some() {
                let window = reader.pos..reader.window.end.max(reader.pos + 1);
                pieces = pieces_of(&window, self.piece_length(torrent));
                while self.pieces.contains_key(&key(pieces.end)) {
                    pieces.end += 1;
                }
            }
            near.push(key(pieces.start)..key(pieces.end));
        }
        let read = |key: &Key| self.of(key.torrent).next().is_some();
        let closed = self.pieces.iter().filter(|(_, piece)| !piece.open);
        let left: Vec<Key> = closed
            .map(|(&key, _)| key)
            .filter(|key| read(key) && !near.iter().any(|near| near.contains(key)))
            .collect();
        for key in left {
            self.trim_piece(key);
        }
    }

    /// How much of what a reader has passed is kept, out of its share: no more than there is, so
    /// that the start of a film and a jump ahead leave all of it for what comes. The piece being
    /// read and the next one always have their place. What is stored needs none.
    fn passed(&self, reader: &Reader, share: u64) -> u64 {
        let length = self.piece_length(reader.torrent);
        let (share, most) = self.portion(reader, share);
        let most = most.min(share.saturating_sub(2 * length));
        if self.reads(self.current(reader)) {
            return 0;
        }
        let mut start = reader.pos / length * length;
        while reader.pos - start < most && start > 0 {
            let torrent = reader.torrent;
            let key = Key {
                torrent,
                piece: (start / length) as u32 - 1,
            };
            let piece = self.pieces.get(&key).filter(|_| !self.reads(key));
            let Some(piece) = piece.filter(|piece| piece.is_verified()) else {
                break;
            };
            // Of the oldest only the end may be left.
            let blocks = piece.blocks.iter().rev();
            let here = blocks.take_while(|slot| slot.state == State::Verified);
            let here = here.count() as u64 * u64::from(BLOCK);
            start -= here.min(length);
            if here < length {
                break;
            }
        }
        most.min(reader.pos - start)
    }

    /// Splits the cache evenly, but for the slots `beside`; what a reader near its end does not need
    /// goes to the others. Says how many slots are left then.
    fn share(&mut self, beside: u32) -> u32 {
        let all = u64::from(self.limit - beside) * SLOT as u64;
        let mut left = all;
        let open = self.readers.iter().enumerate();
        let open = open.filter(|(_, reader)| reader.is_open());
        let share = all / (open.clone().count() as u64).max(1);
        let mut open: Vec<(u64, usize, u64)> = open
            .map(|(index, reader)| {
                let passed = self.passed(reader, share);
                let wanted = self.portion(reader, all).0 - passed;
                (self.lacking(reader, all).min(wanted), index, passed)
            })
            .collect();
        open.sort_unstable();
        let count = open.len() as u64;
        for (at, (lacking, index, passed)) in (0..).zip(open) {
            let share = left / (count - at);
            let ahead = (share - passed).min(lacking);
            left -= ahead + passed;
            let end = self.reach(&self.readers[index], ahead, all);
            let behind = passed.max(BEHIND.min(share / 8));
            let reader = &mut self.readers[index];
            reader.window = reader.pos.saturating_sub(behind)..end;
            reader.planned = reader.pos;
        }
        (left / SLOT as u64) as u32
    }

    /// Whether a reader comes to a piece.
    fn is_ahead(&self, key: Key) -> bool {
        let span = self.span(key);
        self.of(key.torrent)
            .any(|reader| reader.pos < span.end && span.start < reader.window.end)
    }

    /// Chooses the doubtful pieces worth finishing, the oldest first: one that comes to its end
    /// tells more than several that do not.
    fn doubt(&mut self) {
        let mut doubtful: Vec<(u64, Key, u32)> = self
            .pieces
            .iter()
            .filter(|(_, piece)| piece.open)
            .filter_map(|(&key, piece)| Some((piece.given?, key, piece.reserved())))
            .filter(|&(_, key, _)| !self.is_ahead(key))
            .collect();
        doubtful.sort_unstable();
        let mut left = self.limit / CHECKED;
        doubtful.retain(|&(.., slots)| {
            let fits = slots <= left;
            left -= if fits { slots } else { 0 };
            fits
        });
        self.doubtful = doubtful.into_iter().map(|(_, key, _)| key).collect();
    }

    /// Lets go of unfinished pieces no reader will come to, unless they are to be checked or all
    /// of them is on its way: then what a reader was given of it can still be checked.
    fn drop_unfinished(&mut self) {
        let useless: Vec<Key> = self
            .pieces
            .iter()
            .filter(|&(&key, piece)| {
                let span = self.span(key);
                let mut readers = self.of(key.torrent).peekable();
                piece.open
                    && !self.doubtful.contains(&key)
                    && !self.kept.contains(&key)
                    && readers.peek().is_some()
                    && !readers.any(|reader| {
                        let ahead = reader.pos < span.end;
                        let near = span.start < reader.window.end && reader.window.start < span.end;
                        near && (ahead || piece.missing == 0)
                    })
            })
            .map(|(&key, _)| key)
            .collect();
        for key in useless {
            match self.has_index(key) {
                true => self.shut(key),
                false => self.evict(key),
            }
        }
    }

    /// Keeps of an unfinished piece what is here of the index. Requests for the rest are void.
    fn shut(&mut self, key: Key) {
        self.last += 1;
        if let Some(piece) = self.pieces.get_mut(&key) {
            self.shift.dropped = true;
            self.reserved -= piece.reserved();
            piece.open = false;
            piece.given = None;
            piece.generation = self.last;
            for block in 0..piece.blocks.len() {
                if matches!(piece.blocks[block].state, State::Asked | State::Filling) {
                    piece.free(block, &mut self.pool);
                }
            }
            self.reserved += piece.reserved();
        }
        self.trim_piece(key);
    }

    fn of(&self, torrent: TorrentId) -> impl Iterator<Item = &Reader> {
        self.readers
            .iter()
            .filter(move |reader| reader.torrent == torrent && reader.is_open())
    }

    /// Finds a place for the pieces under the readers, the one waiting longest first.
    fn admit_current(&mut self, victims: &mut Option<Vec<Key>>, now: Instant) {
        let mut order: Vec<(bool, Option<Instant>, ReaderId)> = self
            .readers
            .iter()
            .filter(|reader| reader.is_open())
            .map(|reader| (reader.waiting.is_none(), reader.waiting, reader.id))
            .collect();
        order.sort_unstable();
        for (_, waiting, id) in order {
            let Some(reader) = self.reader(id).filter(|reader| reader.is_open()) else {
                continue;
            };
            let key = self.current(reader);
            let ahead = reader.pos..reader.window.end;
            if self.need(key, &ahead) == 0 {
                continue;
            }
            self.make_room(key, &ahead, victims);
            let long = waiting.is_some_and(|since| now.saturating_duration_since(since) >= IDLE);
            while !self.room(key, &ahead) {
                // Nothing is given up for a piece that would not fit even so.
                if self.under_readers() + self.need(key, &ahead) > self.limit {
                    if waiting.is_none() || !self.close_idle(key, now) {
                        break;
                    }
                } else if let Some(victim) = self.farthest(key, long) {
                    self.evict(victim);
                } else {
                    break;
                }
            }
            if self.room(key, &ahead) {
                self.admit(key);
                if let Some(reader) = self.reader_mut(id) {
                    reader.wake();
                }
            }
        }
    }

    /// Fills the windows, the readers taking turns.
    fn admit_ahead(&mut self, victims: &mut Option<Vec<Key>>) {
        let mut open: Vec<(TorrentId, u64, Range<u64>)> = self
            .readers
            .iter()
            .filter(|reader| reader.is_open())
            .map(|reader| {
                let length = self.piece_length(reader.torrent);
                let ahead = reader.pos..reader.window.end;
                (reader.torrent, reader.pos / length, ahead)
            })
            .collect();
        while !open.is_empty() {
            open.retain_mut(|(torrent, at, ahead)| {
                *at += 1;
                if *at * self.piece_length(*torrent) >= ahead.end {
                    return false;
                }
                let key = Key {
                    torrent: *torrent,
                    piece: *at as u32,
                };
                if self.need(key, ahead) > 0 {
                    if self.kept.contains(&key) && !self.pieces.contains_key(&key) {
                        self.awaited -= self.slots_of(key);
                    }
                    self.make_room(key, ahead, victims);
                    if !self.room(key, ahead) {
                        return false;
                    }
                    self.admit(key);
                }
                true
            });
        }
    }

    /// How many more slots it takes to have what a reader wants of a piece.
    fn need(&self, key: Key, wanted: &Range<u64>) -> u32 {
        if self.reads(key) {
            return 0;
        }
        let Some(piece) = self.pieces.get(&key) else {
            return (self.span(key).end - self.span(key).start).div_ceil(BLOCK.into()) as u32;
        };
        if piece.open {
            return 0;
        }
        if !piece.is_verified() {
            return piece.len() - piece.held;
        }
        if piece.missing == 0 {
            return 0;
        }
        let start = self.span(key).start;
        let gone = piece.blocks.iter().zip(0u64..).any(|(slot, at)| {
            let at = start + at * u64::from(BLOCK);
            slot.state == State::Missing && at < wanted.end && wanted.start < at + u64::from(BLOCK)
        });
        match gone {
            true => piece.len() - piece.held,
            false => 0,
        }
    }

    /// Whether there is room for what a reader wants of a piece.
    fn room(&self, key: Key, wanted: &Range<u64>) -> bool {
        self.limit - self.reserved >= self.need(key, wanted) + self.awaited
    }

    /// Starts a piece, or starts it over around the blocks that are left of it.
    fn admit(&mut self, key: Key) {
        self.last += 1;
        let generation = self.last;
        let blocks = self.need(key, &(0..0));
        let piece = self
            .pieces
            .entry(key)
            .or_insert_with(|| Piece::new(generation, blocks));
        if !piece.open {
            self.reserved -= piece.held;
            piece.open = true;
            piece.generation = generation;
            piece.hasher = Sha1::new();
            piece.hashed = 0;
        }
        self.reserved += piece.reserved();
        self.shift.added = true;
        debug_assert!(self.reserved <= self.limit);
    }

    /// Frees what lies outside every window, the farthest first, until there is room for a piece
    /// or nothing is left out there. Some of the piece itself may go.
    fn make_room(&mut self, key: Key, wanted: &Range<u64>, victims: &mut Option<Vec<Key>>) {
        while !self.room(key, wanted) {
            let victims = victims.get_or_insert_with(|| {
                let mut outside: Vec<(Reverse<bool>, bool, u64, Key)> = self
                    .pieces
                    .iter()
                    .filter(|(key, _)| !self.doubtful.contains(key) && !self.kept.contains(key))
                    .filter(|&(&key, _)| self.distance(key, true) > 0)
                    .map(|(&key, _)| {
                        let far = self.distance(key, true);
                        let saved = !self.is_unsaved(key);
                        (Reverse(self.has_index(key)), saved, far, key)
                    })
                    .collect();
                outside.sort_unstable();
                outside.into_iter().map(|(.., key)| key).collect()
            });
            let Some(key) = victims.pop() else {
                self.trim();
                return;
            };
            // Windows only shrink from here on, by readers closed; the list stays right.
            match self.has_index(key) {
                true => self.trim_piece(key),
                false => self.evict(key),
            }
        }
    }

    fn has_index(&self, key: Key) -> bool {
        let (span, index) = (self.span(key), &self.torrents[&key.torrent].index);
        span.start < index.end && index.start < span.end && !self.reads(key)
    }

    /// How many bytes lie between a piece and the nearest window, or the nearest reader.
    fn distance(&self, key: Key, window: bool) -> u64 {
        // Readers take it from where it is stored.
        if self.reads(key) {
            return u64::MAX;
        }
        let span = self.span(key);
        self.of(key.torrent)
            .map(|reader| {
                let near = match window {
                    true => reader.window.clone(),
                    false => reader.pos..reader.pos + 1,
                };
                // One more than the gap, so that touching is not the same as overlapping.
                match (span.end <= near.start, near.end <= span.start) {
                    (true, _) => near.start - span.end + 1,
                    (_, true) => span.start - near.end + 1,
                    _ => 0,
                }
            })
            .min()
            .unwrap_or(u64::MAX)
    }

    /// The slots of the pieces readers stand on.
    fn under_readers(&self) -> u32 {
        let open = self.readers.iter().filter(|reader| reader.is_open());
        let mut keys: Vec<Key> = open.map(|reader| self.current(reader)).collect();
        keys.sort_unstable();
        keys.dedup();
        let pieces = keys.iter().filter_map(|key| self.pieces.get(key));
        pieces.map(Piece::reserved).sum()
    }

    /// The piece to give up for `wanted`: the farthest no reader stands on, an index last. What is
    /// held to be stored only after a `long` wait.
    fn farthest(&self, wanted: Key, long: bool) -> Option<Key> {
        self.pieces
            .keys()
            .copied()
            .filter(|&key| key != wanted && (long || !self.kept.contains(&key)))
            .map(|key| self.far(key))
            .filter(|&(.., distance, _)| distance > 0)
            .max()
            .map(|(.., key)| key)
    }

    /// The greatest is the first to be given up.
    fn far(&self, key: Key) -> (bool, bool, u64, Key) {
        let (index, saved) = (self.has_index(key), !self.is_unsaved(key));
        (!index, saved, self.distance(key, false), key)
    }

    /// Closes the reader whose client has taken nothing for the longest.
    fn close_idle(&mut self, wanted: Key, now: Instant) -> bool {
        let idle = self
            .readers
            .iter()
            .filter(|reader| reader.is_open() && self.current(reader) != wanted)
            .filter(|reader| self.pieces.contains_key(&self.current(reader)))
            .filter_map(|reader| Some((reader.blocked?, reader.id)))
            .filter(|&(since, _)| now.saturating_duration_since(since) >= IDLE)
            .min();
        let Some(reader) = idle.and_then(|(_, id)| self.reader_mut(id)) else {
            return false;
        };
        reader.closed = true;
        reader.wake();
        true
    }

    /// Frees the blocks of closed pieces that no window or index covers.
    fn trim(&mut self) {
        let closed = self.pieces.iter().filter(|(_, piece)| !piece.open);
        let keys: Vec<Key> = closed.map(|(&key, _)| key).collect();
        for key in keys {
            self.trim_piece(key);
        }
    }

    fn trim_piece(&mut self, key: Key) {
        if self.kept.contains(&key) {
            return;
        }
        let span = self.span(key);
        let mut kept = vec![self.torrents[&key.torrent].index.clone()];
        kept.extend(self.of(key.torrent).map(|reader| reader.window.clone()));
        if kept
            .iter()
            .any(|kept| kept.start <= span.start && span.end <= kept.end)
        {
            return;
        }
        let Some(piece) = self.pieces.get_mut(&key).filter(|piece| !piece.open) else {
            return;
        };
        let (held, whole) = (piece.held, piece.is_whole());
        for block in 0..piece.blocks.len() {
            let start = span.start + block as u64 * u64::from(BLOCK);
            let covered =
                |kept: &Range<u64>| start < kept.end && kept.start < start + u64::from(BLOCK);
            if piece.blocks[block].state != State::Missing && !kept.iter().any(covered) {
                piece.free(block, &mut self.pool);
            }
        }
        if whole && piece.held < held {
            self.lost.push((key.torrent, key.piece));
        }
        self.reserved -= held - piece.held;
        if piece.held == 0 {
            self.pieces.remove(&key);
        }
    }

    /// The next block to request from `peer`, if it `may` be asked for that piece; that is told
    /// whether the peer is trusted with it. Readers take turns by `turn`; each wants what is nearest
    /// ahead of it, but for what it comes to sooner than `after`.
    pub fn find(
        &self,
        torrent: TorrentId,
        turn: usize,
        peer: PeerId,
        after: Duration,
        may: impl Fn(u32, bool) -> bool,
    ) -> Option<Found> {
        let may = |key: Key, piece: &Piece| {
            piece.open && piece.missing > 0 && may(key.piece, piece.trusts(peer))
        };
        let count = self.of(torrent).count();
        let found = (0..count).find_map(|at| {
            let reader = self.of(torrent).nth(turn.wrapping_add(at) % count)?;
            self.next(reader, after, may)
        });
        found
            .or_else(|| self.next_doubtful(torrent, may))
            .or_else(|| self.next_kept(torrent, may))
    }

    /// The block needed last, for a peer nothing nearer can be trusted to.
    pub fn find_last(
        &self,
        torrent: TorrentId,
        peer: PeerId,
        may: impl Fn(u32, bool) -> bool,
    ) -> Option<Found> {
        self.range(torrent, 0..u32::MAX)
            .rev()
            .filter(|&(&key, _)| !self.is_near(torrent, self.span(key)))
            .filter(|(key, piece)| {
                piece.open && piece.missing > 0 && may(key.piece, piece.trusts(peer))
            })
            .find_map(|(&key, piece)| {
                let missing = |slot: &Slot| slot.state == State::Missing;
                Some(Found {
                    key,
                    block: piece.blocks.iter().rposition(missing)? as u32,
                    needed_in: Duration::MAX,
                })
            })
    }

    /// Whether `peer` is one to ask for this piece.
    pub fn trusts(&self, torrent: TorrentId, piece: u32, peer: PeerId) -> bool {
        self.pieces
            .get(&Key { torrent, piece })
            .is_none_or(|piece| piece.trusts(peer))
    }

    /// Whether there are blocks nobody was asked for though a reader comes to them.
    pub fn lacks(&self, torrent: TorrentId) -> bool {
        self.of(torrent).next().is_some()
            && self
                .range(torrent, 0..u32::MAX)
                .any(|(_, piece)| piece.open && piece.missing > 0)
    }

    /// Whether a reader waits or soon may: something it comes to is still on its way.
    pub fn hungry(&self, torrent: TorrentId) -> bool {
        self.of(torrent).any(|reader| {
            let length = self.piece_length(torrent);
            let end = reader.pos + reader.rate.saturating_mul(ZONE.as_secs());
            let end = end.min(reader.window.end).max(reader.pos + 1);
            let pieces = (reader.pos / length) as u32..end.div_ceil(length) as u32;
            let mut open = self.range(torrent, pieces);
            open.any(|(&key, piece)| {
                let blocks = (0..).zip(&piece.blocks);
                piece.open
                    && blocks
                        .filter(|(_, slot)| !matches!(slot.state, State::Here | State::Verified))
                        .map(|(block, _)| self.span(key).start + block * u64::from(BLOCK))
                        .any(|at| at < end && reader.pos < at + u64::from(BLOCK))
            })
        })
    }

    /// The blocks waited for that readers come to within a time, if that is soon, the nearest
    /// first.
    pub fn urgent(&self, torrent: TorrentId, within: Duration) -> Vec<(Duration, Want)> {
        let mut urgent = Vec::new();
        for reader in self.of(torrent) {
            let length = self.piece_length(torrent);
            let end = reader.pos + reader.covers(within.min(ZONE));
            let end = end.min(reader.window.end).max(reader.pos + 1);
            let pieces = (reader.pos / length) as u32..end.div_ceil(length) as u32;
            for (&key, piece) in self.range(torrent, pieces).filter(|(_, piece)| piece.open) {
                let start = self.span(key).start;
                for (block, slot) in (0..).zip(&piece.blocks) {
                    let at = start + u64::from(block * BLOCK);
                    let near = at < end && reader.pos < at + u64::from(BLOCK);
                    if near && matches!(slot.state, State::Asked | State::Filling) {
                        let want = Want {
                            block: self.block(key, block),
                            generation: piece.generation,
                        };
                        urgent.push((reader.reaches(at), want));
                    }
                }
            }
        }
        urgent.sort_by_key(|&(needed_in, _)| needed_in);
        urgent
    }

    /// Another peer is asked for a block as well, unless two were already.
    pub fn repeat(&mut self, torrent: TorrentId, want: &Want) -> bool {
        let key = Key {
            torrent,
            piece: want.block.index,
        };
        let piece = self.pieces.get_mut(&key);
        let slot = piece.map(|piece| &mut piece.blocks[(want.block.begin / BLOCK) as usize]);
        slot.filter(|slot| slot.copies == 1).is_some_and(|slot| {
            slot.copies = 2;
            // Not held back by the allowance: a reader is about to wait for it.
            self.allowance.spend(want.block.length);
            true
        })
    }

    /// A peer is asked for this block.
    pub fn ask(&mut self, found: &Found) -> Option<Want> {
        let (key, block) = (found.key, found.block);
        let named = self.block(key, block);
        let piece = self.pieces.get_mut(&key)?;
        piece.blocks[block as usize] = Slot {
            state: State::Asked,
            copies: 1,
            ..EMPTY
        };
        piece.missing -= 1;
        if piece.first == block {
            piece.first += 1;
        }
        self.allowance.spend(named.length);
        Some(Want {
            block: named,
            generation: piece.generation,
        })
    }

    fn block(&self, key: Key, block: u32) -> Block {
        let span = self.span(key);
        let begin = block * BLOCK;
        let length = (span.end - span.start - u64::from(begin)).min(BLOCK.into()) as u32;
        Block {
            index: key.piece,
            begin,
            length,
        }
    }

    fn next(
        &self,
        reader: &Reader,
        after: Duration,
        may: impl Fn(Key, &Piece) -> bool,
    ) -> Option<Found> {
        let length = self.piece_length(reader.torrent);
        let block_at = |pos: u64| (pos % length / u64::from(BLOCK)) as u32;
        let missing = |key: Key, blocks: Range<u32>| {
            let piece = self.pieces.get(&key).filter(|piece| may(key, piece))?;
            let start = blocks.start.max(piece.first).min(blocks.end);
            let block = piece.blocks[start as usize..blocks.end.min(piece.len()) as usize]
                .iter()
                .position(|slot| slot.state == State::Missing)?;
            Some((key, start + block as u32))
        };
        let ahead = |from: u64, to: u64| {
            let pieces = from as u32..(to.div_ceil(length) as u32).max(from as u32);
            self.range(reader.torrent, pieces)
                .find_map(|(&key, piece)| missing(key, 0..piece.len()))
        };
        let from = reader.pos + reader.covers(after);
        let near = Key {
            torrent: reader.torrent,
            piece: (from / length) as u32,
        };
        let found = |(key, block): (Key, u32)| Found {
            key,
            block,
            needed_in: reader.reaches(self.span(key).start + u64::from(block * BLOCK)),
        };
        let here = (after.is_zero() || from < reader.window.end)
            .then(|| missing(near, block_at(from)..u32::MAX))
            .flatten();
        let next = from / length + 1;
        let urgent = (reader.pos + URGENT).min(reader.window.end);
        let first = here.or_else(|| ahead(next, urgent)).map(found);
        if first
            .as_ref()
            .is_some_and(|first| first.needed_in <= reader.reaches(urgent))
        {
            return first;
        }
        let doubtful = self.next_doubtful(reader.torrent, &may).or(first);
        doubtful
            .or_else(|| {
                let start = missing(self.current(reader), 0..block_at(reader.pos))?;
                Some(Found {
                    needed_in: Duration::MAX,
                    ..found(start)
                })
            })
            .or_else(|| ahead(next, reader.window.end).map(found))
    }

    fn next_doubtful(
        &self,
        torrent: TorrentId,
        may: impl Fn(Key, &Piece) -> bool,
    ) -> Option<Found> {
        let doubtful = self.doubtful.iter().filter(|key| key.torrent == torrent);
        doubtful.copied().find_map(|key| {
            let piece = self.pieces.get(&key).filter(|piece| may(key, piece))?;
            let missing = |slot: &Slot| slot.state == State::Missing;
            Some(Found {
                key,
                block: piece.blocks.iter().position(missing)? as u32,
                needed_in: Duration::MAX,
            })
        })
    }

    /// Whether a requested block is still wanted.
    pub fn wants(&self, torrent: TorrentId, want: &Want) -> bool {
        let key = Key {
            torrent,
            piece: want.block.index,
        };
        self.pieces
            .get(&key)
            .is_some_and(|piece| piece.generation == want.generation)
    }

    /// Whether a reader comes to some of these bytes soon.
    fn is_near(&self, torrent: TorrentId, bytes: Range<u64>) -> bool {
        self.of(torrent)
            .any(|reader| reader.pos < bytes.end && bytes.start < reader.pos.saturating_add(URGENT))
    }

    /// Whether a block can wait for what readers come to soon.
    pub fn can_wait(&self, torrent: TorrentId, block: &Block) -> bool {
        let start = u64::from(block.index) * self.piece_length(torrent) + u64::from(block.begin);
        !self.is_near(torrent, start..start + u64::from(block.length))
    }

    /// `peer` will not send a block it was asked for: another may be.
    pub fn release(&mut self, torrent: TorrentId, want: &Want, peer: PeerId) {
        let key = Key {
            torrent,
            piece: want.block.index,
        };
        let block = (want.block.begin / BLOCK) as usize;
        let piece = self.pieces.get_mut(&key);
        let Some(piece) = piece.filter(|piece| piece.generation == want.generation) else {
            return;
        };
        let slot = &mut piece.blocks[block];
        if !matches!(slot.state, State::Asked | State::Filling) {
            return;
        }
        slot.copies = slot.copies.saturating_sub(1);
        if slot.copies == 0 {
            piece.free(block, &mut self.pool);
        } else if slot.state == State::Filling && slot.sender == peer {
            slot.state = State::Asked;
            self.pool.give(std::mem::replace(&mut slot.place, u32::MAX));
            piece.held -= 1;
        }
    }

    /// `peer` starts to send this block; `live` is the generation it was asked for and whether as
    /// the second, if it is still waited for. `None` if the block has no use, or another peer is
    /// sending it that was not found to be late.
    pub fn begin(
        &mut self,
        torrent: TorrentId,
        block: &Block,
        peer: PeerId,
        live: Option<(u64, bool)>,
    ) -> Option<Ticket> {
        let key = Key {
            torrent,
            piece: block.index,
        };
        let at = block.begin / BLOCK;
        let piece = self.pieces.get(&key).filter(|piece| piece.open)?;
        if (at as usize) >= piece.blocks.len() || self.block(key, at) != *block {
            return None;
        }
        let piece = self.pieces.get_mut(&key)?;
        let live = live.filter(|&(generation, _)| generation == piece.generation);
        if live.is_none() && !piece.trusts(peer) {
            return None;
        }
        let slot = &mut piece.blocks[at as usize];
        match slot.state {
            State::Missing => piece.missing -= 1,
            State::Asked => {}
            State::Filling if live.is_some_and(|(_, second)| second) => {}
            _ => return None,
        }
        if slot.place == u32::MAX {
            slot.place = self.pool.take();
            piece.held += 1;
        }
        slot.copies += u8::from(live.is_none());
        slot.sender = peer;
        slot.state = State::Filling;
        Some(Ticket {
            key,
            generation: piece.generation,
            block: at,
            peer,
        })
    }

    /// Whether another peer was asked for this block too.
    pub fn repeated(&self, ticket: &Ticket) -> bool {
        self.pieces.get(&ticket.key).is_some_and(|piece| {
            piece.generation == ticket.generation && piece.blocks[ticket.block as usize].copies > 1
        })
    }

    /// Where the bytes of a block go, or nothing once the block is not wanted from this peer.
    pub fn buffer(&mut self, ticket: &Ticket) -> Option<&mut [u8]> {
        let piece = self.pieces.get(&ticket.key)?;
        let slot = piece.blocks[ticket.block as usize];
        let valid = piece.generation == ticket.generation
            && slot.state == State::Filling
            && slot.sender == ticket.peer;
        valid.then(|| self.pool.get_mut(slot.place))
    }

    /// All of a block is in its buffer.
    pub fn filled(&mut self, ticket: &Ticket) -> Filled {
        if self.buffer(ticket).is_none() {
            return Filled::Stale;
        }
        let Key { torrent, piece } = ticket.key;
        let span = self.span(ticket.key);
        let Some(entry) = self.pieces.get_mut(&ticket.key) else {
            return Filled::Stale;
        };
        let slot = &mut entry.blocks[ticket.block as usize];
        (slot.state, slot.copies) = (State::Here, 0);
        if let Some(trial) = &mut entry.trial {
            let start = u64::from(ticket.block) * u64::from(BLOCK);
            let length = (span.end - span.start - start).min(BLOCK.into()) as usize;
            let data = &self.pool.get(slot.place)[..length];
            // With nobody else to ask the suspects are asked again, but not forever.
            let few = trial.versions.len() < ATTEMPTS / 2 * entry.blocks.len();
            if trial.hear(ticket.block, ticket.peer, data) && few {
                let suspects = trial.suspects.clone();
                entry.purge(|peer| suspects.contains(&peer), &mut self.pool);
            }
        }
        // Hashed as it comes, while the data is still in the caches of the CPU.
        while let Some(slot) = entry.blocks.get(entry.hashed as usize) {
            if !matches!(slot.state, State::Here | State::Verified) {
                break;
            }
            let start = u64::from(entry.hashed) * u64::from(BLOCK);
            let length = (span.end - span.start - start).min(BLOCK.into()) as usize;
            entry.hasher.update(&self.pool.get(slot.place)[..length]);
            entry.hashed += 1;
        }
        let whole = entry.hashed == entry.len();
        let mut liars = Vec::new();
        if whole {
            let hash: [u8; 20] = std::mem::take(&mut entry.hasher).finalize().into();
            if hash != self.torrents[&torrent].info.pieces[piece as usize] {
                return Filled::Corrupt(piece, self.restart(ticket.key));
            }
            entry.open = false;
            entry.given = None;
            for slot in &mut entry.blocks {
                slot.state = State::Verified;
            }
            liars = entry.trial.take().map_or(liars, |trial| trial.liars());
        }
        let block = span.start + u64::from(ticket.block) * u64::from(BLOCK);
        for reader in &mut self.readers {
            if reader.torrent != torrent {
                continue;
            }
            let came = match whole {
                true => span.clone(),
                false => block..block + u64::from(BLOCK),
            };
            if came.contains(&reader.pos) {
                reader.wake();
            }
            if whole {
                reader.unchecked.retain(|&(index, ..)| index != piece);
            }
        }
        self.note(torrent, whole);
        match whole {
            true => Filled::Verified(piece, liars),
            false => Filled::Stored,
        }
    }

    /// Starts a wrong piece over and closes the readers that were given some of it. Returns who
    /// sent it.
    fn restart(&mut self, key: Key) -> Vec<PeerId> {
        let span = self.span(key);
        self.last += 1;
        let Some(piece) = self.pieces.get_mut(&key) else {
            return Vec::new();
        };
        let mut sent = BTreeMap::new();
        for slot in piece.blocks.iter().filter(|slot| slot.state == State::Here) {
            *sent.entry(slot.sender).or_insert(0) += 1;
        }
        let mut trial = match piece.trial.take() {
            Some(mut trial) => {
                // It was not enough to leave out who seemed to lie: one after another then.
                let most = sent.iter().filter(|&(&peer, _)| trial.only != Some(peer));
                trial.only = most.max_by_key(|&(_, count)| *count).map(|(&peer, _)| peer);
                trial
            }
            None => {
                let mut trial = Box::new(Trial {
                    seal: RandomState::new(),
                    versions: Vec::new(),
                    suspects: Vec::new(),
                    only: None,
                });
                let unchecked = |(slot, _): &(&Slot, u32)| slot.state == State::Here;
                for (slot, block) in piece.blocks.iter().zip(0..).filter(unchecked) {
                    let start = u64::from(block) * u64::from(BLOCK);
                    let length = (span.end - span.start - start).min(BLOCK.into()) as usize;
                    trial.hear(block, slot.sender, &self.pool.get(slot.place)[..length]);
                }
                trial
            }
        };
        if trial.versions.len() >= ATTEMPTS * piece.blocks.len() {
            trial.versions.clear();
        }
        for block in 0..piece.blocks.len() {
            piece.free(block, &mut self.pool);
        }
        for reader in &mut self.readers {
            let given = |&(index, generation, _): &(u32, u64, u32)| {
                (index, generation) == (key.piece, piece.generation)
            };
            if reader.torrent == key.torrent && reader.unchecked.iter().any(given) {
                reader.closed = true;
                reader.wake();
            }
        }
        *piece = Piece {
            given: piece.given,
            trial: Some(trial),
            ..Piece::new(self.last, piece.len())
        };
        sent.into_keys().collect()
    }

    /// Whether the reader may be given something now.
    pub fn has_ready(&self, id: ReaderId) -> bool {
        self.reader(id).is_some_and(|reader| {
            let block = reader.pos % self.piece_length(reader.torrent) / u64::from(BLOCK);
            let piece = self.pieces.get(&self.current(reader));
            piece.is_some_and(|piece| piece.may_give(&piece.blocks[block as usize]))
        })
    }

    /// Drops what a peer sent that was not checked yet: it has been caught sending wrong bytes.
    /// Readers that were given some of that are closed.
    pub fn distrust(&mut self, torrent: TorrentId, peer: PeerId) {
        // Some lie before it is known what the torrent consists of.
        if !self.torrents.contains_key(&torrent) {
            return;
        }
        let length = self.piece_length(torrent);
        for key in self.keys(torrent) {
            let Some(piece) = self.pieces.get_mut(&key) else {
                continue;
            };
            if !piece.open {
                let from = |slot: &Slot| slot.state == State::Here && slot.sender == peer;
                if piece.blocks.iter().any(from) {
                    self.evict(key);
                }
                continue;
            }
            if let Some(trial) = &mut piece.trial {
                trial.versions.retain(|&(_, sender, _)| sender != peer);
                trial.only = trial.only.filter(|&only| only != peer);
                trial.suspect();
            }
            let purged = piece.purge(|sender| sender == peer, &mut self.pool);
            self.shift.added |= !purged.is_empty();
            for reader in &mut self.readers {
                let end = match reader.pos / length == key.piece.into() {
                    true => (reader.pos % length).div_ceil(BLOCK.into()) as u32,
                    false => u32::MAX,
                };
                let wrong = |&(index, generation, from): &(u32, u64, u32)| {
                    let given = from..end;
                    (index, generation) == (key.piece, piece.generation)
                        && purged.iter().any(|block| given.contains(block))
                };
                if reader.torrent == torrent && reader.unchecked.iter().any(wrong) {
                    reader.closed = true;
                    reader.wake();
                }
            }
        }
    }

    /// Fills `out` with what the reader may be given now and says how many slices that is. What
    /// is not checked yet is given only when there is nothing checked to give.
    pub fn ready<'a>(&'a self, id: ReaderId, out: &mut [IoSlice<'a>; SLICES]) -> usize {
        let Some(reader) = self.reader(id).filter(|reader| reader.is_open()) else {
            return 0;
        };
        let length = self.piece_length(reader.torrent);
        let (mut pos, mut count, mut verified) = (reader.pos, 0, None);
        let mut key = self.current(reader);
        'pieces: while let Some(piece) = self.pieces.get(&key) {
            // The next piece may be shorter than where in it the reader would go on.
            if pos == reader.end {
                break;
            }
            let first = (pos % length / u64::from(BLOCK)) as usize;
            for slot in &piece.blocks[first..] {
                let state = slot.state;
                if count == SLICES
                    || pos == reader.end
                    || !piece.may_give(slot)
                    || *verified.get_or_insert(state) != state
                {
                    break 'pieces;
                }
                let start = (pos % length % u64::from(BLOCK)) as usize;
                let to_piece_end = length - pos % length;
                let size = (SLOT as u64 - start as u64)
                    .min(to_piece_end)
                    .min(reader.end - pos) as usize;
                out[count] = IoSlice::new(&self.pool.get(slot.place)[start..start + size]);
                count += 1;
                pos += size as u64;
            }
            if verified == Some(State::Here) {
                break;
            }
            key.piece += 1;
        }
        count
    }

    /// The reader has nothing to give and its client wants more.
    pub fn starve(&mut self, id: ReaderId, now: Instant) {
        if let Some(reader) = self.reader_mut(id) {
            reader.waiting.get_or_insert(now);
            reader.blocked = None;
        }
    }

    /// The client of the reader takes nothing now.
    pub fn block_reader(&mut self, id: ReaderId, now: Instant) {
        if let Some(reader) = self.reader_mut(id) {
            reader.blocked.get_or_insert(now);
            reader.waiting = None;
        }
    }

    /// The client took `count` bytes of what was ready. Says whether the windows are to be looked
    /// at again.
    pub fn advance(&mut self, id: ReaderId, count: u64) -> bool {
        let step = (self.limit() / 16).min(1 << 20);
        let index = (self.limit() / 16).min(INDEX);
        let Some(at) = self.readers.iter().position(|reader| reader.id == id) else {
            return false;
        };
        let key = self.current(&self.readers[at]);
        let length = self.piece_length(key.torrent);
        let reader = &mut self.readers[at];
        let block = (reader.pos % length / u64::from(BLOCK)) as usize;
        if let Some(piece) = self.pieces.get_mut(&key) {
            let life = (key.piece, piece.generation);
            let mut known = reader.unchecked.iter();
            if piece.blocks[block].state == State::Here
                && !known.any(|&(index, generation, _)| (index, generation) == life)
            {
                reader.unchecked.push((life.0, life.1, block as u32));
                self.last += 1;
                piece.given.get_or_insert(self.last);
            }
        }
        let from = reader.pos.max(reader.file_end.saturating_sub(index));
        reader.pos = (reader.pos + count).min(reader.end);
        reader.waiting = None;
        reader.blocked = None;
        let due = reader.pos - reader.planned >= step;
        if from < reader.pos {
            let read = from..reader.pos;
            if let Some(contents) = self.torrents.get_mut(&key.torrent) {
                let kept = &mut contents.index;
                let same = kept.end + index >= reader.file_end
                    && read.start <= kept.end
                    && kept.start <= read.end;
                let end = kept.end.max(read.end);
                *kept = match same {
                    true => kept.start.min(read.start).max(end.saturating_sub(index))..end,
                    false => read,
                };
            }
        }
        due
    }
}

#[cfg(test)]
impl Cache {
    /// Checks the books: the memory taken, and that every block waited for is one that as many
    /// peers owe by `requests`: how many do, by its torrent, piece, generation and offset.
    pub fn check(&self, requests: &BTreeMap<(TorrentId, u32, u64, u32), u8>) {
        let mut reserved = 0;
        for (key, piece) in &self.pieces {
            let count = |wanted: fn(&Slot) -> bool| {
                piece.blocks.iter().filter(|slot| wanted(slot)).count() as u32
            };
            assert_eq!(piece.held, count(|slot| slot.place != u32::MAX), "{key:?}");
            assert_eq!(
                piece.missing,
                count(|slot| slot.state == State::Missing),
                "{key:?}"
            );
            reserved += piece.reserved();
            for (slot, at) in piece.blocks.iter().zip(0..) {
                if matches!(slot.state, State::Asked | State::Filling) {
                    let owed = (key.torrent, key.piece, piece.generation, at * BLOCK);
                    assert_eq!(requests.get(&owed), Some(&slot.copies), "{owed:?}");
                }
            }
        }
        assert_eq!(self.reserved, reserved);
        assert!(reserved <= self.limit, "{reserved} slots of {}", self.limit);
        let held: u32 = self.pieces.values().map(|piece| piece.held).sum();
        assert_eq!(self.pool.taken(), held as usize);
        assert!(self.pool.slabs() <= (self.limit as usize).div_ceil(64));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::Wake;

    const TORRENT: TorrentId = 1;
    const PEER: PeerId = 5;

    /// Pieces of two blocks of zeros, and a cache for `limit` blocks.
    fn cache(pieces: u64, limit: usize) -> Cache {
        let length = pieces * 2 * u64::from(BLOCK);
        let info = Info {
            name: String::new(),
            length,
            piece_length: 2 * BLOCK,
            pieces: vec![Sha1::digest([0; 2 * SLOT]).into(); pieces as usize].into(),
            files: Vec::new(),
            private: false,
        };
        let mut cache = Cache::new(limit * SLOT);
        cache.insert(TORRENT, Rc::new(info));
        cache
    }

    fn open(cache: &mut Cache, block: u64) -> ReaderId {
        let end = cache.torrents[&TORRENT].info.length;
        let reader = cache.open(TORRENT, block * SLOT as u64..end, end);
        cache.starve(reader, Instant::now());
        cache.plan(Instant::now());
        reader
    }

    fn begin(cache: &mut Cache, index: u32, block: u32) -> Option<Ticket> {
        begin_from(cache, index, block, PEER)
    }

    fn begin_from(cache: &mut Cache, index: u32, block: u32, peer: PeerId) -> Option<Ticket> {
        let block = Block {
            index,
            begin: block * BLOCK,
            length: BLOCK,
        };
        cache.begin(TORRENT, &block, peer, None)
    }

    fn fill(cache: &mut Cache, index: u32, block: u32) -> Filled {
        let ticket = begin(cache, index, block).unwrap();
        cache.buffer(&ticket).unwrap().fill(0);
        cache.filled(&ticket)
    }

    fn ready(cache: &Cache, reader: ReaderId) -> usize {
        cache.ready(reader, &mut [IoSlice::new(&[]); SLICES])
    }

    /// Has the torrent of `cache` stored, all but the pieces `stored` still to be.
    fn pursue(cache: &mut Cache, stored: Range<usize>) {
        let info = Rc::clone(&cache.torrents[&TORRENT].info);
        let length = u64::from(info.piece_length);
        let units = (0..info.pieces.len() as u64).map(|at| at * length..(at + 1) * length);
        let mut saved = vec![false; info.pieces.len()];
        saved[stored].fill(true);
        let goal = Goal::new(&info, units.collect(), saved.clone(), saved);
        cache.pursue(TORRENT, goal);
        cache.plan(Instant::now());
    }

    fn held(cache: &Cache) -> Vec<u32> {
        cache.pieces(TORRENT).map(|piece| piece.index).collect()
    }

    #[test]
    fn pieces_to_be_stored_stay_until_they_are() {
        let mut cache = cache(100, 16);
        pursue(&mut cache, 0..0);
        assert_eq!(held(&cache), [0, 1, 2, 3], "half of the cache");
        for index in [0, 1] {
            fill(&mut cache, index, 0);
            fill(&mut cache, index, 1);
        }
        // The reader leaves a quarter to what is stored: the pieces that are here go first.
        let reader = open(&mut cache, 80);
        assert_eq!(held(&cache), [0, 1, 40, 41, 42, 43, 44, 45]);
        assert_eq!(cache.next_write(TORRENT), Ok(Some(0)));
        let bytes = cache.copy(TORRENT, 100..2 * SLOT as u64).unwrap();
        assert!(bytes.len() == 2 * SLOT - 100 && bytes.iter().all(|&byte| byte == 0));
        assert!(cache.copy(TORRENT, 0..5 * SLOT as u64).is_none());
        cache.written(TORRENT, 0, true);
        cache.set_readable(TORRENT, 0..1, true);
        cache.plan(Instant::now());
        assert!(!held(&cache).contains(&0) && held(&cache).contains(&1));
        assert_eq!(cache.next_write(TORRENT), Ok(Some(1)));
        // Nothing is held for a disk that takes nothing.
        cache.pause(TORRENT, true);
        cache.plan(Instant::now());
        assert_eq!(held(&cache), [40, 41, 42, 43, 44, 45, 46, 47]);
        assert!(cache.admitted(reader));
        cache.resize(SLOT);
        assert!(cache.next_write(TORRENT).is_err());
    }

    #[test]
    fn readers_of_what_is_stored_take_no_room() {
        let mut cache = cache(100, 16);
        pursue(&mut cache, 0..50);
        let before = held(&cache);
        let far = open(&mut cache, 0);
        assert_eq!(cache.stored(far), Some((TORRENT, 0..100 * SLOT as u64)));
        assert_eq!(held(&cache), before);
        // One that comes to the end of it soon finds more there.
        let near = open(&mut cache, 96);
        assert_eq!(
            cache.stored(near),
            Some((TORRENT, 96 * SLOT as u64..100 * SLOT as u64))
        );
        assert!(cache.admitted(far) && cache.admitted(near));
        assert_eq!(held(&cache), [50, 51, 52, 53, 54, 55, 56, 57]);
        // What turns out to be gone is waited for like anything else.
        cache.set_readable(TORRENT, 0..50, false);
        cache.plan(Instant::now());
        assert_eq!(cache.stored(far), None);
        assert!(held(&cache).contains(&0) && held(&cache).contains(&48));
    }

    #[test]
    fn who_waits_for_a_piece_is_told_that_it_is_stored() {
        struct Woken(AtomicBool);
        impl Wake for Woken {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        // A part of a file in S3 is stored, but not to be read before the others are.
        let mut cache = cache(100, 16);
        pursue(&mut cache, 0..0);
        let reader = open(&mut cache, 80);
        let woken = Arc::new(Woken(AtomicBool::new(false)));
        cache.watch(reader, &Waker::from(Arc::clone(&woken)));
        cache.set_readable(TORRENT, 0..40, true);
        assert!(!woken.0.load(Ordering::Relaxed));
        cache.set_readable(TORRENT, 40..100, true);
        assert!(woken.0.load(Ordering::Relaxed));
    }

    #[test]
    fn a_ticket_ends_with_the_life_of_its_piece() {
        let mut cache = cache(8, 2);
        let reader = open(&mut cache, 0);
        let old = begin(&mut cache, 0, 1).unwrap();
        assert!(cache.buffer(&old).is_some());
        cache.close(reader);
        let away = open(&mut cache, 8);
        assert!(cache.buffer(&old).is_none(), "the piece is gone");
        cache.close(away);
        open(&mut cache, 0);
        assert!(cache.buffer(&old).is_none(), "the piece is another");
        // Even the same block from the same peer is not the one that was cut off.
        let new = begin(&mut cache, 0, 1).unwrap();
        assert!(cache.buffer(&old).is_none());
        assert_eq!(cache.filled(&old), Filled::Stale);
        assert!(cache.buffer(&new).is_some());
        assert_eq!(cache.filled(&new), Filled::Stored);
    }

    #[test]
    fn unchecked_bytes_are_given_only_when_there_are_no_others() {
        let mut cache = cache(8, 8);
        let reader = open(&mut cache, 0);
        assert_eq!(fill(&mut cache, 1, 0), Filled::Stored);
        assert_eq!(ready(&cache, reader), 0);
        assert_eq!(fill(&mut cache, 0, 0), Filled::Stored);
        assert_eq!(ready(&cache, reader), 1, "the player waits for this");
        assert_eq!(fill(&mut cache, 0, 1), Filled::Verified(0, vec![]));
        assert_eq!(ready(&cache, reader), 2, "the next piece is not checked");
        cache.advance(reader, 2 * SLOT as u64);
        assert_eq!(ready(&cache, reader), 1);
        // Wrong bytes in the rest of the piece: who was given its start is told.
        cache.advance(reader, SLOT as u64);
        let other = open(&mut cache, 2);
        let ticket = begin(&mut cache, 1, 1).unwrap();
        cache.buffer(&ticket).unwrap().fill(1);
        assert_eq!(cache.filled(&ticket), Filled::Corrupt(1, vec![PEER]));
        assert!(cache.closed(reader) && !cache.closed(other));
        assert_eq!(ready(&cache, other), 0);
        // Nothing of the liar is given to anyone else either, nor is it waited for in vain.
        fill(&mut cache, 1, 1);
        fill(&mut cache, 2, 0);
        assert!(!cache.has_ready(other), "it was wrong before");
        cache.distrust(TORRENT, PEER);
        assert!(cache.plan(Instant::now()).added);
        assert_eq!(fill(&mut cache, 1, 1), Filled::Stored);
        assert_eq!(fill(&mut cache, 1, 0), Filled::Verified(1, vec![]));
        assert_eq!(fill(&mut cache, 2, 1), Filled::Stored);
        cache.distrust(TORRENT, PEER);
        assert_eq!(ready(&cache, other), 2);
        assert_eq!(fill(&mut cache, 2, 0), Filled::Stored, "the rest is gone");
    }

    #[test]
    fn a_reader_is_hungry_by_the_speed_it_has() {
        let mut cache = cache(8, 16);
        let reader = open(&mut cache, 0);
        for (piece, block) in (0..4).flat_map(|piece| [(piece, 0), (piece, 1)]) {
            fill(&mut cache, piece, block);
        }
        assert!(cache.hungry(TORRENT), "it is not known how fast it will be");
        for _ in 0..5 {
            for _ in 0..30 {
                cache.measure();
            }
            cache.advance(reader, SLOT as u64);
        }
        cache.measure();
        // At half a block a second three blocks are enough for six.
        assert!(!cache.hungry(TORRENT));
        cache.advance(reader, 2 * SLOT as u64);
        assert!(cache.hungry(TORRENT));
        let info = Rc::clone(&cache.torrents[&TORRENT].info);
        cache.insert(2, info);
        cache.close(reader);
        cache.open(2, 0..1, 1);
        cache.plan(Instant::now());
        assert!(cache.hungry(2) && !cache.hungry(TORRENT));
    }

    #[test]
    fn memory_goes_back_once_a_smaller_limit_lets_it() {
        let mut cache = cache(128, 256);
        open(&mut cache, 0);
        // Pieces next to each other are in different slabs.
        for piece in (0..32).flat_map(|first| (first..128).step_by(32)) {
            for block in 0..2 {
                fill(&mut cache, piece, block);
            }
        }
        cache.resize(64 * SLOT);
        assert_eq!((cache.pool.slabs(), cache.reserved), (4, 64));
        for piece in 8..32 {
            let torrent = TORRENT;
            cache.evict(Key { torrent, piece });
        }
        cache.measure();
        assert_eq!((cache.pool.slabs(), cache.reserved), (1, 16));
    }

    #[test]
    fn what_was_watched_is_kept_for_a_step_back() {
        // Pieces of two blocks: of sixteen blocks a quarter is for those passed.
        let mut cache = cache(32, 16);
        cache.ahead = 75;
        let reader = open(&mut cache, 0);
        let held =
            |cache: &Cache| -> Vec<u32> { cache.pieces.keys().map(|key| key.piece).collect() };
        assert_eq!(
            held(&cache),
            Vec::from_iter(0..8),
            "nothing is behind the start"
        );
        for piece in 0..12 {
            for block in 0..2 {
                fill(&mut cache, piece, block);
            }
            let block = cache.reader(reader).unwrap().pos + 2 * SLOT as u64;
            cache.reader_mut(reader).unwrap().pos = block;
            cache.plan(Instant::now());
        }
        assert_eq!(
            held(&cache),
            Vec::from_iter(10..18),
            "two behind, six ahead"
        );

        // Players step back by a new connection.
        cache.close(reader);
        let back = open(&mut cache, 20);
        assert_eq!(ready(&cache, back), 4, "the pieces passed are here");
        cache.close(back);
        // Nothing is behind a jump, so all of it is for what comes.
        let away = open(&mut cache, 40);
        assert_eq!(held(&cache), Vec::from_iter(20..28));
        cache.close(away);
    }

    #[test]
    fn a_window_by_time_follows_the_pace_of_the_player() {
        const MIB: u64 = 1 << 20;
        let mut cache = cache(8 << 10, 8 << 10);
        cache.time = Some(Time {
            ahead: 10,
            behind: 5,
        });
        let reader = open(&mut cache, 0);
        let fetch = |cache: &mut Cache| {
            let open = cache.pieces.iter().filter(|(_, piece)| piece.open);
            let open: Vec<u32> = open.map(|(key, _)| key.piece).collect();
            for piece in open {
                for block in 0..2 {
                    fill(cache, piece, block);
                }
            }
        };
        // In MiB around the reader.
        let around = |cache: &Cache| {
            let pos = (cache.reader(reader).unwrap().pos / MIB) as i64;
            let held = held(cache);
            let at = |piece: u32| i64::from(piece) / 32 - pos;
            (at(held[0]), at(held[held.len() - 1] + 1))
        };
        fetch(&mut cache);
        assert_eq!(around(&cache), (0, 64), "its pace is not known");
        for _ in 0..80 {
            cache.advance(reader, MIB);
            cache.block_reader(reader, Instant::now());
            cache.measure();
            cache.plan(Instant::now());
            fetch(&mut cache);
        }
        assert_eq!(around(&cache), (-5, 10));
        assert!(cache.pool.slabs() <= 17, "{}", cache.pool.slabs());

        // A pause is no slower pace.
        for _ in 0..2 * PAUSE {
            cache.measure();
        }
        cache.plan(Instant::now());
        assert_eq!(around(&cache), (-5, 10));

        // One that had to wait gets twice as much, once.
        for _ in 0..3 {
            cache.starve(reader, Instant::now());
            cache.measure();
        }
        cache.plan(Instant::now());
        assert_eq!(
            around(&cache),
            (-5, 25),
            "what was let go is not fetched again"
        );

        // Nothing is left of where it was, once another one has jumped away and settled.
        cache.close(reader);
        let away = open(&mut cache, 200 * 64);
        cache.block_reader(away, Instant::now());
        cache.measure();
        cache.plan(Instant::now());
        assert!(held(&cache)[0] >= 200 * 32);
    }

    #[test]
    fn a_torrent_nobody_reads_makes_room_for_another() {
        let mut cache = cache(8, 4);
        let reader = open(&mut cache, 0);
        for (piece, block) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            fill(&mut cache, piece, block);
        }
        cache.close(reader);
        let info = Rc::clone(&cache.torrents[&TORRENT].info);
        let end = info.length;
        cache.insert(2, info);
        assert_eq!(cache.pieces(TORRENT).count(), 2);
        let reader = cache.open(2, 0..end, end);
        cache.starve(reader, Instant::now());
        cache.plan(Instant::now());
        assert_eq!(
            cache.pieces(2).map(|piece| piece.index).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(cache.pieces(TORRENT).count(), 0);
        cache.remove(2);
        assert!(cache.closed(reader));
        assert_eq!((cache.pool.slabs(), cache.reserved), (0, 0));
    }
}

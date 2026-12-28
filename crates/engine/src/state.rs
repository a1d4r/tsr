//! What all tasks of the engine share: the torrents with their peers, and the cache. One thread
//! runs them all, and none holds the state while it waits.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{ErrorKind, IoSlice};
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tsr_wire::peer::Message;
use tsr_wire::torrent::Info;

use crate::address::Rules;
use crate::cache::{Cache, PeerId, Shift, TorrentId};
use crate::schedule::{MAX_SPARE, Order, Peers, Swarm};
use crate::transport::Transport;
use crate::{InfoHash, announce, peer};

/// Connections to peers for one torrent, those being made included.
const MAX_PEERS: usize = 50;
/// Addresses remembered for one torrent.
const MAX_ADDRESSES: usize = 500;
/// A torrent nobody reads or asks about is closed after this long.
const UNUSED: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(100);
/// Ticks in a second.
const SECOND: u32 = 10;

pub struct Shared {
    pub state: RefCell<State>,
    /// What peers send is read here first, if it is not the rest of a block.
    pub scratch: RefCell<Box<[u8]>>,
    pub peer_id: [u8; 20],
    /// The port told to trackers. Nothing listens there yet.
    pub port: u16,
    pub loopback: bool,
    /// A torrent was opened: the clock has to run.
    opened: Notify,
}

pub struct State {
    pub cache: Cache,
    pub torrents: BTreeMap<TorrentId, Torrent>,
    last_torrent: TorrentId,
    last_peer: PeerId,
    last_attempt: u64,
    ticks: u32,
}

pub struct Torrent {
    pub hash: InfoHash,
    pub info: Rc<Info>,
    /// How the scheduler sees the peers connected, and their connections.
    pub peers: Peers,
    pub links: BTreeMap<PeerId, Link>,
    pub addresses: BTreeMap<SocketAddr, Address>,
    pub trackers: Vec<String>,
    /// Bytes of blocks received since the start of the program.
    pub downloaded: u64,
    /// Bytes per second.
    pub rate: u64,
    /// The tasks of the trackers, while the torrent is open.
    announcing: Vec<AbortHandle>,
    pub open: bool,
    used: Instant,
    turn: usize,
    orders: Vec<Order>,
    spare: u32,
}

pub struct Link {
    pub address: SocketAddr,
    pub transport: Rc<Transport>,
    /// Messages not sent yet.
    pub out: Vec<u8>,
    /// There is something in `out` that the socket did not take.
    pub stuck: Rc<Notify>,
    task: Option<AbortHandle>,
}

pub struct Address {
    task: Option<AbortHandle>,
    /// Which attempt the task is.
    attempt: u64,
    /// Attempts since the peer last sent a block.
    failures: u32,
    next: Instant,
    banned: bool,
}

impl Shared {
    pub fn new(cache: usize, loopback: bool) -> Rc<Shared> {
        let mut peer_id = *b"-TS0010-            ";
        for byte in &mut peer_id[8..] {
            *byte = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-."
                [random() as usize % 64];
        }
        Rc::new(Shared {
            state: RefCell::new(State {
                cache: Cache::new(cache),
                torrents: BTreeMap::new(),
                last_torrent: 0,
                last_peer: 0,
                last_attempt: 0,
                ticks: 0,
            }),
            scratch: RefCell::new(vec![0; peer::SCRATCH].into_boxed_slice()),
            peer_id,
            port: 49152 + (random() % 16384) as u16,
            loopback,
            opened: Notify::new(),
        })
    }

    /// Runs the clock while a torrent is open.
    pub async fn run(self: Rc<Shared>) {
        loop {
            while self
                .state
                .borrow()
                .torrents
                .values()
                .any(|torrent| torrent.open)
            {
                tokio::time::sleep(TICK).await;
                self.tick(Instant::now());
            }
            self.opened.notified().await;
        }
    }

    fn tick(self: &Rc<Shared>, now: Instant) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        state.ticks = state.ticks.wrapping_add(1);
        if state.cache.crowded() {
            state.plan(now);
        }
        let mut unused = Vec::new();
        for (&id, torrent) in &mut state.torrents {
            if !torrent.open {
                continue;
            }
            if state.cache.readers(id).next().is_some() {
                torrent.used = now;
            } else if now.saturating_duration_since(torrent.used) > UNUSED {
                unused.push(id);
                continue;
            }
            for peer in torrent.swarm(id, &mut state.cache, now).tick() {
                torrent.disconnect(id, peer, &mut state.cache, now);
            }
            if state.ticks.is_multiple_of(SECOND) {
                let rates = torrent
                    .peers
                    .values_mut()
                    .map(|peer| u64::from(peer.measure()));
                torrent.rate = rates.sum();
            }
            torrent.send();
            self.connect(torrent, id, &mut state.last_attempt, now);
        }
        if state.ticks.is_multiple_of(SECOND) {
            state.cache.measure();
        }
        for id in unused {
            self.close(state, id);
        }
    }

    /// Opens a torrent, or keeps it open.
    pub fn open(self: &Rc<Shared>, state: &mut State, id: TorrentId, now: Instant) {
        let Some(torrent) = state.torrents.get_mut(&id) else {
            return;
        };
        torrent.used = now;
        if std::mem::replace(&mut torrent.open, true) {
            return;
        }
        state.cache.insert(id, Rc::clone(&torrent.info));
        for url in &torrent.trackers {
            let task = announce::run(Rc::clone(self), id, url.clone());
            torrent
                .announcing
                .push(tokio::task::spawn_local(task).abort_handle());
        }
        self.connect(torrent, id, &mut state.last_attempt, now);
        self.opened.notify_one();
    }

    /// Leaves the peers and frees the memory of a torrent. It can be opened again.
    pub fn close(self: &Rc<Shared>, state: &mut State, id: TorrentId) {
        let Some(torrent) = state.torrents.get_mut(&id) else {
            return;
        };
        if !std::mem::replace(&mut torrent.open, false) {
            return;
        }
        state.cache.remove(id);
        torrent.links.clear();
        torrent.peers.clear();
        torrent.rate = 0;
        for task in torrent.announcing.drain(..) {
            task.abort();
        }
        for address in torrent.addresses.values_mut() {
            if let Some(task) = address.task.take() {
                task.abort();
            }
            address.failures = 0;
        }
        for url in &torrent.trackers {
            let farewell = announce::stop(Rc::clone(self), torrent.announce(self), url.clone());
            tokio::task::spawn_local(farewell);
        }
    }

    /// Adds addresses of peers and connects to them as far as there is room.
    pub fn found(
        self: &Rc<Shared>,
        id: TorrentId,
        peers: impl IntoIterator<Item = SocketAddr>,
        private: bool,
    ) {
        let now = Instant::now();
        let rules = Rules {
            private,
            loopback: self.loopback,
        };
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let Some(torrent) = state.torrents.get_mut(&id) else {
            return;
        };
        for peer in peers {
            let allowed = peer.port() != 0 && rules.allow(peer.ip());
            if allowed && torrent.addresses.len() < MAX_ADDRESSES {
                torrent.addresses.entry(peer).or_insert(Address {
                    task: None,
                    attempt: 0,
                    failures: 0,
                    next: now,
                    banned: false,
                });
            }
        }
        if torrent.open {
            self.connect(torrent, id, &mut state.last_attempt, now);
        }
    }

    /// Connects to more peers, those that failed least first.
    fn connect(
        self: &Rc<Shared>,
        torrent: &mut Torrent,
        id: TorrentId,
        attempts: &mut u64,
        now: Instant,
    ) {
        let busy = torrent.busy();
        if busy >= MAX_PEERS {
            return;
        }
        let mut idle: Vec<_> = torrent
            .addresses
            .iter_mut()
            .filter(|(_, address)| address.task.is_none() && !address.banned && address.next <= now)
            .collect();
        idle.sort_by_key(|(_, address)| address.failures);
        for (&peer, address) in idle.into_iter().take(MAX_PEERS - busy) {
            *attempts += 1;
            address.attempt = *attempts;
            let task = peer::run(Rc::clone(self), id, peer, *attempts);
            address.task = Some(tokio::task::spawn_local(task).abort_handle());
        }
    }
}

impl State {
    pub fn add(&mut self, hash: InfoHash, info: Info, trackers: Vec<String>) -> TorrentId {
        self.last_torrent += 1;
        let torrent = Torrent {
            hash,
            info: Rc::new(info),
            peers: Peers::new(),
            links: BTreeMap::new(),
            addresses: BTreeMap::new(),
            trackers,
            downloaded: 0,
            rate: 0,
            announcing: Vec::new(),
            open: false,
            used: Instant::now(),
            turn: 0,
            orders: Vec::new(),
            spare: MAX_SPARE,
        };
        self.torrents.insert(self.last_torrent, torrent);
        self.last_torrent
    }

    pub fn find(&self, hash: &InfoHash) -> Option<TorrentId> {
        let mut torrents = self.torrents.iter();
        torrents
            .find(|(_, torrent)| torrent.hash == *hash)
            .map(|(&id, _)| id)
    }

    /// Looks at the windows again: a reader has come, gone or moved.
    pub fn plan(&mut self, now: Instant) {
        let shift = self.cache.plan(now);
        self.shifted(shift, now);
    }

    pub fn shifted(&mut self, shift: Shift, now: Instant) {
        if shift == Shift::default() {
            return;
        }
        for (&id, torrent) in &mut self.torrents {
            if !torrent.open {
                continue;
            }
            let mut swarm = torrent.swarm(id, &mut self.cache, now);
            if shift.dropped {
                swarm.cancel();
            }
            swarm.fill_all();
            torrent.send();
        }
    }

    /// Adds a connected peer.
    pub fn join(
        &mut self,
        id: TorrentId,
        address: SocketAddr,
        link: Rc<Transport>,
    ) -> Option<PeerId> {
        let torrent = self.torrents.get_mut(&id).filter(|torrent| torrent.open)?;
        self.last_peer = self.last_peer.wrapping_add(1);
        torrent.peers.insert(self.last_peer, Default::default());
        let link = Link {
            address,
            transport: link,
            out: Vec::new(),
            stuck: Rc::new(Notify::new()),
            task: torrent
                .addresses
                .get(&address)
                .and_then(|address| address.task.clone()),
        };
        torrent.links.insert(self.last_peer, link);
        Some(self.last_peer)
    }

    /// The connection to an address is over, or was never made.
    pub fn leave(
        &mut self,
        id: TorrentId,
        address: SocketAddr,
        attempt: u64,
        peer: Option<PeerId>,
        now: Instant,
    ) {
        let Some(torrent) = self.torrents.get_mut(&id) else {
            return;
        };
        if let Some(peer) = peer.filter(|peer| torrent.links.remove(peer).is_some()) {
            torrent.swarm(id, &mut self.cache, now).leave(peer);
        }
        let entry = torrent.addresses.get_mut(&address);
        // A task that was told to stop may leave when the address has another already.
        if let Some(entry) = entry.filter(|entry| entry.attempt == attempt) {
            entry.task = None;
            entry.next = now + Duration::from_secs(1 << entry.failures.min(9));
            entry.failures += 1;
        }
    }
}

impl Torrent {
    pub fn swarm<'a>(&'a mut self, id: TorrentId, cache: &'a mut Cache, now: Instant) -> Swarm<'a> {
        Swarm {
            torrent: id,
            peers: &mut self.peers,
            cache,
            turn: &mut self.turn,
            orders: &mut self.orders,
            spare: &mut self.spare,
            now,
        }
    }

    /// How many peers are connected or being connected to.
    pub fn busy(&self) -> usize {
        let addresses = self.addresses.values();
        addresses.filter(|address| address.task.is_some()).count()
    }

    /// The peer sent a block: its address is worth coming back to.
    pub fn worked(&mut self, peer: PeerId) {
        let link = self.links.get(&peer).map(|link| link.address);
        if let Some(address) = link.and_then(|address| self.addresses.get_mut(&address)) {
            address.failures = 0;
        }
    }

    /// Leaves a peer that sent wrong bytes, for good.
    pub fn ban(&mut self, id: TorrentId, peer: PeerId, cache: &mut Cache, now: Instant) {
        let link = self.links.get(&peer).map(|link| link.address);
        if let Some(address) = link.and_then(|address| self.addresses.get_mut(&address)) {
            address.banned = true;
        }
        self.disconnect(id, peer, cache, now);
        cache.distrust(id, peer);
    }

    /// Leaves a peer. Its task ends only when it waits next, and until then has no peer to act for.
    fn disconnect(&mut self, id: TorrentId, peer: PeerId, cache: &mut Cache, now: Instant) {
        if let Some(link) = self.links.remove(&peer) {
            self.swarm(id, cache, now).leave(peer);
            if let Some(task) = link.task {
                task.abort();
            }
        }
    }

    /// Sends what the scheduler ordered. Without waiting: what does not fit is left to the task
    /// of the peer.
    pub fn send(&mut self) {
        for order in self.orders.drain(..) {
            let (peer, message) = match order {
                Order::Request(peer, block) => (peer, Message::Request(block)),
                Order::Cancel(peer, block) => (peer, Message::Cancel(block)),
            };
            if let Some(link) = self.links.get_mut(&peer) {
                message.encode(&mut link.out);
            }
        }
        for link in self.links.values_mut().filter(|link| !link.out.is_empty()) {
            if !link.flush() {
                link.stuck.notify_one();
            }
        }
    }
}

impl Link {
    /// Whether everything was sent. An error is left to the reading side, which gets it too.
    pub fn flush(&mut self) -> bool {
        while !self.out.is_empty() {
            match self
                .transport
                .try_write_vectored(&[IoSlice::new(&self.out)])
            {
                Ok(count) => {
                    self.out.drain(..count);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return false,
                Err(_) => self.out.clear(),
            }
        }
        true
    }
}

/// A number nobody can guess: the keys of a new hash map are such.
fn random() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(0)
}

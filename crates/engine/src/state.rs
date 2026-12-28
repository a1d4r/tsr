//! What all tasks of the engine share: the torrents with their peers, and the cache. One thread
//! runs them all, and none holds the state while it waits.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::rc::Rc;
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tsr_utp::Endpoint;
use tsr_wire::peer::Message;
use tsr_wire::torrent::Info;

use crate::address::Rules;
use crate::cache::{Cache, PeerId, Shift, TorrentId};
use crate::connect::Way;
use crate::schedule::{MAX_SPARE, Order, Peer, Peers, Swarm};
use crate::transport::Transport;
use crate::{InfoHash, announce, peer};

/// Connections to peers for one torrent, those being made included.
const MAX_PEERS: usize = 50;
/// Addresses remembered for one torrent.
const MAX_ADDRESSES: usize = 500;
/// Attempts at addresses that do not answer are put off for up to 2 to the power of this seconds,
/// or of the other while a reader needs data and nobody sends any.
const BACKOFF: u32 = 9;
const HURRY: u32 = 3;
/// How long to stay away from a peer that let us in and sent nothing.
const REST: Duration = Duration::from_secs(60);
/// A peer that chokes us for this long gives its place to an address not tried yet.
const CHOKED: Duration = Duration::from_secs(60);
/// A torrent nobody reads or asks about is closed after this long.
const UNUSED: Duration = Duration::from_secs(30);
/// What the connections of a uTP socket may hold together.
const UTP_MEMORY: usize = 4 << 20;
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
    /// The uTP sockets for IPv4 and IPv6, while a torrent is open.
    utp: RefCell<[Option<Rc<Endpoint>>; 2]>,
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
    /// How much of `out` is ready for the socket.
    sealed: usize,
    /// There is something in `out` that the socket did not take.
    pub stuck: Rc<Notify>,
    task: Option<AbortHandle>,
}

/// Who told of an address, the most useful first: few of those from public trackers answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[allow(dead_code, reason = "the DHT, PEX and retrackers are not asked yet")]
pub enum Source {
    Tracker,
    Dht,
    Pex,
    Retracker,
}

pub struct Address {
    /// The same for every connection, so that a peer found out later cannot have escaped by a new
    /// one.
    id: PeerId,
    source: Source,
    /// How it was reached the last time.
    pub way: Option<Way>,
    task: Option<AbortHandle>,
    /// Which attempt the task is.
    attempt: u64,
    /// Attempts since the peer last let us in.
    failures: u32,
    /// It has sent a block over the last connection.
    worked: bool,
    /// When the last attempt ended, and when the next is due.
    ended: Instant,
    next: Instant,
    banned: bool,
}

impl Address {
    fn is_due(&self, hurry: bool, now: Instant) -> bool {
        let soon = Duration::from_secs(1 << self.failures.clamp(1, HURRY));
        let due = self.next <= now || hurry && self.ended + soon <= now;
        due && self.task.is_none() && !self.banned
    }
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
            utp: RefCell::default(),
            opened: Notify::new(),
        })
    }

    /// The uTP socket for a family of addresses.
    pub fn utp(&self, v6: bool) -> io::Result<Rc<Endpoint>> {
        let mut sockets = self.utp.borrow_mut();
        let socket = &mut sockets[usize::from(v6)];
        if let Some(socket) = socket {
            return Ok(Rc::clone(socket));
        }
        let any: IpAddr = match v6 {
            true => Ipv6Addr::UNSPECIFIED.into(),
            false => Ipv4Addr::UNSPECIFIED.into(),
        };
        let bound = std::net::UdpSocket::bind((any, 0))?;
        bound.set_nonblocking(true)?;
        let endpoint = Rc::new(Endpoint::new(UdpSocket::from_std(bound)?, UTP_MEMORY));
        *socket = Some(Rc::clone(&endpoint));
        Ok(endpoint)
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
            let mut gone = torrent.swarm(id, &mut state.cache, now).tick();
            gone.extend(torrent.useless(now));
            for peer in gone {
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
            // Nobody was asked for what is needed, and nobody can be.
            let hurry = torrent.peers.values().all(|peer| peer.choked) && state.cache.lacks(id);
            self.connect(torrent, id, &mut state.last_attempt, hurry, now);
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
        self.connect(torrent, id, &mut state.last_attempt, false, now);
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
            address.next = Instant::now();
        }
        for url in &torrent.trackers {
            let farewell = announce::stop(Rc::clone(self), torrent.announce(self), url.clone());
            tokio::task::spawn_local(farewell);
        }
        if !state.torrents.values().any(|torrent| torrent.open) {
            self.utp.take();
        }
    }

    /// Adds addresses of peers and connects to them as far as there is room.
    pub fn found(
        self: &Rc<Shared>,
        id: TorrentId,
        peers: impl IntoIterator<Item = SocketAddr>,
        source: Source,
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
            if peer.port() == 0 || !rules.allow(peer.ip()) {
                continue;
            }
            if let Some(known) = torrent.addresses.get_mut(&peer) {
                known.source = known.source.min(source);
            } else if torrent.has_room_for(source) {
                state.last_peer = state.last_peer.wrapping_add(1);
                let address = Address {
                    id: state.last_peer,
                    source,
                    way: None,
                    task: None,
                    attempt: 0,
                    failures: 0,
                    worked: false,
                    ended: now,
                    next: now,
                    banned: false,
                };
                torrent.addresses.insert(peer, address);
            }
        }
        if torrent.open {
            self.connect(torrent, id, &mut state.last_attempt, false, now);
        }
    }

    /// Connects to more peers, those that failed least first. In a `hurry` those that failed are
    /// not left alone for long.
    fn connect(
        self: &Rc<Shared>,
        torrent: &mut Torrent,
        id: TorrentId,
        attempts: &mut u64,
        hurry: bool,
        now: Instant,
    ) {
        let busy = torrent.busy();
        if busy >= MAX_PEERS {
            return;
        }
        let mut idle: Vec<_> = torrent
            .addresses
            .iter_mut()
            .filter(|(_, address)| address.is_due(hurry, now))
            .collect();
        idle.sort_by_key(|(_, address)| (address.failures, address.source));
        for (&peer, address) in idle.into_iter().take(MAX_PEERS - busy) {
            *attempts += 1;
            address.attempt = *attempts;
            let task = peer::run(Rc::clone(self), id, peer, address.way, *attempts);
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
            if shift.dropped || shift.jumped {
                swarm.cancel(shift.jumped);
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
        way: Way,
        link: Rc<Transport>,
    ) -> Option<PeerId> {
        let torrent = self.torrents.get_mut(&id).filter(|torrent| torrent.open)?;
        let entry = torrent.addresses.get_mut(&address)?;
        (entry.failures, entry.worked, entry.way) = (0, false, Some(way));
        let peer = entry.id;
        torrent.peers.insert(peer, Default::default());
        let link = Link {
            address,
            transport: link,
            out: Vec::new(),
            sealed: 0,
            stuck: Rc::new(Notify::new()),
            task: entry.task.clone(),
        };
        torrent.links.insert(peer, link);
        Some(peer)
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
        let entry = torrent.addresses.get_mut(&address);
        // A task that was told to stop may leave when the address has another already.
        let Some(entry) = entry.filter(|entry| entry.attempt == attempt) else {
            return;
        };
        entry.task = None;
        entry.ended = now;
        entry.next = now
            + match peer {
                Some(_) if entry.worked => Duration::from_secs(1),
                Some(_) => REST,
                None => Duration::from_secs(1 << entry.failures.min(BACKOFF)),
            };
        if peer.is_none() {
            entry.failures += 1;
            entry.way = None;
        }
        if let Some(peer) = peer.filter(|peer| torrent.links.remove(peer).is_some()) {
            torrent.swarm(id, &mut self.cache, now).leave(peer);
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
            address.worked = true;
        }
    }

    /// Makes room for another address if there is one not more promising.
    fn has_room_for(&mut self, source: Source) -> bool {
        if self.addresses.len() < MAX_ADDRESSES {
            return true;
        }
        let idle = self
            .addresses
            .iter()
            .filter(|(_, address)| address.task.is_none());
        let rank = |(_, address): &(&SocketAddr, &Address)| {
            (!address.banned, address.failures, address.source)
        };
        let worst = idle.max_by_key(rank);
        let Some((&worst, address)) = worst else {
            return false;
        };
        let better = !address.banned && (address.failures, address.source) < (0, source);
        !better && self.addresses.remove(&worst).is_some()
    }

    /// The peers to leave because they have choked us for long and addresses not tried yet wait
    /// for their places.
    fn useless(&self, now: Instant) -> Vec<PeerId> {
        let choked = |(&id, peer): (&PeerId, &Peer)| (peer.choked_for(now), id);
        let mut useless: Vec<_> = self.peers.iter().map(choked).collect();
        useless.retain(|&(time, _)| time >= CHOKED);
        if useless.is_empty() {
            return Vec::new();
        }
        let addresses = self.addresses.values();
        let new = addresses.filter(|address| address.failures == 0 && address.is_due(false, now));
        let wanted = (self.busy() + new.count()).saturating_sub(MAX_PEERS);
        useless.sort_unstable_by(|a, b| b.cmp(a));
        useless.into_iter().take(wanted).map(|(_, id)| id).collect()
    }

    /// Leaves a peer that sent wrong bytes, for good.
    pub fn ban(&mut self, id: TorrentId, peer: PeerId, cache: &mut Cache, now: Instant) {
        let mut addresses = self.addresses.values_mut();
        if let Some(address) = addresses.find(|address| address.id == peer) {
            address.banned = true;
        }
        self.disconnect(id, peer, cache, now);
        cache.distrust(id, peer);
    }

    /// Leaves a peer: it was no good, and others go before it from now on. Its task ends only when
    /// it waits next, and until then has no peer to act for.
    fn disconnect(&mut self, id: TorrentId, peer: PeerId, cache: &mut Cache, now: Instant) {
        if let Some(link) = self.links.remove(&peer) {
            if let Some(address) = self.addresses.get_mut(&link.address) {
                (address.failures, address.worked) = (1, false);
            }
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
        self.transport.seal(&mut self.out[self.sealed..]);
        self.sealed = self.out.len();
        while !self.out.is_empty() {
            match self.transport.try_write(&self.out) {
                Ok(count) => {
                    self.out.drain(..count);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => self.out.clear(),
            }
        }
        self.sealed = self.out.len();
        self.out.is_empty()
    }
}

/// A number nobody can guess: the keys of a new hash map are such.
pub fn random() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn torrent() -> (Rc<Shared>, TorrentId) {
        let info = Info {
            name: String::new(),
            length: 1,
            piece_length: 1,
            pieces: vec![[0; 20]].into(),
            files: Vec::new(),
            private: false,
        };
        let shared = Shared::new(1 << 20, true);
        let id = shared.state.borrow_mut().add([0; 20], info, Vec::new());
        (shared, id)
    }

    fn address(at: usize) -> SocketAddr {
        ([8, 8, (at >> 8) as u8, at as u8], 1).into()
    }

    #[test]
    fn better_addresses_take_the_places_of_worse() {
        let (shared, id) = torrent();
        let found = |addresses: std::ops::Range<usize>, source| {
            shared.found(id, addresses.map(address), source, false);
        };
        found(0..20, Source::Dht);
        found(20..MAX_ADDRESSES, Source::Retracker);
        let now = Instant::now();
        for at in 0..10 {
            let mut state = shared.state.borrow_mut();
            state.leave(id, address(at), 0, None, now);
        }
        let known = |at| {
            let state = shared.state.borrow();
            state.torrents[&id].addresses.contains_key(&address(at))
        };
        // First go those that failed, whoever told of them, then those of the retrackers.
        found(1000..1010, Source::Pex);
        assert!((1000..1010).all(known) && !(0..10).any(known));
        assert!((10..MAX_ADDRESSES).all(known));
        found(2000..2600, Source::Dht);
        assert!((10..20).all(known) && !(20..MAX_ADDRESSES).any(known));
        // One that was banned is not forgotten for the sake of another.
        let mut state = shared.state.borrow_mut();
        let torrent = state.torrents.get_mut(&id).unwrap();
        assert_eq!(torrent.addresses.len(), MAX_ADDRESSES);
        torrent.addresses.get_mut(&address(10)).unwrap().banned = true;
        drop(state);
        found(3000..4000, Source::Tracker);
        assert!(known(10) && !known(11));
    }

    #[test]
    fn peers_that_choke_for_long_make_room() {
        let (shared, id) = torrent();
        shared.found(id, (0..MAX_PEERS + 1).map(address), Source::Dht, false);
        let mut state = shared.state.borrow_mut();
        let State {
            torrents, cache, ..
        } = &mut *state;
        let torrent = torrents.get_mut(&id).unwrap();
        let now = Instant::now();
        torrent.peers.insert(7, Peer::default());
        torrent.swarm(id, cache, now).tick();
        torrent.peers.insert(3, Peer::default());
        torrent.swarm(id, cache, now + CHOKED / 2).tick();
        assert_eq!(torrent.useless(now + CHOKED / 2), []);
        // There is one address more than places.
        assert_eq!(torrent.useless(now + CHOKED * 2), [7]);
        torrent.swarm(id, cache, now + CHOKED).unchoke(7);
        assert_eq!(torrent.useless(now + CHOKED * 2), [3]);
        torrent.addresses.pop_first();
        assert_eq!(torrent.useless(now + CHOKED * 2), []);
    }
}

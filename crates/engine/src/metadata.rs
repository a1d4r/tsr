//! Getting the info dictionary a magnet link names from peers, several at a time. No I/O: whom to
//! ask for what comes out as orders.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use tsr_wire::metadata::Assembler;
use tsr_wire::torrent::MAX_SIZE;

use crate::InfoHash;
use crate::cache::PeerId;

/// The most pieces asked of a peer at a time.
const DEPTH: usize = 8;
/// The most peers asked for the same piece: a request cannot be taken back.
const COPIES: usize = 4;
/// A peer that sends nothing for this long is not counted on, and is asked again after the other.
const SILENCE: Duration = Duration::from_secs(3);
const REST: Duration = Duration::from_secs(15);
/// Peers may lie about the size, so each size named gets a dictionary of its own, up to this much
/// in all.
const MAX_HELD: usize = 3 * MAX_SIZE;

pub struct Metadata {
    hash: InfoHash,
    /// Those that say they have it.
    peers: BTreeMap<PeerId, Peer>,
    drafts: BTreeMap<u32, Draft>,
    /// Pieces to ask peers for.
    pub orders: Vec<(PeerId, u32)>,
}

struct Peer {
    size: u32,
    asked: Vec<u32>,
    /// When it last sent a piece, or began to owe one.
    heard: Instant,
    idle: bool,
}

struct Draft {
    assembler: Assembler,
    senders: BTreeSet<PeerId>,
    /// It came out wrong once. From then on all of it is taken from one peer at a time, so that
    /// it is known who lies.
    doubted: bool,
}

/// What a piece has led to.
#[derive(Debug, PartialEq, Eq)]
pub enum Arrived {
    More,
    /// All of the dictionary, checked against the hash.
    Whole(Vec<u8>),
    /// This peer made it up.
    Liar(PeerId),
}

impl Metadata {
    pub fn new(hash: InfoHash) -> Metadata {
        Metadata {
            hash,
            peers: BTreeMap::new(),
            drafts: BTreeMap::new(),
            orders: Vec::new(),
        }
    }

    /// How many peers say they have it.
    pub fn peers(&self) -> usize {
        self.peers.len()
    }

    /// The pieces of the dictionary that have come, of how many: of the size furthest along.
    pub fn progress(&self) -> Option<(usize, usize)> {
        let drafts = self.drafts.values();
        let progress = drafts.map(|draft| draft.assembler.progress());
        progress.max_by_key(|&(have, all)| have * 1000 / all.max(1))
    }

    /// Whether some peer is expected to send it.
    pub fn is_coming(&self) -> bool {
        let mut peers = self.peers.values();
        peers.any(|peer| !peer.idle && self.drafts.contains_key(&peer.size))
    }

    /// A peer says it has a dictionary of `size` bytes.
    pub fn offer(&mut self, id: PeerId, size: u32, now: Instant) {
        if let Entry::Vacant(entry) = self.peers.entry(id) {
            entry.insert(Peer {
                size,
                asked: Vec::new(),
                heard: now,
                idle: false,
            });
            self.fill(now);
        }
    }

    pub fn leave(&mut self, id: PeerId, now: Instant) {
        if self.peers.remove(&id).is_some() {
            self.fill(now);
        }
    }

    /// The peer refuses to send a piece.
    pub fn refuse(&mut self, id: PeerId, now: Instant) {
        if let Some(peer) = self
            .peers
            .get_mut(&id)
            .filter(|peer| !peer.asked.is_empty())
        {
            peer.asked.clear();
            (peer.idle, peer.heard) = (true, now);
            self.fill(now);
        }
    }

    pub fn arrived(
        &mut self,
        id: PeerId,
        piece: u32,
        total_size: u32,
        data: &[u8],
        now: Instant,
    ) -> Arrived {
        let Some(peer) = self.peers.get_mut(&id) else {
            return Arrived::More;
        };
        let Some(at) = peer.asked.iter().position(|&asked| asked == piece) else {
            return Arrived::More;
        };
        peer.asked.swap_remove(at);
        (peer.idle, peer.heard) = (false, now);
        let size = peer.size;
        let mut whole = false;
        if let Some(draft) = self.drafts.get_mut(&size)
            && (!draft.doubted || draft.senders.contains(&id))
        {
            draft.senders.insert(id);
            match draft.assembler.add(piece, total_size, data) {
                Ok(done) => whole = done,
                Err(_) => return Arrived::Liar(id),
            }
        }
        if whole && let Some(draft) = self.drafts.remove(&size) {
            if let Ok(bytes) = draft.assembler.finish() {
                return Arrived::Whole(bytes);
            }
            if draft.senders.len() == 1 {
                return Arrived::Liar(id);
            }
            self.begin(size, true);
        }
        self.fill(now);
        Arrived::More
    }

    /// To be called ten times a second.
    pub fn tick(&mut self, now: Instant) {
        let mut changed = false;
        for peer in self.peers.values_mut() {
            let silence = now.saturating_duration_since(peer.heard);
            if peer.idle && silence > REST {
                peer.asked.clear();
                (peer.idle, peer.heard, changed) = (false, now, true);
            } else if !peer.idle && !peer.asked.is_empty() && silence > SILENCE {
                (peer.idle, changed) = (true, true);
            }
        }
        if changed {
            self.fill(now);
        }
    }

    fn begin(&mut self, size: u32, doubted: bool) {
        let wanted = |peers: &BTreeMap<PeerId, Peer>, size| {
            peers.values().any(|peer| peer.size == size && !peer.idle)
        };
        let held = |drafts: &BTreeMap<u32, Draft>| drafts.keys().sum::<u32>() + size;
        if held(&self.drafts) as usize > MAX_HELD {
            self.drafts.retain(|&size, _| wanted(&self.peers, size));
        }
        // Few dictionaries are large, and a large one made up keeps out many others.
        while held(&self.drafts) as usize > MAX_HELD
            && let Some(largest) = self.drafts.last_entry()
            && *largest.key() > size
        {
            largest.remove();
        }
        if held(&self.drafts) as usize <= MAX_HELD
            && let Ok(assembler) = Assembler::new(self.hash, size)
        {
            let senders = BTreeSet::new();
            let draft = Draft {
                assembler,
                senders,
                doubted,
            };
            self.drafts.insert(size, draft);
        }
    }

    /// Asks everyone who has room, for the pieces fewest were asked for.
    fn fill(&mut self, now: Instant) {
        let new = |peer: &&Peer| !peer.idle && !self.drafts.contains_key(&peer.size);
        let new: BTreeSet<_> = self
            .peers
            .values()
            .filter(new)
            .map(|peer| peer.size)
            .collect();
        for size in new {
            self.begin(size, false);
        }
        for (&size, draft) in &mut self.drafts {
            let peers = self.peers.iter_mut();
            let mut willing: Vec<_> = peers
                .filter(|(_, peer)| peer.size == size && !peer.idle)
                .collect();
            if draft.doubted {
                if !willing.iter().any(|(id, _)| draft.senders.contains(id))
                    && let Some((id, _)) = willing.first()
                    && let Ok(assembler) = Assembler::new(self.hash, size)
                {
                    draft.assembler = assembler;
                    draft.senders = BTreeSet::from([**id]);
                }
                willing.retain(|(id, _)| draft.senders.contains(id));
            }
            let mut copies: BTreeMap<u32, usize> =
                draft.assembler.missing().map(|piece| (piece, 0)).collect();
            for piece in willing.iter().flat_map(|(_, peer)| &peer.asked) {
                if let Some(count) = copies.get_mut(piece) {
                    *count += 1;
                }
            }
            let mut asked = true;
            while asked {
                asked = false;
                for (id, peer) in &mut willing {
                    let new = |piece: &u32| !peer.asked.contains(piece);
                    let next = copies
                        .iter_mut()
                        .filter(|(piece, count)| **count < COPIES && new(piece))
                        .min_by_key(|(_, count)| **count);
                    if let Some((&piece, count)) = next.filter(|_| peer.asked.len() < DEPTH) {
                        if peer.asked.is_empty() {
                            peer.heard = now;
                        }
                        *count += 1;
                        peer.asked.push(piece);
                        self.orders.push((**id, piece));
                        asked = true;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsr_wire::metadata::{Message, PIECE};
    use tsr_wire::torrent::info_hash;

    /// Answers all orders, those of liars with other bytes, until something comes of it.
    fn serve(metadata: &mut Metadata, info: &[u8], liars: &[PeerId], now: Instant) -> Arrived {
        for _ in 0..1000 {
            if metadata.orders.is_empty() {
                return Arrived::More;
            }
            for (id, piece) in std::mem::take(&mut metadata.orders) {
                let Message::Data { data, .. } = Message::answer(info, piece) else {
                    panic!("piece {piece} was asked for");
                };
                let mut data = data.to_vec();
                data[0] ^= u8::from(liars.contains(&id));
                match metadata.arrived(id, piece, info.len() as u32, &data, now) {
                    Arrived::More => {}
                    arrived => return arrived,
                }
            }
        }
        panic!("it never ends");
    }

    fn info() -> Vec<u8> {
        (0..20 * PIECE as u32 + 7).map(|at| at as u8).collect()
    }

    #[test]
    fn pieces_are_shared_out_and_few_are_asked_twice() {
        let (info, now) = (info(), Instant::now());
        let mut metadata = Metadata::new(info_hash(&info));
        metadata.offer(1, info.len() as u32, now);
        metadata.offer(2, info.len() as u32, now);
        let asked: BTreeSet<_> = metadata.orders.iter().map(|&(_, piece)| piece).collect();
        assert_eq!((metadata.orders.len(), asked.len()), (2 * DEPTH, 2 * DEPTH));
        for id in 3..40 {
            metadata.offer(id, info.len() as u32, now);
        }
        assert_eq!(metadata.orders.len(), 21 * COPIES);
        assert_eq!(serve(&mut metadata, &info, &[], now), Arrived::Whole(info));
    }

    #[test]
    fn liars_are_found_one_by_one() {
        let (info, now) = (info(), Instant::now());
        let size = info.len() as u32;
        let mut metadata = Metadata::new(info_hash(&info));
        for id in 1..=4 {
            metadata.offer(id, size, now);
        }
        // These name sizes of their own and hold up nobody.
        for id in 5..=9 {
            metadata.offer(id, MAX_SIZE as u32 - id, now);
        }
        let held: u32 = metadata.drafts.keys().sum();
        assert!(held as usize <= MAX_HELD);
        metadata.orders.retain(|&(id, _)| id < 5);
        let mut found = BTreeSet::new();
        loop {
            match serve(&mut metadata, &info, &[1, 2, 3], now) {
                Arrived::Liar(id) => {
                    found.insert(id);
                    metadata.orders.retain(|&(other, _)| other != id);
                    metadata.leave(id, now);
                }
                arrived => {
                    assert_eq!(arrived, Arrived::Whole(info));
                    break;
                }
            }
        }
        assert!(found.is_subset(&BTreeSet::from([1, 2, 3])), "{found:?}");
    }

    #[test]
    fn silent_peers_are_not_waited_for() {
        let (info, now) = (info(), Instant::now());
        let size = info.len() as u32;
        let mut metadata = Metadata::new(info_hash(&info));
        for id in 1..=COPIES as PeerId {
            metadata.offer(id, size, now);
        }
        metadata.orders.clear();
        let late = now + SILENCE * 2;
        metadata.tick(late);
        assert!(!metadata.is_coming());
        metadata.offer(9, size, late);
        let arrived = serve(&mut metadata, &info, &[], late);
        assert_eq!(arrived, Arrived::Whole(info.clone()));
        // Those that refuse are asked again later.
        let mut metadata = Metadata::new(info_hash(&info));
        metadata.offer(9, size, now);
        metadata.refuse(9, now);
        metadata.orders.clear();
        assert!(!metadata.is_coming());
        metadata.tick(now + REST * 2);
        assert!(metadata.is_coming() && !metadata.orders.is_empty());
    }

    #[test]
    fn made_up_sizes_do_not_hold_up_the_real_one() {
        let (info, mut now) = (info(), Instant::now());
        let size = info.len() as u32;
        let mut metadata = Metadata::new(info_hash(&info));
        for id in 1..=3 {
            metadata.offer(id, MAX_SIZE as u32 - id, now);
        }
        // Slow, but never silent: they always have another piece to send.
        let mut owed: BTreeMap<_, _> = (1..=3).map(|id| (id, 0)).collect();
        metadata.orders.clear();
        metadata.offer(9, size, now);
        for _ in 0..60 {
            now += SILENCE / 2;
            for (&id, piece) in &mut owed {
                let data = [0; PIECE];
                metadata.arrived(id, *piece, MAX_SIZE as u32 - id, &data, now);
                *piece += 1;
            }
            metadata.tick(now);
        }
        assert!(
            metadata.orders.iter().any(|&(id, _)| id == 9),
            "the one that tells the truth was not asked for a minute and a half"
        );
    }
}

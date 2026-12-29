//! Memory for blocks: slots of 16 KiB in slabs of 1 MiB. Slabs are large enough for the system
//! allocator to map each on its own, so an unused one goes back to the system at once.

pub const SLOT: usize = 16 << 10;
const SLOTS: usize = 64;
/// For so many seconds a slab has to be spare before it goes back: to have it again costs a fault
/// for every page of it.
const SPARE: u32 = 10;

struct Slab {
    data: Box<[u8]>,
    /// A bit for every free slot.
    free: u64,
}

#[derive(Default)]
pub struct Pool {
    slabs: Vec<Option<Slab>>,
    /// Slabs before this one are full or released.
    first: usize,
    /// The fewest slabs with nothing in them within the last seconds, and how many those were.
    spare: usize,
    seconds: u32,
}

impl Pool {
    pub fn take(&mut self) -> u32 {
        let found = (self.first..self.slabs.len())
            .find(|&at| self.slabs[at].as_ref().is_some_and(|slab| slab.free != 0));
        let at = found.unwrap_or_else(|| {
            let hole = self.slabs.iter().position(Option::is_none);
            let at = hole.unwrap_or_else(|| {
                self.slabs.push(None);
                self.slabs.len() - 1
            });
            self.slabs[at] = Some(Slab {
                data: vec![0; SLOTS * SLOT].into_boxed_slice(),
                free: u64::MAX,
            });
            at
        });
        self.first = at;
        let slab = self.slabs[at].as_mut().expect("the slab was just found");
        let bit = slab.free.trailing_zeros();
        slab.free &= slab.free - 1;
        at as u32 * SLOTS as u32 + bit
    }

    pub fn give(&mut self, slot: u32) {
        let (at, bit) = split(slot);
        let slab = self.slabs[at].as_mut().expect("a taken slot has a slab");
        debug_assert_eq!(slab.free >> bit & 1, 0, "slot {slot} is given back twice");
        slab.free |= 1 << bit;
        self.first = self.first.min(at);
    }

    pub fn get(&self, slot: u32) -> &[u8] {
        let (at, bit) = split(slot);
        let slab = self.slabs[at].as_ref().expect("a taken slot has a slab");
        &slab.data[bit * SLOT..][..SLOT]
    }

    pub fn get_mut(&mut self, slot: u32) -> &mut [u8] {
        let (at, bit) = split(slot);
        let slab = self.slabs[at].as_mut().expect("a taken slot has a slab");
        &mut slab.data[bit * SLOT..][..SLOT]
    }

    /// Returns the slabs with nothing in them to the system.
    pub fn trim(&mut self) {
        self.release(usize::MAX);
    }

    /// Returns those that were spare for long. To be called once in every second.
    pub fn settle(&mut self) {
        let empty = self.slabs.iter().flatten();
        let empty = empty.filter(|slab| slab.free == u64::MAX).count();
        self.spare = match self.seconds {
            0 => empty,
            _ => self.spare.min(empty),
        };
        self.seconds += 1;
        if self.seconds == SPARE {
            self.seconds = 0;
            self.release(self.spare);
        }
    }

    /// Returns at most so many slabs, the last ones first.
    fn release(&mut self, most: usize) {
        let empty =
            |slab: &&mut Option<Slab>| slab.as_ref().is_some_and(|slab| slab.free == u64::MAX);
        for slab in self.slabs.iter_mut().rev().filter(empty).take(most) {
            *slab = None;
        }
        while self.slabs.last().is_some_and(Option::is_none) {
            self.slabs.pop();
        }
        self.first = 0;
    }

    #[cfg(test)]
    pub fn taken(&self) -> usize {
        let taken = |slab: &Slab| slab.free.count_zeros() as usize;
        self.slabs.iter().flatten().map(taken).sum()
    }

    pub fn slabs(&self) -> usize {
        self.slabs.iter().flatten().count()
    }
}

fn split(slot: u32) -> (usize, usize) {
    (slot as usize / SLOTS, slot as usize % SLOTS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_do_not_overlap_and_empty_slabs_are_released() {
        let mut pool = Pool::default();
        let slots: Vec<u32> = (0..200).map(|_| pool.take()).collect();
        for &slot in &slots {
            pool.get_mut(slot).fill(slot as u8);
        }
        for &slot in &slots {
            assert!(pool.get(slot).iter().all(|&byte| byte == slot as u8));
        }
        assert_eq!(pool.slabs(), 4);
        for &slot in &slots[..128] {
            pool.give(slot);
        }
        pool.trim();
        assert_eq!((pool.slabs(), pool.taken()), (2, 72));
        assert!(
            pool.get(slots[150])
                .iter()
                .all(|&byte| byte == slots[150] as u8)
        );
        // Room left in a slab is used before a new one is asked for.
        for _ in 0..56 {
            pool.take();
        }
        assert_eq!(pool.slabs(), 2);
        pool.take();
        assert_eq!((pool.slabs(), pool.taken()), (3, 129));
    }

    #[test]
    fn only_slabs_spare_for_long_are_released() {
        let mut pool = Pool::default();
        let slots: Vec<u32> = (0..4 * SLOTS).map(|_| pool.take()).collect();
        for &slot in &slots[SLOTS..] {
            pool.give(slot);
        }
        for second in 0..SPARE {
            assert_eq!(pool.slabs(), 4);
            // For a moment two of the three are needed.
            let again: Vec<u32> = match second {
                5 => (0..2 * SLOTS).map(|_| pool.take()).collect(),
                _ => Vec::new(),
            };
            pool.settle();
            again.into_iter().for_each(|slot| pool.give(slot));
        }
        assert_eq!(pool.slabs(), 3);
        for _ in 0..SPARE {
            pool.settle();
        }
        assert_eq!((pool.slabs(), pool.taken()), (1, SLOTS));
    }
}

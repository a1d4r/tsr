//! A limit of bytes per second for all torrents together.

use crate::state::SECOND;

pub struct Quota {
    /// Bytes per second.
    limit: Option<u64>,
    /// Below zero after a block that was larger than what was left.
    left: i64,
}

impl Quota {
    pub fn new(limit: Option<u64>) -> Quota {
        let left = limit.map_or(i64::MAX, |_| 0);
        Quota { limit, left }
    }

    /// Whether anything is let through at all.
    pub fn is_open(&self) -> bool {
        self.limit != Some(0)
    }

    pub fn is_limited(&self) -> bool {
        self.limit.is_some()
    }

    /// Nothing more until the next tick.
    pub fn is_spent(&self) -> bool {
        self.left <= 0
    }

    pub fn spend(&mut self, bytes: u32) {
        self.left -= i64::from(bytes);
    }

    /// Adds what is let through in the time of a tick. It is not put by for later.
    pub fn refill(&mut self) {
        if let Some(limit) = self.limit {
            let share = i64::try_from(limit / u64::from(SECOND)).unwrap_or(i64::MAX);
            self.left = self.left.saturating_add(share).min(share);
        }
    }
}

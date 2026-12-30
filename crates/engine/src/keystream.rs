//! RC4 made ahead by another thread, if the owner wants that. No processor has instructions for it,
//! and on a small one it takes several times as long as the hash of the same data. The keystream
//! does not depend on the data, so the thread that serves the peers is left with an XOR.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;

use tsr_wire::mse::{self, Rc4};

/// How much of a keystream is made at once.
const PART: usize = 32 << 10;
/// How many parts of it are ready or ordered. A fast peer sends in bursts, and what is longer than
/// this is left to the thread that serves the peers.
const PARTS: usize = 8;
/// How many keystreams are made ahead at once: together they take no more than 16 MiB.
const STREAMS: usize = (16 << 20) / (PART * (PARTS + 1));

/// The thread that makes keystreams. There is none until it is turned on.
#[derive(Default)]
pub struct Maker {
    orders: RefCell<Option<Sender<Order>>>,
    streams: Cell<usize>,
}

/// A part to be made of a keystream, if its connection is still there, and memory for it.
struct Order {
    source: Weak<Mutex<Source>>,
    bytes: Vec<u8>,
}

/// The cipher where all that was made of a keystream ends. Whoever goes on with it holds the lock
/// until that is done: so nothing is made twice.
struct Source {
    rc4: Rc4,
    to: Sender<Vec<u8>>,
}

impl Maker {
    /// Turned off, what was ordered is still made.
    pub fn turn(&self, on: bool) {
        let mut orders = self.orders.borrow_mut();
        if !on {
            *orders = None;
        } else if orders.is_none() {
            let (sender, receiver) = channel();
            // Without a thread it all goes on as if turned off.
            let started = thread::Builder::new()
                .name("rc4".into())
                .spawn(move || make(&receiver));
            *orders = started.ok().map(|_| sender);
        }
    }

    fn is_on(&self) -> bool {
        self.orders.borrow().is_some()
    }

    fn order(&self, source: &Arc<Mutex<Source>>, bytes: Vec<u8>) -> bool {
        let source = Arc::downgrade(source);
        let orders = self.orders.borrow();
        let sent = orders.as_ref().map(|to| to.send(Order { source, bytes }));
        sent.is_some_and(|sent| sent.is_ok())
    }
}

fn make(orders: &Receiver<Order>) {
    for Order { source, mut bytes } in orders {
        let Some(source) = source.upgrade() else {
            continue;
        };
        bytes.clear();
        bytes.resize(PART, 0);
        let mut source = lock(&source);
        source.rc4.apply(&mut bytes);
        // The connection may be gone since.
        let _ = source.to.send(bytes);
    }
}

fn lock(source: &Mutex<Source>) -> MutexGuard<'_, Source> {
    source.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The two directions of an encrypted stream.
pub struct Cipher {
    pub send: Keystream,
    pub receive: Keystream,
}

impl Cipher {
    pub fn new(cipher: mse::Cipher, maker: &Rc<Maker>) -> Cipher {
        Cipher {
            send: Keystream::new(cipher.send, maker),
            receive: Keystream::new(cipher.receive, maker),
        }
    }
}

/// One direction of an encrypted stream.
pub struct Keystream {
    maker: Rc<Maker>,
    source: Arc<Mutex<Source>>,
    parts: Receiver<Vec<u8>>,
    /// How many are in `parts` or to come there.
    ordered: usize,
    /// The part in use, and how much of it is used up.
    part: Vec<u8>,
    used: usize,
    /// How much went through while nothing was made ahead: most peers never send much.
    passed: usize,
    /// It is one of [`Maker::streams`].
    counted: bool,
}

impl Keystream {
    fn new(rc4: Rc4, maker: &Rc<Maker>) -> Keystream {
        let (to, parts) = channel();
        Keystream {
            maker: Rc::clone(maker),
            source: Arc::new(Mutex::new(Source { rc4, to })),
            parts,
            ordered: 0,
            part: Vec::new(),
            used: 0,
            passed: 0,
            counted: false,
        }
    }

    /// Encrypts or decrypts the next bytes of the stream in place.
    pub fn apply(&mut self, data: &mut [u8]) {
        let mut data = data;
        loop {
            let ready = &self.part[self.used..];
            let (now, later) = data.split_at_mut(ready.len().min(data.len()));
            for (byte, key) in now.iter_mut().zip(ready) {
                *byte ^= key;
            }
            self.used += now.len();
            data = later;
            if data.is_empty() {
                break;
            }
            if self.next() {
                continue;
            }
            let source = Arc::clone(&self.source);
            let mut source = lock(&source);
            // It may have been made while this waited for the lock.
            if self.next() {
                continue;
            }
            source.rc4.apply(data);
            self.passed = self.passed.saturating_add(data.len());
            break;
        }
        self.order();
    }

    /// Goes on to the next part, if it is there.
    fn next(&mut self) -> bool {
        let Ok(part) = self.parts.try_recv() else {
            return false;
        };
        self.ordered -= 1;
        let old = std::mem::replace(&mut self.part, part);
        self.used = 0;
        if self.maker.order(&self.source, old) {
            self.ordered += 1;
        }
        true
    }

    /// Begins to have it made ahead, or ends that.
    fn order(&mut self) {
        let on = self.maker.is_on();
        if !self.counted && on && self.passed >= PART * PARTS && self.maker.streams.get() < STREAMS
        {
            self.count(true);
        }
        if self.counted && on {
            while self.ordered < PARTS && self.maker.order(&self.source, Vec::new()) {
                self.ordered += 1;
            }
        } else if self.counted && self.ordered == 0 && self.used == self.part.len() {
            (self.part, self.used) = (Vec::new(), 0);
            self.count(false);
        }
    }

    fn count(&mut self, counted: bool) {
        let streams = self.maker.streams.get();
        self.maker.streams.set(match counted {
            true => streams + 1,
            false => streams - 1,
        });
        (self.counted, self.passed) = (counted, 0);
    }
}

impl Drop for Keystream {
    fn drop(&mut self) {
        if self.counted {
            self.count(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const KEY: [u8; 20] = [7; 20];

    fn expected(length: usize) -> Vec<u8> {
        let mut bytes = vec![0; length];
        Rc4::new(&KEY).apply(&mut bytes);
        bytes
    }

    #[test]
    fn it_is_the_same_stream_at_any_pace_and_when_turned_on_and_off() {
        let expected = expected(60 * PART);
        // The last asks for more at once than is ever ready.
        for (length, pause) in [(1000, 0), (16_397, 0), (16_397, 1), (10 * PART, 1)] {
            let maker = Rc::new(Maker::default());
            let mut stream = Keystream::new(Rc4::new(&KEY), &maker);
            let mut made = vec![0; expected.len()];
            let mut done = 0;
            for part in made.chunks_mut(length) {
                // On for two thirds of the time.
                maker.turn(done / (7 * PART) % 3 > 0);
                stream.apply(part);
                done += part.len();
                thread::sleep(Duration::from_millis(pause));
            }
            assert!(made == expected, "{length} {pause}");
        }
    }

    #[test]
    fn what_is_made_ahead_is_bounded_and_given_back() {
        let maker = Rc::new(Maker::default());
        maker.turn(true);
        let start = || {
            let mut stream = Keystream::new(Rc4::new(&KEY), &maker);
            stream.apply(&mut [0; 1000]);
            assert_eq!(
                stream.ordered, 0,
                "for a peer that has sent next to nothing"
            );
            stream.apply(&mut vec![0; PARTS * PART]);
            stream
        };
        let mut streams: Vec<_> = (0..STREAMS + 2).map(|_| start()).collect();
        let ahead = streams.iter().filter(|stream| stream.ordered == PARTS);
        assert_eq!((ahead.count(), maker.streams.get()), (STREAMS, STREAMS));
        streams.truncate(STREAMS - 1);
        assert_eq!(start().ordered, PARTS);
        assert_eq!(maker.streams.get(), STREAMS - 1);

        maker.turn(false);
        for stream in &mut streams {
            while stream.counted {
                stream.apply(&mut vec![0; PART]);
            }
            assert_eq!((stream.ordered, stream.part.capacity()), (0, 0));
        }
        assert_eq!(maker.streams.get(), 0);
    }
}

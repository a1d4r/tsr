//! Two connections over a model of a network, in virtual time: whatever it loses, repeats and
//! reorders, the bytes arrive, in good time and without too many datagrams.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io::{ErrorKind, IoSlice, IoSliceMut};

use tsr_utp::Micros;
use tsr_utp::connection::{Connection, MAX_LIMIT, MIN_LIMIT, PACKET};
use tsr_utp::packet::{self, Kind};

const MIB: u64 = 1 << 20;
const MILLIS: Micros = 1000;
const SECOND: Micros = 1_000_000;

/// xorshift64*.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn percent(&mut self, percent: f64) -> bool {
        ((self.next() >> 11) as f64) < percent / 100.0 * (1u64 << 53) as f64
    }
}

#[derive(Clone, Copy)]
struct Link {
    /// One way.
    delay: Micros,
    /// How much longer a datagram may take, which reorders them.
    jitter: Micros,
    loss: f64,
    copies: f64,
    /// Bytes a second, and how long the queue before the link may get.
    rate: u64,
    queue: Micros,
    /// Nothing passes in this time.
    down: (Micros, Micros),
}

const CLEAN: Link = Link {
    delay: 25 * MILLIS,
    jitter: 0,
    loss: 0.0,
    copies: 0.0,
    rate: 100_000_000,
    queue: 200 * MILLIS,
    down: (0, 0),
};

/// What the owner of a connection does: writes `total` bytes, reads and checks what comes.
struct Owner {
    connection: Connection,
    total: u64,
    written: u64,
    read: u64,
    ended: bool,
    error: Option<ErrorKind>,
    sent: u64,
    bytes: u64,
}

/// When it arrives, its number, by whom it was sent, the datagram.
type Wire = (Micros, u64, usize, Vec<u8>);

struct Network {
    link: Link,
    random: Random,
    now: Micros,
    owners: [Owner; 2],
    wires: BinaryHeap<Reverse<Wire>>,
    count: u64,
    busy: [Micros; 2],
    longest_queue: Micros,
    pattern: Vec<u8>,
    /// The second owner does not read in this time.
    asleep: (Micros, Micros),
}

impl Network {
    /// The first owner connects, the second accepts.
    fn new(link: Link, seed: u64, seqs: [u16; 2], totals: [u64; 2]) -> Network {
        let mut random = Random(seed);
        let mut near = Connection::connect(random.next() as u16, seqs[0], 0);
        let mut syn = Vec::new();
        near.flush(0, &mut |datagram| {
            syn = datagram.to_vec();
            true
        });
        let far = Connection::accept(&packet::parse(&syn).unwrap().header, seqs[1], 0);
        let owner = |connection, total| Owner {
            connection,
            total,
            written: 0,
            read: 0,
            ended: false,
            error: None,
            sent: 0,
            bytes: 0,
        };
        // A prime length, so that no two packets nearby carry the same.
        let pattern = (0..1_000_003)
            .map(|_| (random.next() >> 32) as u8)
            .collect();
        Network {
            link,
            random,
            now: 0,
            owners: [owner(near, totals[0]), owner(far, totals[1])],
            wires: BinaryHeap::new(),
            count: 0,
            busy: [0; 2],
            longest_queue: 0,
            pattern,
            asleep: (0, 0),
        }
    }

    fn carry(&mut self, by: usize, datagram: Vec<u8>) {
        let packet = packet::parse(&datagram).unwrap();
        let open = packet.header.window as usize >= PACKET;
        assert!(open || packet.sack.is_none(), "no window to fill the gap");
        let link = self.link;
        let starts = self.busy[by].max(self.now);
        let waits = starts - self.now;
        let down = (link.down.0..link.down.1).contains(&self.now);
        if down || waits > link.queue || self.random.percent(link.loss) {
            return;
        }
        self.longest_queue = self.longest_queue.max(waits);
        self.busy[by] = starts + datagram.len() as u64 * SECOND / link.rate;
        for _ in 0..1 + u32::from(self.random.percent(link.copies)) {
            let extra = self.random.next() % (link.jitter + 1);
            self.count += 1;
            let at = self.busy[by] + link.delay + extra;
            let wire = (at, self.count, by, datagram.clone());
            self.wires.push(Reverse(wire));
        }
    }

    /// Lets an owner read and write all it can, then sends what its connection has to send.
    fn serve(&mut self, who: usize) {
        let (now, pattern) = (self.now, &self.pattern);
        let owner = &mut self.owners[who];
        let asleep = who == 1 && (self.asleep.0..self.asleep.1).contains(&now);
        let at = |offset: u64| (offset % pattern.len() as u64) as usize;
        let mut buffer = [0; 40_000];
        while !asleep && !owner.ended && owner.connection.is_readable() {
            let (one, two) = buffer.split_at_mut(777);
            let mut bufs = [IoSliceMut::new(one), IoSliceMut::new(two)];
            match owner.connection.read(&mut bufs) {
                Ok(0) => owner.ended = true,
                Ok(n) => {
                    let mut read = &buffer[..n];
                    while !read.is_empty() {
                        let expected = &pattern[at(owner.read)..];
                        let n = read.len().min(expected.len());
                        assert!(read[..n] == expected[..n], "wrong bytes at {}", owner.read);
                        owner.read += n as u64;
                        read = &read[n..];
                    }
                }
                Err(error) => {
                    owner.error = Some(error.kind());
                    break;
                }
            }
        }
        while owner.connection.is_connected() && !owner.connection.is_finishing() {
            let left = owner.total - owner.written;
            if left == 0 {
                owner.connection.shutdown();
                break;
            }
            let data = &pattern[at(owner.written)..];
            let data = &data[..data.len().min(left as usize).min(50_000)];
            match owner.connection.write(&[IoSlice::new(data)]) {
                Ok(n) => owner.written += n as u64,
                Err(_) => break,
            }
        }
        assert!(owner.connection.held() <= 2 * MAX_LIMIT);
        let mut out = Vec::new();
        owner.connection.flush(now, &mut |datagram| {
            out.push(datagram.to_vec());
            true
        });
        owner.sent += out.len() as u64;
        owner.bytes += out.iter().map(|d| d.len() as u64).sum::<u64>();
        for datagram in out {
            self.carry(who, datagram);
        }
    }

    /// Goes to the next event; `false` when there will be none.
    fn step(&mut self) -> bool {
        let timeouts = [0, 1].map(|who| self.owners[who].connection.timeout());
        let arrival = self.wires.peek().map(|Reverse(wire)| wire.0);
        let woken = Some(self.asleep.1).filter(|at| *at > self.now);
        let next = timeouts.into_iter().chain([arrival, woken]).flatten().min();
        let Some(next) = next else {
            return false;
        };
        self.now = self.now.max(next);
        while let Some(Reverse(wire)) = self.wires.peek()
            && wire.0 <= self.now
        {
            let Some(Reverse((_, _, by, datagram))) = self.wires.pop() else {
                break;
            };
            let packet = packet::parse(&datagram).unwrap();
            let connection = &mut self.owners[1 - by].connection;
            if packet.header.kind == Kind::Syn {
                assert_eq!(packet.header.id.wrapping_add(1), connection.id());
            } else {
                assert_eq!(packet.header.id, connection.id());
            }
            connection.receive(&packet, self.now);
        }
        for who in [0, 1] {
            self.owners[who].connection.expire(self.now);
            self.serve(who);
        }
        true
    }

    fn done(&self) -> bool {
        self.owners
            .iter()
            .all(|o| o.ended && o.connection.is_done())
    }

    /// Runs until everything is delivered both ways.
    fn deliver(&mut self, limit: Micros, what: &str) {
        self.serve(0);
        self.serve(1);
        while !self.done() {
            assert!(self.step(), "{what}: nothing more happens");
            let read = [0, 1].map(|who| self.owners[who].read);
            assert!(self.now < limit, "{what}: only {read:?} read by {limit} us");
            let errors = [0, 1].map(|who| self.owners[who].error);
            assert_eq!(
                errors,
                [None, None],
                "{what}, {read:?} read, {} us",
                self.now
            );
        }
        for who in [0, 1] {
            let (owner, other) = (&self.owners[who], &self.owners[1 - who]);
            assert_eq!(owner.read, other.total, "{what}");
        }
    }
}

/// Prints what a run took: `REPORT=1 cargo test -p tsr-utp --test network -- --nocapture`.
fn report(name: &str, network: &Network) {
    if std::env::var_os("REPORT").is_some() {
        let [a, b] = &network.owners;
        eprintln!(
            "{name}: {:.2} s, {:.2} MB/s, queue {} ms, sent {} and {} datagrams, {} and {} bytes",
            network.now as f64 / 1e6,
            (a.total + b.total) as f64 / network.now as f64,
            network.longest_queue / MILLIS,
            a.sent,
            b.sent,
            a.bytes,
            b.bytes,
        );
    }
}

#[test]
fn bytes_arrive_through_any_network() {
    for (at, (loss, jitter, copies)) in [
        (0.0, 0, 0.0),
        (0.0, 30 * MILLIS, 0.0),
        (0.1, 0, 0.0),
        (1.0, 0, 0.0),
        (1.0, 5 * MILLIS, 1.0),
        (5.0, 0, 0.0),
        (5.0, 30 * MILLIS, 5.0),
    ]
    .into_iter()
    .enumerate()
    {
        let link = Link {
            loss,
            jitter,
            copies,
            ..CLEAN
        };
        let seed = 0x7475_7470 + at as u64;
        let what = format!("loss {loss} %, jitter {jitter} us, copies {copies} %, seed {seed}");
        // The numbers wrap soon after the start.
        let mut network = Network::new(link, seed, [65530, 65000], [2 * MIB, 16 * MIB]);
        // The far side gets more in flight than this side takes.
        network.owners[1]
            .connection
            .set_limit(MIN_LIMIT * (1 + at % 2 * 15));
        network.deliver(120 * SECOND, &what);
        report(&what, &network);
        let sent = network.owners[1].bytes;
        assert!(
            sent < 18 * MIB,
            "{what}: {sent} bytes sent for {}",
            16 * MIB
        );
    }
}

#[test]
fn numbers_wrap_in_a_long_stream() {
    let link = Link {
        delay: 5 * MILLIS,
        ..CLEAN
    };
    let mut network = Network::new(link, 1, [0, 1], [0, 96 * MIB]);
    network.deliver(30 * SECOND, "96 MiB");
    report("96 MiB", &network);
    let [near, far] = &network.owners;
    assert!(far.sent > 1 << 16, "only {} datagrams", far.sent);
    // What makes receiving cheap: one acknowledgment tells of many packets.
    assert!(near.sent * 8 < far.sent, "{} acknowledgments", near.sent);
}

/// LEDBAT fills a slow link and still keeps the queue before it short, whatever the queue may
/// hold.
#[test]
fn the_queue_before_a_slow_link_stays_short() {
    let link = Link {
        rate: 1_250_000,
        queue: 2 * SECOND,
        ..CLEAN
    };
    let mut network = Network::new(link, 1, [0, 1], [0, 32 * MIB]);
    network.deliver(32 * SECOND, "a slow link");
    report("a slow link", &network);
    let queue = network.longest_queue / MILLIS;
    assert!(queue < 200, "the queue grew to {queue} ms");
}

#[test]
fn a_connection_outlives_an_outage_and_ends_after_a_long_one() {
    let link = Link {
        down: (SECOND, 6 * SECOND),
        ..CLEAN
    };
    let mut network = Network::new(link, 1, [0, 1], [8 * MIB, 8 * MIB]);
    network.deliver(20 * SECOND, "an outage of five seconds");
    report("an outage", &network);

    let link = Link {
        down: (SECOND, Micros::MAX),
        ..CLEAN
    };
    let mut network = Network::new(link, 1, [0, 1], [8 * MIB, 8 * MIB]);
    network.serve(0);
    network.serve(1);
    while network.step() {}
    let errors = [0, 1].map(|who| network.owners[who].error);
    assert_eq!(errors, [Some(ErrorKind::TimedOut); 2]);
    assert!((15 * SECOND..60 * SECOND).contains(&network.now));
}

/// The window closes on a reader that waits, and nothing but its opening is needed to go on.
#[test]
fn a_reader_that_pauses_loses_nothing() {
    let mut network = Network::new(CLEAN, 1, [0, 1], [8 * MIB, 0]);
    network.asleep = (SECOND / 2, 300 * SECOND);
    network.serve(0);
    network.serve(1);
    let sent = [5, 299].map(|second| {
        while network.now < second * SECOND {
            assert!(network.step());
        }
        network.owners[0].sent + network.owners[1].sent
    });
    network.deliver(305 * SECOND, "a pause of five minutes");
    report("a pause", &network);
    let paused = sent[1] - sent[0];
    assert!(paused < 50, "{paused} datagrams sent during the pause");
}

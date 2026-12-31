//! One connection without I/O or a clock: datagrams and the time come in, datagrams go out.
//!
//! After any call that may leave something to send ([`Connection::receive`],
//! [`Connection::expire`], [`Connection::read`], [`Connection::write`],
//! [`Connection::shutdown`]) the caller calls [`Connection::flush`], once for a batch of them.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, IoSlice, IoSliceMut};

use crate::Micros;
use crate::congestion::{Ledbat, RoundTrip};
use crate::packet::{HEADER, Header, Kind, MAX_SACK, Packet};

/// The datagrams we fill. One size that passes any IPv6 path and every IPv4 tunnel in use costs
/// less than probing: only what we upload is cut by it, a peer picks the size of its own.
pub const PACKET: usize = 1232;

/// What a connection may always hold of received data, so that every one moves whatever the
/// others hold.
pub const MIN_LIMIT: usize = 64 << 10;
/// The most received data a connection holds.
pub const MAX_LIMIT: usize = 1 << 20;
/// The most a connection holds of data to send. What is written last waits for all of it, so it is
/// no more than a fast peer needs.
const SEND_LIMIT: usize = 128 << 10;
/// Packets sent and not acknowledged; far below half the numbers there are.
const MAX_NUMBERED: usize = 1024;
/// How far past a gap a packet is kept: as far as a selective acknowledgment reaches.
const MAX_EARLY: usize = MAX_SACK * 8;
/// Charged for a packet past a gap besides its data, or empty ones would cost memory for free.
const EARLY_OVERHEAD: usize = 64;
/// An empty receive buffer larger than this is to be given back. A block and its header fit.
const SPARE: usize = 32 << 10;
const _: () = assert!(SPARE <= MIN_LIMIT);

/// A packet is lost when one sent this many later has arrived. The count grows up to the second
/// number while that proves wrong; libutp tells of 32 packets past a gap and no more.
const REORDERING: (u64, u64) = (3, 24);
/// How many packets back an acknowledgment may be late.
const STALE: usize = 64;
/// Lone packets wait this long for company before they are acknowledged.
const ACK_DELAY: Micros = 5_000;
const EPOCH: Micros = 100_000;

const SYN_TIMEOUTS: u32 = 2;
const MAX_TIMEOUTS: u32 = 5;
/// A peer heard from within this time is not given up. Longer than the longest timeout: one that
/// answers every probe of its closed window is alive.
const SILENCE: Micros = 20_000_000;
/// How long a connection closed by its owner may take to deliver the rest.
const LINGER: Micros = 15_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    Unsent,
    InFlight,
    Lost,
    Acked,
}

struct Outgoing {
    kind: Kind,
    /// Room for the header, then the payload.
    data: Vec<u8>,
    fate: Fate,
    sent: Micros,
    /// Counts transmissions, so that a packet sent again is told from its first copy.
    order: u64,
    /// It has been sent more than once, or is about to be after a timeout.
    again: bool,
}

impl Outgoing {
    fn new(kind: Kind) -> Outgoing {
        Outgoing {
            kind,
            data: vec![0; HEADER],
            fate: Fate::Unsent,
            sent: 0,
            order: 0,
            again: false,
        }
    }
}

/// How one connection is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// The smoothed round trip in microseconds; 0 while none was measured.
    pub rtt: u64,
    /// Bytes the congestion control lets be on the way, and those that are.
    pub window: usize,
    pub in_flight: usize,
    /// Packets sent again, and timeouts, since the connection began.
    pub resent: u64,
    pub expired: u64,
}

pub struct Connection {
    receive_id: u16,
    send_id: u16,
    connected: bool,
    failed: Option<ErrorKind>,
    /// The connection lives on only to deliver the rest, until then.
    abandoned: Option<Micros>,

    /// Packets not acknowledged, the first `numbered` of them sent; the front has number `first`.
    out: VecDeque<Outgoing>,
    first: u16,
    numbered: usize,
    /// Payload in `out`.
    out_bytes: usize,
    in_flight: usize,
    lost: usize,
    order: u64,
    /// The latest transmission known to have arrived.
    arrived: u64,
    reordering: u64,
    /// Losses among transmissions before this one have already shrunk the window.
    recovery: u64,
    peer_window: usize,
    ledbat: Ledbat,
    rtt: RoundTrip,
    retransmit_at: Option<Micros>,
    timeouts: u32,
    resent: u64,
    expired: u64,
    /// Send one packet into a closed window: the news that it has opened may be lost.
    probe: bool,
    finishing: bool,
    heard: Micros,

    /// The last packet received in order.
    ack: u16,
    data: VecDeque<u8>,
    /// Packets past a gap, the first of them `ack + 2`; the last is never `None`.
    early: VecDeque<Option<Box<[u8]>>>,
    early_bytes: usize,
    limit: usize,
    /// The window the peer was last told.
    advertised: usize,
    /// The number of the peer's last packet.
    end: Option<u16>,
    ended: bool,
    reply_delay: u32,
    /// The peer waits for the answer to its SYN.
    greet: bool,
    ack_now: bool,
    ack_at: Option<Micros>,
    unacked: u32,
    /// Acknowledge every so many packets: about sixteen times in [`EPOCH`].
    ack_every: u32,
    epoch: Micros,
    epoch_packets: u32,
}

impl Connection {
    fn new(receive_id: u16, send_id: u16, seq: u16, now: Micros) -> Connection {
        Connection {
            receive_id,
            send_id,
            connected: false,
            failed: None,
            abandoned: None,
            out: VecDeque::new(),
            first: seq,
            numbered: 0,
            out_bytes: 0,
            in_flight: 0,
            lost: 0,
            order: 0,
            arrived: 0,
            reordering: REORDERING.0,
            recovery: 0,
            peer_window: 0,
            ledbat: Ledbat::new(),
            rtt: RoundTrip::new(),
            retransmit_at: None,
            timeouts: 0,
            resent: 0,
            expired: 0,
            probe: false,
            finishing: false,
            heard: now,
            ack: 0,
            data: VecDeque::new(),
            early: VecDeque::new(),
            early_bytes: 0,
            limit: MAX_LIMIT,
            advertised: 0,
            end: None,
            ended: false,
            reply_delay: 0,
            greet: false,
            ack_now: false,
            ack_at: None,
            unacked: 0,
            ack_every: 2,
            epoch: now,
            epoch_packets: 0,
        }
    }

    /// Opens a connection whose packets will come with `id`. Both numbers should be random.
    pub fn connect(id: u16, seq: u16, now: Micros) -> Connection {
        let mut connection = Connection::new(id, id.wrapping_add(1), seq, now);
        connection.out.push_back(Outgoing::new(Kind::Syn));
        connection
    }

    /// Takes a connection the peer opens with `syn`.
    pub fn accept(syn: &Header, seq: u16, now: Micros) -> Connection {
        let mut connection = Connection::new(syn.id.wrapping_add(1), syn.id, seq, now);
        connection.connected = true;
        connection.ack = syn.seq;
        connection.peer_window = syn.window as usize;
        connection.reply_delay = (now as u32).wrapping_sub(syn.timestamp);
        connection.greet = true;
        connection
    }

    pub fn stats(&self) -> Stats {
        Stats {
            rtt: self.rtt.smooth(),
            window: self.ledbat.window(),
            in_flight: self.in_flight,
            resent: self.resent,
            expired: self.expired,
        }
    }

    /// The id the peer's packets come with.
    pub fn id(&self) -> u16 {
        self.receive_id
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn error(&self) -> Option<ErrorKind> {
        self.failed
    }

    /// Whether [`Connection::read`] has something to tell.
    pub fn is_readable(&self) -> bool {
        !self.data.is_empty() || self.ended || self.failed.is_some()
    }

    /// Whether a good part of the send buffer is free, or writing fails.
    pub fn is_writable(&self) -> bool {
        self.failed.is_some()
            || self.finishing
            || (self.connected && self.out_bytes <= self.send_limit() / 4 * 3)
    }

    /// Whether [`Connection::shutdown`] was called.
    pub fn is_finishing(&self) -> bool {
        self.finishing
    }

    /// Whether [`Connection::abandon`] was called.
    pub fn is_abandoned(&self) -> bool {
        self.abandoned.is_some()
    }

    /// Whether nothing is left to do for a connection its owner has closed.
    pub fn is_done(&self) -> bool {
        self.failed.is_some() || (self.finishing && self.out.is_empty())
    }

    /// The memory taken by data.
    pub fn held(&self) -> usize {
        self.data.capacity() + self.early_bytes + self.out_bytes
    }

    /// Bounds what is held of received data, and of data to send; a peer may already have been
    /// promised more, which is then dropped.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.clamp(MIN_LIMIT, MAX_LIMIT);
    }

    /// Lends a buffer for received data to a connection that has none.
    pub fn lend(&mut self, spare: &mut Vec<VecDeque<u8>>) {
        if self.data.capacity() == 0
            && let Some(buffer) = spare.pop()
        {
            self.data = buffer;
        }
    }

    /// Takes the buffer back when nothing is in it, or an idle connection would keep it.
    pub fn reclaim(&mut self) -> Option<VecDeque<u8>> {
        let idle = self.data.is_empty() && self.data.capacity() > SPARE;
        idle.then(|| std::mem::take(&mut self.data))
    }

    fn send_limit(&self) -> usize {
        self.limit.min(SEND_LIMIT)
    }

    /// Ends the connection without a word to the peer.
    pub fn fail(&mut self, error: ErrorKind) {
        if self.failed.is_some() {
            return;
        }
        self.failed = Some(error);
        self.out = VecDeque::new();
        self.early = VecDeque::new();
        (self.out_bytes, self.early_bytes, self.numbered) = (0, 0, 0);
    }

    /// Reads received data; `Ok(0)` is the end of the stream.
    pub fn read(&mut self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        if self.data.is_empty() {
            return match self.failed {
                _ if self.ended || bufs.iter().all(|buf| buf.is_empty()) => Ok(0),
                Some(error) => Err(error.into()),
                None => Err(ErrorKind::WouldBlock.into()),
            };
        }
        let (front, back) = self.data.as_slices();
        let mut parts = [front, back];
        let mut read = 0;
        for buf in bufs {
            let mut buf = &mut buf[..];
            for part in &mut parts {
                let n = part.len().min(buf.len());
                let (now, later) = std::mem::take(&mut buf).split_at_mut(n);
                now.copy_from_slice(&part[..n]);
                (*part, buf) = (&part[n..], later);
                read += n;
            }
        }
        self.data.drain(..read);
        // Not after every read: the acknowledgments of what comes tell the window anyway.
        if self.window() >= self.advertised + self.limit / 2 && !self.ended {
            self.ack_now = true;
        }
        Ok(read)
    }

    /// Takes data to send, as much as there is room for.
    pub fn write(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        if let Some(error) = self.failed {
            return Err(error.into());
        }
        if self.finishing {
            return Err(ErrorKind::BrokenPipe.into());
        }
        if bufs.iter().all(|buf| buf.is_empty()) {
            return Ok(0);
        }
        let room = match self.connected {
            true => self.send_limit().saturating_sub(self.out_bytes),
            false => 0,
        };
        if room == 0 {
            return Err(ErrorKind::WouldBlock.into());
        }
        let mut left = room;
        for buf in bufs {
            let mut buf = &buf[..buf.len().min(left)];
            left -= buf.len();
            while !buf.is_empty() {
                let last = match self.out.back_mut() {
                    Some(last) if last.fate == Fate::Unsent && last.data.len() < PACKET => last,
                    _ => self.out.push_back_mut(Outgoing::new(Kind::Data)),
                };
                let (now, later) = buf.split_at(buf.len().min(PACKET - last.data.len()));
                last.data.extend_from_slice(now);
                buf = later;
            }
        }
        self.out_bytes += room - left;
        Ok(room - left)
    }

    /// Ends our side of the stream after what has been written.
    pub fn shutdown(&mut self) {
        if !self.finishing && self.failed.is_none() {
            self.out.push_back(Outgoing::new(Kind::Fin));
        }
        self.finishing = true;
    }

    /// Nobody will read any more; what is left to send has a limited time.
    pub fn abandon(&mut self, now: Micros) {
        self.abandoned = Some(now + LINGER);
        self.data = VecDeque::new();
        self.early = VecDeque::new();
        self.early_bytes = 0;
    }

    /// Ends the connection at once; the datagram tells the peer.
    pub fn abort(&mut self, now: Micros) -> Option<[u8; HEADER]> {
        let next = self.next_seq();
        let reset = self.header(Kind::Reset, next, now).encode();
        let told = self.failed.is_none().then_some(reset);
        self.fail(ErrorKind::ConnectionAborted);
        told
    }

    /// Takes a packet whose id is [`Connection::id`] from the address of the peer.
    pub fn receive(&mut self, packet: &Packet<'_>, now: Micros) {
        let header = &packet.header;
        if header.kind == Kind::Syn {
            // Our answer was lost. The peer has seen nothing of ours to acknowledge.
            self.greet = self.connected;
            return;
        }
        // An id of 16 bits is easily guessed, so whoever sends must also know what we have sent.
        let newest = self.next_seq().wrapping_sub(1);
        let missing = usize::from(newest.wrapping_sub(header.ack));
        if self.failed.is_some() || missing > self.numbered + STALE {
            return;
        }
        match header.kind {
            Kind::Reset => {
                self.fail(match self.connected {
                    true => ErrorKind::ConnectionReset,
                    false => ErrorKind::ConnectionRefused,
                });
                return;
            }
            Kind::State if !self.connected && self.numbered == 1 && missing == 0 => {
                self.connected = true;
                self.ack = header.seq.wrapping_sub(1);
            }
            _ if !self.connected => return,
            _ => {}
        }
        self.heard = now;
        self.reply_delay = (now as u32).wrapping_sub(header.timestamp);
        if missing <= self.numbered {
            self.peer_window = header.window as usize;
            self.acknowledged(self.numbered - missing, packet.sack, header.delay, now);
        }
        if matches!(header.kind, Kind::Data | Kind::Fin) && self.abandoned.is_none() {
            self.take(header.seq, packet.payload, header.kind == Kind::Fin, now);
        }
    }

    fn acknowledged(&mut self, count: usize, sack: Option<&[u8]>, delay: u32, now: Micros) {
        let before = self.in_flight;
        let mut bytes = 0;
        let mut rtt = None;
        for _ in 0..count {
            let Some(packet) = self.out.pop_front() else {
                break;
            };
            self.first = self.first.wrapping_add(1);
            self.numbered -= 1;
            bytes += self.settle(&packet, now, &mut rtt);
        }
        let mut gaps = false;
        let bits = sack.unwrap_or_default().iter().flat_map(|byte| {
            let byte = *byte;
            (0..8).map(move |bit| byte >> bit & 1 == 1)
        });
        // The first bit is for the packet after the one that is missing.
        for (at, _) in (1..self.numbered).zip(bits).filter(|(_, arrived)| *arrived) {
            gaps = true;
            if self.out[at].fate != Fate::Acked {
                let empty = Outgoing {
                    fate: Fate::Acked,
                    data: Vec::new(),
                    ..self.out[at]
                };
                let packet = std::mem::replace(&mut self.out[at], empty);
                bytes += self.settle(&packet, now, &mut rtt);
            }
        }
        if bytes == 0 {
            return;
        }
        self.timeouts = 0;
        self.retransmit_at = None;
        if let Some(rtt) = rtt {
            self.rtt.sample(rtt);
        }
        let full = before + PACKET > self.ledbat.window();
        self.ledbat.acked(bytes, delay, full, now);
        if gaps {
            self.find_lost();
        }
    }

    /// Accounts for a packet that has arrived and returns its size.
    fn settle(&mut self, packet: &Outgoing, now: Micros, rtt: &mut Option<Micros>) -> usize {
        let size = packet.data.len();
        let took = now.saturating_sub(packet.sent);
        // An answer too quick for the second copy is to the first one.
        let first = packet.again && took < self.rtt.least / 4 * 3;
        if first || (packet.fate == Fate::Lost && !packet.again) {
            self.reordering = (2 * self.reordering).min(REORDERING.1);
        }
        match packet.fate {
            Fate::InFlight => self.in_flight -= size,
            Fate::Lost => self.lost -= 1,
            Fate::Acked | Fate::Unsent => return 0,
        }
        self.out_bytes -= size - HEADER;
        if !packet.again {
            *rtt = Some(took);
        }
        if !first {
            self.arrived = self.arrived.max(packet.order);
        }
        size
    }

    fn find_lost(&mut self) {
        let mut shrink = false;
        // When the last one sent has arrived there is nothing more to judge by, and a lost request
        // would wait for the timeout.
        let last = self.arrived + 1 == self.order;
        for packet in self.out.iter_mut().take(self.numbered) {
            let late = last || packet.order + self.reordering <= self.arrived;
            if packet.fate == Fate::InFlight && late {
                packet.fate = Fate::Lost;
                self.in_flight -= packet.data.len();
                self.lost += 1;
                shrink |= packet.order >= self.recovery;
            }
        }
        if shrink {
            self.recovery = self.order;
            self.ledbat.lost();
        }
    }

    fn take(&mut self, seq: u16, payload: &[u8], last: bool, now: Micros) {
        let ahead = usize::from(seq.wrapping_sub(self.ack).wrapping_sub(1));
        let past = |end: u16| usize::from(end.wrapping_sub(self.ack).wrapping_sub(1)) < ahead;
        if ahead > MAX_EARLY || self.ended || self.end.is_some_and(past) {
            // Most likely a packet sent again because our word of it was lost.
            self.ack_now = true;
            return;
        }
        if now - self.epoch >= EPOCH {
            self.ack_every = (self.epoch_packets / 16).clamp(2, 16);
            (self.epoch, self.epoch_packets) = (now, 0);
        }
        self.epoch_packets += 1;
        let held = self.data.len() + self.early_bytes;
        if ahead > 0 {
            self.ack_now = true;
            let size = payload.len() + EARLY_OVERHEAD;
            if self.early.len() < ahead {
                if held + size > self.limit {
                    return;
                }
                self.early.resize_with(ahead, || None);
            }
            let slot = &mut self.early[ahead - 1];
            if slot.is_none() && held + size <= self.limit {
                *slot = Some(payload.into());
                self.early_bytes += size;
                if last {
                    self.end = Some(seq);
                }
            }
            return;
        }
        if payload.len() > self.window() {
            self.ack_now = true;
            return;
        }
        if last {
            self.end = Some(seq);
        }
        self.append(payload);
        while !self.ended {
            let Some(next) = self.early.pop_front() else {
                break;
            };
            self.ack_now = true;
            let Some(payload) = next else {
                break;
            };
            self.early_bytes -= payload.len() + EARLY_OVERHEAD;
            self.append(&payload);
        }
        self.unacked += 1;
        if self.unacked >= self.ack_every || self.ended {
            self.ack_now = true;
        } else if self.ack_at.is_none() {
            self.ack_at = Some(now + ACK_DELAY);
        }
    }

    /// Takes the next packet in order.
    fn append(&mut self, payload: &[u8]) {
        let needed = self.data.len() + payload.len();
        if needed > self.data.capacity() {
            let capacity = (2 * self.data.capacity()).clamp(SPARE, self.limit);
            self.data
                .reserve_exact(capacity.max(needed) - self.data.len());
        }
        self.data.extend(payload);
        self.ack = self.ack.wrapping_add(1);
        if self.end == Some(self.ack) {
            self.ended = true;
            self.early = VecDeque::new();
            self.early_bytes = 0;
        }
    }

    /// When [`Connection::expire`] is due.
    pub fn timeout(&self) -> Option<Micros> {
        if self.failed.is_some() {
            return None;
        }
        [self.retransmit_at, self.ack_at, self.abandoned]
            .into_iter()
            .flatten()
            .min()
    }

    /// Does what is due by `now`.
    pub fn expire(&mut self, now: Micros) {
        let due = |at: Option<Micros>| at.is_some_and(|at| at <= now);
        if self.failed.is_some() {
            return;
        }
        if due(self.abandoned) {
            return self.fail(ErrorKind::TimedOut);
        }
        if due(self.ack_at) {
            self.ack_at = None;
            self.ack_now = true;
        }
        if !due(self.retransmit_at) {
            return;
        }
        self.retransmit_at = None;
        let silent = now - self.heard >= SILENCE;
        let gone = match self.connected {
            true => self.timeouts >= MAX_TIMEOUTS && silent,
            false => self.timeouts >= SYN_TIMEOUTS,
        };
        if gone {
            return self.fail(ErrorKind::TimedOut);
        }
        self.timeouts += 1;
        self.expired += 1;
        if self.numbered == 0 {
            self.probe = true;
            return;
        }
        for packet in self.out.iter_mut().take(self.numbered) {
            if packet.fate == Fate::InFlight {
                packet.fate = Fate::Lost;
                self.lost += 1;
            }
            packet.again = true;
        }
        self.in_flight = 0;
        self.reordering = REORDERING.0;
        self.recovery = self.order;
        self.ledbat.timed_out();
    }

    /// Hands over the datagrams that may go now. `send` returns whether it took one; `false` ends
    /// the flush, and the rest waits for the next.
    pub fn flush(&mut self, now: Micros, send: &mut dyn FnMut(&[u8]) -> bool) -> bool {
        if self.failed.is_some() {
            return true;
        }
        if self.greet {
            // The peer takes this number for that of our first data, which may be on its way.
            let header = self.header(Kind::State, self.first, now);
            if !send(&header.encode()) {
                return false;
            }
            self.greet = false;
        }
        let mut from = 0;
        while let Some(at) = self.next_to_send(from) {
            from = at + 1;
            let seq = self.first.wrapping_add(at as u16);
            let header = self.header(self.out[at].kind, seq, now).encode();
            let packet = &mut self.out[at];
            packet.data[..HEADER].copy_from_slice(&header);
            if !send(&packet.data) {
                return false;
            }
            if packet.fate == Fate::Lost {
                self.lost -= 1;
                self.resent += 1;
                packet.again = true;
            } else {
                self.numbered += 1;
            }
            packet.fate = Fate::InFlight;
            packet.sent = now;
            packet.order = self.order;
            self.order += 1;
            self.in_flight += packet.data.len();
            self.probe = false;
            self.told();
        }
        if self.retransmit_at.is_none() && !self.out.is_empty() {
            self.retransmit_at = Some(now + self.rtt.timeout(self.timeouts));
        }
        if self.ack_now {
            let header = self.header(Kind::State, self.next_seq(), now);
            let sent = match self.early.is_empty() {
                true => send(&header.encode()),
                false => send(&header.encode_with_sack(&self.sack())),
            };
            if !sent {
                return false;
            }
            self.told();
            self.ack_now = false;
        }
        true
    }

    /// The first packet from `from` on that the windows let out.
    fn next_to_send(&self, from: usize) -> Option<usize> {
        let fits = |at: usize, window: usize| {
            self.in_flight == 0 || self.in_flight + self.out[at].data.len() <= window
        };
        let window = self.ledbat.window();
        if self.lost > 0 {
            let mut numbered = self.out.iter().take(self.numbered).skip(from);
            let at = from + numbered.position(|packet| packet.fate == Fate::Lost)?;
            return fits(at, window).then_some(at);
        }
        let at = self.numbered;
        if at >= self.out.len().min(MAX_NUMBERED) || (at > 0 && !self.connected) {
            return None;
        }
        let open = !self.connected || self.probe || {
            let room = self.peer_window.saturating_sub(self.in_flight);
            self.out[at].data.len() - HEADER <= room
        };
        (open && fits(at, window)).then_some(at)
    }

    /// What was just sent told the peer all we have to tell, a gap aside.
    fn told(&mut self) {
        self.advertised = self.window();
        self.unacked = 0;
        self.ack_at = None;
        self.ack_now &= !self.early.is_empty();
    }

    fn sack(&self) -> Vec<u8> {
        let mut bits = vec![0; self.early.len().div_ceil(32) * 4];
        for (at, packet) in self.early.iter().enumerate() {
            bits[at / 8] |= u8::from(packet.is_some()) << (at % 8);
        }
        bits
    }

    /// How much more in order is taken. Whatever waits past a gap must not close the window to the
    /// packet that fills the gap: libutp then sends one packet a second.
    fn window(&self) -> usize {
        self.limit
            .saturating_sub(self.early_bytes)
            .max(MIN_LIMIT)
            .saturating_sub(self.data.len())
    }

    fn next_seq(&self) -> u16 {
        self.first.wrapping_add(self.numbered as u16)
    }

    fn header(&self, kind: Kind, seq: u16, now: Micros) -> Header {
        Header {
            kind,
            id: match kind {
                Kind::Syn => self.receive_id,
                _ => self.send_id,
            },
            timestamp: now as u32,
            delay: self.reply_delay,
            window: self.window() as u32,
            seq,
            ack: self.ack,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::parse;

    const HEAD: Header = Header {
        kind: Kind::Data,
        id: 7,
        timestamp: 0,
        delay: 0,
        window: 1 << 20,
        seq: 501,
        ack: 100,
    };

    fn sent(connection: &mut Connection, now: Micros) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        connection.flush(now, &mut |datagram| {
            out.push(datagram.to_vec());
            true
        });
        out
    }

    fn receive(connection: &mut Connection, header: Header, payload: &[u8]) {
        let packet = Packet {
            header,
            sack: None,
            payload,
        };
        connection.receive(&packet, 0);
    }

    /// Connected; the peer's first data has number 501, and ours, not sent yet, 101.
    fn connected() -> Connection {
        let mut connection = Connection::connect(7, 100, 0);
        assert_eq!(sent(&mut connection, 0).len(), 1);
        let kind = Kind::State;
        receive(&mut connection, Header { kind, ..HEAD }, b"");
        assert!(connection.is_connected());
        connection
    }

    fn read(connection: &mut Connection) -> Vec<u8> {
        let mut buffer = vec![0; 2 << 20];
        let n = connection.read(&mut [IoSliceMut::new(&mut buffer)]);
        buffer.truncate(n.unwrap_or(0));
        buffer
    }

    #[test]
    fn packets_of_someone_who_does_not_see_ours_change_nothing() {
        let mut connection = Connection::connect(7, 100, 0);
        sent(&mut connection, 0);
        for (kind, ack) in [(Kind::State, 99), (Kind::State, 101), (Kind::Data, 100)] {
            receive(&mut connection, Header { kind, ack, ..HEAD }, b"x");
            assert!(!connection.is_connected(), "{kind:?} with ack {ack}");
        }
        let mut connection = connected();
        for kind in [Kind::Data, Kind::Fin, Kind::State, Kind::Reset] {
            for ack in [101, 9000, 100_u16.wrapping_sub(200)] {
                receive(&mut connection, Header { kind, ack, ..HEAD }, b"x");
            }
        }
        assert!(!connection.is_readable());
        assert_eq!(sent(&mut connection, 0).len(), 0);
        let kind = Kind::Reset;
        receive(&mut connection, Header { kind, ..HEAD }, b"");
        assert_eq!(connection.error(), Some(ErrorKind::ConnectionReset));
    }

    #[test]
    fn a_flood_of_syns_is_answered_once_a_flush() {
        let mut connection = connected();
        let kind = Kind::Syn;
        (0..100).for_each(|seq| receive(&mut connection, Header { kind, seq, ..HEAD }, b""));
        assert_eq!(sent(&mut connection, 0).len(), 1);
        receive(&mut connection, HEAD, b"data");
        assert_eq!(read(&mut connection), b"data");
    }

    #[test]
    fn an_acknowledgment_of_everything_covers_only_what_was_sent() {
        let mut connection = connected();
        let data = [1; 20 * PACKET];
        assert_eq!(
            connection.write(&[IoSlice::new(&data)]).unwrap(),
            data.len()
        );
        let first = sent(&mut connection, 0);
        assert_eq!(first.len(), 10, "the initial window");
        let state = Header {
            kind: Kind::State,
            ..HEAD
        };
        let all = state.encode_with_sack(&[0xff; MAX_SACK]);
        connection.receive(&parse(&all).unwrap(), 1);
        // Only the first packet is missing, and it goes again before anything new.
        let next = sent(&mut connection, 1);
        assert_eq!(next[0][HEADER..], first[0][HEADER..]);
        assert_eq!(parse(&next[0]).unwrap().header.seq, 101);
        assert_eq!(parse(&next[1]).unwrap().header.seq, 111);
        assert!(connection.out_bytes < data.len() && !connection.is_done());
    }

    /// A request is a packet with next to nothing behind it.
    #[test]
    fn a_lost_request_goes_again_before_the_timeout() {
        let mut connection = connected();
        for request in [b"one", b"two"] {
            connection.write(&[IoSlice::new(request)]).unwrap();
            assert_eq!(sent(&mut connection, 0).len(), 1);
        }
        let state = Header {
            kind: Kind::State,
            ..HEAD
        };
        let second = state.encode_with_sack(&[1, 0, 0, 0]);
        connection.receive(&parse(&second).unwrap(), 50_000);
        let again = sent(&mut connection, 50_000);
        assert_eq!(again.len(), 1);
        assert_eq!(parse(&again[0]).unwrap().payload, b"one");
    }

    #[test]
    fn packets_past_a_gap_are_bounded_and_leave_room_to_fill_it() {
        let mut connection = connected();
        connection.set_limit(0);
        for payload in [&[2; 1400][..], &[]] {
            for seq in 502..3000 {
                receive(&mut connection, Header { seq, ..HEAD }, payload);
            }
        }
        assert!(connection.held() <= MIN_LIMIT, "{}", connection.held());
        let told = sent(&mut connection, 0);
        assert_eq!(told.len(), 1);
        assert!(parse(&told[0]).unwrap().header.window as usize >= PACKET);
        receive(&mut connection, HEAD, &[1; 1400]);
        let data = read(&mut connection);
        assert!(data.len() > MIN_LIMIT / 2 && data.len() % 1400 == 0);
        assert!(data[..1400] == [1; 1400] && data[1400..].iter().all(|byte| *byte == 2));
    }

    /// A socket that takes nothing must not have its owner called again and again.
    #[test]
    fn a_refused_acknowledgment_sets_no_timeout() {
        let mut connection = connected();
        receive(&mut connection, HEAD, b"data");
        let due = connection.timeout().unwrap();
        connection.expire(due);
        assert!(!connection.flush(due, &mut |_| false));
        assert_eq!(connection.timeout(), None);
        assert_eq!(sent(&mut connection, due).len(), 1);
    }

    #[test]
    fn nothing_comes_after_the_end() {
        let mut connection = connected();
        for (kind, seq, payload) in [
            (Kind::Data, 503, b"after"),
            (Kind::Fin, 502, b" last"),
            (Kind::Data, 504, b"after"),
            (Kind::Data, 501, b"first"),
            (Kind::Data, 503, b"after"),
        ] {
            receive(&mut connection, Header { kind, seq, ..HEAD }, payload);
        }
        assert_eq!(read(&mut connection), b"first last");
        assert!(connection.is_readable());
        assert_eq!(read(&mut connection), b"");
        assert_eq!(connection.error(), None);
        assert_eq!(connection.ack, 502);
    }
}

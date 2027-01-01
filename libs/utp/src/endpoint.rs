//! The connections of one UDP socket and the task that serves them.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::future::poll_fn;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, ErrorKind, IoSlice, IoSliceMut};
use std::iter;
use std::net::{IpAddr, SocketAddr};
use std::pin::pin;
use std::rc::Rc;
use std::task::{Poll, Waker};
use std::time::Duration;

use quinn_udp::{UdpSockRef, UdpSocketState};
use socket2::SockRef;
use tokio::net::UdpSocket;
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

use crate::Micros;
use crate::batch::{Outbox, Receiver};
use crate::connection::{Connection, Stats};
use crate::packet::{self, Header, Kind};

const RECEIVE_BUFFER: usize = 4 << 20;
/// How many datagrams are read before the readers of the connections get their turn.
const BATCH: usize = 64;
/// How many receive buffers wait for the next connection that needs one, and how large each may be.
/// To have the system make them anew for every batch costs as much as all else that is done with it.
const SPARES: (usize, usize) = (8, 256 << 10);
/// Connections that wait to be taken; more are turned away.
const WAITING: usize = 16;

/// What came, and from where.
pub type Datagram = (Vec<u8>, SocketAddr);

/// A UDP socket that carries uTP connections and lets other datagrams through. Nobody can connect
/// to it before [`Endpoint::listen`].
///
/// Its streams outlive it.
pub struct Endpoint(Rc<Shared>);

/// A connection, with the methods of tokio's `TcpStream`. Only the last task to wait for
/// [`Stream::readable`] is woken, and the last to wait for [`Stream::writable`].
///
/// Dropping it resets the connection, unless [`Stream::shutdown`] was called: then what has been
/// written is still delivered.
pub struct Stream {
    shared: Rc<Shared>,
    slot: Rc<Slot>,
}

/// A connection by the address of its peer and the id its packets come with, which the peer may
/// have chosen.
type Key = (IpAddr, u16, u16);

fn key(peer: SocketAddr, id: u16) -> Key {
    (peer.ip(), peer.port(), id)
}

struct Slot {
    peer: SocketAddr,
    connection: RefCell<Connection>,
    /// The part of [`Shared::held`] that is this connection's.
    held: Cell<usize>,
    reader: Cell<Option<Waker>>,
    writer: Cell<Option<Waker>>,
    /// The driver is about to flush it.
    touched: Cell<bool>,
}

struct Shared {
    socket: UdpSocket,
    batches: UdpSocketState,
    outbox: Outbox,
    epoch: Instant,
    slots: RefCell<HashMap<Key, Rc<Slot>>>,
    memory: usize,
    /// How much of `memory` is taken.
    held: Cell<usize>,
    spares: RefCell<Vec<VecDeque<u8>>>,
    /// When the driver wakes by itself. A connection only ever moves it closer: a wakeup too many
    /// costs less than looking for the next one after every packet.
    alarm: Cell<Option<Micros>>,
    /// The socket has refused a datagram.
    blocked: Cell<bool>,
    driver: Notify,
    incoming: RefCell<Option<mpsc::Sender<Stream>>>,
    others: RefCell<Option<mpsc::Sender<Datagram>>>,
}

impl Endpoint {
    /// Serves uTP on `socket` from a task of the current `LocalRuntime`. The data of all connections
    /// takes `memory` bytes; when they are taken, a connection still gets 64 KiB each way.
    pub fn new(socket: UdpSocket, memory: usize) -> io::Result<Endpoint> {
        // What comes while the thread is busy with something else waits there. The kernel cuts the
        // number down to its own limit, and that is still twice what a socket starts with.
        let _ = SockRef::from(&socket).set_recv_buffer_size(RECEIVE_BUFFER);
        let batches = UdpSocketState::new(UdpSockRef::from(&socket))?;
        let shared = Rc::new(Shared {
            socket,
            batches,
            outbox: Outbox::default(),
            epoch: Instant::now(),
            slots: RefCell::default(),
            memory,
            held: Cell::new(0),
            spares: RefCell::default(),
            alarm: Cell::new(None),
            blocked: Cell::new(false),
            driver: Notify::new(),
            incoming: RefCell::default(),
            others: RefCell::default(),
        });
        tokio::task::spawn_local(drive(Driving(Rc::clone(&shared))));
        Ok(Endpoint(shared))
    }

    /// Takes the connections that peers open from now on, until the endpoint is dropped. The peer
    /// has yet to show that it gets our answers: its address may be made up. Only the last call
    /// counts.
    pub fn listen(&self) -> mpsc::Receiver<Stream> {
        let (sender, incoming) = mpsc::channel(WAITING);
        self.0.incoming.replace(Some(sender));
        incoming
    }

    /// Takes no more connections. Those there are stay.
    pub fn stop_listening(&self) {
        self.0.incoming.take();
    }

    /// Whether peers can connect.
    pub fn is_listening(&self) -> bool {
        let incoming = self.0.incoming.borrow();
        incoming.as_ref().is_some_and(|sender| !sender.is_closed())
    }

    /// Hands over the datagrams that are not uTP, as far as `others` has room, until the endpoint
    /// is dropped: another protocol may use the port too. Only the last call counts.
    pub fn pass_others(&self, others: mpsc::Sender<Datagram>) {
        self.0.others.replace(Some(others));
    }

    /// How many connections there are, and the bytes of memory their data takes.
    pub fn usage(&self) -> (usize, usize) {
        (self.0.slots.borrow().len(), self.0.held.get())
    }

    /// For sending such datagrams; what comes is read by the endpoint.
    pub fn socket(&self) -> &UdpSocket {
        &self.0.socket
    }

    /// Connects to `peer`, an address of the socket's own family. Gives up after seven seconds.
    pub async fn connect(&self, peer: SocketAddr) -> io::Result<Stream> {
        let id = iter::repeat_with(random)
            .take(100)
            .find(|&id| !self.0.slots.borrow().contains_key(&key(peer, id)))
            .ok_or(ErrorKind::AddrNotAvailable)?;
        let stream = Stream {
            shared: Rc::clone(&self.0),
            slot: self
                .0
                .open(peer, Connection::connect(id, random(), self.0.now())),
        };
        stream.flush();
        poll_fn(|cx| {
            let connection = stream.slot.connection.borrow();
            match connection.error() {
                Some(error) => Poll::Ready(Err(io::Error::from(error))),
                None if connection.is_connected() => Poll::Ready(Ok(())),
                None => {
                    stream.slot.writer.set(Some(cx.waker().clone()));
                    Poll::Pending
                }
            }
        })
        .await?;
        Ok(stream)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.0.incoming.take();
        self.0.others.take();
        self.0.driver.notify_one();
    }
}

impl Stream {
    pub fn stats(&self) -> Stats {
        self.slot.connection.borrow().stats()
    }

    pub fn peer_addr(&self) -> SocketAddr {
        self.slot.peer
    }

    /// Reads without waiting; `Ok(0)` is the end of the stream.
    pub fn try_read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        let read = self.shared.with(&self.slot, |c| c.read(bufs));
        // The driver, when it is about to, does it once for all reads.
        if !self.slot.touched.get() {
            self.flush();
        }
        read
    }

    /// Writes without waiting, as much as there is room for.
    pub fn try_write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        let written = self.shared.with(&self.slot, |c| c.write(bufs));
        self.flush();
        written
    }

    /// Waits until there is something to read, the end of the stream and an error included. It is
    /// reading that returns the error.
    pub async fn readable(&self) -> io::Result<()> {
        poll_fn(|cx| {
            if self.slot.connection.borrow().is_readable() {
                return Poll::Ready(Ok(()));
            }
            self.slot.reader.set(Some(cx.waker().clone()));
            Poll::Pending
        })
        .await
    }

    /// Waits until there is a good deal of room to write, or an error.
    pub async fn writable(&self) -> io::Result<()> {
        poll_fn(|cx| {
            if self.slot.connection.borrow().is_writable() {
                return Poll::Ready(Ok(()));
            }
            self.slot.writer.set(Some(cx.waker().clone()));
            Poll::Pending
        })
        .await
    }

    /// Ends our side of the stream after what has been written; reading goes on.
    pub fn shutdown(&self) {
        self.slot.connection.borrow_mut().shutdown();
        self.flush();
    }

    fn flush(&self) {
        if self.shared.flush(&self.slot) {
            self.shared.driver.notify_one();
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let now = self.shared.now();
        let mut connection = self.slot.connection.borrow_mut();
        connection.abandon(now);
        if !connection.is_finishing()
            && let Some(reset) = connection.abort(now)
        {
            // Lost or refused, it leaves the peer to its own timeout.
            let _ = self.shared.socket.try_send_to(&reset, self.slot.peer);
        }
        drop(connection);
        self.flush();
        self.shared.close_if_done(&self.slot);
        self.shared.driver.notify_one();
    }
}

impl Slot {
    fn wake(&self) {
        let connection = self.connection.borrow();
        for (ready, waker) in [
            (connection.is_readable(), &self.reader),
            (connection.is_writable(), &self.writer),
        ] {
            if ready && let Some(waker) = waker.take() {
                waker.wake();
            }
        }
    }
}

impl Shared {
    fn now(&self) -> Micros {
        self.epoch.elapsed().as_micros() as Micros
    }

    fn open(&self, peer: SocketAddr, connection: Connection) -> Rc<Slot> {
        let key = key(peer, connection.id());
        let slot = Rc::new(Slot {
            peer,
            connection: RefCell::new(connection),
            held: Cell::new(0),
            reader: Cell::default(),
            writer: Cell::default(),
            touched: Cell::new(false),
        });
        self.slots.borrow_mut().insert(key, Rc::clone(&slot));
        slot
    }

    /// Runs `work` on a connection within the memory that is left.
    fn with<T>(&self, slot: &Slot, work: impl FnOnce(&mut Connection) -> T) -> T {
        let mut connection = slot.connection.borrow_mut();
        let others = self.held.get() - slot.held.get();
        connection.set_limit(self.memory.saturating_sub(others));
        let mut spares = self.spares.borrow_mut();
        connection.lend(&mut spares);
        let result = work(&mut connection);
        if let Some(spare) = connection.reclaim()
            && spares.len() < SPARES.0
            && spare.capacity() <= SPARES.1
        {
            spares.push(spare);
        }
        slot.held.set(connection.held());
        self.held.set(others + connection.held());
        result
    }

    /// Sends what a connection has to send; returns whether the alarm has moved.
    fn flush(&self, slot: &Slot) -> bool {
        let mut connection = slot.connection.borrow_mut();
        let (socket, batches) = (&self.socket, &self.batches);
        // What another connection has left there: an error is not about this one.
        let mut flushed = !matches!(self.outbox.send(socket, batches), Ok(false));
        let mut error = None;
        if flushed {
            let mut took = |sent: io::Result<bool>| {
                sent.unwrap_or_else(|refused| {
                    error = Some(refused.kind());
                    true
                })
            };
            flushed = connection.flush(self.now(), &mut |datagram| {
                took(self.outbox.put(socket, batches, datagram, slot.peer))
            });
            flushed &= took(self.outbox.send(socket, batches));
        }
        // Later a datagram that could not be sent is one of those that get lost.
        if let Some(error) = error
            && !connection.is_connected()
        {
            connection.fail(error);
        }
        let moved = connection
            .timeout()
            .filter(|at| self.alarm.get().is_none_or(|alarm| *at < alarm));
        if moved.is_some() {
            self.alarm.set(moved);
        }
        if !flushed {
            self.blocked.set(true);
        }
        moved.is_some() || !flushed
    }

    /// Forgets a connection that nobody owns once it has nothing left to do.
    fn close_if_done(&self, slot: &Slot) {
        let connection = slot.connection.borrow();
        if connection.is_abandoned() && connection.is_done() {
            let key = key(slot.peer, connection.id());
            self.slots.borrow_mut().remove(&key);
            self.held.set(self.held.get() - slot.held.take());
        }
    }

    fn deliver(
        self: &Rc<Shared>,
        datagram: &[u8],
        from: SocketAddr,
        now: Micros,
    ) -> Option<Rc<Slot>> {
        let Some(packet) = packet::parse(datagram) else {
            if let Some(others) = &*self.others.borrow()
                && let Ok(place) = others.try_reserve()
            {
                place.send((datagram.to_vec(), from));
            }
            return None;
        };
        let syn = packet.header.kind == Kind::Syn;
        // What follows a SYN comes with the next id.
        let id = packet.header.id.wrapping_add(syn.into());
        let slot = self.slots.borrow().get(&key(from, id)).cloned();
        let Some(slot) = slot else {
            return syn
                .then(|| self.accept(&packet.header, from, now))
                .flatten();
        };
        self.with(&slot, |c| c.receive(&packet, now));
        Some(slot)
    }

    fn accept(self: &Rc<Shared>, syn: &Header, from: SocketAddr, now: Micros) -> Option<Rc<Slot>> {
        let incoming = self.incoming.borrow();
        let place = incoming.as_ref()?.try_reserve().ok()?;
        let slot = self.open(from, Connection::accept(syn, random(), now));
        place.send(Stream {
            shared: Rc::clone(self),
            slot: Rc::clone(&slot),
        });
        Some(slot)
    }

    /// Does what is due on every connection and finds out when the next is.
    fn expire(&self) {
        let now = self.now();
        let mut slots: Vec<_> = self.slots.borrow().values().cloned().collect();
        // A busy socket has room for the first few only: each time they are others.
        let first = usize::from(random()) % slots.len().max(1);
        slots.rotate_left(first);
        self.alarm.set(None);
        for slot in slots {
            slot.connection.borrow_mut().expire(now);
            self.finish(&slot);
        }
    }

    fn finish(&self, slot: &Slot) {
        self.flush(slot);
        slot.wake();
        self.close_if_done(slot);
    }
}

/// Ends the connections with the driver, whatever ends it.
struct Driving(Rc<Shared>);

impl Drop for Driving {
    fn drop(&mut self) {
        for slot in self.0.slots.take().into_values() {
            slot.connection
                .borrow_mut()
                .fail(ErrorKind::ConnectionAborted);
            slot.wake();
        }
    }
}

async fn drive(driving: Driving) {
    let shared = &driving.0;
    let mut receiver = Receiver::new();
    let mut touched: Vec<Rc<Slot>> = Vec::new();
    let mut sleep = pin!(tokio::time::sleep_until(shared.epoch));
    let mut armed = None;
    while Rc::strong_count(shared) > 1 || !shared.slots.borrow().is_empty() {
        if armed != shared.alarm.get() {
            armed = shared.alarm.get();
            if let Some(at) = armed {
                sleep
                    .as_mut()
                    .reset(shared.epoch + Duration::from_micros(at));
            }
        }
        tokio::select! {
            biased;
            () = &mut sleep, if armed.is_some() => {
                shared.expire();
                armed = None;
            }
            _ = shared.socket.writable(), if shared.blocked.get() => {
                shared.blocked.set(false);
                shared.expire();
            }
            _ = shared.socket.readable() => {
                let now = shared.now();
                let mut left = BATCH;
                while left > 0 {
                    let received = receiver.receive(&shared.socket, &shared.batches, |datagram, from| {
                        if let Some(slot) = shared.deliver(datagram, from, now)
                            && !slot.touched.replace(true)
                        {
                            touched.push(slot);
                        }
                    });
                    match received {
                        Ok(count) => left = left.saturating_sub(count.max(1)),
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        // Tells of an earlier datagram; the ones to come are not affected.
                        Err(_) => left -= 1,
                    }
                }
                touched.iter().for_each(|slot| slot.wake());
                // Their owners now read and answer, and one datagram tells both the answer and
                // the window.
                reschedule().await;
                for slot in touched.drain(..) {
                    slot.touched.set(false);
                    shared.finish(&slot);
                }
            }
            () = shared.driver.notified() => {}
        }
    }
}

/// Lets the tasks that are already woken run first.
async fn reschedule() {
    let mut waited = false;
    poll_fn(|cx| {
        if waited {
            return Poll::Ready(());
        }
        waited = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

fn random() -> u16 {
    RandomState::new().build_hasher().finish() as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    impl Endpoint {
        async fn bind(address: &str) -> (Endpoint, SocketAddr) {
            let socket = UdpSocket::bind(address).await.unwrap();
            let address = socket.local_addr().unwrap();
            (Endpoint::new(socket, 4 * MIB).unwrap(), address)
        }

        fn connections(&self) -> usize {
            self.0.slots.borrow().len()
        }
    }

    /// Runs `test` on a server and a client connected to it.
    async fn pair<F: Future<Output = ()>>(
        address: &str,
        test: impl FnOnce(Endpoint, Stream, Endpoint, Stream) -> F,
    ) {
        let test = async {
            let (server, at) = Endpoint::bind(address).await;
            let (client, _) = Endpoint::bind(address).await;
            let mut incoming = server.listen();
            let near = client.connect(at).await.unwrap();
            let far = incoming.recv().await.unwrap();
            test(server, far, client, near).await;
        };
        tokio::time::timeout(Duration::from_secs(30), test)
            .await
            .expect("the test hangs");
    }

    async fn write_all(stream: &Stream, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            stream.writable().await?;
            let (one, two) = data.split_at(data.len() / 2);
            match stream.try_write_vectored(&[IoSlice::new(one), IoSlice::new(two)]) {
                Ok(n) => data = &data[n..],
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn read_to_end(stream: &Stream) -> io::Result<Vec<u8>> {
        let (mut all, mut one, mut two) = (Vec::new(), [0; 1000], [0; 16384]);
        loop {
            stream.readable().await.unwrap();
            let mut bufs = [IoSliceMut::new(&mut one), IoSliceMut::new(&mut two)];
            match stream.try_read_vectored(&mut bufs) {
                Ok(0) => return Ok(all),
                Ok(n) => {
                    all.extend(&one[..n.min(1000)]);
                    all.extend(&two[..n.saturating_sub(1000)]);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
    }

    async fn eventually(what: &str, condition: impl Fn() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what}");
    }

    #[tokio::test(flavor = "local")]
    async fn streams_carry_data_both_ways_and_end() {
        for address in ["127.0.0.1:0", "[::1]:0"] {
            pair(address, async |server, far, client, near| {
                let data: Vec<u8> = (0..8 * MIB as u32).map(|i| (i % 251) as u8).collect();
                let up = async {
                    write_all(&near, &data).await.unwrap();
                    near.shutdown();
                    let refused = near.try_write_vectored(&[IoSlice::new(b"x")]);
                    assert_eq!(refused.unwrap_err().kind(), ErrorKind::BrokenPipe);
                };
                let down = async {
                    write_all(&far, &data).await.unwrap();
                    far.shutdown();
                };
                let (one, two, (), ()) =
                    tokio::join!(read_to_end(&far), read_to_end(&near), up, down);
                assert!(one.unwrap() == data && two.unwrap() == data);
                drop((far, near));
                eventually("a connection stays", || {
                    server.connections() + client.connections() == 0
                })
                .await;
                assert_eq!((server.0.held.get(), client.0.held.get()), (0, 0));
            })
            .await;
        }
    }

    #[tokio::test(flavor = "local")]
    async fn what_is_written_before_shutdown_outlives_the_stream_and_the_endpoint() {
        pair("127.0.0.1:0", async |_server, far, client, near| {
            let data = vec![7; 100 << 10];
            write_all(&near, &data).await.unwrap();
            near.shutdown();
            drop((near, client));
            assert!(read_to_end(&far).await.unwrap() == data);
        })
        .await;
    }

    #[tokio::test(flavor = "local")]
    async fn dropping_a_stream_resets_the_connection() {
        pair("127.0.0.1:0", async |_server, far, client, near| {
            drop(near);
            assert_eq!(client.connections(), 0);
            let error = read_to_end(&far).await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ConnectionReset);
            let error = write_all(&far, b"x").await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ConnectionReset);
        })
        .await;
    }

    #[tokio::test(flavor = "local")]
    async fn a_connect_given_up_leaves_nothing() {
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (client, _) = Endpoint::bind("127.0.0.1:0").await;
        let connect = client.connect(silent.local_addr().unwrap());
        let waited = tokio::time::timeout(Duration::from_millis(50), connect).await;
        assert!(waited.is_err());
        assert_eq!(client.connections(), 0);
        // Port 0 takes no datagrams, and the kernel says so.
        let refused = client.connect("127.0.0.1:0".parse().unwrap()).await;
        assert!(refused.is_err());
    }

    /// An idle connection must not wake the process.
    #[tokio::test(flavor = "local")]
    async fn an_idle_connection_sets_no_alarm() {
        pair("127.0.0.1:0", async |_server, far, client, near| {
            write_all(&near, b"hello").await.unwrap();
            far.readable().await.unwrap();
            eventually("the alarm stays set", || client.0.alarm.get().is_none()).await;
        })
        .await;
    }

    /// Peers that send without being read hold no more than the memory given.
    #[tokio::test(flavor = "local")]
    async fn unread_data_stays_within_the_memory() {
        let (server, at) = Endpoint::bind("127.0.0.1:0").await;
        let (client, _) = Endpoint::bind("127.0.0.1:0").await;
        let data = vec![1; 2 * MIB];
        let mut incoming = server.listen();
        let mut streams = Vec::new();
        for _ in 0..12 {
            let near = client.connect(at).await.unwrap();
            streams.push((near, incoming.recv().await.unwrap()));
        }
        let writes = streams.iter().map(|(near, _)| near);
        for near in writes {
            let write = write_all(near, &data);
            let stuck = tokio::time::timeout(Duration::from_millis(100), write).await;
            assert!(stuck.is_err(), "the peer took more than its window");
        }
        let held = server.0.held.get();
        assert!((3 * MIB..=5 * MIB).contains(&held), "{held} bytes held");
    }

    #[tokio::test(flavor = "local")]
    async fn connections_are_taken_only_while_someone_waits_for_them() {
        let (server, at) = Endpoint::bind("127.0.0.1:0").await;
        let (client, _) = Endpoint::bind("127.0.0.1:0").await;
        // Long enough for a slow server to have turned away the first.
        let soon = Duration::from_millis(500);
        let connect = async || tokio::time::timeout(soon, client.connect(at)).await;
        assert!(!server.is_listening());
        assert!(connect().await.is_err());
        let incoming = server.listen();
        assert!(server.is_listening());
        let mut streams = Vec::new();
        for _ in 0..WAITING {
            streams.push(client.connect(at).await.unwrap());
        }
        assert!(connect().await.is_err());
        assert_eq!(server.connections(), WAITING);
        drop(incoming);
        assert!(!server.is_listening());
        assert_eq!(server.connections(), 0, "those nobody took are reset");
        assert!(connect().await.is_err());

        let mut incoming = server.listen();
        drop(server);
        assert!(incoming.recv().await.is_none());
    }

    #[tokio::test(flavor = "local")]
    async fn a_syn_sent_again_is_answered_again() {
        let (server, at) = Endpoint::bind("127.0.0.1:0").await;
        let mut incoming = server.listen();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut connection = Connection::connect(u16::MAX, 5, 0);
        let mut syn = Vec::new();
        connection.flush(0, &mut |datagram| {
            syn = datagram.to_vec();
            true
        });
        for _ in 0..2 {
            client.send_to(&syn, at).await.unwrap();
            let mut answer = [0; 100];
            let length = client.recv(&mut answer).await.unwrap();
            let header = packet::parse(&answer[..length]).unwrap().header;
            assert_eq!((header.kind, header.id), (Kind::State, u16::MAX));
            assert_eq!((header.ack, server.connections()), (5, 1));
        }
        let peer = incoming.try_recv().unwrap().peer_addr();
        assert_eq!(peer, client.local_addr().unwrap());
        assert!(incoming.try_recv().is_err());
    }

    /// Two peers may choose the same number: neither knows of the other.
    #[tokio::test(flavor = "local")]
    async fn peers_with_the_same_id_are_told_apart() {
        let (server, at) = Endpoint::bind("127.0.0.1:0").await;
        let mut incoming = server.listen();
        for count in 1..=2 {
            let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let mut connection = Connection::connect(7, 5, 0);
            let mut syn = Vec::new();
            connection.flush(0, &mut |datagram| {
                syn = datagram.to_vec();
                true
            });
            client.send_to(&syn, at).await.unwrap();
            let mut buffer = [0; 100];
            let answer = client.recv(&mut buffer);
            let answer = tokio::time::timeout(Duration::from_secs(1), answer).await;
            assert!(answer.is_ok(), "peer {count} is not answered");
            assert_eq!(server.connections(), count);
        }
        let (one, two) = (incoming.try_recv().unwrap(), incoming.try_recv().unwrap());
        drop(one);
        eventually("the first stays", || server.connections() == 1).await;
        drop(two);
        eventually("the second stays", || server.connections() == 0).await;
    }

    #[tokio::test(flavor = "local")]
    async fn other_datagrams_pass_through() {
        let (server, at) = Endpoint::bind("127.0.0.1:0").await;
        let (client, from) = Endpoint::bind("127.0.0.1:0").await;
        let (sender, mut others) = mpsc::channel(8);
        server.pass_others(sender);
        client.socket().writable().await.unwrap();
        for _ in 0..20 {
            client.socket().try_send_to(b"d1:y1:qe", at).unwrap();
        }
        let _incoming = server.listen();
        // Its datagrams come after those: once it is answered, all of them were read.
        client.connect(at).await.unwrap();
        assert_eq!(others.len(), 8);
        let datagram = others.recv().await.unwrap();
        assert_eq!(datagram, (b"d1:y1:qe".to_vec(), from));
    }
}

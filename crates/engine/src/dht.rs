//! A client of the DHT (BEP 5, 32) that only reads (BEP 43): it finds the peers of a torrent,
//! does not announce, and answers no queries.
//!
//! The socket and the task that serves it live as long as there is a search. Between searches
//! only the nodes that answered are kept.

mod lookup;
#[cfg(test)]
mod model;

use std::cell::{Cell, RefCell};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::rc::Rc;
use std::time::Instant;

use tokio::net::UdpSocket;
use tokio::sync::Notify;
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::spawn_local;
use tsr_wire::krpc::{Id, MAX_PACKET};

use lookup::Core;

/// Well-known nodes, asked when no other is known.
const ROUTERS: [&str; 4] = [
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "router.utorrent.com:6881",
    "dht.libtorrent.org:25401",
];

/// The client; clones share the socket and the nodes.
#[derive(Clone)]
pub struct Dht(Rc<Shared>);

struct Shared {
    core: RefCell<Core>,
    routers: Vec<String>,
    running: Cell<bool>,
    wake: Notify,
}

/// A search for the peers of one torrent; dropping it ends it.
pub struct Search {
    key: u64,
    shared: Rc<Shared>,
    peers: UnboundedReceiver<SocketAddr>,
}

impl Default for Dht {
    fn default() -> Dht {
        Dht::new()
    }
}

impl Dht {
    pub fn new() -> Dht {
        Dht::with(ROUTERS.map(str::to_owned).into(), is_public)
    }

    fn with(routers: Vec<String>, public: fn(IpAddr) -> bool) -> Dht {
        Dht(Rc::new(Shared {
            core: RefCell::new(Core::new(public)),
            routers,
            running: Cell::new(false),
            wake: Notify::new(),
        }))
    }

    /// Takes the node a peer runs: its address with the port of its `Port` message.
    pub fn add_node(&self, address: SocketAddr) {
        self.0.core.borrow_mut().hint(address);
        self.0.wake.notify_one();
    }

    /// Starts to look for the peers of a torrent. Must be called inside a `LocalSet`.
    pub fn search(&self, info_hash: Id) -> io::Result<Search> {
        let shared = &self.0;
        if !shared.running.get() {
            let (socket, v6) = open()?;
            shared.core.borrow_mut().v6 = v6;
            shared.running.set(true);
            spawn_local(run(Stop(Rc::clone(shared)), socket));
        }
        let (out, peers) = mpsc::unbounded_channel();
        let key = shared.core.borrow_mut().start(info_hash, out);
        shared.wake.notify_one();
        Ok(Search {
            key,
            shared: Rc::clone(shared),
            peers,
        })
    }
}

impl Search {
    /// The peers found since the last call, each once; waits for the first. `None` when the
    /// search is over, which takes seconds; a new one may find more. It ends at once if there is
    /// no network, so the caller must pause between searches.
    pub async fn next(&mut self) -> Option<Vec<SocketAddr>> {
        let mut peers = Vec::new();
        let count = self.peers.recv_many(&mut peers, usize::MAX).await;
        (count > 0).then_some(peers)
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.shared.core.borrow_mut().cancel(self.key);
        self.shared.wake.notify_one();
    }
}

/// Ends the searches with the task that serves them, even if it panics.
struct Stop(Rc<Shared>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.running.set(false);
        self.0.core.borrow_mut().clear();
    }
}

async fn run(stop: Stop, socket: UdpSocket) {
    let shared = &stop.0;
    let mapped = socket.local_addr().is_ok_and(|address| address.is_ipv6());
    let mut packet = [0; MAX_PACKET];
    loop {
        // Before the first event of the socket tokio takes it for one that would block.
        if socket.writable().await.is_err() {
            return;
        }
        let deadline = {
            let mut core = shared.core.borrow_mut();
            core.poll(Instant::now(), |to, packet| {
                let to = match to {
                    SocketAddr::V4(v4) if mapped => {
                        SocketAddr::from((v4.ip().to_ipv6_mapped(), v4.port()))
                    }
                    to => to,
                };
                socket.try_send_to(packet, to).is_ok()
            });
            for key in core.stuck(shared.routers.len()) {
                for name in &shared.routers {
                    spawn_local(resolve(Rc::clone(shared), key, name.clone()));
                }
            }
            if core.is_idle() {
                return;
            }
            core.deadline()
        };
        let timeout = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            received = socket.recv_from(&mut packet) => match received {
                Ok((length, from)) => {
                    let from = SocketAddr::new(from.ip().to_canonical(), from.port());
                    shared.core.borrow_mut().receive(from, &packet[..length]);
                }
                Err(_) => return,
            },
            () = shared.wake.notified() => {}
            () = timeout => {}
        }
    }
}

async fn resolve(shared: Rc<Shared>, key: u64, name: String) {
    let found = tokio::net::lookup_host(name).await;
    shared
        .core
        .borrow_mut()
        .resolved(key, found.into_iter().flatten());
    shared.wake.notify_one();
}

/// One socket for both families, and whether there is a way to IPv6. Where a socket of IPv6 does
/// not reach IPv4 (`net.ipv6.bindv6only`), IPv4 is chosen: its DHT is the larger.
fn open() -> io::Result<(UdpSocket, bool)> {
    let bind = |ip: IpAddr| std::net::UdpSocket::bind((ip, 0));
    // Connecting a datagram socket sends nothing: it only looks the route up.
    let routed =
        |from: IpAddr, to: IpAddr| bind(from).is_ok_and(|socket| socket.connect((to, 53)).is_ok());
    let v4 = Ipv4Addr::new(8, 8, 8, 8);
    let v6 = Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888);
    let (any4, any6) = (Ipv4Addr::UNSPECIFIED.into(), Ipv6Addr::UNSPECIFIED.into());
    let both = routed(any6, v4.to_ipv6_mapped().into()) || !routed(any4, v4.into());
    let v6 = both && routed(any6, v6.into());
    let socket = bind(if v6 { any6 } else { any4 })?;
    socket.set_nonblocking(true)?;
    Ok((UdpSocket::from_std(socket)?, v6))
}

/// Whether an address is one of the Internet: only such addresses are taken from strangers, who
/// could otherwise have us knock on the machines of our own network.
pub fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(matches!(a, 0 | 10 | 127 | 224..)
                || a == 100 && b & 0xc0 == 64
                || a == 172 && b & 0xf0 == 16
                || a == 198 && b & 0xfe == 18
                || matches!(
                    (a, b, c),
                    (169, 254, _)
                        | (192, 168, _)
                        | (192, 0, 0 | 2)
                        | (198, 51, 100)
                        | (203, 0, 113)
                ))
        }
        // Teredo (2001::/32) and 6to4 (2002::/16) lead to IPv4 addresses of their own.
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            a & 0xe000 == 0x2000 && !matches!((a, b), (0x2001, 0 | 0xdb8) | (0x2002, _))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::Duration;

    use tokio::task::LocalSet;
    use tokio::time::timeout;

    use super::model::Net;
    use super::*;

    const SOON: Duration = Duration::from_secs(20);

    /// Runs nodes on addresses of their own in 127.0.0.0/8 and gives a client that knows them.
    async fn network(seed: u64) -> (Dht, Rc<RefCell<Net>>) {
        let net = Net::new(seed, 60, (10, 8), |_, at| {
            SocketAddr::from(([127, seed as u8, at as u8 + 1, 1], 6881))
        });
        let addresses: Vec<_> = net.nodes.iter().map(|node| node.address).collect();
        let net = Rc::new(RefCell::new(net));
        for address in addresses {
            let socket = UdpSocket::bind(address).await.unwrap();
            let net = Rc::clone(&net);
            spawn_local(async move {
                let mut query = [0; 512];
                loop {
                    let (length, from) = socket.recv_from(&mut query).await.unwrap();
                    let answer = net.borrow_mut().answer(address, &query[..length]);
                    if let Some(answer) = answer {
                        socket.send_to(&answer, from).await.unwrap();
                    }
                }
            });
        }
        let routers = net
            .borrow()
            .routers()
            .map(|node| node.to_string())
            .collect();
        (Dht::with(routers, |_| true), net)
    }

    async fn all(search: &mut Search) -> HashSet<SocketAddr> {
        let mut found = HashSet::new();
        while let Some(peers) = timeout(SOON, search.next()).await.unwrap() {
            assert!(!peers.is_empty());
            for peer in peers {
                assert!(found.insert(peer), "{peer} came twice");
            }
        }
        found
    }

    async fn stopped(dht: &Dht) {
        timeout(SOON, async {
            while dht.0.running.get() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn searches_share_a_socket_and_close_it() {
        LocalSet::new()
            .run_until(async {
                let (dht, net) = network(81).await;
                let hash = net.borrow().target;
                let mut searches = [dht.search(hash).unwrap(), dht.search(hash).unwrap()];
                let dropped = dht.search(hash).unwrap();
                drop(dropped);
                for search in &mut searches {
                    let found = all(search).await;
                    let expected: HashSet<_> = net.borrow().peers.iter().copied().collect();
                    assert_eq!(found, expected);
                }
                stopped(&dht).await;
                assert_eq!(Rc::strong_count(&dht.0), 3, "a task is left");
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_dropped_search_stops_the_client_and_a_new_one_starts_it() {
        LocalSet::new()
            .run_until(async {
                let (dht, net) = network(82).await;
                let hash = net.borrow().target;
                let mut search = dht.search(hash).unwrap();
                assert!(timeout(SOON, search.next()).await.unwrap().is_some());
                assert!(dht.0.running.get());
                drop(search);
                stopped(&dht).await;
                // Nobody waits for this one: there is no task to wake.
                dht.add_node(net.borrow().nodes[0].address);
                let mut search = dht.search(hash).unwrap();
                assert!(!all(&mut search).await.is_empty());
            })
            .await;
    }

    #[test]
    fn addresses_that_are_not_of_the_internet_are_told() {
        for ip in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "172.31.0.1",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.0.1",
            "198.18.0.1",
            "198.19.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::1",
            "2001::1",
            "2001:db8::1",
            "2002:a00:1::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "100.63.0.1",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.0.1.1",
            "192.167.0.1",
            "198.17.0.1",
            "198.20.0.1",
            "223.255.255.255",
            "::ffff:8.8.8.8",
            "2001:4860:4860::8888",
            "2a00:1450::1",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }
}

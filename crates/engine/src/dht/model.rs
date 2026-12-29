//! A DHT in memory for tests: honest nodes with Kademlia tables, silent ones, and liars.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use tsr_wire::bencode::{self, Value, put_bytes};
use tsr_wire::krpc::{Id, id_start_at};

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    pub fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub fn id(&mut self) -> Id {
        std::array::from_fn(|_| self.next() as u8)
    }

    pub fn v4(&mut self) -> SocketAddr {
        let ip = Ipv4Addr::from_bits(self.next() as u32 % (88 << 24) + (11 << 24));
        SocketAddr::from((ip, 6881))
    }

    pub fn v6(&mut self) -> SocketAddr {
        let ip = Ipv6Addr::from_bits(u128::from(self.next() >> 4 | 0x24 << 56) << 64 | 1);
        SocketAddr::from((ip, 6881))
    }

    /// An id this address may have.
    pub fn fitting_id(&mut self, ip: IpAddr) -> Id {
        let mut id = self.id();
        let start = id_start_at(ip, id[19]).to_be_bytes();
        id[..3].copy_from_slice(&start[..3]);
        id
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Honest,
    Silent,
    /// Claims an id next to the torrent, names other liars and nodes that do not exist.
    Liar,
}

pub struct Node {
    pub id: Id,
    pub address: SocketAddr,
    pub kind: Kind,
    peers: Vec<SocketAddr>,
    table: Vec<usize>,
}

pub struct Net {
    pub rng: Rng,
    pub nodes: Vec<Node>,
    pub target: Id,
    /// The peers honest nodes hold.
    pub peers: Vec<SocketAddr>,
    /// The nodes that were told of us, and the port they were told.
    pub told: Vec<(SocketAddr, u16)>,
    common: usize,
    at: HashMap<SocketAddr, usize>,
}

pub fn distance(a: &Id, b: &Id) -> Id {
    std::array::from_fn(|at| a[at] ^ b[at])
}

impl Net {
    /// Every fourth node is silent. Of the others the 8 closest to the torrent hold 10 peers
    /// each. The ids of `liars` nodes have `common` bytes of the torrent's hash. `address` places
    /// a node.
    pub fn new(
        seed: u64,
        honest: usize,
        (liars, common): (usize, usize),
        address: impl Fn(&mut Rng, usize) -> SocketAddr,
    ) -> Net {
        let mut rng = Rng(seed);
        let target = rng.id();
        let mut nodes = Vec::new();
        for at in 0..honest + liars {
            let address = address(&mut rng, at);
            let (kind, id) = if at < honest {
                let id = if rng.chance(60) {
                    rng.fitting_id(address.ip())
                } else {
                    rng.id()
                };
                let silent = rng.chance(25);
                (if silent { Kind::Silent } else { Kind::Honest }, id)
            } else {
                (Kind::Liar, near(&mut rng, &target, common))
            };
            nodes.push(Node {
                id,
                address,
                kind,
                peers: Vec::new(),
                table: Vec::new(),
            });
        }
        let mut peers = Vec::new();
        let mut order: Vec<_> = (0..honest)
            .filter(|at| nodes[*at].kind == Kind::Honest)
            .collect();
        order.sort_by_key(|at| distance(&nodes[*at].id, &target));
        for at in order.into_iter().take(8) {
            nodes[at].peers = (0..10).map(|_| rng.v4()).collect();
            peers.extend_from_slice(&nodes[at].peers);
        }
        let mut order: Vec<_> = (0..nodes.len()).collect();
        for at in 0..nodes.len() {
            // A table holds 8 nodes for each length of the common prefix.
            for last in (1..order.len()).rev() {
                order.swap(last, rng.below(last + 1));
            }
            let mut counts = [0; 161];
            nodes[at].table = order
                .iter()
                .copied()
                .filter(|other| {
                    let distance = distance(&nodes[at].id, &nodes[*other].id);
                    let same = distance.iter().take_while(|byte| **byte == 0).count();
                    let bits = distance.get(same).map_or(0, |byte| byte.leading_zeros());
                    let count = &mut counts[same * 8 + bits as usize];
                    *count += 1;
                    *other != at && *count <= 8
                })
                .collect();
        }
        let at = nodes
            .iter()
            .enumerate()
            .map(|(at, node)| (node.address, at))
            .collect();
        Net {
            rng,
            nodes,
            target,
            peers,
            told: Vec::new(),
            common,
            at,
        }
    }

    /// A few nodes that do answer, to start from.
    pub fn routers(&self) -> impl Iterator<Item = SocketAddr> {
        self.nodes
            .iter()
            .filter(|node| node.kind == Kind::Honest)
            .map(|node| node.address)
            .take(4)
    }

    /// What the node at an address answers, checking that it was asked as it should be.
    pub fn answer(&mut self, to: SocketAddr, query: &[u8]) -> Option<Vec<u8>> {
        let query = bencode::parse(query).unwrap().dict().unwrap();
        assert_eq!(query.get("ro"), Some(Value::Int(1)));
        let args = query.get("a").unwrap().dict().unwrap();
        assert_eq!(args.get("info_hash"), Some(Value::Bytes(&self.target)));
        let node = &self.nodes[*self.at.get(&to)?];
        if query.get("q") == Some(Value::Bytes(b"announce_peer")) {
            assert_eq!(args.get("implied_port"), Some(Value::Int(1)));
            assert_eq!(args.get("token"), Some(Value::Bytes(&node.id[..4])));
            let port = args.get("port").and_then(Value::int).unwrap();
            self.told.push((to, port as u16));
            return None;
        }
        assert_eq!(query.get("q"), Some(Value::Bytes(b"get_peers")));
        let (named, id): (Vec<_>, Id) = match node.kind {
            Kind::Silent => return None,
            Kind::Honest => {
                let mut table = node.table.clone();
                table.sort_by_key(|at| distance(&self.nodes[*at].id, &self.target));
                let named = table.iter().map(|at| &self.nodes[*at]);
                (
                    named.map(|node| (node.id, node.address)).take(8).collect(),
                    node.id,
                )
            }
            Kind::Liar => {
                let id = node.id;
                let named = (0..200)
                    .map(|_| {
                        let node = &self.nodes[self.rng.below(self.nodes.len())];
                        if node.kind == Kind::Liar {
                            (node.id, node.address)
                        } else {
                            (
                                near(&mut self.rng, &self.target, self.common),
                                self.rng.v4(),
                            )
                        }
                    })
                    .collect();
                (named, id)
            }
        };
        let peers = &self.nodes[self.at[&to]].peers;
        let transaction = query.get("t").unwrap().bytes().unwrap();
        Some(reply(&id, &named, peers, transaction))
    }
}

fn near(rng: &mut Rng, target: &Id, common: usize) -> Id {
    let mut id = rng.id();
    id[..common].copy_from_slice(&target[..common]);
    id
}

/// Where every node sees us.
pub const SEEN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(4, 3, 2, 1)), 4321);

pub fn reply(
    id: &Id,
    nodes: &[(Id, SocketAddr)],
    peers: &[SocketAddr],
    transaction: &[u8],
) -> Vec<u8> {
    let mut out = b"d2:ip".to_vec();
    put_bytes(&mut out, &pack(SEEN));
    out.extend_from_slice(b"1:rd2:id");
    put_bytes(&mut out, id);
    for (name, v6) in [("nodes", false), ("nodes6", true)] {
        let mut packed = Vec::new();
        for (id, address) in nodes.iter().filter(|(_, node)| node.is_ipv6() == v6) {
            packed.extend_from_slice(id);
            packed.extend(pack(*address));
        }
        put_bytes(&mut out, name.as_bytes());
        put_bytes(&mut out, &packed);
    }
    out.extend_from_slice(b"5:token");
    put_bytes(&mut out, &id[..4]);
    out.extend_from_slice(b"6:valuesl");
    for peer in peers {
        put_bytes(&mut out, &pack(*peer));
    }
    out.extend_from_slice(b"ee1:t");
    put_bytes(&mut out, transaction);
    out.extend_from_slice(b"1:y1:re");
    out
}

fn pack(address: SocketAddr) -> Vec<u8> {
    let mut out = match address.ip() {
        IpAddr::V4(ip) => ip.octets().to_vec(),
        IpAddr::V6(ip) => ip.octets().to_vec(),
    };
    out.extend_from_slice(&address.port().to_be_bytes());
    out
}

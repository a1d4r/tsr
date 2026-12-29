//! Which addresses of a swarm to try first. Three of four are dead, and which ones shows before
//! the call: the order comes from a survey of 25 swarms.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

/// The old standard port, on which few still listen, and what clients say that have none.
const DEAD_PORTS: [u16; 3] = [0, 1, 6881];
/// So many ports of one address are mostly those a client had before.
const LEFTOVERS: usize = 3;

/// Who told of an address, the most useful first. Peers name those they are connected to, and of
/// what public trackers name next to nothing answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Pex,
    Dht,
    Tracker,
    Retracker,
}

/// How many ports are known of each host.
pub struct Ports(HashMap<IpAddr, usize>);

impl Ports {
    pub fn of<'a>(peers: impl IntoIterator<Item = &'a SocketAddr>) -> Ports {
        let mut ports = HashMap::new();
        for peer in peers {
            *ports.entry(peer.ip()).or_default() += 1;
        }
        Ports(ports)
    }

    /// The lower, the earlier an address is to be tried, among those that failed equally often.
    pub fn rank(&self, peer: &SocketAddr, source: Source) -> (bool, Source) {
        let ports = self.0.get(&peer.ip()).copied().unwrap_or_default();
        let dead = DEAD_PORTS.contains(&peer.port()) || ports >= LEFTOVERS;
        match source {
            // Even of these every seventh answers, if a peer has named it.
            Source::Pex if dead => (false, Source::Dht),
            source => (dead, source),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dead_go_last_and_those_peers_know_first() {
        use Source::{Dht, Pex, Retracker, Tracker};
        let expected = [
            ("9.0.0.1:50000", Pex),
            ("3.5.0.5:6881", Pex),
            ("4.0.0.1:2", Dht),
            ("4.0.0.1:3", Tracker),
            ("[2001:db8::1]:7000", Retracker),
            ("3.0.0.1:6881", Dht),
            ("2.0.0.1:10", Tracker),
            ("2.0.0.1:20", Tracker),
            ("2.0.0.1:30", Tracker),
            ("1.0.0.1:1", Retracker),
        ]
        .map(|(peer, source)| (peer.parse::<SocketAddr>().unwrap(), source));
        let ports = Ports::of(expected.iter().map(|(peer, _)| peer));
        let mut queue = expected;
        queue.sort_unstable();
        queue.sort_by_key(|(peer, source)| ports.rank(peer, *source));
        assert_eq!(queue, expected);
    }
}

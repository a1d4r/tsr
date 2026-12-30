//! The UDP sockets of the program, one for each family of addresses. uTP and the DHT share them:
//! where a home router lets the one out it lets the other in, and at the port that the nodes of
//! the DHT see, peers find us.

use std::cell::{Cell, RefCell};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};
use std::rc::{Rc, Weak};

use tokio::sync::Notify;
use tsr_utp::Endpoint;

use crate::Mode;

/// What the connections of a socket may hold together.
const MEMORY: usize = 4 << 20;
/// A port counts when it was named so many times more often than others, and no lead is longer
/// than the second number: another port soon wins once the router has changed it.
const LEAD: (u8, u8) = (3, 8);

#[derive(Default)]
pub struct Udp {
    sockets: RefCell<[Weak<Endpoint>; 2]>,
    votes: [Cell<Vote>; 2],
    pub changed: Notify,
    /// Whether to use IPv6.
    pub ipv6: Cell<Mode>,
}

/// The port most nodes name. Some lie, and some are reached by another way; behind a router that
/// takes a port for every address no port leads.
#[derive(Clone, Copy, Default)]
struct Vote {
    port: u16,
    lead: u8,
}

impl Vote {
    fn count(&mut self, port: u16) {
        if port == self.port {
            self.lead = LEAD.1.min(self.lead + 1);
        } else if self.lead == 0 {
            *self = Vote { port, lead: 1 };
        } else {
            self.lead -= 1;
        }
    }
}

/// Whether there is a way to the Internet over IPv6. Connecting a datagram socket sends nothing: it
/// only looks the route up.
fn has_v6() -> bool {
    let to = Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888);
    UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).is_ok_and(|socket| socket.connect((to, 53)).is_ok())
}

impl Udp {
    /// Whether IPv6 is used now.
    pub fn v6(&self) -> bool {
        match self.ipv6.get() {
            Mode::Never => false,
            Mode::Auto => has_v6(),
            Mode::Always => true,
        }
    }

    /// The socket for a family, opened if nobody holds one. Must be called inside a `LocalSet`.
    pub fn open(&self, v6: bool) -> io::Result<Rc<Endpoint>> {
        if v6 && !self.v6() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let at = usize::from(v6);
        if let Some(socket) = self.sockets.borrow()[at].upgrade() {
            return Ok(socket);
        }
        let any: IpAddr = match v6 {
            true => Ipv6Addr::UNSPECIFIED.into(),
            false => Ipv4Addr::UNSPECIFIED.into(),
        };
        let socket = UdpSocket::bind((any, 0))?;
        socket.set_nonblocking(true)?;
        let socket = tokio::net::UdpSocket::from_std(socket)?;
        let endpoint = Rc::new(Endpoint::new(socket, MEMORY));
        self.sockets.borrow_mut()[at] = Rc::downgrade(&endpoint);
        self.votes[at].set(Vote::default());
        Ok(endpoint)
    }

    /// The port to tell others: the one they see, or while that is not known the socket's own.
    /// `None` without a socket.
    pub fn port(&self, v6: bool) -> Option<u16> {
        let at = usize::from(v6);
        let socket = self.sockets.borrow()[at].upgrade()?;
        let vote = self.votes[at].get();
        if vote.lead >= LEAD.0 {
            return Some(vote.port);
        }
        Some(socket.socket().local_addr().ok()?.port())
    }

    /// Waits until the port to tell others is not `told`.
    pub async fn moved(&self, told: u16, port: impl Fn() -> Option<u16>) {
        loop {
            let changed = self.changed.notified();
            if port().is_some_and(|port| port != told) {
                return;
            }
            changed.await;
        }
    }

    /// A node has seen our datagrams come from this port.
    pub(super) fn seen(&self, v6: bool, port: u16) {
        let vote = &self.votes[usize::from(v6)];
        let mut next = vote.get();
        next.count(port);
        if vote.replace(next).lead < LEAD.0 && next.lead == LEAD.0 {
            self.changed.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::task::LocalSet;

    #[tokio::test]
    async fn the_port_most_nodes_name_is_told() {
        let test = async {
            let udp = Udp::default();
            assert_eq!(udp.port(false), None);
            let socket = udp.open(false).unwrap();
            assert!(Rc::ptr_eq(&socket, &udp.open(false).unwrap()));
            let own = socket.socket().local_addr().unwrap().port();
            // A router that gives every address another port.
            (1..100).for_each(|port| udp.seen(false, port));
            assert_eq!(udp.port(false), Some(own));
            let votes = async {
                for port in [7, 7, 9, 7, 7, 7] {
                    udp.seen(false, port);
                    tokio::task::yield_now().await;
                }
            };
            tokio::join!(udp.moved(own, || udp.port(false)), votes);
            for _ in 0..100 {
                udp.seen(false, 7);
            }
            udp.seen(false, 9);
            assert_eq!(udp.port(false), Some(7));
            (0..20).for_each(|_| udp.seen(false, 9));
            assert_eq!(udp.port(false), Some(9));
            assert_eq!(udp.port(true), None);

            drop(socket);
            assert_eq!(udp.port(false), None);
            let socket = udp.open(false).unwrap();
            let own = socket.socket().local_addr().unwrap().port();
            assert_eq!(udp.port(false), Some(own), "the old votes count no more");
        };
        LocalSet::new().run_until(test).await;
    }
}

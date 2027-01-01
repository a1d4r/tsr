//! Many datagrams by one call to the system, where it can do that.

use std::cell::RefCell;
use std::io::{self, ErrorKind, IoSliceMut};
use std::net::SocketAddr;

use quinn_udp::{BATCH_SIZE, RecvMeta, Transmit, UdpSockRef, UdpSocketState};
use tokio::io::Interest;
use tokio::net::UdpSocket;

/// The largest datagram there is. As many come together as fit in that, too.
const DATAGRAM: usize = 64 << 10;
/// How many calls to receive one call makes.
const CALLS: usize = if BATCH_SIZE < 8 { BATCH_SIZE } else { 8 };
/// The most bytes and datagrams that go together.
const MOST: (usize, usize) = (60_000, 64);

/// Reads datagrams.
pub struct Receiver {
    buffer: Box<[u8]>,
    metas: [RecvMeta; CALLS],
}

impl Receiver {
    pub fn new() -> Receiver {
        Receiver {
            buffer: vec![0; CALLS * DATAGRAM].into_boxed_slice(),
            metas: [RecvMeta::default(); CALLS],
        }
    }

    /// Hands over what one call to the system gives, and says how many datagrams that was.
    pub fn receive(
        &mut self,
        socket: &UdpSocket,
        batches: &UdpSocketState,
        mut take: impl FnMut(&[u8], SocketAddr),
    ) -> io::Result<usize> {
        let mut parts = self.buffer.as_chunks_mut::<DATAGRAM>().0.iter_mut();
        let mut parts: [_; CALLS] =
            std::array::from_fn(|_| IoSliceMut::new(parts.next().map_or(&mut [], |part| part)));
        let metas = &mut self.metas;
        let calls = socket.try_io(Interest::READABLE, || {
            batches.recv(UdpSockRef::from(socket), &mut parts, metas)
        })?;
        let mut count = 0;
        for (part, meta) in parts.iter().zip(&*metas).take(calls) {
            // An empty datagram has no stride, and nobody misses it.
            for datagram in part[..meta.len].chunks(meta.stride.max(1)) {
                take(datagram, meta.addr);
                count += 1;
            }
        }
        Ok(count)
    }
}

/// Datagrams to one peer that are to go together: all are as long as the first, but the last may be
/// shorter.
#[derive(Default)]
pub struct Outbox(RefCell<Batch>);

#[derive(Default)]
struct Batch {
    to: Option<SocketAddr>,
    bytes: Vec<u8>,
    /// The length of the first.
    length: usize,
    count: usize,
}

impl Batch {
    fn takes(&self, datagram: &[u8]) -> bool {
        self.count < MOST.1
            && self.bytes.len() + datagram.len() <= MOST.0
            && self.bytes.len() == self.count * self.length
            && datagram.len() <= self.length
    }
}

impl Outbox {
    /// Adds a datagram, and sends those before it when it cannot go with them. `false` means that
    /// the socket takes no more, and this one neither.
    pub fn put(
        &self,
        socket: &UdpSocket,
        batches: &UdpSocketState,
        datagram: &[u8],
        to: SocketAddr,
    ) -> io::Result<bool> {
        let together = {
            let batch = self.0.borrow();
            batches.max_gso_segments() > 1 && batch.to == Some(to) && batch.takes(datagram)
        };
        let sent = match together {
            true => Ok(true),
            false => self.send(socket, batches),
        };
        if matches!(sent, Ok(false)) {
            return sent;
        }
        let mut batch = self.0.borrow_mut();
        if !together {
            (batch.to, batch.length) = (Some(to), datagram.len());
        }
        batch.bytes.extend_from_slice(datagram);
        batch.count += 1;
        sent
    }

    /// Sends what there is. `false` means that the socket takes no more: it stays for the next call.
    pub fn send(&self, socket: &UdpSocket, batches: &UdpSocketState) -> io::Result<bool> {
        let mut batch = self.0.borrow_mut();
        let Some(to) = batch.to else {
            return Ok(true);
        };
        let one = || socket.try_send_to(&batch.bytes, to).map(drop);
        let sent = match batch.count {
            1 => one(),
            _ => {
                let transmit = Transmit {
                    destination: to,
                    ecn: None,
                    contents: &batch.bytes,
                    segment_size: Some(batch.length),
                    src_ip: None,
                };
                let together = socket.try_io(Interest::WRITABLE, || {
                    batches.try_send(UdpSockRef::from(socket), &transmit)
                });
                match together {
                    Err(error) if error.kind() != ErrorKind::WouldBlock => {
                        // Not every network can. One that is not taken now is one that gets lost.
                        let each = batch.bytes.chunks(batch.length);
                        each.map(|datagram| socket.try_send_to(datagram, to).map(drop))
                            .fold(Ok(()), Result::and)
                            .or_else(|error| match error.kind() {
                                ErrorKind::WouldBlock => Ok(()),
                                _ => Err(error),
                            })
                    }
                    sent => sent,
                }
            }
        };
        if let Err(error) = &sent
            && error.kind() == ErrorKind::WouldBlock
        {
            return Ok(false);
        }
        batch.to = None;
        batch.bytes.clear();
        batch.count = 0;
        sent.map(|()| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "local")]
    async fn datagrams_of_any_length_come_one_by_one() {
        let near = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let far = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let [sends, takes] =
            [&near, &far].map(|socket| UdpSocketState::new(UdpSockRef::from(socket)).unwrap());
        let to = far.local_addr().unwrap();
        near.writable().await.unwrap();
        // The third is the last that may go with the first two, and nothing may follow it.
        let lengths = [900, 900, 20, 20, 900, 1200, 1200, 1200, 7];
        let sent: Vec<Vec<u8>> = (0..)
            .zip(lengths)
            .map(|(n, length)| vec![n; length])
            .collect();
        let outbox = Outbox::default();
        for datagram in &sent {
            assert!(outbox.put(&near, &sends, datagram, to).unwrap());
        }
        assert!(outbox.send(&near, &sends).unwrap());
        // One with nothing in it is passed over.
        near.send_to(&[], to).await.unwrap();
        near.send_to(b"end", to).await.unwrap();
        let (mut receiver, mut received) = (Receiver::new(), Vec::new());
        while received.last().is_none_or(|last| last != b"end") {
            far.readable().await.unwrap();
            let got = receiver.receive(&far, &takes, |datagram, from| {
                assert_eq!(from, near.local_addr().unwrap());
                received.push(datagram.to_vec());
            });
            // Not all may be there yet: macOS delivers them a moment after they are sent.
            let fine = match got {
                Ok(count) => count <= sent.len() + 1,
                Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
            };
            assert!(fine || received.is_empty());
        }
        received.pop();
        assert!(received == sent);
    }
}

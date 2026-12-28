//! Two connections and a network that loses, repeats and reorders as the input says: each side
//! reads what the other has written, and once the network works again, all of it.

#![no_main]

use std::io::{IoSlice, IoSliceMut};

use libfuzzer_sys::fuzz_target;
use tsr_utp::Micros;
use tsr_utp::connection::Connection;
use tsr_utp::packet::{Kind, parse};

struct Side {
    connection: Connection,
    written: usize,
    read: usize,
    ended: bool,
}

fn byte_at(at: usize) -> u8 {
    (at * 31 + at / 251) as u8
}

fuzz_target!(|data: &[u8]| {
    let Some((&[start, limit], input)) = data.split_first_chunk() else {
        return;
    };
    let mut now: Micros = 0;
    let seq = u16::from_be_bytes([0xff, start]);
    let mut near = Connection::connect(9, seq, now);
    let mut wires = Vec::new();
    near.flush(now, &mut |datagram| {
        wires.push((0, datagram.to_vec()));
        true
    });
    let mut far = Connection::accept(&parse(&wires[0].1).unwrap().header, !seq, now);
    far.set_limit(usize::from(limit) << 12);
    let mut sides = [near, far].map(|connection| Side {
        connection,
        written: 0,
        read: 0,
        ended: false,
    });
    // After the input a network without faults, until all is delivered.
    let faults = input.iter().take(600).map(|byte| Some(*byte));
    let mut quiet = 0;
    for step in faults.chain(std::iter::repeat(None)) {
        match step {
            Some(what) => {
                let at = usize::from(what >> 3) % wires.len().max(1);
                let side = &mut sides[usize::from(what >> 3 & 1)];
                match what & 7 {
                    0 | 1 if !wires.is_empty() => deliver(&mut sides, wires.remove(at), now),
                    2 if !wires.is_empty() => deliver(&mut sides, wires[at].clone(), now),
                    3 if !wires.is_empty() => drop(wires.swap_remove(at)),
                    4 => now += Micros::from(what) << 11,
                    5 => {
                        let size = usize::from(what >> 4) * 250;
                        let bytes: Vec<u8> = (side.written..).take(size).map(byte_at).collect();
                        if let Ok(n) = side.connection.write(&[IoSlice::new(&bytes)]) {
                            side.written += n;
                        }
                    }
                    6 => read(side),
                    _ => {}
                }
            }
            None => {
                for side in &mut sides {
                    side.connection.shutdown();
                    read(side);
                }
                for wire in std::mem::take(&mut wires) {
                    deliver(&mut sides, wire, now);
                }
                let due = sides
                    .iter()
                    .filter_map(|side| side.connection.timeout())
                    .min();
                now = now.max(due.unwrap_or(now));
                quiet += 1;
                assert!(quiet < 100_000, "nothing comes to an end");
            }
        }
        for (by, side) in sides.iter_mut().enumerate() {
            side.connection.expire(now);
            side.connection.flush(now, &mut |datagram| {
                wires.push((by, datagram.to_vec()));
                true
            });
        }
        // A long silence of the input's making ends a connection, and rightly.
        if sides.iter().any(|side| side.connection.error().is_some()) {
            assert!(quiet < 5, "a connection dies on a good network");
            return;
        }
        if sides
            .iter()
            .all(|side| side.ended && side.connection.is_done())
        {
            assert_eq!(
                [sides[0].read, sides[1].read],
                [sides[1].written, sides[0].written]
            );
            return;
        }
    }
});

fn deliver(sides: &mut [Side; 2], (by, datagram): (usize, Vec<u8>), now: Micros) {
    let packet = parse(&datagram).unwrap();
    assert!(by == 0 || packet.header.kind != Kind::Syn);
    sides[1 - by].connection.receive(&packet, now);
}

fn read(side: &mut Side) {
    let mut buffer = [0; 3000];
    while let Ok(n) = side.connection.read(&mut [IoSliceMut::new(&mut buffer)]) {
        for (i, byte) in buffer[..n].iter().enumerate() {
            assert_eq!(*byte, byte_at(side.read + i), "at {}", side.read + i);
        }
        side.read += n;
        if n == 0 {
            side.ended = true;
            return;
        }
    }
}

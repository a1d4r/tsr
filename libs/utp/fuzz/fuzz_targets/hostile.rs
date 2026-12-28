//! A peer that sends anything, numbers close to the right ones above all: no panic, no memory
//! beyond the limit, no datagrams without end.

#![no_main]

use std::io::{IoSlice, IoSliceMut};

use libfuzzer_sys::fuzz_target;
use tsr_utp::connection::{Connection, MAX_LIMIT, MIN_LIMIT, PACKET};
use tsr_utp::packet::{Header, Kind, Packet, parse};

fuzz_target!(|data: &[u8]| {
    static PAYLOAD: [u8; 65000] = [7; 65000];
    let mut input = data.iter().copied();
    let mut byte = || input.next();
    let (Some(start), Some(limit)) = (byte(), byte()) else {
        return;
    };
    let mut now = 0;
    // The last packet each side has sent.
    let mut ours = Header {
        kind: Kind::Syn,
        id: 1,
        timestamp: 0,
        delay: 0,
        window: 1 << 20,
        seq: 0xfff0,
        ack: 0,
    };
    let mut seq = 0xffe0_u16;
    let mut connection = match start & 1 {
        0 => Connection::connect(1, 0xfff0, now),
        _ => Connection::accept(&ours, 0xfff0, now),
    };
    let limit = usize::from(limit) << 13;
    connection.set_limit(limit);
    let limit = limit.clamp(MIN_LIMIT, MAX_LIMIT);
    while let Some(what) = byte() {
        match what & 7 {
            0..=3 => {
                let (Some(ahead), Some(back), Some(sizes)) = (byte(), byte(), byte()) else {
                    break;
                };
                let kind = [Kind::Data, Kind::State, Kind::Fin, Kind::Data][usize::from(what & 3)];
                let kind = match what {
                    0xf8 => Kind::Reset,
                    0xf0 => Kind::Syn,
                    _ => kind,
                };
                let sack: Vec<u8> = (0..sizes & 15).filter_map(|_| byte()).collect();
                let header = Header {
                    kind,
                    id: connection.id(),
                    timestamp: now as u32,
                    delay: u32::from(back) << 24 | u32::from(ahead) << 12,
                    window: u32::from(sizes) << 12,
                    seq: seq.wrapping_add_signed(i16::from(ahead as i8) * i16::from(what >> 4)),
                    ack: ours.seq.wrapping_sub(back.into()).wrapping_add(1),
                };
                if ahead == 1 {
                    seq = seq.wrapping_add(1);
                }
                connection.receive(
                    &Packet {
                        header,
                        sack: (!sack.is_empty()).then_some(&sack),
                        payload: &PAYLOAD[..usize::from(sizes >> 4) * 4300],
                    },
                    now,
                );
            }
            4 => {
                let mut buffer = [0; 5000];
                let _ = connection.read(&mut [IoSliceMut::new(&mut buffer)]);
            }
            5 => {
                let size = usize::from(what >> 3) * 1000;
                let _ = connection.write(&[IoSlice::new(&PAYLOAD[..size])]);
            }
            6 => {
                now += 1 << (what >> 3);
                connection.expire(now);
            }
            _ if what == 0xff => connection.shutdown(),
            _ if what == 0xf7 => connection.abandon(now),
            _ => {}
        }
        let mut sent = 0;
        let flushed = connection.flush(now, &mut |datagram| {
            assert!(datagram.len() <= PACKET);
            ours = parse(datagram).unwrap().header;
            sent += datagram.len();
            what != 0x17
        });
        assert!(sent <= 2 * MAX_LIMIT);
        // The buffer of what is received may be twice as large as what is in it.
        assert!(connection.held() <= 2 * (limit + MIN_LIMIT) + limit);
        if flushed && let Some(at) = connection.timeout() {
            assert!(at > now || what & 7 != 6, "a timer that is due stays due");
        }
    }
});

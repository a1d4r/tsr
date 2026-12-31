//! What stands before a peer to make it one that takes only encrypted connections, or only uTP.

use std::cell::Cell;
use std::io::{self, IoSlice, IoSliceMut};
use std::iter;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::rc::Rc;
use std::time::{Duration, Instant};

use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};
use tokio::task::spawn_local;
use tsr_utp::{Endpoint, connection::Connection, packet};
use tsr_wire::mse::{self, KEY, Rc4};
use tsr_wire::peer::Handshake;

pub const PLAIN: u8 = 1;
pub const RC4: u8 = 2;

/// A port of an address in both protocols. The engine calls over both: at one that is not taken
/// the stand of another test may answer, which has the same film.
pub async fn port(address: impl Into<IpAddr>) -> (TcpSocket, UdpSocket) {
    port_of(address, iter::repeat(0)).await
}

/// The first of these ports that is free.
pub async fn port_of(
    address: impl Into<IpAddr>,
    ports: impl IntoIterator<Item = u16>,
) -> (TcpSocket, UdpSocket) {
    let address = address.into();
    for port in ports {
        let tcp = TcpSocket::new_v4().unwrap();
        // Windows keeps some ports from one protocol and not from the other.
        match tcp.bind((address, port).into()) {
            // No port would help, and there is no end to them.
            Err(error) if error.kind() == io::ErrorKind::AddrNotAvailable => {
                panic!("{address}: {error}")
            }
            Ok(()) => {
                if let Ok(udp) = UdpSocket::bind(tcp.local_addr().unwrap()).await {
                    return (tcp, udp);
                }
            }
            Err(_) => {}
        }
    }
    panic!("no port is free");
}

/// Takes encrypted handshakes, chooses this method and counts the connections it hung up on.
pub async fn encrypted(
    peer: SocketAddr,
    hash: [u8; 20],
    method: u8,
) -> (SocketAddr, Rc<Cell<usize>>) {
    let (socket, taken) = port(Ipv4Addr::LOCALHOST).await;
    let listener = tight(socket).listen(16).unwrap();
    let address = listener.local_addr().unwrap();
    let refused = Rc::new(Cell::new(0));
    let count = Rc::clone(&refused);
    spawn_local(async move {
        let _taken = taken;
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let count = Rc::clone(&count);
            spawn_local(async move {
                if stream.peek(&mut [0]).await.is_ok() {
                    let _ = decrypt(stream, peer, hash, method, &count).await;
                }
            });
        }
    });
    (address, refused)
}

/// A socket that does not hide it when the other side reads nothing.
fn tight(socket: TcpSocket) -> TcpSocket {
    socket.set_recv_buffer_size(1 << 16).unwrap();
    socket.set_send_buffer_size(1 << 16).unwrap();
    socket
}

fn hashed(parts: &[&[u8]]) -> [u8; 20] {
    let mut hash = Sha1::new();
    parts.iter().for_each(|part| hash.update(part));
    hash.finalize().into()
}

async fn decrypt(
    mut stream: TcpStream,
    peer: SocketAddr,
    hash: [u8; 20],
    method: u8,
    refused: &Cell<usize>,
) -> io::Result<()> {
    let mut first = [0; 20];
    stream.read_exact(&mut first).await?;
    if first == *b"\x13BitTorrent protocol" {
        refused.set(refused.get() + 1);
        return Ok(());
    }
    // The key 1 makes the shared secret 1, whatever the other key is.
    let mut key = [0; KEY];
    key[KEY - 1] = 1;
    let shared = key;
    stream.write_all(&[&key[..], &[3; 100]].concat()).await?;
    let mark = hashed(&[b"req1", &shared]);
    let mut input = Vec::new();
    let start = loop {
        assert!(stream.read_buf(&mut input).await? > 0);
        if let Some(at) = input.windows(20).position(|bytes| bytes == mark) {
            break at + 40;
        }
    };
    let mut receive = Rc4::new(&hashed(&[b"keyA", &shared, &hash]));
    let mut send = Rc4::new(&hashed(&[b"keyB", &shared, &hash]));
    while input.len() < start + 14 {
        assert!(stream.read_buf(&mut input).await? > 0);
    }
    input.drain(..start);
    receive.apply(&mut input[..14]);
    // A plain stream is not offered.
    assert_eq!(input[..12], [&[0; 11][..], &[RC4]].concat());
    let pad = usize::from(u16::from_be_bytes([input[12], input[13]]));
    let whole = 14 + pad + 2 + Handshake::LEN;
    while input.len() < whole {
        assert!(stream.read_buf(&mut input).await? > 0);
    }
    assert_eq!(input.len(), whole, "more was sent before the choice");
    receive.apply(&mut input[14..]);
    let mut to = tight(TcpSocket::new_v4()?).connect(peer).await?;
    to.write_all(&input[16 + pad..]).await?;
    let mut answer = [&[0; 11][..], &[method, 0, 5], &[9; 5]].concat();
    send.apply(&mut answer);
    stream.write_all(&answer).await?;
    let (from, into) = stream.into_split();
    let (back, forth) = to.into_split();
    let secret = |cipher| (method == RC4).then_some(cipher);
    spawn_local(pump(from, forth, secret(receive)));
    pump(back, into, secret(send)).await
}

async fn pump(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    mut cipher: Option<Rc4>,
) -> io::Result<()> {
    let mut buffer = vec![0; 5000];
    loop {
        let count = from.read(&mut buffer).await?;
        if count == 0 {
            return to.shutdown().await;
        }
        if let Some(cipher) = &mut cipher {
            cipher.apply(&mut buffer[..count]);
        }
        to.write_all(&buffer[..count]).await?;
    }
}

/// Takes connections over uTP, one at a time.
pub async fn utp(peer: SocketAddr) -> SocketAddr {
    utp_at(port(Ipv4Addr::LOCALHOST).await, peer)
}

pub fn utp_at((taken, socket): (TcpSocket, UdpSocket), peer: SocketAddr) -> SocketAddr {
    let address = socket.local_addr().unwrap();
    spawn_local(async move {
        let _taken = taken;
        let mut datagram = vec![0; 1 << 16];
        let (mut length, mut from) = socket.recv_from(&mut datagram).await.unwrap();
        loop {
            let packet = packet::parse(&datagram[..length]).unwrap();
            if packet.header.kind == packet::Kind::Syn {
                let mut connection = Connection::accept(&packet.header, 77, 0);
                let to = TcpStream::connect(peer).await.unwrap();
                let _ = carry(&socket, from, &mut connection, to).await;
                if let Some(reset) = connection.abort(0) {
                    let _ = socket.try_send_to(&reset, from);
                }
            }
            (length, from) = socket.recv_from(&mut datagram).await.unwrap();
        }
    });
    address
}

async fn carry(
    socket: &UdpSocket,
    peer: SocketAddr,
    connection: &mut Connection,
    mut to: TcpStream,
) -> io::Result<()> {
    let epoch = Instant::now();
    let mut datagram = vec![0; 1 << 16];
    let mut buffer = vec![0; 1 << 14];
    let mut unsent = Vec::new();
    connection.set_limit(1 << 20);
    loop {
        let now = epoch.elapsed().as_micros() as u64;
        connection.expire(now);
        while let Ok(count) = connection.read(&mut [IoSliceMut::new(&mut buffer)]) {
            if count == 0 {
                return Ok(());
            }
            to.write_all(&buffer[..count]).await?;
        }
        if !unsent.is_empty()
            && let Ok(count) = connection.write(&[IoSlice::new(&unsent)])
        {
            unsent.drain(..count);
        }
        connection.flush(now, &mut |datagram| {
            socket.try_send_to(datagram, peer).is_ok()
        });
        if connection.error().is_some() {
            return Ok(());
        }
        tokio::select! {
            received = socket.recv_from(&mut datagram) => {
                let (length, _) = received?;
                if let Some(packet) = packet::parse(&datagram[..length]) {
                    connection.receive(&packet, epoch.elapsed().as_micros() as u64);
                }
            }
            count = to.read(&mut buffer), if unsent.is_empty() => {
                let count = count?;
                if count == 0 {
                    return Ok(());
                }
                unsent.extend(&buffer[..count]);
            }
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }
}

/// Has a peer connect to `us` over uTP.
pub async fn calls(us: SocketAddr, peer: SocketAddr, hash: [u8; 20], encrypted: bool) {
    let mut to = TcpStream::connect(peer).await.unwrap();
    let hello = Handshake::new(hash, [8; 20]);
    // The seed takes the first word for itself, and what it says then is what we say here.
    to.write_all(&hello.encode()).await.unwrap();
    to.read_exact(&mut [0; Handshake::LEN]).await.unwrap();
    let (taken, socket) = port(peer.ip()).await;
    let endpoint = Endpoint::new(socket, 1 << 20).unwrap();
    // macOS answers one at 127.0.0.2 from that address, not from the one it has called.
    let us = match cfg!(target_os = "macos") {
        true => SocketAddr::new(peer.ip(), us.port()),
        false => us,
    };
    let stream = endpoint.connect(us).await.unwrap();
    spawn_local(async move {
        let _taken = taken;
        let mut input = Vec::new();
        let mut cipher = None;
        if encrypted {
            let (begun, first) = mse::begin([5; 20], &[1; 100]);
            write(&stream, &first).await?;
            while input.len() < KEY {
                read(&stream, &mut input).await?;
            }
            let rest = input.split_off(KEY);
            let key = input.first_chunk().unwrap();
            let (offered, mut offer) = begun.answer(key, &hello, &[]);
            // Would take a plain stream too, as most do.
            offer[40 + 8 + 3] ^= PLAIN;
            write(&stream, &offer).await?;
            input = rest;
            let agreed = loop {
                if let Some(agreed) = offered.finish(&input).unwrap() {
                    break agreed;
                }
                read(&stream, &mut input).await?;
            };
            input.drain(..agreed.used);
            cipher.insert(agreed.cipher).receive.apply(&mut input);
        } else {
            write(&stream, &hello.encode()).await?;
        }
        let mut skip = Handshake::LEN;
        let mut buffer = vec![0; 1 << 14];
        loop {
            if input.len() > skip {
                to.write_all(&input[skip..]).await?;
                input.clear();
                skip = 0;
            }
            tokio::select! {
                count = to.read(&mut buffer) => {
                    let bytes = &mut buffer[..count?];
                    if let Some(cipher) = &mut cipher {
                        cipher.send.apply(bytes);
                    }
                    write(&stream, bytes).await?;
                }
                ready = stream.readable() => {
                    ready?;
                    let from = input.len();
                    read(&stream, &mut input).await?;
                    if let Some(cipher) = &mut cipher {
                        cipher.receive.apply(&mut input[from..]);
                    }
                }
            }
        }
        #[allow(unreachable_code, reason = "names the error of the block")]
        Ok::<_, io::Error>(())
    });
}

async fn write(stream: &tsr_utp::Stream, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        stream.writable().await?;
        match stream.try_write_vectored(&[IoSlice::new(bytes)]) {
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

async fn read(stream: &tsr_utp::Stream, input: &mut Vec<u8>) -> io::Result<()> {
    let mut buffer = [0; 1 << 14];
    loop {
        stream.readable().await?;
        match stream.try_read_vectored(&mut [IoSliceMut::new(&mut buffer)]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => {
                input.extend(&buffer[..count]);
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
}

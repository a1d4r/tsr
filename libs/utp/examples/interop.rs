//! Talks to other implementations, for `interop/run.sh`; the same over TCP, for comparison.
//!
//! ```text
//! interop read  utp|tcp ADDRESS              prints the SHA-1 of what comes until the end
//! interop write utp|tcp ADDRESS FILE         sends the file
//! interop get   utp|tcp ADDRESS TORRENT      downloads from a BitTorrent peer, checks pieces
//! interop put   utp|tcp ADDRESS TORRENT FILE uploads to a BitTorrent peer until it leaves
//! ```

#![expect(clippy::print_stderr, reason = "its output is data")]

use std::collections::HashMap;
use std::error::Error;
use std::io::{self, ErrorKind, IoSlice, IoSliceMut};
use std::net::SocketAddr;
use std::time::Instant;

use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpStream, UdpSocket};
use tokio::task::LocalSet;
use tsr_utp::{Endpoint, Stream};
use tsr_wire::peer::{Block, Frame, Handshake, Message, PIECE_HEADER, parse, piece_header};
use tsr_wire::torrent::{BLOCK, Torrent};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Blocks asked for at a time.
const DEPTH: usize = 256;

enum Link {
    Tcp(TcpStream),
    Utp(Stream),
}

impl Link {
    async fn open(kind: &str, address: SocketAddr) -> Result<Link> {
        if kind == "tcp" {
            let stream = TcpStream::connect(address).await?;
            stream.set_nodelay(true)?;
            return Ok(Link::Tcp(stream));
        }
        let any = match address {
            SocketAddr::V4(_) => "0.0.0.0:0",
            SocketAddr::V6(_) => "[::]:0",
        };
        let endpoint = Endpoint::new(UdpSocket::bind(any).await?, 4 << 20);
        Ok(Link::Utp(endpoint.connect(address).await?))
    }

    /// `Ok(0)` is the end.
    async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut bufs = [IoSliceMut::new(buf)];
            let read = match self {
                Link::Tcp(stream) => {
                    stream.readable().await?;
                    stream.try_read_vectored(&mut bufs)
                }
                Link::Utp(stream) => {
                    stream.readable().await?;
                    stream.try_read_vectored(&mut bufs)
                }
            };
            match read {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                read => return read,
            }
        }
    }

    async fn write(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let bufs = [IoSlice::new(data)];
            let written = match self {
                Link::Tcp(stream) => {
                    stream.writable().await?;
                    stream.try_write_vectored(&bufs)
                }
                Link::Utp(stream) => {
                    stream.writable().await?;
                    stream.try_write_vectored(&bufs)
                }
            };
            match written {
                Ok(n) => data = &data[n..],
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn shutdown(&mut self) -> io::Result<()> {
        match self {
            Link::Tcp(stream) => stream.shutdown().await,
            Link::Utp(stream) => {
                stream.shutdown();
                Ok(())
            }
        }
    }
}

/// The messages of a peer as they come.
struct Messages<'a> {
    link: &'a Link,
    buffer: Vec<u8>,
    start: usize,
    end: usize,
}

impl Messages<'_> {
    /// Returns at least `needed` bytes, or fewer at the end of the stream.
    async fn fill(&mut self, needed: usize) -> io::Result<&[u8]> {
        while self.end - self.start < needed {
            if self.start + needed > self.buffer.len() {
                self.buffer.copy_within(self.start..self.end, 0);
                (self.start, self.end) = (0, self.end - self.start);
            }
            match self.link.read(&mut self.buffer[self.end..]).await? {
                0 => break,
                n => self.end += n,
            }
        }
        Ok(&self.buffer[self.start..self.end])
    }
}

async fn read(link: &Link) -> Result<u64> {
    let (mut hash, mut total, mut buffer) = (Sha1::new(), 0, vec![0; 256 << 10]);
    loop {
        match link.read(&mut buffer).await? {
            0 => break,
            n => {
                hash.update(&buffer[..n]);
                total += n as u64;
            }
        }
    }
    let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    println!("{digest}");
    Ok(total)
}

async fn greet(
    messages: &mut Messages<'_>,
    torrent: &Torrent<'_>,
    first: Message<'_>,
) -> Result<()> {
    let ours = Handshake::new(torrent.info_hash, *b"-XX0001-interop00000");
    messages.link.write(&ours.encode()).await?;
    let theirs = messages.fill(Handshake::LEN).await?;
    let theirs = Handshake::parse(theirs.first_chunk().ok_or("the peer left")?)?;
    messages.start += Handshake::LEN;
    if theirs.info_hash != torrent.info_hash || !theirs.fast() {
        return Err("another torrent, or no fast extension".into());
    }
    let mut out = Vec::new();
    first.encode(&mut out);
    Message::Interested.encode(&mut out);
    Message::Unchoke.encode(&mut out);
    Ok(messages.link.write(&out).await?)
}

async fn get(messages: &mut Messages<'_>, torrent: &Torrent<'_>) -> Result<u64> {
    greet(messages, torrent, Message::HaveNone).await?;
    let info = &torrent.info;
    let mut wanted = (0..info.pieces.len() as u32).flat_map(|index| {
        let size = info.piece_size(index).unwrap_or(0);
        (0..size).step_by(BLOCK as usize).map(move |begin| Block {
            index,
            begin,
            length: BLOCK.min(size - begin),
        })
    });
    let (mut open, mut asked, mut left) = (false, 0, info.length);
    // A piece as it fills, and how much of it is there.
    let mut pieces: HashMap<u32, (Vec<u8>, usize)> = HashMap::new();
    while left > 0 {
        let mut out = Vec::new();
        while open && asked <= DEPTH / 2 || !out.is_empty() && asked < DEPTH {
            let Some(block) = wanted.next() else {
                break;
            };
            Message::Request(block).encode(&mut out);
            asked += 1;
        }
        messages.link.write(&out).await?;
        let (used, block) = match parse(messages.fill(4).await?)? {
            Frame::More(needed) => {
                if messages.fill(needed).await?.len() < needed {
                    return Err("the peer left".into());
                }
                continue;
            }
            Frame::Message(message, used) => {
                open |= message == Message::Unchoke;
                (used, None)
            }
            Frame::Piece(block) => (PIECE_HEADER + block.length as usize, Some(block)),
        };
        let input = messages.fill(used).await?;
        if let Some(block) = block {
            let data = input.get(PIECE_HEADER..used).ok_or("the peer left")?;
            if !block.is_in(info) {
                return Err("a block that is not in the torrent".into());
            }
            asked -= 1;
            left -= u64::from(block.length);
            let size = info.piece_size(block.index).unwrap_or(0) as usize;
            let entry = pieces.entry(block.index);
            let (piece, filled) = entry.or_insert_with(|| (vec![0; size], 0));
            piece[block.begin as usize..][..data.len()].copy_from_slice(data);
            *filled += data.len();
            if *filled == size {
                if Sha1::digest(piece)[..] != info.pieces[block.index as usize] {
                    return Err(format!("piece {} is wrong", block.index).into());
                }
                pieces.remove(&block.index);
            }
        }
        messages.start += used;
    }
    Ok(info.length)
}

async fn put(messages: &mut Messages<'_>, torrent: &Torrent<'_>, file: &[u8]) -> Result<u64> {
    greet(messages, torrent, Message::HaveAll).await?;
    let mut sent = 0;
    loop {
        let input = match messages.fill(4).await {
            Err(error) if sent >= torrent.info.length => {
                eprintln!("the peer left: {error}");
                return Ok(sent);
            }
            input => input?,
        };
        let used = match parse(input)? {
            Frame::More(needed) => {
                if messages.fill(needed).await?.len() < needed {
                    return Ok(sent);
                }
                continue;
            }
            Frame::Message(Message::Request(block), used) => {
                let start = u64::from(block.index) * u64::from(torrent.info.piece_length)
                    + u64::from(block.begin);
                let data = &file[start as usize..][..block.length as usize];
                messages.link.write(&piece_header(&block)).await?;
                messages.link.write(data).await?;
                sent += u64::from(block.length);
                used
            }
            Frame::Message(_, used) => used,
            Frame::Piece(_) => return Err("a block never asked for".into()),
        };
        messages.start += used;
    }
}

/// CPU seconds, user and system, from ticks of 10 ms.
fn cpu() -> Result<[f64; 2]> {
    let stat = std::fs::read_to_string("/proc/self/stat")?;
    let mut fields = stat.rsplit(')').next().unwrap_or("").split(' ').skip(12);
    let mut ticks =
        || -> Result<f64> { Ok(fields.next().ok_or("short stat")?.parse::<f64>()? / 100.0) };
    Ok([ticks()?, ticks()?])
}

async fn run(args: &[String]) -> Result<()> {
    let [mode, kind, address, files @ ..] = args else {
        return Err("see the head of the source for the arguments".into());
    };
    let files: Vec<Vec<u8>> = files.iter().map(std::fs::read).collect::<io::Result<_>>()?;
    let start = Instant::now();
    let mut link = Link::open(kind, address.parse()?).await?;
    let mut messages = Messages {
        link: &link,
        buffer: vec![0; 512 << 10],
        start: 0,
        end: 0,
    };
    let bytes = match (&mode[..], &files[..]) {
        ("read", []) => {
            // libutp sends nothing before it has got something.
            link.write(b"x").await?;
            read(&link).await?
        }
        ("write", [file]) => {
            link.write(file).await?;
            link.shutdown().await?;
            // The peer reads all before it ends its own side.
            while link.read(&mut [0; 1024]).await? > 0 {}
            file.len() as u64
        }
        ("get", [torrent]) => get(&mut messages, &Torrent::parse(torrent)?).await?,
        ("put", [torrent, file]) => put(&mut messages, &Torrent::parse(torrent)?, file).await?,
        _ => return Err("see the head of the source for the arguments".into()),
    };
    let (took, [user, system]) = (start.elapsed().as_secs_f64(), cpu()?);
    let status = std::fs::read_to_string("/proc/self/status")?;
    let field = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name));
        line.unwrap_or("?").trim().to_string()
    };
    let gib = bytes as f64 / f64::from(1 << 30);
    println!(
        "{mode} {kind}: {bytes} bytes, {took:.2} s, {:.1} MB/s, cpu {:.2} s/GiB \
         (user {:.2}, system {:.2}), {} wakeups, peak {}",
        bytes as f64 / 1e6 / took,
        (user + system) / gib,
        user / gib,
        system / gib,
        field("voluntary_ctxt_switches:"),
        field("VmHWM:"),
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    LocalSet::new().run_until(run(&args)).await
}

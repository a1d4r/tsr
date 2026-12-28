//! The connection to a peer, whatever carries it.

use std::io::{self, IoSlice, IoSliceMut};

use tokio::io::Interest;
use tokio::net::TcpStream;

pub enum Transport {
    Tcp(TcpStream),
}

impl Transport {
    pub async fn readable(&self) -> io::Result<()> {
        match self {
            Transport::Tcp(stream) => stream.readable().await,
        }
    }

    pub async fn writable(&self) -> io::Result<()> {
        match self {
            Transport::Tcp(stream) => stream.writable().await,
        }
    }

    pub fn try_read_vectored(&self, parts: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        match self {
            Transport::Tcp(stream) => {
                let room: usize = parts.iter().map(|part| part.len()).sum();
                let count = stream.try_read_vectored(parts)?;
                if (1..room).contains(&count) {
                    // Less than asked for is all there is: this has tokio wait for more without
                    // another read that would only say so.
                    let empty = || Err::<(), _>(io::ErrorKind::WouldBlock.into());
                    let _ = stream.try_io(Interest::READABLE, empty);
                }
                Ok(count)
            }
        }
    }

    pub fn try_write_vectored(&self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
        match self {
            Transport::Tcp(stream) => stream.try_write_vectored(parts),
        }
    }
}

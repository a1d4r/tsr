//! Two peers behind routers that let in only answers: whoever calls opens the way for the other,
//! as BEP 55 has it. No port is forwarded.

use std::io::{IoSlice, IoSliceMut};
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::task::{LocalSet, spawn_local};
use tokio::time::timeout;
use tsr_utp::{Endpoint, Stream};

async fn bind() -> (UdpSocket, SocketAddr) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    (socket, address)
}

/// A peer behind a router, with the address under which it sees the other one: there is no other
/// way to have its datagrams pass through the router.
async fn behind(outside: UdpSocket, other: SocketAddr) -> (Endpoint, SocketAddr) {
    let (inside, host) = bind().await;
    let (router, seen) = bind().await;
    spawn_local(async move {
        let (mut open, mut out, mut back) = (false, [0; 2000], [0; 2000]);
        loop {
            tokio::select! {
                Ok(length) = router.recv(&mut out) => {
                    open = true;
                    outside.send_to(&out[..length], other).await.unwrap();
                }
                Ok((length, from)) = outside.recv_from(&mut back) => {
                    if open && from == other {
                        router.send_to(&back[..length], host).await.unwrap();
                    }
                }
            }
        }
    });
    (Endpoint::new(inside, 1 << 20), seen)
}

async fn routers() -> [(Endpoint, SocketAddr); 2] {
    let ((one, one_at), (two, two_at)) = (bind().await, bind().await);
    [behind(one, two_at).await, behind(two, one_at).await]
}

async fn carries(from: &Stream, to: &Stream) {
    from.writable().await.unwrap();
    from.try_write_vectored(&[IoSlice::new(b"hello")]).unwrap();
    to.readable().await.unwrap();
    let mut buffer = [0; 10];
    let read = to.try_read_vectored(&mut [IoSliceMut::new(&mut buffer)]);
    assert_eq!(&buffer[..read.unwrap()], b"hello");
}

const SOON: Duration = Duration::from_millis(200);
const LATE: Duration = Duration::from_secs(5);

#[tokio::test]
async fn a_call_that_failed_lets_the_other_side_in() {
    let test = async {
        let [(we, them_at), (they, we_at)] = routers().await;
        let mut incoming = we.listen();
        assert!(timeout(SOON, we.connect(them_at)).await.is_err());
        let theirs = timeout(LATE, they.connect(we_at)).await.unwrap().unwrap();
        let ours = incoming.recv().await.unwrap();
        carries(&theirs, &ours).await;
        carries(&ours, &theirs).await;
    };
    LocalSet::new().run_until(test).await;
}

#[tokio::test]
async fn nobody_gets_in_uncalled() {
    let test = async {
        let [(we, _), (they, we_at)] = routers().await;
        let mut incoming = we.listen();
        assert!(timeout(SOON, they.connect(we_at)).await.is_err());
        assert!(incoming.try_recv().is_err());
    };
    LocalSet::new().run_until(test).await;
}

#[tokio::test]
async fn two_that_call_at_once_meet() {
    let test = async {
        let [(we, them_at), (they, we_at)] = routers().await;
        let (mut to_us, mut to_them) = (we.listen(), they.listen());
        let both = async { tokio::join!(we.connect(them_at), they.connect(we_at)) };
        let (ours, theirs) = timeout(LATE, both).await.unwrap();
        carries(&ours.unwrap(), &to_them.recv().await.unwrap()).await;
        carries(&theirs.unwrap(), &to_us.recv().await.unwrap()).await;
    };
    LocalSet::new().run_until(test).await;
}

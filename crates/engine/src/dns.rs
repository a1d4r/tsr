//! Looks names up at the DNS servers of the settings, for where the system names none: Android has
//! no `/etc/resolv.conf`, the only place the libc of our static binaries looks at.
//!
//! Servers are asked one after another, and no answer is kept: names are looked up seldom.

use std::cell::RefCell;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::rc::Rc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::timeout;
use tsr_wire::dns::{
    A, AAAA, CNAME, IN, Message, NO_SUCH_NAME, Name, QUERY, Question, Section, Writer,
};

use crate::state::random;

/// How long one server may take. Those that answer at all do so within a second.
const PATIENCE: Duration = Duration::from_secs(2);
/// How often all of them are asked: a datagram may get lost.
const ROUNDS: usize = 2;
/// How many names one may lead to, one after another.
const ALIASES: usize = 16;
/// The largest answer over UDP. Servers send no more than 512 bytes unless told that they may.
const MAX_DATAGRAM: usize = 1500;

thread_local! {
    static SERVERS: RefCell<Rc<[SocketAddr]>> = RefCell::default();
}

/// Has names looked up at these servers from now on, or by the system if there are none.
pub fn set_servers(servers: &[SocketAddr]) {
    SERVERS.set(servers.into());
}

/// The servers to ask about a host. `None` leaves it to the system, as it does addresses and the
/// names that only the system and the home network know: those without a dot and in `.local`.
pub(crate) fn servers_for(host: &str) -> Option<Rc<[SocketAddr]>> {
    let servers = SERVERS.with_borrow(Rc::clone);
    let (_, top) = host.strip_suffix('.').unwrap_or(host).rsplit_once('.')?;
    let is_ours = !top.eq_ignore_ascii_case("local") && host.parse::<IpAddr>().is_err();
    (is_ours && !servers.is_empty()).then_some(servers)
}

/// The addresses of a host, those of IPv4 first.
pub(crate) async fn lookup(servers: &[SocketAddr], host: &str) -> io::Result<Vec<IpAddr>> {
    let labels: Vec<_> = host.strip_suffix('.').unwrap_or(host).split('.').collect();
    let name = Name::new(&labels);
    let name = name.ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "not a name"))?;
    let (v4, v6) = tokio::join!(ask(servers, name, A), ask(servers, name, AAAA));
    let mut found = Vec::new();
    let mut last = io::Error::new(ErrorKind::NotFound, "no address of that name");
    for answer in [v4, v6] {
        match answer {
            Ok(addresses) => found.extend(addresses),
            Err(error) => last = error,
        }
    }
    if found.is_empty() {
        Err(last)
    } else {
        Ok(found)
    }
}

/// Asks the servers one by one until one answers, be it that there is nothing.
async fn ask(servers: &[SocketAddr], name: Name, kind: u16) -> io::Result<Vec<IpAddr>> {
    let question = Question {
        name,
        kind,
        class: IN,
    };
    let mut last = ErrorKind::TimedOut.into();
    for _ in 0..ROUNDS {
        for &server in servers {
            let answer = timeout(PATIENCE, ask_at(server, &question)).await;
            match answer.unwrap_or_else(|_| Err(ErrorKind::TimedOut.into())) {
                Ok(addresses) => return Ok(addresses),
                Err(error) => {
                    crate::debug!("dns at {server}: {error}");
                    last = error;
                }
            }
        }
    }
    Err(last)
}

async fn ask_at(server: SocketAddr, question: &Question) -> io::Result<Vec<IpAddr>> {
    let any: IpAddr = match server {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((any, 0)).await?;
    // From here on it takes datagrams of the server alone.
    socket.connect(server).await?;
    let id = random() as u16;
    let mut query = Writer::new(id, QUERY, MAX_DATAGRAM);
    query.question(question);
    let query = query.finish();
    socket.send(&query).await?;
    let mut packet = [0; MAX_DATAGRAM];
    loop {
        let length = socket.recv(&mut packet).await?;
        // What is no answer to this may be forged: the true one may still come.
        match answer(&packet[..length], id, question) {
            Some(message) if message.is_truncated => break,
            Some(message) => return addresses(&message, question),
            None => {}
        }
    }
    let mut stream = TcpStream::connect(server).await?;
    let length = (query.len() as u16).to_be_bytes();
    stream.write_all(&[&length, &query[..]].concat()).await?;
    let mut packet = vec![0; stream.read_u16().await?.into()];
    stream.read_exact(&mut packet).await?;
    match answer(&packet, id, question) {
        Some(message) => addresses(&message, question),
        None => Err(io::Error::new(ErrorKind::InvalidData, "no answer to this")),
    }
}

/// Reads a message if it answers this question.
fn answer<'a>(packet: &'a [u8], id: u16, question: &Question) -> Option<Message<'a>> {
    let message = Message::parse(packet).ok()?;
    let asked = message.questions().next()?;
    let is_same =
        asked.name == question.name && (asked.kind, asked.class) == (question.kind, question.class);
    (message.is_response && message.id == id && is_same).then_some(message)
}

/// What an answer says: the addresses of the name, or of the one its aliases lead to.
fn addresses(message: &Message, question: &Question) -> io::Result<Vec<IpAddr>> {
    if message.code != 0 && message.code != NO_SUCH_NAME {
        let text = format!("refused with code {}", message.code);
        return Err(io::Error::other(text));
    }
    let mut name = question.name.as_bytes().to_vec();
    // Aliases may go round.
    for _ in 0..=ALIASES {
        let of_kind = |kind| {
            let records = message
                .records()
                .filter(move |it| (it.section, it.kind, it.class) == (Section::Answer, kind, IN));
            let records = records.filter(|it| it.name.as_bytes().eq_ignore_ascii_case(&name));
            records.filter_map(|it| it.data())
        };
        let found: Vec<_> = of_kind(question.kind)
            .filter_map(|data| address(&data))
            .collect();
        if !found.is_empty() {
            return Ok(found);
        }
        let Some(next) = of_kind(CNAME).next() else {
            break;
        };
        name = next;
    }
    Ok(Vec::new())
}

fn address(data: &[u8]) -> Option<IpAddr> {
    let v4 = <[u8; 4]>::try_from(data).map(IpAddr::from);
    v4.or_else(|_| <[u8; 16]>::try_from(data).map(IpAddr::from))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio::task::spawn_local;
    use tsr_wire::dns::{MAX_PACKET, RESPONSE};

    const TRUNCATED: u16 = 1 << 9;
    const V4: [u8; 4] = [192, 0, 2, 1];
    const V6: [u8; 16] = [0x20, 1, 0xd, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

    fn name(text: &str) -> Name {
        Name::new(&text.split('.').collect::<Vec<_>>()).unwrap()
    }

    /// The data is an address, or the name that an alias leads to.
    type Records<'a> = &'a [(&'a str, u16, &'a [u8])];

    fn write(id: u16, flags: u16, question: &Question, records: Records) -> Vec<u8> {
        let mut out = Writer::new(id, RESPONSE | flags, MAX_PACKET);
        out.question(question);
        for (owner, kind, data) in records {
            out.record(Section::Answer, &name(owner), *kind, IN, 60, data);
        }
        out.finish()
    }

    /// The same for either kind: the asker picks its own.
    fn good(query: &[u8]) -> Vec<u8> {
        let (alias, www) = (name("WWW.example"), "www.example");
        let records: Records = &[
            (www, A, &V4),
            ("a.example", CNAME, alias.as_bytes()),
            (www, AAAA, &V6),
            ("b.example", A, &[192, 0, 2, 9]),
        ];
        reply(query, 0, records)
    }

    fn reply(query: &[u8], flags: u16, records: Records) -> Vec<u8> {
        let message = Message::parse(query).unwrap();
        assert!(!message.is_response);
        write(
            message.id,
            flags,
            &message.questions().next().unwrap(),
            records,
        )
    }

    /// Answers each question with all of these.
    async fn serve(answers: fn(&[u8]) -> Vec<Vec<u8>>) -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        spawn_local(async move {
            let mut query = [0; 512];
            loop {
                let (length, from) = socket.recv_from(&mut query).await.unwrap();
                for answer in answers(&query[..length]) {
                    socket.send_to(&answer, from).await.unwrap();
                }
            }
        });
        address
    }

    fn both() -> Vec<IpAddr> {
        vec![V4.into(), V6.into()]
    }

    #[tokio::test(flavor = "local")]
    async fn only_the_answer_to_the_question_counts() {
        let server = serve(|query| {
            let message = Message::parse(query).unwrap();
            let (id, asked) = (message.id, message.questions().next().unwrap());
            let other = Question {
                name: name("b.example"),
                ..asked
            };
            let forged: Records = &[("a.example", asked.kind, &[192, 0, 2, 66])];
            vec![
                b"\0".to_vec(),
                query.to_vec(),
                write(id ^ 1, 0, &asked, forged),
                write(id, 0, &other, forged),
                good(query),
            ]
        });
        let server = server.await;
        assert_eq!(lookup(&[server], "A.example.").await.unwrap(), both());
    }

    #[tokio::test(flavor = "local")]
    async fn the_next_server_is_asked_if_one_is_silent_or_refuses() {
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let silent = (silent.local_addr().unwrap(), silent);
        let refusing = serve(|query| vec![reply(query, 5, &[])]).await;
        let server = serve(|query| vec![good(query)]).await;
        let servers = [silent.0, refusing, server];
        assert_eq!(lookup(&servers, "a.example").await.unwrap(), both());
        let error = lookup(&[refusing], "a.example").await.unwrap_err();
        assert_eq!(error.to_string(), "refused with code 5");
    }

    #[tokio::test(flavor = "local")]
    async fn a_name_that_nobody_has_is_not_asked_of_others() {
        let none = serve(|query| vec![reply(query, NO_SUCH_NAME, &[])]).await;
        let server = serve(|query| vec![good(query)]).await;
        let error = lookup(&[none, server], "a.example").await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        let error = lookup(&[server], "a..example").await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
    }

    #[tokio::test(flavor = "local")]
    async fn what_does_not_fit_is_asked_for_over_tcp() {
        let server = serve(|query| vec![reply(query, TRUNCATED, &[])]).await;
        let listener = TcpListener::bind(server).await.unwrap();
        spawn_local(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut query = vec![0; stream.read_u16().await.unwrap().into()];
                stream.read_exact(&mut query).await.unwrap();
                let answer = good(&query);
                stream.write_u16(answer.len() as u16).await.unwrap();
                stream.write_all(&answer).await.unwrap();
            }
        });
        assert_eq!(lookup(&[server], "a.example").await.unwrap(), both());
    }

    #[test]
    fn aliases_that_go_round_lead_nowhere() {
        let question = Question {
            name: name("a.example"),
            kind: A,
            class: IN,
        };
        let (a, b) = (name("a.example"), name("b.example"));
        let ring: Records = &[
            ("a.example", CNAME, b.as_bytes()),
            ("b.example", CNAME, a.as_bytes()),
            ("c.example", A, &V4),
        ];
        let packet = write(1, 0, &question, ring);
        let message = answer(&packet, 1, &question).unwrap();
        assert_eq!(addresses(&message, &question).unwrap(), [] as [IpAddr; 0]);
    }

    #[test]
    fn the_system_keeps_the_names_that_only_it_knows() {
        assert!(servers_for("tracker.example").is_none());
        let server = SocketAddr::from(([192, 0, 2, 53], 53));
        set_servers(&[server]);
        for host in [
            "localhost",
            "nas",
            "nas.",
            "nas.LOCAL",
            "192.0.2.1",
            "2001:db8::1",
        ] {
            assert!(servers_for(host).is_none(), "{host}");
        }
        for host in ["tracker.example", "local.example."] {
            assert_eq!(servers_for(host).as_deref(), Some(&[server][..]), "{host}");
        }
    }
}

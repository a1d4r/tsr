//! Announces to HTTP trackers.

use std::io::{self, ErrorKind};
use std::rc::Rc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::{sleep, timeout};
use tsr_wire::tracker::{Announce, Answer, Event, MAX_RESPONSE};
use tsr_wire::url::Url;

use crate::address::{LOCAL_TRACKER, Rules};
use crate::cache::TorrentId;
use crate::http1::{Body, read_head};
use crate::state::{Shared, Source, Torrent};

const PATIENCE: Duration = Duration::from_secs(30);
const FAREWELL: Duration = Duration::from_secs(5);
const REDIRECTS: usize = 3;
/// What a tracker may choose for the seconds between announces.
const INTERVAL: (u32, u32) = (60, 3600);
const DEFAULT_INTERVAL: u32 = 1800;

impl Torrent {
    /// What to tell a tracker now.
    pub fn announce(&self, shared: &Shared) -> Announce {
        Announce {
            info_hash: self.hash,
            peer_id: shared.peer_id,
            port: shared.port,
            uploaded: 0,
            downloaded: self.downloaded,
            left: self.info.length.saturating_sub(self.downloaded),
            event: Event::Regular,
        }
    }
}

/// Announces a torrent to one tracker for as long as it is open.
pub async fn run(shared: Rc<Shared>, torrent: TorrentId, url: String) {
    // Named by its host alone: the rest may hold the key of a user.
    let host = Url::parse(&url).map_or(String::new(), |url| url.host);
    let private = host == LOCAL_TRACKER;
    let (mut event, mut failures) = (Event::Started, 0);
    loop {
        let announce = {
            let state = shared.state.borrow();
            let Some(torrent) = state.torrents.get(&torrent) else {
                return;
            };
            Announce {
                event,
                ..torrent.announce(&shared)
            }
        };
        let answer = timeout(PATIENCE, ask(&shared, &url, &announce))
            .await
            .unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()));
        let wait = match answer {
            Ok(answer) => {
                (event, failures) = (Event::Regular, 0);
                shared.found(torrent, answer.peers, Source::Tracker, private);
                answer.interval.unwrap_or(DEFAULT_INTERVAL)
            }
            Err(error) if error.kind() == ErrorKind::Unsupported => return,
            Err(error) => {
                if failures == 0 {
                    eprintln!("tracker {host}: {error}");
                }
                failures += 1;
                INTERVAL.0 << (failures - 1).min(5)
            }
        };
        sleep(Duration::from_secs(
            wait.clamp(INTERVAL.0, INTERVAL.1).into(),
        ))
        .await;
    }
}

/// Tells a tracker that we leave. Nobody waits for it.
pub async fn stop(shared: Rc<Shared>, announce: Announce, url: String) {
    let announce = Announce {
        event: Event::Stopped,
        ..announce
    };
    let _ = timeout(FAREWELL, ask(&shared, &url, &announce)).await;
}

async fn ask(shared: &Shared, url: &str, announce: &Announce) -> io::Result<Answer> {
    let invalid = |text: String| io::Error::new(ErrorKind::InvalidData, text);
    let mut url = Url::parse(url).map_err(|error| io::Error::new(ErrorKind::Unsupported, error))?;
    url.target = announce.target(&url.target);
    for _ in 0..=REDIRECTS {
        if url.https {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "no HTTPS trackers yet",
            ));
        }
        let mut stream = connect(shared, &url).await?;
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: TSR/{}\r\nConnection: close\r\n\r\n",
            url.target,
            url.authority(),
            env!("CARGO_PKG_VERSION"),
        );
        stream.write_all(request.as_bytes()).await?;
        let mut reader = BufReader::new(stream);
        let head = read_head(&mut reader).await?;
        match head.status {
            200 => {
                let mut body = Vec::new();
                let max = MAX_RESPONSE as u64;
                Body::new(reader, &head, max)?
                    .read_to_end(&mut body)
                    .await?;
                return Answer::parse(&body).map_err(invalid);
            }
            301 | 302 | 303 | 307 | 308 => {
                let to = head
                    .header("location")
                    .and_then(|to| std::str::from_utf8(to).ok());
                let to = to.ok_or_else(|| invalid("redirect to nowhere".to_string()))?;
                url = Url::parse(&url.join(to)).map_err(invalid)?;
            }
            status => return Err(invalid(format!("status {status}"))),
        }
    }
    Err(invalid("too many redirects".to_string()))
}

/// Connects to an address of the tracker that a torrent may send us to.
async fn connect(shared: &Shared, url: &Url) -> io::Result<TcpStream> {
    let rules = Rules {
        private: url.host == LOCAL_TRACKER,
        loopback: shared.loopback,
    };
    let mut last = io::Error::new(ErrorKind::PermissionDenied, "no address it may have");
    for address in lookup_host((url.host.as_str(), url.port)).await? {
        if !rules.allow(address.ip()) {
            continue;
        }
        match TcpStream::connect(address).await {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

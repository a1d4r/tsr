//! The command line.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;

pub const USAGE: &str = "\
Streams video from torrents over HTTP.

Usage: tsr [OPTIONS]

  --listen ADDRESS:PORT      where to serve, 127.0.0.1:8090 by default
  --listen-tls ADDRESS:PORT  where to serve HTTPS; needs --cert and --key
  --cert FILE                the certificate and those that vouch for it, in PEM
  --key FILE                 its key, in PEM
  --auth USER:PASSWORD       ask for a password; @FILE has one or more of these, a
                             line each, and keeps them out of the list of processes
  --no-auth                  serve other machines without a password
  --cache MIB                memory for pieces, 64 by default
  --dir PATH                 where to keep the torrents saved, ./torrents by default
  --trackers FILE            ask these trackers about every torrent that is not private,
                             a URL on a line, instead of the few built in
  --upload-limit KIB         give peers no more per second; 0 is nothing, and without this
                             there is no limit
  --allow-loopback           peers and trackers may be on this machine, for tests
  --version                  print the version
  --help                     print this help
";

/// Less would not hold a piece of most films.
const MIN_CACHE: usize = 16;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Run(Box<Options>),
    Help,
    Version,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub listen: SocketAddr,
    pub tls: Option<Tls>,
    /// An account, or a file of them after a `@`.
    pub auth: Option<String>,
    /// In bytes.
    pub cache: usize,
    pub directory: PathBuf,
    /// A file of trackers for all torrents.
    pub trackers: Option<PathBuf>,
    /// In bytes per second.
    pub upload_limit: Option<u64>,
    pub allow_loopback: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Tls {
    pub listen: SocketAddr,
    pub certificate: PathBuf,
    pub key: PathBuf,
}

fn address(name: &str, value: &str) -> Result<SocketAddr, String> {
    let address = value.parse();
    address.map_err(|_| format!("{name}: {value:?} is not ADDRESS:PORT"))
}

pub fn parse(arguments: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut options = Options {
        listen: SocketAddr::from(([127, 0, 0, 1], 8090)),
        tls: None,
        auth: None,
        cache: 64 << 20,
        directory: PathBuf::from("torrents"),
        trackers: None,
        upload_limit: None,
        allow_loopback: false,
    };
    let mut no_auth = false;
    let (mut listen_tls, mut certificate, mut key) = (None, None, None);
    let mut arguments = arguments.map(|argument| {
        let shown = |argument: OsString| format!("argument {argument:?} is not UTF-8");
        argument.into_string().map_err(shown)
    });
    while let Some(argument) = arguments.next().transpose()? {
        let (name, mut inline) = match argument.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (argument.as_str(), None),
        };
        let mut value = || match inline.take() {
            Some(value) => Ok(value),
            None => arguments
                .next()
                .transpose()?
                .ok_or(format!("{name} needs a value")),
        };
        match name {
            "--listen" => options.listen = address(name, &value()?)?,
            "--listen-tls" => listen_tls = Some(address(name, &value()?)?),
            "--cert" => certificate = Some(PathBuf::from(value()?)),
            "--key" => key = Some(PathBuf::from(value()?)),
            "--auth" => options.auth = Some(value()?),
            "--cache" => {
                let value = value()?;
                options.cache = value
                    .parse()
                    .ok()
                    .filter(|&mib| mib >= MIN_CACHE)
                    .and_then(|mib: usize| mib.checked_mul(1 << 20))
                    .ok_or(format!(
                        "--cache: {value:?} is not a number of MiB from {MIN_CACHE}"
                    ))?;
            }
            "--upload-limit" => {
                let value = value()?;
                let limit = value
                    .parse()
                    .ok()
                    .and_then(|kib: u64| kib.checked_mul(1 << 10));
                options.upload_limit =
                    Some(limit.ok_or(format!("--upload-limit: {value:?} is not a number of KiB"))?);
            }
            "--dir" => options.directory = PathBuf::from(value()?),
            "--trackers" => options.trackers = Some(PathBuf::from(value()?)),
            "--no-auth" => no_auth = true,
            "--allow-loopback" => options.allow_loopback = true,
            "--help" | "-h" => return Ok(Command::Help),
            "--version" | "-V" => return Ok(Command::Version),
            _ => return Err(format!("unknown argument {name:?}")),
        }
        if inline.is_some() {
            return Err(format!("{name} takes no value"));
        }
    }
    options.tls = match (listen_tls, certificate, key) {
        (None, None, None) => None,
        (Some(listen), Some(certificate), Some(key)) => Some(Tls {
            listen,
            certificate,
            key,
        }),
        _ => return Err("--listen-tls, --cert and --key go together".to_string()),
    };
    if no_auth && options.auth.is_some() {
        return Err("--auth and --no-auth contradict each other".to_string());
    }
    let mut listens = [Some(options.listen), listen_tls].into_iter().flatten();
    if let Some(open) = listens.find(|address| !address.ip().is_loopback())
        && !no_auth
        && options.auth.is_none()
    {
        return Err(format!(
            "at {open} anyone who can reach it may add torrents: \
             set a password with --auth, or confirm with --no-auth"
        ));
    }
    Ok(Command::Run(Box::new(options)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(line: &str) -> Result<Command, String> {
        parse(line.split_whitespace().map(OsString::from))
    }

    #[test]
    fn options_have_defaults_and_two_spellings() {
        let Ok(Command::Run(options)) = read("") else {
            panic!("the defaults are refused");
        };
        assert_eq!(options.listen.to_string(), "127.0.0.1:8090");
        assert_eq!((options.cache, options.allow_loopback), (64 << 20, false));
        assert_eq!(options.upload_limit, None);
        let expected = Options {
            listen: "0.0.0.0:80".parse().unwrap(),
            tls: Some(Tls {
                listen: "[::]:443".parse().unwrap(),
                certificate: "c".into(),
                key: "k".into(),
            }),
            auth: None,
            cache: 128 << 20,
            directory: "x".into(),
            trackers: Some("t".into()),
            upload_limit: Some(300 << 10),
            allow_loopback: true,
        };
        for line in [
            "--listen 0.0.0.0:80 --no-auth --cache 128 --allow-loopback --upload-limit 300 --dir x \
             --listen-tls [::]:443 --cert c --key k --trackers t",
            "--upload-limit=300 --no-auth --cache=128 --listen=0.0.0.0:80 --allow-loopback --dir=x \
             --key=k --cert=c --listen-tls=[::]:443 --trackers=t",
        ] {
            let Ok(Command::Run(options)) = read(line) else {
                panic!("{line} is refused");
            };
            assert_eq!(*options, expected, "{line}");
        }
        let Ok(Command::Run(options)) = read("--listen 0.0.0.0:80 --auth a:b=c") else {
            panic!("a password is not enough");
        };
        assert_eq!(options.auth.as_deref(), Some("a:b=c"));
        assert_eq!(read("--cache 64 --help"), Ok(Command::Help));
        assert_eq!(read("--version"), Ok(Command::Version));
    }

    #[test]
    fn mistakes_are_named() {
        for (line, error) in [
            ("--listen 0.0.0.0:80", "--no-auth"),
            ("--listen [::]:80", "--no-auth"),
            ("--listen-tls 0.0.0.0:80 --cert a --key b", "--no-auth"),
            ("--listen-tls 127.0.0.1:80 --cert a", "go together"),
            ("--key b", "go together"),
            ("--auth a:b --no-auth", "contradict"),
            ("--listen localhost", "--listen"),
            ("--listen", "--listen needs a value"),
            ("--cache 15", "--cache"),
            ("--cache -1", "--cache"),
            ("--cache 99999999999999999", "--cache"),
            ("--upload-limit -1", "--upload-limit"),
            ("--upload-limit 99999999999999999", "--upload-limit"),
            ("--no-auth=1", "--no-auth takes no value"),
            ("film.torrent", "film.torrent"),
        ] {
            let actual = read(line).unwrap_err();
            assert!(actual.contains(error), "{line}: {actual}");
        }
    }
}

//! The command line.

use std::ffi::OsString;
use std::net::SocketAddr;

pub const USAGE: &str = "\
Streams video from torrents over HTTP.

Usage: tsr [OPTIONS]

  --listen ADDRESS:PORT  where to serve, 127.0.0.1:8090 by default
  --no-auth              serve other machines without a password
  --cache MIB            memory for pieces, 64 by default
  --dir PATH             where to keep the list of torrents; not used yet
  --upload-limit KIB     upload to peers per second; only 0, none, works yet
  --allow-loopback       peers and trackers may be on this machine, for tests
  --version              print the version
  --help                 print this help
";

/// Less would not hold a piece of most films.
const MIN_CACHE: usize = 16;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Run(Options),
    Help,
    Version,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub listen: SocketAddr,
    /// In bytes.
    pub cache: usize,
    pub allow_loopback: bool,
}

pub fn parse(arguments: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut options = Options {
        listen: SocketAddr::from(([127, 0, 0, 1], 8090)),
        cache: 64 << 20,
        allow_loopback: false,
    };
    let mut no_auth = false;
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
            "--listen" => {
                let value = value()?;
                options.listen = value
                    .parse()
                    .map_err(|_| format!("--listen: {value:?} is not ADDRESS:PORT"))?;
            }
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
                if value()? != "0" {
                    return Err("--upload-limit: only 0 is supported yet".to_string());
                }
            }
            "--dir" => {
                value()?;
            }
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
    if !options.listen.ip().is_loopback() && !no_auth {
        return Err(format!(
            "--listen {} lets anyone who can reach it add torrents; \
             there are no passwords yet, so confirm with --no-auth",
            options.listen
        ));
    }
    Ok(Command::Run(options))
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
        let expected = Options {
            listen: "0.0.0.0:80".parse().unwrap(),
            cache: 128 << 20,
            allow_loopback: true,
        };
        for line in [
            "--listen 0.0.0.0:80 --no-auth --cache 128 --allow-loopback --upload-limit 0 --dir x",
            "--upload-limit=0 --no-auth --cache=128 --listen=0.0.0.0:80 --allow-loopback --dir=x",
        ] {
            assert_eq!(
                read(line),
                Ok(Command::Run(Options { ..expected })),
                "{line}"
            );
        }
        assert_eq!(read("--cache 64 --help"), Ok(Command::Help));
        assert_eq!(read("--version"), Ok(Command::Version));
    }

    #[test]
    fn mistakes_are_named() {
        for (line, error) in [
            ("--listen 0.0.0.0:80", "--no-auth"),
            ("--listen [::]:80", "--no-auth"),
            ("--listen localhost", "--listen"),
            ("--listen", "--listen needs a value"),
            ("--cache 15", "--cache"),
            ("--cache -1", "--cache"),
            ("--cache 99999999999999999", "--cache"),
            ("--upload-limit 100", "--upload-limit"),
            ("--no-auth=1", "--no-auth takes no value"),
            ("film.torrent", "film.torrent"),
        ] {
            let actual = read(line).unwrap_err();
            assert!(actual.contains(error), "{line}: {actual}");
        }
    }
}

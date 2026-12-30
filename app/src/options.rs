//! The command line and the variables that stand for its flags.

use std::ffi::OsString;
use std::path::PathBuf;

use tsr_wire::json::Value;

use crate::config::Fixed;
use crate::settings::{ENCRYPTION, FORCE_ENCRYPTION, KEYS, encryption, switch};

pub const USAGE: &str = "\
Streams video from torrents over HTTP.

Usage: tsr [OPTIONS]

  --listen ADDRESS:PORT      where to serve, 127.0.0.1:8090 by default
  --listen-tls ADDRESS:PORT  where to serve HTTPS; needs --cert and --key
  --cert FILE                the certificate and those that vouch for it, in PEM
  --key FILE                 its key, in PEM
  --auth USER:PASSWORD       ask for a password; @FILE has one or more of these, a
                             line each, and keeps them out of the list of processes
  --no-auth                  serve other machines without a password: whoever reaches the
                             server may change its settings, too
  --hosts NAME,NAME          without a password, answer to these names too
  --cache MIB                memory for pieces, 64 by default
  --read-ahead PERCENT       how much of it is for what comes next, from 5 to 100; the rest keeps
                             what was watched, for a step back; 75 by default
  --by-time true|false       keep the seconds of a film the next two say, and no more memory than
                             that takes, up to --cache; by default no
  --seconds-ahead SECONDS    for how long it is to go on without peers, 1 to 3600, 45 by default
  --seconds-behind SECONDS   how much of what was watched is kept, up to 3600, 15 by default
  --preload MIB              how much to fetch before a player asks; half of the memory
                             for pieces by default, all of it at most
  --connections NUMBER       peers of one torrent, 5 to 200, 50 by default
  --disconnect-timeout SECONDS
                             how long a torrent nobody uses keeps its peers, 5 to 3600,
                             30 by default
  --download-limit KIB       take no more from peers per second
  --upload-limit KIB         give peers no more per second; 0 is nothing, and without this
                             there is no limit
  --dht true|false           look for peers in the DHT, by default yes
  --pex true|false           ask peers for others, by default yes
  --utp true|false           reach peers over uTP too, by default yes
  --encryption off|auto|on   auto, the default, encrypts with every peer that can; on talks to
                             no others
  --ipv6 off|auto|on         for peers, the DHT and trackers; auto, the default, uses it if
                             there is a way to the Internet over it
  --trackers URL,URL         ask these trackers about every torrent that is not private, instead
                             of the few built in; also the name of a file with a URL on a line
  --downloads PATH           where to store the torrents that are to be downloaded,
                             downloads next to this program by default
  --s3-endpoint URL          the server of an S3 bucket to store torrents in
  --s3-bucket NAME           the bucket; without these two nothing is stored in S3
  --s3-region NAME           us-east-1 by default
  --s3-prefix TEXT           what the names of all objects begin with
  --s3-access-key TEXT       the key for it
  --s3-secret-key TEXT       its secret; @FILE has it in it, and keeps it out of the list of
                             processes
  --dir PATH                 where to keep the torrents saved, ./torrents by default
  --config FILE              the settings, config.json in that directory by default
  --log warn|info|debug      what the log tells: warn is what is amiss; info, the default, also
                             what the server does; debug also why trackers cannot be asked
  --allow-loopback           peers and trackers may be on this machine, for tests
  --version                  print the version
  --help                     print this help

A variable stands for each flag: TSR_UPLOAD_LIMIT for --upload-limit, TSR_NO_AUTH=true for
--no-auth. Flags go before variables, and variables before the file. \"default\"
undoes what the file says: TSR_UPLOAD_LIMIT=default is no limit. To --downloads and the texts for
S3 it is a name like any other.
";

#[derive(Debug, PartialEq)]
pub enum Command {
    Run(Options),
    Help,
    Version,
}

#[derive(Debug, PartialEq)]
pub struct Options {
    pub directory: PathBuf,
    pub config: Option<PathBuf>,
    pub allow_loopback: bool,
    pub fixed: Fixed,
}

pub fn parse(
    arguments: impl Iterator<Item = OsString>,
    variable: impl Fn(&str) -> Option<OsString>,
) -> Result<Command, String> {
    let mut fixed = Fixed::new();
    let (mut directory, mut config, mut allow_loopback) = (None, None, None);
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
        let flag = name.strip_prefix("--").unwrap_or_default();
        let key = KEYS.iter().find(|key| key.flag() == flag);
        match (name, key) {
            ("--dir", _) => directory = Some(PathBuf::from(value()?)),
            ("--config", _) => config = Some(PathBuf::from(value()?)),
            ("--allow-loopback", _) => allow_loopback = Some(true),
            ("--help" | "-h", _) => return Ok(Command::Help),
            ("--version" | "-V", _) => return Ok(Command::Version),
            ("--no-auth", Some(key)) => {
                fixed.insert(key.name, ("flag", Value::Bool(true)));
            }
            // As it was called in 0.2.
            ("--force-encryption", _) => {
                let forced = switch(&value()?).map_err(|error| format!("{name}: {error}"))?;
                fixed.insert(ENCRYPTION, ("flag", encryption(forced)));
            }
            (_, Some(key)) => {
                let value = key.read(&value()?);
                let value = value.map_err(|error| format!("{name}: {error}"))?;
                fixed.insert(key.name, ("flag", value));
            }
            (_, None) => return Err(format!("unknown argument {name:?}")),
        }
        if inline.is_some() {
            return Err(format!("{name} takes no value"));
        }
    }
    let variable = |name: &str| {
        let name = format!("TSR_{}", name.to_ascii_uppercase());
        let Some(value) = variable(&name) else {
            return Ok(None);
        };
        let Ok(value) = value.into_string() else {
            return Err(format!("{name} is not UTF-8"));
        };
        // Compose files leave variables empty that nobody has set.
        let value = bare(&value);
        Ok((!value.is_empty()).then(|| (name, value.to_string())))
    };
    for key in &KEYS {
        if !fixed.contains_key(key.name)
            && let Some((name, value)) = variable(key.name)?
        {
            let value = key.read(&value);
            let value = value.map_err(|error| format!("{name}: {error}"))?;
            fixed.insert(key.name, ("env", value));
        }
    }
    if !fixed.contains_key(ENCRYPTION)
        && let Some((name, value)) = variable(FORCE_ENCRYPTION)?
    {
        let forced = switch(&value).map_err(|error| format!("{name}: {error}"))?;
        fixed.insert(ENCRYPTION, ("env", encryption(forced)));
    }
    let path = |given: Option<PathBuf>, name| match given {
        Some(path) => Ok(Some(path)),
        None => variable(name).map(|value| value.map(|(_, value)| PathBuf::from(value))),
    };
    let allow_loopback = match (allow_loopback, variable("allow_loopback")?) {
        (Some(allow), _) => allow,
        (None, Some((name, value))) => {
            switch(&value).map_err(|error| format!("{name}: {error}"))?
        }
        (None, None) => false,
    };
    Ok(Command::Run(Options {
        directory: path(directory, "dir")?.unwrap_or_else(|| PathBuf::from("torrents")),
        config: path(config, "config")?,
        allow_loopback,
        fixed,
    }))
}

/// Without the space around it and without the quotes that `docker run --env-file` and the lists in
/// Compose files leave on.
fn bare(text: &str) -> &str {
    let text = text.trim();
    let within = |quote| text.strip_prefix(quote)?.strip_suffix(quote);
    within('"').or_else(|| within('\'')).unwrap_or(text)
}

/// Those of the variables that look like settings and are none, for they may be misspelt.
pub fn unknown(variables: impl Iterator<Item = OsString>) -> impl Iterator<Item = String> {
    let others = ["dir", "config", "allow_loopback", FORCE_ENCRYPTION];
    variables
        .filter_map(|name| name.into_string().ok())
        .filter(move |name| {
            // Only Windows finds a variable whatever its case.
            let found = cfg!(windows) || !name.contains(|c: char| c.is_ascii_lowercase());
            let setting = name.strip_prefix("TSR_").map(str::to_ascii_lowercase);
            setting.is_some_and(|setting| {
                let known = others.contains(&setting.as_str())
                    || KEYS.iter().any(|key| key.name == setting);
                // Kubernetes has these for services called `tsr` or `tsr-...`.
                !name.contains("_SERVICE_") && !name.contains("_PORT") && !(found && known)
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::settings::Tls;
    use tsr_engine::{Mode, Time};

    const NOTHING: &[(&str, &str)] = &[];

    fn read(line: &str, variables: &[(&str, &str)]) -> Result<Command, String> {
        let arguments = line.split_whitespace().map(OsString::from);
        let variable = |name: &str| {
            let mut variables = variables.iter();
            variables.find_map(|(known, value)| (*known == name).then(|| value.into()))
        };
        parse(arguments, variable)
    }

    fn try_open(line: &str, variables: &[(&str, &str)]) -> Result<Config, String> {
        match read(line, variables)? {
            Command::Run(options) => Config::open(options),
            other => panic!("{line}: {other:?}"),
        }
    }

    fn open(line: &str, variables: &[(&str, &str)]) -> Config {
        try_open(line, variables).unwrap_or_else(|error| panic!("{line}: {error}"))
    }

    #[test]
    fn options_have_defaults_and_two_spellings() {
        let config = open("", NOTHING);
        let settings = config.settings();
        assert_eq!(settings.listen.to_string(), "127.0.0.1:8090");
        assert_eq!(
            (settings.limits.cache, settings.preload),
            (64 << 20, 32 << 20)
        );
        assert_eq!(settings.limits, tsr_engine::Limits::default());
        assert!(settings.trackers.is_none() && !config.allow_loopback);
        for line in [
            "--listen 0.0.0.0:80 --no-auth --cache 128 --allow-loopback --upload-limit 300 \
             --listen-tls [::]:443 --cert c --key k --dht false",
            "--upload-limit=300 --no-auth --cache=128 --listen=0.0.0.0:80 --allow-loopback \
             --key=k --cert=c --listen-tls=[::]:443 --dht=false",
        ] {
            let config = open(line, NOTHING);
            let settings = config.settings();
            assert_eq!(settings.listen.to_string(), "0.0.0.0:80");
            let tls = Tls {
                listen: "[::]:443".parse().unwrap(),
                certificate: "c".into(),
                key: "k".into(),
            };
            assert_eq!(settings.tls, Some(tls));
            assert_eq!(settings.limits.cache, 128 << 20);
            assert_eq!(settings.limits.upload, Some(300 << 10));
            assert!(config.allow_loopback && !settings.limits.dht && settings.limits.pex);
        }
        let limits = open("--encryption off --ipv6=on", NOTHING)
            .settings()
            .limits;
        assert_eq!(
            (limits.encryption, limits.ipv6),
            (Mode::Never, Mode::Always)
        );
        let time = |line| open(line, NOTHING).settings().limits.time;
        let (ahead, behind) = (60, 15);
        assert_eq!(time("--seconds-ahead 60"), None);
        assert_eq!(
            time("--by-time true --seconds-ahead 60"),
            Some(Time { ahead, behind })
        );
        let config = open("--listen 0.0.0.0:80 --auth a:b=c", NOTHING);
        assert_eq!(config.settings().auth.as_deref(), Some("a:b=c"));
        assert_eq!(read("--cache 64 --help", NOTHING), Ok(Command::Help));
        assert_eq!(read("--version", NOTHING), Ok(Command::Version));
    }

    #[test]
    fn variables_stand_for_flags() {
        let variables = [
            ("TSR_LISTEN", "0.0.0.0:80"),
            ("TSR_NO_AUTH", "1"),
            ("TSR_CACHE", "32"),
            ("TSR_HOSTS", "tv.example, b.example"),
            ("TSR_AUTH", ""),
            ("TSR_PORT", "tcp://10.0.0.1:80"),
        ];
        let settings = open("--cache 128", &variables).settings();
        assert_eq!(settings.listen.to_string(), "0.0.0.0:80");
        assert_eq!(settings.hosts, ["tv.example", "b.example"]);
        assert_eq!(settings.limits.cache, 128 << 20);
        for (line, variables, encryption) in [
            ("--force-encryption true", NOTHING, Mode::Always),
            ("", &[("TSR_FORCE_ENCRYPTION", "false")], Mode::Auto),
            (
                "--encryption off",
                &[("TSR_FORCE_ENCRYPTION", "true")],
                Mode::Never,
            ),
        ] {
            assert_eq!(
                open(line, variables).settings().limits.encryption,
                encryption
            );
        }
        let error = try_open("", &[("TSR_DHT", "maybe")]).err().unwrap();
        assert!(error.contains("TSR_DHT"), "{error}");
        let variables = [
            ("TSR_AUTH", "\"a:b\""),
            ("TSR_CACHE", " 32\r\n"),
            ("TSR_S3_PREFIX", "'films'"),
            ("TSR_DHT", "''"),
        ];
        let Ok(Command::Run(options)) = read("", &variables) else {
            panic!("the variables are refused");
        };
        let given = options.fixed.values().map(|(_, value)| value.clone());
        assert_eq!(
            given.collect::<Vec<_>>(),
            ["a:b".into(), 32.into(), "films".into()]
        );
    }

    #[test]
    fn trackers_are_named_or_in_a_file() {
        let directory = crate::stand::Directory::new();
        std::fs::create_dir(&directory.0).unwrap();
        let file = directory.0.join("trackers");
        std::fs::write(&file, "# mine\nudp://a.example:1/x\nwss://b.example\n").unwrap();
        let trackers = |text: &str| {
            let config = try_open("", &[("TSR_TRACKERS", text)])?;
            Ok::<_, String>(config.settings().trackers.clone().unwrap())
        };
        let (a, b) = ("udp://a.example:1/x", "http://b.example/y?k=1");
        assert_eq!(trackers(file.to_str().unwrap()).unwrap(), [a]);
        for text in [
            format!("{a},{b}"),
            format!("{a}, {b},"),
            format!("\n  {a}\r\n  {b}\n"),
        ] {
            assert_eq!(trackers(&text).unwrap(), [a, b], "{text:?}");
        }
        for wrong in ["b.example/y", "wss://b.example", "udp:/b.example:1"] {
            let error = trackers(&format!("{a}, {wrong}")).unwrap_err();
            let named = format!("TSR_TRACKERS: \"{wrong}\" is not");
            assert!(error.starts_with(&named), "{error}");
        }
        assert!(trackers("/no/such/file").is_err());
    }

    #[test]
    fn the_file_can_be_undone() {
        let directory = crate::stand::Directory::new();
        std::fs::create_dir(&directory.0).unwrap();
        let file = r#"{"auth": "a:b", "download_limit": 5, "trackers": [], "hosts": ["a"],
            "s3_endpoint": "https://a", "s3_bucket": "default", "cache": 20}"#;
        std::fs::write(directory.0.join("config.json"), file).unwrap();
        let variables = [
            ("TSR_DIR", directory.0.to_str().unwrap()),
            ("TSR_AUTH", "default"),
            ("TSR_NO_AUTH", "true"),
            ("TSR_DOWNLOAD_LIMIT", "default"),
            ("TSR_TRACKERS", "default"),
            ("TSR_HOSTS", "default"),
            ("TSR_CACHE", "default"),
            ("TSR_DOWNLOADS", "default"),
            ("TSR_S3_REGION", "default"),
        ];
        let settings = open("", &variables).settings();
        assert_eq!((&settings.auth, settings.limits.download), (&None, None));
        assert!(settings.trackers.is_none() && settings.hosts.is_empty());
        assert_eq!(
            (settings.limits.cache, settings.preload),
            (64 << 20, 32 << 20)
        );
        assert!(settings.downloads.ends_with("default"));
        let bucket = settings.s3.as_ref().unwrap();
        assert_eq!((&*bucket.name, &*bucket.region), ("default", "default"));
        let variables = [variables[0], ("TSR_S3_ENDPOINT", "default")];
        assert!(open("", &variables).settings().s3.is_none());
    }

    #[test]
    fn every_setting_is_told_of() {
        let settings = include_str!("../../docs/settings.md");
        let compose = include_str!("../../deploy/compose.yaml");
        // These need "ports" and "volumes" to go with them.
        let apart = ["listen", "listen_tls", "downloads", "cert", "key"];
        for key in &KEYS {
            let variable = format!("TSR_{}", key.name.to_ascii_uppercase());
            assert!(
                USAGE.contains(&format!("\n  --{} ", key.flag())),
                "{variable}"
            );
            assert!(settings.contains(&format!("`{variable}`")), "{variable}");
            let in_compose = compose.contains(&format!("\n      {variable}:"));
            assert_eq!(in_compose, !apart.contains(&key.name), "{variable}");
        }
    }

    #[test]
    fn misspelt_variables_are_noticed() {
        let names = [
            "TSR_CAHCE",
            "TSR_CACHE",
            "TSR_DIR",
            "TSR_FORCE_ENCRYPTION",
            "TSR_PORT_8090_TCP",
            "TSR_SERVICE_HOST",
            "TSR_MEDIA_PORT",
            "TSR_MEDIA_PORT_8090_TCP_ADDR",
            "TSR_MEDIA_SERVICE_PORT_HTTP",
            "HOME",
        ];
        let unknown: Vec<_> = unknown(names.into_iter().map(OsString::from)).collect();
        assert_eq!(unknown, ["TSR_CAHCE"]);
        let unknown = super::unknown([OsString::from("TSR_Cache")].into_iter());
        assert_eq!(unknown.count(), usize::from(!cfg!(windows)));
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
            ("--auth secret", "--auth: an account is not"),
            ("--listen localhost", "--listen"),
            ("--listen", "--listen needs a value"),
            ("--listen_tls [::1]:1", "--listen_tls"),
            ("--cache 15", "--cache"),
            ("--cache -1", "--cache"),
            ("--cache 99999999999999999", "--cache"),
            ("--connections 201", "--connections"),
            ("--hosts http://a", "--hosts"),
            ("--upload-limit -1", "--upload-limit"),
            ("--ipv6 true", "--ipv6"),
            ("--upload-limit 99999999999999999", "--upload-limit"),
            ("--no-auth=1", "--no-auth takes no value"),
            ("film.torrent", "film.torrent"),
        ] {
            let actual = try_open(line, NOTHING).err().unwrap();
            assert!(actual.contains(error), "{line}: {actual}");
        }
    }
}

//! The settings, by where each comes from: a flag, a variable, the file or nowhere. The file can
//! be changed while the server runs.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tokio::sync::{Mutex, MutexGuard};
use tokio::task::spawn_blocking;
use tsr_wire::json::{self, Value};

use crate::file;
use crate::memory;
use crate::options::Options;
use crate::settings::{
    ENCRYPTION, FORCE_ENCRYPTION, HIDDEN, Invalid, KEYS, Settings, Values, encryption,
};

/// The settings given at the start, each with where: `flag` or `env`.
pub type Fixed = BTreeMap<&'static str, (&'static str, Value)>;

pub struct Config {
    path: PathBuf,
    pub allow_loopback: bool,
    fixed: Fixed,
    state: RefCell<State>,
    /// The file is changed by one at a time.
    writing: Mutex<()>,
}

struct State {
    file: Values,
    /// All of them, with the defaults.
    values: Values,
    settings: Rc<Settings>,
    /// Whether the file can be written, or why not.
    writable: Result<(), &'static str>,
}

/// Changes that are good and not made yet.
pub struct Draft {
    state: State,
    /// The bytes of the file, and those to come in their place.
    write: Option<(Vec<u8>, Vec<u8>)>,
}

impl Draft {
    pub fn settings(&self) -> &Settings {
        &self.state.settings
    }
}

/// Why settings were not changed.
pub enum Failure {
    Invalid(Invalid),
    /// This one was given at the start.
    Fixed(String),
    ReadOnly,
    /// The password is not the one there is by now.
    Unauthorized,
    Io(String),
}

impl From<Invalid> for Failure {
    fn from(invalid: Invalid) -> Failure {
        Failure::Invalid(invalid)
    }
}

impl Config {
    pub fn open(options: Options) -> Result<Config, String> {
        let default = || options.directory.join("config.json");
        let path = options.config.clone().unwrap_or_else(default);
        let shown = |error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
        let bytes = read(&path).map_err(|error| shown(&error))?;
        if options.config.is_some() && !path.exists() {
            tsr_engine::warning!("{} is not there: no settings are read", path.display());
        }
        let file = parse(&bytes).map_err(|error| shown(&error))?;
        let values = merge(&options.fixed, &file);
        let settings = Settings::new(&values).map_err(|error| error.text)?;
        Ok(Config {
            allow_loopback: options.allow_loopback,
            fixed: options.fixed,
            state: RefCell::new(State {
                file,
                values,
                settings: Rc::new(settings),
                writable: writable(&path),
            }),
            path,
            writing: Mutex::new(()),
        })
    }

    pub fn settings(&self) -> Rc<Settings> {
        Rc::clone(&self.state.borrow().settings)
    }

    /// Whether the file has no say in this setting.
    pub fn is_fixed(&self, name: &str) -> bool {
        self.fixed.contains_key(name)
    }

    /// What `/api/settings` tells.
    pub fn document(&self) -> Value {
        let state = self.state.borrow();
        let member = |name: &str, value: Value| (name.to_string(), value);
        let settings = KEYS.iter().map(|key| {
            let secret = matches!(key.name, "auth" | "s3_secret_key");
            let value = match &state.values[key.name] {
                Value::String(text) if secret && !text.starts_with('@') => HIDDEN.into(),
                value => value.clone(),
            };
            let source = match self.fixed.get(key.name) {
                Some((source, _)) => source,
                None if state.file.contains_key(key.name) => "file",
                None => "default",
            };
            let about = vec![
                member("value", value),
                member("default", key.default(&state.values)),
                member("source", source.into()),
            ];
            member(key.name, Value::Object(about))
        });
        let mut members = vec![
            member("version", env!("CARGO_PKG_VERSION").into()),
            member("file", self.path.to_string_lossy().as_ref().into()),
            member("writable", Value::Bool(state.writable.is_ok())),
        ];
        if let Err(reason) = state.writable {
            members.push(member("reason", reason.into()));
        }
        if let Some(memory) = memory::total() {
            members.push(member("memory", (memory >> 20).into()));
        }
        members.push(member("settings", Value::Object(settings.collect())));
        Value::Object(members)
    }

    /// What the settings become with these changes. With `null` one goes back to its default.
    pub fn draft(&self, changes: &[(String, Value)]) -> Result<Draft, Failure> {
        let changes = changes.iter().map(|(name, value)| known(name, value));
        let changes = changes.collect::<Result<Vec<_>, _>>()?;
        if let Some((name, _)) = changes.iter().find(|(name, _)| self.is_fixed(name)) {
            return Err(Failure::Fixed((*name).to_string()));
        }
        let writable = writable(&self.path);
        let mut file = self.state.borrow().file.clone();
        let mut write = None;
        if !changes.is_empty() {
            writable.map_err(|_| Failure::ReadOnly)?;
            // Somebody may have edited the file meanwhile: that is not to be lost.
            let old = read(&self.path).map_err(|error| Failure::Io(error.to_string()))?;
            file = parse(&old)
                .map_err(|error| Invalid::new("", format!("{}: {error}", self.path.display())))?;
            for (name, value) in changes {
                match value {
                    Value::Null => file.remove(name),
                    value => file.insert(name, value),
                };
            }
            write = Some((old, encode(&file)));
        }
        let values = merge(&self.fixed, &file);
        let settings = Rc::new(Settings::new(&values)?);
        let state = State {
            file,
            values,
            settings,
            writable,
        };
        Ok(Draft { state, write })
    }

    /// Whether a draft makes this setting another one.
    pub fn is_changed(&self, draft: &Draft, name: &str) -> bool {
        self.state.borrow().values[name] != draft.state.values[name]
    }

    /// Writes the file, if a draft has something for it. Nothing else changes.
    pub async fn save(&self, draft: &mut Draft) -> Result<(), Failure> {
        let Some((old, new)) = draft.write.take() else {
            return Ok(());
        };
        let path = self.path.clone();
        let written = spawn_blocking(move || write(&path, &old, &new)).await;
        let written = written.map_err(io::Error::from).flatten();
        written.map_err(|error| Failure::Io(format!("cannot save the settings: {error}")))
    }

    pub fn adopt(&self, draft: Draft) {
        self.state.replace(draft.state);
    }

    /// Waits for settings being changed, and lets no more be until what it gives is dropped.
    pub async fn settle(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().await
    }
}

fn merge(fixed: &Fixed, file: &Values) -> Values {
    let mut values = Values::new();
    for key in &KEYS {
        let given = fixed.get(key.name).map(|(_, value)| value);
        let value = given.or_else(|| file.get(key.name)).cloned();
        let value = value.filter(|value| *value != Value::Null);
        let value = value.unwrap_or_else(|| key.default(&values));
        values.insert(key.name, value);
    }
    values
}

/// A setting by the name it has now, and a value that is good for it. `Null` is good for all.
fn known(name: &str, value: &Value) -> Result<(&'static str, Value), Invalid> {
    match (name, value) {
        (FORCE_ENCRYPTION, Value::Bool(forced)) => return Ok((ENCRYPTION, encryption(*forced))),
        (FORCE_ENCRYPTION, Value::Null) => return Ok((ENCRYPTION, Value::Null)),
        _ => {}
    }
    let key = KEYS.iter().find(|key| key.name == name);
    let key = key.ok_or_else(|| Invalid::new(name, "there is no such setting"))?;
    if *value != Value::Null {
        key.check(value).map_err(|text| Invalid::new(name, text))?;
    }
    Ok((key.name, value.clone()))
}

/// The bytes of the file, none if there is no file.
fn read(path: &Path) -> io::Result<Vec<u8>> {
    match fs::read(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        read => read,
    }
}

fn parse(bytes: &[u8]) -> Result<Values, Invalid> {
    // Editors on Windows start a file with a byte order mark.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut values = Values::new();
    // Docker mounts only files that are there, so some are made with nothing in them.
    if bytes.trim_ascii().is_empty() {
        return Ok(values);
    }
    match json::parse(bytes) {
        Ok(Value::Object(members)) => {
            let renamed = members.iter().any(|(name, _)| name == ENCRYPTION);
            for (name, value) in &members {
                if !renamed || name != FORCE_ENCRYPTION {
                    let (name, value) = known(name, value)?;
                    if value != Value::Null {
                        values.insert(name, value);
                    }
                }
            }
            Ok(values)
        }
        Ok(_) => Err(Invalid::new("", "not a JSON object")),
        Err(error) => Err(Invalid::new("", error)),
    }
}

/// One setting on a line, for people.
fn encode(values: &Values) -> Vec<u8> {
    let mut out = "{".to_string();
    for (at, (name, value)) in values.iter().enumerate() {
        out.push_str(if at > 0 { ",\n  \"" } else { "\n  \"" });
        out.push_str(name);
        out.push_str("\": ");
        value.write(&mut out);
    }
    out.push_str("\n}\n");
    out.into_bytes()
}

/// Tries it: the bits of a file do not tell of a read-only mount.
fn writable(path: &Path) -> Result<(), &'static str> {
    try_to_write(path).map_err(|error| match error.kind() {
        ErrorKind::ReadOnlyFilesystem => "read_only",
        _ => "denied",
    })
}

fn try_to_write(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true);
    match options.open(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        opened => return opened.map(drop),
    }
    let mut probe = path.as_os_str().to_owned();
    probe.push(".probe");
    options.create(true).open(&probe)?;
    fs::remove_file(&probe)
}

/// Puts `new` in place of `old`.
fn write(path: &Path, old: &[u8], new: &[u8]) -> io::Result<()> {
    // A link is to stay one.
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    match file::replace(&path, new) {
        // A file mounted by itself cannot be renamed over, nor may there be room next to it.
        Err(error)
            if path.exists()
                && matches!(
                    error.kind(),
                    ErrorKind::ResourceBusy
                        | ErrorKind::CrossesDevices
                        | ErrorKind::PermissionDenied
                        | ErrorKind::ReadOnlyFilesystem
                ) =>
        {
            let written = write_in_place(&path, new);
            if written.is_err() {
                let _ = write_in_place(&path, old);
            }
            written
        }
        replaced => replaced,
    }
}

/// The old bytes are only cut off once the new ones are all there, so the place of the old ones
/// is there to put them back. Until then spaces cover what is left of them: the server may be
/// killed in between, and is to read the file at its next start.
fn write_in_place(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).open(path)?;
    let mut covering = bytes.to_vec();
    covering.resize(bytes.len().max(file.metadata()?.len() as usize), b' ');
    file.write_all(&covering)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_of_an_older_version_is_read() {
        for (old, new) in [("true", "on"), ("false", "auto")] {
            let file = format!("{{\"force_encryption\": {old}}}");
            assert_eq!(
                parse(file.as_bytes()),
                Ok([(ENCRYPTION, new.into())].into())
            );
        }
        assert_eq!(parse(b"{\"force_encryption\": null}"), Ok(Values::new()));
        let both = b"{\"encryption\": \"off\", \"force_encryption\": true}";
        assert_eq!(parse(both), Ok([(ENCRYPTION, "off".into())].into()));
    }

    #[test]
    fn the_file_of_0_4_0_is_read_and_written_alike() {
        let bytes = include_bytes!("../tests/0.4.0/config.json");
        let values = parse(bytes).unwrap();
        assert_eq!((values.len(), &values["cache"]), (12, &96.into()));
        assert_eq!(encode(&values), bytes);
    }

    #[test]
    fn a_flag_stands_against_the_old_name_too() {
        let directory = crate::stand::Directory::new();
        let config = Config::open(Options {
            directory: directory.0.clone(),
            config: None,
            allow_loopback: false,
            fixed: [(ENCRYPTION, ("flag", "on".into()))].into(),
        });
        let changes = [("force_encryption".to_string(), Value::Bool(false))];
        let draft = config.unwrap().draft(&changes);
        assert!(matches!(draft, Err(Failure::Fixed(_))));
    }

    // To Windows a directory in the way is a denied file, which is written in place at once.
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_replaced_is_written_in_place() {
        let directory = crate::stand::Directory::new();
        fs::create_dir(&directory.0).unwrap();
        let path = directory.0.join("config.json");
        fs::write(&path, "the old one, which is longer").unwrap();
        // What a file has in the way of a rename when it is mounted by itself.
        fs::create_dir(directory.0.join("config.json.tmp")).unwrap();
        assert!(write(&path, b"", b"new").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"the old one, which is longer");
        write_in_place(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn mistakes_in_the_file_are_named() {
        for (text, error) in [
            ("", None),
            ("\u{feff}{\"cache\": null, \"trackers\": []}\n", None),
            ("[]", Some("not a JSON object")),
            ("{\"cahce\": 64}", Some("cahce: ")),
            (
                "{\"cache\": \"64\"}",
                Some("cache: \"64\" is not a whole number"),
            ),
            ("{\"dht\": 1}", Some("dht: ")),
            ("{\"trackers\": [\"wss://a/b\"]}", Some("trackers: ")),
            ("{\"auth\": \"secret\"}", Some("auth: an account is not")),
        ] {
            let actual = parse(text.as_bytes()).err().map(|error| error.to_string());
            match (&actual, error) {
                (None, None) => {}
                (Some(actual), Some(error)) if actual.starts_with(error) => {}
                _ => panic!("{text}: {actual:?}"),
            }
        }
    }
}

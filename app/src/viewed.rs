//! Which files were watched and where they were left, by the numbers clients know them by.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use tokio::task::spawn_blocking;
use tsr_engine::InfoHash;
use tsr_wire::json::{self, Value};
use tsr_wire::link::hex;
use tsr_wire::magnet::parse_hash;

use crate::file;

/// Clients may name any torrent, and all marks stay in memory.
const MAX_MARKS: usize = 50_000;

/// Where the files of torrents were left, in seconds. 0 for one watched to its end, or if nobody
/// has told.
type Marks = BTreeMap<InfoHash, BTreeMap<u32, f64>>;

#[derive(Default)]
pub struct Viewed {
    path: PathBuf,
    marks: RefCell<Marks>,
    /// Whether the file is behind.
    changed: Cell<bool>,
}

impl Viewed {
    pub fn open(path: PathBuf) -> io::Result<Viewed> {
        let marks = match fs::read(&path) {
            Ok(bytes) => decode(&bytes).or_else(|error| {
                // The next mark would write over it.
                let aside = path.with_extension("broken");
                tsr_engine::warning!("{} is set aside: {error}", path.display());
                fs::rename(&path, aside).map(|()| BTreeMap::new())
            })?,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => {
                let error = format!("{}: {error}", path.display());
                return Err(io::Error::other(error));
            }
        };
        Ok(Viewed {
            path,
            marks: RefCell::new(marks),
            changed: Cell::new(false),
        })
    }

    /// Marks a file, and with a time tells where it was left: a player that only reads it does
    /// not know. Gives whether that is news.
    pub fn set(&self, hash: &InfoHash, number: u32, time: Option<f64>) -> Result<bool, String> {
        let mut marks = self.marks.borrow_mut();
        let old = marks.get(hash).and_then(|marks| marks.get(&number));
        match (old, time) {
            (Some(_), None) => return Ok(false),
            (Some(old), Some(new)) if *old == new => return Ok(false),
            (Some(_), Some(_)) => {}
            (None, _) if marks.values().map(BTreeMap::len).sum::<usize>() < MAX_MARKS => {}
            (None, _) => return Err("too many files are marked as viewed".to_string()),
        }
        let marks = marks.entry(*hash).or_default();
        marks.insert(number, time.unwrap_or(0.0));
        self.changed.set(true);
        Ok(true)
    }

    /// Takes the mark off a file, or off all files of the torrent.
    pub fn remove(&self, hash: &InfoHash, number: Option<u32>) {
        let mut marks = self.marks.borrow_mut();
        let Some(own) = marks.get_mut(hash) else {
            return;
        };
        let changed = number.is_none_or(|number| own.remove(&number).is_some());
        if number.is_none() || own.is_empty() {
            marks.remove(hash);
        }
        self.changed.set(self.changed.get() || changed);
    }

    /// How many files of a torrent are marked.
    pub fn count(&self, hash: &InfoHash) -> usize {
        self.marks.borrow().get(hash).map_or(0, BTreeMap::len)
    }

    /// The file with the highest number: where TorrServer starts a playlist `fromlast`.
    pub fn last(&self, hash: &InfoHash) -> Option<u32> {
        let marks = self.marks.borrow();
        marks.get(hash)?.keys().next_back().copied()
    }

    /// The marks of one torrent or of all, as TorrServer lists them.
    pub fn list(&self, only: Option<&InfoHash>) -> Value {
        let marks = self.marks.borrow();
        let marks = marks
            .iter()
            .filter(|(hash, _)| only.is_none_or(|only| only == *hash));
        let marks = marks.flat_map(|(hash, numbers)| {
            let name = hex(hash);
            numbers.iter().map(move |(&number, &time)| {
                Value::Object(vec![
                    ("hash".to_string(), name.as_str().into()),
                    ("file_index".to_string(), u64::from(number).into()),
                    ("timecode".to_string(), seconds(time)),
                ])
            })
        });
        Value::Array(marks.collect())
    }

    /// Writes the marks if they have changed. One call at a time.
    pub async fn save(&self) -> Result<(), String> {
        if !self.changed.replace(false) {
            return Ok(());
        }
        let (path, text) = (self.path.clone(), encode(&self.marks.borrow()));
        let written = spawn_blocking(move || file::replace(&path, text.as_bytes())).await;
        written.map_err(io::Error::from).flatten().map_err(|error| {
            self.changed.set(true);
            format!("cannot save what was viewed: {error}")
        })
    }
}

fn seconds(time: f64) -> Value {
    Value::Number(time.to_string().into())
}

/// Reads a time that a client or the file gives, in seconds.
pub fn time(value: &Value) -> Option<f64> {
    let Value::Number(text) = value else {
        return None;
    };
    // No film is as long as thirty years.
    let time = text.parse().ok();
    time.filter(|time| (0.0..1e9).contains(time))
}

fn encode(marks: &Marks) -> String {
    let marks = marks.iter().map(|(hash, numbers)| {
        let numbers = numbers.iter();
        let numbers = numbers.map(|(number, &time)| (number.to_string(), seconds(time)));
        (hex(hash), Value::Object(numbers.collect()))
    });
    let mut out = String::new();
    Value::Object(marks.collect()).write(&mut out);
    out
}

fn decode(bytes: &[u8]) -> Result<Marks, String> {
    let Value::Object(members) = json::parse(bytes)? else {
        return Err("it is not a JSON object".to_string());
    };
    let marks = members.iter().map(|(hash, numbers)| {
        let numbers: Option<_> = match numbers {
            Value::Object(numbers) => {
                let numbers = numbers.iter();
                let numbers = numbers.map(|(number, at)| Some((number.parse().ok()?, time(at)?)));
                numbers.collect()
            }
            // As version 0.1.0 wrote them.
            Value::Array(numbers) => {
                let numbers = numbers.iter().map(|number| match number {
                    Value::Number(number) => Some((number.parse().ok()?, 0.0)),
                    _ => None,
                });
                numbers.collect()
            }
            _ => None,
        };
        Some((parse_hash(hash)?, numbers?))
    });
    marks
        .collect::<Option<_>>()
        .ok_or_else(|| "it does not list files of torrents".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stand::Directory;

    const WRONG: &str = r#"{"0101010101010101010101010101010101010101":{"1":-5}}"#;

    #[test]
    fn a_broken_file_is_set_aside() {
        let directory = Directory::new();
        let path = directory.0.join("viewed.json");
        for junk in ["", "[]", r#"{"a":[1]}"#, r#"{"a":1}"#, WRONG] {
            fs::write(&path, junk).unwrap();
            let viewed = Viewed::open(path.clone()).unwrap();
            assert_eq!(viewed.list(None), Value::Array(Vec::new()));
            assert!(!path.exists());
            assert_eq!(
                fs::read(path.with_extension("broken")).unwrap(),
                junk.as_bytes()
            );
        }
        fs::create_dir(&path).unwrap();
        let error = Viewed::open(path).err().unwrap().to_string();
        assert!(error.contains("viewed.json: "), "{error}");
    }

    #[test]
    fn marks_of_0_4_0_are_read_and_written_alike() {
        let bytes = include_bytes!("../tests/0.4.0/viewed.json");
        let marks = decode(bytes).unwrap();
        assert_eq!(marks.values().map(BTreeMap::len).sum::<usize>(), 2);
        assert_eq!(encode(&marks).as_bytes(), bytes);
    }

    #[test]
    fn marks_of_the_first_version_are_read() {
        let old = format!(r#"{{"{}":[2,7]}}"#, hex(&[1; 20]));
        let marks = decode(old.as_bytes()).unwrap();
        assert_eq!(marks[&[1; 20]], BTreeMap::from([(2, 0.0), (7, 0.0)]));
        assert_eq!(decode(encode(&marks).as_bytes()).unwrap(), marks);
    }

    #[test]
    fn marks_have_a_limit() {
        let viewed = Viewed::default();
        for number in 0..MAX_MARKS as u32 {
            assert_eq!(viewed.set(&[1; 20], number, None), Ok(true));
        }
        assert!(viewed.set(&[2; 20], 1, None).is_err());
        assert_eq!(viewed.set(&[1; 20], 1, None), Ok(false));
        viewed.remove(&[1; 20], Some(1));
        assert_eq!(viewed.set(&[2; 20], 1, None), Ok(true));
    }
}

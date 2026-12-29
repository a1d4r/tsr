//! Which files were watched, by the numbers clients know them by.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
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

#[derive(Default)]
pub struct Viewed {
    path: PathBuf,
    marks: RefCell<BTreeMap<InfoHash, BTreeSet<u32>>>,
    /// Whether the file is behind.
    changed: Cell<bool>,
}

impl Viewed {
    pub fn open(path: PathBuf) -> io::Result<Viewed> {
        let marks = match fs::read(&path) {
            Ok(bytes) => decode(&bytes).or_else(|error| {
                // The next mark would write over it.
                let aside = path.with_extension("broken");
                eprintln!("{} is set aside: {error}", path.display());
                fs::rename(&path, aside).map(|()| BTreeMap::new())
            })?,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error),
        };
        Ok(Viewed {
            path,
            marks: RefCell::new(marks),
            changed: Cell::new(false),
        })
    }

    /// Whether the mark is new.
    pub fn set(&self, hash: &InfoHash, number: u32) -> Result<bool, String> {
        let mut marks = self.marks.borrow_mut();
        if marks.get(hash).is_some_and(|marks| marks.contains(&number)) {
            return Ok(false);
        }
        if marks.values().map(BTreeSet::len).sum::<usize>() >= MAX_MARKS {
            return Err("too many files are marked as viewed".to_string());
        }
        marks.entry(*hash).or_default().insert(number);
        self.changed.set(true);
        Ok(true)
    }

    /// Takes the mark off a file, or off all files of the torrent.
    pub fn remove(&self, hash: &InfoHash, number: Option<u32>) {
        let mut marks = self.marks.borrow_mut();
        let Some(own) = marks.get_mut(hash) else {
            return;
        };
        let changed = number.is_none_or(|number| own.remove(&number));
        if number.is_none() || own.is_empty() {
            marks.remove(hash);
        }
        self.changed.set(self.changed.get() || changed);
    }

    /// The file with the highest number: where TorrServer starts a playlist `fromlast`.
    pub fn last(&self, hash: &InfoHash) -> Option<u32> {
        self.marks.borrow().get(hash)?.last().copied()
    }

    /// The marks of one torrent or of all, as TorrServer lists them.
    pub fn list(&self, only: Option<&InfoHash>) -> Value {
        let marks = self.marks.borrow();
        let marks = marks
            .iter()
            .filter(|(hash, _)| only.is_none_or(|only| only == *hash));
        let marks = marks.flat_map(|(hash, numbers)| {
            let name = hex(hash);
            numbers.iter().map(move |&number| {
                Value::Object(vec![
                    ("hash".to_string(), name.as_str().into()),
                    ("file_index".to_string(), u64::from(number).into()),
                    ("timecode".to_string(), 0.into()),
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

fn encode(marks: &BTreeMap<InfoHash, BTreeSet<u32>>) -> String {
    let marks = marks.iter().map(|(hash, numbers)| {
        let numbers = numbers.iter().map(|&number| u64::from(number).into());
        (hex(hash), Value::Array(numbers.collect()))
    });
    let mut out = String::new();
    Value::Object(marks.collect()).write(&mut out);
    out
}

fn decode(bytes: &[u8]) -> Result<BTreeMap<InfoHash, BTreeSet<u32>>, String> {
    let Value::Object(members) = json::parse(bytes)? else {
        return Err("it is not a JSON object".to_string());
    };
    let marks = members.iter().map(|(hash, numbers)| {
        let Value::Array(numbers) = numbers else {
            return None;
        };
        let numbers = numbers.iter().map(|number| match number {
            Value::Number(number) => number.parse().ok(),
            _ => None,
        });
        Some((parse_hash(hash)?, numbers.collect::<Option<_>>()?))
    });
    let marks: Option<BTreeMap<_, BTreeSet<_>>> = marks.collect();
    marks.ok_or_else(|| "it does not list files of torrents".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stand::Directory;

    #[test]
    fn a_broken_file_is_set_aside() {
        let directory = Directory::new();
        fs::create_dir(&directory.0).unwrap();
        let path = directory.0.join("viewed.json");
        for junk in ["", "[]", r#"{"a":[1]}"#, r#"{"a":1}"#] {
            fs::write(&path, junk).unwrap();
            let viewed = Viewed::open(path.clone()).unwrap();
            assert_eq!(viewed.list(None), Value::Array(Vec::new()));
            assert!(!path.exists());
            assert_eq!(
                fs::read(path.with_extension("broken")).unwrap(),
                junk.as_bytes()
            );
        }
    }

    #[test]
    fn marks_have_a_limit() {
        let viewed = Viewed::default();
        for number in 0..MAX_MARKS as u32 {
            assert_eq!(viewed.set(&[1; 20], number), Ok(true));
        }
        assert!(viewed.set(&[2; 20], 1).is_err());
        assert_eq!(viewed.set(&[1; 20], 1), Ok(false));
        viewed.remove(&[1; 20], Some(1));
        assert_eq!(viewed.set(&[2; 20], 1), Ok(true));
    }
}

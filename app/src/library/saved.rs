//! The file a torrent is saved in.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::rc::Rc;

use tsr_engine::{Account, Bucket, InfoHash, Place, Storage};
use tsr_wire::bencode::{self, put_bytes, put_int};
use tsr_wire::link::hex;
use tsr_wire::magnet::Magnet;
use tsr_wire::torrent::{MAX_SIZE, Torrent};

use super::{Details, Entry, NOTES};

/// A torrent file, or the link its files are to be found by, with the description in it under a
/// name of its own.
pub fn encode(origin: Option<(&[u8], &[Vec<String>])>, entry: &Entry) -> Vec<u8> {
    let mut out = b"d".to_vec();
    if let Some((info, trackers)) = origin {
        if !trackers.is_empty() {
            put_bytes(&mut out, b"announce-list");
            out.push(b'l');
            for tier in trackers {
                out.push(b'l');
                for url in tier {
                    put_bytes(&mut out, url.as_bytes());
                }
                out.push(b'e');
            }
            out.push(b'e');
        }
        put_bytes(&mut out, b"info");
        out.extend_from_slice(info);
    } else if let Some(link) = &entry.magnet {
        put_bytes(&mut out, b"magnet");
        put_bytes(&mut out, link.as_bytes());
    }
    put_bytes(&mut out, b"tsr");
    out.push(b'd');
    put_bytes(&mut out, b"added");
    put_int(&mut out, entry.added.try_into().unwrap_or(i64::MAX));
    let details = &entry.details;
    for (name, value) in [
        ("category", &details.category),
        ("data", &details.data),
        ("poster", &details.poster),
    ] {
        put_text(&mut out, name, value);
    }
    if let Some(storage) = &entry.storage {
        put_bytes(&mut out, b"storage");
        out.push(b'd');
        match &storage.place {
            Place::Folder(folder) => put_text(&mut out, "folder", &folder.to_string_lossy()),
            Place::S3(bucket) => {
                put_text(&mut out, "bucket", &bucket.name);
                put_text(&mut out, "endpoint", &bucket.endpoint);
                put_text(&mut out, "prefix", &bucket.prefix);
                put_text(&mut out, "region", &bucket.region);
            }
        }
        out.push(b'e');
    }
    put_text(&mut out, "title", &details.title);
    out.extend_from_slice(b"ee");
    out
}

fn put_text(out: &mut Vec<u8>, name: &str, value: &str) {
    put_bytes(out, name.as_bytes());
    put_bytes(out, value.as_bytes());
}

pub fn read(path: &Path) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    let read = file.take(MAX_SIZE as u64 + 1).read_to_end(&mut bytes);
    read.map_err(|error| error.to_string())?;
    Ok(bytes)
}

pub fn load(path: &Path, account: &Rc<Account>) -> Result<(InfoHash, Entry), String> {
    let bytes = read(path)?;
    let (file, _) = bencode::parse_prefix(&bytes)?;
    let file = file.dict();
    let link = file.and_then(|file| file.get("magnet")?.bytes());
    let magnet = link.map(|link| String::from_utf8_lossy(link).into_owned());
    let (hash, name, length) = match &magnet {
        Some(link) => (Magnet::parse(link)?.info_hash, String::new(), 0),
        None => {
            let torrent = Torrent::parse(&bytes)?;
            (torrent.info_hash, torrent.info.name, torrent.info.length)
        }
    };
    if path
        .file_stem()
        .is_none_or(|stem| stem != hex(&hash).as_str())
    {
        return Err("its name is not its hash".to_string());
    }
    let description = file.and_then(|file| file.get("tsr")?.dict());
    let text_of = |dict: Option<bencode::Dict<'_>>, name| {
        let text = dict.and_then(|dict| dict.get(name)?.bytes());
        String::from_utf8_lossy(text.unwrap_or_default()).into_owned()
    };
    let text = |name| text_of(description, name);
    let place = description.and_then(|description| description.get("storage")?.dict());
    let place = place.map(|place| match place.get("folder") {
        Some(_) => Place::Folder(text_of(Some(place), "folder").into()),
        None => Place::S3(Bucket {
            endpoint: text_of(Some(place), "endpoint"),
            region: text_of(Some(place), "region"),
            name: text_of(Some(place), "bucket"),
            prefix: text_of(Some(place), "prefix"),
        }),
    });
    let storage = place.map(|place| {
        let notes = path.with_extension(NOTES);
        Storage::open(place, notes, Rc::clone(account)).map(Rc::new)
    });
    let storage = storage.transpose().map_err(|error| error.to_string())?;
    let added = description.and_then(|description| description.get("added")?.int());
    let entry = Entry {
        details: Details {
            title: text("title"),
            category: text("category"),
            poster: text("poster"),
            data: text("data"),
        },
        added: added.and_then(|added| added.try_into().ok()).unwrap_or(0),
        name,
        length,
        saved: true,
        magnet,
        storage,
        ..Entry::default()
    };
    Ok((hash, entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::EXTENSION;

    /// Written the same too: whoever goes back to 0.4.0 is to find the torrents there.
    #[test]
    fn torrents_saved_by_0_4_0_are_read() {
        let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/0.4.0");
        let bucket = Bucket {
            endpoint: "http://127.0.0.1:19004".to_string(),
            region: "us-east-1".to_string(),
            name: "video".to_string(),
            prefix: "tsr".to_string(),
        };
        let folder = || Place::Folder("/data/downloads".into());
        for (file, title, place, stored) in [
            (
                "1bd6369b772ad958da8372217d3ae64682b38325",
                "Фильм",
                Some(Place::S3(bucket.clone())),
                0,
            ),
            (
                "1f963cc893fa2d0a423e9e7bef31d997035c14ac",
                "Сериал",
                Some(folder()),
                300_000,
            ),
            (
                "5927c4706d1a3951618f80a0f75856e2fbd6b540",
                "x",
                Some(Place::S3(bucket)),
                12 << 20,
            ),
            (
                "abababababababababababababababababababab",
                "Later film",
                None,
                0,
            ),
            (
                "ed5fec30775ae77b66108a2e777d824be69a1b12",
                "x",
                Some(folder()),
                0,
            ),
        ] {
            let path = samples.join(file).with_extension(EXTENSION);
            let (hash, entry) = load(&path, &Rc::default()).unwrap();
            assert_eq!((hex(&hash).as_str(), entry.title()), (file, title));
            let storage = entry.storage.as_ref();
            assert_eq!(storage.map(|storage| storage.place.clone()), place);
            assert_eq!(storage.map_or(0, |storage| storage.stored()), stored);
            assert_eq!(entry.is_download(), place.is_some() && stored == 0);
            let bytes = fs::read(&path).unwrap();
            let torrent = Torrent::parse(&bytes).ok();
            let origin = torrent.as_ref().map(|it| (it.info_bytes, &*it.trackers));
            assert!(encode(origin, &entry) == bytes, "{file}");
        }
    }
}

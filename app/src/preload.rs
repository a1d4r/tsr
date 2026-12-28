//! Fetches the start of a file and its end, where containers have their index, before a player
//! asks for them. Nobody has to wait for it: clients hang up and ask how far it has come.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use tokio::task::{JoinHandle, spawn_local, yield_now};
use tsr_engine::InfoHash;

use crate::files::Files;
use crate::library::Library;

/// The cache keeps no more of the end of a file than this, nor than a sixteenth of itself.
const INDEX: u64 = 4 << 20;

pub struct Preload {
    pub planned: u64,
    pub given: Cell<u64>,
    pub running: Cell<bool>,
}

/// The parts of a file to fetch: half of the cache at most, like TorrServer.
fn parts(length: u64, piece: u64, cache: u64) -> [Range<u64>; 2] {
    let all = length.min(cache / 2);
    let index = match all < length && piece * 2 <= cache {
        true => INDEX.min(cache / 16),
        false => 0,
    };
    [0..all - index, length - index..length]
}

/// Starts to preload a file, at this position in the torrent. `None` if the torrent is at it.
pub fn start(
    library: &Rc<Library>,
    hash: InfoHash,
    files: &Files,
    file: usize,
    cache: u64,
) -> Option<JoinHandle<()>> {
    let length = files.info.files[file].length;
    let parts = parts(length, files.info.piece_length.into(), cache);
    let preload = library.with(&hash, |entry| {
        if entry
            .preload
            .as_ref()
            .is_some_and(|other| other.running.get())
        {
            return None;
        }
        Some(Rc::clone(entry.preload.insert(Rc::new(Preload {
            planned: parts.iter().map(|part| part.end - part.start).sum(),
            given: Cell::new(0),
            running: Cell::new(true),
        }))))
    })??;
    let library = Rc::clone(library);
    Some(spawn_local(async move {
        let [start, end] = parts.map(|part| read(&library, &hash, file, part, &preload.given));
        tokio::join!(start, end);
        preload.running.set(false);
    }))
}

/// Reads a part to its end, or until the torrent is closed.
async fn read(
    library: &Library,
    hash: &InfoHash,
    file: usize,
    part: Range<u64>,
    given: &Cell<u64>,
) {
    let Ok(mut reader) = library.engine.open(hash, file, part).await else {
        return;
    };
    while reader.left() > 0 && reader.ready().await.is_ok() {
        let all = reader.give(|parts| Ok(parts.iter().map(|part| part.len()).sum()));
        given.set(given.get() + all.unwrap_or(0) as u64);
        yield_now().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_planned_fits_the_cache() {
        const MIB: u64 = 1 << 20;
        let cache = 64 * MIB;
        for (length, piece, expected) in [
            (0, MIB, [0..0, 0..0]),
            (10, MIB, [0..10, 10..10]),
            (32 * MIB, MIB, [0..32 * MIB, 32 * MIB..32 * MIB]),
            (100 * MIB, MIB, [0..28 * MIB, 96 * MIB..100 * MIB]),
            (100 * MIB, cache, [0..32 * MIB, 100 * MIB..100 * MIB]),
        ] {
            assert_eq!(parts(length, piece, cache), expected, "{length} {piece}");
        }
    }
}

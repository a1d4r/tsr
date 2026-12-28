//! What is accepted adds up: files cover the data without gaps, pieces too, and paths are safe.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::torrent::{Info, Torrent, info_hash};

fn check(info: &Info) {
    let mut end = 0;
    for file in &info.files {
        assert_eq!(file.offset, end);
        end += file.length;
        for part in file.path.split('/') {
            assert!(!matches!(part, "" | "." | ".."), "{:?}", file.path);
        }
        assert!(!file.path.contains(|c: char| c == '\\' || c.is_control()));
    }
    assert_eq!(end, info.length);
    let sizes = (0..).map_while(|index| info.piece_size(index));
    assert_eq!(sizes.map(u64::from).sum::<u64>(), info.length);
}

fuzz_target!(|data: &[u8]| {
    if let Ok(torrent) = Torrent::parse(data) {
        check(&torrent.info);
        assert_eq!(Info::parse(torrent.info_bytes), Ok(torrent.info));
        assert_eq!(info_hash(torrent.info_bytes), torrent.info_hash);
    }
    if let Ok(info) = Info::parse(data) {
        check(&info);
    }
});

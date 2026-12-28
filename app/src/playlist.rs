//! Playlists of torrents, as TorrServer writes them.

use std::fmt::Write as _;

use tsr_wire::head::Request;

use crate::files::Files;

/// Files of these types are items of a playlist.
const VIDEO: &[&str] = &[
    "3g2", "3gp", "aaf", "asf", "avchd", "avi", "drc", "dv", "flv", "iso", "m2ts", "m2v", "m4p",
    "m4v", "mkv", "mng", "mov", "mp2", "mp4", "mpe", "mpeg", "mpg", "mpv", "mts", "mxf", "nsv",
    "ogv", "qt", "rm", "rmvb", "roq", "svi", "ts", "vob", "webm", "wmv", "yuv",
];
const AUDIO: &[&str] = &[
    "aac", "ac3", "aiff", "ape", "au", "dff", "dsf", "flac", "gsm", "it", "m4a", "mid", "mod",
    "mp3", "mpa", "mpga", "oga", "ogg", "opus", "ra", "s3m", "sid", "spx", "wav", "weba", "wma",
    "wv", "wvc", "xm",
];
const LISTS: &[&str] = &["m3u", "pls"];
/// These only go with a video.
const TRACKS: &[&str] = &[
    "dts", "dtshd", "ec3", "eac3", "mka", "mlp", "mp2", "thd", "truehd", "ass", "idx", "mks",
    "smi", "srt", "ssa", "sub", "sup", "ttml", "vtt",
];

/// The scheme and the host a client reaches us by, through a proxy or not.
pub fn origin(request: &Request, https: bool) -> String {
    let header = |name| {
        let value = request.header(name)?;
        std::str::from_utf8(value)
            .ok()
            .filter(|value| !value.is_empty())
    };
    let scheme = header("x-forwarded-proto").unwrap_or(if https { "https" } else { "http" });
    let host = header("x-forwarded-host").or_else(|| header("host"));
    format!("{scheme}://{}", host.unwrap_or("localhost"))
}

/// The playlist of a torrent from the file with the number `from` on.
pub fn write(files: &Files, hash: &str, origin: &str, from: Option<usize>) -> String {
    let mut out = "#EXTM3U\n".to_string();
    let link = |out: &mut String, (number, path): (usize, &str)| {
        let _ = write!(out, "{origin}/stream/");
        escape(out, base(path));
        let _ = write!(out, "?link={hash}&index={number}&play");
    };
    let from = from.filter(|from| (1..=files.len()).contains(from));
    let tracks: Vec<(usize, &str)> = files
        .iter()
        .map(|(number, file)| (number, file.path.as_str()))
        .filter(|(_, path)| is(path, &[AUDIO, TRACKS]))
        .collect();
    for (number, file) in files.iter().skip(from.unwrap_or(1) - 1) {
        let path = file.path.as_str();
        if !is(path, &[VIDEO, AUDIO, LISTS]) {
            continue;
        }
        let _ = writeln!(out, "#EXTINF:0,{}", base(path));
        let name = base(path);
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let mut own = tracks
            .iter()
            .filter(|&&(other, path)| other != number && belongs(path, stem))
            .peekable();
        if own.peek().is_some() {
            out.push_str("#EXTVLCOPT:input-slave=");
            for &track in own {
                link(&mut out, track);
                out.push('#');
            }
            out.push('\n');
        }
        link(&mut out, (number, path));
        out.push('\n');
    }
    out
}

fn base(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn is(path: &str, types: &[&[&str]]) -> bool {
    let extension = base(path).rsplit_once('.').map(|(_, extension)| extension);
    let extension = extension.unwrap_or_default().to_ascii_lowercase();
    types
        .iter()
        .any(|types| types.contains(&extension.as_str()))
}

/// Whether the path has the name of a video in it as whole words: `S01E1` is not in `S01E10`.
fn belongs(path: &str, stem: &str) -> bool {
    path.match_indices(stem).any(|(at, _)| {
        let next = path[at + stem.len()..].chars().next();
        next.is_none_or(|next| !next.is_alphanumeric())
    })
}

/// Writes one segment of the path of a URL.
fn escape(out: &mut String, segment: &str) {
    for byte in segment.bytes() {
        match byte.is_ascii_alphanumeric() || b"-_.~$&+:=@".contains(&byte) {
            true => out.push(char::from(byte)),
            false => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_go_with_their_video() {
        for (path, stem, expected) in [
            ("Show S01E1.rus.mka", "Show S01E1", true),
            ("sound/Show S01E1.mka", "Show S01E1", true),
            ("Show S01E1", "Show S01E1", true),
            ("Show S01E10.mka", "Show S01E1", false),
            ("Show S01E1я.mka", "Show S01E1", false),
            ("Show S01E10/Show S01E1.mka", "Show S01E1", true),
            ("other.mka", "Show S01E1", false),
        ] {
            assert_eq!(belongs(path, stem), expected, "{path}");
        }
    }

    #[test]
    fn names_are_escaped_as_a_segment() {
        let mut out = String::new();
        escape(&mut out, "a b?c#d%/ё;,&=.mkv");
        assert_eq!(out, "a%20b%3Fc%23d%25%2F%D1%91%3B%2C&=.mkv");
    }
}

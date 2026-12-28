//! How clients see the files of a torrent: their numbers and their types.

use std::cmp::Ordering;
use std::rc::Rc;

use tsr_wire::json::Value;
use tsr_wire::torrent::{File, Info};

/// The files of a torrent as clients number them.
pub struct Files {
    pub info: Rc<Info>,
    order: Vec<usize>,
}

impl Files {
    pub fn new(info: Rc<Info>) -> Files {
        let order = order(&info);
        Files { info, order }
    }

    /// The position in [`Info::files`] of the file with this number.
    pub fn position(&self, number: usize) -> Option<usize> {
        self.order.get(number.checked_sub(1)?).copied()
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// The files with their numbers.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &File)> {
        (1..).zip(self.order.iter().map(|&at| &self.info.files[at]))
    }

    /// The files as TorrServer lists them.
    pub fn list(&self) -> Value {
        let info = &self.info;
        let files = self.iter().map(|(id, file)| {
            // The only file may also stand in a directory, which then has a name of its own.
            let path = match info.files.len() == 1 && file.path == info.name {
                true => file.path.clone(),
                false => format!("{}/{}", info.name, file.path),
            };
            let mut members = vec![
                ("id".to_string(), (id as u64).into()),
                ("path".to_string(), Value::String(path)),
            ];
            if file.length > 0 {
                members.push(("length".to_string(), file.length.into()));
            }
            Value::Object(members)
        });
        Value::Array(files.collect())
    }
}

/// The files as positions in [`Info::files`], in the order TorrServer numbers them in, from 1.
/// Clients keep these numbers with what has been watched.
fn order(info: &Info) -> Vec<usize> {
    let mut order: Vec<usize> = (0..info.files.len()).collect();
    order.sort_by(|&a, &b| compare(&info.files[a].path, &info.files[b].path));
    order
}

/// Compares names as TorrServer does: at the first difference, numbers by their value and before
/// anything else. One of 20 digits or more is not a number.
fn compare(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let same = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    // The difference may be in the middle of a number.
    let digits = a[..same]
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let (a, b) = (&a[same - digits..], &b[same - digits..]);
    match (number(a), number(b)) {
        (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.cmp(b)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

fn number(text: &[u8]) -> Option<i64> {
    let digits = text.iter().take_while(|byte| byte.is_ascii_digit()).count();
    std::str::from_utf8(&text[..digits]).ok()?.parse().ok()
}

/// The `Content-Type` of a file by its name.
pub fn content_type(path: &str) -> &'static str {
    let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension.to_ascii_lowercase().as_str() {
        "mkv" | "mpv" => "video/x-matroska",
        "mp4" | "m4v" => "video/mp4",
        "avi" => "video/avi",
        // TorrServer says so for the sake of TV sets.
        "ts" | "m2ts" | "mts" | "mpg" | "mpeg" | "mpe" => "video/mpeg",
        "mov" | "qt" => "video/quicktime",
        "webm" => "video/webm",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "vob" => "video/x-ms-vob",
        "ogv" => "video/ogg",
        "mp3" | "mp2" | "m4a" => "audio/mpeg",
        "aac" => "audio/x-aac",
        "flac" => "audio/flac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/x-wav",
        "mka" => "audio/x-matroska",
        "srt" => "text/srt",
        "ass" | "ssa" => "text/ssa",
        "txt" => "text/plain; charset=utf-8",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episodes_go_by_their_numbers() {
        // What TorrServer's own tests expect of its order.
        let expected = [
            "Show/Episode 1.mp4",
            "Show/Episode 2.mp4",
            "Show/Episode 9.mp4",
            "Show/Episode 10.mp4",
            "Show/Episode 11.mp4",
            "Show/Episode 21.mp4",
        ];
        let mut names = expected;
        names.reverse();
        names.sort_by(|a, b| compare(a, b));
        assert_eq!(names, expected);
        for (first, second) in [
            ("1.mkv", "10.mkv"),
            ("S01E01.mkv", "S01E02.mkv"),
            ("Episode 1a.mkv", "Episode 1b.mkv"),
            ("a.mkv", "b.mkv"),
            ("a1", "a"),
            ("9", "99999999999999999999"),
        ] {
            assert_eq!(compare(first, second), Ordering::Less, "{first} {second}");
            assert_eq!(
                compare(second, first),
                Ordering::Greater,
                "{first} {second}"
            );
        }
    }

    /// Sorting may panic over an order that contradicts itself, and the names are a stranger's.
    #[test]
    fn the_order_is_one() {
        let mut names = vec![String::new()];
        for _ in 0..4 {
            let longer = names
                .iter()
                .flat_map(|name| ["0", "1", "9", " ", "a"].map(|end| format!("{name}{end}")));
            let mut longer: Vec<String> = longer.collect();
            names.append(&mut longer);
            names.sort_unstable();
            names.dedup();
        }
        names.extend(
            [
                "99999999999999999999",
                "a99999999999999999999",
                "00000000000000000000001",
            ]
            .map(String::from),
        );
        names.sort_by(|a, b| compare(a, b));
        for (at, name) in names.iter().enumerate() {
            for later in &names[at + 1..] {
                assert_eq!(compare(name, later), Ordering::Less, "{name:?} {later:?}");
            }
        }
    }
}

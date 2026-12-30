//! Files of the server, and those named in its settings.

use std::fs::{self, DirBuilder};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

pub use tsr_engine::file::replace;

/// Makes a directory that is private, and those above it. On Windows both it and its files are as
/// private as what they are made in.
pub fn create_directory(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path)
}

/// Reads a file somebody has named in the settings. It may be anything: a device has no end, and
/// a pipe waits for whoever writes to it.
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    let about = fs::metadata(path)?;
    if !about.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    if about.len() > 1 << 20 {
        return Err(io::Error::other("larger than 1 MiB"));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(about.len())
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

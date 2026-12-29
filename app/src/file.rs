//! Files that outlive a crash.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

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

/// Writes `bytes` to a file next to `path`, then puts it in place, so a crash leaves the old file
/// or the new one whole. A file already at `path` passes its permissions on; a new one is private.
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = Path::new(&temporary);
    // Windows neither opens a directory as a file nor needs it: NTFS logs a rename by itself.
    #[cfg(unix)]
    let directory = fs::File::open(
        path.parent()
            .filter(|directory| !directory.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(".")),
    )?;
    let previous = fs::metadata(path).ok();
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(temporary)?;
    let written = (|| {
        if let Some(previous) = &previous {
            file.set_permissions(previous.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(temporary, path)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(temporary);
        return Err(error);
    }
    #[cfg(unix)]
    directory.sync_all()?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn replace_keeps_the_permissions_of_the_file_it_replaces() {
        let directory = std::env::temp_dir().join(format!("tsr-replace-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("torrents");
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        replace(&path, b"one").unwrap();
        assert_eq!(mode(), 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        replace(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(mode(), 0o640);
        assert_eq!(
            fs::read_dir(&directory).unwrap().count(),
            1,
            "a temporary file is left"
        );
        fs::remove_dir_all(&directory).unwrap();
    }
}

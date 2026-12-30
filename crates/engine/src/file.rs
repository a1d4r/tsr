//! Files that outlive a crash.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Writes `bytes` to a file next to `path`, then puts it in place, so a crash leaves the old file
/// or the new one whole. A file already at `path` passes its permissions on; a new one is private.
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = Path::new(&temporary);
    // Windows neither opens a directory as a file nor needs it: NTFS logs a rename by itself.
    #[cfg(unix)]
    let directory = {
        // It is empty if the path is only a name.
        let above = path.parent().unwrap_or(path);
        fs::File::open(Path::new(".").join(above))?
    };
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

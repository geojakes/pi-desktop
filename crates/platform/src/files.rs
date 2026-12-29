//! Files and folders for this user alone, and the names of paths.

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// For files that only this user may read.
pub trait Private {
    /// A file that this makes is for this user alone. On Windows it gets its
    /// rights from its folder, see [`make_private_dir`].
    fn private(&mut self) -> &mut Self;
}

impl Private for OpenOptions {
    fn private(&mut self) -> &mut Self {
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(self, 0o600);
        self
    }
}

/// Makes a folder that only this user can look into, or makes the one that is
/// there such a folder. On Windows, what is made in it from then on is private
/// too.
pub fn make_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    return set_mode(path, 0o700);
    #[cfg(windows)]
    crate::user::own_alone(path)
}

/// Takes the rights to a file from everybody else.
pub fn make_private(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return set_mode(path, 0o600);
    #[cfg(windows)]
    {
        // It has them from its folder.
        let _ = path;
        Ok(())
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// The one name of what is at `path`, as other programs write it too.
/// Windows' own way begins with `\\?\`, which many programs cannot read.
pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    #[cfg(windows)]
    return Ok(plain(path));
    #[cfg(not(windows))]
    Ok(path)
}

/// Only where the other name means the same: a long path, or one with a name
/// that Windows would change, such as `nul`, keeps its prefix.
#[cfg(any(windows, test))]
fn plain(path: PathBuf) -> PathBuf {
    const MOST: usize = 240;
    const DEVICES: [&str; 6] = ["con", "prn", "aux", "nul", "com", "lpt"];
    let Some(text) = path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) else {
        return path;
    };
    let is_usual = |part: &str| {
        let stem = part.split('.').next().unwrap_or(part).trim_end();
        let stem = stem.trim_end_matches(|c: char| c.is_ascii_digit());
        !part.ends_with(['.', ' ']) && !DEVICES.contains(&&*stem.to_ascii_lowercase())
    };
    let plain = match text.strip_prefix(r"UNC\") {
        Some(share) => format!(r"\\{share}"),
        None if text.as_bytes().get(1) == Some(&b':') => text.to_owned(),
        None => return path,
    };
    if plain.len() > MOST || !plain.split('\\').all(is_usual) {
        return path;
    }
    plain.into()
}

/// Has a power cut not undo what was just named in this folder. Windows has
/// no such call, and NTFS keeps a log of names itself.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return File::open(path)?.sync_all();
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Removes a folder with all that is in it. On Windows a file cannot go while
/// anybody has it open, so this waits a moment for those who are about to
/// close it, and for a virus scanner.
pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_SHARING_VIOLATION,
        };
        const IN_USE: [u32; 3] = [
            ERROR_ACCESS_DENIED,
            ERROR_DIR_NOT_EMPTY,
            ERROR_SHARING_VIOLATION,
        ];
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match std::fs::remove_dir_all(path) {
                Err(e)
                    if e.raw_os_error()
                        .is_some_and(|c| IN_USE.contains(&(c as u32)))
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => return result,
            }
        }
    }
    #[cfg(not(windows))]
    std::fs::remove_dir_all(path)
}

/// Opens a file to read, but not what may have taken its place: a link is not
/// followed, and a pipe not waited for. What was opened may then not be a file.
pub fn open_itself(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use nix::libc::{O_NOFOLLOW, O_NONBLOCK};
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, O_NOFOLLOW | O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        std::os::windows::fs::OpenOptionsExt::custom_flags(
            &mut options,
            FILE_FLAG_OPEN_REPARSE_POINT,
        );
    }
    options.open(path)
}

/// Whether this, from `symlink_metadata`, is a socket.
pub fn is_socket(meta: &Metadata) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type());
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        // Rust tells links apart, but has no name for a socket. A file that is
        // only in the cloud is special too, but has a size.
        !meta.is_symlink()
            && !meta.is_dir()
            && meta.len() == 0
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_goes_once_its_files_are_closed() {
        let dir = std::env::temp_dir().join(format!("pp-gone-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        // SQLite does not let others delete its files, nor does this.
        let mut options = OpenOptions::new();
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
        let options = options.write(true).create(true);
        let file = options.open(dir.join("a/b")).unwrap();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(file);
        });
        remove_dir_all(&dir).unwrap();
        assert!(!dir.exists());
        reader.join().unwrap();
        let missing = remove_dir_all(&dir).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_path_loses_the_prefix_of_windows_only_if_it_means_the_same() {
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        for (from, to) in [
            (r"\\?\C:\Users\ann\code", r"C:\Users\ann\code"),
            (r"\\?\UNC\nas\share\code", r"\\nas\share\code"),
            (r"\\?\C:\", r"C:\"),
            (r"\\?\C:\a\nul.txt", r"\\?\C:\a\nul.txt"),
            (r"\\?\C:\a\COM1", r"\\?\C:\a\COM1"),
            (r"\\?\C:\a.\b", r"\\?\C:\a.\b"),
            (r"\\?\C:\a\company", r"C:\a\company"),
            (r"\\?\Volume{1-2}\a", r"\\?\Volume{1-2}\a"),
            (&*long, &*long),
            ("/tmp/a", "/tmp/a"),
        ] {
            assert_eq!(plain(from.into()), PathBuf::from(to), "{from}");
        }
    }
}

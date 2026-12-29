//! Unix sockets, which Windows has too since 2018. Rust's own library does not
//! have them there yet.

#[cfg(unix)]
pub use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
pub use uds_windows::{UnixListener, UnixStream};

use std::io;
use std::net::Shutdown;
use std::path::Path;

/// The longest name of a socket, in bytes: 108 with a zero, and 104 on a Mac.
const LONGEST: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

/// Whether a socket can have this path.
pub fn check_path(path: &Path) -> io::Result<()> {
    if path.as_os_str().len() <= LONGEST {
        return Ok(());
    }
    let why = format!("a socket's path can have {LONGEST} bytes at most");
    Err(io::Error::new(io::ErrorKind::InvalidInput, why))
}

/// Connects to a socket. `NotFound` or `ConnectionRefused` if nobody listens.
pub fn connect(path: &Path) -> io::Result<UnixStream> {
    let result = UnixStream::connect(path);
    // Windows has other words for it.
    if cfg!(windows) && result.is_err() && path.symlink_metadata().is_err() {
        return Err(io::ErrorKind::NotFound.into());
    }
    result
}

/// Whether the process at the other end runs as this user.
pub fn is_same_user(stream: &UnixStream) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
        getsockopt(stream, PeerCredentials)
            .is_ok_and(|c| c.uid() == nix::unistd::geteuid().as_raw())
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        nix::unistd::getpeereid(stream).is_ok_and(|(uid, _)| uid == nix::unistd::geteuid())
    }
    #[cfg(windows)]
    {
        crate::user::is_at_other_end(stream)
    }
}

/// Ends a connection from any thread, also while another one reads from it or
/// writes to it.
pub fn end(stream: &UnixStream) {
    let _ = stream.shutdown(Shutdown::Both);
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        // On Windows, that does not wake a thread that waits already.
        // SAFETY: the socket is open for as long as `stream` is there.
        unsafe {
            let socket = stream.as_raw_socket() as windows_sys::Win32::Foundation::HANDLE;
            windows_sys::Win32::System::IO::CancelIoEx(socket, std::ptr::null());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::thread;
    use std::time::{Duration, Instant};

    fn pair(name: &str) -> (UnixStream, UnixStream) {
        let path = std::env::temp_dir().join(format!("pp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(connect(&path).unwrap_err().kind(), io::ErrorKind::NotFound);
        let listener = UnixListener::bind(&path).unwrap();
        let meta = path.symlink_metadata().unwrap();
        assert!(crate::files::is_socket(&meta));
        let ours = connect(&path).unwrap();
        let theirs = listener.accept().unwrap().0;
        drop(listener);
        let left = connect(&path).unwrap_err().kind();
        assert_eq!(left, io::ErrorKind::ConnectionRefused);
        std::fs::remove_file(path).unwrap();
        (ours, theirs)
    }

    #[test]
    fn the_other_end_is_this_user() {
        let (ours, theirs) = pair("user");
        assert!(is_same_user(&ours) && is_same_user(&theirs));
    }

    #[test]
    fn a_connection_ends_while_threads_wait_in_it() {
        let (ours, theirs) = pair("end");
        let mut reader = ours.try_clone().unwrap();
        let read = thread::spawn(move || reader.read(&mut [0; 8]).unwrap_or(0));
        let mut writer = ours.try_clone().unwrap();
        // Until the other end, which reads nothing, has no more room.
        let write = thread::spawn(move || while writer.write_all(&[0; 4096]).is_ok() {});
        thread::sleep(Duration::from_millis(300));
        let begun = Instant::now();
        end(&ours);
        assert_eq!(read.join().unwrap(), 0);
        write.join().unwrap();
        assert!(begun.elapsed() < Duration::from_secs(5));
        drop(theirs);
    }

    #[test]
    fn a_read_gives_up_after_its_time() {
        let (mut ours, _theirs) = pair("time");
        ours.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        assert!(ours.read(&mut [0]).is_err());
    }
}

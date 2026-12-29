//! The app on disk.

#[cfg(unix)]
use std::ffi::CString;
use std::fs;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use semver::Version;

use crate::feed::Release;

/// A new version that is ready to take the place of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    pub version: Version,
    app: PathBuf,
}

/// Whether an app can be replaced where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Fine,
    /// On a disk image, or in the hidden place from where macOS runs a
    /// downloaded app until somebody moves it.
    NotInstalled,
    /// In a folder that belongs to somebody else.
    NotOurs,
}

/// What is where the app would move to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum There {
    Nothing,
    /// The app that asks. It belongs to somebody else, or it could update.
    Itself,
    /// A newer version, which this one must not replace.
    Newer(Version),
    /// This version or an older one. None if it does not say which.
    Replaceable(Option<Version>),
}

/// What is at `to`, for the `app` with this `version`.
pub fn there(app: &Path, version: &Version, to: &Path) -> There {
    if to == app {
        There::Itself
    } else if !to.exists() {
        There::Nothing
    } else {
        match version_of(to) {
            Some(other) if other > *version => There::Newer(other),
            other => There::Replaceable(other),
        }
    }
}

/// Of our own apps, whose `Info.plist` is text (`scripts/macos-app.sh`).
fn version_of(app: &Path) -> Option<Version> {
    let plist = fs::read_to_string(app.join("Contents/Info.plist")).ok()?;
    let (_, rest) = plist.split_once("<key>CFBundleShortVersionString</key>")?;
    let value = rest.trim_start().strip_prefix("<string>")?;
    value.split_once("</string>")?.0.parse().ok()
}

/// The bundle that a program runs from.
pub fn bundle_of(program: &Path) -> Option<PathBuf> {
    let app = program.parent()?.parent()?.parent()?;
    (app.extension()? == "app").then(|| app.to_owned())
}

/// Where the app belongs. Somebody who does not manage the Mac can only write
/// to a folder of their own.
pub fn applications() -> PathBuf {
    let all = PathBuf::from("/Applications");
    match std::env::home_dir() {
        Some(home) if !may_write(&all) => home.join("Applications"),
        _ => all,
    }
}

pub fn place(app: &Path) -> Place {
    if app.starts_with("/Volumes")
        || app
            .components()
            .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Place::NotInstalled;
    }
    let folder = app.parent().unwrap_or(app);
    if may_write(folder) && may_write(app) {
        Place::Fine
    } else {
        Place::NotOurs
    }
}

#[cfg(windows)]
fn may_write(_: &Path) -> bool {
    false
}

#[cfg(unix)]
fn may_write(path: &Path) -> bool {
    let path = CString::new(path.as_os_str().as_bytes());
    // SAFETY: a C string that lives until the end of the call.
    path.is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
}

impl Staged {
    pub(crate) fn unpack(
        archive: &Path,
        dir: &Path,
        release: &Release,
        now: &Path,
    ) -> Result<Self, String> {
        let broken = |why: String| format!("The new version cannot be used: {why}");
        fs::create_dir_all(dir).map_err(|e| broken(e.to_string()))?;
        let mut tar = Command::new("tar");
        tar.arg("-xzf").arg(archive).arg("-C").arg(dir);
        run(&mut tar).map_err(broken)?;
        let inside = fs::read_dir(dir).map_err(|e| broken(e.to_string()))?;
        let inside: Vec<_> = inside.flatten().map(|e| e.path()).collect();
        let [app] = &inside[..] else {
            return Err(broken("there is not one app in it".into()));
        };
        if cfg!(target_os = "macos") {
            is_the_same_app(app, release, now).map_err(broken)?;
        }
        Ok(Self {
            version: release.version.clone(),
            app: app.clone(),
        })
    }

    /// Puts the new version in the place of `app`, in one step. The old one
    /// goes where the new one was.
    pub fn install(&self, app: &Path) -> Result<(), String> {
        let swapped = swap(&self.app, app).or_else(|e| match e.kind() {
            // The app is on another disk than the user's own files.
            std::io::ErrorKind::CrossesDevices => copy_app(&self.app, app),
            _ => Err(e.to_string()),
        });
        swapped.map_err(|e| format!("The new version could not be installed. {e}"))
    }
}

/// The signature holds, and whoever signed the running app signed this one.
fn is_the_same_app(new: &Path, release: &Release, now: &Path) -> Result<(), String> {
    let codesign = || Command::new("/usr/bin/codesign");
    let mut verify = codesign();
    verify.args(["--verify", "--deep", "--strict"]);
    if let Some(team) = team(now)? {
        verify.arg(format!(
            "-R=anchor apple generic and certificate leaf[subject.OU] = \"{team}\""
        ));
    }
    run(verify.arg(new))?;
    for (key, expected) in [
        ("CFBundleIdentifier", read_plist(now, "CFBundleIdentifier")?),
        ("CFBundleShortVersionString", release.version.to_string()),
    ] {
        let value = read_plist(new, key)?;
        if value != expected {
            return Err(format!("its {key} is {value}"));
        }
    }
    Ok(())
}

/// The Apple team that signed an app. None for an app that is signed ad hoc.
fn team(app: &Path) -> Result<Option<String>, String> {
    let mut show = Command::new("/usr/bin/codesign");
    let out = show.args(["--display", "--verbose=2"]).arg(app).output();
    let out = out.map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("the app that runs has no signature".into());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let team = said
        .lines()
        .find_map(|l| l.strip_prefix("TeamIdentifier="))
        .filter(|team| *team != "not set");
    let is_plain = |team: &str| team.bytes().all(|b| b.is_ascii_alphanumeric());
    match team {
        Some(team) if !is_plain(team) => Err("the app's team is unknown".into()),
        team => Ok(team.map(str::to_owned)),
    }
}

fn read_plist(app: &Path, key: &str) -> Result<String, String> {
    let mut plutil = Command::new("/usr/bin/plutil");
    plutil.args(["-extract", key, "raw", "-o", "-"]);
    let value = run(plutil.arg(app.join("Contents/Info.plist")))?;
    Ok(value.trim().to_owned())
}

/// Puts a copy of `app` at `to`, over what is there. For an app that is not
/// installed yet: the user has already told macOS that they want it.
pub fn copy_app(app: &Path, to: &Path) -> Result<(), String> {
    let at = |e: std::io::Error| format!("{}: {e}", to.display());
    let name = to.file_name().unwrap_or_default();
    let new = to.with_file_name(format!(".{}.new", name.display()));
    let clear = || {
        let _ = fs::remove_dir_all(&new);
    };
    clear();
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder).map_err(at)?;
    }
    let (program, option) = if cfg!(target_os = "macos") {
        ("/usr/bin/ditto", "--noqtn")
    } else {
        ("cp", "-R")
    };
    let mut copy = Command::new(program);
    copy.arg(option);
    let done = run(copy.arg(app).arg(&new)).and_then(|_| {
        if to.exists() {
            swap(&new, to).map_err(at)
        } else {
            fs::rename(&new, to).map_err(at)
        }
    });
    clear();
    done
}

#[cfg(windows)]
fn swap(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(unix)]
fn swap(one: &Path, other: &Path) -> std::io::Result<()> {
    let [one, other] = [one, other].map(|p| CString::new(p.as_os_str().as_bytes()));
    let (one, other) = (one?, other?);
    // SAFETY: C strings that live until the end of the call.
    #[cfg(target_os = "macos")]
    let done = unsafe { libc::renamex_np(one.as_ptr(), other.as_ptr(), libc::RENAME_SWAP) };
    // SAFETY: the same.
    #[cfg(target_os = "linux")]
    let done = unsafe {
        let here = libc::AT_FDCWD;
        libc::renameat2(
            here,
            one.as_ptr(),
            here,
            other.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if done == 0 {
        return Ok(());
    }
    let why = std::io::Error::last_os_error();
    if why.raw_os_error() == Some(libc::ENOTSUP) {
        let disk = "This disk cannot exchange two apps in one step. Install the new version from its disk image.";
        return Err(std::io::Error::new(why.kind(), disk));
    }
    Err(why)
}

/// What a command prints, or what it says is wrong.
fn run(cmd: &mut Command) -> Result<String, String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd.stdin(Stdio::null()).output();
    let out = out.map_err(|e| format!("{name}: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(format!("{name}: {}", said.trim()))
}

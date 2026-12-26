//! From the feed to the installed app, with a web server on this computer.

#![cfg(unix)]

use std::env::consts::ARCH;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use pi_update::{
    Archive, Feed, Installation, Notice, Place, Release, There, Updates, check, copy_app, download,
    make_key, place, sign, there,
};
use semver::Version;

/// Serves files, and remembers what it was asked.
struct Server {
    dir: PathBuf,
    port: u16,
    asked: Arc<Mutex<Vec<String>>>,
    private_key: String,
    feed: Feed,
}

const NEW: &str = "1.10.0";

impl Server {
    fn new() -> Self {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pi-update-{}-{n}", std::process::id()));
        std::fs::create_dir_all(dir.join("web")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (web, log) = (dir.join("web"), asked.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut lines = BufReader::new(&stream).lines().map_while(Result::ok);
                let head: Vec<_> = lines.by_ref().take_while(|l| !l.is_empty()).collect();
                let name = head[0].split(' ').nth(1).unwrap().trim_start_matches('/');
                let body = std::fs::read(web.join(name));
                log.lock().unwrap().push(head.join("\n"));
                let mut out = &stream;
                let _ = match body {
                    // One that is cut off tells more than it sends.
                    Ok(body) => write!(
                        out,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len() + if name.contains("cut") { 100 } else { 0 }
                    )
                    .and_then(|()| out.write_all(&body)),
                    Err(_) => write!(out, "HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n"),
                };
            }
        });
        let (private_key, key) = make_key().unwrap();
        let url = format!("http://127.0.0.1:{port}/update.json");
        let feed = Feed { url, key };
        let server = Self {
            dir,
            port,
            asked,
            private_key,
            feed,
        };
        make_app(&server.app(), "1.9.0");
        server
    }

    fn app(&self) -> PathBuf {
        self.dir.join("Pi Desktop.app")
    }

    /// Publishes a version, whose note `change` can still change.
    fn publish(&self, version: &str, name: &str, change: impl Fn(&mut Release)) {
        let made = self.dir.join("made");
        make_app(&made.join("Pi Desktop.app"), version);
        let archive = self.dir.join("web").join(name);
        let mut tar = Command::new("tar");
        tar.arg("-czf").arg(&archive).arg("-C").arg(&made);
        assert!(tar.arg("Pi Desktop.app").status().unwrap().success());
        let url = format!("http://127.0.0.1:{}/{name}", self.port);
        let archive = Archive::of(&archive, url).unwrap();
        let mut release = Release {
            version: version.parse().unwrap(),
            notes: "Better.".into(),
            minimum_system: "15.0".into(),
            archives: [(ARCH.to_owned(), archive)].into(),
        };
        change(&mut release);
        let note = sign(&release, &self.private_key).unwrap();
        std::fs::write(self.dir.join("web/update.json"), note).unwrap();
    }

    fn check(&self, current: &str) -> Result<Option<Release>, String> {
        check(&self.feed, &current.parse().unwrap(), "15.6")
    }

    fn get(&self) -> Result<pi_update::Staged, String> {
        let release = self.check("1.9.0").unwrap().unwrap();
        download(&self.feed, &release, &self.staging(), &self.app())
    }

    fn staging(&self) -> PathBuf {
        self.dir.join("updates")
    }

    fn installed(&self) -> String {
        std::fs::read_to_string(self.app().join("Contents/MacOS/version")).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// On a Mac it has to be a signed one.
fn make_app(app: &Path, version: &str) {
    let programs = app.join("Contents/MacOS");
    let _ = std::fs::remove_dir_all(app);
    std::fs::create_dir_all(&programs).unwrap();
    std::fs::write(programs.join("version"), version).unwrap();
    std::fs::copy("/bin/ls", programs.join("app")).unwrap();
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.pi-desktop.test</string>
<key>CFBundleExecutable</key><string>app</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
</dict></plist>"#
    );
    std::fs::write(app.join("Contents/Info.plist"), plist).unwrap();
    if cfg!(target_os = "macos") {
        for part in [programs.join("version"), app.to_owned()] {
            let mut sign = Command::new("codesign");
            sign.args(["--force", "--sign", "-"]).arg(part);
            assert!(sign.output().unwrap().status.success());
        }
    }
}

#[test]
fn a_new_version_takes_the_place_of_the_app() {
    let server = Server::new();
    server.publish(NEW, "app.tar.gz", |_| {});
    let release = server.check("1.9.0").unwrap().unwrap();
    assert_eq!((&*release.notes, release.version.minor), ("Better.", 10));
    let staged = server.get().unwrap();
    assert_eq!(server.installed(), "1.9.0", "not before it is asked to");
    staged.install(&server.app()).unwrap();
    assert_eq!(server.installed(), NEW);
    // Nobody can tell from the requests who asked.
    let asked = server.asked.lock().unwrap();
    for request in &*asked {
        let mut names = request
            .lines()
            .skip(1)
            .map(|l| l.split(':').next().unwrap());
        assert!(
            names.all(|n| ["Host", "User-Agent", "Accept"].contains(&n)),
            "{request}"
        );
        assert!(request.contains("User-Agent: Pi Desktop\n") || request.ends_with("Pi Desktop"));
    }
}

#[test]
fn an_older_version_or_the_same_is_no_update() {
    let server = Server::new();
    server.publish("1.9.0", "app.tar.gz", |_| {});
    for current in ["1.9.0", "1.10.0", "2.0.0"] {
        assert_eq!(server.check(current), Ok(None), "{current}");
    }
    server.publish(NEW, "app.tar.gz", |r| r.minimum_system = "16.0".into());
    let refused = server.check("1.9.0").unwrap_err();
    assert!(refused.contains("needs macOS 16.0"), "{refused}");
    server.publish(NEW, "app.tar.gz", |r| r.archives.clear());
    let refused = server.check("1.9.0").unwrap_err();
    assert!(refused.contains("this kind of Mac"), "{refused}");
}

#[test]
fn a_changed_download_is_refused_and_the_app_stays() {
    let server = Server::new();
    let archive = server.dir.join("web/app.tar.gz");
    server.publish(NEW, "app.tar.gz", |_| {});
    let whole = std::fs::read(&archive).unwrap();
    let mut changed = whole.clone();
    *changed.last_mut().unwrap() ^= 1;
    for (bytes, why) in [(&changed[..], "signed"), (&whole[..100], "signed")] {
        std::fs::write(&archive, bytes).unwrap();
        let refused = server.get().unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    // Longer than the note says: curl stops.
    std::fs::write(&archive, [&whole[..], b"more"].concat()).unwrap();
    assert!(server.get().is_err());
    // The connection ends too early.
    server.publish(NEW, "cut.tar.gz", |r| {
        r.archives.get_mut(ARCH).unwrap().size += 1000
    });
    let refused = server.get().unwrap_err();
    assert!(refused.contains("did not finish"), "{refused}");
    // No archive at all.
    server.publish(NEW, "app.tar.gz", |r| {
        r.archives.get_mut(ARCH).unwrap().url += "x"
    });
    assert!(server.get().is_err());
    assert_eq!(server.installed(), "1.9.0");
    // What was left of the others is not in the way.
    server.publish(NEW, "app.tar.gz", |_| {});
    server.get().unwrap().install(&server.app()).unwrap();
    assert_eq!(server.installed(), NEW);
}

#[test]
fn a_feed_must_be_signed_and_there() {
    let server = Server::new();
    assert!(server.check("1.9.0").is_err(), "there is none");
    server.publish(NEW, "app.tar.gz", |_| {});
    let stranger = Feed {
        key: make_key().unwrap().1,
        ..server.feed.clone()
    };
    let current: Version = "1.9.0".parse().unwrap();
    let refused = check(&stranger, &current, "15.6").unwrap_err();
    assert!(refused.contains("not signed"), "{refused}");
    // Without TLS, only from this computer.
    let other = Feed {
        url: server.feed.url.replace("127.0.0.1", "localhost"),
        ..server.feed.clone()
    };
    let before = server.asked.lock().unwrap().len();
    assert!(check(&other, &current, "15.6").is_err());
    assert_eq!(server.asked.lock().unwrap().len(), before);
}

/// The note is ours, but the app in the archive is not what it says.
#[cfg(target_os = "macos")]
#[test]
fn an_app_without_a_good_signature_is_refused() {
    let server = Server::new();
    server.publish(NEW, "app.tar.gz", |r| r.version = "1.11.0".parse().unwrap());
    let refused = server.get().unwrap_err();
    assert!(refused.contains("CFBundleShortVersionString"), "{refused}");
    server.publish(NEW, "app.tar.gz", |r| {
        let made = server.dir.join("made/Pi Desktop.app");
        std::fs::write(made.join("Contents/MacOS/version"), "changed").unwrap();
        let archive = server.dir.join("web/app.tar.gz");
        let mut tar = Command::new("tar");
        tar.arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(server.dir.join("made"));
        assert!(tar.arg("Pi Desktop.app").status().unwrap().success());
        let about = r.archives.get_mut(ARCH).unwrap();
        *about = Archive::of(&archive, about.url.clone()).unwrap();
    });
    let refused = server.get().unwrap_err();
    assert!(refused.contains("codesign"), "{refused}");
    assert_eq!(server.installed(), "1.9.0");
}

#[test]
fn an_app_can_be_moved_to_its_place() {
    let server = Server::new();
    let folder = server.dir.join("Applications");
    std::fs::create_dir(&folder).unwrap();
    let to = folder.join("Pi Desktop.app");
    let version = || std::fs::read_to_string(to.join("Contents/MacOS/version")).unwrap();
    let version_of = |v: &str| v.parse::<Version>().unwrap();
    let there = |current: &str| there(&server.app(), &version_of(current), &to);
    assert_eq!(there("1.9.0"), There::Nothing);
    copy_app(&server.app(), &to).unwrap();
    assert_eq!(version(), "1.9.0");
    // An old disk image must not bring the old version back.
    assert_eq!(there("1.8.0"), There::Newer(version_of("1.9.0")));
    for current in ["1.9.0", NEW] {
        let older = There::Replaceable(Some(version_of("1.9.0")));
        assert_eq!(there(current), older, "{current}");
    }
    make_app(&server.app(), NEW);
    copy_app(&server.app(), &to).unwrap();
    assert_eq!(version(), NEW);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);

    assert_eq!(there("1.9.0"), There::Newer(version_of(NEW)));
    let itself = pi_update::there(&to, &version_of(NEW), &to);
    assert_eq!(itself, There::Itself);
    std::fs::write(to.join("Contents/Info.plist"), "strange").unwrap();
    assert_eq!(there("1.9.0"), There::Replaceable(None));

    assert_eq!(place(&to), Place::Fine);
    let image = Path::new("/Volumes/Pi Desktop/Pi Desktop.app");
    assert_eq!(place(image), Place::NotInstalled);
    let hidden = Path::new("/private/var/folders/x/T/AppTranslocation/Y/d/Pi Desktop.app");
    assert_eq!(place(hidden), Place::NotInstalled);
    assert_eq!(place(Path::new("/nowhere/Pi Desktop.app")), Place::NotOurs);
}

/// As the window does it, with everything that a user can press.
#[test]
fn from_the_notice_to_the_next_quit() {
    let server = Server::new();
    let installation = Installation {
        feed: Some(server.feed.clone()),
        version: "1.9.0".parse().unwrap(),
        system: "15.6".into(),
        app: Some(server.app()),
        home: server.dir.clone(),
    };
    let now = SystemTime::now();
    let mut updates = Updates::new(installation.clone());

    // Nobody hears of a check that failed, unless they asked for it.
    let check = updates.check(false, now).unwrap();
    assert!(updates.check(false, now).is_none(), "one at a time");
    updates.checked(check.run(), now);
    assert_eq!(updates.notice(), &Notice::None);
    let check = updates.check(true, now).unwrap();
    assert_eq!(updates.notice(), &Notice::Checking);
    updates.checked(check.run(), now);
    assert!(matches!(updates.notice(), Notice::NotChecked(_)));
    updates.dismiss();

    // After a failure, again in an hour.
    let hour = Duration::from_secs(60 * 60);
    assert!(updates.check(false, now + hour / 2).is_none());
    let now = now + hour;
    server.publish("1.9.0", "app.tar.gz", |_| {});
    let check = updates.check(false, now).unwrap();
    updates.checked(check.run(), now);
    assert_eq!(updates.notice(), &Notice::None);

    // Once a day.
    assert!(updates.check(false, now + 23 * hour).is_none());
    server.publish(NEW, "app.tar.gz", |_| {});
    let now = now + 24 * hour;
    let check = updates.check(false, now).unwrap();
    updates.checked(check.run(), now);
    assert!(matches!(updates.notice(), Notice::Available(r) if r.notes == "Better."));

    // "Later", also for the next start; but who asks is told.
    updates.later(now).unwrap();
    assert_eq!(updates.notice(), &Notice::None);
    let mut updates = Updates::new(installation.clone());
    let check = updates.check(false, now + hour).unwrap();
    updates.checked(check.run(), now + hour);
    assert_eq!(updates.notice(), &Notice::None);
    let check = updates.check(true, now + hour).unwrap();
    updates.checked(check.run(), now + hour);
    assert!(matches!(updates.notice(), Notice::Available(_)));

    // A download that fails can be tried again.
    let archive = server.dir.join("web/app.tar.gz");
    let whole = std::fs::read(&archive).unwrap();
    std::fs::write(&archive, "no").unwrap();
    let download = updates.download().unwrap();
    assert!(matches!(updates.notice(), Notice::Downloading(_)));
    assert!(updates.download().is_none());
    assert!(updates.check(true, now + hour).is_none());
    updates.downloaded(download.run());
    assert!(matches!(updates.notice(), Notice::NotDownloaded(..)));
    assert_eq!(updates.install(), Ok(false), "there is nothing to install");
    std::fs::write(&archive, whole).unwrap();
    let download = updates.download().unwrap();
    updates.downloaded(download.run());
    assert!(matches!(updates.notice(), Notice::Ready(v) if v.to_string() == NEW));

    // "Later" here means the next quit.
    updates.later(now).unwrap();
    assert_eq!(updates.notice(), &Notice::None);
    assert!(updates.check(false, now + 90 * hour).is_none());
    assert!(updates.check(true, now).is_none());
    assert!(matches!(updates.notice(), Notice::Ready(_)));
    assert_eq!(server.installed(), "1.9.0");
    assert_eq!(updates.install(), Ok(true));
    assert_eq!(updates.install(), Ok(false), "not the old one again");
    assert_eq!(server.installed(), NEW);

    // The next start clears up.
    let updates = Updates::new(installation);
    updates.clear_up()();
    assert!(!server.staging().exists());
}

#[test]
fn with_updates_off_nothing_is_asked() {
    let server = Server::new();
    server.publish(NEW, "app.tar.gz", |_| {});
    let mut installation = Installation {
        feed: Some(server.feed.clone()),
        version: "1.9.0".parse().unwrap(),
        system: "15.6".into(),
        app: Some(server.app()),
        home: server.dir.clone(),
    };
    let now = SystemTime::now();
    let mut updates = Updates::new(installation.clone());
    updates.set_automatic(false).unwrap();
    assert!(updates.check(false, now).is_none());
    let mut updates = Updates::new(installation.clone());
    assert!(updates.check(false, now).is_none(), "nor after a restart");
    assert!(updates.check(true, now).is_some());

    // A build of one's own has nowhere to look, and says so when asked.
    installation.feed = None;
    let mut updates = Updates::new(installation);
    updates.set_automatic(true).unwrap();
    assert!(updates.check(false, now).is_none());
    assert_eq!(updates.notice(), &Notice::None);
    assert!(updates.check(true, now).is_none());
    assert!(matches!(updates.notice(), Notice::NotChecked(why) if why.contains("release")));
    assert_eq!(server.asked.lock().unwrap().len(), 0);
}

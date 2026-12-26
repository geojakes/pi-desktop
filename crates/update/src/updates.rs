//! What the window shows about updates, and when it does what. Nothing here
//! waits: [`Check`] and [`Download`] are to be run elsewhere.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use semver::Version;

use crate::bundle::Staged;
use crate::feed::{self, Feed, Release};
use crate::settings::Settings;

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

const NO_FEED: &str = "This build of Pi Desktop does not update itself. Only a release does.";

/// The app that runs.
#[derive(Debug, Clone)]
pub struct Installation {
    pub feed: Option<Feed>,
    pub version: Version,
    /// The version of macOS.
    pub system: String,
    /// The bundle. None for a program that is not in one.
    pub app: Option<PathBuf>,
    /// The folder with the user's sessions.
    pub home: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    None,
    Checking,
    /// This is the latest version.
    Latest,
    NotChecked(String),
    Available(Release),
    Downloading(Release),
    NotDownloaded(Release, String),
    /// Restarting finishes it.
    Ready(Version),
    NotInstalled(String),
}

pub struct Updates {
    here: Installation,
    settings: Settings,
    notice: Notice,
    /// Whether the user asked for the check that runs.
    checking: Option<bool>,
    /// When to look again. None: at once.
    next_check: Option<SystemTime>,
    ready: Option<Staged>,
}

/// Asks the feed.
pub struct Check {
    feed: Feed,
    version: Version,
    system: String,
}

impl Check {
    pub fn run(self) -> Result<Option<Release>, String> {
        feed::check(&self.feed, &self.version, &self.system)
    }
}

/// Gets a new version ready.
pub struct Download {
    feed: Feed,
    release: Release,
    dir: PathBuf,
    app: PathBuf,
}

impl Download {
    pub fn run(self) -> Result<Staged, String> {
        feed::download(&self.feed, &self.release, &self.dir, &self.app)
    }
}

impl Updates {
    pub fn new(here: Installation) -> Self {
        Self {
            settings: Settings::read(&here.home),
            here,
            notice: Notice::None,
            checking: None,
            next_check: None,
            ready: None,
        }
    }

    pub fn notice(&self) -> &Notice {
        &self.notice
    }

    pub fn app(&self) -> Option<&PathBuf> {
        self.here.app.as_ref()
    }

    /// Whether this build looks for new versions by itself.
    pub fn is_automatic(&self) -> bool {
        self.settings.check_for_updates
    }

    pub fn set_automatic(&mut self, automatic: bool) -> std::io::Result<()> {
        self.settings.check_for_updates = automatic;
        self.settings.save()
    }

    /// Removes what the last update has left, which may take a while.
    pub fn clear_up(&self) -> impl FnOnce() + Send + use<> {
        let left = self.staging();
        move || {
            let _ = std::fs::remove_dir_all(left);
        }
    }

    fn staging(&self) -> PathBuf {
        self.here.home.join("updates")
    }

    /// A check, if it is time for one or the user `asked` for it.
    pub fn check(&mut self, asked: bool, now: SystemTime) -> Option<Check> {
        if matches!(self.notice, Notice::Downloading(_)) {
            return None;
        }
        if let Some(staged) = &self.ready {
            if asked {
                self.notice = Notice::Ready(staged.version.clone());
            }
            return None;
        }
        if asked {
            self.notice = Notice::Checking;
        }
        if let Some(was_asked) = &mut self.checking {
            *was_asked |= asked;
            return None;
        }
        let is_time = self.next_check.is_none_or(|next| now >= next);
        if !asked && !(self.settings.check_for_updates && is_time) {
            return None;
        }
        let Some((feed, _)) = self.here.feed.clone().zip(self.here.app.as_ref()) else {
            if asked {
                self.notice = Notice::NotChecked(NO_FEED.into());
            }
            return None;
        };
        self.checking = Some(asked);
        Some(Check {
            feed,
            version: self.here.version.clone(),
            system: self.here.system.clone(),
        })
    }

    pub fn checked(&mut self, found: Result<Option<Release>, String>, now: SystemTime) {
        let asked = self.checking.take().unwrap_or_default();
        // The network may not be up yet when a Mac has just started.
        self.next_check = Some(now + if found.is_ok() { DAY } else { HOUR });
        if matches!(self.notice, Notice::Downloading(_)) {
            return;
        }
        match found {
            Ok(Some(new)) if asked || self.settings.wants_to_hear_of(&new.version, now) => {
                self.notice = Notice::Available(new);
            }
            Ok(None) if asked => self.notice = Notice::Latest,
            Err(why) if asked => self.notice = Notice::NotChecked(why),
            _ => {}
        }
    }

    pub fn download(&mut self) -> Option<Download> {
        let (Notice::Available(release) | Notice::NotDownloaded(release, _)) = &self.notice else {
            return None;
        };
        let release = release.clone();
        let download = Download {
            feed: self.here.feed.clone()?,
            dir: self.staging(),
            app: self.here.app.clone()?,
            release: release.clone(),
        };
        self.notice = Notice::Downloading(release);
        Some(download)
    }

    pub fn downloaded(&mut self, result: Result<Staged, String>) {
        let Notice::Downloading(release) = &self.notice else {
            return;
        };
        self.notice = match result {
            Ok(staged) => {
                self.ready = Some(staged);
                Notice::Ready(release.version.clone())
            }
            Err(why) => Notice::NotDownloaded(release.clone(), why),
        };
    }

    /// The user does not want to hear of it now. A version that is ready is
    /// installed at the next quit all the same.
    pub fn later(&mut self, now: SystemTime) -> std::io::Result<()> {
        let notice = std::mem::replace(&mut self.notice, Notice::None);
        match notice {
            Notice::Available(release) | Notice::NotDownloaded(release, _) => {
                self.settings.later(&release.version, now);
                self.settings.save()
            }
            _ => Ok(()),
        }
    }

    pub fn dismiss(&mut self) {
        self.notice = Notice::None;
    }

    /// Puts a version that is ready in the place of the app. Returns whether
    /// there was one. Right before the app ends.
    pub fn install(&mut self) -> Result<bool, String> {
        let (Some(staged), Some(app)) = (self.ready.take(), &self.here.app) else {
            return Ok(false);
        };
        let done = staged.install(app);
        if let Err(why) = &done {
            self.notice = Notice::NotInstalled(why.clone());
        }
        done.map(|()| true)
    }
}

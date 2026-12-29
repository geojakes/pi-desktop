//! All the sessions of one device: making, finding, stopping and deleting
//! them. A session is loaded when somebody opens it, and stays loaded.
//!
//! ```text
//! <home>/host.db                    the session list and trusted folders
//! <home>/host.sock                  where clients connect
//! <home>/sessions/<id>/journal.db   what the session's clients were told
//! <home>/sessions/<id>/pi/          Pi's own session file
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use pi_session_protocol::{
    ApiProblem, ChangeFolder, ChangeSession, ChangesSince, CreateSession, FindFiles, Folder,
    ForkSession, FoundFiles, Position, SessionChanges, SessionInfo, SessionList, Status,
};
use serde_json::json;

use crate::files::Files;
use crate::fork;
use crate::git::{Compared, Git, NoGit};
use crate::index::{Index, IndexError};
use crate::journal::{Journal, JournalError};
use crate::keychain::Keychain;
use crate::launch::{self, PiFinder};
use crate::mcp::Mcp;
use crate::presence::{Presence, Present};
use crate::process::stop_leftover_pi;
use crate::providers::Providers;
use crate::session::{Config, News, PiLaunch, Session};
use crate::trust;

/// How long a new session may wait for what its folder is like. Git needs
/// longer only in a very large one.
const NOTE_WAIT: Duration = Duration::from_secs(5);

pub struct Options {
    pub home: PathBuf,
    pub pi_bin: Option<PathBuf>,
    /// Start Pi with the environment of the user's login shell.
    pub login_env: bool,
    pub idle_timeout: Option<Duration>,
    pub max_restarts: u32,
    /// How long a question waits when no client is connected.
    pub unattended_timeout: Duration,
    /// Extra arguments for every Pi.
    pub pi_args: Vec<String>,
    /// The `security` tool of macOS, if there is one to keep API keys with.
    pub security_tool: Option<PathBuf>,
}

/// Why the session API cannot do something: an HTTP status and its body.
#[derive(Debug)]
pub struct Problem {
    pub status: u16,
    pub body: ApiProblem,
}

impl Problem {
    pub fn new(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            body: ApiProblem {
                code: code.into(),
                message: message.into(),
                resources: Vec::new(),
            },
        }
    }

    fn internal(e: impl std::fmt::Display) -> Self {
        pi_session_wire::log!("pi-host: {e}");
        Self::new(500, "internal", e.to_string())
    }
}

impl From<IndexError> for Problem {
    fn from(e: IndexError) -> Self {
        Self::internal(e)
    }
}
impl From<JournalError> for Problem {
    fn from(e: JournalError) -> Self {
        Self::internal(e)
    }
}
impl From<std::io::Error> for Problem {
    fn from(e: std::io::Error) -> Self {
        Self::internal(e)
    }
}

/// A session's place in memory. Locked while it is loaded or deleted.
type Slot = Arc<Mutex<Option<Arc<Session>>>>;

pub struct Manager {
    options: Options,
    index: Arc<Index>,
    pub pi: Arc<PiFinder>,
    guard: PathBuf,
    pub providers: Providers,
    pub mcp: Mcp,
    files: Files,
    loaded: Mutex<HashMap<String, Slot>>,
    /// Held while a session is made, so that a repeated request waits for
    /// the first one's session.
    making: Mutex<()>,
    /// Held while this host finds out whether it can retire.
    retiring: Mutex<()>,
    closing: AtomicBool,
    /// Everybody who is connected, also to only the list: it shows which
    /// sessions have a question.
    presence: Arc<Presence>,
}

impl Manager {
    pub fn new(options: Options) -> Result<Arc<Self>, Box<dyn std::error::Error>> {
        std::fs::create_dir_all(options.home.join("sessions"))?;
        let index = Arc::new(Index::open(&options.home.join("host.db"))?);
        let guard = launch::write_guard(&options.home)?;
        let folder = options.home.join("providers");
        std::fs::create_dir_all(&folder)?;
        let providers = Providers {
            extension: launch::write_providers(&options.home)?,
            folder: folder.clone(),
            security_tool: options.security_tool.clone(),
        };
        let keychain = Arc::new(Keychain::new(
            options.security_tool.clone(),
            options.home.join("mcp-items"),
        ));
        let pi = Arc::new(PiFinder::new(options.pi_bin.clone(), options.login_env));
        Ok(Arc::new(Self {
            options,
            index,
            pi,
            guard,
            providers,
            mcp: Mcp { folder, keychain },
            files: Files::default(),
            loaded: Mutex::default(),
            making: Mutex::new(()),
            retiring: Mutex::new(()),
            closing: AtomicBool::new(false),
            presence: Presence::new(),
        }))
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.options.home.join("sessions").join(id)
    }

    /// Clears up after a host that did not stop properly: ends a Pi that
    /// still runs and closes what was open, so that the list is true.
    pub fn recover(self: &Arc<Self>) -> Result<(), IndexError> {
        for id in self.index.half_deleted()? {
            let manager = self.clone();
            thread::spawn(move || {
                let done = manager.end_leftover_pi(&id);
                if let Err(p) = done.and_then(|()| manager.remove_files(&id)) {
                    pi_session_wire::log!("pi-host: session {id}: {}", p.body.message);
                }
            });
        }
        if self.index.had_no_titles() {
            self.find_first_prompts()?;
        }
        for s in self.index.sessions()? {
            if s.status == Status::Working {
                self.index.turn_ended(&s.id, true);
            }
            if s.needs_input || !matches!(s.status, Status::Stopped | Status::Failed) {
                let manager = self.clone();
                thread::spawn(move || manager.open(&s.id));
            }
        }
        Ok(())
    }

    /// Names the sessions from before the list had names.
    fn find_first_prompts(&self) -> Result<(), IndexError> {
        for s in self.index.sessions()? {
            let found = Journal::open(&self.dir(&s.id).join("journal.db"))
                .and_then(|journal| journal.first_prompt());
            match found {
                Ok(Some(text)) => self.index.prompted(&s.id, &text)?,
                Ok(None) => {}
                Err(e) => pi_session_wire::log!("pi-host: session {}: {e}", *s.id),
            }
        }
        Ok(())
    }

    pub fn list(&self) -> Result<SessionList, Problem> {
        Ok(SessionList {
            sessions: self.index.sessions()?,
            folders: self.folders()?,
        })
    }

    pub fn folders(&self) -> Result<Vec<Folder>, Problem> {
        let mut folders = self.index.folders()?;
        for folder in &mut folders {
            folder.missing = !Path::new(folder.path.as_str()).is_dir();
        }
        Ok(folders)
    }

    /// A client that watches the list, for as long as the result lives.
    pub fn watcher(&self) -> Present {
        self.presence.enter()
    }

    /// See [`Index::wait_for_change`].
    pub fn wait_for_change(&self, seen: u64, time: Duration) -> u64 {
        self.index.wait_for_change(seen, time)
    }

    fn info(&self, id: &str) -> Result<SessionInfo, Problem> {
        self.index
            .session(id)?
            .ok_or_else(|| Problem::new(404, "notFound", "there is no such session"))
    }

    pub fn create(&self, request: &CreateSession) -> Result<SessionInfo, Problem> {
        let _one_at_a_time = self.making.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(made) = self.index.session_by_key(&request.key)? {
            return Ok(made);
        }
        let folder = canonical(request.workspace.folder.as_str())?;
        self.settle_trust(&folder, request.trust)?;
        let session = self.index.add(&request.key, &folder)?;
        self.note_start(&session.id, &folder);
        // The user is about to type, so Pi starts now.
        if let Err(p) = self.load(&session.id, true) {
            self.index.start_deleting(&session.id)?;
            self.remove_files(&session.id)?;
            return Err(p);
        }
        self.info(&session.id)
    }

    /// Makes a session that goes on from the conversation of another.
    pub fn fork(&self, id: &str, request: &ForkSession) -> Result<SessionInfo, Problem> {
        let _one_at_a_time = self.making.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(made) = self.index.session_by_key(&request.key)? {
            return Ok(made);
        }
        // This closes what was open when the last host stopped.
        self.open(id)?;
        let from = self.info(id)?;
        if from.archived {
            let why = "This session is archived. Restore it to fork it.";
            return Err(Problem::new(409, "unavailable", why));
        }
        let folder = from.workspace.folder.to_string();
        if let Some(problem) = folder_problem(&folder) {
            return Err(Problem::new(409, "unavailable", problem));
        }
        let made = self.index.add_fork(&request.key, &folder)?;
        let done = self.fill_fork(&from, &made, request.before.as_ref());
        if let Err(p) = done.and_then(|()| self.load(&made, true)) {
            self.index.start_deleting(&made)?;
            self.remove_files(&made)?;
            return Err(p);
        }
        self.info(&made)
    }

    fn fill_fork(
        &self,
        from: &SessionInfo,
        to: &str,
        before: Option<&Position>,
    ) -> Result<(), Problem> {
        let rests = || -> Result<(), Problem> {
            let now = self.info(&from.id)?;
            let busy = now.needs_input
                || !matches!(now.status, Status::Idle | Status::Stopped | Status::Failed);
            if busy && before.is_none() {
                let why = "Pi is working in this session. Fork it once Pi is done.";
                return Err(Problem::new(409, "busy", why));
            }
            Ok(())
        };
        rests()?;
        let at = fork::fill(&self.dir(&from.id), &self.dir(to), before)?;
        // Else a part of what Pi began meanwhile can be in one of the files.
        rests()?;
        self.note_start(to, &from.workspace.folder);
        Ok(self.index.set_fork(to, from, &at)?)
    }

    /// Notes what the folder is like, before Pi or anybody who knows of the
    /// session changes it. What takes too long to find out stays unknown.
    fn note_start(&self, id: &str, folder: &str) {
        let folder = Path::new(folder);
        let Ok(git) = Git::of(folder, &self.pi.get(false).env) else {
            return;
        };
        let git = git.within(NOTE_WAIT);
        let noted = git.head().and_then(|head| {
            let changes = git.compare(&head);
            let had_changes = changes.map(|c| c.partial || !c.files.is_empty());
            let had_changes =
                had_changes.inspect_err(|e| pi_session_wire::log!("pi-host: session {id}: {e}"));
            let saved = self.index.set_start(id, &head, had_changes.ok());
            saved.map_err(|e| e.to_string())
        });
        if let Err(e) = noted {
            pi_session_wire::log!("pi-host: session {id}: {e}");
        }
    }

    /// Notes the user's answer about a folder's own settings. Without one, it
    /// is an error if the user has to be asked.
    fn settle_trust(&self, folder: &str, answer: Option<bool>) -> Result<(), Problem> {
        if let Some(trusted) = answer {
            return Ok(self.index.set_trust(folder, trusted)?);
        }
        if self.index.trust(folder)?.is_some() {
            return Ok(());
        }
        let path = Path::new(folder);
        let env = &self.pi.get(false).env;
        let gated = trust::gated(path, env);
        if gated.is_empty() || trust::pi_decides(path, env) {
            return Ok(());
        }
        let mut p = Problem::new(
            409,
            "trustNeeded",
            format!("{folder} has its own Pi settings, which may run programs"),
        );
        p.body.resources = gated.iter().map(|f| f.display().to_string()).collect();
        Err(p)
    }

    pub fn change(&self, id: &str, change: &ChangeSession) -> Result<SessionInfo, Problem> {
        let info = self.info(id)?;
        let slot = self.slot(id);
        // Not while it is loaded or deleted.
        let slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        self.info(id)?;
        match change.archived {
            Some(false) if info.archived => {
                let folder = info.workspace.folder.as_str();
                // A missing folder has no settings to ask about.
                self.settle_trust(folder, change.trust)?;
                self.index.set_archived(id, false)?;
            }
            Some(true) => {
                self.index.set_archived(id, true)?;
                if let Some(session) = &*slot {
                    session.stop();
                }
            }
            _ => {}
        }
        if let Some(title) = &change.title {
            self.index.rename(id, title)?;
            if let Some(session) = &*slot {
                // Else Pi is told when it starts.
                session.tell_pi(|| match self.index.take_untold_name(id) {
                    Ok(name) => Some(json!({"type": "set_session_name", "name": name?})),
                    Err(e) => {
                        pi_session_wire::log!("pi-host: {e}");
                        None
                    }
                });
            }
        }
        self.info(id)
    }

    pub fn add_folder(&self, request: &ChangeFolder) -> Result<Folder, Problem> {
        let path = canonical(request.path.as_str())?;
        self.index.add_folder(&path)?;
        self.folder(&path)
    }

    fn folder(&self, path: &str) -> Result<Folder, Problem> {
        let mut folder = self
            .index
            .folder(path)?
            .ok_or_else(|| Problem::new(404, "notFound", format!("{path} is not in the list")))?;
        folder.missing = !Path::new(path).is_dir();
        Ok(folder)
    }

    /// Changes the user's answer about the folder's own settings.
    pub fn change_folder(&self, request: &ChangeFolder) -> Result<Folder, Problem> {
        let path = request.path.as_str();
        self.folder(path)?;
        if let Some(trusted) = request.trust {
            self.index.set_trust(path, trusted)?;
            for s in self.index.sessions()? {
                if s.workspace.folder.as_str() == path {
                    self.if_loaded(&s.id, Session::renew_pi);
                }
            }
        }
        self.folder(path)
    }

    /// Takes a folder off the list. Its sessions are archived, and its files
    /// not touched.
    pub fn remove_folder(&self, request: &ChangeFolder) -> Result<(), Problem> {
        let path = request.path.as_str();
        self.folder(path)?;
        for id in self.index.remove_folder(path)? {
            self.if_loaded(&id, Session::stop);
        }
        Ok(())
    }

    fn if_loaded(&self, id: &str, act: impl FnOnce(&Session)) {
        let slot = self.slot(id);
        if let Some(session) = &*slot.lock().unwrap_or_else(|e| e.into_inner()) {
            act(session);
        }
    }

    /// The session, for a client that wants to talk to it.
    pub fn open(&self, id: &str) -> Result<Arc<Session>, Problem> {
        self.load(id, false)
    }

    fn slot(&self, id: &str) -> Slot {
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        loaded.entry(id.to_owned()).or_default().clone()
    }

    fn load(&self, id: &str, start_now: bool) -> Result<Arc<Session>, Problem> {
        self.info(id)?;
        let slot = self.slot(id);
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        if self.closing.load(Ordering::SeqCst) {
            return Err(Problem::internal("pi-host is stopping"));
        }
        if let Some(session) = &*slot {
            if !session.is_broken() {
                return Ok(session.clone());
            }
            // Its journal could not be written. Perhaps it can be now.
            session.shut_down();
            *slot = None;
        }
        // Again, now that nobody can be deleting it.
        let info = self.info(id)?;
        let dir = self.dir(id);
        std::fs::create_dir_all(&dir)?;
        let mut journal = open_journal(&dir.join("journal.db"))?;
        stop_leftover_pi(&mut journal)?;
        let pi_session = launch::pi_session_id(&mut journal)?;
        let session = Session::start(
            journal,
            Config {
                launch: self.launch(&info, dir.join("pi"), pi_session),
                pi_version: None,
                start_now,
                observer: Some({
                    let (index, id) = (self.index.clone(), id.to_owned());
                    Box::new(move |news| {
                        let saved = match news {
                            News::State(status, asks) => index.set_state(&id, status, asks),
                            News::TurnEnded { failed } => {
                                index.turn_ended(&id, failed);
                                Ok(())
                            }
                            News::Prompt(text) => index.prompted(&id, text),
                            News::Name(name) => index.named_in_pi(&id, name),
                            News::Provider(provider) => index.set_provider(&id, provider),
                        };
                        if let Err(e) = saved {
                            pi_session_wire::log!("pi-host: {e}");
                        }
                    })
                }),
                refuse: Some({
                    let (index, id) = (self.index.clone(), id.to_owned());
                    Box::new(move || match index.session(&id) {
                        Ok(Some(s)) if s.archived => {
                            Some("This session is archived. Restore it to go on.".into())
                        }
                        Ok(Some(s)) => folder_problem(s.workspace.folder.as_str()),
                        Ok(None) => None,
                        Err(e) => Some(e.to_string()),
                    })
                }),
                idle_timeout: self.options.idle_timeout,
                max_restarts: self.options.max_restarts,
                presence: self.presence.clone(),
                unattended_timeout: self.options.unattended_timeout,
            },
        )?;
        *slot = Some(session.clone());
        Ok(session)
    }

    /// Decides how to start a session's Pi, at each start.
    fn launch(
        &self,
        info: &SessionInfo,
        session_dir: PathBuf,
        pi_session: String,
    ) -> crate::session::LaunchPi {
        let folder = info.workspace.folder.to_string();
        let id = info.id.to_string();
        let (index, pi, guard) = (self.index.clone(), self.pi.clone(), self.guard.clone());
        let extra = self.options.pi_args.clone();
        Box::new(move || {
            if let Some(problem) = folder_problem(&folder) {
                return Err(problem);
            }
            let found = pi.get(false);
            let mut args = launch::pi_args(&guard, Some((&session_dir, &pi_session)))?;
            args.extend(fork::pi_args(&session_dir, &pi_session)?);
            // Only an answer that the user gave in the app: these options
            // overrule what they decided in terminal Pi.
            match index.trust(&folder).map_err(|e| e.to_string())? {
                Some(true) => args.push("--approve".into()),
                Some(false) => args.push("--no-approve".into()),
                None => {}
            }
            if let Some(name) = index.take_untold_name(&id).map_err(|e| e.to_string())? {
                args.extend(["--name".into(), name]);
            }
            args.extend(extra.iter().cloned());
            Ok(PiLaunch {
                program: found.pi.clone()?,
                args,
                cwd: Some(folder.clone().into()),
                env: Some(found.env.clone().into_iter().collect()),
                umask: found.umask,
                version: found.version.clone().ok(),
            })
        })
    }

    /// The user's sign-ins changed: Pi reads which models it can use only
    /// when it starts.
    pub fn renew_all(&self) {
        for session in self.all_loaded() {
            session.renew_pi();
        }
    }

    /// `None` if they cannot be read now.
    pub fn folder_paths(&self) -> Option<Vec<PathBuf>> {
        let folders = self.index.folders().ok()?;
        let paths = folders.iter().map(|f| PathBuf::from(f.path.as_str()));
        Some(paths.collect())
    }

    /// The user's answer in the app about what the folder brings along.
    pub fn trust(&self, folder: &Path) -> Option<bool> {
        self.index.trust(folder.to_str()?).ok().flatten()
    }

    pub fn find_files(&self, id: &str, wanted: &FindFiles) -> Result<FoundFiles, Problem> {
        let folder = self.info(id)?.workspace.folder.to_string();
        Ok(self.files.find(Path::new(&folder), &wanted.text))
    }

    /// What is different in the session's folder since it started.
    pub fn changes(&self, id: &str) -> Result<SessionChanges, Problem> {
        let folder = self.info(id)?.workspace.folder.to_string();
        if let Some(problem) = folder_problem(&folder) {
            return Err(Problem::new(409, "unavailable", problem));
        }
        let nothing = |since| SessionChanges {
            since,
            had_changes: None,
            partial: false,
            files: Vec::new(),
        };
        let git = match Git::of(Path::new(&folder), &self.pi.get(false).env) {
            Ok(git) => git,
            Err(NoGit::Unused) => return Ok(nothing(ChangesSince::NoGit)),
            Err(NoGit::Missing) => return Ok(nothing(ChangesSince::GitMissing)),
        };
        let failed = |e| Problem::new(409, "gitFailed", e);
        let (start, had_changes) = self.index.start_of(id)?;
        let (since, commit) = match start {
            Some(start) if git.is_behind_head(&start) => (ChangesSince::Start, start),
            Some(_) => (ChangesSince::StartGone, git.head().map_err(failed)?),
            None => (ChangesSince::StartUnknown, git.head().map_err(failed)?),
        };
        let Compared { files, partial } = git.compare(&commit).map_err(failed)?;
        Ok(SessionChanges {
            had_changes: had_changes.filter(|_| since == ChangesSince::Start),
            since,
            partial,
            files,
        })
    }

    /// Stops the session's Pi. The next command starts it again.
    pub fn stop(&self, id: &str) -> Result<SessionInfo, Problem> {
        self.info(id)?;
        self.if_loaded(id, Session::stop);
        self.info(id)
    }

    /// Stops the session and deletes its files. The folder it worked in is
    /// not touched.
    pub fn delete(&self, id: &str) -> Result<(), Problem> {
        self.info(id)?;
        let slot = self.slot(id);
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        // It may have been deleted while this waited.
        self.info(id)?;
        self.index.start_deleting(id)?;
        match slot.take() {
            Some(session) => session.shut_down(),
            None => self.end_leftover_pi(id)?,
        }
        self.remove_files(id)
    }

    /// Before the files of a session go that this host has not loaded: a Pi
    /// may still run from the last host.
    fn end_leftover_pi(&self, id: &str) -> Result<(), Problem> {
        let path = self.dir(id).join("journal.db");
        if !path.exists() {
            return Ok(());
        }
        match open_journal(&path).and_then(|mut journal| stop_leftover_pi(&mut journal)) {
            Err(e @ JournalError::LeftoverPi(_)) => Err(e.into()),
            // Whatever is wrong with the journal, the user wants it gone.
            Err(e) => {
                pi_session_wire::log!("pi-host: session {id}: {e}");
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    fn remove_files(&self, id: &str) -> Result<(), Problem> {
        match pi_platform::files::remove_dir_all(&self.dir(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        Ok(self.index.remove(id)?)
    }

    fn all_loaded(&self) -> Vec<Arc<Session>> {
        let slots: Vec<Slot> = {
            let loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
            loaded.values().cloned().collect()
        };
        slots
            .iter()
            .filter_map(|s| s.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .collect()
    }

    pub fn has_clients(&self) -> bool {
        self.presence.nobody_since().is_none()
    }

    /// Stops taking work if there is none. False if a session is busy.
    pub fn retire(&self) -> bool {
        let _one_at_a_time = self.retiring.lock().unwrap_or_else(|e| e.into_inner());
        if self.closing.swap(true, Ordering::SeqCst) {
            return true;
        }
        // From here on, no session is loaded.
        let sessions = self.all_loaded();
        if sessions.iter().all(|s| s.retire()) {
            return true;
        }
        for session in &sessions {
            session.carry_on();
        }
        self.closing.store(false, Ordering::SeqCst);
        false
    }

    /// Stops every session, and returns once their Pis have exited.
    pub fn shut_down(&self) {
        self.closing.store(true, Ordering::SeqCst);
        thread::scope(|scope| {
            for session in self.all_loaded() {
                scope.spawn(move || session.shut_down());
            }
        });
    }
}

fn folder_problem(folder: &str) -> Option<String> {
    let there = Path::new(folder).is_dir();
    (!there).then(|| format!("The folder {folder} is not there any more."))
}

/// The one name of a folder, however the client writes it.
fn canonical(folder: &str) -> Result<String, Problem> {
    let invalid = |message: String| Problem::new(400, "invalid", message);
    let asked = Path::new(folder);
    if !asked.is_absolute() {
        return Err(invalid(format!("{folder} is not a full path")));
    }
    let path =
        pi_platform::files::canonical(asked).map_err(|e| invalid(format!("{folder}: {e}")))?;
    if !path.is_dir() {
        return Err(invalid(format!("{} is not a folder", path.display())));
    }
    path.into_os_string()
        .into_string()
        .map_err(|path| invalid(format!("{} is not UTF-8", path.display())))
}

/// Opens a journal that a session of this process may be about to let go.
fn open_journal(path: &Path) -> Result<Journal, JournalError> {
    for _ in 0..40 {
        match Journal::open(path) {
            Err(JournalError::InUse(_)) => thread::sleep(Duration::from_millis(50)),
            other => return other,
        }
    }
    Journal::open(path)
}

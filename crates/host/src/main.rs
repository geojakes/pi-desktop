//! ```text
//! pi-host start --home DIR [--launch-agent LABEL] [-- SERVE_OPTIONS...]
//! pi-host serve --home DIR [options] [-- PI_ARGS...]
//! pi-host session --journal FILE --socket PATH [options] [-- PI_ARGS...]
//! pi-host check [--login-env]
//! ```

#[cfg(unix)]
fn main() {
    unix::main()
}

#[cfg(not(unix))]
fn main() {
    eprintln!("pi-host does not run on this system yet");
    std::process::exit(2);
}

#[cfg(unix)]
mod unix {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use pi_host::journal::Journal;
    use pi_host::launch::{self, PiFinder};
    use pi_host::manager::{self, Manager};
    use pi_host::presence::{Presence, UNATTENDED};
    use pi_host::process::{self, stop_leftover_pi};
    use pi_host::session::{Config, PiLaunch, Session};
    use pi_host::{api, removed, serve, start};
    use signal_hook::consts::{SIGINT, SIGTERM};
    use signal_hook::iterator::Signals;

    const USAGE: &str = "\
usage: pi-host start --home DIR [--launch-agent LABEL] [--any-build] [-- SERVE_OPTIONS...]
       pi-host serve --home DIR [options] [-- PI_ARGS...]
       pi-host session --journal FILE --socket PATH [options] [-- PI_ARGS...]
       pi-host check [--login-env]

start: makes sure that `pi-host serve` runs in the background, and prints, as
JSON, where it listens.
  --home DIR            where the sessions are kept
  --launch-agent LABEL  on macOS, run it as this launch agent
  --any-build           do not replace a running pi-host of another build

serve: runs all of a user's sessions and serves the session API on a Unix
socket (default: host.sock in the home folder).

session: runs one Pi session and serves it on a Unix socket.
  --journal FILE        the session's journal; made if there is none
  --cwd DIR             the folder Pi works in
  --session-dir DIR     where Pi keeps this session's file; Pi then carries on
                        the same conversation after a restart

options of serve and session:
  --socket PATH         where clients connect
  --pi-bin PI           the pi executable (default: PI_BIN, PATH, ~/.pi/agent/bin/pi)
  --login-env           start Pi with the environment of your login shell
  --idle-timeout-ms N   stop Pi after N ms idle; the next command starts it
                        (default for serve: 15 minutes)
  --unattended-timeout-ms N
                        decline a question of an extension after N ms without
                        any client connected (default: 30 minutes)
  --max-restarts N      give up after N crashes in a minute (default 5)

options of serve:
  --look-for-app-ms N   look every N ms whether the app has been deleted, and
                        end if so (default: a minute)
  --security-tool PATH  what keeps API keys, called as macOS's `security` is
                        (default: that one on macOS, and Pi's auth.json elsewhere)

check: prints, as JSON, which Pi would run and whether it is supported.";

    const IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
    /// How long a new host waits for an old one to let go of the sessions.
    const TAKEOVER_WAIT: Duration = Duration::from_secs(20);

    #[derive(Default)]
    struct Options {
        home: Option<PathBuf>,
        launch_agent: Option<String>,
        any_build: bool,
        journal: Option<PathBuf>,
        socket: Option<PathBuf>,
        pi_bin: Option<PathBuf>,
        cwd: Option<PathBuf>,
        session_dir: Option<PathBuf>,
        login_env: bool,
        idle_timeout: Option<Duration>,
        max_restarts: Option<u32>,
        unattended_timeout: Option<Duration>,
        security_tool: Option<PathBuf>,
        look_for_app: Option<Duration>,
        /// What follows `--`.
        rest: Vec<String>,
    }

    pub fn main() {
        // The app may have given it a pipe by mistake, and the host that
        // `start` leaves in the background must not hold that open.
        process::keep_files();
        pi_session_wire::panics::log("pi-host", |_| {});
        let mut args = std::env::args().skip(1);
        match args.next().as_deref() {
            Some("session") => {
                if let Err(e) = session(parse(args)) {
                    broke(&e.to_string());
                }
            }
            Some("serve") => {
                if let Err(e) = serve(parse(args)) {
                    broke(&e.to_string());
                }
            }
            Some("start") => {
                let o = parse(args);
                let options = start::Options {
                    home: o.home.unwrap_or_else(|| usage("--home is required")),
                    launch_agent: o.launch_agent,
                    any_build: o.any_build,
                    serve_args: o.rest,
                };
                match start::start(&options) {
                    Ok(result) => println!("{result}"),
                    Err(e) => fail(&e),
                }
            }
            Some("check") => {
                let o = parse(args);
                let result = PiFinder::new(o.pi_bin, o.login_env).get(false).check();
                println!("{}", serde_json::to_string(&result).expect("serializes"));
                if !result.ok {
                    std::process::exit(1);
                }
            }
            // Used by `launch::shell_env`.
            Some("print-env") => {
                let file = args
                    .next()
                    .unwrap_or_else(|| usage("print-env needs a file"));
                if let Err(e) = launch::print_env(Path::new(&file)) {
                    fail(&e.to_string());
                }
            }
            Some("--version") => println!("{}", pi_host::session::HOST_NAME),
            Some("-h" | "--help") => println!("{USAGE}"),
            _ => usage("expected a command"),
        }
    }

    fn parse(mut args: impl Iterator<Item = String>) -> Options {
        let mut o = Options::default();
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .unwrap_or_else(|| usage(&format!("{arg} needs a value")))
            };
            let number = |v: String| -> u64 {
                v.parse()
                    .unwrap_or_else(|_| usage(&format!("{v} is not a number")))
            };
            match arg.as_str() {
                "--home" => o.home = Some(value().into()),
                "--launch-agent" => o.launch_agent = Some(value()),
                "--any-build" => o.any_build = true,
                "--journal" => o.journal = Some(value().into()),
                "--socket" => o.socket = Some(value().into()),
                "--pi-bin" => o.pi_bin = Some(value().into()),
                "--cwd" => o.cwd = Some(value().into()),
                "--session-dir" => o.session_dir = Some(value().into()),
                "--login-env" => o.login_env = true,
                "--idle-timeout-ms" => {
                    o.idle_timeout = Some(Duration::from_millis(number(value())))
                }
                "--unattended-timeout-ms" => {
                    o.unattended_timeout = Some(Duration::from_millis(number(value())))
                }
                "--look-for-app-ms" => {
                    o.look_for_app = Some(Duration::from_millis(number(value())))
                }
                "--max-restarts" => {
                    o.max_restarts = Some(number(value()).try_into().unwrap_or(u32::MAX))
                }
                "--security-tool" => o.security_tool = Some(value().into()),
                "--" => o.rest.extend(args.by_ref()),
                _ => usage(&format!("unknown option {arg}")),
            }
        }
        o
    }

    fn serve(o: Options) -> Result<(), Box<dyn std::error::Error>> {
        let build = start::own_build()?;
        let home = o.home.unwrap_or_else(|| usage("--home is required"));
        std::fs::create_dir_all(&home)?;
        let home = home.canonicalize()?;
        let socket = o.socket.unwrap_or_else(|| start::socket_path(&home));
        // Everything below is this user's alone, also files that SQLite
        // makes. The files that Pi makes in a project are not.
        process::make_private_files();
        allow_many_files();
        let mut signals = Signals::new([SIGTERM, SIGINT])?;

        // One host per folder. A retiring one takes a moment to go.
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(home.join("host.lock"))?;
        let deadline = std::time::Instant::now() + TAKEOVER_WAIT;
        while let Err(e) = lock.try_lock() {
            if std::time::Instant::now() > deadline {
                return Err(format!("another pi-host serves {}: {e}", home.display()).into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // For people who look for the process.
        lock.set_len(0)?;
        writeln!(&lock, "{}", std::process::id())?;
        let listener = serve::bind(&socket).map_err(|e| format!("{}: {e}", socket.display()))?;
        let manager = Manager::new(manager::Options {
            home: home.clone(),
            pi_bin: o.pi_bin,
            login_env: o.login_env,
            idle_timeout: Some(o.idle_timeout.unwrap_or(IDLE_TIMEOUT)),
            max_restarts: o.max_restarts.unwrap_or(5),
            unattended_timeout: o.unattended_timeout.unwrap_or(UNATTENDED),
            pi_args: o.rest,
            security_tool: o.security_tool.or_else(keychain_tool),
        })?;
        manager.recover()?;

        let (stop, stopped) = std::sync::mpsc::channel();
        let retire = {
            let stop = stop.clone();
            Box::new(move || {
                let _ = stop.send(());
            })
        };
        let api = Arc::new(api::Api {
            manager: manager.clone(),
            build,
            retire,
        });
        std::thread::spawn(move || api::serve(api, listener));
        {
            let (stop, manager) = (stop.clone(), manager.clone());
            let look = o.look_for_app.unwrap_or(removed::LOOK);
            std::thread::spawn(move || {
                removed::wait(&manager, &home, look);
                let _ = stop.send(());
            });
        }
        std::thread::spawn(move || {
            signals.forever().next();
            let _ = stop.send(());
        });
        // Reading the user's shell can take seconds: have it done early.
        {
            let manager = manager.clone();
            std::thread::spawn(move || manager.pi.get(false));
        }
        let _ = stopped.recv();
        // Nobody can connect any more while the sessions stop.
        let _ = std::fs::remove_file(&socket);
        process::stop_helpers();
        manager.shut_down();
        // Successful, so launchd does not start it again.
        std::process::exit(0);
    }

    /// macOS keeps API keys in the Keychain. Elsewhere Pi keeps them in its
    /// `auth.json`, as it does by itself.
    fn keychain_tool() -> Option<PathBuf> {
        cfg!(target_os = "macos").then(|| "/usr/bin/security".into())
    }

    /// Each session holds a few files, and macOS allows 256 by default.
    fn allow_many_files() {
        use nix::sys::resource::{Resource, getrlimit, setrlimit};
        if let Ok((soft, hard)) = getrlimit(Resource::RLIMIT_NOFILE)
            && soft < 10240
        {
            let _ = setrlimit(Resource::RLIMIT_NOFILE, hard.min(10240), hard);
        }
    }

    fn session(o: Options) -> Result<(), Box<dyn std::error::Error>> {
        let journal_path = o.journal.unwrap_or_else(|| usage("--journal is required"));
        let socket = o.socket.unwrap_or_else(|| usage("--socket is required"));
        let journal_path = std::path::absolute(journal_path)?;
        let home = journal_path.parent().ok_or("--journal has no folder")?;

        // Set once the session runs. A signal before that ends the process
        // at once: there is nothing to stop but a helper.
        let running: Arc<Mutex<Option<Arc<Session>>>> = Arc::default();
        let mut signals = Signals::new([SIGTERM, SIGINT])?;
        {
            let (running, socket) = (running.clone(), socket.clone());
            std::thread::spawn(move || {
                signals.forever().next();
                match &*running.lock().unwrap_or_else(|e| e.into_inner()) {
                    Some(session) => {
                        session.shut_down();
                        let _ = std::fs::remove_file(&socket);
                    }
                    None => process::stop_helpers(),
                }
                std::process::exit(0);
            });
        }
        let mut journal = Journal::open(&journal_path)?;
        stop_leftover_pi(&mut journal)?;
        let listener = serve::bind(&socket).map_err(|e| format!("{}: {e}", socket.display()))?;

        let found = PiFinder::new(o.pi_bin, o.login_env).get(false);
        if let Some(problem) = found.problem() {
            pi_session_wire::log!("pi-host: {problem}");
        }
        let program = found.pi.clone()?;
        let pi_session = launch::pi_session_id(&mut journal)?;
        let place = o.session_dir.as_deref().map(|dir| (dir, &*pi_session));
        let mut args = launch::pi_args(&launch::write_guard(home)?, place)?;
        args.extend(o.rest);
        let launch = PiLaunch {
            program,
            args,
            cwd: o.cwd,
            env: Some(found.env.clone().into_iter().collect()),
            umask: found.umask,
            version: found.version.clone().ok(),
        };

        let mut slot = running.lock().unwrap_or_else(|e| e.into_inner());
        let session = Session::start(
            journal,
            Config {
                pi_version: launch.version.clone(),
                launch: Box::new(move || Ok(launch.clone())),
                start_now: true,
                observer: None,
                refuse: None,
                idle_timeout: o.idle_timeout,
                max_restarts: o.max_restarts.unwrap_or(5),
                presence: Presence::new(),
                unattended_timeout: o.unattended_timeout.unwrap_or(UNATTENDED),
            },
        )?;
        *slot = Some(session.clone());
        drop(slot);
        {
            let session = session.clone();
            std::thread::spawn(move || serve::serve(&session, listener));
        }
        // Runs until a signal ends the process, or the journal fails.
        session.wait_until_broken();
        session.shut_down();
        std::process::exit(1);
    }

    /// For the log. What `fail` says is shown to the user.
    fn broke(problem: &str) -> ! {
        pi_session_wire::log!("pi-host: {problem}");
        std::process::exit(1);
    }

    fn fail(problem: &str) -> ! {
        eprintln!("pi-host: {problem}");
        std::process::exit(1);
    }

    fn usage(problem: &str) -> ! {
        eprintln!("pi-host: {problem}\n{USAGE}");
        std::process::exit(2);
    }
}

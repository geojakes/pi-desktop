//! ```text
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
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use pi_host::journal::Journal;
    use pi_host::launch::{self, Env};
    use pi_host::process::{self, stop_leftover_pi};
    use pi_host::serve;
    use pi_host::session::{Config, PiLaunch, Session};
    use signal_hook::consts::{SIGINT, SIGTERM};
    use signal_hook::iterator::Signals;

    const USAGE: &str = "\
usage: pi-host session --journal FILE --socket PATH [options] [-- PI_ARGS...]
       pi-host check [--login-env]

session: runs one Pi session and serves it on a Unix socket.
  --journal FILE        the session's journal; made if there is none
  --socket PATH         where clients connect
  --pi-bin PI           the pi executable (default: PI_BIN, PATH, ~/.pi/agent/bin/pi)
  --cwd DIR             the folder Pi works in
  --session-dir DIR     where Pi keeps this session's file; Pi then carries on
                        the same conversation after a restart
  --login-env           start Pi with the environment of your login shell
  --idle-timeout-ms N   stop Pi after N ms idle; the next command starts it
  --max-restarts N      give up after N crashes in a minute (default 5)

check: prints, as JSON, which Pi would run and whether it is supported.";

    #[derive(Default)]
    struct Options {
        journal: Option<PathBuf>,
        socket: Option<PathBuf>,
        pi_bin: Option<PathBuf>,
        cwd: Option<PathBuf>,
        session_dir: Option<PathBuf>,
        login_env: bool,
        idle_timeout: Option<Duration>,
        max_restarts: Option<u32>,
        pi_args: Vec<String>,
    }

    pub fn main() {
        let mut args = std::env::args().skip(1);
        match args.next().as_deref() {
            Some("session") => {
                if let Err(e) = session(parse(args)) {
                    fail(&e.to_string());
                }
            }
            Some("check") => {
                let result = launch::check(&environment(parse(args).login_env));
                println!("{result}");
                if result["ok"] != true {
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
                "--journal" => o.journal = Some(value().into()),
                "--socket" => o.socket = Some(value().into()),
                "--pi-bin" => o.pi_bin = Some(value().into()),
                "--cwd" => o.cwd = Some(value().into()),
                "--session-dir" => o.session_dir = Some(value().into()),
                "--login-env" => o.login_env = true,
                "--idle-timeout-ms" => {
                    o.idle_timeout = Some(Duration::from_millis(number(value())))
                }
                "--max-restarts" => {
                    o.max_restarts = Some(number(value()).try_into().unwrap_or(u32::MAX))
                }
                "--" => o.pi_args.extend(args.by_ref()),
                _ => usage(&format!("unknown option {arg}")),
            }
        }
        o
    }

    fn environment(login: bool) -> Env {
        if login {
            let me = std::env::current_exe().map_err(|e| e.to_string());
            match me.and_then(|me| launch::shell_env(&me)) {
                Ok(env) => return env,
                Err(e) => eprintln!("pi-host: could not read your shell's environment: {e}"),
            }
        }
        launch::own_env()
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
                    None => process::stop_helper(),
                }
                std::process::exit(0);
            });
        }
        let mut journal = Journal::open(&journal_path)?;
        stop_leftover_pi(&mut journal)?;
        let listener = serve::bind(&socket).map_err(|e| format!("{}: {e}", socket.display()))?;

        let env = environment(o.login_env);
        let program = match o.pi_bin {
            Some(p) => p,
            None => pi_rpc::find_pi_in(|name| env.get(name).map(Into::into))?,
        };
        let version = match launch::pi_version(&program, &env) {
            Ok(v) => {
                if !launch::is_supported(&v) {
                    eprintln!("pi-host: Pi {v} is not a version this release was built for");
                }
                Some(v)
            }
            Err(e) => {
                eprintln!("pi-host: {e}");
                None
            }
        };
        let mut args = vec!["-e".to_owned(), path_arg(&launch::write_guard(home)?)?];
        if let Some(dir) = &o.session_dir {
            // The same id on every start makes Pi carry on the conversation.
            let id = match journal.meta("pi_session")? {
                Some(id) => id,
                None => {
                    let id = journal.id().replacen("j-", "desktop-", 1);
                    journal.set_meta("pi_session", &id)?;
                    id
                }
            };
            args.extend([
                "--session-dir".into(),
                path_arg(dir)?,
                "--session-id".into(),
                id,
            ]);
        }
        args.extend(o.pi_args);

        let mut slot = running.lock().unwrap_or_else(|e| e.into_inner());
        let session = Session::start(
            journal,
            Config {
                launch: PiLaunch {
                    program,
                    args,
                    cwd: o.cwd,
                    env: Some(env.into_iter().collect()),
                    version,
                },
                idle_timeout: o.idle_timeout,
                max_restarts: o.max_restarts.unwrap_or(5),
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

    fn path_arg(p: &Path) -> Result<String, String> {
        p.to_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("{} is not UTF-8", p.display()))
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

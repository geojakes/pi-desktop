//! Processes on Windows. A job object takes the place of a process group: all
//! that a program starts is in it too.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_MORE_DATA, FILETIME, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_ACCESS_RIGHTS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_EXECUTABLE, AssocQueryStringW};

// Not documented, but there since Windows XP. Debuggers and Process Explorer
// use them, and Windows has no other way to do this to a whole process.
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pid(i32);

impl Pid {
    pub fn from_raw(pid: i32) -> Self {
        Self(pid)
    }
    pub fn as_raw(self) -> i32 {
        self.0
    }
}

impl fmt::Display for Pid {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Windows has no umask.
#[derive(Debug, Clone, Copy)]
pub enum Mode {}

fn done(result: i32) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// `None` if it is gone, or somebody else's.
fn open(pid: Pid, rights: PROCESS_ACCESS_RIGHTS) -> Option<OwnedHandle> {
    // SAFETY: what it returns belongs to nobody else.
    unsafe {
        let process = OpenProcess(rights, 0, pid.0 as u32);
        (!process.is_null()).then(|| OwnedHandle::from_raw_handle(process))
    }
}

/// When a process began, if it still runs.
fn started(pid: Pid) -> Option<u64> {
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)?;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut began, mut a, mut b, mut c) = (zero, zero, zero, zero);
    // SAFETY: the process is open, and there is room for the answers.
    unsafe {
        // It can be opened for as long as anybody has it open.
        if WaitForSingleObject(process.as_raw_handle(), 0) != WAIT_TIMEOUT {
            return None;
        }
        done(GetProcessTimes(
            process.as_raw_handle(),
            &mut began,
            &mut a,
            &mut b,
            &mut c,
        ))
        .ok()?;
    }
    Some(u64::from(began.dwHighDateTime) << 32 | u64::from(began.dwLowDateTime))
}

/// Identifies a running process across pi-host restarts: its id and start
/// time, since ids are reused. Only the id if it is gone.
pub fn mark(pid: Pid) -> String {
    match started(pid) {
        Some(started) => format!("{pid} {started}"),
        None => format!("{pid} "),
    }
}

/// The jobs of the leaders that this process started.
static JOBS: Mutex<Option<HashMap<i32, OwnedHandle>>> = Mutex::new(None);

fn jobs() -> MutexGuard<'static, Option<HashMap<i32, OwnedHandle>>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Kills a leader and everything that it has started, but not the user's
/// browser: a page that a program opens is in its job if no browser ran yet.
/// One that a tool drives by itself can't be told from it, and goes on too.
pub fn kill_tree(leader: Pid) {
    let jobs = jobs();
    let Some(job) = jobs.as_ref().and_then(|jobs| jobs.get(&leader.0)) else {
        // From an earlier pi-host, whose end was the end of all the others.
        kill(leader);
        return;
    };
    let browser = browser();
    let mut known = HashSet::new();
    let mut spared = false;
    // Until none has started another one in the meantime.
    while let Ok(members) = members(job) {
        let new: Vec<_> = members.into_iter().filter(|p| known.insert(p.0)).collect();
        if new.is_empty() {
            break;
        }
        for pid in new {
            if is_program(pid, browser.as_deref()) {
                spared = true;
            } else {
                kill(pid);
            }
        }
    }
    if !spared {
        // SAFETY: the job is open.
        unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
    }
}

fn kill(pid: Pid) {
    if let Some(process) = open(pid, PROCESS_TERMINATE) {
        // SAFETY: the process is open.
        unsafe { TerminateProcess(process.as_raw_handle(), 1) };
    }
}

/// The program that opens web pages for the user.
fn browser() -> Option<OsString> {
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (kind, how) = (wide("https"), wide("open"));
    let mut path = [0_u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the texts end with a zero, and the path is as long as it says.
    let result = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            kind.as_ptr(),
            how.as_ptr(),
            path.as_mut_ptr(),
            &mut length,
        )
    };
    // The length counts the zero at the end.
    let path = path.get(..(length as usize).checked_sub(1)?)?;
    (result == 0).then(|| OsString::from_wide(path))
}

/// Whether a process runs this program.
fn is_program(pid: Pid, program: Option<&OsStr>) -> bool {
    let Some((program, process)) = program.zip(open(pid, PROCESS_QUERY_LIMITED_INFORMATION)) else {
        return false;
    };
    let mut path = [0_u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the process is open, and the path is as long as it says.
    let named = unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
    };
    let path = OsString::from_wide(&path[..length as usize]);
    named != 0 && path.eq_ignore_ascii_case(program)
}

/// What a leader leaves that has exited by itself goes on, as from a
/// terminal: it can be a server that the user wanted.
pub fn end_group(leader: Pid) {
    forget(leader);
}

/// Called once a leader has been waited for. What is left of its job goes on.
pub fn forget(leader: Pid) {
    let job = jobs().as_mut().and_then(|jobs| jobs.remove(&leader.0));
    if let Some(job) = job
        && ends_with_us(&job, false).is_err()
    {
        // To close it would kill them now.
        std::mem::forget(job);
    }
}

/// Whether Windows kills all that is in the job once this process ends,
/// however it ends: only this one has the job open. Otherwise a tool could go
/// on beside the next Pi. Who started what does not tell which those are: the
/// programs of Git Bash leave their parents.
fn ends_with_us(job: &OwnedHandle, ends: bool) -> io::Result<()> {
    // SAFETY: all zeros are no limits.
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    if ends {
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    }
    // SAFETY: the job is open, and the limits are as long as it says.
    done(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    })
}

/// The processes of a job.
fn members(job: &OwnedHandle) -> io::Result<Vec<Pid>> {
    // Two numbers of 32 bits, and then the ids: as many as there is room for.
    let mut list = vec![0_usize; 64];
    loop {
        // SAFETY: the list is as long as it says.
        let result = done(unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicProcessIdList,
                list.as_mut_ptr().cast(),
                size_of_val(&*list) as u32,
                null_mut(),
            )
        });
        match result {
            Err(e) if e.raw_os_error() == Some(ERROR_MORE_DATA as i32) => {
                list = vec![0; list.len() * 4];
            }
            Err(e) => return Err(e),
            Ok(()) => break,
        }
    }
    // SAFETY: the list begins with the two numbers.
    let count = unsafe { *list.as_ptr().cast::<u32>().add(1) } as usize;
    let ids = &list[size_of::<[u32; 2]>() / size_of::<usize>()..];
    Ok(ids.iter().take(count).map(|id| Pid(*id as i32)).collect())
}

/// A leader and all that it has started, held still.
pub struct Held {
    processes: Vec<OwnedHandle>,
    is_still: bool,
}

impl Held {
    pub fn hold(leader: Pid) -> Self {
        let mut held = Self {
            processes: Vec::new(),
            is_still: false,
        };
        let jobs = jobs();
        let Some(job) = jobs.as_ref().and_then(|jobs| jobs.get(&leader.0)) else {
            return held;
        };
        let browser = browser();
        let mut known = HashSet::new();
        // Until none has started another one in the meantime.
        loop {
            let Ok(members) = members(job) else {
                return held;
            };
            let new: Vec<_> = members.into_iter().filter(|p| known.insert(p.0)).collect();
            if new.is_empty() {
                held.is_still = true;
                return held;
            }
            for pid in new {
                if is_program(pid, browser.as_deref()) {
                    continue;
                }
                // SAFETY: the process is open.
                let suspend = |p: &OwnedHandle| unsafe { NtSuspendProcess(p.as_raw_handle()) } >= 0;
                match open(pid, PROCESS_SUSPEND_RESUME).filter(suspend) {
                    Some(process) => held.processes.push(process),
                    None if started(pid).is_none() => {}
                    // It goes on.
                    None => return held,
                }
            }
        }
    }

    pub fn is_still(&self) -> bool {
        self.is_still
    }

    pub fn let_go(self) {
        for process in &self.processes {
            // SAFETY: the process is open.
            unsafe { NtResumeProcess(process.as_raw_handle()) };
        }
    }
}

/// Starts a program in a job of its own, for [`kill_tree`], and without a
/// console window.
pub fn spawn_leader(cmd: &mut Command) -> io::Result<Child> {
    // SAFETY: a job without a name or rights of its own.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    done(i32::from(!job.is_null()))?;
    // SAFETY: it was just made, and nobody else closes it.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    ends_with_us(&job, true)?;
    // It starts nothing before it is in the job. If this process is killed
    // right now, the other one stays as it is, asleep, and nobody can move or
    // delete the folder that it is in. std can't yet start a program in a job
    // (rust-lang/rust#114854).
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    let mut child = cmd.spawn()?;
    // SAFETY: both are open.
    let result = unsafe {
        done(AssignProcessToJobObject(
            job.as_raw_handle(),
            child.as_raw_handle(),
        ))
        .and_then(|()| match NtResumeProcess(child.as_raw_handle()) {
            0.. => Ok(()),
            status => Err(io::Error::other(format!("NtResumeProcess: {status:#x}"))),
        })
    };
    if let Err(e) = result {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let mut jobs = jobs();
    jobs.get_or_insert_default().insert(child.id() as i32, job);
    Ok(child)
}

/// The same: it has no terminal of ours anyway.
pub fn spawn_apart(cmd: &mut Command) -> io::Result<Child> {
    spawn_leader(cmd)
}

/// Starts a program that outlives this one and what started it. If they are in
/// a job that ends with them, it leaves that, where the job allows it.
pub fn spawn_for_long(cmd: &mut Command) -> io::Result<()> {
    let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    match cmd
        .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
    {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            cmd.creation_flags(flags).spawn().map(|_| ())
        }
        started => started.map(|_| ()),
    }
}

/// Files have the rights of their folder, see `make_private_dir`.
pub fn make_private_files() {}

/// From now on, what this process starts does not inherit its input and
/// output, unless it is given them. A program gets everything that can be
/// inherited, and what a process was started with can be. Then who reads the
/// output of `pi-host start` would wait for the host that it leaves.
pub fn keep_files() {
    for file in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: this only marks a file. If there is none, it fails.
        unsafe { SetHandleInformation(GetStdHandle(file), HANDLE_FLAG_INHERIT, 0) };
    }
}

/// There is nothing to prepare: see [`spawn_leader`].
pub fn prepare(_cmd: &mut Command, _mode: Option<Mode>) {}

/// Whoever waits to be called when somebody asks this process to end.
static STOP: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);

/// Calls `then` when somebody asks this process to end: with Ctrl+C, by
/// closing its console, or by shutting Windows down. Only once.
pub fn when_asked_to_stop(then: impl FnOnce() + Send + 'static) -> io::Result<()> {
    unsafe extern "system" fn asked(what: u32) -> i32 {
        if let Some(stop) = &*STOP.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = stop.send(());
        }
        if !matches!(what, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
            // Windows ends the process when this returns, or after 5 seconds.
            thread::sleep(Duration::from_secs(10));
        }
        1
    }
    let (send, asked_to) = mpsc::channel();
    *STOP.lock().unwrap_or_else(|e| e.into_inner()) = Some(send);
    // SAFETY: the function is there for as long as the process.
    done(unsafe { SetConsoleCtrlHandler(Some(asked), 1) })?;
    thread::spawn(move || {
        if asked_to.recv().is_ok() {
            then();
        }
    });
    Ok(())
}

/// Windows has no such limit.
pub fn allow_many_files() {}

/// The variables that a program gets which the user starts now. Those of
/// this process are from when it was started, before a program was installed
/// that is on the `PATH` since.
pub fn users_env() -> io::Result<Vec<(OsString, OsString)>> {
    let mut all = Vec::new();
    // SAFETY: the block is a list of texts that each end with a zero, and
    // ends with an empty one. It is read before it is freed.
    unsafe {
        let mut token = null_mut();
        done(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        let mut block = null_mut();
        done(CreateEnvironmentBlock(&mut block, token.as_raw_handle(), 0))?;
        let mut at = block.cast::<u16>().cast_const();
        loop {
            let length = (0..).take_while(|i| *at.add(*i) != 0).count();
            if length == 0 {
                break;
            }
            let entry = std::slice::from_raw_parts(at, length);
            // Not first: some have names like "=C:".
            let equals = entry.iter().skip(1).position(|c| *c == u16::from(b'='));
            if let Some(i) = equals.map(|i| i + 1) {
                let (name, value) = (&entry[..i], &entry[i + 1..]);
                all.push((OsString::from_wide(name), OsString::from_wide(value)));
            }
            at = at.add(length + 1);
        }
        DestroyEnvironmentBlock(block);
    }
    Ok(all)
}

/// The input of a program that may stop reading it. A thread writes, because
/// a write to a pipe has no time limit on Windows.
pub struct Input {
    to_write: mpsc::Sender<Vec<u8>>,
    /// How much of it got through.
    written: mpsc::Receiver<usize>,
    is_stuck: bool,
}

/// What became of a write to an [`Input`].
pub struct Written {
    /// How many bytes got through, or may have.
    pub bytes: usize,
    /// The program does not read.
    pub is_stuck: bool,
}

impl Input {
    pub fn new(mut stdin: ChildStdin) -> io::Result<Self> {
        let (to_write, texts) = mpsc::channel::<Vec<u8>>();
        let (done, written) = mpsc::channel();
        // Ends, and closes the input, when the `Input` is dropped.
        let write = move || {
            for text in texts {
                let mut rest = &text[..];
                while let Ok(n @ 1..) = stdin.write(rest) {
                    rest = &rest[n..];
                }
                if done.send(text.len() - rest.len()).is_err() {
                    break;
                }
            }
        };
        thread::Builder::new()
            .name("pi-stdin".into())
            .spawn(write)?;
        Ok(Self {
            to_write,
            written,
            is_stuck: false,
        })
    }

    /// Writes all of it, or what the program takes within this time.
    pub fn write(&mut self, bytes: &[u8], patience: Duration) -> Written {
        let mut result = Written {
            bytes: 0,
            is_stuck: false,
        };
        if self.is_stuck || self.to_write.send(bytes.to_vec()).is_err() {
            return result;
        }
        match self.written.recv_timeout(patience) {
            Ok(n) => result.bytes = n,
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Some of it is in the pipe, but how much is not known.
                self.is_stuck = true;
                result.is_stuck = true;
                result.bytes = 1;
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{kill_unless, mark, pid_of, run};
    use std::time::Instant;

    fn node(code: &str) -> Command {
        let mut cmd = Command::new("node");
        cmd.args(["-e", code]);
        cmd
    }

    const WAIT: &str = "setInterval(() => {}, 1e6)";

    #[test]
    fn the_users_variables_are_not_those_of_this_process() {
        // SAFETY: always safe on Windows.
        unsafe { std::env::set_var("PI_ONLY_HERE", "1") };
        let env = users_env().unwrap();
        let has = |name: &str| {
            env.iter()
                .any(|(n, v)| n.eq_ignore_ascii_case(name) && !v.is_empty())
        };
        assert!(has("PATH") && has("USERPROFILE") && has("SystemRoot"));
        assert!(!has("PI_ONLY_HERE"));
    }

    #[test]
    fn all_that_a_leader_has_started_is_held_and_killed() {
        let file = std::env::temp_dir().join(format!("pi-tree-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let code = format!(
            "const c = require('child_process').spawn(process.execPath, ['-e', '{WAIT}'], \
             {{ detached: true, stdio: 'ignore' }}); \
             require('fs').writeFileSync({:?}, String(c.pid)); {WAIT}",
            file.to_str().unwrap()
        );
        let mut child = spawn_leader(&mut node(&code)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let grandchild = loop {
            assert!(Instant::now() < deadline);
            match std::fs::read_to_string(&file).map(|t| t.parse()) {
                Ok(Ok(pid)) => break Pid(pid),
                _ => thread::sleep(Duration::from_millis(20)),
            }
        };
        std::fs::remove_file(file).unwrap();
        let leader = pid_of(&child);
        // Windows adds a program for the console that nobody sees.
        let both = |found: &[Pid]| found.contains(&leader) && found.contains(&grandchild);
        let of_job = members(&jobs().as_ref().unwrap()[&leader.0]).unwrap();
        assert!(both(&of_job), "{of_job:?}");

        assert!(!kill_unless(leader, &|| true));
        assert!(started(leader).is_some() && started(grandchild).is_some());
        assert!(kill_unless(leader, &|| false));
        child.wait().unwrap();
        forget(leader);
        while started(grandchild).is_some() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(mark(leader), format!("{leader} "));
    }

    #[test]
    fn a_helper_has_a_time_limit() {
        let begun = Instant::now();
        let said = run(&mut node("console.log('hi')"), Duration::from_secs(20));
        assert_eq!(said.ok().unwrap().stdout, "hi");
        assert!(run(&mut node(WAIT), Duration::from_millis(500)).is_err());
        assert!(begun.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_program_that_does_not_read_holds_nobody_up() {
        let mut cmd = node(WAIT);
        let mut child = spawn_leader(cmd.stdin(std::process::Stdio::piped())).unwrap();
        let mut input = Input::new(child.stdin.take().unwrap()).unwrap();
        let written = input.write(&vec![b'x'; 1 << 20], Duration::from_millis(500));
        assert!(written.is_stuck && written.bytes > 0);
        let leader = pid_of(&child);
        kill_tree(leader);
        child.wait().unwrap();
        forget(leader);
    }
}

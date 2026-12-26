// How often does a program get a file that is not its own?
use std::os::unix::process::CommandExt;
use std::process::Command;
unsafe extern "C" { fn fcntl(fd: i32, cmd: i32, ...) -> i32; }
fn main() {
    if std::env::args().nth(1).as_deref() == Some("look") {
        let n = (3..256).filter(|f| unsafe { fcntl(*f, 1) } == 0).count();
        std::process::exit(n.min(100) as i32);
    }
    // What this program was itself given does not count.
    for f in 3..256 { unsafe { fcntl(f, 2, 1) }; }
    let me = std::env::current_exe().unwrap();
    for kind in ["posix_spawn", "fork", "marked in the child"] {
        for threads in [1, 4, 16] {
            let t0 = std::time::Instant::now();
            let runs: Vec<_> = (0..threads).map(|_| { let me = me.clone(); std::thread::spawn(move || {
                (0..20000 / threads).filter(|_| {
                    let mut c = Command::new(&me);
                    c.arg("look");
                    if kind != "posix_spawn" {
                        let mark = kind != "fork";
                        unsafe { c.pre_exec(move || {
                            if mark { for f in 3..256 { fcntl(f, 2, 1); } }
                            Ok(())
                        }); }
                    }
                    c.output().unwrap().status.code() != Some(0)
                }).count()
            })}).collect();
            let bad: usize = runs.into_iter().map(|r| r.join().unwrap()).sum();
            println!("{kind}, {threads} threads: {bad} of 20000 got a file that is not theirs ({:?})", t0.elapsed());
        }
    }
}

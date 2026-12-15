//! The TUI under a pty whose other side closes, as when its terminal tab
//! or window is closed: k9s-rs notices, quits through its teardown, and
//! doesn't spin meanwhile. SIGTERM and SIGHUP quit too, with the terminal
//! gone or not. A kubeconfig pointing at a closed port, temp dirs only:
//! never the user's kubeconfig or state.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long it may take to quit.
const QUIT_BOUND: Duration = Duration::from_secs(3);
/// The CPU time it may use from start to exit: the bug spun at 100%.
const CPU_BOUND: Duration = Duration::from_secs(1);

const ALT_SCREEN: &[u8] = b"\x1b[?1049h";

/// Held from `openpty` until the child is spawned: until the fds are
/// close-on-exec, another test's child would inherit this pty's master,
/// and closing ours wouldn't hang the terminal up.
static SPAWNING: Mutex<()> = Mutex::new(());

struct Tui {
    child: Child,
    master: Option<OwnedFd>,
    reader: Option<(Arc<AtomicBool>, JoinHandle<Vec<u8>>)>,
    dir: PathBuf,
    /// Waited for already: its pid may be another process's by now.
    reaped: bool,
}

fn set_cloexec(fd: RawFd) {
    // SAFETY: fcntl on an fd this test owns.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
}

/// Starts k9s-rs read-only in a fresh pty, as its session's terminal, and
/// waits for its screen.
fn start(name: &str) -> Tui {
    let dir = std::env::temp_dir().join(format!("k9srs-tty-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let kubeconfig = dir.join("kubeconfig");
    std::fs::write(
        &kubeconfig,
        "apiVersion: v1\nkind: Config\ncurrent-context: dead\ncontexts:\n  - name: dead\n    context: { cluster: c, user: u }\n\
         clusters:\n  - name: c\n    cluster: { server: \"https://127.0.0.1:1\" }\nusers:\n  - name: u\n    user: { token: x }\n",
    )
    .unwrap();
    let config = dir.join("config.toml");
    std::fs::write(&config, "update_check = false\n").unwrap();

    let spawning = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize { ws_row: 40, ws_col: 120, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: two out-params and a valid winsize.
    let rc =
        unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &raw mut size) };
    assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
    // Only the child's stdio holds the slave, and only we the master: else
    // closing it wouldn't hang the terminal up.
    set_cloexec(master);
    set_cloexec(slave);
    // SAFETY: both fds were just opened, and are owned from here on.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_k9s-rs"));
    cmd.arg("--readonly")
        .args(["--kubeconfig", kubeconfig.to_str().unwrap()])
        .args(["--config", config.to_str().unwrap()])
        .args(["--log-file", dir.join("log").to_str().unwrap()])
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", &dir)
        .env("XDG_STATE_HOME", &dir)
        .env("TERM", "xterm-256color")
        .env_remove("KUBECONFIG")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave);
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().unwrap();
    drop(cmd);
    drop(spawning);

    // Read everything it writes, so it never blocks on a full pty.
    let stop = Arc::new(AtomicBool::new(false));
    let fd = {
        use std::os::fd::AsRawFd;
        master.as_raw_fd()
    };
    let flag = stop.clone();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        while !flag.load(Ordering::SeqCst) {
            let mut fds = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd.
            if unsafe { libc::poll(&mut fds, 1, 20) } <= 0 {
                continue;
            }
            let mut buf = [0u8; 4096];
            // SAFETY: reads into a buffer of the length given.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        out
    });
    let mut tui = Tui { child, master: Some(master), reader: Some((stop, reader)), dir, reaped: false };
    tui.wait_for_screen();
    tui
}

impl Tui {
    /// Until the TUI is on screen; the log tells why if it never is.
    fn wait_for_screen(&mut self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            let log = std::fs::read_to_string(self.dir.join("log")).unwrap_or_default();
            if log.contains("terminal background") {
                // The alternate screen comes right after; let a frame draw.
                std::thread::sleep(Duration::from_millis(700));
                return;
            }
            assert!(self.child.try_wait().unwrap().is_none(), "exited early:\n{log}");
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("no TUI:\n{}", self.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
    }

    /// Closes the pty's other side: the terminal is gone.
    fn close_terminal(&mut self) {
        if let Some((stop, reader)) = self.reader.take() {
            stop.store(true, Ordering::SeqCst);
            let out = reader.join().unwrap();
            assert!(out.windows(ALT_SCREEN.len()).any(|w| w == ALT_SCREEN), "the TUI never drew");
        }
        self.master = None;
    }

    fn signal(&self, sig: libc::c_int) {
        // SAFETY: a signal to our own child.
        assert_eq!(unsafe { libc::kill(self.child.id() as libc::pid_t, sig) }, 0);
    }

    /// Waits for the exit: its status, how long it took, and the CPU time
    /// it used in all.
    fn wait_exit(&mut self) -> (i32, Duration, Duration) {
        let pid = self.child.id() as libc::pid_t;
        let start = Instant::now();
        loop {
            let mut status = 0;
            // SAFETY: zeroed rusage is valid; wait4 fills it.
            let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
            // SAFETY: valid out-params for our own child.
            let got = unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut usage) };
            if got == pid {
                self.reaped = true;
                let tv =
                    |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
                let cpu = tv(usage.ru_utime) + tv(usage.ru_stime);
                let code =
                    if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) };
                return (code, start.elapsed(), cpu);
            }
            if start.elapsed() > QUIT_BOUND {
                self.signal(libc::SIGKILL);
                // SAFETY: as above.
                unsafe { libc::waitpid(pid, &mut status, 0) };
                self.reaped = true;
                panic!("still running {QUIT_BOUND:?} on; log:\n{}", self.log());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Asserts it quit through the teardown, in time, without spinning.
    fn assert_quit(&mut self, codes: &[i32]) {
        let (code, took, cpu) = self.wait_exit();
        let log = self.log();
        assert!(codes.contains(&code), "exit {code}, not {codes:?}; log:\n{log}");
        assert!(took < QUIT_BOUND, "{took:?}");
        assert!(cpu < CPU_BOUND, "used {cpu:?} of CPU; log:\n{log}");
        assert!(log.contains("exiting"), "no teardown; log:\n{log}");
        assert!(!log.contains("panic"), "{log}");
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for Tui {
    /// A failed test leaves no k9s-rs behind.
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

const HUP: i32 = 128 + libc::SIGHUP;
const TERM: i32 = 128 + libc::SIGTERM;

#[test]
fn closing_the_terminal_quits() {
    let mut tui = start("close");
    tui.close_terminal();
    tui.assert_quit(&[HUP]);
}

#[test]
fn sigterm_with_the_terminal_gone_quits() {
    let mut tui = start("close-term");
    tui.close_terminal();
    tui.signal(libc::SIGTERM);
    // Whichever it notices first: the terminal gone, or the signal.
    tui.assert_quit(&[HUP, TERM]);
}

#[test]
fn sigterm_and_sighup_quit_with_the_terminal_there() {
    for (sig, code) in [(libc::SIGTERM, TERM), (libc::SIGHUP, HUP)] {
        let mut tui = start(&format!("sig{sig}"));
        tui.signal(sig);
        tui.assert_quit(&[code]);
        tui.close_terminal();
    }
}

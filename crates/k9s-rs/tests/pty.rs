//! The binary in a real pseudo-terminal, against the demo cluster: it must
//! draw, quit on `q` and leave the terminal as it found it, and exit on its
//! own when the terminal goes away.

// Setting the master non-blocking needs a borrowed raw fd. Reading on this
// thread (rather than a reader thread holding a duplicate of the master)
// is what lets the test really close the terminal.
#![allow(unsafe_code)]

use std::io::{ErrorKind, Read, Write};
use std::os::fd::BorrowedFd;
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

struct Session {
    child: Box<dyn Child + Send + Sync>,
    master: Option<Box<dyn MasterPty + Send>>,
    writer: Option<Box<dyn Write + Send>>,
    reader: Option<Box<dyn Read + Send>>,
    seen: Vec<u8>,
    _dirs: tempfile::TempDir,
}

impl Session {
    fn start() -> Session {
        Session::start_with(&[])
    }

    fn start_with(args: &[&str]) -> Session {
        Session::start_with_env(args, &[])
    }

    fn start_with_env(args: &[&str], env: &[(&str, &str)]) -> Session {
        let pty = native_pty_system();
        let size = PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 };
        let pair = pty.openpty(size).unwrap();
        let dirs = tempfile::tempdir().unwrap();
        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_k9s-rs"));
        cmd.arg("--demo");
        cmd.args(args);
        cmd.env("TERM", "xterm-256color");
        cmd.env("XDG_STATE_HOME", dirs.path().join("state"));
        cmd.env("XDG_CONFIG_HOME", dirs.path().join("config"));
        cmd.env("HOME", dirs.path());
        for (key, value) in env {
            cmd.env(key, value);
        }
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let fd = pair.master.as_raw_fd().expect("a unix pty");
        // SAFETY: the master is open for as long as this borrow is used.
        let master = unsafe { BorrowedFd::borrow_raw(fd) };
        let flags = rustix::fs::fcntl_getfl(master).unwrap();
        rustix::fs::fcntl_setfl(master, flags | rustix::fs::OFlags::NONBLOCK).unwrap();
        let reader = pair.master.try_clone_reader().unwrap();
        let writer = pair.master.take_writer().unwrap();
        Session {
            child,
            master: Some(pair.master),
            writer: Some(writer),
            reader: Some(reader),
            seen: Vec::new(),
            _dirs: dirs,
        }
    }

    /// Reads whatever output is waiting.
    fn pump(&mut self) {
        let Some(reader) = self.reader.as_mut() else { return };
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => self.seen.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                // EIO once the app has closed its side.
                Err(_) => return,
            }
        }
    }

    /// Waits until the output, escape sequences removed, contains `needle`.
    fn wait_for(&mut self, needle: &str, timeout: Duration) -> bool {
        self.wait_for_after(0, needle, timeout)
    }

    /// Like `wait_for`, looking only at output after byte `from`.
    fn wait_for_after(&mut self, from: usize, needle: &str, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            self.pump();
            if plain(&self.seen[from.min(self.seen.len())..]).contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn send(&mut self, bytes: &[u8]) {
        let w = self.writer.as_mut().unwrap();
        w.write_all(bytes).unwrap();
        w.flush().unwrap();
    }

    /// Waits for the process to end; its exit status, or None on timeout.
    fn wait_exit(&mut self, timeout: Duration) -> Option<portable_pty::ExitStatus> {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            self.pump();
            if let Ok(Some(status)) = self.child.try_wait() {
                self.pump();
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
}

/// The text of terminal output without CSI escape sequences.
fn plain(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn draws_then_quits_on_q_and_restores_the_terminal() {
    let mut s = Session::start();
    assert!(s.wait_for("Pods(shop)", Duration::from_secs(10)), "never drew the pods view");
    s.send(b"q");
    let status = s.wait_exit(Duration::from_secs(5)).expect("did not exit on q");
    assert!(status.success(), "{status:?}");
    let out = String::from_utf8_lossy(&s.seen);
    assert!(out.contains("\x1b[?1049h"), "entered the alternate screen");
    assert!(out.contains("\x1b[?1049l"), "left the alternate screen");
}

#[test]
fn exits_when_the_terminal_goes_away() {
    let mut s = Session::start();
    assert!(s.wait_for("Pods(shop)", Duration::from_secs(10)), "never drew the pods view");
    // Close every handle on our end: the kernel hangs up the terminal.
    drop(s.reader.take());
    drop(s.writer.take());
    drop(s.master.take());
    let status =
        s.wait_exit(Duration::from_secs(5)).expect("still running after its terminal went away");
    // Not killed by an abort while giving back a terminal that is gone.
    assert!(status.success(), "{status:?}");
}

#[test]
fn a_shell_borrows_the_terminal_and_gives_it_back() {
    let mut s = Session::start();
    assert!(s.wait_for("Pods(shop)", Duration::from_secs(10)));
    s.send(b"/web-5f6d8c-7\r");
    s.send(b"s");
    assert!(
        s.wait_for("fake shell in shop/web-5f6d8c-7tq9b:web", Duration::from_secs(5)),
        "{}",
        plain(&s.seen)
    );
    s.send(b"hello\r");
    assert!(s.wait_for("you said: hello", Duration::from_secs(5)), "{}", plain(&s.seen));
    let before = s.seen.len();
    s.send(b"exit\r");
    assert!(
        s.wait_for("Shell in web-5f6d8c-7tq9b ended", Duration::from_secs(5)),
        "{}",
        plain(&s.seen)
    );
    // The whole view comes back, not just what changed while it was away.
    assert!(s.wait_for_after(before, "Pods(shop)", Duration::from_secs(5)), "view not redrawn");
    assert!(s.wait_for_after(before, "Context:", Duration::from_secs(1)), "header not redrawn");
    s.send(b"q");
    let status = s.wait_exit(Duration::from_secs(5)).expect("did not exit on q");
    assert!(status.success());
}

#[test]
fn ctx_starts_on_the_picker_and_enter_connects() {
    let mut s = Session::start_with(&["ctx"]);
    assert!(s.wait_for("Contexts[2]", Duration::from_secs(10)), "{}", plain(&s.seen));
    assert!(s.wait_for("pick a context", Duration::from_secs(2)));
    s.send(b"\r");
    assert!(s.wait_for("Pods(shop)", Duration::from_secs(10)), "{}", plain(&s.seen));
    s.send(b"q");
    assert!(s.wait_exit(Duration::from_secs(5)).expect("exit").success());
}

/// An editor script for the pty tests: `perl -pi` changes the file in place
/// the same way on Linux and macOS.
fn editor(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    path
}

#[test]
fn e_edits_in_the_editor_and_the_server_takes_it() {
    let dir = tempfile::tempdir().unwrap();
    let script = editor(dir.path(), "edit.sh", r#"perl -pi -e 's/nginx:1\.27/nginx:1.28/' "$1""#);
    let mut s = Session::start_with_env(&[], &[("EDITOR", script.to_str().unwrap())]);
    assert!(s.wait_for("Pods(shop)", Duration::from_secs(10)));
    s.send(b"/web-5f6d8c-7\r");
    s.send(b"e");
    assert!(s.wait_for("Edited web-5f6d8c-7tq9b", Duration::from_secs(10)), "{}", plain(&s.seen));
    s.send(b"q");
    assert!(s.wait_exit(Duration::from_secs(5)).expect("exit").success());
}

#[test]
fn a_refused_edit_reopens_and_unchanged_gives_up() {
    let dir = tempfile::tempdir().unwrap();
    let script = editor(
        dir.path(),
        "refuse.sh",
        r#"grep -q 'refused the change' "$1" && exit 0
perl -pi -e 's/^spec:$/spec:\n  replicas: 0/' "$1""#,
    );
    let mut s = Session::start_with_env(&[], &[("EDITOR", script.to_str().unwrap())]);
    assert!(s.wait_for("Pods(shop)", Duration::from_secs(10)));
    s.send(b"/web-5f6d8c-7\r");
    s.send(b"e");
    assert!(s.wait_for("given up", Duration::from_secs(10)), "{}", plain(&s.seen));
}

#[test]
fn b_browses_a_pvc_in_a_helper_pod_and_cleans_up() {
    let mut s = Session::start_with(&["pvc"]);
    assert!(s.wait_for("data-db-0", Duration::from_secs(10)));
    s.send(b"b");
    assert!(s.wait_for("Browse pvc shop/data-db-0?", Duration::from_secs(5)), "{}", plain(&s.seen));
    s.send(b"y");
    assert!(
        s.wait_for("fake shell in shop/k9s-rs-browse-data-db-0:browse", Duration::from_secs(5))
    );
    s.send(b"exit\r");
    assert!(
        s.wait_for("Browsed data-db-0; helper pod deleted", Duration::from_secs(5)),
        "{}",
        plain(&s.seen)
    );
    s.send(b"q");
    assert!(s.wait_exit(Duration::from_secs(5)).expect("exit").success());
}

#[test]
fn after_an_upgrade_a_notice_points_at_whatsnew_once() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("k9s-rs")).unwrap();
    std::fs::write(dir.path().join("k9s-rs/state.toml"), "version = \"0.0.1\"\n").unwrap();
    let state = dir.path().to_str().unwrap();
    let mut s = Session::start_with_env(&[], &[("XDG_STATE_HOME", state)]);
    let notice = format!("updated to v{}", env!("CARGO_PKG_VERSION"));
    assert!(s.wait_for(&notice, Duration::from_secs(10)), "{}", plain(&s.seen));
    s.send(b":whatsnew\r");
    assert!(s.wait_for("(current)", Duration::from_secs(5)), "{}", plain(&s.seen));
    s.send(b"q");
    assert!(s.wait_exit(Duration::from_secs(5)).expect("exit").success());

    let mut again = Session::start_with_env(&[], &[("XDG_STATE_HOME", state)]);
    assert!(again.wait_for("Pods(shop)", Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!plain(&again.seen).contains(&notice), "only once");
    again.send(b"q");
    assert!(again.wait_exit(Duration::from_secs(5)).expect("exit").success());
}

#[test]
fn a_saved_config_applies_and_a_broken_one_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut s = Session::start_with(&["--config", path.to_str().unwrap()]);
    assert!(s.wait_for("Pods(shop)", Duration::from_secs(10)));
    // As editors save: a new file put in place of the old.
    let save = |text: &str| {
        let new = dir.path().join("new");
        std::fs::write(&new, text).unwrap();
        std::fs::rename(&new, &path).unwrap();
    };
    save("[[context]]\nmatch = 'kind-*'\nreadonly = true\n");
    assert!(s.wait_for("Config reloaded", Duration::from_secs(5)), "{}", plain(&s.seen));
    // Shown once the message above it is gone, after five seconds.
    assert!(s.wait_for("readonly", Duration::from_secs(10)), "{}", plain(&s.seen));
    save("readonly = [");
    assert!(s.wait_for("Config not reloaded: line 1", Duration::from_secs(5)));
    let from = s.seen.len();
    s.send(b":config\r");
    assert!(s.wait_for_after(from, "Not reloaded: line 1", Duration::from_secs(5)));
    s.send(b"q");
    assert!(s.wait_exit(Duration::from_secs(5)).expect("exit").success());
}

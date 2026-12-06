#!/usr/bin/env python3
"""Drive a TUI headless in a pseudo-terminal and print what's on screen.

    uv run --with pyte scripts/tui_drive.py [options] -s STEP [-s STEP ...] -- CMD [ARGS...]

Steps run in order:
    wait:TEXT     wait until TEXT is on screen (prints how long it took)
    gone:TEXT     wait until TEXT is no longer on screen
    keys:KEYS     type KEYS; <esc> <enter> <tab> <bs> <up> <down> <left> <right>
                  <pgup> <pgdn> <home> <end> <space> <c-X> (ctrl+X) are special
    sleep:SECS    wait
    run:CMD       run CMD in a shell while the TUI keeps running; print its
                  output and exit status
    screen        print the screen
    exit          wait for the program to exit, then check the terminal was
                  restored (echo + canonical mode back on, alternate screen
                  left, cursor shown)

Exits non-zero if a wait times out, the program doesn't exit, or the
terminal isn't restored.
"""

import argparse
import fcntl
import os
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time

import pyte

SPECIAL = {
    "esc": "\x1b", "enter": "\r", "tab": "\t", "bs": "\x7f", "space": " ",
    "up": "\x1b[A", "down": "\x1b[B", "right": "\x1b[C", "left": "\x1b[D",
    "home": "\x1b[H", "end": "\x1b[F", "pgup": "\x1b[5~", "pgdn": "\x1b[6~",
}


def parse_keys(spec):
    out = []
    for tok in re.split(r"(<[^<>]+>)", spec):
        if tok.startswith("<") and tok.endswith(">") and len(tok) > 2:
            name = tok[1:-1]
            if name in SPECIAL:
                out.append(SPECIAL[name])
            elif name.startswith("c-") and len(name) == 3:
                out.append(chr(ord(name[2].lower()) & 0x1F))
            else:
                sys.exit(f"tui_drive: unknown key {tok}")
        elif tok:
            out.append(tok)
    return out


class Session:
    def __init__(self, cmd, cols, rows, env):
        self.master, self.slave = os.openpty()
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        self.screen = pyte.Screen(cols, rows)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()

        def make_ctty():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        # The tty is revoked when the program's session ends (macOS), so a
        # wrapper shell records its settings before and after, on the tty.
        self.tty_file = os.path.join(os.environ.get("TMPDIR", "/tmp"), f"tui_drive.{os.getpid()}.stty")
        wrapper = 'stty -g >"$TTY_FILE"; "$@"; rc=$?; stty -g >>"$TTY_FILE"; stty -a >>"$TTY_FILE"; exit $rc'
        self.proc = subprocess.Popen(
            ["/bin/sh", "-c", wrapper, "sh", *cmd], stdin=self.slave, stdout=self.slave, stderr=self.slave,
            preexec_fn=make_ctty, # No release check: a driven run never goes to the network
            # (--env K9SRS_NO_UPDATE_CHECK= can't undo it: set is set).
            env={**os.environ, "TERM": "xterm-256color", "TTY_FILE": self.tty_file,
                 "K9SRS_NO_UPDATE_CHECK": "1", **env},
        )

    def pump(self, timeout):
        r, _, _ = select.select([self.master], [], [], timeout)
        if r:
            try:
                data = os.read(self.master, 65536)
            except OSError:
                return
            self.raw += data
            self.stream.feed(data)

    def settle(self, quiet=0.15, limit=3.0):
        """Reads until the program has written nothing for `quiet` seconds,
        so a screen is never captured halfway through a frame."""
        end = time.monotonic() + limit
        while time.monotonic() < end:
            before = len(self.raw)
            self.pump(quiet)
            if len(self.raw) == before:
                return

    def text(self):
        return "\n".join(self.screen.display)

    def wait(self, pred, timeout):
        start = time.monotonic()
        while time.monotonic() - start < timeout:
            if pred(self.text()):
                return time.monotonic() - start
            if self.proc.poll() is not None:
                self.pump(0.05)
                return time.monotonic() - start if pred(self.text()) else None
            self.pump(0.05)
        return None

    def send(self, keys):
        for k in parse_keys(keys):
            os.write(self.master, k.encode())
            # A lone ESC is ambiguous with an escape sequence; give the
            # program time to read it on its own.
            time.sleep(0.12 if k == "\x1b" else 0.03)
            self.pump(0)

    def print_screen(self, label):
        cols = self.screen.columns
        print(f"┌─ {label} " + "─" * max(0, cols - len(label) - 3) + "┐")
        for line in self.screen.display:
            print(f"│{line}│")
        print("└" + "─" * cols + "┘")

    def restored(self):
        try:
            with open(self.tty_file) as f:
                before, after, flags = f.read().split("\n", 2)
            os.unlink(self.tty_file)
        except (OSError, ValueError):
            before, after, flags = "?", "", ""
        words = set(flags.split())
        raw = bytes(self.raw)
        checks = {
            "echo on": "echo" in words,
            "canonical mode on": "icanon" in words,
            "tty settings as before": before == after,
            "alternate screen left": raw.rfind(b"\x1b[?1049l") >= raw.rfind(b"\x1b[?1049h"),
            "cursor shown": raw.rfind(b"\x1b[?25h") >= raw.rfind(b"\x1b[?25l"),
        }
        return checks


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--cols", type=int, default=120)
    ap.add_argument("--rows", type=int, default=36)
    ap.add_argument("--timeout", type=float, default=15, help="seconds per wait step")
    ap.add_argument("--env", action="append", default=[], metavar="K=V")
    ap.add_argument("-s", "--step", action="append", default=[], dest="steps")
    ap.add_argument("cmd", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    cmd = a.cmd[1:] if a.cmd[:1] == ["--"] else a.cmd
    if not cmd:
        ap.error("no command given")
    env = dict(kv.split("=", 1) for kv in a.env)

    s = Session(cmd, a.cols, a.rows, env)
    ok = True
    try:
        for step in a.steps:
            kind, _, arg = step.partition(":")
            if kind in ("wait", "gone"):
                pred = (lambda t, x=arg: x in t) if kind == "wait" else (lambda t, x=arg: x not in t)
                took = s.wait(pred, a.timeout)
                if took is None:
                    print(f"✗ {step}: timed out after {a.timeout}s")
                    s.print_screen("screen at timeout")
                    ok = False
                    break
                print(f"✓ {step} ({took * 1000:.0f} ms)")
                # The text is there; let the rest of that frame land.
                s.settle(quiet=0.05)
            elif kind == "keys":
                s.send(arg)
                print(f"→ keys {arg}")
            elif kind == "sleep":
                end = time.monotonic() + float(arg)
                while time.monotonic() < end:
                    s.pump(0.05)
            elif kind == "run":
                r = subprocess.run(["bash", "-c", arg], capture_output=True, text=True, timeout=a.timeout)
                print(f"$ {arg}  (exit {r.returncode})")
                out = (r.stdout + r.stderr).strip()
                if out:
                    print(out)
                s.pump(0.05)
            elif kind == "screen":
                s.settle()
                s.print_screen(arg or "screen")
            elif kind == "exit":
                deadline = time.monotonic() + a.timeout
                while s.proc.poll() is None and time.monotonic() < deadline:
                    s.pump(0.05)
                s.pump(0.1)
                if s.proc.poll() is None:
                    print("✗ exit: still running")
                    ok = False
                    break
                print(f"✓ exited with status {s.proc.returncode}")
                for name, good in s.restored().items():
                    print(f"{'✓' if good else '✗'} {name}")
                    ok &= good
            else:
                sys.exit(f"tui_drive: unknown step {step!r}")
    finally:
        # The wrapper shell leads its own session: take the program with it.
        try:
            os.killpg(s.proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        s.proc.wait()
    # Anything printed after leaving the TUI (errors, panics) shows up here.
    raw = bytes(s.raw)
    if b"\x1b[?1049h" in raw:
        tail = raw.rsplit(b"\x1b[?1049h", 1)[1].split(b"\x1b[?1049l", 1)
        raw = tail[1] if len(tail) == 2 else b""
    after = re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", raw).decode(errors="replace").strip()
    if after:
        print("── output after the TUI ──")
        print(after)
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()

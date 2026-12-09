#!/usr/bin/env python3
"""Screenshots of a TUI, in colour: PNG (and plain text) of named scenes.

    uv run --with pyte --with pillow scripts/tui_snap.py [options] -s 'NAME | STEP ; STEP ...' -- CMD [ARGS...]

Each scene starts CMD afresh in its own pseudo-terminal, runs its steps, and
writes OUT/NAME.png and OUT/NAME.txt for every `shot`. Steps:

    wait:TEXT     wait (up to --timeout) until TEXT is on screen
    keys:KEYS     type KEYS; <esc> <enter> <tab> <bs> <space> <up> <down>
                  <left> <right> <pgup> <pgdn> <c-X> (ctrl+X) are special
    sleep:SECS    wait
    shot          save the screen

Scenes can also come from a file (--scenes FILE, one scene per line, `#`
comments). Examples:

    # The pods of a namespace and the explain report of one pod
    uv run --with pyte --with pillow scripts/tui_snap.py --out snaps \\
      -s 'pods | wait:Running ; shot' \\
      -s 'explain | wait:Running ; keys:/init-stuck<enter> ; keys:X ; sleep:3 ; shot' \\
      -- k9s-rs --context kind-local-k8s-cluster --readonly -n broken pods

Each launch gets a clean environment (PATH, HOME, KUBECONFIG, LANG kept;
fresh XDG_* dirs) so the user's TUI config doesn't leak in, unless
--keep-env. Terminal queries (DA1) are answered so a TUI that waits for them
doesn't stall. A clean environment drops variables like AWS_PROFILE that
kubeconfig credential plugins may need; use --keep-env for those clusters.
"""

import argparse
import fcntl
import os
import pty
import re
import select
import shutil
import signal
import struct
import sys
import tempfile
import termios
import time

import pyte
from PIL import Image, ImageDraw, ImageFont

SPECIAL = {
    "esc": "\x1b", "enter": "\r", "tab": "\t", "bs": "\x7f", "space": " ",
    "up": "\x1b[A", "down": "\x1b[B", "right": "\x1b[C", "left": "\x1b[D",
    "pgup": "\x1b[5~", "pgdn": "\x1b[6~",
}

# xterm's 16 colours, as pyte names them.
NAMED = {
    "black": (0, 0, 0), "red": (205, 49, 49), "green": (13, 188, 121), "brown": (229, 229, 16),
    "yellow": (229, 229, 16), "blue": (36, 114, 200), "magenta": (188, 63, 188), "cyan": (17, 168, 205),
    "white": (229, 229, 229), "brightblack": (102, 102, 102), "brightred": (241, 76, 76),
    "brightgreen": (35, 209, 139), "brightyellow": (245, 245, 67), "brightblue": (59, 142, 234),
    "brightmagenta": (214, 112, 214), "brightcyan": (41, 184, 219), "brightwhite": (255, 255, 255),
}
BG, FG = (24, 24, 27), (212, 212, 212)
FONTS = [
    ("/System/Library/Fonts/Menlo.ttc", 0, 1),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", None, None),
    ("/usr/share/fonts/TTF/DejaVuSansMono.ttf", None, None),
]
CELL_W, CELL_H, SIZE = 16, 32, 26


def tokens(spec):
    """KEYS as the byte strings to write, one key at a time: an escape
    sequence goes out in one write, so the TUI never sees a lone ESC."""
    for t in re.findall(r"<[a-z0-9-]+>|.", spec, re.S):
        name = t[1:-1]
        if t.startswith("<") and name.startswith("c-") and len(name) == 3:
            yield chr(ord(name[2]) & 0x1F)
        elif t.startswith("<") and name in SPECIAL:
            yield SPECIAL[name]
        else:
            yield t


def colour(c, default):
    if c == "default":
        return default
    if c in NAMED:
        return NAMED[c]
    if re.fullmatch(r"[0-9a-fA-F]{6}", c):
        return tuple(int(c[i:i + 2], 16) for i in (0, 2, 4))
    return default


def fonts():
    for path, regular, bold in FONTS:
        if os.path.exists(path):
            if regular is None:
                f = ImageFont.truetype(path, SIZE)
                bold_path = path.replace("Mono.ttf", "Mono-Bold.ttf")
                b = ImageFont.truetype(bold_path, SIZE) if os.path.exists(bold_path) else f
                return f, b
            return ImageFont.truetype(path, SIZE, index=regular), ImageFont.truetype(path, SIZE, index=bold)
    f = ImageFont.load_default()
    return f, f


def render(screen, path, font, bold):
    img = Image.new("RGB", (screen.columns * CELL_W, screen.lines * CELL_H), BG)
    d = ImageDraw.Draw(img)
    for y in range(screen.lines):
        row = screen.buffer[y]
        for x in range(screen.columns):
            ch = row[x]
            fg, bg = colour(ch.fg, FG), colour(ch.bg, BG)
            if ch.reverse:
                fg, bg = bg, fg
            if bg != BG:
                d.rectangle([x * CELL_W, y * CELL_H, (x + 1) * CELL_W - 1, (y + 1) * CELL_H - 1], fill=bg)
            if ch.data.strip():
                d.text((x * CELL_W, y * CELL_H + 2), ch.data, font=bold if ch.bold else font, fill=fg)
    img.resize((img.width // 2, img.height // 2), Image.LANCZOS).save(path)


def environment(keep):
    if keep:
        return dict(os.environ), None
    tmp = tempfile.mkdtemp(prefix="tui_snap.")
    env = {k: os.environ[k] for k in ("PATH", "HOME", "KUBECONFIG", "LANG", "LC_ALL") if k in os.environ}
    env.update(TERM="xterm-256color", COLORTERM="truecolor", K9SRS_NO_UPDATE_CHECK="1")
    for x in ("CONFIG", "DATA", "STATE", "CACHE"):
        env[f"XDG_{x}_HOME"] = os.path.join(tmp, x.lower())
    return env, tmp


def scene(name, steps, cmd, args, font, bold):
    env, tmp = environment(args.keep_env)
    screen = pyte.Screen(args.cols, args.rows)
    stream = pyte.ByteStream(screen)
    pid, fd = pty.fork()
    if pid == 0:
        try:
            # The size before the TUI's first draw: set on our own terminal.
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", args.rows, args.cols, 0, 0))
            os.execvpe(cmd[0], cmd, env)
        finally:
            os._exit(127)

    def pump(secs):
        end = time.time() + secs
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], max(0, end - time.time()))
            if r:
                try:
                    data = os.read(fd, 65536)
                except OSError:
                    return
                stream.feed(data)
                if b"\x1b[c" in data or b"\x1b[0c" in data:
                    os.write(fd, b"\x1b[?62;22c")

    def text():
        return "\n".join(line.rstrip() for line in screen.display)

    try:
        return run_steps(name, steps, fd, pump, text, screen, args, font, bold)
    finally:
        # Close the pty before waiting: on macOS a process can't finish
        # exiting while its terminal still holds output nobody reads.
        try:
            os.killpg(os.getpgid(pid), signal.SIGKILL)
        except OSError:
            pass
        os.close(fd)
        os.waitpid(pid, 0)
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)


def run_steps(name, steps, fd, pump, text, screen, args, font, bold):
    ok = True
    pump(0.3)
    for step in [s.strip() for s in steps.split(";") if s.strip()]:
        kind, _, arg = step.partition(":")
        if kind == "keys":
            for key in tokens(arg):
                os.write(fd, key.encode())
                pump(0.03)
            pump(0.5)
        elif kind == "wait":
            end = time.time() + args.timeout
            while arg not in text() and time.time() < end:
                pump(0.1)
            if arg not in text():
                print(f"{name}: timed out waiting for {arg!r}", file=sys.stderr)
                ok = False
            pump(0.3)
        elif kind == "sleep":
            pump(float(arg))
        elif kind == "shot":
            base = os.path.join(args.out, name)
            render(screen, base + ".png", font, bold)
            with open(base + ".txt", "w") as f:
                f.write(text() + "\n")
            print(base + ".png")
        else:
            print(f"{name}: unknown step {step!r}", file=sys.stderr)
            ok = False
    return ok


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("-s", "--scene", action="append", default=[], help="NAME | STEP ; STEP ...")
    ap.add_argument("--scenes", help="file with one scene per line")
    ap.add_argument("--out", default="snaps", help="directory for NAME.png and NAME.txt (default: snaps)")
    ap.add_argument("--cols", type=int, default=160)
    ap.add_argument("--rows", type=int, default=45)
    ap.add_argument("--timeout", type=float, default=20, help="seconds a wait: step waits")
    ap.add_argument("--keep-env", action="store_true", help="pass the whole environment through")
    ap.add_argument("cmd", nargs=argparse.REMAINDER, help="-- CMD [ARGS...]")
    args = ap.parse_args()
    cmd = args.cmd[1:] if args.cmd[:1] == ["--"] else args.cmd
    lines = list(args.scene)
    if args.scenes:
        with open(args.scenes) as f:
            lines += [l for l in f.read().splitlines() if l.strip() and not l.lstrip().startswith("#")]
    if not cmd or not lines:
        ap.error("need at least one -s/--scenes and a command after --")
    os.makedirs(args.out, exist_ok=True)
    font, bold = fonts()
    ok = True
    for line in lines:
        name, sep, steps = line.partition("|")
        if not sep:
            ap.error(f"scene without '|': {line!r}")
        ok &= scene(name.strip(), steps, cmd, args, font, bold)
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()

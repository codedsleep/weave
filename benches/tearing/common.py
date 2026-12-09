"""What tear.py and nest.py share: sandboxes, a pty to watch, and a way to
tell a whole frame from a torn one.

Every wv started here gets its own HOME and XDG_RUNTIME_DIR under
$MUXBENCH_DIR/run, so no socket of a live session can be reached, and
teardown kills the processes on that runtime dir and nothing else.
"""
import fcntl, os, pty, select, shutil, signal, struct, termios, time

HERE = os.path.dirname(os.path.realpath(__file__))
ROOT = os.environ.get("MUXBENCH_DIR", os.path.expanduser("~/.local/share/mux-bench"))
FILL = os.path.join(HERE, "fill.py")
SYNC_ON, SYNC_OFF = b"\x1b[?2026h", b"\x1b[?2026l"


def sandbox(label):
    sb = os.path.join(ROOT, "run", "tearing-" + label)
    shutil.rmtree(sb, ignore_errors=True)
    for d in ("home/.config", "tmp"):
        os.makedirs(os.path.join(sb, d))
    os.makedirs(os.path.join(sb, "rt"), mode=0o700)
    return sb


def env_for(sb, **extra):
    env = {
        "PATH": "/usr/local/bin:/usr/bin:/bin",
        "HOME": os.path.join(sb, "home"),
        "XDG_CONFIG_HOME": os.path.join(sb, "home/.config"),
        "XDG_STATE_HOME": os.path.join(sb, "home/.local/state"),
        "XDG_RUNTIME_DIR": os.path.join(sb, "rt"),
        "TMPDIR": os.path.join(sb, "tmp"),
        "TERM": "xterm-256color",
        "COLORTERM": "truecolor",
        "LANG": "en_GB.UTF-8",
        "USER": "tearing",
        "SHELL": FILL,
        "FILL_DIR": sb,
    }
    env.update(extra)
    return env


def spawn(argv, env, cols, rows):
    """Run `argv` on a pty of `cols` by `rows`; returns (pid, master fd)."""
    size = struct.pack("HHHH", rows, cols, 0, 0)
    pid, fd = pty.fork()
    if pid == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, size)
        os.execve(argv[0], argv, env)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, size)
    return pid, fd


def drain(fd, quiet, first=5.0, limit=15.0):
    """Every read until the pty has been quiet for `quiet` seconds.

    Read the moment anything is readable, which is what a terminal does, so
    each chunk is a point at which one could have drawn.
    """
    out = []
    start = last = time.monotonic()
    while True:
        now = time.monotonic()
        if (out and now - last > quiet) or now - start > (limit if out else first):
            return out
        ready, _, _ = select.select([fd], [], [], 0.005)
        if ready:
            try:
                chunk = os.read(fd, 1 << 20)
            except OSError:
                return out
            if not chunk:
                return out
            last = time.monotonic()
            out.append(chunk)


def row_kind(screen, y, cols):
    """A row reduced to the order things appear in along it.

    fill.py panes are one letter on one colour, so every content row of a
    whole frame reduces to the same string. Two kinds on screen at once is the
    top of one frame over the bottom of another.
    """
    out, prev = [], None
    line = screen.buffer[y]
    for x in range(cols):
        cell = line[x]
        if cell.data in "ABCDEF" and cell.bg != "default":
            kind = cell.data
        else:
            kind = "." if cell.data == " " else "#"
        if kind != prev:
            out.append(kind)
            prev = kind
    return "".join(out)


def torn(screen, rows, cols):
    return len({row_kind(screen, y, cols) for y in rows}) > 1


def kill_sandbox(sb):
    want = ("XDG_RUNTIME_DIR=" + os.path.join(sb, "rt")).encode()
    for pid in os.listdir("/proc"):
        if not pid.isdigit():
            continue
        try:
            with open(f"/proc/{pid}/environ", "rb") as f:
                if want in f.read().split(b"\0"):
                    os.kill(int(pid), signal.SIGKILL)
        except OSError:
            pass

"""Compare terminal multiplexers by acting as their outer terminal.

Each run gets a sandboxed HOME / XDG dirs under run/<mux>, a fresh runtime
dir (so no socket of the user's own sessions is reachable), and every process
it starts carries MUXBENCH_TAG so the sweep kills exactly those and nothing
else.  See README.md beside this file for setup and the tests.
"""
from __future__ import annotations

import argparse
import fcntl
import json
import os
import pty
import random
import re
import select
import shutil
import signal
import statistics
import struct
import sys
import termios
import time
from dataclasses import dataclass, field

import pyte

HERE = os.path.dirname(os.path.realpath(__file__))
# Sandboxes, downloaded binaries and the pane's control file live outside the
# repo. pane.py is copied there at start, since it reads current.json beside itself.
ROOT = os.environ.get("MUXBENCH_DIR", os.path.expanduser("~/.local/share/mux-bench"))
BIN = os.path.join(ROOT, "bin")
PANE = os.path.join(ROOT, "pane.py")
COLS, ROWS = 200, 50
SENTINEL = b"@^%~@^%~"
TICK = os.sysconf("SC_CLK_TCK")


def now() -> int:
    return time.monotonic_ns()


# --------------------------------------------------------------------------
# Multiplexers


@dataclass
class Mux:
    name: str
    binary: str
    exe_names: tuple[str, ...]

    def sandbox(self) -> str:
        return os.path.join(ROOT, "run", self.name)

    def env(self, tag: str) -> dict[str, str]:
        sb = self.sandbox()
        return {
            "PATH": f"{BIN}:/usr/local/bin:/usr/bin:/bin",
            "HOME": os.path.join(sb, "home"),
            "XDG_CONFIG_HOME": os.path.join(sb, "home/.config"),
            "XDG_CACHE_HOME": os.path.join(sb, "home/.cache"),
            "XDG_DATA_HOME": os.path.join(sb, "home/.local/share"),
            "XDG_STATE_HOME": os.path.join(sb, "home/.local/state"),
            "XDG_RUNTIME_DIR": os.path.join(sb, "rt"),
            "TMUX_TMPDIR": os.path.join(sb, "rt"),
            "TMPDIR": os.path.join(sb, "tmp"),
            "TERM": "xterm-256color",
            "LANG": "en_GB.UTF-8",
            "LC_ALL": "en_GB.UTF-8",
            "USER": os.environ.get("USER", "bench"),
            "LOGNAME": os.environ.get("USER", "bench"),
            "SHELL": PANE,
            "MUXBENCH_TAG": tag,
        }

    def prepare(self) -> None:
        sb = self.sandbox()
        rt = os.path.join(sb, "rt")
        shutil.rmtree(rt, ignore_errors=True)
        for d in ("home/.config", "home/.cache", "tmp"):
            os.makedirs(os.path.join(sb, d), exist_ok=True)
        os.makedirs(rt, mode=0o700)
        self.write_config()

    def write_config(self) -> None:
        pass

    def argv(self) -> list[str]:
        raise NotImplementedError


class Tmux(Mux):
    def write_config(self) -> None:
        open(os.path.join(self.sandbox(), "tmux.conf"), "w").close()

    def argv(self) -> list[str]:
        return ["/usr/bin/tmux", "-L", "bench", "-f", os.path.join(self.sandbox(), "tmux.conf"),
                "new-session", "-s", "bench"]


class Weave(Mux):
    def argv(self) -> list[str]:
        return [self.binary, "--session", "bench"]


class Zellij(Mux):
    def write_config(self) -> None:
        cfg = os.path.join(self.sandbox(), "home/.config/zellij")
        os.makedirs(cfg, exist_ok=True)
        with open(os.path.join(cfg, "config.kdl"), "w") as f:
            f.write(f'show_startup_tips false\nshow_release_notes false\ndefault_shell "{PANE}"\n')

    def argv(self) -> list[str]:
        return [self.binary, "--session", "bench"]


    def prepare(self) -> None:
        # A session that died mid-run is kept for resurrection and then blocks
        # every later `--session bench`; the run must start from nothing.
        info = os.path.join(self.sandbox(), "home/.cache/zellij/contract_version_1/session_info")
        shutil.rmtree(info, ignore_errors=True)
        super().prepare()


class Herdr(Mux):
    def write_config(self) -> None:
        cfg = os.path.join(self.sandbox(), "home/.config/herdr")
        os.makedirs(cfg, exist_ok=True)
        with open(os.path.join(cfg, "config.toml"), "w") as f:
            f.write(
                "onboarding = false\n\n[terminal]\n"
                f'default_shell = "{PANE}"\n\n[update]\nversion_check = false\nmanifest_check = false\n'
            )

    def argv(self) -> list[str]:
        return [self.binary, "--session", "bench"]


MUXES = {
    "wv": Weave("wv", os.environ.get("WV_BIN") or shutil.which("wv") or "wv", ("wv",)),
    "tmux": Tmux("tmux", "/usr/bin/tmux", ("tmux", "tmux: server", "tmux: client")),
    "zellij": Zellij("zellij", os.path.join(BIN, "zellij"), ("zellij",)),
    "herdr": Herdr("herdr", os.path.join(BIN, "herdr"), ("herdr",)),
}


# --------------------------------------------------------------------------
# Process accounting


def tagged_pids(tag: str) -> list[int]:
    pids = []
    needle = f"MUXBENCH_TAG={tag}".encode()
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        try:
            with open(f"/proc/{entry}/environ", "rb") as f:
                if needle in f.read().split(b"\0"):
                    pids.append(int(entry))
        except OSError:
            pass
    return pids


def is_mux_proc(pid: int, mux: Mux) -> bool:
    try:
        exe = os.path.basename(os.readlink(f"/proc/{pid}/exe"))
    except OSError:
        return False
    return exe in mux.exe_names or exe == os.path.basename(mux.binary)


def cpu_ticks(pid: int) -> int:
    try:
        with open(f"/proc/{pid}/stat") as f:
            fields = f.read().rsplit(")", 1)[1].split()
        return int(fields[11]) + int(fields[12])  # utime + stime
    except OSError:
        return 0


def pss_kb(pid: int) -> int:
    try:
        with open(f"/proc/{pid}/smaps_rollup") as f:
            for line in f:
                if line.startswith("Pss:"):
                    return int(line.split()[1])
    except OSError:
        pass
    return 0


class Accounting:
    def __init__(self, tag: str, mux: Mux):
        self.tag, self.mux = tag, mux

    def pids(self) -> list[int]:
        return [p for p in tagged_pids(self.tag) if is_mux_proc(p, self.mux)]

    def cpu(self) -> dict[int, int]:
        return {p: cpu_ticks(p) for p in self.pids()}

    @staticmethod
    def cpu_delta_s(a: dict[int, int], b: dict[int, int]) -> float:
        return sum(b[p] - a.get(p, 0) for p in b) / TICK

    def pss_mb(self) -> float:
        return sum(pss_kb(p) for p in self.pids()) / 1024


def sweep(tag: str) -> None:
    for sig in (signal.SIGTERM, signal.SIGKILL):
        pids = tagged_pids(tag)
        if not pids:
            return
        for p in pids:
            try:
                os.kill(p, sig)
            except OSError:
                pass
        deadline = time.time() + 2
        while time.time() < deadline and tagged_pids(tag):
            time.sleep(0.05)


# --------------------------------------------------------------------------
# The outer terminal


QUERY = re.compile(
    rb"\x1b\[(?P<da1>0?c)"
    rb"|\x1b\[>(?P<da2>0?c)"
    rb"|\x1b\[(?P<dsr>[56])n"
    rb"|\x1b\[>0?q"
    rb"|\x1b\[\?(?P<decrqm>\d+)\$p"
    rb"|\x1b\[(?P<xtwin>1[468])t"
    rb"|\x1b\](?P<osc>1[01]|4;\d+);\?(?:\x07|\x1b\\)"
    rb"|\x1bP\+q(?P<tcap>[0-9a-fA-F;]*)\x1b\\"
)


ESCAPES = re.compile(
    rb"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1bP[^\x1b]*\x1b\\"
    rb"|\x1b[()*+][0-9A-Za-z]|\x1b[ -/]*[0-~]|[\x00-\x1f]"
)


class QuietScreen(pyte.Screen):
    """pyte's own query replies are off: Outer.respond answers for it."""

    def report_device_status(self, *args, **kwargs) -> None:
        pass

    def report_device_attributes(self, *args, **kwargs) -> None:
        pass

    def write_process_input(self, data) -> None:
        pass


class Outer:
    def __init__(self, mux: Mux, tag: str):
        self.mux, self.tag = mux, tag
        self.screen = QuietScreen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.parse = True
        self.tail = b""
        self.raw_tail = b""
        self.bytes_out = 0
        self.sentinel_seen_at: int | None = None
        self.t_read = 0
        self.t0 = now()
        pid, fd = pty.fork()
        if pid == 0:
            os.execve(mux.argv()[0], mux.argv(), mux.env(tag))
        self.pid, self.fd = pid, fd
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 1600, 800))
        os.set_blocking(fd, False)

    def respond(self, data: bytes) -> None:
        buf = self.tail + data
        cut = len(self.tail)
        for m in QUERY.finditer(buf):
            if m.end() <= cut:
                continue
            g = m.groupdict()
            if g["da1"] is not None:
                reply = b"\x1b[?62;22c"
            elif g["da2"] is not None:
                reply = b"\x1b[>1;4000;0c"
            elif g["dsr"] == b"5":
                reply = b"\x1b[0n"
            elif g["dsr"] == b"6":
                c = self.screen.cursor
                reply = f"\x1b[{c.y + 1};{c.x + 1}R".encode()
            elif g["decrqm"] is not None:
                reply = b"\x1b[?" + g["decrqm"] + b";0$y"
            elif g["xtwin"] == b"14":
                reply = b"\x1b[4;800;1600t"
            elif g["xtwin"] == b"16":
                reply = b"\x1b[6;16;8t"
            elif g["xtwin"] == b"18":
                reply = f"\x1b[8;{ROWS};{COLS}t".encode()
            elif g["osc"] is not None:
                col = b"rgb:cccc/cccc/cccc" if g["osc"] == b"10" else b"rgb:1e1e/1e1e/2e2e"
                reply = b"\x1b]" + g["osc"] + b";" + col + b"\x1b\\"
            elif g["tcap"] is not None:
                reply = b"\x1bP0+r\x1b\\"
            else:  # XTVERSION
                reply = b"\x1bP>|muxbench(1.0)\x1b\\"
            try:
                os.write(self.fd, reply)
            except OSError:
                pass
        self.tail = buf[-96:]

    def pump(self, until=None, timeout: float = 10.0) -> bool:
        deadline = time.monotonic() + timeout
        while True:
            if until is not None and until():
                return True
            left = deadline - time.monotonic()
            if left <= 0:
                return until is None
            r, _, _ = select.select([self.fd], [], [], min(left, 0.05))
            if not r:
                continue
            while True:
                try:
                    data = os.read(self.fd, 1 << 20)
                except BlockingIOError:
                    break
                except OSError:
                    return False
                if not data:
                    return False
                self.t_read = now()
                self.bytes_out += len(data)
                self.respond(data)
                if self.parse:
                    self.stream.feed(data)
                if self.sentinel_seen_at is None:
                    # Renderers place cells with cursor moves between them, so
                    # search the text with every escape sequence taken out.  No
                    # payload holds '@', so most chunks skip the strip.
                    window = self.raw_tail + data
                    if b"@" in window and SENTINEL in ESCAPES.sub(b"", window):
                        self.sentinel_seen_at = self.t_read
                    self.raw_tail = window[-512:]
                if until is not None and until():
                    return True

    def screen_has(self, text: str) -> bool:
        return any(text in line for line in self.screen.display)

    def find_dirty(self, pattern: re.Pattern[str]):
        """Search only the lines changed since the last call: pyte's display is slow."""
        buf, cols = self.screen.buffer, self.screen.columns
        dirty, self.screen.dirty = self.screen.dirty, set()
        for row in dirty:
            line = buf[row]
            text = "".join(line[x].data for x in range(cols))
            m = pattern.search(text)
            if m:
                return m
        return None

    def send(self, data: bytes) -> None:
        os.write(self.fd, data)

    def close(self) -> None:
        try:
            os.close(self.fd)
        except OSError:
            pass
        try:
            os.waitpid(self.pid, 0)
        except ChildProcessError:
            pass


# --------------------------------------------------------------------------
# Runs


def configure(mux: Mux, cfg: dict) -> str:
    result = os.path.join(ROOT, "run", "result.json")
    if os.path.exists(result):
        os.remove(result)
    with open(os.path.join(ROOT, "current.json"), "w") as f:
        json.dump({**cfg, "result": result}, f)
    return result


def read_result(path: str, key: str, timeout: float = 5.0) -> dict:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with open(path) as f:
                res = json.load(f)
            if key in res:
                return res
        except (OSError, ValueError):
            pass
        time.sleep(0.01)
    raise TimeoutError(f"pane never wrote {key}")


class Session:
    """One cold multiplexer session, launched, used and torn down."""

    counter = 0

    def __init__(self, mux: Mux, cfg: dict):
        Session.counter += 1
        self.tag = f"{os.getpid()}-{Session.counter}"
        self.mux = mux
        mux.prepare()
        self.result_path = configure(mux, cfg)
        self.acct = Accounting(self.tag, mux)
        self.outer = Outer(mux, self.tag)

    def wait_ready(self, timeout: float = 30.0) -> float:
        if not self.outer.pump(lambda: self.outer.screen_has("MUXBENCH-READY"), timeout):
            dump = "\n".join(l.rstrip() for l in self.outer.screen.display if l.strip())
            raise TimeoutError(f"{self.mux.name}: pane never appeared. Screen:\n{dump}")
        return (now() - self.outer.t0) / 1e9

    def send(self, data: bytes) -> None:
        self.outer.send(data)

    def close(self) -> None:
        self.outer.close()
        sweep(self.tag)
        shutil.rmtree(os.path.join(self.mux.sandbox(), "rt"), ignore_errors=True)


def run_startup(mux: Mux) -> dict:
    s = Session(mux, {"mode": "idle"})
    try:
        visible = s.wait_ready()
        res = read_result(s.result_path, "t_ready")
        return {"visible_s": visible, "pane_spawn_s": (res["t_pane_start"] - s.outer.t0) / 1e9,
                "pane": f'{res["cols"]}x{res["rows"]}'}
    finally:
        s.close()


def run_dump(mux: Mux) -> dict:
    s = Session(mux, {"mode": "echo"})
    try:
        s.wait_ready()
        s.outer.pump(timeout=1.5)
        s.send(b"abc")
        s.outer.pump(timeout=0.5)
        print(f"===== {mux.name}", file=sys.stderr)
        for line in s.outer.screen.display:
            print("|" + line.rstrip(), file=sys.stderr)
        return {}
    finally:
        s.close()


def warm_up(mux: Mux) -> None:
    """Launch twice in the persistent sandbox HOME; dismiss first-run screens for good."""
    for attempt in range(3):
        s = Session(mux, {"mode": "idle"})
        try:
            s.wait_ready()
            s.outer.pump(timeout=2.0)
            if not s.outer.screen_has("Welcome to Zellij"):
                if attempt:
                    return
                continue
            s.send(b"\x03")  # "Don't Show Again"
            s.outer.pump(timeout=1.0)
        finally:
            s.close()
    raise RuntimeError(f"{mux.name}: first-run screen will not go away")


def run_idle(mux: Mux, seconds: float) -> dict:
    s = Session(mux, {"mode": "idle"})
    try:
        s.wait_ready()
        s.outer.pump(timeout=2.0)
        a, b0 = s.acct.cpu(), s.outer.bytes_out
        s.outer.pump(timeout=seconds)
        b = s.acct.cpu()
        return {"cpu_pct": 100 * Accounting.cpu_delta_s(a, b) / seconds,
                "bytes_per_s": (s.outer.bytes_out - b0) / seconds,
                "pss_mb": s.acct.pss_mb(), "procs": len(s.acct.pids())}
    finally:
        s.close()


ECHO = re.compile(r"E(\d{6}) (\d+)")


def run_latency(mux: Mux, keys: int, mode: str = "echo") -> dict:
    s = Session(mux, {"mode": mode})
    try:
        s.wait_ready()
        s.outer.pump(timeout=1.5)
        s.outer.screen.dirty.clear()
        total, inp, out = [], [], []
        rng = random.Random(7)
        for n in range(1, keys + 1):
            token = re.compile(rf"E{n:06d} (\d+) (\d{{4}})")
            t_send = now()
            s.send(b"a")
            found = {}

            def seen() -> bool:
                m = s.outer.find_dirty(token)
                # A line caught half-redrawn mixes new and stale digits.
                if m and int(m.group(1)) % 9973 != int(m.group(2)):
                    s.outer.screen.dirty.update(range(ROWS))
                    m = None
                if m:
                    found["t_pane"] = int(m.group(1))
                    found["t_seen"] = s.outer.t_read
                return bool(m)

            if not s.outer.pump(seen, timeout=5.0):
                raise TimeoutError(f"{mux.name}: echo {n} never appeared")
            total.append((found["t_seen"] - t_send) / 1e6)
            inp.append((found["t_pane"] - t_send) / 1e6)
            out.append((found["t_seen"] - found["t_pane"]) / 1e6)
            s.outer.pump(timeout=rng.uniform(0.015, 0.045))
        return {"total_ms": total, "input_ms": inp, "output_ms": out}
    finally:
        s.close()


def run_flood(mux: Mux, cfg: dict) -> dict:
    s = Session(mux, cfg)
    try:
        s.wait_ready()
        s.outer.pump(timeout=1.0)
        s.send(b"p")
        if not s.outer.pump(lambda: s.outer.screen_has("MUXBENCH-ARMED"), timeout=60):
            raise TimeoutError(f"{mux.name}: pane never armed")
        s.outer.pump(timeout=0.3)
        s.outer.parse = False
        a, b0 = s.acct.cpu(), s.outer.bytes_out
        t_go = now()
        s.send(b"g")
        if not s.outer.pump(lambda: s.outer.sentinel_seen_at is not None, timeout=120):
            raise TimeoutError(f"{mux.name}: flood sentinel never appeared")
        t_seen = s.outer.sentinel_seen_at
        res = read_result(s.result_path, "t_written")
        s.outer.pump(timeout=0.3)
        b = s.acct.cpu()
        e2e = (t_seen - t_go) / 1e9
        return {"e2e_s": e2e, "pane": f'{res["cols"]}x{res["rows"]}', "pane_write_s": (res["t_written"] - res["t_go"]) / 1e9,
                "payload_mb": res["payload_bytes"] / 2**20,
                "mb_per_s": res["payload_bytes"] / 2**20 / e2e,
                "out_mb": (s.outer.bytes_out - b0) / 2**20,
                "cpu_s": Accounting.cpu_delta_s(a, b), "pss_mb": s.acct.pss_mb()}
    finally:
        s.close()


# --------------------------------------------------------------------------
# Reporting


def pct(xs: list[float], p: float) -> float:
    xs = sorted(xs)
    k = (len(xs) - 1) * p
    lo, hi = int(k), min(int(k) + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("tests", nargs="*", default=["startup", "idle", "latency", "flood"])
    ap.add_argument("--mux", default="wv,tmux,zellij,herdr")
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--keys", type=int, default=300)
    ap.add_argument("--mb", type=int, default=32)
    ap.add_argument("--frames", type=int, default=2000)
    ap.add_argument("--out", default=os.path.join(ROOT, "results.json"))
    ap.add_argument("--cpus", help="pin the harness and everything it starts, e.g. 0-15")
    args = ap.parse_args()

    if args.cpus:
        lo, _, hi = args.cpus.partition("-")
        os.sched_setaffinity(0, range(int(lo), int(hi or lo) + 1))  # children inherit
    os.makedirs(ROOT, exist_ok=True)
    shutil.copy2(os.path.join(HERE, "pane.py"), PANE)
    muxes = [MUXES[m] for m in args.mux.split(",")]
    results: dict = {"meta": {"cols": COLS, "rows": ROWS, "reps": args.reps, "date": time.ctime(),
                              "kernel": os.uname().release}, "runs": {}}

    for m in muxes:  # warm-up: first launch in a fresh HOME may compile plugins / write state
        print(f"warm-up {m.name}", file=sys.stderr)
        warm_up(m)

    plan = []
    for t in args.tests:
        if t.startswith("flood:"):
            kind = t.split(":")[1]
            plan.append((t, {"mode": kind, "bytes": args.mb * 2**20, "frames": args.frames}))
        elif t == "flood":
            for kind in ("ascii", "sgr", "unicode"):
                plan.append(("flood:" + kind, {"mode": kind, "bytes": args.mb * 2**20}))
            plan.append(("flood:fullscreen", {"mode": "fullscreen", "frames": args.frames}))
        else:
            plan.append((t, None))

    for test, cfg in plan:
        for rep in range(args.reps if not test.startswith("latency") else max(1, args.reps // 2)):
            order = muxes[:] if rep % 2 == 0 else muxes[::-1]
            for m in order:
                print(f"{test} rep {rep + 1} {m.name}", file=sys.stderr, flush=True)
                try:
                    if test == "dump":
                        r = run_dump(m)
                    elif test == "startup":
                        r = run_startup(m)
                    elif test == "idle":
                        r = run_idle(m, 10.0)
                    elif test == "latency":
                        r = run_latency(m, args.keys)
                    elif test == "latency-inline":
                        r = run_latency(m, args.keys, "echo-inline")
                    else:
                        r = run_flood(m, cfg)
                except Exception as e:  # keep going; record the failure
                    print(f"  FAILED: {e}", file=sys.stderr)
                    r = {"error": str(e)}
                results["runs"].setdefault(test, {}).setdefault(m.name, []).append(r)
                with open(args.out, "w") as f:
                    json.dump(results, f, indent=1)
    print(f"wrote {args.out}", file=sys.stderr)


if __name__ == "__main__":
    main()

#!/usr/bin/python3 -S
"""The program every multiplexer runs as its pane "shell" during a bench run.

It reads what to do from current.json next to this file, writes its own
timestamps (CLOCK_MONOTONIC, shared with the harness) to the result path, and
never prints the sentinel characters @ ^ % ~ in any payload.
"""
import json
import os
import random
import sys
import time
import tty

HERE = os.path.dirname(os.path.realpath(__file__))

# A multiplexer that runs `$SHELL -c cmd` for its own purposes gets a real shell.
if "-c" in sys.argv[1:]:
    os.execv("/bin/sh", ["/bin/sh", *sys.argv[1:]])

T_START = time.monotonic_ns()
CFG = json.load(open(os.path.join(HERE, "current.json")))
SENTINEL = b"@^%~@^%~"


def write_all(data: bytes) -> None:
    view = memoryview(data)
    while view:
        n = os.write(1, view)
        view = view[n:]


def save(result: dict) -> None:
    tmp = CFG["result"] + ".tmp"
    with open(tmp, "w") as f:
        json.dump(result, f)
    os.rename(tmp, CFG["result"])


WORDS = (
    "info warn debug request response handler queue worker cache miss hit "
    "path items users status latency bytes retry commit build target index "
    "src lib main test release module render frame pane window session"
).split()


def ascii_lines(rng, n_bytes, width):
    out, total = [], 0
    i = 0
    while total < n_bytes:
        words = " ".join(rng.choice(WORDS) for _ in range(rng.randint(4, 14)))
        line = (
            f"2026-12-08 10:{i // 6000 % 60:02d}:{i // 100 % 60:02d}.{i % 1000:03d} "
            f"{words} id={rng.randint(1, 99999)} dur={rng.randint(1, 999)}ms\r\n"
        ).encode()[: width + 2]
        if not line.endswith(b"\r\n"):
            line = line[:-2] + b"\r\n"
        out.append(line)
        total += len(line)
        i += 1
    return b"".join(out)


def sgr_lines(rng, n_bytes, width):
    out, total = [], 0
    while total < n_bytes:
        parts, vis = [], 0
        while vis < width - 20:
            w = rng.choice(WORDS)
            style = rng.choice(
                [f"\x1b[38;5;{rng.randint(1, 255)}m", "\x1b[1;32m", "\x1b[3;35m",
                 f"\x1b[38;2;{rng.randint(0, 255)};{rng.randint(0, 255)};{rng.randint(0, 255)}m",
                 "\x1b[4;36m", "\x1b[0m"]
            )
            parts.append(f"{style}{w}\x1b[0m ")
            vis += len(w) + 1
            if rng.random() < 0.15:
                break
        line = ("".join(parts) + "\r\n").encode()
        out.append(line)
        total += len(line)
    return b"".join(out)


UNI = list("漢字仮名交じり文章東京大阪한국어日本語中文字符") + list("éèàüößçñøåœ") + list(
    "─│┌┐└┘├┤┬┴┼═║╔╗╚╝"
) + ["🦀", "🚀", "✨", "📦", "🔥", "✅"]


def unicode_lines(rng, n_bytes, width):
    out, total = [], 0
    while total < n_bytes:
        cells, parts = 0, []
        target = rng.randint(20, width - 4)
        while cells < target:
            if rng.random() < 0.4:
                ch = rng.choice(UNI)
                w = 2 if (ord(ch[0]) > 0x1100 and not 0x2500 <= ord(ch[0]) <= 0x257F and ch not in "éèàüößçñøåœ") else 1
            else:
                ch = rng.choice("abcdefghijklmnopqrstuvwxyz ")
                w = 1
            parts.append(ch)
            cells += w
        line = ("".join(parts) + "\r\n").encode()
        out.append(line)
        total += len(line)
    return b"".join(out)


def fullscreen_frames(rng, frames, cols, rows):
    """A TUI redrawing its whole screen each frame: cursor moves + colour runs."""
    palette = [f"\x1b[38;5;{c}m" for c in range(16, 232, 7)]
    base = [("".join(rng.choice("abcdefghijklmnopqrstuvwxyz0123456789 .:-") for _ in range(cols)))
            for _ in range(rows)]
    out = [b"\x1b[?1049h\x1b[?25l"]
    for f in range(frames):
        buf = ["\x1b[H"]
        for r in range(rows):
            line = base[(r + f) % rows]
            shift = f % cols
            line = line[shift:] + line[:shift]
            col = palette[(r + f) % len(palette)]
            buf.append(f"\x1b[{r + 1};1H{col}{line[: cols // 2]}\x1b[0m{line[cols // 2:]}")
        out.append("".join(buf).encode())
    out.append(b"\x1b[0m\x1b[?25h\x1b[?1049l")
    return b"".join(out)


def build(mode, cols, rows):
    rng = random.Random(1234)
    if mode == "ascii":
        return ascii_lines(rng, CFG["bytes"], cols)
    if mode == "sgr":
        return sgr_lines(rng, CFG["bytes"], cols)
    if mode == "unicode":
        return unicode_lines(rng, CFG["bytes"], cols)
    if mode == "fullscreen":
        return fullscreen_frames(rng, CFG["frames"], cols, rows)
    return b""


def size():
    try:
        return os.get_terminal_size(1)
    except OSError:
        return 80, 24


def main() -> None:
    mode = CFG["mode"]
    tty.setraw(0)
    cols, rows = size()
    write_all(f"\x1b[0mMUXBENCH-READY {cols}x{rows}\r\n".encode())
    result = {"t_pane_start": T_START, "t_ready": time.monotonic_ns(), "cols": cols, "rows": rows}
    save(result)

    if mode == "echo-inline":
        # Typing at a prompt: each key rewrites one line in place, no scroll.
        n = 0
        while True:
            b = os.read(0, 64)
            if not b:
                return
            for _ in b:
                t = time.monotonic_ns()
                n += 1
                write_all(f"\x1b[12;1HE{n:06d} {t} {t % 9973:04d}\x1b[K".encode())
    elif mode == "echo":
        n = 0
        while True:
            b = os.read(0, 64)
            if not b:
                return
            for _ in b:
                t = time.monotonic_ns()
                n += 1
                write_all(f"\r\nE{n:06d} {t} {t % 9973:04d}".encode())
    elif mode != "idle":
        while os.read(0, 1) != b"p":
            pass
        cols, rows = size()
        payload = build(mode, cols, rows)
        result.update(cols=cols, rows=rows, payload_bytes=len(payload))
        write_all(f"MUXBENCH-ARMED {cols}x{rows}\r\n".encode())
        while os.read(0, 1) != b"g":
            pass
        t1 = time.monotonic_ns()
        write_all(payload)
        t2 = time.monotonic_ns()
        write_all(b"\x1b[0m\r\n" + SENTINEL + b"\r\n")
        result.update(t_go=t1, t_written=t2)
        save(result)
    while os.read(0, 64):
        pass


if __name__ == "__main__":
    main()

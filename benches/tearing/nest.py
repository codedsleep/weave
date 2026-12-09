#!/usr/bin/env python3
"""Does an outer wv ever put a half-painted frame of an inner wv on screen?

Runs wv inside wv, the inner one behind relay.py (an SSH stand-in), swaps the
inner panes back and forth and reads every frame the outer one paints. Unlike
tear.py nothing is modelled: the outer wv is the terminal, and what it paints
is what it showed. Counted: outer frames showing a torn inner frame, and outer
frames with the cursor somewhere the inner weave never left it.

usage: nest.py <outer wv> <inner wv> [--swaps N --gap-us N]
"""
import argparse, json, os, re, signal, subprocess, time

import pyte

from common import HERE, SYNC_OFF, SYNC_ON, drain, env_for, kill_sandbox, sandbox, spawn, torn

CURSOR = re.compile(rb"\x1b\[\?25[lh]")


def frames_of(stream):
    """Whole frames as wv wrote them: held ones as they are, and for a wv that
    does not hold, cut at the cursor show or hide every frame ends with."""
    if SYNC_ON in stream:
        return [frame + SYNC_OFF for frame in stream.split(SYNC_OFF) if frame]
    out, prev = [], 0
    for match in CURSOR.finditer(stream):
        out.append(stream[prev:match.end()])
        prev = match.end()
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("outer")
    ap.add_argument("inner")
    ap.add_argument("--cols", type=int, default=200)
    ap.add_argument("--rows", type=int, default=56)
    ap.add_argument("--swaps", type=int, default=10)
    ap.add_argument("--segment", type=int, default=1448, help="bytes per piece")
    ap.add_argument("--gap-us", type=int, default=300, help="time between pieces")
    args = ap.parse_args()

    outer_sb, inner_sb = sandbox("outer"), sandbox("inner")
    inner_env = env_for(inner_sb, FILL_CURSOR="1")
    outer_env = env_for(
        outer_sb,
        SHELL=os.path.join(HERE, "relay.py"),
        RELAY_BIN=args.inner,
        RELAY_ENV=json.dumps(inner_env),
        RELAY_SEGMENT=str(args.segment),
        RELAY_GAP_US=str(args.gap_us),
    )
    pid, fd = spawn([args.outer, "--session", "outer"], outer_env, args.cols, args.rows)

    def inner(*command):
        # The inner session is the only one on its runtime dir.
        subprocess.run([args.inner, "exec", *command], env=inner_env, check=True,
                       stdout=subprocess.DEVNULL, timeout=10)

    screen = pyte.Screen(args.cols, args.rows)
    stream = pyte.ByteStream(screen)
    try:
        stream.feed(b"".join(drain(fd, 1.0)))
        inner("split-window", "-h")
        stream.feed(b"".join(drain(fd, 1.0)))

        # Inside both weaves' borders and above both their status bars.
        content = range(3, args.rows - 5)
        assert not torn(screen, content, args.cols), "the inner split did not settle"
        cursor_row = screen.cursor.y

        total = tears = strays = 0
        for n in range(args.swaps):
            inner("move-left" if n % 2 == 0 else "move-right")
            for frame in frames_of(b"".join(drain(fd, 0.5, first=2.0))):
                stream.feed(frame)
                total += 1
                tears += torn(screen, content, args.cols)
                strays += not screen.cursor.hidden and screen.cursor.y != cursor_row

        print(f"{args.swaps} inner swaps, {args.segment} B every {args.gap_us} us: "
              f"{total} outer frames, {tears} showing a torn inner frame, "
              f"{strays} with a stray cursor")
    finally:
        os.kill(pid, signal.SIGHUP)
        time.sleep(0.3)
        kill_sandbox(outer_sb)
        kill_sandbox(inner_sb)


main()

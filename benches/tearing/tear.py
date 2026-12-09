#!/usr/bin/env python3
"""What could a terminal put on screen while wv swaps two panes?

Acts as wv's terminal and reads its pty the moment anything is readable. A
frame arrives in several reads, and each read is a point at which a real
terminal may draw. Two terminals are modelled, both drawing after every read:
one that has never heard of synchronized output (mode 2026) and one that
honours it and so draws nothing while a frame is open. For each, counted:
frames drawn torn, and frames drawn with the cursor somewhere it is not.

usage: tear.py <wv binary> [--cols N --rows N --swaps N]
"""
import argparse, os, signal, time

import pyte

from common import SYNC_OFF, SYNC_ON, drain, env_for, kill_sandbox, sandbox, spawn, torn


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary")
    ap.add_argument("--cols", type=int, default=220)
    ap.add_argument("--rows", type=int, default=60)
    ap.add_argument("--swaps", type=int, default=10)
    args = ap.parse_args()

    sb = sandbox("direct")
    pid, fd = spawn([args.binary, "--session", "tearing"], env_for(sb, FILL_CURSOR="1"),
                    args.cols, args.rows)
    screen = pyte.Screen(args.cols, args.rows)
    stream = pyte.ByteStream(screen)
    try:
        for chunk in drain(fd, 0.8):
            stream.feed(chunk)
        os.write(fd, b"\x1bv")  # Alt+v: a second pane beside the first
        for chunk in drain(fd, 0.8):
            stream.feed(chunk)

        # Between the top border and the bottom one, above the status bar.
        content = range(1, args.rows - 2)
        assert not torn(screen, content, args.cols), "the split did not settle"
        cursor_row = screen.cursor.y

        reads = 0
        tears = {"plain": 0, "sync": 0}
        strays = {"plain": 0, "sync": 0}
        seen = b""
        for n in range(args.swaps):
            os.write(fd, b"\x1bH" if n % 2 == 0 else b"\x1bL")  # Alt+Shift+h / l
            for chunk in drain(fd, 0.5, first=1.5):
                reads += 1
                stream.feed(chunk)
                seen = (seen + chunk)[-65536:]
                open_frame = seen.rfind(SYNC_ON) > seen.rfind(SYNC_OFF)
                is_torn = torn(screen, content, args.cols)
                is_stray = not screen.cursor.hidden and screen.cursor.y != cursor_row
                for model in ("plain", "sync"):
                    if model == "sync" and open_frame:
                        continue
                    tears[model] += is_torn
                    strays[model] += is_stray

        print(f"{args.swaps} swaps at {args.cols}x{args.rows}, {reads} reads")
        print(f"  terminal without mode 2026: {tears['plain']} torn frames, "
              f"{strays['plain']} stray cursors")
        print(f"  terminal with mode 2026:    {tears['sync']} torn frames, "
              f"{strays['sync']} stray cursors")
    finally:
        os.kill(pid, signal.SIGHUP)
        time.sleep(0.3)
        kill_sandbox(sb)


main()

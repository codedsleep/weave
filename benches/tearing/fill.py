#!/usr/bin/env python3
"""A pane that fills itself with one letter on one colour, and refills on resize.

The first pane of a session is A, the next B. With FILL_CURSOR=1 the cursor is
left showing on the pane's third row, where it should then always be found.
"""
import fcntl, os, signal, sys

d = os.environ["FILL_DIR"]
with open(os.path.join(d, "counter"), "a+") as f:
    fcntl.flock(f, fcntl.LOCK_EX)
    f.seek(0)
    n = len(f.read())
    f.write("x")
letter = chr(ord("A") + n)
bg = [41, 44, 42, 45, 46, 43][n % 6]
show_cursor = os.environ.get("FILL_CURSOR") == "1"


def paint(*_):
    cols, rows = os.get_terminal_size()
    out = ["\x1b[?7l"]
    out.append("\x1b[?25h" if show_cursor else "\x1b[?25l")
    for r in range(rows):
        out.append(f"\x1b[{r + 1};1H\x1b[{bg};97m{letter * cols}")
    out.append("\x1b[0m\x1b[3;5H")
    sys.stdout.write("".join(out))
    sys.stdout.flush()


signal.signal(signal.SIGWINCH, paint)
paint()
while True:
    signal.pause()

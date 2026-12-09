#!/usr/bin/env python3
"""A pane program that runs an inner wv and hands its output on in pieces.

Stands in for an SSH connection: the inner weave's frames reach the outer one
a TCP segment at a time, with a little time between segments.
"""
import fcntl, json, os, pty, select, signal, sys, termios, time, tty

binary = os.environ["RELAY_BIN"]
env = json.loads(os.environ["RELAY_ENV"])
segment = int(os.environ.get("RELAY_SEGMENT", "1448"))
gap = int(os.environ.get("RELAY_GAP_US", "300")) / 1e6


def size():
    return fcntl.ioctl(0, termios.TIOCGWINSZ, b"\0" * 8)


pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary, "--session", "inner"], env)
fcntl.ioctl(fd, termios.TIOCSWINSZ, size())
signal.signal(signal.SIGWINCH, lambda *_: fcntl.ioctl(fd, termios.TIOCSWINSZ, size()))
tty.setraw(0)
while True:
    try:
        ready, _, _ = select.select([0, fd], [], [])
    except InterruptedError:
        continue
    if 0 in ready:
        os.write(fd, os.read(0, 65536))
    if fd in ready:
        try:
            data = os.read(fd, 1 << 20)
        except OSError:
            break
        if not data:
            break
        for start in range(0, len(data), segment):
            os.write(1, data[start:start + segment])
            if len(data) > segment:
                time.sleep(gap)

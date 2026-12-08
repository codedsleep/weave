# wv vs tmux, zellij and herdr

Measured on 2026-12-08 with the harness in
[`benches/multiplexers`](../benches/multiplexers/README.md). That README
covers the method, the setup and how to rerun these. Raw samples are in
[`benches/multiplexers/results`](../benches/multiplexers/results).

| | Version |
|---|---|
| wv | 0.2.0 (`b69f0de`) |
| tmux | 3.8 (Fedora package) |
| zellij | 0.46.1 (release musl binary) |
| herdr | 0.9.5 (release binary) |

The machine was an i9-13900KF running Fedora 44 (kernel 7.2.15). The harness
and every multiplexer were pinned to the P-cores (`--cpus 0-15`). The outer
terminal was 200×50 with `TERM=xterm-256color`. Each multiplexer ran with its
default configuration in a fresh sandboxed HOME, with first-run screens and
update checks off. Startup, idle and the floods are 8 cold sessions each.
Latency is 4 sessions of 300 keystrokes each, per variant. The multiplexer order alternated
between repetitions.

## Summary

- **Floods:** wv is the fastest of the four at every kind of output. It drew
  64 MiB of log text 8× faster than tmux and 1.7× faster than zellij. On
  CJK/emoji-heavy text it was 40× faster than tmux and 3–4× faster than zellij
  and herdr. It also used the least multiplexer CPU in every flood.
- **Startup:** wv and tmux tie at about 25 ms, more than 10× faster than zellij
  and herdr (about 300 ms).
- **Memory:** wv and tmux are about 4 MB. herdr is about 25 MB and zellij
  about 51 MB.
- **Keystroke latency:** this is where wv trails tmux. Typing in place, wv
  takes 1.24 ms from key to screen against tmux's 0.66 ms, with herdr at
  1.33 ms and zellij at 1.75 ms. When every key scrolls the pane, wv takes
  2.07 ms and tmux still 0.63 ms, while herdr rises to 8 ms and zellij to
  19 ms. All of wv's numbers are far below a 60 Hz frame (16.7 ms).
- **Idle CPU:** wv uses 0.55%, the most of the four. Its 160 fps frame timer
  keeps firing with nothing animating. tmux sits at 0%.

## Startup

Cold server, from the client's launch until the pane's first line is on screen.
"Pane spawned" is when the pane's program started.

| | median | min | max | pane spawned |
|---|---:|---:|---:|---:|
| **wv** | **24.3 ms** | 22.0 | 27.3 | 13.3 ms |
| tmux | 25.8 ms | 23.1 | 28.9 | 24.1 ms |
| zellij | 294.9 ms | 283.1 | 349.1 | 283.2 ms |
| herdr | 324.7 ms | 313.2 | 336.2 | 19.3 ms |

herdr starts the pane at once, but its first frame comes about 300 ms later.
zellij waits about 280 ms before starting the pane at all.

## Idle

One pane with nothing printing, measured over 10 s. PSS covers the client and
the server.

| | CPU | bytes/s to terminal | PSS |
|---|---:|---:|---:|
| wv | 0.55% | 0 | 4.1 MB |
| **tmux** | **0.00%** | 0 | **3.9 MB** |
| zellij | 0.20% | 12 | 50.9 MB |
| herdr | 0.30% | 0 | 24.9 MB |

## Keystroke latency

The time from a key written to the outer pty until its echo is on screen.
Each run pools 1,200 samples. The input leg ends when the pane's program reads
the key. The output leg runs from the pane writing the echo to the echo being
on screen.

**Echo on a new line.** Once the pane is full, every key scrolls it.

| | p50 | p90 | p99 | max | input leg p50 | output leg p50 |
|---|---:|---:|---:|---:|---:|---:|
| wv | 2.07 ms | 2.37 | 2.59 | 3.10 | 0.43 | 1.65 |
| **tmux** | **0.63 ms** | 0.90 | 0.96 | 1.03 | 0.31 | 0.33 |
| zellij | 19.17 ms | 22.22 | 23.71 | 25.76 | 0.68 | 18.53 |
| herdr | 8.11 ms | 8.56 | 8.84 | 10.51 | 0.72 | 7.42 |

**Echo rewrites one line in place**, as typing at a prompt does.

| | p50 | p90 | p99 | max | input leg p50 | output leg p50 |
|---|---:|---:|---:|---:|---:|---:|
| wv | 1.24 ms | 1.54 | 1.76 | 1.90 | 0.41 | 0.84 |
| **tmux** | **0.66 ms** | 0.89 | 0.95 | 1.08 | 0.33 | 0.34 |
| zellij | 1.75 ms | 2.14 | 2.45 | 3.13 | 0.65 | 1.09 |
| herdr | 1.33 ms | 1.64 | 1.81 | 2.04 | 0.70 | 0.64 |

Scrolling is what separates the four. tmux sends the terminal one scroll
command and costs the same either way. wv marks every row dirty, so it re-reads
the whole grid from the emulator, diffs it and repaints it, which adds about
0.8 ms. herdr adds about 7 ms and zellij about 17 ms.

## Floods

The pane writes a 64 MiB payload as fast as the multiplexer will take it.
**End to end** is the time until the payload's final line is on screen. tmux
sends every byte on to the terminal. wv, zellij and herdr draw only the frames
there is time for.

### Log lines (plain ASCII)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.116 s** | 554 | 0.14 MiB | 0.19 s | 4.2 MB |
| tmux | 0.916 s | 70 | 66.55 MiB | 0.91 s | 5.5 MB |
| zellij | 0.197 s | 325 | 0.21 MiB | 0.40 s | 67.8 MB |
| herdr | 0.323 s | 198 | 0.21 MiB | 0.38 s | 34.5 MB |

### Coloured (SGR on every word: 256-colour, truecolour, bold, italic, underline)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.429 s** | 149 | 0.71 MiB | 0.50 s | 4.3 MB |
| tmux | 2.985 s | 21 | 65.39 MiB | 2.98 s | 5.4 MB |
| zellij | 0.642 s | 100 | 1.10 MiB | 0.83 s | 57.9 MB |
| herdr | 1.281 s | 50 | 0.87 MiB | 1.40 s | 34.3 MB |

### Unicode (CJK, Hangul, emoji, box drawing, accented Latin)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.197 s** | 324 | 0.68 MiB | 0.28 s | 4.2 MB |
| tmux | 7.854 s | 8 | 67.75 MiB | 7.83 s | 7.5 MB |
| zellij | 0.800 s | 80 | 0.95 MiB | 1.00 s | 65.1 MB |
| herdr | 0.616 s | 104 | 1.00 MiB | 0.71 s | 34.7 MB |

### Full-screen TUI (3,000 full redraws on the alternate screen)

Each frame is cursor moves plus colour runs over the whole pane. The payload
scales with the pane: about 29.5 MiB at wv's 198×47.

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.065 s** | 451 | 0.11 MiB | 0.11 s | 4.2 MB |
| tmux | 0.434 s | 71 | 31.27 MiB | 0.42 s | 3.9 MB |
| zellij | 0.081 s | 374 | 0.12 MiB | 0.17 s | 51.1 MB |
| herdr | 0.171 s | 159 | 0.24 MiB | 0.23 s | 25.7 MB |

## Caveats

- **Fast outer terminal.** The harness reads output the moment it arrives. A
  real terminal emulator is slower, which hurts tmux (it forwards every byte)
  more than the frame-dropping multiplexers.
- **Pane sizes differ.** They depend on each multiplexer's chrome: wv 198×47,
  tmux 200×49, zellij 200×48, herdr 173×49 (its sidebar).
- **Scrollback.** wv keeps none, so its memory does not grow with output. tmux
  keeps 2,000 lines and zellij keeps 10,000.
- **Scope.** One pane and one client per session. There are no splits, no
  typing under load, and nothing over SSH.

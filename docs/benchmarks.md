# wv vs tmux, zellij and herdr

Measured on 2026-12-08 with the harness in
[`benches/multiplexers`](../benches/multiplexers/README.md). That README
covers the method, the setup and how to rerun these. Raw samples are in
[`benches/multiplexers/results`](../benches/multiplexers/results), one folder
per wv version.

| | Version |
|---|---|
| wv | 0.2.1 (`fb00be7`, release binary) |
| tmux | 3.8 (Fedora package) |
| zellij | 0.46.1 (release musl binary) |
| herdr | 0.9.5 (release binary) |

The machine was an i9-13900KF running Fedora 44 (kernel 7.2.15). The harness
and every multiplexer were pinned to the P-cores (`--cpus 0-15`). The outer
terminal was 200×50 with `TERM=xterm-256color`. Each multiplexer ran with its
default configuration in a fresh sandboxed HOME, with first-run screens and
update checks off. Startup, idle and the floods are 8 cold sessions each.
Latency is 4 sessions of 300 keystrokes each, per variant. The multiplexer
order alternated between repetitions. Every test ran in one pass.

## Summary

- **Floods:** wv is the fastest of the four at every kind of output. It drew
  64 MiB of log text 8× faster than tmux and 1.7× faster than zellij. On
  CJK/emoji-heavy text it was 40× faster than tmux and 3–4× faster than zellij
  and herdr. It also used the least multiplexer CPU in every flood.
- **Startup:** wv and tmux tie at about 25 ms, more than 10× faster than zellij
  and herdr (about 300 ms).
- **Memory:** wv is about 5 MB and tmux about 4 MB. herdr is about 25 MB and
  zellij about 51 MB.
- **Keystroke latency:** tmux is still the fastest, but wv is now second in
  both tests. Typing in place, wv takes 1.01 ms from key to screen against
  tmux's 0.63 ms, herdr's 1.34 ms and zellij's 1.79 ms. When every key
  scrolls the pane, wv takes 1.31 ms and tmux 0.67 ms, while herdr rises to
  8 ms and zellij to 19 ms. All of these except zellij's scrolling are well
  under a 60 Hz frame (16.7 ms).
- **Idle CPU:** wv and tmux both measure 0.00%, which is below the harness's
  0.1% resolution. zellij uses 0.10% and herdr 0.25%.

## Changes since v0.2.0

v0.2.1 changed only latency and idle cost: PR #54 handled keystrokes faster
and PR #55 stopped the frame timer when nothing is due. The tmux, zellij and
herdr numbers stayed within a few percent of the v0.2.0 run, so the machine
was in the same state for both.

| wv | v0.2.0 | v0.2.1 |
|---|---:|---:|
| Latency, scrolling, p50 | 2.07 ms | **1.31 ms** |
| Latency, scrolling, p99 | 2.59 ms | **1.73 ms** |
| Latency, in place, p50 | 1.24 ms | **1.01 ms** |
| Latency, in place, p99 | 1.76 ms | **1.42 ms** |
| Idle CPU | 0.55% | **0.00%** |
| Idle PSS | **4.1 MB** | 4.9 MB |
| Startup | 24.3 ms | 23.5 ms |
| Floods | | unchanged |

The extra 0.8 MB is most likely the copy of each pane's cells that #54 keeps,
so that a frame does not have to read every cell back from the emulator.

## Startup

Cold server, from the client's launch until the pane's first line is on screen.
"Pane spawned" is when the pane's program started.

| | median | min | max | pane spawned |
|---|---:|---:|---:|---:|
| **wv** | **23.5 ms** | 22.0 | 28.0 | 11.6 ms |
| tmux | 26.7 ms | 21.1 | 42.2 | 25.1 ms |
| zellij | 301.7 ms | 289.2 | 321.7 | 290.8 ms |
| herdr | 322.8 ms | 313.2 | 328.1 | 15.4 ms |

herdr starts the pane at once, but its first frame comes about 300 ms later.
zellij waits about 290 ms before starting the pane at all.

## Idle

One pane with nothing printing, measured over 10 s. PSS covers the client and
the server. The CPU column has 0.1% resolution.

| | CPU | bytes/s to terminal | PSS |
|---|---:|---:|---:|
| **wv** | **0.00%** | 0 | 4.9 MB |
| **tmux** | **0.00%** | 0 | **3.9 MB** |
| zellij | 0.10% | 12 | 50.8 MB |
| herdr | 0.25% | 0 | 24.9 MB |

## Keystroke latency

The time from a key written to the outer pty until its echo is on screen.
Each run pools 1,200 samples. The input leg ends when the pane's program reads
the key. The output leg runs from the pane writing the echo to the echo being
on screen.

**Echo on a new line.** Once the pane is full, every key scrolls it.

| | p50 | p90 | p99 | max | input leg p50 | output leg p50 |
|---|---:|---:|---:|---:|---:|---:|
| wv | 1.31 ms | 1.59 | 1.73 | 1.86 | 0.46 | 0.85 |
| **tmux** | **0.67 ms** | 0.92 | 1.00 | 1.05 | 0.33 | 0.34 |
| zellij | 19.39 ms | 22.52 | 24.49 | 26.24 | 0.70 | 18.75 |
| herdr | 8.26 ms | 8.67 | 8.94 | 9.22 | 0.79 | 7.49 |

**Echo rewrites one line in place**, as typing at a prompt does.

| | p50 | p90 | p99 | max | input leg p50 | output leg p50 |
|---|---:|---:|---:|---:|---:|---:|
| wv | 1.01 ms | 1.29 | 1.42 | 1.70 | 0.43 | 0.58 |
| **tmux** | **0.63 ms** | 0.89 | 0.96 | 1.07 | 0.31 | 0.33 |
| zellij | 1.79 ms | 2.18 | 2.47 | 3.18 | 0.68 | 1.11 |
| herdr | 1.34 ms | 1.70 | 1.92 | 1.99 | 0.69 | 0.65 |

Scrolling is what separates the four. tmux sends the terminal one scroll
command and costs the same either way. wv redraws the rows that moved instead
of asking the terminal to scroll them, which adds about 0.3 ms. herdr adds
about 7 ms and zellij about 17 ms. Most of wv's remaining gap to tmux is in
the output leg (0.58 ms against 0.33 ms in place), the hop from the server
through the client to the terminal.

## Floods

The pane writes a 64 MiB payload as fast as the multiplexer will take it.
**End to end** is the time until the payload's final line is on screen. tmux
sends every byte on to the terminal. wv, zellij and herdr draw only the frames
there is time for.

### Log lines (plain ASCII)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.115 s** | 558 | 0.14 MiB | 0.20 s | 5.0 MB |
| tmux | 0.928 s | 69 | 66.55 MiB | 0.92 s | 5.5 MB |
| zellij | 0.198 s | 324 | 0.21 MiB | 0.39 s | 67.8 MB |
| herdr | 0.322 s | 199 | 0.25 MiB | 0.37 s | 34.6 MB |

### Coloured (SGR on every word: 256-colour, truecolour, bold, italic, underline)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.423 s** | 151 | 0.70 MiB | 0.49 s | 5.1 MB |
| tmux | 2.996 s | 21 | 65.39 MiB | 2.98 s | 5.4 MB |
| zellij | 0.643 s | 99 | 1.10 MiB | 0.83 s | 57.8 MB |
| herdr | 1.284 s | 50 | 0.88 MiB | 1.42 s | 34.3 MB |

### Unicode (CJK, Hangul, emoji, box drawing, accented Latin)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.196 s** | 326 | 0.68 MiB | 0.27 s | 5.0 MB |
| tmux | 7.818 s | 8 | 67.75 MiB | 7.80 s | 7.5 MB |
| zellij | 0.803 s | 80 | 0.96 MiB | 1.02 s | 65.1 MB |
| herdr | 0.612 s | 105 | 1.09 MiB | 0.71 s | 34.8 MB |

### Full-screen TUI (3,000 full redraws on the alternate screen)

Each frame is cursor moves plus colour runs over the whole pane. The payload
scales with the pane: about 29.5 MiB at wv's 198×47.

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.066 s** | 447 | 0.11 MiB | 0.11 s | 5.0 MB |
| tmux | 0.437 s | 71 | 31.27 MiB | 0.43 s | 3.9 MB |
| zellij | 0.086 s | 354 | 0.12 MiB | 0.18 s | 51.1 MB |
| herdr | 0.172 s | 158 | 0.22 MiB | 0.24 s | 25.6 MB |

## Caveats

- **Fast outer terminal.** The harness reads output the moment it arrives. A
  real terminal emulator is slower, which hurts tmux (it forwards every byte)
  more than the frame-dropping multiplexers.
- **Pane sizes differ.** They depend on each multiplexer's chrome: wv 198×47,
  tmux 200×49, zellij 200×48, herdr 173×49 (its sidebar).
- **Scrollback.** wv keeps none, so its memory does not grow with output. tmux
  keeps 2,000 lines and zellij keeps 10,000.
- **Machine state.** This desktop switches between a warm state and an
  idle-cold one, and latency differs between them: tmux in place measures
  about 0.25 ms warm and 0.6 ms cold. Both runs here were cold. Compare
  latency only within one run, or between runs whose tmux numbers agree.
- **Scope.** One pane and one client per session. There are no splits, no
  typing under load, and nothing over SSH.

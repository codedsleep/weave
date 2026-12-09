# wv vs tmux, zellij and herdr

Measured on 2026-12-09 with the harness in
[`benches/multiplexers`](../benches/multiplexers/README.md). That README
covers the method, the setup and how to rerun these. Raw samples are in
[`benches/multiplexers/results`](../benches/multiplexers/results), one folder
per wv version.

| | Version |
|---|---|
| wv | 0.2.2 (`e799e49`, release binary) |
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
- **Keystroke latency:** tmux is still the fastest, and wv is still second in
  both tests. Typing in place, wv takes 1.04 ms from key to screen against
  tmux's 0.68 ms, herdr's 1.46 ms and zellij's 1.86 ms. When every key
  scrolls the pane, wv takes 1.30 ms and tmux 0.67 ms, while herdr rises to
  8 ms and zellij to 20 ms. All of these except zellij's scrolling are well
  under a 60 Hz frame (16.7 ms).
- **Idle CPU:** wv and tmux both measure 0.00%, which is below the harness's
  0.1% resolution. zellij uses 0.15% and herdr 0.30%.

## Changes since v0.2.1

v0.2.2 fixed the flash when a pane is moved (PR #56). wv now sends each frame
inside a synchronized-output block (mode 2026), so the terminal shows it whole
or not at all. It also holds a pane's last frame while the program in it is
painting a synchronized frame of its own. Neither changes anything measurable
here: every wv number is within run-to-run noise of v0.2.1. The tmux, zellij
and herdr numbers also agree with the last run, so the machine was in the
same state for both.

| wv | v0.2.0 | v0.2.1 | v0.2.2 |
|---|---:|---:|---:|
| Latency, scrolling, p50 | 2.07 ms | 1.31 ms | 1.30 ms |
| Latency, scrolling, p99 | 2.59 ms | 1.73 ms | 1.73 ms |
| Latency, in place, p50 | 1.24 ms | 1.01 ms | 1.04 ms |
| Latency, in place, p99 | 1.76 ms | 1.42 ms | 1.43 ms |
| Idle CPU | 0.55% | 0.00% | 0.00% |
| Idle PSS | 4.1 MB | 4.9 MB | 4.9 MB |
| Startup | 24.3 ms | 23.5 ms | 24.8 ms |
| 64 MiB log flood | 0.116 s | 0.115 s | 0.109 s |
| 64 MiB CJK/emoji flood | 0.197 s | 0.196 s | 0.192 s |

v0.2.1's gains came from PR #54, which handled keystrokes faster, and PR #55,
which stopped the frame timer when nothing is due. The extra 0.8 MB of PSS
since v0.2.0 is most likely the copy of each pane's cells that #54 keeps, so
that a frame does not have to read every cell back from the emulator. The
synchronized-output markers add 16 bytes per frame, too few to show in the
bytes-sent columns.

## Startup

Cold server, from the client's launch until the pane's first line is on screen.
"Pane spawned" is when the pane's program started.

| | median | min | max | pane spawned |
|---|---:|---:|---:|---:|
| **wv** | **24.8 ms** | 22.1 | 29.9 | 14.4 ms |
| tmux | 26.8 ms | 19.2 | 35.6 | 25.2 ms |
| zellij | 308.0 ms | 284.7 | 337.1 | 297.5 ms |
| herdr | 325.9 ms | 315.9 | 334.5 | 17.8 ms |

herdr starts the pane at once, but its first frame comes about 300 ms later.
zellij waits about 290 ms before starting the pane at all.

## Idle

One pane with nothing printing, measured over 10 s. PSS covers the client and
the server. The CPU column has 0.1% resolution.

| | CPU | bytes/s to terminal | PSS |
|---|---:|---:|---:|
| **wv** | **0.00%** | 0 | 4.9 MB |
| **tmux** | **0.00%** | 0 | **3.9 MB** |
| zellij | 0.15% | 12 | 50.7 MB |
| herdr | 0.30% | 0 | 24.9 MB |

## Keystroke latency

The time from a key written to the outer pty until its echo is on screen.
Each run pools 1,200 samples. The input leg ends when the pane's program reads
the key. The output leg runs from the pane writing the echo to the echo being
on screen.

**Echo on a new line.** Once the pane is full, every key scrolls it.

| | p50 | p90 | p99 | max | input leg p50 | output leg p50 |
|---|---:|---:|---:|---:|---:|---:|
| wv | 1.30 ms | 1.58 | 1.73 | 1.84 | 0.45 | 0.84 |
| **tmux** | **0.67 ms** | 0.91 | 1.00 | 1.09 | 0.33 | 0.35 |
| zellij | 19.70 ms | 22.55 | 24.36 | 26.89 | 0.75 | 18.99 |
| herdr | 8.25 ms | 8.66 | 9.10 | 9.66 | 0.79 | 7.48 |

**Echo rewrites one line in place**, as typing at a prompt does.

| | p50 | p90 | p99 | max | input leg p50 | output leg p50 |
|---|---:|---:|---:|---:|---:|---:|
| wv | 1.04 ms | 1.29 | 1.43 | 1.61 | 0.44 | 0.59 |
| **tmux** | **0.68 ms** | 0.90 | 1.04 | 1.18 | 0.34 | 0.34 |
| zellij | 1.86 ms | 2.24 | 2.47 | 3.34 | 0.70 | 1.16 |
| herdr | 1.46 ms | 1.78 | 2.00 | 2.21 | 0.76 | 0.70 |

Scrolling is what separates the four. tmux sends the terminal one scroll
command and costs the same either way. wv redraws the rows that moved instead
of asking the terminal to scroll them, which adds about 0.3 ms. herdr adds
about 7 ms and zellij about 18 ms. Most of wv's remaining gap to tmux is in
the output leg (0.59 ms against 0.34 ms in place), the hop from the server
through the client to the terminal.

## Floods

The pane writes a 64 MiB payload as fast as the multiplexer will take it.
**End to end** is the time until the payload's final line is on screen. tmux
sends every byte on to the terminal. wv, zellij and herdr draw only the frames
there is time for.

### Log lines (plain ASCII)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.109 s** | 586 | 0.13 MiB | 0.19 s | 5.0 MB |
| tmux | 0.923 s | 69 | 66.55 MiB | 0.92 s | 5.5 MB |
| zellij | 0.190 s | 337 | 0.21 MiB | 0.36 s | 67.7 MB |
| herdr | 0.323 s | 198 | 0.25 MiB | 0.38 s | 34.6 MB |

### Coloured (SGR on every word: 256-colour, truecolour, bold, italic, underline)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.424 s** | 151 | 0.71 MiB | 0.49 s | 5.1 MB |
| tmux | 2.997 s | 21 | 65.39 MiB | 2.99 s | 5.4 MB |
| zellij | 0.646 s | 99 | 1.10 MiB | 0.85 s | 57.8 MB |
| herdr | 1.277 s | 50 | 0.90 MiB | 1.41 s | 34.4 MB |

### Unicode (CJK, Hangul, emoji, box drawing, accented Latin)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.192 s** | 334 | 0.66 MiB | 0.27 s | 5.0 MB |
| tmux | 7.784 s | 8 | 67.75 MiB | 7.77 s | 7.5 MB |
| zellij | 0.802 s | 80 | 0.96 MiB | 1.00 s | 65.1 MB |
| herdr | 0.614 s | 104 | 1.04 MiB | 0.71 s | 34.8 MB |

### Full-screen TUI (3,000 full redraws on the alternate screen)

Each frame is cursor moves plus colour runs over the whole pane. The payload
scales with the pane: about 29.5 MiB at wv's 198×47.

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.060 s** | 493 | 0.10 MiB | 0.10 s | 5.0 MB |
| tmux | 0.438 s | 71 | 31.27 MiB | 0.43 s | 3.9 MB |
| zellij | 0.084 s | 362 | 0.12 MiB | 0.18 s | 51.1 MB |
| herdr | 0.172 s | 158 | 0.23 MiB | 0.24 s | 25.7 MB |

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
  about 0.25 ms warm and 0.6 ms cold. The v0.2.0, v0.2.1 and v0.2.2 runs
  were all cold. Compare
  latency only within one run, or between runs whose tmux numbers agree.
- **Scope.** One pane and one client per session. There are no splits, no
  typing under load, and nothing over SSH.

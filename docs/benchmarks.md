# wv vs tmux, zellij and herdr

We ran the [multiplexer harness](../benches/multiplexers/README.md) on
2026-12-15. The [raw samples for v0.2.3](../benches/multiplexers/results/v0.2.3/2026-12-15.json)
are stored alongside [earlier runs](../benches/multiplexers/results).

| | Version |
|---|---|
| wv | 0.2.3 (`aeb8cb6`, release musl binary) |
| tmux | 3.8 (Fedora package) |
| zellij | 0.46.1 (release musl binary) |
| herdr | 0.9.5 (release binary) |

The machine was an i9-13900KF running Fedora 44 (kernel 7.3.8). The harness
and every multiplexer were pinned to the P-cores (`--cpus 0-15`). The outer
terminal was 200×50 with `TERM=xterm-256color`. Each multiplexer ran with its
default configuration in a fresh sandboxed HOME, with first-run screens and
update checks off. The harness ran eight cold sessions per multiplexer for
startup, idle and each flood. For each latency test it collected four
complete sessions of 300 keystrokes. The order of multiplexers reversed
after each repetition. Tables report medians unless otherwise stated.

## Summary

- **Keystroke latency.** In completed sessions, wv had the lowest median
  latency both typing in place (0.57 ms) and scrolling (0.61 ms). tmux
  followed at 0.73 ms and 0.79 ms. Two wv scrolling sessions timed out
  and were [rerun](#keystroke-latency).
- **Floods.** wv finished all four workloads fastest and used the least
  multiplexer CPU time in each. For 64 MiB of Unicode text, wv took 0.201 s,
  herdr 0.615 s, zellij 0.806 s and tmux 7.803 s.
- **Startup.** wv and tmux both took about 24 ms to show the first line.
  herdr took 85 ms and zellij 313 ms.
- **Idle cost.** wv and tmux both measured 0.00% CPU. tmux used the least
  memory at 3.9 MiB, followed by wv at 6.4 MiB, herdr at 24.8 MiB and
  zellij at 50.9 MiB.

## Changes since v0.2.2

In v0.2.3 (PR #57), the server can write directly to the terminal on Linux.
wv also reuses unchanged rows and can scroll a full-width pane with a
terminal command. During a burst of typing, the Linux client and server
wake about once per millisecond until input stops for 80 ms.

| wv | v0.2.0 | v0.2.1 | v0.2.2 | v0.2.3 |
|---|---:|---:|---:|---:|
| Latency, scrolling, p50 | 2.07 ms | 1.31 ms | 1.30 ms | 0.61 ms |
| Latency, scrolling, p99 | 2.59 ms | 1.73 ms | 1.73 ms | 0.95 ms |
| Latency, in place, p50 | 1.24 ms | 1.01 ms | 1.04 ms | 0.57 ms |
| Latency, in place, p99 | 1.76 ms | 1.42 ms | 1.43 ms | 0.93 ms |
| Idle CPU | 0.55% | 0.00% | 0.00% | 0.00% |
| Idle PSS | 4.1 MiB | 4.9 MiB | 4.9 MiB | 6.4 MiB |
| Startup | 24.3 ms | 23.5 ms | 24.8 ms | 24.0 ms |
| 64 MiB log flood | 0.116 s | 0.115 s | 0.109 s | 0.119 s |
| 64 MiB CJK/emoji flood | 0.197 s | 0.196 s | 0.192 s | 0.201 s |

Compared with the v0.2.2 run, wv's median latency fell by 45% in place and
53% when scrolling. Idle memory rose by 1.5 MiB. The [kernel also changed](#caveats)
between runs, so the comparison cannot isolate the effect of PR #57.

## Startup

Cold server, from the client's launch until the pane's first line is on screen.
"Pane spawned" is when the pane's program started.

| | median | min | max | pane spawned |
|---|---:|---:|---:|---:|
| **wv** | **24.0 ms** | 22.4 | 27.9 | 12.3 ms |
| tmux | 24.5 ms | 23.8 | 27.6 | 22.8 ms |
| zellij | 312.9 ms | 294.0 | 326.4 | 301.5 ms |
| herdr | 85.0 ms | 79.0 | 97.5 | 17.5 ms |

wv and tmux had overlapping startup times. herdr started its pane in 17.5 ms
and showed the first line at 85.0 ms, down from 325.9 ms in the previous run
with the same herdr version. zellij took about 300 ms to start the pane.

## Idle

One quiet pane measured for 10 s. Proportional set size (PSS) covers the
client and server together. One CPU tick over 10 s is 0.1% of one core.
The harness recorded no CPU ticks for wv or tmux in any of the eight runs.

| | CPU | bytes/s to terminal | PSS |
|---|---:|---:|---:|
| **wv** | **0.00%** | 0 | 6.4 MiB |
| **tmux** | **0.00%** | 0 | **3.9 MiB** |
| zellij | 0.20% | 12 | 50.9 MiB |
| herdr | 0.40% | 0 | 24.8 MiB |

## Keystroke latency

The time from a key written to the outer pty until its echo is on screen.
Each row pools 1,200 keystrokes across four sessions. The input leg ends
when the pane reads the key. The output leg runs from that timestamp until
the harness receives the echo. All times are in milliseconds.

The harness waits 15–45 ms after each echo before sending the next key.
That keeps wv's default [Linux typing mode](../README.md#typing-latency)
active for most of each session. These figures describe sustained typing.
The idle test does not measure the extra wake-ups during a typing burst.

**Echo on a new line.** Once the pane is full, every key scrolls it.

| | p50 | p90 | p99 | max | input leg p50 | output leg p50 |
|---|---:|---:|---:|---:|---:|---:|
| **wv** | **0.61 ms** | 0.77 | 0.95 | 1.25 | 0.26 | 0.34 |
| tmux | 0.79 ms | 0.93 | 1.02 | 1.31 | 0.39 | 0.40 |
| zellij | 19.47 ms | 22.26 | 23.90 | 26.51 | 0.73 | 18.70 |
| herdr | 8.41 ms | 8.83 | 9.22 | 9.65 | 0.82 | 7.62 |

In the third and fourth wv sessions, the harness waited five seconds for
echoes 18 and 290 respectively and timed out. After the full pass, we ran
two more wv sessions with the same settings. Both completed. The raw data
keeps all six attempts. The table pools the four completed sessions and
excludes the timeouts, so the maximum only covers successful sessions.

**Echo rewrites one line in place**, as typing at a prompt does.

| | p50 | p90 | p99 | max | input leg p50 | output leg p50 |
|---|---:|---:|---:|---:|---:|---:|
| **wv** | **0.57 ms** | 0.71 | 0.93 | 1.20 | 0.29 | 0.27 |
| tmux | 0.73 ms | 0.92 | 1.01 | 1.10 | 0.35 | 0.36 |
| zellij | 1.91 ms | 2.30 | 2.53 | 3.29 | 0.70 | 1.21 |
| herdr | 1.51 ms | 1.82 | 2.03 | 2.21 | 0.78 | 0.72 |

Scrolling added 0.04 ms to wv's median latency and 0.06 ms to tmux's.
For herdr and zellij the difference was 6.90 ms and 17.56 ms respectively,
almost entirely in the output leg.

## Floods

The pane writes 64 MiB of text or 3,000 full-screen frames as fast as the
multiplexer will take them. **End to end** measures time from the start signal
until the harness receives the final marker. tmux forwards the stream while
wv, zellij and herdr can skip intermediate frames.

### Log lines (plain ASCII)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.119 s** | 537 | 0.14 MiB | 0.20 s | 6.5 MiB |
| tmux | 0.922 s | 69 | 66.55 MiB | 0.92 s | 5.5 MiB |
| zellij | 0.201 s | 319 | 0.22 MiB | 0.39 s | 67.7 MiB |
| herdr | 0.325 s | 197 | 0.23 MiB | 0.39 s | 34.4 MiB |

### Coloured text

Each word has its own SGR sequence, mixing 256-colour, truecolour, bold,
italic and underlined text.

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.433 s** | 148 | 0.72 MiB | 0.50 s | 6.7 MiB |
| tmux | 2.986 s | 21 | 65.39 MiB | 2.98 s | 5.4 MiB |
| zellij | 0.648 s | 99 | 1.10 MiB | 0.86 s | 57.8 MiB |
| herdr | 1.293 s | 50 | 0.86 MiB | 1.42 s | 34.2 MiB |

### Unicode (CJK, Hangul, emoji, box drawing, accented Latin)

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.201 s** | 319 | 0.69 MiB | 0.27 s | 6.7 MiB |
| tmux | 7.803 s | 8 | 67.75 MiB | 7.79 s | 7.6 MiB |
| zellij | 0.806 s | 79 | 0.96 MiB | 1.00 s | 65.1 MiB |
| herdr | 0.615 s | 104 | 1.00 MiB | 0.71 s | 34.7 MiB |

### Full-screen TUI (3,000 full redraws on the alternate screen)

Each frame uses cursor moves and colour runs across the whole pane. Payload
size depends on the pane dimensions and comes to 29.5 MiB for wv at 198×47.

| | end to end | MiB/s | sent to terminal | mux CPU | PSS after |
|---|---:|---:|---:|---:|---:|
| **wv** | **0.065 s** | 454 | 0.11 MiB | 0.11 s | 6.6 MiB |
| tmux | 0.435 s | 71 | 31.27 MiB | 0.43 s | 3.9 MiB |
| zellij | 0.085 s | 359 | 0.12 MiB | 0.18 s | 51.0 MiB |
| herdr | 0.172 s | 159 | 0.20 MiB | 0.23 s | 25.6 MiB |

## Caveats

- **Fast outer terminal.** The harness reads output the moment it arrives. A
  real terminal emulator is slower, which hurts tmux (it forwards every byte)
  more than the frame-dropping multiplexers.
- **Pane sizes differ.** For the floods, wv had 198×47 cells, tmux 200×49,
  zellij 200×48 and herdr 173×49 with its sidebar.
- **Scrollback.** wv keeps none. tmux keeps 2,000 lines and zellij keeps
  10,000, which affects memory use after a flood.
- **Comparisons across runs.** The previous runs used kernel 7.2.15.
  CPU sleep states also affect latency. With the same tmux version, median
  latency rose from 0.68 to 0.73 ms in place and from 0.67 to 0.79 ms
  scrolling. Compare multiplexers within the same run where possible.
- **Scope.** One pane and one client per session. There are no splits, no
  typing under load, and nothing over SSH.

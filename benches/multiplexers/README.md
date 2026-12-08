# Multiplexer comparison harness

Compares `wv` with tmux, zellij and herdr by acting as their outer terminal.
The write-up and the numbers are in [docs/benchmarks.md](../../docs/benchmarks.md).

`bench.py` opens a 200×50 pty, launches the multiplexer's client in it, and
drains everything the client writes. A [pyte](https://github.com/selectel/pyte)
screen tracks what that output would look like. The harness answers the
terminal queries a real terminal would (DA1/DA2, DSR, OSC 10/11, XTVERSION,
DECRQM). Every multiplexer runs `pane.py` as its shell (`$SHELL` and each
one's default-shell setting point at it). The pane does the workload and
writes `CLOCK_MONOTONIC` timestamps, which the harness shares, so a delay can
be split into the input leg and the output leg.

Isolation: each multiplexer gets its own HOME, XDG dirs and runtime dir under
`$MUXBENCH_DIR/run/<mux>`, so no socket of a live session can be reached.
Every process the harness starts carries `MUXBENCH_TAG`, and teardown kills
those processes and nothing else.

## Setup

```sh
export MUXBENCH_DIR=~/.local/share/mux-bench      # the default
mkdir -p $MUXBENCH_DIR/bin
python3 -m venv $MUXBENCH_DIR/venv && $MUXBENCH_DIR/venv/bin/pip install pyte
gh release download -R zellij-org/zellij -p 'zellij-x86_64-unknown-linux-musl.tar.gz' -O - \
  | tar -xz -C $MUXBENCH_DIR/bin
gh release download -R herdrdev/herdr -p herdr-linux-x86_64 -O $MUXBENCH_DIR/bin/herdr
chmod +x $MUXBENCH_DIR/bin/herdr
```

tmux comes from `/usr/bin/tmux`. `wv` comes from `$WV_BIN`, or else whichever
`wv` is first on `PATH`.

## Running

```sh
$MUXBENCH_DIR/venv/bin/python benches/multiplexers/bench.py \
  startup idle latency latency-inline flood \
  --reps 8 --keys 300 --mb 64 --frames 3000 --cpus 0-15 --out results.json
$MUXBENCH_DIR/venv/bin/python benches/multiplexers/summarize.py results.json
```

Committed results go in `results/<wv version>/`, one folder per release.

`--mux wv,tmux` limits the run to some multiplexers. `flood:unicode` (or
`flood:ascii`, `flood:sgr`, `flood:fullscreen`) runs one flood only. Before
measuring, each multiplexer is launched twice to warm up. That launch also
dismisses zellij's first-run wizard for good.

| Test | What is measured |
|---|---|
| `startup` | Cold server: client launch until the pane's first line is on screen. |
| `idle` | 10 s with one quiet pane: multiplexer CPU, bytes sent to the terminal, PSS. |
| `latency` | Key into the outer pty until its echo is on screen. The pane prints each echo on a new line, so once the pane is full every key scrolls it. |
| `latency-inline` | The same, but each echo rewrites one line in place, as typing at a prompt does. |
| `flood:*` | The pane writes a payload as fast as the multiplexer drains it. Measured: time until the final marker is on screen, the pane's own write time, bytes sent to the terminal, multiplexer CPU. |

Echo lines carry a checksum, so a line caught half-redrawn (new digits next to
stale ones) is not counted. The flood's end marker uses only characters that no
payload contains. Without that, a diff renderer could skip one of its cells as
unchanged.

## Caveats

- The harness reads output as fast as it arrives. A real terminal emulator is
  slower, and a slow terminal hurts a multiplexer that forwards every byte
  (tmux) more than one that drops frames.
- Every multiplexer runs with its default configuration. Only first-run
  screens, update checks and zellij's tips are switched off.
- One pane, one client, no splits.
- `wv` keeps no scrollback, so its memory does not grow with output. tmux keeps
  2,000 lines and zellij keeps 10,000.

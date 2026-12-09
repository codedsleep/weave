# Torn frames

Does a frame ever reach the screen half painted? These two scripts count how
often it could, and how often it did. They were written to reproduce the
flash seen when a pane is moved (`Alt+Shift+h/j/k/l`), which is where a frame
changes the most cells.

Panes run `fill.py`: one letter on one colour, the cursor left showing on a
fixed row. Every content row of a whole frame then looks the same, so a frame
with two kinds of row in it is the top of one frame over the bottom of
another, and a cursor on any other row is one caught following the painting.

| Script | The terminal | What is counted |
|---|---|---|
| `tear.py <wv>` | The script, reading the pty as soon as anything is readable. Two are modelled, both drawing after every read: one that ignores synchronized output (mode 2026) and one that honours it. | Torn frames and stray cursors each would have drawn. |
| `nest.py <outer wv> <inner wv>` | An outer `wv`, with the inner one behind `relay.py`, which hands its output on a TCP segment at a time as an SSH connection does. Nothing is modelled. | Frames the outer `wv` painted that show a torn inner frame or a stray cursor. |

`tear.py` is a worst case, not a prediction: a real terminal draws on a timer,
not after every read. It says what is there to be drawn if the timer fires.

## Running

Setup is the same as [the multiplexer harness](../multiplexers/README.md): a
venv with pyte under `$MUXBENCH_DIR`. Every `wv` started gets its own HOME and
runtime dir under `$MUXBENCH_DIR/run/tearing-*`, so a live session cannot be
reached, and teardown kills the processes on those runtime dirs only.

```sh
PY=${MUXBENCH_DIR:-~/.local/share/mux-bench}/venv/bin/python
$PY benches/tearing/tear.py target/release/wv
$PY benches/tearing/nest.py target/release/wv target/release/wv
$PY benches/tearing/nest.py target/release/wv target/release/wv --gap-us 1500   # a slower link
```

## Results

Ten swaps of two side-by-side panes. v0.2.1 neither sent mode 2026 nor
honoured it in a pane; the build after it does both.

| | v0.2.1 | after |
|---|---|---|
| `tear.py`, terminal with mode 2026: torn frames / stray cursors | 337 / 599 | 0 / 0 |
| `tear.py`, terminal without it | 337 / 599 | 356 / 0 |
| `nest.py`, 300 µs between segments: of the outer frames, torn / stray cursor | 8 / 43 of 180 | 0 / 0 of 160 |
| `nest.py`, 1500 µs between segments | 199 / 407 of 423 | 0 / 0 of 160 |

A terminal that does not know mode 2026 can still draw a frame in halves;
only the cursor is kept out of it. The 160 outer frames are the inner
weave's own: ten swaps of sixteen frames each, every one drawn once.

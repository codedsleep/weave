# weave

<p align="center">
  <img src="assets/wv-logo.png" alt="wv" width="180" />
</p>

An animated tiling terminal multiplexer in Rust, with modern refinements such as agent status at a glance and a fuzzy-filtered picker to quickly navigate panes, windows and sessions.

https://github.com/user-attachments/assets/2ef50d88-3c2b-4500-9476-76b673094fce

## Features

- **Smooth animated layout.** Topology changes are interpolated frame-by-frame with sub-cell precision. PTYs are resized only at tween completion, so children never see per-frame `SIGWINCH` storms.
- **Detach and reattach.** A session server owns the PTYs, terminal state and layout; the client owns only your terminal.
- **BSP splits** with geometric focus navigation (`h/j/k/l`).
- **Configurable themes.** Hex overrides for borders, status bar and accent; `nord` (default) and `tokyonight` presets.
- **Window names from pane titles.** OSC 0/2 sequences name the window they are in. Per-pane title labels are off by default (`pane_titles = true`).
- **Agent status in the bar.** Panes running `claude`, `codex` or `opencode` are listed on the right, coloured by state across the whole session. See [Agent status](#agent-status).
- **Truecolor with graceful degradation.** Detects `COLORTERM=truecolor`; otherwise quantizes RGB to the xterm-256 cube.
- **Panic-safe.** Terminal state is always restored on crash; panic info goes to the log file.
- **`#![forbid(unsafe_code)]`** at the crate root.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/codedsleep/wv/main/install.sh | sh
```

Downloads the latest release binary, verifies its checksum and installs it to `/usr/local/bin` (asking for sudo) or `~/.local/bin` if root isn't available. The binaries are statically linked against musl, so no Rust toolchain and no runtime dependencies. Releases are built for x86_64; other architectures build from source.

```sh
... | sh -s -- --dir ~/.local/bin   # install somewhere else
... | sh -s -- --version v0.1.0     # pin a release
... | sh -s -- --uninstall          # remove it again
```

Prebuilt archives and `SHA256SUMS` are on the [releases page](https://github.com/codedsleep/wv/releases).

### From source

Requires Rust 1.96+ and [Zig](https://ziglang.org/download/) 0.17.x on `PATH`. The terminal emulator is [libghostty-vt](https://lib.ghostty.org/vt/), a C library compiled from Ghostty's source as part of the build, so the first build also needs `git` and network access to fetch it.

```sh
cargo install --git https://github.com/codedsleep/wv --locked
```

## Quickstart

`wv` enters the alternate screen with a single shell (`$SHELL`, falling back to `/bin/sh`). Resize the host terminal and panes reflow. `wv --debug` overlays live frame stats: fps, frame time, in-flight tweens, dirty cells.

### Default keybindings

Every command uses an `Alt` chord; unbound keys pass through to the focused pane.

| Key                             | Action                                                 |
| ------------------------------- | ------------------------------------------------------ |
| `Alt+Enter`                     | Split horizontal                                       |
| `Alt+V`                         | Split vertical                                         |
| `Alt+H` / `J` / `K` / `L`       | Focus left / down / up / right                         |
| `Alt+Shift+H` / `J` / `K` / `L` | Move the focused pane                                  |
| `Alt+;`                         | Goto picker (all sessions and windows, fuzzy-filtered) |
| `Alt+R` / `Alt+Shift+R`         | Rename window / session                                |
| `Alt+Q`                         | Close focused pane                                     |
| `Alt+D`                         | Detach, leaving the session running                    |
| `Alt+Shift+Q`                   | Quit                                                   |

### Nested weave

Two weaves in one key stream cannot both own `Alt`. A weave that detects it is the inner one moves its leader from `Alt` to `Ctrl+Alt`, and its prefix from `C-b` to `C-a`, keeping every chord's letter. `Ctrl+Alt` rather than `Ctrl` because `C-d`, `C-h`, `C-l`, `C-r`, `C-v` and `C-q` belong to the shell; nothing sends `Ctrl+Alt`, and the outer weave (whose root table holds bare `Alt`) passes it through.

| Local               | Nested                      |
| ------------------- | --------------------------- |
| `Alt+Enter`         | `Ctrl+Alt+Enter`            |
| `Alt+V`             | `Ctrl+Alt+V`                |
| `Alt+H`/`J`/`K`/`L` | `Ctrl+Alt+H`/`J`/`K`/`L`    |
| `Alt+1` … `Alt+9`   | `Ctrl+Alt+1` … `Ctrl+Alt+9` |
| `Alt+;`             | `Ctrl+Alt+;`                |
| `C-b` (prefix)      | `C-a` (`nested-prefix`)     |

Detection is per-terminal and dynamic: the client reports whether its terminal is across an SSH connection, so `ssh box` then `wv` is nested and reattaching locally puts `Alt` back. One remote client among several attached terminals is enough to nest the session.

```sh
set -g nested-keys auto   # default: nested when the attached terminal is remote
set -g nested-keys on     # always
set -g nested-keys off    # never
set -g nested-prefix C-a  # empty keeps `prefix`
```

## Animation

Interpolated at `[ui] target_fps` (160 Hz default):

- **Open** — new pane grows from the split line, `EaseOutBack` (220 ms); sibling shrinks, `EaseOutCubic` (180 ms).
- **Close** — collapses to a line, `EaseOutCubic` (180 ms); sibling expands to fill.
- **Focus** — active border color cross-fades, `EaseOutCubic` (120 ms).
- **Sub-cell edges** — fractional offsets painted with half-block glyphs (`▌▐▀▄`) and sRGB-blended colors.

Curves tuned against [Hyprland's](https://wiki.hyprland.org/Configuring/Animations/) reference profiles.

## Config

`wv` reads `$XDG_CONFIG_HOME/weave/config.toml` (or `~/.config/weave/config.toml`). A missing or malformed file falls back to defaults.

```toml
[keymap.bindings]
"Alt+h"     = "focus-left"
"Alt+j"     = "focus-down"
"Alt+k"     = "focus-up"
"Alt+l"     = "focus-right"
"Alt+H"     = "move-left"
"Alt+J"     = "move-down"
"Alt+K"     = "move-up"
"Alt+L"     = "move-right"
"Alt+v"     = "split-v"
"Alt+Enter" = "split-h"
"Alt+q"     = "close"
"Alt+Q"     = "quit"

[ui]
border_color = "cyan"   # legacy override; takes a back seat to [theme]
status_bar   = true
status_powerline = true   # off falls back to plain separators
pane_titles  = false
target_fps   = 160

[theme]
preset = "nord"   # or "tokyonight"
# Per-key overrides win over the preset:
# border_focused   = "#81a1c1"
# border_unfocused = "#4c566a"
# status_fg        = "#e5e9f0"
# status_bg        = "#3b4252"
# status_segment   = "#4c566a"   # other windows, the clock
# status_session   = "#81a1c1"
# accent           = "#88c0d0"   # current window, host
# agent_working    = "#a3be8c"
# agent_waiting    = "#ebcb8b"
# agent_idle       = "#4c566a"
```

The TOML parser accepts a single modifier (`Ctrl+` or `Alt+`).

### Agent status

Each pane's foreground job is read from `/proc`. Agent panes are listed on the right of the status bar, grouped by kind and numbered within it:

Kinds appear in `agent-commands` order, not pane-creation order, so the layout holds still and only colour moves. State comes from the pane's own output — the agent is not asked and needs no setup:

| Colour | State   | Meaning                                                                                                                       |
| ------ | ------- | ----------------------------------------------------------------------------------------------------------------------------- |
| green  | working | printed within `agent-activity-time`, bottom of pane matches a working pattern, or the pane title carries the agent's spinner |
| amber  | waiting | quiet, and the bottom of the pane matches a waiting pattern                                                                   |
| grey   | idle    | quiet, asking for nothing                                                                                                     |

```sh
set -g agent-status on
set -g agent-commands 'claude,codex,opencode'
set -g agent-activity-time 2000
set -g agent-waiting-patterns 'do you want,(y/n),proceed?,continue?'
set -g agent-working-patterns 'to interrupt,esc to stop'
set -g agent-viewer-patterns 'showing detailed transcript,home/end to jump'
set -g agent-bell on
set -g agent-minimum-run 3000
```

## Sessions

The client manages raw mode, the alternate screen, input and resizing. The session server keeps the panes, terminal state, layout, animations and renderer alive across detaches.

On Linux the client can give the server a separate, nonblocking handle to write directly to the terminal. This saves a trip through the client for every frame. When that handle is unavailable, including on other platforms, the server sends frames over the Unix socket for the client to write.

```sh
wv                     # start a session (auto-named weave-<uid>) and attach
wv --session main      # start or attach to a session by name
wv --bare              # create a session without attaching; prints its name
wv attach [-d] [name]  # reattach; -d detaches everyone else first
wv ls                  # list live sessions
wv has-session [name]  # exit 0 if live, 1 if not
wv kill-server         # end every session
```

### The goto picker

`Alt+;` (also `C-b s` / `C-b w`) opens a single fuzzy-filtered list of every window in every live session.

`↑`/`↓` (or `C-p`/`C-n`, or `Tab`) move; `C-u` clears the filter; `Esc`, `C-c` or `C-g` closes. The list is gathered once when the picker opens.

Picking a window in the current session is an ordinary animated window change. Picking one in another session hands the client over — it detaches and reattaches without giving the terminal back, so there is no flash of shell. That is also what `switch-client -t other[:2]` does, and what tmux's `choose-tree`/`choose-session`/`choose-window` map onto. A session that won't answer over its socket is still listed as a bare row.

## Scripting weave

`wv exec` sends a command to a running session over its socket — the same command enum the keybindings produce, so scripted changes animate exactly like typed ones. With no `--session`, the most recent live session is used.

```sh
wv --bare --session main                      # create an empty session, print its name
wv exec --session main split-window -h
wv exec --session main select-pane -t %1
wv exec --session main select-window -t :2
exec wv attach main
```

Commands use tmux's names and flags, including `-t session:window.pane` targets:

- `split-window [-h|-v] [-d] [-p percent|-l size] [-c dir] [-t target] [command...]`
- `select-pane [-L|-R|-U|-D] [-l] [-t target]`
- `select-window [-t target] [-n|-p|-l]`, `next-window`, `previous-window`, `last-window`
- `new-window [-d] [-n name] [-c dir] [-t target] [command...]`
- `kill-window [-t target]`, `rename-window [-t target] <name>`
- `rename-session [-t target] <name>`
- `command-prompt [-p label] [-I initial] "<command> %%"`
- `kill-pane [-t target]`, `detach-client`, `kill-session`
- `display-message -p [-t target] [text]`
- `send-keys [-l] [-t target] <keys...>`
- `respawn-pane [-k] [-c dir] [-t target] [command...]`
- `resize-pane [-L|-R|-U|-D [n]] [-x n] [-y n] [-Z] [-t target]`
- `swap-pane [-U|-D|-s src|-t dst] [-d]`, `rotate-window [-U|-D]`
- `select-layout even-horizontal|even-vertical|main-vertical|main-horizontal|tiled`
- `capture-pane [-p] [-S n] [-E n] [-t target]`
- `list-panes [-a] [-F fmt]`, `list-windows [-F fmt]`, `list-sessions [-F fmt]`
- `break-pane [-s src] [-t dst] [-n name] [-d]`, `join-pane [-s src] [-t dst] [-h|-v] [-d]`
- `run-shell [-b] <command>`, `if-shell [-b] <test> <then> [else]`
- `wait-for [-S] <channel>`
- `bind-key`, `unbind-key`, `list-keys`, `set-option`, `show-options`

Targets accept pane ids (`%1`), pane indices (`.0`), window indices (`:2`), window names (`:build`), and the relative forms `+`, `-`, `!`, `{last}`, `{top}`, `{bottom}`, `{left}`, `{right}`.

Windows are nine numbered slots. An unnamed window takes its name from its focused pane's title, so `-t :vim` finds the window running vim; `rename-window` pins a name against that.

The older weave names still work: `split-h`, `split-v`, `focus-left`, `focus-right`, `focus-up`, `focus-down`, `close`, `detach`, `quit`, and `workspace-1` .. `workspace-9`.

New panes open in the focused pane's current directory, and `send-keys` puts exactly the bytes on the PTY that pressing the keys would:

```sh
wv exec --session main split-window -h -d -- npm run dev
wv exec --session main send-keys -t %1 'cargo test' Enter
wv exec --session main send-keys -t %2 C-c
```

Scripts read state back with format strings, and `wv exec` reports output on stdout and failures on stderr with a non-zero exit:

```sh
wv exec --session main list-panes -F '#{pane_id} #{pane_current_path}'
wv exec --session main capture-pane -t build.1 -p
wv exec --session main display-message -p '#{window_name}'
```

## Typing latency

On Linux, two key presses or repeats less than 80 ms apart start a typing burst.
While waiting for more input, the client and session server wake about once per
millisecond. This reduces the delay of waking a sleeping CPU and can use more
battery. The extra wake-ups stop after 80 ms without a key.

To turn this off, set `export WEAVE_LOW_LATENCY=0` in your shell before starting
wv. Each process reads its own environment, so an existing session server keeps
its original setting when you reattach.

## Logs

`~/.local/state/weave/weave.log`, rotating at 10 MB with 3 archives (`weave.log.1`–`.3`). Set `WEAVE_LOG=debug` (or `trace` / `warn` / `error`).

## Development

Needs Zig 0.17.x on `PATH`, as building from source does.

```sh
cargo test                     # unit + integration + insta snapshots
cargo bench                    # criterion benches for the diff and compose hot paths
cargo clippy -- -D warnings    # pedantic-clean
```

## Benchmarks

The [full results](docs/benchmarks.md) compare wv v0.2.3 with tmux 3.8, zellij 0.46.1 and herdr 0.9.5 on Linux. The [benchmark harness](benches/multiplexers/README.md) ran each with one pane and one client on 2026-12-15.

| | wv | tmux | zellij | herdr |
|---|---:|---:|---:|---:|
| Startup | **24.0 ms** | 24.5 ms | 312.9 ms | 85.0 ms |
| Idle CPU / memory (PSS) | **0.00%** / 6.4 MiB | **0.00%** / **3.9 MiB** | 0.20% / 50.9 MiB | 0.40% / 24.8 MiB |
| Keystroke to screen, typing (p50) | **0.57 ms** | 0.73 ms | 1.91 ms | 1.51 ms |
| Keystroke to screen, scrolling (p50) | **0.61 ms** | 0.79 ms | 19.47 ms | 8.41 ms |
| 64 MiB log flood | **0.119 s** | 0.922 s | 0.201 s | 0.325 s |
| 64 MiB coloured text flood | **0.433 s** | 2.986 s | 0.648 s | 1.293 s |
| 64 MiB CJK/emoji flood | **0.201 s** | 7.803 s | 0.806 s | 0.615 s |
| 3,000 full-screen redraws | **0.065 s** | 0.435 s | 0.085 s | 0.172 s |

Compared with the v0.2.2 run, wv's median latency fell from 1.04 to 0.57 ms when typing in place and from 1.30 to 0.61 ms when scrolling. Idle memory rose from 4.9 to 6.4 MiB.

Two wv scrolling sessions timed out waiting for an echo. The [latency results](docs/benchmarks.md#keystroke-latency) use four completed sessions, including two retries.

## Acknowledgements

- [Hyprland](https://hypr.land) — motion-feel reference for the animation curves.
- [Zellij](https://zellij.dev) — client/server session architecture reference.
- [nord-tmux](https://github.com/nordtheme/tmux) — status bar design for the Nord theme.
- [libghostty-vt](https://lib.ghostty.org/vt/) — the terminal emulator behind every pane, through the [libghostty-vt](https://github.com/uzaaft/libghostty-rs) Rust crate.
- [portable-pty](https://crates.io/crates/portable-pty) — PTY abstraction.

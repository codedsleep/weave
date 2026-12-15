//! Replay a client's frames through an emulator and check the screen.
//!
//! Every other render test looks at what the app *composed*. These look at
//! what a terminal on the other end of the socket ends up *showing* after the
//! stream of deltas it was actually sent. The two come apart whenever the
//! app's record of a client's screen stops matching the screen, and that gap
//! is what visual corruption is: cells the diff never repaints because it
//! believes they are already right.
//!
//! The check is always the same shape: drive the app, replay client one's
//! frames, snapshot what it shows, then attach a second client — which is sent
//! a full repaint — and compare. A fresh terminal shows the truth, so anything
//! client one shows that client two does not is corruption.

use crossterm::style::Color;
use tokio::sync::mpsc;

use super::App;
use crate::backend::{PaneBackend, PaneId};
use crate::session::protocol::ServerToClient;
use crate::session::sink::OutputSink;
use crate::term::cell::Cell;
use crate::term::pane::Pane;
use tokio::time::Duration;

/// A terminal on the other end of a client socket.
///
/// It is a [`Pane`], because a pane is a terminal emulator with a readable
/// screen and that is all a client's terminal has to be here. Using the same
/// emulator on both ends also means a difference between two replays is a
/// difference in the frames they were sent, not in how two emulators read
/// them.
struct Replay {
    terminal: Pane,
    rx: mpsc::UnboundedReceiver<ServerToClient>,
}

/// One cell as corruption shows up in it: the character and its colours.
type Shown = (char, Color, Color);

impl Replay {
    fn new(cols: u16, rows: u16) -> (Self, mpsc::UnboundedSender<ServerToClient>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                terminal: Pane::new(PaneId(0), cols, rows),
                rx,
            },
            tx,
        )
    }

    /// Apply every frame sent so far, as the client's write loop would.
    fn drain(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            if let ServerToClient::Frame(bytes) = message {
                // A frame asks nothing of the terminal it is written to, so
                // there are no replies to send anywhere.
                self.terminal.process(&bytes);
            }
        }
    }

    /// The client's terminal was resized, as the user dragging its window.
    fn resize(&mut self, cols: u16, rows: u16) {
        self.terminal.resize(cols, rows);
    }

    /// The visible screen as rows of `(char, fg, bg)`, which is what corruption
    /// shows up in.
    fn screen(&self) -> Vec<Vec<Shown>> {
        let (cols, rows) = self.terminal.size();
        (0..rows)
            .map(|row| {
                (0..cols)
                    .map(|col| {
                        let cell = self.terminal.cell(col, row).unwrap_or_default();
                        (cell.ch, cell.fg, cell.bg)
                    })
                    .collect()
            })
            .collect()
    }
}

/// A row's characters as a line of text, for a failure message.
fn text(row: &[Shown]) -> String {
    row.iter()
        .map(|(ch, _, _)| *ch)
        .filter(|ch| *ch != Cell::CONTINUATION)
        .collect()
}

/// Compare two replays row by row, so a failure names the row that differs.
fn assert_same_screen(seen: &Replay, truth: &Replay, what: &str) {
    let seen_rows = seen.screen();
    let truth_rows = truth.screen();

    assert_eq!(
        seen_rows.len(),
        truth_rows.len(),
        "{what}: the two terminals are different heights"
    );

    for (index, (left, right)) in seen_rows.iter().zip(truth_rows.iter()).enumerate() {
        assert_eq!(
            left,
            right,
            "{what}: row {index} is not what a fresh repaint shows\n  showing: {:?}\n  should be: {:?}",
            text(left),
            text(right),
        );
    }
}

struct NoBackend {
    // The app files panes by this ID: handing two spawns the same one makes
    // the second pane unreachable, and every lookup lands on the first.
    next_id: u64,
}

#[async_trait::async_trait]
impl PaneBackend for NoBackend {
    async fn spawn(&mut self, _cmd: crate::backend::PaneCommand) -> anyhow::Result<PaneId> {
        self.next_id += 1;
        Ok(PaneId(self.next_id))
    }

    async fn write(&mut self, _id: PaneId, _data: &[u8]) -> anyhow::Result<()> {
        Ok(())
    }

    async fn resize(&mut self, _id: PaneId, _cols: u16, _rows: u16) -> anyhow::Result<()> {
        Ok(())
    }

    async fn kill(&mut self, _id: PaneId) -> anyhow::Result<()> {
        Ok(())
    }
}

/// An app with one pane, rendering to clients only.
fn app(cols: u16, rows: u16) -> App {
    // The first pane is registered directly as `PaneId(1)`; spawned panes
    // count on from there.
    let mut app = App::with_backend_for_test(Box::new(NoBackend { next_id: 1 }), cols, rows, PaneId(1));
    app.sink = OutputSink::Null;
    app
}

async fn tick(app: &mut App) {
    app.dirty = true;
    app.tick(Duration::from_millis(16))
        .await
        .expect("the frame renders");
}

/// Attach a fresh terminal and let it repaint: what it shows is the truth.
async fn truth_of(app: &mut App, id: u64, cols: u16, rows: u16) -> Replay {
    let (mut replay, frames) = Replay::new(cols, rows);
    app.attach_client(id, cols, rows, true, false, frames).await;
    tick(app).await;
    replay.drain();
    replay
}

fn feed(app: &mut App, pane: PaneId, bytes: &[u8]) {
    if let Some(pane) = app.pane_mut(pane) {
        pane.process(bytes);
    }
}

/// Compare several consecutive scrolls with a fresh terminal. The pane can
/// be captured in the middle of a frame, so changes from both sides of a
/// capture have to reach the client.
#[tokio::test]
async fn a_scroll_moves_only_the_pane_and_restores_the_cursor() {
    let mut app = app(80, 24);
    let mut client = truth_of(&mut app, 1, 80, 24).await;
    let pane = app.pane_mut(PaneId(1)).expect("pane");
    pane.resize(78, 21);
    let lines = (1..=21).map(|i| format!("line {i}")).collect::<Vec<_>>();
    pane.process(lines.join("\r\n").as_bytes());
    tick(&mut app).await;
    client.drain();

    for text in ["new", "界", "\x1b[31mred\x1b[0m", "last"] {
        let pane = app.pane_mut(PaneId(1)).expect("pane");
        pane.process(format!("\r\n{text}").as_bytes());
        let _ = pane.capture_lines();
        pane.process(b"!");
        tick(&mut app).await;
        let ServerToClient::Frame(frame) = client.rx.try_recv().expect("scroll frame") else {
            panic!("expected a frame");
        };
        let commands = String::from_utf8_lossy(&frame);
        assert!(commands.starts_with("\x1b[?2026h") && commands.ends_with("\x1b[?2026l"));
        assert!(commands.contains("\x1b[2;22r\x1b[2;1H\x1b[M\x1b[r"));
        client.terminal.process(&frame);
    }
    let truth = truth_of(&mut app, 2, 80, 24).await;
    client.drain();
    assert_same_screen(&client, &truth, "after scrolling");
    assert_eq!(client.terminal.cursor(), truth.terminal.cursor());
}

#[tokio::test]
async fn closing_the_picker_restores_unchanged_pane_rows() {
    use crate::picker::{Picker, PickerRow};
    let mut app = app(80, 24);
    let mut client = truth_of(&mut app, 1, 80, 24).await;
    let pane = app.pane_mut(PaneId(1)).expect("pane");
    pane.resize(78, 21);
    pane.process(b"\x1b[12;36Hunderneath");
    tick(&mut app).await;
    client.drain();
    let before = client.screen();

    let mut picker = Picker::new(vec![PickerRow::session("test".to_owned(), 1, true, true)]);
    picker.advance(Duration::from_secs(1));
    app.picker = Some(picker);
    tick(&mut app).await;
    client.drain();
    assert_ne!(before[12], client.screen()[12]);
    app.picker = None;
    tick(&mut app).await;
    client.drain();
    let truth = truth_of(&mut app, 2, 80, 24).await;
    client.drain();
    assert_same_screen(&client, &truth, "after closing the picker");
}

/// A terminal that resizes has scrambled its own contents — every terminal
/// reflows, and none of them tells the program how. The session may still
/// measure the same, though, when another client is the smaller one: then
/// nothing about the composed frame changes, the diff finds no cells to paint,
/// and the resized terminal keeps whatever the reflow left on it.
#[tokio::test]
async fn a_client_that_resizes_is_repainted_even_when_the_session_does_not_move() {
    let mut app = app(80, 24);
    let (mut watcher, frames) = Replay::new(80, 24);
    app.attach_client(1, 80, 24, true, false, frames).await;

    // A second, larger client: the session stays at the smaller one's size.
    let (mut resizer, frames) = Replay::new(100, 30);
    app.attach_client(2, 100, 30, true, false, frames).await;

    feed(&mut app, PaneId(1), b"hello from the pane");
    tick(&mut app).await;
    watcher.drain();
    resizer.drain();

    // The user drags the bigger window: its terminal reflows, and the session
    // is still measured by the 80x24 one.
    resizer.resize(96, 28);
    app.resize_client(2, 96, 28).await;
    tick(&mut app).await;
    resizer.drain();

    let truth = truth_of(&mut app, 3, 96, 28).await;
    assert_same_screen(&resizer, &truth, "after a resize the session did not follow");
}

/// The plain single-client resize, which the session does follow.
#[tokio::test]
async fn a_resized_client_shows_the_new_layout() {
    let mut app = app(80, 24);
    let (mut client, frames) = Replay::new(80, 24);
    app.attach_client(1, 80, 24, true, false, frames).await;

    feed(&mut app, PaneId(1), b"hello from the pane");
    tick(&mut app).await;
    client.drain();

    client.resize(100, 30);
    app.resize_client(1, 100, 30).await;
    tick(&mut app).await;
    client.drain();

    let truth = truth_of(&mut app, 2, 100, 30).await;
    assert_same_screen(&client, &truth, "after a resize");
}

/// The bug the screenshots were of: `ESC[2J` clears to the background colour
/// that happens to be set, and after any frame that is the status bar's. Every
/// cell a repaint then skipped for being blank on both sides kept it, so the
/// empty half of a pane came back as a block of status-bar colour.
#[tokio::test]
async fn a_repaint_leaves_no_status_bar_colour_behind_it() {
    let mut app = app(80, 24);
    let (mut client, frames) = Replay::new(80, 24);
    app.attach_client(1, 80, 24, true, false, frames).await;

    // One line of output at the top: everything under it is blank, and blank
    // is what the clear gets to colour in.
    feed(&mut app, PaneId(1), b"one line, then nothing");
    tick(&mut app).await;
    client.drain();

    app.execute(crate::command::Command::parse_str("refresh-client").expect("parses"))
        .await
        .expect("the refresh runs");
    tick(&mut app).await;
    client.drain();

    let truth = truth_of(&mut app, 2, 80, 24).await;
    assert_same_screen(&client, &truth, "after refresh-client");
}

/// A terminal bigger than the session has cells the frame never covers. They
/// are cleared on the way in, and the clear must leave them blank rather than
/// painted in whatever colour was set at the time.
#[tokio::test]
async fn the_margin_of_an_oversized_terminal_is_left_blank() {
    let mut app = app(100, 30);
    let (mut big, frames) = Replay::new(100, 30);
    app.attach_client(1, 100, 30, true, false, frames).await;
    feed(&mut app, PaneId(1), b"a big terminal, on its own for now");
    tick(&mut app).await;
    big.drain();

    // A smaller terminal joins, and the session shrinks to fit it. The big one
    // is repainted — with a frame that no longer reaches its last six rows,
    // and with the status bar's colours still set from the frame before.
    let (_small, frames) = Replay::new(80, 24);
    app.attach_client(2, 80, 24, true, false, frames).await;
    tick(&mut app).await;
    big.drain();

    let rows = big.screen();
    for (index, row) in rows.iter().enumerate().skip(24) {
        for (col, (ch, _, bg)) in row.iter().enumerate() {
            assert_eq!(
                (*ch, *bg),
                (' ', Color::Reset),
                "row {index} column {col} is outside the session and not blank"
            );
        }
    }
}

/// Ordinary work: output, a split, a window switch. Nothing here should ever
/// leave a cell behind, and if it does the screenshot is the bug report.
#[tokio::test]
async fn splitting_and_switching_leaves_nothing_behind() {
    let mut app = app(80, 24);
    let (mut client, frames) = Replay::new(80, 24);
    app.attach_client(1, 80, 24, true, false, frames).await;

    feed(&mut app, PaneId(1), b"\x1b[41mred background everywhere\x1b[0m\r\nsecond line\r\n");
    tick(&mut app).await;

    app.execute(crate::command::Command::parse_str("split-h").expect("parses"))
        .await
        .expect("the split runs");
    app.snap_workspace_tweens(app.current_workspace)
        .await
        .expect("tweens settle");
    tick(&mut app).await;

    // Window 2 has to exist before it can be switched to: `select-window` on an
    // empty window is rejected, and `execute` swallows a rejection, so without
    // this the switch below would quietly do nothing and the test would pass
    // while exercising none of what it names.
    app.execute_now_for_test(crate::command::Command::parse_str("new-window -d -t 2").expect("parses"))
        .await
        .expect("window 2 is created");
    tick(&mut app).await;

    app.execute_now_for_test(crate::command::Command::parse_str("select-window -t 2").expect("parses"))
        .await
        .expect("the switch runs");
    tick(&mut app).await;

    app.execute_now_for_test(crate::command::Command::parse_str("select-window -t 1").expect("parses"))
        .await
        .expect("the switch back runs");
    app.snap_workspace_tweens(app.current_workspace)
        .await
        .expect("tweens settle");
    tick(&mut app).await;
    client.drain();

    let truth = truth_of(&mut app, 2, 80, 24).await;
    assert_same_screen(&client, &truth, "after splitting and switching windows");
}

/// A real editor's output, replayed the way a PTY delivers it.
///
/// Recorded from Neovim editing a shell script in a 100x30 terminal: colours,
/// a status line of powerline separators and Nerd Font glyphs, and the cursor
/// moving around. Split into small chunks on the way in, because a PTY read
/// ends wherever it ends — over ssh especially — and an escape sequence cut in
/// half is exactly the case a screen has to survive.
const NVIM_SESSION: &[u8] = include_bytes!("../../tests/fixtures/nvim_session.raw");

#[tokio::test]
async fn a_real_editor_session_leaves_nothing_behind() {
    let mut app = app(100, 30);
    let (mut client, frames) = Replay::new(100, 30);
    app.attach_client(1, 100, 30, true, false, frames).await;

    for chunk in NVIM_SESSION.chunks(137) {
        feed(&mut app, PaneId(1), chunk);
        tick(&mut app).await;
    }
    client.drain();

    let truth = truth_of(&mut app, 2, 100, 30).await;
    assert_same_screen(&client, &truth, "after a real editor session");
}




#[tokio::test]
#[ignore = "prints the pane grid size; not a check"]
async fn print_pane_size() {
    let mut app = app(120, 32);
    let (_c, frames) = Replay::new(120, 32);
    app.attach_client(1, 120, 32, true, false, frames).await;
    let (cols, rows) = app.pane(PaneId(1)).expect("pane").size();
    println!("PANE GRID: {cols}x{rows}");
}

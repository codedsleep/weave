//! `Pane`: one program's terminal, as the rest of weave sees it.
//!
//! A pane is an id, an [`Emulator`] and a flag saying whether it has changed
//! since it was last drawn. The emulator does the terminal's work — parsing
//! output, keeping the screen, answering queries, tracking the keyboard
//! protocol — and keeps a copy of its grid in weave's own cells, refreshed by
//! the first read after a write. So everything here that reads the screen
//! takes `&self`, and a frame costs one pass over the rows that changed
//! however many times the pane was written in between. See
//! [`crate::term::emulator`] for why, and for which requests a pane answers.

use crate::backend::PaneId;
use crate::layout::geometry::Rect;
use crate::term::cell::Cell;
use crate::term::emulator::Emulator;
use crate::term::surface::{char_width, Surface};

pub use crate::term::emulator::CursorPos;

pub struct Pane {
    id: PaneId,
    emulator: Emulator,
    dirty: bool,
}

/// The smallest grid a pane's emulator is given, in either direction.
///
/// An emulator cannot have no rows or no columns, and a pane can: squeezed
/// down to its own border it has no content area left. The floor is two
/// rather than one because `App::resize_pane` uses this same constant as the
/// smallest size it tells a PTY, and programs handed a one-cell terminal fare
/// worse than programs handed a slightly wrong one.
pub const MIN_GRID: u16 = 2;

/// Hold a pane's emulator to a size it can represent.
///
/// A pane squeezed down to its own border has no content area left, and
/// `Rect::content` saturates that to zero — so this is reached by nothing more
/// exotic than `split-window -l 10%` in a short window. The extra rows the
/// emulator keeps are clipped when the pane is drawn, which is already what
/// happens to a pane too small to show its contents.
const fn drawable(extent: u16) -> u16 {
    if extent < MIN_GRID {
        MIN_GRID
    } else {
        extent
    }
}

impl Pane {
    /// # Panics
    ///
    /// If the emulator cannot be created. The size is held to one it accepts,
    /// which leaves running out of memory, and there is no pane to hand back
    /// without one.
    pub fn new(id: PaneId, cols: u16, rows: u16) -> Self {
        Self {
            id,
            emulator: Emulator::new(drawable(cols), drawable(rows))
                .expect("allocating a pane's terminal emulator"),
            dirty: true,
        }
    }

    /// The kitty keyboard flags this pane's program asked for.
    ///
    /// Zero means it asked for nothing, and its keys get the legacy encoding.
    pub fn keyboard_flags(&self) -> u8 {
        self.emulator.keyboard_flags()
    }

    /// Feed pane output to the emulator, returning any bytes owed back to it.
    ///
    /// Programs block on terminal queries — a shell holds its prompt until its
    /// DA1 probe is answered — so the caller must write the returned bytes to
    /// the pane's PTY.
    pub fn process(&mut self, bytes: &[u8]) -> Vec<u8> {
        let replies = self.emulator.feed(bytes);
        self.dirty = true;

        replies
    }

    pub fn title(&self) -> Option<&str> {
        let title = self.emulator.title();
        if title.is_empty() {
            None
        } else {
            Some(title)
        }
    }

    /// Where the pane's program has its cursor, in grid coordinates.
    ///
    /// `None` when the program hid it.
    pub fn cursor(&self) -> Option<CursorPos> {
        self.emulator.cursor()
    }

    /// One cell of the visible grid.
    pub fn cell(&self, col: u16, row: u16) -> Option<Cell> {
        self.emulator.mirror().grid().get(col, row).copied()
    }

    /// Draw the pane's grid into `surface` at `rect`, clipped to it.
    ///
    /// The clip is what keeps a pane whose emulator grid is still the old size
    /// — mid-tween, before the resize lands — from spilling over its
    /// neighbours. Compared with rendering into a scratch surface and blitting,
    /// this saves an allocation and a full copy of the grid on every frame.
    pub fn blit_into(&self, surface: &mut Surface, rect: Rect) {
        let (cols, rows) = self.size();

        self.draw(surface, rect.x, rect.y, cols.min(rect.w), rows.min(rect.h));
    }

    pub fn cells_into(&self, surface: &mut Surface, dst_x: u16, dst_y: u16) {
        let (cols, rows) = self.size();

        self.draw(surface, dst_x, dst_y, cols, rows);
    }

    /// Copy the top-left `width` by `height` of the grid to `(dst_x, dst_y)`.
    fn draw(&self, surface: &mut Surface, dst_x: u16, dst_y: u16, width: u16, height: u16) {
        let mirror = self.emulator.mirror();
        let grid = mirror.grid();
        let stride = usize::from(grid.width);
        if stride == 0 || width == 0 {
            return;
        }

        for (row, cells) in (0..height).zip(grid.cells.chunks_exact(stride)) {
            let Some(y) = dst_y.checked_add(row) else {
                continue;
            };

            for (col, cell) in (0..width).zip(cells) {
                let Some(x) = dst_x.checked_add(col) else {
                    continue;
                };

                // Written through `set` rather than copied, so that a wide
                // character already on the surface has its other half
                // blanked when this lands on one of them.
                surface.set(x, y, clip_wide(*cell, col + 1 < width));
            }
        }
    }

    /// The visible screen as lines of plain text.
    ///
    /// Trailing blank lines are dropped, so capturing a pane running one
    /// command returns that command's output rather than it plus twenty empty
    /// rows. There is no scrollback, so this is the whole of what can be read.
    pub fn capture_lines(&self) -> Vec<String> {
        let mirror = self.emulator.mirror();
        let lines = mirror.lines();
        let used = lines
            .iter()
            .rposition(|line| !line.is_empty())
            .map_or(0, |last| last + 1);

        lines[..used].to_vec()
    }

    /// The emulator grid's `(cols, rows)`.
    pub const fn size(&self) -> (u16, u16) {
        self.emulator.size()
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.emulator.resize(drawable(cols), drawable(rows));
        self.dirty = true;
    }

    pub const fn id(&self) -> PaneId {
        self.id
    }

    pub const fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }
}

/// One grid cell as it is drawn at the edge of a clip.
///
/// `room_for_wide` is whether the column to the right is still inside the
/// pane. A wide character straddling the clip edge would spill its second half
/// over the border and into the neighbouring pane, so it is drawn as a blank
/// instead — the same as a character clipped away entirely.
fn clip_wide(cell: Cell, room_for_wide: bool) -> Cell {
    if !room_for_wide && char_width(cell.ch) == 2 {
        Cell { ch: ' ', ..cell }
    } else {
        cell
    }
}

#[cfg(test)]
mod tests {
    use crossterm::style::Color;

    use super::{CursorPos, Pane};
    use crate::backend::PaneId;
    use crate::layout::geometry::Rect;
    use crate::term::cell::Cell;
    use crate::term::surface::Surface;

    /// `split-window -l 10%` on a short window leaves the new pane smaller than
    /// its own border, and `Rect::content` saturates that to nothing. A pane
    /// with no rows once took the whole session down on the shell's first
    /// byte.
    #[test]
    fn a_pane_with_no_room_left_still_takes_output() {
        let mut collapsed = Pane::new(PaneId(1), 0, 0);
        collapsed.process(b"hello\r\n");

        let mut squeezed = Pane::new(PaneId(2), 40, 10);
        squeezed.resize(0, 0);
        squeezed.process(b"hello\r\n");

        // And it comes back when there is room again, rather than staying stuck
        // at the one cell it was held to.
        squeezed.resize(40, 10);
        squeezed.process(b"world\r\n");
        assert_eq!(squeezed.size(), (40, 10));
    }

    /// Not just the first byte: wrapping and scrolling are what actually
    /// underflow, so the collapsed pane has to survive real output.
    #[test]
    fn a_collapsed_pane_survives_wrapping_and_scrolling() {
        let mut pane = Pane::new(PaneId(1), 1, 1);

        pane.process(b"a line long enough to wrap several times\r\n");
        pane.process("wide \u{754c}\u{754c}\u{754c}\r\n".as_bytes());
        pane.process(b"\x1b[2J\x1b[H\x1b[5;10Hplaced\r\n");
        pane.process(b"\x1b[?1049htab\there\r\n\x1b[?1049l");
    }

    /// btop positions with HVP and never with CUP. Losing those moves makes it
    /// paint its whole interface from wherever the cursor sat, so the boxes
    /// pile up on one another and wrap.
    #[test]
    fn hvp_positions_the_cursor_the_same_as_cup() {
        let mut hvp = Pane::new(PaneId(1), 12, 4);
        let mut cup = Pane::new(PaneId(2), 12, 4);

        hvp.process(b"\x1b[3;5fX");
        cup.process(b"\x1b[3;5HX");

        assert_eq!(hvp.cursor(), Some(CursorPos { col: 5, row: 2 }));
        assert_eq!(hvp.cell(4, 2).map(|cell| cell.ch), Some('X'));
        assert_eq!(hvp.capture_lines(), cup.capture_lines());
        assert_eq!(hvp.capture_lines(), ["", "", "    X"]);
    }

    #[test]
    fn cells_into_maps_text_and_ansi_red() {
        let mut pane = Pane::new(PaneId(1), 80, 24);
        let mut surface = Surface::new(80, 24);

        pane.process(b"hello\x1b[31mworld");
        pane.cells_into(&mut surface, 0, 0);

        for (x, ch) in "hello".chars().enumerate() {
            let cell = surface.get(u16::try_from(x).expect("test index fits u16"), 0);
            let cell = cell.expect("cell should be in surface");
            assert_eq!(cell.ch, ch);
            assert_eq!(cell.fg, Color::Reset);
        }

        for (offset, ch) in "world".chars().enumerate() {
            let x = u16::try_from(offset + 5).expect("test index fits u16");
            let cell = surface.get(x, 0).expect("cell should be in surface");
            assert_eq!(cell.ch, ch);
            assert_eq!(cell.fg, Color::AnsiValue(1));
        }
    }

    /// A wide character is two columns in the emulator too, and the second one
    /// has no character. Drawn as a blank it is one column too many, and every
    /// cell after it on the row lands one to the right — which is the smear a
    /// prompt full of nerd-font glyphs used to leave down the screen.
    #[test]
    fn a_wide_character_keeps_its_second_column() {
        let mut pane = Pane::new(PaneId(1), 10, 2);
        let mut surface = Surface::new(10, 2);

        pane.process("\u{754c}ok".as_bytes());
        pane.blit_into(&mut surface, Rect { x: 0, y: 0, w: 10, h: 2 });

        assert_eq!(surface.get(0, 0).map(|cell| cell.ch), Some('\u{754c}'));
        assert_eq!(
            surface.get(1, 0).map(|cell| cell.ch),
            Some(Cell::CONTINUATION)
        );
        assert_eq!(surface.get(2, 0).map(|cell| cell.ch), Some('o'));
    }

    /// Clipped to the pane's last column, the glyph's other half would land on
    /// the border or in the pane next door.
    #[test]
    fn a_wide_character_clipped_by_the_pane_edge_is_blanked() {
        let mut pane = Pane::new(PaneId(1), 10, 2);
        let mut surface = Surface::new(10, 2);

        pane.process("ab\u{754c}".as_bytes());
        pane.blit_into(&mut surface, Rect { x: 0, y: 0, w: 3, h: 2 });

        assert_eq!(surface.get(2, 0).map(|cell| cell.ch), Some(' '));
    }

    /// A shell holds its prompt until its DA1 probe is answered, so the pane
    /// must hand the reply back rather than swallowing the query.
    #[test]
    fn process_answers_a_device_attributes_query() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        assert_eq!(pane.process(b"hello"), Vec::<u8>::new());
        assert_eq!(pane.process(b"\x1b[0c"), b"\x1b[?1;2c".to_vec());
    }

    #[test]
    fn process_answers_a_cursor_position_query_with_the_live_cursor() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        // Three columns of text, then ask where the cursor ended up.
        assert_eq!(pane.process(b"abc\x1b[6n"), b"\x1b[1;4R".to_vec());
    }

    #[test]
    fn title_returns_osc_title_when_set() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        assert_eq!(pane.title(), None);

        pane.process(b"\x1b]2;hello\x07");

        assert_eq!(pane.title(), Some("hello"));
    }

    #[test]
    fn a_pane_starts_with_no_keyboard_enhancements() {
        let pane = Pane::new(PaneId(1), 80, 24);

        assert_eq!(pane.keyboard_flags(), 0);
    }

    #[test]
    fn keyboard_flags_follow_the_programs_pushes_and_pops() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        pane.process(b"\x1b[>1u");
        assert_eq!(pane.keyboard_flags(), 1);

        // A nested program pushing its own does not disturb the outer set.
        pane.process(b"\x1b[>15u");
        assert_eq!(pane.keyboard_flags(), 15);

        pane.process(b"\x1b[<1u");
        assert_eq!(pane.keyboard_flags(), 1);

        pane.process(b"\x1b[<1u");
        assert_eq!(pane.keyboard_flags(), 0);
    }

    /// Popping more than was pushed is what a program does when it loses track,
    /// and it must not take the stack negative or panic.
    #[test]
    fn popping_past_the_bottom_of_the_stack_is_harmless() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        pane.process(b"\x1b[>1u\x1b[<99u");

        assert_eq!(pane.keyboard_flags(), 0);
    }

    #[test]
    fn a_set_request_honours_its_mode() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        pane.process(b"\x1b[>1u");
        // Mode 2 adds bits to what is already there.
        pane.process(b"\x1b[=4;2u");
        assert_eq!(pane.keyboard_flags(), 5);

        // Mode 3 clears them.
        pane.process(b"\x1b[=1;3u");
        assert_eq!(pane.keyboard_flags(), 4);

        // Mode 1 replaces outright.
        pane.process(b"\x1b[=2;1u");
        assert_eq!(pane.keyboard_flags(), 2);
    }

    /// A program asks what it is getting before deciding what to ask for, and
    /// blocks on the answer the way it blocks on DA1.
    #[test]
    fn process_reports_the_flags_currently_in_effect() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        assert_eq!(pane.process(b"\x1b[?u"), b"\x1b[?0u".to_vec());

        pane.process(b"\x1b[>5u");

        assert_eq!(pane.process(b"\x1b[?u"), b"\x1b[?5u".to_vec());
    }

    /// The stack is bounded, and overflowing it drops the oldest entry rather
    /// than growing without limit on a program that never pops. How deep it
    /// goes is the emulator's business; that it survives and empties is ours.
    #[test]
    fn an_overflowing_keyboard_stack_drops_its_oldest_entry() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        for _ in 0..64 {
            pane.process(b"\x1b[>1u");
        }
        assert_eq!(pane.keyboard_flags(), 1);

        for _ in 0..64 {
            pane.process(b"\x1b[<1u");
        }

        assert_eq!(pane.keyboard_flags(), 0);
    }
}

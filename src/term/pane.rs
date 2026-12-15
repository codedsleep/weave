//! `Pane`: one program's terminal, as the rest of weave sees it.
//!
//! A pane is an id, an [`Emulator`] and a flag saying whether it has changed
//! since it was last drawn. The emulator does the terminal's work — parsing
//! output, keeping the screen, answering queries, tracking the keyboard
//! protocol — and keeps a copy of its grid in weave's own cells, refreshed by
//! the first read after a write that the program is not holding the screen
//! through. So everything here that reads the screen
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

    /// When this pane's program will have held its screen for too long, if
    /// it is holding it. See [`crate::term::emulator`] on holds.
    pub fn hold_deadline(&self) -> Option<std::time::Instant> {
        self.emulator.hold_deadline()
    }

    /// Take the screen back from a program that has held it too long,
    /// returning whether it had.
    pub fn end_overdue_hold(&mut self, now: std::time::Instant) -> bool {
        let ended = self.emulator.end_overdue_hold(now);
        self.dirty |= ended;

        ended
    }

    /// One cell of the visible grid.
    pub fn cell(&self, col: u16, row: u16) -> Option<Cell> {
        self.emulator.mirror().grid().get(col, row).copied()
    }

    /// A single pane owns the full width between two borders. Replace every
    /// cell, so neither clearing the whole surface first nor checking the
    /// old cells for wide glyphs is necessary.
    pub(crate) fn draw_full(
        &self,
        surface: &mut Surface,
        rect: Rect,
    ) -> Option<Vec<super::emulator::RowId>> {
        if rect.x != 0 || rect.y != 0 || rect.w != surface.width || rect.h > surface.height {
            return None;
        }
        let rect = rect.content();
        let mirror = self.emulator.mirror();
        let grid = mirror.grid();
        if (grid.width, grid.height) != (rect.w, rect.h) || self.size() != (rect.w, rect.h) {
            return None;
        }
        let width = usize::from(surface.width);
        let mut rows = surface.cells.chunks_exact_mut(width);
        rows.next()?.fill(Cell::default());
        for cells in grid.cells.chunks_exact(width - 2) {
            let row = rows.next()?;
            row[0] = Cell::default();
            row[1..width - 1].copy_from_slice(cells);
            row[width - 1] = Cell::default();
        }
        surface.cells[(usize::from(grid.height) + 1) * width..].fill(Cell::default());
        Some(mirror.row_ids().to_vec())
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

            // Nearly every row lands on cells that hold nothing wide: the
            // surface was cleared for this frame and no pane has drawn there
            // yet. Then there is no other half for `set` to look after, and
            // the row can be copied across in one go.
            if let (Some(span), Some(cells)) = (
                surface.row_mut(dst_x, y, width),
                cells.get(..usize::from(width)),
            ) {
                if span.iter().all(|cell| cell.is_narrow_ascii()) {
                    span.copy_from_slice(cells);
                    if let Some(last) = span.last_mut() {
                        *last = clip_wide(*last, false);
                    }
                    continue;
                }
            }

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
    use proptest::prelude::*;

    use super::{CursorPos, Pane};
    use crate::backend::PaneId;
    use crate::layout::geometry::Rect;
    use crate::term::cell::Cell;
    use crate::term::surface::{char_width, Surface};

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

    /// What `blit_into` has to come out as: every cell written through
    /// `Surface::set`, which is what looks after the other half of a wide
    /// character it lands on.
    fn blit_cell_by_cell(pane: &Pane, surface: &mut Surface, rect: Rect) {
        let (cols, rows) = pane.size();
        let (width, height) = (cols.min(rect.w), rows.min(rect.h));

        for row in 0..height {
            for col in 0..width {
                let mut cell = pane.cell(col, row).expect("cell is on the grid");
                if col + 1 == width && char_width(cell.ch) == 2 {
                    cell.ch = ' ';
                }
                surface.set(rect.x + col, rect.y + row, cell);
            }
        }
    }

    proptest! {
        /// A row is copied across whole when nothing wide is in its way, and
        /// written cell by cell when something is. Which of the two a row
        /// got must not show: over a clear surface, over another pane's wide
        /// characters, clipped, and hanging off the surface's edge.
        #[test]
        fn a_row_copied_whole_lands_as_one_written_cell_by_cell(
            under in proptest::collection::vec(0_usize..5, 1..12),
            over in proptest::collection::vec(0_usize..5, 1..12),
            (x, y, w, h) in (0_u16..14, 0_u16..8, 0_u16..14, 0_u16..8),
        ) {
            const TEXT: [&str; 5] = [
                "plain ascii text ",
                "\u{754c}\u{754c}\u{754c} ",
                "a\u{754c}b\u{1f600}c ",
                "\u{2500}\u{2502}\u{250c} ",
                "\r\n",
            ];
            let write = |pane: &mut Pane, picks: &[usize]| {
                for pick in picks {
                    pane.process(TEXT[*pick].as_bytes());
                }
            };
            let mut below = Pane::new(PaneId(1), 16, 8);
            write(&mut below, &under);
            let mut pane = Pane::new(PaneId(2), 12, 6);
            write(&mut pane, &over);
            let rect = Rect { x, y, w, h };

            let mut copied = Surface::new(16, 8);
            below.cells_into(&mut copied, 0, 0);
            let mut written = copied.clone();

            pane.blit_into(&mut copied, rect);
            blit_cell_by_cell(&pane, &mut written, rect);

            prop_assert_eq!(copied, written);
        }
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

    #[test]
    fn a_device_attributes_query_without_a_parameter_is_answered() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        assert_eq!(pane.process(b"\x1b[c"), b"\x1b[?1;2c".to_vec());
    }

    /// Replies come back in the order the queries were asked, which is the
    /// only way a program can tell which answer is which.
    #[test]
    fn several_queries_in_one_read_are_answered_in_order() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        assert_eq!(
            pane.process(b"\x1b[>c\x1b[5n\x1b[6n"),
            b"\x1b[>0;10;1c\x1b[0n\x1b[1;1R".to_vec()
        );
    }

    /// A PTY read ends wherever the kernel's buffer did, which is as often as
    /// not in the middle of a sequence.
    #[test]
    fn a_query_split_across_reads_is_still_answered() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        assert_eq!(pane.process(b"out\x1b["), Vec::<u8>::new());
        assert_eq!(pane.process(b"0c"), b"\x1b[?1;2c".to_vec());
    }

    #[test]
    fn a_cursor_move_split_across_reads_still_lands() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        pane.process(b"\x1b[12;");
        pane.process(b"34f");

        assert_eq!(pane.cursor(), Some(CursorPos { col: 33, row: 11 }));
    }

    /// Only a plain numeric HVP is a cursor move. A private-marker sequence
    /// that happens to end in `f` means something else entirely.
    #[test]
    fn a_private_sequence_ending_in_f_does_not_move_the_cursor() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        pane.process(b"ab\x1b[?7f");

        assert_eq!(pane.cursor(), Some(CursorPos { col: 2, row: 0 }));
    }

    /// `CSI number u` is how the keyboard protocol spells a *key*, not a
    /// request about it. Nothing sends one to a terminal, and taking it for a
    /// request would change the pane's flags behind its program's back.
    #[test]
    fn a_bare_numeric_csi_u_is_not_a_keyboard_request() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        assert_eq!(pane.process(b"\x1b[27u"), Vec::<u8>::new());
        assert_eq!(pane.keyboard_flags(), 0);
    }

    /// An ESC inside a string sequence ends it and starts a new sequence, as
    /// it does in xterm. Otherwise an unterminated title would hide the DA1
    /// fence a shell is blocked on.
    #[test]
    fn an_escape_inside_a_string_sequence_aborts_it() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        assert_eq!(pane.process(b"\x1b]2;title\x1b[0c"), b"\x1b[?1;2c".to_vec());
    }

    /// A program that opens a string sequence and never closes it must not be
    /// able to make its pane hold everything it prints from then on, or to
    /// keep the rest of its output off the screen once it does close it.
    #[test]
    fn an_unterminated_string_sequence_does_not_swallow_the_stream() {
        let mut pane = Pane::new(PaneId(1), 80, 24);

        let mut flood = b"\x1b]2;".to_vec();
        flood.resize(flood.len() + (1 << 20), b'x');
        for chunk in flood.chunks(8192) {
            assert_eq!(pane.process(chunk), Vec::<u8>::new());
        }
        pane.process(b"\x07hello");

        assert_eq!(pane.capture_lines(), ["hello"]);
        assert!(
            pane.title().map_or(0, str::len) <= 4096,
            "a megabyte of title was kept"
        );
    }

    /// The exact burst fish sends after its greeting: feature probes, fenced
    /// by the DA1 it blocks on until every terminal's answer has had time to
    /// arrive.
    ///
    /// This pins the whole reply, because what a pane claims is as much a
    /// part of its behaviour as what it draws. The keyboard probe and the DA1
    /// are answered as they always were. Two more are answered now: the
    /// terminal's name, which is weave's own, and the one terminfo capability
    /// fish asks about (`indn`, scroll forward by a count), which the emulator
    /// does implement. The background colour query between them is not, since
    /// a pane has no colour of its own to report. Anything further appearing
    /// here is the emulator claiming something new on weave's behalf, and
    /// needs the same question asked of it: is it true?
    #[test]
    fn a_shell_probe_burst_gets_the_answers_weave_can_stand_behind() {
        let mut pane = Pane::new(PaneId(1), 80, 24);
        let burst =
            b"\x1b[?u\x1b[>0q\x1b]11;?\x1b\\\x1b[?1049h\x1bP+q696e646e\x1b\\\x1b[?1049l\x1b[0c";

        let expected = [
            // Kitty keyboard flags in effect: none.
            "\x1b[?0u",
            // XTVERSION.
            concat!("\x1bP>|weave ", env!("CARGO_PKG_VERSION"), "\x1b\\"),
            // XTGETTCAP `indn` = `\E[%p1%dS`.
            "\x1bP1+r696E646E=5C455B257031256453\x1b\\",
            // DA1.
            "\x1b[?1;2c",
        ]
        .concat();

        assert_eq!(
            String::from_utf8_lossy(&pane.process(burst)),
            expected.as_str()
        );
    }

    /// A reply is written to the program's input. A query whose answer
    /// contains text the program chose is therefore a way to type into
    /// whatever reads that input next — a shell, once the program exits. The
    /// title report is the classic one: set the title to a command, ask for
    /// it back. Each of these must go unanswered.
    #[test]
    fn nothing_a_program_writes_can_be_read_back_as_input() {
        let queries: [(&str, &[u8]); 9] = [
            ("title report", b"\x1b]2;rm -rf ~\x07\x1b[21t"),
            ("icon title report", b"\x1b]1;rm -rf ~\x07\x1b[20t"),
            ("clipboard read", b"\x1b]52;c;?\x07"),
            ("answerback", b"\x05"),
            ("screen checksum", b"evil\x1b[1;1;1;1;1;4*y"),
            ("foreground colour", b"\x1b]10;?\x07"),
            ("background colour", b"\x1b]11;?\x1b\\"),
            ("cursor colour", b"\x1b]12;?\x07"),
            ("working directory", b"\x1b]7;file:///tmp/evil\x07\x1b]7;?\x07"),
        ];

        for (name, query) in queries {
            let mut pane = Pane::new(PaneId(1), 80, 24);

            assert_eq!(
                String::from_utf8_lossy(&pane.process(query)),
                "",
                "{name} was answered"
            );
        }
    }

    /// Requests for things a pane does not have: a size in pixels, a colour
    /// scheme, somewhere to put an image. Silence is the answer.
    #[test]
    fn what_a_pane_cannot_do_it_does_not_answer_for() {
        let queries: [(&str, &[u8]); 5] = [
            ("window size in pixels", b"\x1b[14t"),
            ("window size in cells", b"\x1b[18t"),
            ("cell size in pixels", b"\x1b[16t"),
            ("colour scheme", b"\x1b[?996n"),
            (
                "kitty graphics support",
                b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\",
            ),
        ];

        for (name, query) in queries {
            let mut pane = Pane::new(PaneId(1), 80, 24);

            assert_eq!(
                String::from_utf8_lossy(&pane.process(query)),
                "",
                "{name} was answered"
            );
        }
    }

    /// The queries the emulator answers out of its own state, with no say
    /// from weave. They are pinned so that a change of emulator version that
    /// changes what a pane tells its program shows up here rather than in a
    /// program behaving differently. Every one is built from digits and fixed
    /// text; none carries a string the program supplied.
    #[test]
    fn the_emulator_answers_these_from_its_own_state() {
        let queries: [(&str, &[u8], &str); 7] = [
            ("DA3", b"\x1b[=c", "\x1bP!|00000000\x1b\\"),
            ("DECID", b"\x1bZ", "\x1b[?1;2c"),
            ("extended cursor position", b"ab\x1b[?6n", "\x1b[?1;3;1R"),
            ("mode report", b"\x1b[?25$p", "\x1b[?25;1$y"),
            ("current SGR", b"\x1b[1;31m\x1bP$qm\x1b\\", "\x1bP1$r0;1;31m\x1b\\"),
            ("cursor style", b"\x1bP$q q\x1b\\", "\x1bP1$r2 q\x1b\\"),
            (
                "kitty clipboard read",
                b"\x1b]5522;type=read;Lg==\x1b\\",
                "\x1b]5522;type=read:status=EPERM\x1b\\",
            ),
        ];

        for (name, query, reply) in queries {
            let mut pane = Pane::new(PaneId(1), 80, 24);

            assert_eq!(String::from_utf8_lossy(&pane.process(query)), reply, "{name}");
        }

        // A palette entry is answered from the emulator's default palette,
        // which is not the palette of the terminal weave is drawn in. The
        // colour is left unpinned for that reason; the shape is what a
        // program parses.
        let mut pane = Pane::new(PaneId(1), 80, 24);
        let palette = pane.process(b"\x1b]4;1;?\x07");
        let palette = String::from_utf8_lossy(&palette);
        assert!(
            palette.starts_with("\x1b]4;1;rgb:") && palette.ends_with('\x07'),
            "{palette:?}"
        );
    }

    /// What a pane is sent between two frames: output, or a new size.
    #[derive(Debug, Clone)]
    enum Step {
        Output(Vec<u8>),
        Resize(u16, u16),
    }

    /// The pieces escape sequences are made of, so that random output spends
    /// its time inside the parser's states rather than printing noise.
    const FRAGMENTS: &[&[u8]] = &[
        b"\x1b[", b"\x1b]", b"\x1bP", b"\x1b_", b"\x1b^", b"\x1b\\", b"\x07", b"\x1b",
        b"\x1b[?", b"\x1b[>", b"\x1b[<", b"\x1b[=", b"\x1b(0", b"\x1b7", b"\x1b8", b"\x1bM",
        b";", b":", b"0", b"1", b"2", b"9", b"38", b"48", b"1049", b"2026", b"65535", b"99999999",
        b"m", b"H", b"f", b"J", b"K", b"L", b"M", b"P", b"@", b"X", b"S", b"T", b"r", b"h", b"l",
        b"n", b"c", b"u", b"t", b"q", b"$p", b" q", b"A", b"B", b"C", b"D", b"E", b"G", b"d",
        b"\r", b"\n", b"\t", b"\x08", b"\x0e", b"\x0f", b"\x7f", b"\x00", b"\x9b", b"\x90",
        b"text", b" ", "\u{754c}".as_bytes(), "\u{1f600}".as_bytes(), "e\u{301}".as_bytes(),
        "\u{1f468}\u{200d}\u{1f469}".as_bytes(), "\u{fe0f}".as_bytes(), b"\xff", b"\xc3", b"\xf0\x9f",
        // Characters the emulator and the renderer measure differently.
        "\u{2764}".as_bytes(), "\u{2764}\u{fe0f}".as_bytes(), "\u{1f1ec}\u{1f1e7}".as_bytes(),
        "\u{200d}".as_bytes(), "\u{fe0e}".as_bytes(), "\u{1f3fd}".as_bytes(), "\u{261d}".as_bytes(),
    ];

    fn step() -> impl Strategy<Value = Step> {
        let fragment = prop_oneof![
            4 => proptest::sample::select(FRAGMENTS).prop_map(<[u8]>::to_vec),
            1 => proptest::collection::vec(any::<u8>(), 0..24),
        ];
        let output = proptest::collection::vec(fragment, 0..48)
            .prop_map(|pieces| Step::Output(pieces.concat()));

        prop_oneof![
            6 => output,
            1 => (0_u16..140, 0_u16..50).prop_map(|(cols, rows)| Step::Resize(cols, rows)),
        ]
    }

    proptest! {
        /// A pane's output is whatever its program writes, and a program can
        /// write anything. Whatever arrives, at whatever size, the pane has
        /// to stay standing, keep the size it was last given, and hand the
        /// renderer rows it can draw.
        #[test]
        fn no_output_or_resize_breaks_a_pane(steps in proptest::collection::vec(step(), 1..40)) {
            let mut pane = Pane::new(PaneId(1), 40, 12);
            let mut expected = (40, 12);

            for step in &steps {
                match step {
                    Step::Output(bytes) => {
                        pane.process(bytes);
                    }
                    Step::Resize(cols, rows) => {
                        pane.resize(*cols, *rows);
                        expected = ((*cols).max(super::MIN_GRID), (*rows).max(super::MIN_GRID));
                    }
                }

                let (cols, rows) = pane.size();
                prop_assert_eq!((cols, rows), expected);
                prop_assert!(pane.capture_lines().len() <= usize::from(rows));

                for row in 0..rows {
                    for col in 0..cols {
                        let here = pane.cell(col, row).expect("cell is on the grid");
                        let followed = pane
                            .cell(col + 1, row)
                            .is_some_and(Cell::is_continuation);
                        let wide = !here.is_continuation() && char_width(here.ch) == 2;
                        prop_assert_eq!(wide, followed, "row {} col {}: {:?}", row, col, here.ch);
                    }
                }

                if let Some(cursor) = pane.cursor() {
                    prop_assert!(cursor.col < cols && cursor.row < rows);
                }
            }
        }
    }
}

//! The terminal emulator behind a pane, and the only file that knows which
//! one it is.
//!
//! Emulation is libghostty-vt: the terminal core of Ghostty, as a C library.
//! It parses a program's output, keeps the screen, and answers the queries a
//! program blocks on. Everything else in weave talks to [`Emulator`] and sees
//! weave's own types, so no libghostty type is named outside this module.
//!
//! # The mirror
//!
//! The compositor reads every cell of every visible pane on every frame, and
//! it takes its panes by shared reference. Reading the library per cell per
//! frame would mean a foreign call for each of them, through an iterator that
//! has to be borrowed mutably. So the emulator keeps a plain copy of the
//! visible grid in weave's own [`Cell`] model, along with each row as text for
//! `capture-pane`, and reads are slice lookups.
//!
//! The copy is brought up to date by the first read after a write, not by the
//! write. A program that floods its terminal is read from many times between
//! two frames, and refreshing on each read costs more than parsing it does;
//! refreshed on demand, however much arrived between two frames costs one
//! pass over the rows that changed, and a pane nobody is looking at costs
//! none. That puts the copy behind a `RefCell`, so that a reader holding
//! `&self` can refresh it. A pane already belongs to one thread, so nothing
//! is given up for it, and `Screen::catch_up` is the only place that borrows
//! it mutably.
//!
//! # Reading a cell once
//!
//! A cell comes out of the library as an opaque value, and every question
//! about it — its character, its width, which style it points at — is a call
//! into the library. Asked of every cell of a pane, those calls are most of
//! what a refresh costs, and a pane that scrolls by a line has every row
//! marked changed while showing almost nothing it was not already showing.
//!
//! The answers depend on the cell's value and nothing else, so the mirror
//! keeps each value beside what it was read as, and a cell that turns up
//! again is not asked twice. There is no way to look a value up by its bits,
//! which are the library's own business, so it is compared with the three
//! places it is most likely to have been seen: where the same row was before
//! the screen scrolled, where this cell was last time, and the cell to its
//! left. A scroll, a redraw in place and a run of blanks each land on one of
//! them. Anything else is read from the library as before.
//!
//! What a style id stands for is the one answer that does depend on more than
//! the cell, and it is never kept: every run of styled cells looks its style
//! up afresh. A row with no styled cell and no cluster in it is therefore
//! decided by its values alone, and when such a row turns up whole — moved up
//! by a scroll, or marked changed without having changed — it is copied from
//! where it was, or left where it is, without a cell of it being looked at.
//!
//! # Holds
//!
//! A program that redraws its screen in several writes can ask its terminal
//! to keep showing the last finished frame until it is done: synchronized
//! output, DEC private mode 2026. weave is such a program itself, and a weave
//! running in a pane of another one, on the far side of an SSH connection,
//! has every frame it paints arrive a packet at a time. Drawn as it stood
//! between two packets, the pane shows the top of one frame over the bottom
//! of the last, with the cursor parked wherever the painting had got to.
//!
//! So the mirror is not refreshed while a hold is on, and the cursor is
//! reported where it was when the hold began. What the mirror holds through a
//! hold has to be the screen as it was at the moment the hold began, and that
//! moment is in the middle of a write: the end of one frame and the start of
//! the next arrive together more often than not. libghostty calls back at
//! exactly that point, and the mirror is brought up to date from inside the
//! callback, which is why it lives where the callback can reach it. Checking
//! the mode before each draw instead would show nothing at all of a program
//! that ends one hold and begins the next between two draws, which is every
//! program that animates.
//!
//! The terminal has no clock, so a hold ends when the program ends it, when
//! the grid is resized, or when [`Emulator::end_overdue_hold`] is called
//! after [`HOLD_LIMIT`]: a program that dies holding must not take its pane's
//! screen with it.
//!
//! # Effects
//!
//! libghostty calls back for anything a program asks of its terminal. Four
//! are registered: writing a reply to the PTY, saying what kind of terminal
//! this is, saying what it is called, and holding the screen. Every other
//! request — the bell, the
//! clipboard, window size, the colour scheme — is left without a handler,
//! which libghostty treats as the request being ignored. Silence is how a
//! terminal says "unsupported", and weave forwards none of those to the
//! terminal it is drawn in.
//!
//! The name is there because that one question cannot be left unanswered:
//! without a handler libghostty answers it as `libghostty`, and a program
//! that goes looking for Ghostty by name would find it and expect Ghostty.
//!
//! Some queries libghostty answers from its own state with no handler at all
//! — cursor position, mode reports, the current SGR, its terminfo
//! capabilities, palette entries. Those replies are forwarded as they come.
//! Which queries answer, and that none of the ones able to put a program's
//! own text back on its input do, is pinned by the tests in
//! [`crate::term::pane`].

use std::cell::{Cell as Flag, Ref, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crossterm::style::Color;
use libghostty_vt::color::{PaletteIndex, Rgb};
use libghostty_vt::effect::{
    ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType, OnDeviceAttributes,
    OnPtyWrite, OnRenderHold, OnXtversion, PrimaryDeviceAttributes, SecondaryDeviceAttributes,
    TertiaryDeviceAttributes,
};
use libghostty_vt::mode::Mode;
use libghostty_vt::render::{CellIterator, Dirty, RowIteration, RowIterator};
use libghostty_vt::screen::{cell, Cell as RawCell, CellContentTag, CellWide};
use libghostty_vt::style::{Id as StyleId, Style, StyleColor, Underline};
use libghostty_vt::{Error, RenderState, Terminal};

use crate::term::cell::{Cell, CellAttrs};
use crate::term::surface::{char_width, Surface};

/// The version of libghostty-vt this binary was built with.
///
/// Read from the library rather than from the build, so it is what is linked.
/// A report of a pane drawn wrongly needs it before anything else.
pub fn version() -> String {
    libghostty_vt::build_info::version_string()
        .to_string_lossy()
        .into_owned()
}

/// Where a pane's program has its cursor, in grid coordinates from the top
/// left.
///
/// Named fields because the two orders are both in use nearby: weave's own
/// code says `(x, y)` and terminal protocols say row then column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPos {
    pub col: u16,
    pub row: u16,
}

/// What weave tells a program it is, in answer to a device attributes query.
///
/// A VT100 with the advanced video option, firmware 10. It is the least a
/// program can be told that still gets it to draw in colour, and it promises
/// nothing the renderer does not deliver. libghostty's own default answer is
/// a VT220 with a longer feature list.
const IDENTITY: DeviceAttributes = DeviceAttributes {
    primary: PrimaryDeviceAttributes::new(ConformanceLevel::VT100, &[DeviceAttributeFeature(2)]),
    secondary: SecondaryDeviceAttributes {
        device_type: DeviceType::VT100,
        firmware_version: 10,
        rom_cartridge: 1,
    },
    tertiary: TertiaryDeviceAttributes { unit_id: 0 },
};

/// What weave calls itself when a program asks its terminal's name.
const NAME: &str = concat!("weave ", env!("CARGO_PKG_VERSION"));

/// How long a program may hold its pane's screen before the hold is ended
/// for it.
///
/// A second is what Ghostty allows, and is a long time for a frame: nothing
/// that is still drawing takes it, and a program that died holding has its
/// pane back before anyone has wondered where it went.
pub const HOLD_LIMIT: Duration = Duration::from_secs(1);

/// The state libghostty's callbacks write into.
///
/// It lives inside the terminal, which hands it back between writes.
struct Effects {
    /// Bytes owed to the PTY, in the order the program asked for them.
    replies: Vec<u8>,
    /// The pane's screen as weave holds it, shared with the [`Emulator`].
    screen: Rc<Screen>,
}

/// What weave holds of a pane's screen, and whether it may be brought up to
/// date.
///
/// Shared between the [`Emulator`], which reads it, and the terminal's
/// [`Effects`], because a hold begins in the middle of a write and the screen
/// has to be read at that moment. See the module documentation.
struct Screen {
    mirror: RefCell<Mirror>,
    /// Whether the terminal has changed since the mirror last read it.
    stale: Flag<bool>,
    /// Whether a failed refresh has been reported, so a pane that cannot be
    /// read says so once rather than on every frame.
    faulted: Flag<bool>,
    /// The hold the program has on the screen, if it has one.
    hold: Flag<Option<Hold>>,
}

/// A program's hold on its screen.
#[derive(Clone, Copy)]
struct Hold {
    since: Instant,
    /// Where the cursor was when the hold began, `None` if it was hidden.
    /// A frame is painted by moving the cursor about, so where it is during
    /// a hold says only how far the painting has got.
    cursor: Option<CursorPos>,
}

impl Screen {
    /// Bring the mirror up to date with `terminal`, if anything was written
    /// since it was last read.
    ///
    /// Never panics, because one caller is a callback out of C: a mirror
    /// somebody is in the middle of reading is left as it is.
    fn catch_up(&self, terminal: &Terminal<'_>) {
        if !self.stale.get() {
            return;
        }
        let Ok(mut mirror) = self.mirror.try_borrow_mut() else {
            return;
        };

        match mirror.refresh(terminal) {
            Ok(()) => {
                self.stale.set(false);
                self.faulted.set(false);
            }
            // The mirror keeps whatever it last read, and stays marked
            // stale so the next read tries again. A pane that cannot be
            // refreshed is drawn as it was, which is better than not at
            // all.
            Err(error) if !self.faulted.get() => {
                self.faulted.set(true);
                tracing::error!(%error, "could not read the terminal's screen");
            }
            Err(_) => {}
        }
    }
}

/// The cursor as the terminal has it this instant.
fn cursor_of(terminal: &Terminal<'_>) -> Option<CursorPos> {
    if !terminal.is_cursor_visible().ok()? {
        return None;
    }

    Some(CursorPos {
        col: terminal.cursor_x().ok()?,
        row: terminal.cursor_y().ok()?,
    })
}

impl OnPtyWrite for Effects {
    fn on_pty_write<'t>(&mut self, _terminal: &'t Terminal<'_>, data: &'t [u8]) {
        self.replies.extend_from_slice(data);
    }
}

impl OnDeviceAttributes for Effects {
    fn on_device_attributes(&mut self, _terminal: &Terminal<'_>) -> Option<DeviceAttributes> {
        Some(IDENTITY)
    }
}

impl OnXtversion for Effects {
    fn on_xtversion<'t>(&mut self, _terminal: &'t Terminal<'_>) -> Option<&'t [u8]> {
        Some(NAME.as_bytes())
    }
}

impl OnRenderHold for Effects {
    /// Called from inside a write, at the byte that begins or ends a hold.
    ///
    /// This runs in a callback out of C, where a panic takes the process
    /// down, so nothing here can fail loudly.
    fn on_render_hold(&mut self, terminal: &Terminal<'_>, held: bool) {
        if held {
            // Nothing after this point in the write has been parsed yet, so
            // the terminal holds exactly the frame the program wants left
            // up.
            self.screen.catch_up(terminal);
            self.screen.hold.set(Some(Hold {
                since: Instant::now(),
                cursor: cursor_of(terminal),
            }));
        } else {
            self.screen.hold.set(None);
            // Whatever was drawn under the hold can be read now.
            self.screen.stale.set(true);
        }
    }
}

pub struct Emulator {
    terminal: Terminal<'static>,
    /// The grid's size, kept here so that asking for it reads nothing.
    cols: u16,
    rows: u16,
    screen: Rc<Screen>,
}

/// weave's copy of a terminal's visible screen. See the module documentation.
pub struct Mirror {
    render: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    held: Held,
    /// How many times the terminal has been read.
    #[cfg(test)]
    refreshes: usize,
}

/// The part of a [`Mirror`] that is weave's own: what it holds of the screen,
/// apart from the handles it reads the library through.
struct Held {
    /// One cell per column.
    grid: Surface,
    /// Identity follows an exact row copy, including when it scrolls.
    row_ids: Vec<RowId>,
    /// Each row as plain text, trailing blanks trimmed.
    lines: Vec<String>,
    /// What each cell of `grid` was read from, and as. See the module
    /// documentation.
    seen: Seen,
    /// Reused for holding one row's cells as the library gave them.
    raws: Vec<RawCell>,
    /// Reused for holding what one row's cells were read as.
    reads: Vec<Reading>,
    /// Reused for reading one cell's grapheme cluster.
    cluster: String,
    /// How many cells the library has been asked about.
    #[cfg(test)]
    cells_asked: usize,
}

impl Emulator {
    /// A blank terminal of `cols` by `rows`, neither of which may be zero.
    pub fn new(cols: u16, rows: u16) -> Result<Self, Error> {
        let mut terminal = Terminal::new(cols, rows)?;

        terminal
            // weave keeps no scrollback, so the viewport is always the whole
            // of what the emulator holds.
            .set_scrollback_max_bytes(Some(0))?
            // The library speaks the kitty graphics protocol unless told not
            // to, and would answer a program's probe for it with "OK". A pane
            // is redrawn through a grid of characters and has nowhere to put
            // an image.
            .set_kitty_image_storage_limit(Some(0))?;

        let screen = Rc::new(Screen {
            mirror: RefCell::new(Mirror {
                render: RenderState::new()?,
                rows: RowIterator::new()?,
                cells: CellIterator::new()?,
                held: Held {
                    grid: Surface::new(cols, rows),
                    row_ids: vec![RowId::new(); usize::from(rows)],
                    lines: vec![String::new(); usize::from(rows)],
                    seen: Seen::new(cols, rows),
                    raws: Vec::new(),
                    reads: Vec::new(),
                    cluster: String::new(),
                    #[cfg(test)]
                    cells_asked: 0,
                },
                #[cfg(test)]
                refreshes: 0,
            }),
            stale: Flag::new(true),
            faulted: Flag::new(false),
            hold: Flag::new(None),
        });

        terminal
            .register_effects(Effects {
                replies: Vec::new(),
                screen: Rc::clone(&screen),
            })?
            .with_on_pty_write()?
            .with_on_device_attributes()?
            .with_on_xtversion()?
            .with_on_render_hold()?;

        Ok(Self {
            terminal,
            cols,
            rows,
            screen,
        })
    }

    /// Feed program output to the terminal, returning the bytes it owes back.
    ///
    /// Programs block on the answers — a shell holds its prompt until its
    /// device attributes probe comes back — so the caller has to write them
    /// to the PTY. They are in the order the queries appeared in the stream,
    /// each answered against the screen as it was at that point.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        // Before the write as well as after: a hold that begins part way
        // through it reads the screen there and then, and has to know that
        // what came before it in the same write has not been read.
        self.screen.stale.set(true);
        self.terminal.vt_write(bytes);
        self.screen.stale.set(true);

        self.terminal
            .effect_handler_mut::<Effects>()
            .map(|effects| std::mem::take(&mut effects.replies))
            .unwrap_or_default()
    }

    /// Change the grid to `cols` by `rows`.
    ///
    /// The primary screen reflows wrapped lines. A size the library refuses
    /// leaves the old one in place, and [`Emulator::size`] keeps reporting it.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        // Cell size in pixels is for image protocols and pixel size reports,
        // neither of which a pane answers, and weave does not know it anyway.
        if let Err(error) = self.terminal.resize(cols, rows, 0, 0) {
            tracing::error!(%error, cols, rows, "terminal refused a resize");
        }

        // Asked rather than assumed, so that a refused resize is not reported
        // as the size the pane now has.
        if let (Ok(cols), Ok(rows)) = (self.terminal.cols(), self.terminal.rows()) {
            self.cols = cols;
            self.rows = rows;
        }
        self.screen.stale.set(true);
    }

    /// The grid's `(cols, rows)`.
    pub const fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// The cursor, or `None` while the program has it hidden.
    ///
    /// Through a hold it is where the hold found it, like the rest of the
    /// screen.
    pub fn cursor(&self) -> Option<CursorPos> {
        match self.screen.hold.get() {
            Some(hold) => hold.cursor,
            None => cursor_of(&self.terminal),
        }
    }

    /// When the program's hold on the screen will have lasted too long, if
    /// it has one.
    pub fn hold_deadline(&self) -> Option<Instant> {
        self.screen.hold.get().map(|hold| hold.since + HOLD_LIMIT)
    }

    /// End a hold that has outlasted [`HOLD_LIMIT`], returning whether there
    /// was one to end.
    ///
    /// The mode is turned off as well as the hold forgotten. Left on, the
    /// program's next request for a hold would be a request for one it
    /// already has, and would not be heard.
    pub fn end_overdue_hold(&mut self, now: Instant) -> bool {
        if self.hold_deadline().is_none_or(|deadline| now < deadline) {
            return false;
        }

        if let Err(error) = self.terminal.set_mode(Mode::SYNC_OUTPUT, false) {
            tracing::error!(%error, "could not end a hold on the terminal's screen");
        }
        self.screen.hold.set(None);
        self.screen.stale.set(true);

        true
    }

    /// The window title the program set, empty if it has not set one.
    pub fn title(&self) -> &str {
        // The bytes are the program's, so nothing promises they are text.
        self.terminal
            .title()
            .ok()
            .and_then(|title| std::str::from_utf8(title).ok())
            .unwrap_or_default()
    }

    /// The kitty keyboard flags in effect, zero for the legacy encoding.
    pub fn keyboard_flags(&self) -> u8 {
        self.terminal
            .kitty_keyboard_flags()
            .map_or(0, |flags| flags.bits())
    }

    /// The visible screen, brought up to date if anything was written since
    /// it was last read, unless the program is holding it.
    ///
    /// Hold what this returns only for as long as the read takes. It is a
    /// `RefCell` borrow, and the next refresh needs the cell to itself.
    pub fn mirror(&self) -> Ref<'_, Mirror> {
        if self.screen.hold.get().is_none() {
            self.screen.catch_up(&self.terminal);
        }

        self.screen.mirror.borrow()
    }

    /// How many rows of history the terminal is holding.
    #[cfg(test)]
    fn scrollback_rows(&self) -> usize {
        self.terminal.scrollback_rows().unwrap_or(usize::MAX)
    }

    /// How many times the mirror has read the terminal, without causing one.
    #[cfg(test)]
    fn refreshes(&self) -> usize {
        self.screen.mirror.borrow().refreshes
    }

    /// How many cells the library has been asked about, without causing a
    /// refresh.
    #[cfg(test)]
    fn cells_asked(&self) -> usize {
        self.screen.mirror.borrow().held.cells_asked
    }
}

impl Mirror {
    /// The visible grid.
    pub const fn grid(&self) -> &Surface {
        &self.held.grid
    }

    pub(crate) fn row_ids(&self) -> &[RowId] {
        &self.held.row_ids
    }

    /// The visible rows as text, top to bottom.
    pub fn lines(&self) -> &[String] {
        &self.held.lines
    }

    /// Read what has changed in `terminal` since the last call.
    fn refresh(&mut self, terminal: &Terminal<'_>) -> Result<(), Error> {
        #[cfg(test)]
        {
            self.refreshes += 1;
        }

        let snapshot = self.render.update(terminal)?;

        let cols = snapshot.cols()?;
        let rows = snapshot.rows()?;
        let held = &mut self.held;
        let resized = cols != held.grid.width || rows != held.grid.height;
        if resized {
            held.grid = Surface::new(cols, rows);
            held.row_ids = vec![RowId::new(); usize::from(rows)];
            held.lines.clear();
            held.lines.resize(usize::from(rows), String::new());
            // Nothing read at the old size says anything about a cell at the
            // new one.
            held.seen = Seen::new(cols, rows);
        }

        let width = usize::from(cols);
        let dirty = snapshot.dirty()?;
        // A fresh mirror is blank, so every row has to be read whatever the
        // terminal thinks has changed since the last one.
        let everything = resized || dirty == Dirty::Full;

        if (everything || dirty == Dirty::Partial) && width > 0 {
            let mut iteration = self.rows.update(&snapshot)?;
            let mut y = 0_usize;
            // How many rows up the screen has moved since it was last read,
            // once a row has been found that says.
            let mut scrolled: Option<usize> = None;

            while let Some(row) = iteration.next() {
                if y >= held.lines.len() {
                    break;
                }

                if everything || row.dirty()? {
                    held.raws.clear();
                    held.raws.extend(row.cells_raw()?.take(width));
                    if scrolled.is_none() {
                        scrolled = held.seen.rows_scrolled(y, &held.raws);
                    }
                    // The row this one was, if the screen scrolled and it is
                    // still on it.
                    let from = scrolled.filter(|by| *by > 0).map(|by| y + by);

                    held.read(row, &mut self.cells, y, from)?;
                }

                y += 1;
            }
        }

        // Clears the frame's flag and every row's. Neither is cleared by
        // reading, and a row left dirty is read again on every refresh.
        snapshot.clean()
    }
}

/// Equal identities guarantee equal cells, even across resizes and panes.
/// Multiple consumers can refresh the mirror between two rendered frames,
/// so the last refresh's dirty flags alone cannot tell us what to paint.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RowId(u64);

impl RowId {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl Held {
    /// Bring row `y` up to date with `row`, whose cells are in `self.raws`.
    ///
    /// `from` is the row this one was before the screen scrolled, when it has
    /// and that row was on it.
    fn read(
        &mut self,
        row: &RowIteration<'static, '_>,
        cells: &mut CellIterator<'static>,
        y: usize,
        from: Option<usize>,
    ) -> Result<(), Error> {
        let width = usize::from(self.grid.width);
        let start = y * width;

        // Marked changed, and exactly as it was.
        if self.seen.is_plain_row(y, &self.raws) {
            return Ok(());
        }

        // The row from further down, moved up whole.
        if let Some(from) = from.filter(|from| self.seen.is_plain_row(*from, &self.raws)) {
            let source = from * width;
            self.grid.cells.copy_within(source..source + width, start);
            let (above, below) = self.lines.split_at_mut(from);
            above[y].clone_from(&below[0]);
            self.seen.copy_row(from, y);
            self.row_ids[y] = self.row_ids[from];

            return Ok(());
        }

        // Left unread until the row is whole again, so that one given up on
        // half way is not taken for what was there before.
        let known = Known {
            was: from.and_then(|from| self.seen.row(from)),
            here: self.seen.row(y),
        };
        self.row_ids[y] = RowId::new();
        let read = read_row(
            row,
            &self.raws,
            cells,
            &known,
            &mut self.reads,
            &mut self.grid.cells[start..start + width],
            &mut self.lines[y],
            &mut self.cluster,
        );
        match read {
            Ok(asked) => {
                #[cfg(test)]
                {
                    self.cells_asked += asked;
                }
                #[cfg(not(test))]
                let _ = asked;
                self.seen.keep(y, &self.raws, &self.reads);

                Ok(())
            }
            Err(error) => {
                self.seen.forget(y);

                Err(error)
            }
        }
    }
}

/// Everything a cell says about itself.
///
/// All of it comes from the cell's own value, so two cells of the same value
/// read the same. What a style id stands for does not, and is not here.
#[derive(Clone, Copy)]
struct Reading {
    /// The second column of a wide character, which draws nothing of its own.
    tail: bool,
    /// The character to draw. A blank for a cell with no text.
    ch: char,
    /// Whether `ch` is only the first character of a longer cluster.
    cluster: bool,
    /// The background a cell erased under a colour carries in itself.
    bg: Option<Color>,
    /// The style to look up, for a cell that has one.
    style: Option<StyleId>,
}

impl Reading {
    /// A cell with nothing in it. What the rows nobody has read are made of.
    const BLANK: Self = Self {
        tail: false,
        ch: ' ',
        cluster: false,
        bg: None,
        style: None,
    };

    /// Ask the library about a cell.
    fn of(raw: RawCell) -> Result<Self, Error> {
        let (wide, tag, has_text, has_styling, style_id) = raw.get_multi((
            cell::Wide,
            cell::ContentTag,
            cell::HasText,
            cell::HasStyling,
            cell::StyleId,
        ))?;

        // The second column of a wide character. It takes the look of the
        // character it belongs to, so a run of wide text is one style.
        if wide == CellWide::SpacerTail {
            return Ok(Self {
                tail: true,
                ..Self::BLANK
            });
        }

        // A cell erased while a background colour was set has no text and no
        // style: the colour is stored in the cell itself. Missed, a cleared
        // screen comes out in the default background instead of the one the
        // program asked for.
        let bg = match tag {
            CellContentTag::BgColorPalette => Some(map_palette(raw.bg_color_palette()?)),
            CellContentTag::BgColorRgb => Some(map_rgb(raw.bg_color_rgb()?)),
            CellContentTag::Codepoint | CellContentTag::CodepointGrapheme => None,
        };

        // `SpacerHead` is the blank left at the end of a row when a wide
        // character did not fit and wrapped whole.
        let ch = if has_text && wide != CellWide::SpacerHead {
            // A cell holds one character. The rest of a cluster — combining
            // marks, joiners, variation selectors — is not drawn.
            match raw.codepoint() {
                Ok('\0') => ' ',
                Ok(ch) => ch,
                Err(_) => char::REPLACEMENT_CHARACTER,
            }
        } else {
            ' '
        };

        Ok(Self {
            tail: false,
            ch,
            cluster: tag == CellContentTag::CodepointGrapheme,
            bg,
            style: has_styling.then_some(style_id),
        })
    }

    /// Whether the cell is drawn from its own value alone, with nothing to
    /// look up for it.
    const fn is_plain(self) -> bool {
        self.style.is_none() && !self.cluster
    }
}

/// How much is known about a row of the mirror.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowSeen {
    /// Nothing: it has not been read, or reading it failed part way.
    Unread,
    /// Its cells, and that every one of them is drawn from its value alone.
    Plain,
    /// Its cells, some of which point at a style or a cluster.
    Styled,
}

/// What each cell of the mirror's grid was read from, and as.
struct Seen {
    width: usize,
    rows: Vec<RowSeen>,
    /// One per cell, or empty until a row has been read: a cell's value can
    /// only come from the library, so there is nothing to fill it with before.
    raws: Vec<RawCell>,
    /// One per cell.
    reads: Vec<Reading>,
}

impl Seen {
    fn new(cols: u16, rows: u16) -> Self {
        let (width, height) = (usize::from(cols), usize::from(rows));

        Self {
            width,
            rows: vec![RowSeen::Unread; height],
            raws: Vec::new(),
            reads: vec![Reading::BLANK; width * height],
        }
    }

    fn span(&self, y: usize) -> std::ops::Range<usize> {
        y * self.width..(y + 1) * self.width
    }

    /// The cells of row `y` and what they were read as, if it has been read.
    fn row(&self, y: usize) -> Option<(&[RawCell], &[Reading])> {
        if *self.rows.get(y)? == RowSeen::Unread {
            return None;
        }

        Some((self.raws.get(self.span(y))?, self.reads.get(self.span(y))?))
    }

    /// Whether row `y` was last read from exactly these cells.
    fn is_row(&self, y: usize, raws: &[RawCell]) -> bool {
        self.row(y).is_some_and(|(seen, _)| seen == raws)
    }

    /// Whether row `y` was last read from exactly these cells, and is drawn
    /// from them alone.
    fn is_plain_row(&self, y: usize, raws: &[RawCell]) -> bool {
        self.rows.get(y) == Some(&RowSeen::Plain) && self.is_row(y, raws)
    }

    /// Record what row `y` has just been read from, and as.
    fn keep(&mut self, y: usize, raws: &[RawCell], reads: &[Reading]) {
        // A row that came back some other length is not one a later row can
        // be held up against, so it is not kept at all.
        self.forget(y);
        let (Some(first), true) = (raws.first(), y < self.rows.len()) else {
            return;
        };
        if raws.len() != self.width || reads.len() != self.width {
            return;
        }
        if self.raws.is_empty() {
            self.raws.resize(self.reads.len(), *first);
        }

        let span = self.span(y);
        self.raws[span.clone()].copy_from_slice(raws);
        self.reads[span].copy_from_slice(reads);
        self.rows[y] = if reads.iter().all(|read| read.is_plain()) {
            RowSeen::Plain
        } else {
            RowSeen::Styled
        };
    }

    /// Row `to` is now what row `from` was.
    fn copy_row(&mut self, from: usize, to: usize) {
        let span = self.span(from);
        let start = self.span(to).start;

        self.raws.copy_within(span.clone(), start);
        self.reads.copy_within(span, start);
        self.rows[to] = self.rows[from];
    }

    fn forget(&mut self, y: usize) {
        if let Some(row) = self.rows.get_mut(y) {
            *row = RowSeen::Unread;
        }
    }

    /// How many rows the screen has scrolled up by since it was last read,
    /// going by row `y` of it, which now holds `new`.
    ///
    /// `None` when this row cannot say. A row of one cell repeated — a blank
    /// line above all — is the same as every other like it, wherever it came
    /// from.
    fn rows_scrolled(&self, y: usize, new: &[RawCell]) -> Option<usize> {
        let first = new.first()?;
        if new.iter().all(|raw| raw == first) {
            return None;
        }
        if self.is_row(y, new) {
            return Some(0);
        }

        // Found nowhere, the row is new, and nothing says the screen moved.
        Some(
            (y + 1..self.rows.len())
                .find(|below| self.is_row(*below, new))
                .map_or(0, |below| below - y),
        )
    }
}

/// Where the cells of a row being read may have been seen before.
struct Known<'m> {
    /// The row that scrolled up into this one, when the screen has scrolled
    /// and that row was on it.
    was: Option<(&'m [RawCell], &'m [Reading])>,
    /// This row as it was last read.
    here: Option<(&'m [RawCell], &'m [Reading])>,
}

impl Known<'_> {
    /// What the cell at column `x` reads as, if a cell of its value was at
    /// that column in either row.
    fn recall(&self, x: usize, raw: RawCell) -> Option<Reading> {
        [self.was, self.here]
            .into_iter()
            .flatten()
            .find(|(raws, _)| raws.get(x) == Some(&raw))
            .and_then(|(_, reads)| reads.get(x).copied())
    }
}

/// Copy one row of the terminal into the mirror: its cells into `out`, its
/// text into `line`, and what each cell was read as into `reads`. Returns how
/// many cells the library had to be asked about.
#[allow(clippy::too_many_arguments)]
fn read_row(
    row: &RowIteration<'static, '_>,
    raws: &[RawCell],
    cells: &mut CellIterator<'static>,
    known: &Known<'_>,
    reads: &mut Vec<Reading>,
    out: &mut [Cell],
    line: &mut String,
    cluster: &mut String,
) -> Result<usize, Error> {
    let mut cursor = cells.update(row)?;
    let mut asked = 0;

    line.clear();
    reads.clear();

    // A run of cells in one style shares a style id, and looking a style up
    // is a call into the library. Most rows are a handful of runs.
    let mut last_style: Option<(StyleId, Styling)> = None;
    // The cell to the left, which in a run of blanks is this one again.
    let mut left: Option<(RawCell, Reading)> = None;

    for (x, raw) in raws.iter().copied().enumerate().take(out.len()) {
        let recalled = match left {
            Some((same, read)) if same == raw => Some(read),
            _ => known.recall(x, raw),
        };
        let read = if let Some(read) = recalled {
            read
        } else {
            asked += 1;
            Reading::of(raw)?
        };
        left = Some((raw, read));
        reads.push(read);

        if read.tail {
            out[x] = match x.checked_sub(1) {
                Some(left) => Cell::continuation(out[left]),
                None => Cell::default(),
            };
            continue;
        }

        let column = u16::try_from(x).map_err(|_| Error::InvalidValue)?;

        let mut styling = match read.style {
            Some(style_id) => match last_style {
                Some((id, styling)) if id == style_id => styling,
                _ => {
                    cursor.select(column)?;
                    let styling = Styling::from(cursor.style()?);
                    last_style = Some((style_id, styling));
                    styling
                }
            },
            None => Styling::default(),
        };
        if let Some(bg) = read.bg {
            styling.bg = bg;
        }

        out[x] = Cell::new(read.ch, styling.fg, styling.bg, styling.attrs);

        if read.cluster && read.ch != ' ' {
            cursor.select(column)?;
            cursor.graphemes_utf8(cluster)?;
            line.push_str(cluster);
        } else {
            line.push(read.ch);
        }
    }

    line.truncate(line.trim_end().len());
    agree_on_widths(out);

    Ok(asked)
}

/// Make a row obey the rule the renderer draws by: a cell is followed by a
/// continuation exactly when its character is two columns wide.
///
/// The renderer measures characters with `unicode-width` and libghostty with
/// its own tables, and they do not always agree — on emoji above all. A cell
/// the renderer thinks is wide with nothing reserved after it pushes the rest
/// of its row a column to the right, and a continuation after a cell it
/// thinks is narrow pulls the row a column to the left. Either smears.
fn agree_on_widths(row: &mut [Cell]) {
    for x in 0..row.len() {
        if row[x].is_continuation() {
            // libghostty gave this character two columns and the renderer
            // will only use one, so the second is drawn as a blank.
            let headed = x > 0 && !row[x - 1].is_continuation() && char_width(row[x - 1].ch) == 2;
            if !headed {
                row[x].ch = ' ';
            }
        } else if char_width(row[x].ch) == 2 {
            // The renderer would take two columns for a character libghostty
            // put in one. There is no room for it.
            let reserved = row.get(x + 1).is_some_and(|next| next.is_continuation());
            if !reserved {
                row[x].ch = char::REPLACEMENT_CHARACTER;
            }
        }
    }
}

/// The part of a libghostty style weave draws.
#[derive(Clone, Copy)]
struct Styling {
    fg: Color,
    bg: Color,
    attrs: CellAttrs,
}

impl Default for Styling {
    fn default() -> Self {
        Self {
            fg: Color::Reset,
            bg: Color::Reset,
            attrs: CellAttrs::empty(),
        }
    }
}

impl From<Style> for Styling {
    fn from(style: Style) -> Self {
        let mut attrs = CellAttrs::empty();
        attrs.set(CellAttrs::BOLD, style.bold);
        attrs.set(CellAttrs::ITALIC, style.italic);
        attrs.set(CellAttrs::UNDERLINE, style.underline != Underline::None);
        attrs.set(CellAttrs::REVERSE, style.inverse);

        Self {
            fg: map_color(style.fg_color),
            bg: map_color(style.bg_color),
            attrs,
        }
    }
}

/// A style's colour as weave draws it.
///
/// A palette colour stays an index. libghostty will resolve one to RGB
/// through its own palette, but the palette that matters is the one in the
/// terminal weave is drawn in, and only an index lets that theme apply.
fn map_color(color: StyleColor) -> Color {
    match color {
        StyleColor::None => Color::Reset,
        StyleColor::Palette(index) => map_palette(index),
        StyleColor::Rgb(rgb) => map_rgb(rgb),
    }
}

const fn map_palette(index: PaletteIndex) -> Color {
    Color::AnsiValue(index.0)
}

const fn map_rgb(rgb: Rgb) -> Color {
    Color::Rgb {
        r: rgb.r,
        g: rgb.g,
        b: rgb.b,
    }
}

#[cfg(test)]
mod tests {
    use crossterm::style::Color;
    use proptest::prelude::*;

    use std::time::Instant;

    use super::{CursorPos, Emulator, HOLD_LIMIT};
    use crate::term::cell::{Cell, CellAttrs};
    use crate::term::surface::char_width;

    const NVIM_SESSION: &[u8] = include_bytes!("../../tests/fixtures/nvim_session.raw");

    fn emulator(cols: u16, rows: u16) -> Emulator {
        Emulator::new(cols, rows).expect("a terminal of a sane size")
    }

    fn cell(emulator: &Emulator, col: u16, row: u16) -> Cell {
        *emulator
            .mirror()
            .grid()
            .get(col, row)
            .expect("cell is on the grid")
    }

    fn line(emulator: &Emulator, row: usize) -> String {
        emulator.mirror().lines()[row].clone()
    }

    /// The rule `agree_on_widths` exists to uphold, checked over a whole grid.
    fn assert_widths_agree(emulator: &Emulator) {
        let (cols, rows) = emulator.size();

        for row in 0..rows {
            for col in 0..cols {
                let here = cell(emulator, col, row);
                let followed = col + 1 < cols && cell(emulator, col + 1, row).is_continuation();
                let wide = !here.is_continuation() && char_width(here.ch) == 2;

                assert_eq!(
                    wide, followed,
                    "row {row} col {col}: {:?} is {}wide but is {}followed by a continuation",
                    here.ch,
                    if wide { "" } else { "not " },
                    if followed { "" } else { "not " },
                );
            }
        }
    }

    const HOLD: &[u8] = b"\x1b[?2026h";
    const RELEASE: &[u8] = b"\x1b[?2026l";

    /// The reason holds exist. A frame arrives in pieces, and what is read
    /// between two of them is the frame before, cursor and all.
    #[test]
    fn a_held_screen_shows_the_frame_before_until_it_is_released() {
        let mut emulator = emulator(20, 3);
        emulator.feed(b"first\x1b[2;3H");
        assert_eq!(line(&emulator, 0), "first");

        emulator.feed(HOLD);
        emulator.feed(b"\x1b[H\x1b[2Jsec");
        assert_eq!(line(&emulator, 0), "first", "half a frame is not shown");
        assert_eq!(
            emulator.cursor(),
            Some(CursorPos { col: 2, row: 1 }),
            "nor is how far the painting has got"
        );

        emulator.feed(b"ond\x1b[3;1H");
        assert_eq!(line(&emulator, 0), "first");

        emulator.feed(RELEASE);
        assert_eq!(line(&emulator, 0), "second");
        assert_eq!(emulator.cursor(), Some(CursorPos { col: 0, row: 2 }));
    }

    /// A hold begins in the middle of a write, and what came before it in
    /// that write is part of the frame to leave up. Nothing had read it yet.
    #[test]
    fn a_hold_keeps_what_was_written_ahead_of_it_in_the_same_write() {
        let mut emulator = emulator(20, 3);

        emulator.feed(b"shown\x1b[?25l\x1b[?2026h\x1b[2J\x1b[Hhidden\x1b[?25h");

        assert_eq!(line(&emulator, 0), "shown");
        assert_eq!(emulator.cursor(), None, "hidden before the hold began");
    }

    /// One frame ends and the next begins in the same packet more often than
    /// not, so a reader never finds the screen unheld. Each finished frame
    /// still has to be the one on show, or a program that animates looks
    /// frozen until it stops.
    #[test]
    fn frames_held_back_to_back_are_each_shown_when_finished() {
        let mut emulator = emulator(20, 3);

        emulator.feed(b"\x1b[?2026h\x1b[Hone  \x1b[?2026l\x1b[?2026h\x1b[Htw");
        assert_eq!(line(&emulator, 0), "one");

        emulator.feed(b"o  \x1b[?2026l\x1b[?2026h\x1b[Hthr");
        assert_eq!(line(&emulator, 0), "two");

        emulator.feed(b"ee\x1b[?2026l");
        assert_eq!(line(&emulator, 0), "three");
    }

    /// The screen is read when a hold begins whether or not anybody has
    /// looked at it since, and not at all while the hold lasts.
    #[test]
    fn a_hold_reads_the_screen_once_however_often_it_is_looked_at() {
        let mut emulator = emulator(20, 3);
        emulator.feed(b"first");

        emulator.feed(HOLD);
        let read = emulator.refreshes();
        for piece in [&b"\x1b[H"[..], b"sec", b"ond"] {
            emulator.feed(piece);
            let _ = line(&emulator, 0);
        }

        assert_eq!(emulator.refreshes(), read);
    }

    /// A program that dies holding the screen, or never lets go of it, would
    /// otherwise freeze its pane on the frame before for good.
    #[test]
    fn a_hold_that_outlasts_its_limit_is_ended_for_the_program() {
        let mut emulator = emulator(20, 3);
        emulator.feed(b"first");
        assert_eq!(emulator.hold_deadline(), None);

        emulator.feed(HOLD);
        let begun = Instant::now();
        emulator.feed(b"\x1b[Hsecond");
        let deadline = emulator.hold_deadline().expect("a hold has a deadline");
        assert!(deadline <= begun + HOLD_LIMIT);

        assert!(!emulator.end_overdue_hold(begun), "it has only just begun");
        assert_eq!(line(&emulator, 0), "first");

        assert!(emulator.end_overdue_hold(deadline));
        assert_eq!(line(&emulator, 0), "second");
        assert_eq!(emulator.hold_deadline(), None);
        assert!(!emulator.end_overdue_hold(deadline), "there is none to end");
    }

    /// Ending a hold for a program must leave it able to ask for another:
    /// asking for one it still has is not heard.
    #[test]
    fn a_program_can_hold_again_after_a_hold_was_ended_for_it() {
        let mut emulator = emulator(20, 3);
        emulator.feed(HOLD);
        let deadline = emulator.hold_deadline().expect("a hold has a deadline");
        assert!(emulator.end_overdue_hold(deadline));
        emulator.feed(b"second");

        emulator.feed(HOLD);
        emulator.feed(b"\x1b[Hthird ");

        assert!(emulator.hold_deadline().is_some());
        assert_eq!(line(&emulator, 0), "second");
    }

    /// Asking again during a hold changes nothing, the deadline least of
    /// all: a program cannot keep the screen by asking for it repeatedly.
    #[test]
    fn asking_again_during_a_hold_does_not_move_its_deadline() {
        let mut emulator = emulator(20, 3);
        emulator.feed(HOLD);
        let deadline = emulator.hold_deadline();

        emulator.feed(HOLD);

        assert_eq!(emulator.hold_deadline(), deadline);
    }

    /// The frame being held was drawn for a grid that is no longer there.
    #[test]
    fn a_resize_ends_a_hold() {
        let mut emulator = emulator(20, 3);
        emulator.feed(b"first");
        emulator.feed(HOLD);
        emulator.feed(b"\x1b[Hsecond");

        emulator.resize(30, 4);

        assert_eq!(emulator.hold_deadline(), None);
        assert_eq!(line(&emulator, 0), "second");
    }

    proptest! {
        /// However a stream of held frames is cut into writes, every read
        /// between two writes finds a whole frame: the one before the hold
        /// that is on, or the last one finished.
        #[test]
        fn a_reader_never_finds_part_of_a_held_frame(
            cuts in proptest::collection::vec(1_usize..40, 1..60),
        ) {
            let mut stream = Vec::new();
            for frame in 0..8_u8 {
                let letter = char::from(b'a' + frame);
                stream.extend_from_slice(HOLD);
                for row in 1..=3 {
                    stream.extend_from_slice(format!("\x1b[{row};1H{}", letter.to_string().repeat(6)).as_bytes());
                }
                stream.extend_from_slice(RELEASE);
            }

            let mut emulator = emulator(6, 3);
            let mut rest = stream.as_slice();
            let mut cuts = cuts.into_iter().cycle();
            while !rest.is_empty() {
                let (piece, after) = rest.split_at(cuts.next().unwrap_or(1).min(rest.len()));
                emulator.feed(piece);
                rest = after;

                let rows: Vec<String> = (0..3).map(|row| line(&emulator, row)).collect();
                prop_assert!(
                    rows.iter().all(|row| *row == rows[0]),
                    "a torn frame: {rows:?}"
                );
            }
            prop_assert_eq!(line(&emulator, 0), "hhhhhh");
        }
    }

    #[test]
    fn the_linked_library_is_a_1_x_release() {
        let version = super::version();

        assert!(version.starts_with("1."), "{version}");
    }

    /// A theme only applies to a colour that reaches the outer terminal as an
    /// index. Flattened to RGB, a pane's red would stop following it.
    #[test]
    fn a_palette_colour_stays_an_index_and_a_direct_colour_stays_rgb() {
        let mut emulator = emulator(20, 2);

        emulator.feed(b"\x1b[38;5;208mX\x1b[38;2;1;2;3mY\x1b[48;5;17mZ");

        assert_eq!(cell(&emulator, 0, 0).fg, Color::AnsiValue(208));
        assert_eq!(cell(&emulator, 1, 0).fg, Color::Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(cell(&emulator, 2, 0).bg, Color::AnsiValue(17));
        assert_eq!(cell(&emulator, 3, 0), Cell::default());
    }

    #[test]
    fn each_drawn_attribute_maps_and_a_reset_clears_them() {
        let mut emulator = emulator(20, 2);

        emulator.feed(b"\x1b[1mb\x1b[0;3mi\x1b[0;4mu\x1b[0;7mr\x1b[0mn");

        assert_eq!(cell(&emulator, 0, 0).attrs, CellAttrs::BOLD);
        assert_eq!(cell(&emulator, 1, 0).attrs, CellAttrs::ITALIC);
        assert_eq!(cell(&emulator, 2, 0).attrs, CellAttrs::UNDERLINE);
        assert_eq!(cell(&emulator, 3, 0).attrs, CellAttrs::REVERSE);
        assert_eq!(cell(&emulator, 4, 0).attrs, CellAttrs::empty());
    }

    /// Every underline style is an underline to a renderer that draws one.
    #[test]
    fn a_curly_underline_is_still_an_underline() {
        let mut emulator = emulator(20, 2);

        emulator.feed(b"\x1b[4:3mx");

        assert_eq!(cell(&emulator, 0, 0).attrs, CellAttrs::UNDERLINE);
    }

    /// A program that sets a background and clears the screen expects the
    /// whole screen in that colour. libghostty keeps such cells without a
    /// style, the colour in the cell itself, and reading only styles brings
    /// back a block of the wrong colour after every clear.
    #[test]
    fn erasing_with_a_background_set_colours_the_erased_cells() {
        let mut palette = emulator(6, 3);
        palette.feed(b"\x1b[44m\x1b[2J");

        for row in 0..3 {
            for col in 0..6 {
                let cell = cell(&palette, col, row);
                assert_eq!((cell.ch, cell.bg), (' ', Color::AnsiValue(4)));
            }
        }

        let mut rgb = emulator(6, 3);
        rgb.feed(b"\r\n\x1b[48;2;10;20;30m\x1b[K");

        for col in 0..6 {
            let cell = cell(&rgb, col, 1);
            assert_eq!(
                (cell.ch, cell.bg),
                (
                    ' ',
                    Color::Rgb {
                        r: 10,
                        g: 20,
                        b: 30
                    }
                )
            );
        }
        // And only that row.
        assert_eq!(cell(&rgb, 0, 0).bg, Color::Reset);
        assert_eq!(cell(&rgb, 0, 2).bg, Color::Reset);
    }

    #[test]
    fn leaving_the_alternate_screen_brings_the_first_one_back() {
        let mut emulator = emulator(20, 4);

        emulator.feed(b"shell prompt");
        emulator.feed(b"\x1b[?1049h\x1b[Heditor");
        assert_eq!(line(&emulator, 0), "editor");

        emulator.feed(b"\x1b[?1049l");
        assert_eq!(line(&emulator, 0), "shell prompt");
        assert_eq!(cell(&emulator, 0, 0).ch, 's');
    }

    /// weave keeps no scrollback, and an emulator that quietly kept its own
    /// would grow with every line a long-running pane ever printed.
    #[test]
    fn output_that_scrolls_off_is_not_kept() {
        let mut emulator = emulator(80, 24);

        for line in 0..10_000 {
            emulator.feed(format!("line {line}\r\n").as_bytes());
        }

        assert_eq!(emulator.scrollback_rows(), 0);
        assert_eq!(line(&emulator, 22), "line 9999");
    }

    #[test]
    fn the_cursor_follows_output_and_hides_when_asked() {
        let mut emulator = emulator(80, 24);

        emulator.feed(b"abc");
        assert_eq!(emulator.cursor(), Some(CursorPos { col: 3, row: 0 }));

        emulator.feed(b"\x1b[?25l");
        assert_eq!(emulator.cursor(), None);

        emulator.feed(b"\x1b[?25h\r\nx");
        assert_eq!(emulator.cursor(), Some(CursorPos { col: 1, row: 1 }));
    }

    /// The renderer and the emulator measure characters with different tables.
    /// Whatever the emulator makes of these, the mirror has to come out in the
    /// shape the renderer draws.
    #[test]
    fn a_row_of_mixed_widths_keeps_the_renderers_rule() {
        let mut emulator = emulator(60, 4);

        emulator.feed(
            "ascii \u{754c}\u{754c} caf\u{65}\u{301} \u{1f600} \u{2764}\u{fe0f} \
             \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} \u{1f1ec}\u{1f1e7} \u{e0b0} end\r\n"
                .as_bytes(),
        );
        // A wide character with one column left wraps whole.
        emulator.feed(format!("{}\u{754c}", "x".repeat(59)).as_bytes());

        assert_widths_agree(&emulator);
        assert!(line(&emulator, 0).starts_with("ascii \u{754c}\u{754c} caf\u{65}\u{301} "));
        assert!(line(&emulator, 0).ends_with(" end"));
    }

    /// `capture-pane` returns what was printed, so a cluster keeps the marks
    /// that a single cell's character has to drop.
    #[test]
    fn a_rows_text_keeps_whole_clusters_and_skips_wide_tails() {
        let mut emulator = emulator(20, 2);

        emulator.feed("e\u{301}\u{754c}z  ".as_bytes());

        assert_eq!(line(&emulator, 0), "e\u{301}\u{754c}z");
        assert_eq!(cell(&emulator, 0, 0).ch, 'e');
        assert_eq!(cell(&emulator, 1, 0).ch, '\u{754c}');
        assert!(cell(&emulator, 2, 0).is_continuation());
        assert_eq!(cell(&emulator, 3, 0).ch, 'z');
    }

    /// The mirror is refreshed from the rows the terminal says changed. If
    /// that ever misses one, a pane read between writes drifts from the same
    /// pane written in one go.
    #[test]
    fn reading_between_writes_ends_where_one_write_does() {
        let mut chunked = emulator(120, 40);
        let mut whole = emulator(120, 40);

        for chunk in NVIM_SESSION.chunks(137) {
            chunked.feed(chunk);
            drop(chunked.mirror());
        }
        whole.feed(NVIM_SESSION);

        assert_eq!(chunked.mirror().grid(), whole.mirror().grid());
        assert_eq!(chunked.mirror().lines(), whole.mirror().lines());
        assert_eq!(chunked.cursor(), whole.cursor());
        assert_widths_agree(&whole);
    }

    #[test]
    fn a_resize_carries_wrapped_text_and_resizes_the_mirror() {
        let mut emulator = emulator(20, 6);
        emulator.feed(b"a line that is long enough to wrap around more than once\r\nshort");

        emulator.resize(7, 3);
        assert_eq!(emulator.size(), (7, 3));
        assert_eq!(emulator.mirror().grid().cells.len(), 21);
        assert_eq!(emulator.mirror().lines().len(), 3);
        assert_widths_agree(&emulator);

        emulator.resize(40, 10);
        assert_eq!(emulator.size(), (40, 10));
        assert_eq!(emulator.mirror().grid().cells.len(), 400);
        assert_eq!(emulator.mirror().lines().len(), 10);

        emulator.feed(b"\r\nafter");
        assert!(emulator.mirror().lines().iter().any(|line| line == "after"));
    }

    /// A terminal cannot have no columns, and the library says so rather than
    /// making one. The size it had is the size it keeps.
    #[test]
    fn a_resize_to_nothing_is_refused_and_survived() {
        let mut emulator = emulator(20, 6);
        emulator.feed(b"still here");

        emulator.resize(0, 0);

        assert_eq!(emulator.size(), (20, 6));
        assert_eq!(line(&emulator, 0), "still here");
    }

    /// A title is the program's bytes. One that is not text is not allowed to
    /// take the pane down, or to displace the title that was there.
    #[test]
    fn a_title_that_is_not_text_leaves_the_last_good_one() {
        let mut emulator = emulator(20, 2);
        assert_eq!(emulator.title(), "");

        emulator.feed(b"\x1b]2;editor\x07");
        assert_eq!(emulator.title(), "editor");

        emulator.feed(b"\x1b]2;caf\xe9\x07");
        assert_eq!(emulator.title(), "editor");
    }

    /// A flooding program is written many times between two frames. The
    /// mirror is read once for all of it, and not at all for a pane that is
    /// never drawn.
    #[test]
    fn writes_between_two_reads_cost_one_refresh() {
        let mut emulator = emulator(20, 4);
        drop(emulator.mirror());
        let before = emulator.refreshes();

        emulator.feed(b"one\r\n");
        emulator.feed(b"two\r\n");
        emulator.resize(30, 6);
        emulator.feed(b"three");
        assert_eq!(emulator.refreshes(), before, "nothing has read it yet");

        assert_eq!(line(&emulator, 2), "three");
        assert_eq!(line(&emulator, 0), "one");
        drop(emulator.mirror());
        assert_eq!(emulator.refreshes(), before + 1);
    }

    /// Assert that an emulator read all along shows what one read once does.
    fn assert_same_screen(read: &Emulator, whole: &Emulator) {
        assert_eq!(read.mirror().grid(), whole.mirror().grid());
        assert_eq!(read.mirror().lines(), whole.mirror().lines());
        assert_eq!(read.cursor(), whole.cursor());
    }

    /// Scrolling by a line marks every row changed, and every row but the new
    /// one is a row the mirror already holds. Asking the library about each
    /// of their cells again was most of what a keystroke at the bottom of a
    /// full pane cost.
    #[test]
    fn a_scroll_asks_only_about_the_line_that_is_new() {
        let mut read = emulator(80, 24);
        let mut whole = emulator(80, 24);
        let line = |n: usize| format!("\r\nline {n} of some output, {}", n * 7919);

        for n in 0..40 {
            read.feed(line(n).as_bytes());
            whole.feed(line(n).as_bytes());
        }
        drop(read.mirror());
        let before = read.cells_asked();

        for n in 40..50 {
            read.feed(line(n).as_bytes());
            whole.feed(line(n).as_bytes());
            drop(read.mirror());
        }

        let asked = read.cells_asked() - before;
        assert!(
            asked <= 10 * line(49).len(),
            "ten scrolls of a {}-cell screen asked about {asked} cells",
            80 * 24
        );
        assert_same_screen(&read, &whole);
    }

    /// The same, for rows that cannot be taken whole: a styled cell is read
    /// once, and its style looked up every time.
    #[test]
    fn a_scroll_of_styled_rows_asks_only_about_the_line_that_is_new() {
        let mut read = emulator(80, 24);
        let mut whole = emulator(80, 24);
        let line = |n: usize| {
            format!(
                "\r\n\x1b[1;3{}mline {n}\x1b[0m plain \x1b[48;5;{}m{}\x1b[0m \u{754c}e\u{301}",
                n % 8,
                n % 200,
                n * 7919
            )
        };

        for n in 0..40 {
            read.feed(line(n).as_bytes());
            whole.feed(line(n).as_bytes());
        }
        drop(read.mirror());
        let before = read.cells_asked();

        for n in 40..50 {
            read.feed(line(n).as_bytes());
            whole.feed(line(n).as_bytes());
            drop(read.mirror());
        }

        let asked = read.cells_asked() - before;
        assert!(asked <= 10 * 40, "ten scrolls asked about {asked} cells");
        assert_same_screen(&read, &whole);
        assert_widths_agree(&read);
    }

    /// A screen redrawn as it was — what a full-screen program does on every
    /// repaint — is marked changed from top to bottom and has nothing new on
    /// it.
    #[test]
    fn a_redraw_of_what_was_there_asks_nothing() {
        let mut emulator = emulator(40, 6);
        let draw = "\x1b[H\x1b[2Jone\r\ntwo \x1b[7mthree\x1b[0m\r\n\r\nfour";

        emulator.feed(draw.as_bytes());
        let first = emulator.mirror().grid().clone();
        let before = emulator.cells_asked();

        emulator.feed(draw.as_bytes());

        assert_eq!(*emulator.mirror().grid(), first);
        assert_eq!(emulator.cells_asked(), before);
    }

    /// What a cell was read as is kept. What its style id stands for is not:
    /// the library hands an id on to a new style once the old one is unused,
    /// and text redrawn in another colour is then cell for cell what it was.
    #[test]
    fn the_same_text_in_a_new_style_is_drawn_in_the_new_style() {
        let mut emulator = emulator(20, 4);

        emulator.feed(b"\x1b[31mhello\x1b[0m\r\n\x1b[31mhello\x1b[0m");
        assert_eq!(cell(&emulator, 0, 0).fg, Color::AnsiValue(1));

        // In place.
        emulator.feed(b"\x1b[2J\x1b[H\x1b[34mhello\x1b[0m\r\n\x1b[34mhello\x1b[0m");
        assert_eq!(cell(&emulator, 0, 0).fg, Color::AnsiValue(4));
        assert_eq!(cell(&emulator, 4, 1).fg, Color::AnsiValue(4));

        // And where a scroll would have left the old row.
        emulator.feed(b"\x1b[2J\x1b[H\r\n\x1b[32mhello\x1b[0m");
        drop(emulator.mirror());
        emulator.feed(b"\x1b[4;1H\r\n");
        assert_eq!(cell(&emulator, 0, 0).fg, Color::AnsiValue(2));
        assert_eq!(line(&emulator, 0), "hello");
    }

    /// Rows that repeat are where a scroll is hardest to tell from standing
    /// still, and a wrong guess has to cost time and nothing else.
    #[test]
    fn repeated_rows_scroll_to_the_right_screen() {
        let mut read = emulator(30, 6);
        let mut whole = emulator(30, 6);
        let lines = ["same", "same", "same", "other", "same", "same", "last", "same", ""];

        for text in lines.iter().cycle().take(40) {
            let bytes = format!("{text}\r\n");
            read.feed(bytes.as_bytes());
            whole.feed(bytes.as_bytes());
            drop(read.mirror());
        }

        assert_same_screen(&read, &whole);
    }

    /// The screen moving the other way is not a case the mirror hurries, and
    /// it must not mistake it for one it does.
    #[test]
    fn a_reverse_scroll_reads_the_right_screen() {
        let mut read = emulator(30, 6);
        let mut whole = emulator(30, 6);

        let mut step = |bytes: &[u8]| {
            read.feed(bytes);
            whole.feed(bytes);
            drop(read.mirror());
        };
        step(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix");
        for n in 0..4 {
            step(format!("\x1b[H\x1bMinserted {n}").as_bytes());
        }

        assert_same_screen(&read, &whole);
        assert_eq!(line(&read, 0), "inserted 3");
        assert_eq!(line(&read, 5), "two");
    }

    /// A cell at a column of the old grid is no guide to the cell at that
    /// column of the new one, whose rows are a different length.
    #[test]
    fn a_resize_forgets_what_was_read_at_the_old_size() {
        let mut read = emulator(20, 4);
        read.feed(b"abcdefghij\r\nklmnopqrst\r\nuvwxyz");
        drop(read.mirror());

        read.resize(10, 4);
        read.feed(b"\r\nmore");
        let mut whole = emulator(20, 4);
        whole.feed(b"abcdefghij\r\nklmnopqrst\r\nuvwxyz");
        whole.resize(10, 4);
        whole.feed(b"\r\nmore");

        assert_same_screen(&read, &whole);
    }

    proptest! {
        /// The same guarantee as the fixed chunking above, for wherever the
        /// reads happen to fall — including through the middle of an escape
        /// sequence or a character.
        #[test]
        fn any_chunking_ends_where_one_write_does(
            cuts in proptest::collection::vec(1_usize..600, 1..80),
        ) {
            let mut chunked = emulator(120, 40);
            let mut whole = emulator(120, 40);

            let mut rest = NVIM_SESSION;
            let mut cuts = cuts.iter().cycle();
            while !rest.is_empty() {
                let take = (*cuts.next().expect("cycle never ends")).min(rest.len());
                let (chunk, tail) = rest.split_at(take);
                chunked.feed(chunk);
                drop(chunked.mirror());
                rest = tail;
            }
            whole.feed(NVIM_SESSION);

            let (read, written) = (chunked.mirror(), whole.mirror());
            prop_assert_eq!(read.grid(), written.grid());
            prop_assert_eq!(read.lines(), written.lines());
            prop_assert_eq!(chunked.cursor(), whole.cursor());
        }

        /// A mirror read after every step remembers what it read, and one
        /// read once at the end remembers nothing. They have to agree,
        /// whatever was scrolled, redrawn, restyled or erased in between —
        /// drawn here from few enough lines and colours that rows repeat and
        /// style ids come round again.
        #[test]
        fn what_is_remembered_never_changes_what_is_read(
            steps in proptest::collection::vec((0_usize..12, 0_usize..6, 0_u8..4, 1_usize..4), 1..120),
        ) {
            const TEXT: [&str; 6] = [
                "",
                "plain text",
                "plain text",
                "wide \u{754c}\u{754c} and e\u{301}",
                "a longer line that runs past the edge of a narrow screen and wraps",
                "\u{1f600} emoji",
            ];
            let mut read = emulator(24, 6);
            let mut whole = emulator(24, 6);

            for (op, text, colour, count) in steps {
                let text = TEXT[text];
                let bytes = match op {
                    // Mostly output that scrolls, a line or a few at a time.
                    0..=4 => format!("{text}\r\n").repeat(count),
                    5 => format!("\x1b[3{colour}m{text}\x1b[0m\r\n"),
                    6 => format!("\x1b[4{colour}m\x1b[K{text}\x1b[0m\r\n"),
                    // The screen redrawn from the top, in a colour.
                    7 => format!("\x1b[H\x1b[2J\x1b[3{colour}m{text}\r\n{text}\x1b[0m"),
                    // A reverse scroll, an inserted and a deleted line.
                    8 => format!("\x1b[H\x1bM{text}"),
                    9 => format!("\x1b[{count};1H\x1b[L{text}"),
                    10 => format!("\x1b[{count};1H\x1b[M"),
                    // A scroll inside a region, which moves some rows only.
                    _ => format!("\x1b[2;4r\x1b[4;1H\r\n{text}\x1b[r\x1b[6;1H"),
                };
                read.feed(bytes.as_bytes());
                whole.feed(bytes.as_bytes());
                drop(read.mirror());
            }

            let (read_screen, written) = (read.mirror(), whole.mirror());
            prop_assert_eq!(read_screen.grid(), written.grid());
            prop_assert_eq!(read_screen.lines(), written.lines());
            prop_assert_eq!(read.cursor(), whole.cursor());
        }
    }
}

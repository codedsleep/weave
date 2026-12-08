//! The terminal emulator behind a pane.
//!
//! Emulation is libghostty-vt: the terminal core of Ghostty, as a C library.
//! It parses a program's output, keeps the screen, answers the queries a
//! program blocks on, and spells the keys a program is sent. Everything else
//! in weave talks to [`Emulator`] and sees weave's own types. No libghostty
//! type is named outside this module and [`crate::term::keys`], which holds
//! the key encoding and is reached only through here.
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
//! is given up for it, and [`Emulator::mirror`] is the only place that
//! borrows it mutably.
//!
//! # Effects
//!
//! libghostty calls back for anything a program asks of its terminal. Three
//! are registered: writing a reply to the PTY, saying what kind of terminal
//! this is, and saying what it is called. Every other request — the bell, the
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

use crossterm::event::KeyEvent;
use crossterm::style::Color;
use libghostty_vt::color::{PaletteIndex, Rgb};
use libghostty_vt::effect::{
    ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType, OnDeviceAttributes,
    OnPtyWrite, OnXtversion, PrimaryDeviceAttributes, SecondaryDeviceAttributes,
    TertiaryDeviceAttributes,
};
use libghostty_vt::render::{CellIterator, Dirty, RowIteration, RowIterator};
use libghostty_vt::screen::{cell, CellContentTag, CellWide};
use libghostty_vt::style::{Id as StyleId, Style, StyleColor, Underline};
use libghostty_vt::{Error, RenderState, Terminal};

use crate::term::cell::{Cell, CellAttrs};
use crate::term::keys::KeyEncoder;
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

/// The state libghostty's callbacks write into.
///
/// It lives inside the terminal, which hands it back between writes.
#[derive(Default)]
struct Effects {
    /// Bytes owed to the PTY, in the order the program asked for them.
    replies: Vec<u8>,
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

pub struct Emulator {
    terminal: Terminal<'static>,
    keys: KeyEncoder,
    /// The grid's size, kept here so that asking for it reads nothing.
    cols: u16,
    rows: u16,
    mirror: RefCell<Mirror>,
    /// Whether the terminal has changed since the mirror last read it.
    stale: Flag<bool>,
    /// Whether a failed refresh has been reported, so a pane that cannot be
    /// read says so once rather than on every frame.
    faulted: Flag<bool>,
}

/// weave's copy of a terminal's visible screen. See the module documentation.
pub struct Mirror {
    render: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    /// One cell per column.
    grid: Surface,
    /// Each row as plain text, trailing blanks trimmed.
    lines: Vec<String>,
    /// Reused for reading one cell's grapheme cluster.
    cluster: String,
    /// How many times the terminal has been read.
    #[cfg(test)]
    refreshes: usize,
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

        terminal
            .register_effects(Effects::default())?
            .with_on_pty_write()?
            .with_on_device_attributes()?
            .with_on_xtversion()?;

        Ok(Self {
            terminal,
            keys: KeyEncoder::new()?,
            cols,
            rows,
            mirror: RefCell::new(Mirror {
                render: RenderState::new()?,
                rows: RowIterator::new()?,
                cells: CellIterator::new()?,
                grid: Surface::new(cols, rows),
                lines: vec![String::new(); usize::from(rows)],
                cluster: String::new(),
                #[cfg(test)]
                refreshes: 0,
            }),
            stale: Flag::new(true),
            faulted: Flag::new(false),
        })
    }

    /// Feed program output to the terminal, returning the bytes it owes back.
    ///
    /// Programs block on the answers — a shell holds its prompt until its
    /// device attributes probe comes back — so the caller has to write them
    /// to the PTY. They are in the order the queries appeared in the stream,
    /// each answered against the screen as it was at that point.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.terminal.vt_write(bytes);
        self.stale.set(true);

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
        self.stale.set(true);
    }

    /// The grid's `(cols, rows)`.
    pub const fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// The cursor, or `None` while the program has it hidden.
    pub fn cursor(&self) -> Option<CursorPos> {
        if !self.terminal.is_cursor_visible().ok()? {
            return None;
        }

        Some(CursorPos {
            col: self.terminal.cursor_x().ok()?,
            row: self.terminal.cursor_y().ok()?,
        })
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

    /// The bytes a key sends to this terminal's program, in whatever encoding
    /// the program has asked for. `None` when the key sends nothing.
    pub fn encode_key(&mut self, key: &KeyEvent) -> Option<Vec<u8>> {
        match self.keys.encode(&self.terminal, key) {
            Ok(bytes) => (!bytes.is_empty()).then_some(bytes),
            Err(error) => {
                tracing::warn!("a key could not be encoded: {error}");
                None
            }
        }
    }

    /// The kitty keyboard flags in effect, zero for the legacy encoding.
    pub fn keyboard_flags(&self) -> u8 {
        self.terminal
            .kitty_keyboard_flags()
            .map_or(0, |flags| flags.bits())
    }

    /// The visible screen, brought up to date if anything was written since
    /// it was last read.
    ///
    /// Hold what this returns only for as long as the read takes. It is a
    /// `RefCell` borrow, and the next refresh needs the cell to itself.
    pub fn mirror(&self) -> Ref<'_, Mirror> {
        if self.stale.get() {
            match self.mirror.borrow_mut().refresh(&self.terminal) {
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

        self.mirror.borrow()
    }

    /// How many rows of history the terminal is holding.
    #[cfg(test)]
    fn scrollback_rows(&self) -> usize {
        self.terminal.scrollback_rows().unwrap_or(usize::MAX)
    }

    /// How many times the mirror has read the terminal, without causing one.
    #[cfg(test)]
    fn refreshes(&self) -> usize {
        self.mirror.borrow().refreshes
    }
}

impl Mirror {
    /// The visible grid.
    pub const fn grid(&self) -> &Surface {
        &self.grid
    }

    /// The visible rows as text, top to bottom.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Read what has changed in `terminal` since the last call.
    fn refresh(&mut self, terminal: &Terminal<'static>) -> Result<(), Error> {
        #[cfg(test)]
        {
            self.refreshes += 1;
        }

        let snapshot = self.render.update(terminal)?;

        let cols = snapshot.cols()?;
        let rows = snapshot.rows()?;
        let resized = cols != self.grid.width || rows != self.grid.height;
        if resized {
            self.grid = Surface::new(cols, rows);
            self.lines.clear();
            self.lines.resize(usize::from(rows), String::new());
        }

        let width = usize::from(cols);
        let dirty = snapshot.dirty()?;
        // A fresh mirror is blank, so every row has to be read whatever the
        // terminal thinks has changed since the last one.
        let everything = resized || dirty == Dirty::Full;

        if everything || dirty == Dirty::Partial {
            let mut iteration = self.rows.update(&snapshot)?;
            let mut y = 0_usize;

            while let Some(row) = iteration.next() {
                if y >= self.lines.len() {
                    break;
                }

                if everything || row.dirty()? {
                    let start = y * width;
                    read_row(
                        row,
                        &mut self.cells,
                        &mut self.grid.cells[start..start + width],
                        &mut self.lines[y],
                        &mut self.cluster,
                    )?;
                }

                y += 1;
            }
        }

        // Clears the frame's flag and every row's. Neither is cleared by
        // reading, and a row left dirty is read again on every refresh.
        snapshot.clean()
    }
}

/// Copy one row of the terminal into the mirror: its cells into `out`, its
/// text into `line`.
fn read_row(
    row: &RowIteration<'static, '_>,
    cells: &mut CellIterator<'static>,
    out: &mut [Cell],
    line: &mut String,
    cluster: &mut String,
) -> Result<(), Error> {
    let raws = row.cells_raw()?;
    let mut cursor = cells.update(row)?;

    line.clear();

    // A run of cells in one style shares a style id, and looking a style up
    // is a call into the library. Most rows are a handful of runs.
    let mut last_style: Option<(StyleId, Styling)> = None;

    for (x, raw) in raws.enumerate().take(out.len()) {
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
            out[x] = match x.checked_sub(1) {
                Some(left) => Cell::continuation(out[left]),
                None => Cell::default(),
            };
            continue;
        }

        let column = u16::try_from(x).map_err(|_| Error::InvalidValue)?;

        let mut styling = if has_styling {
            match last_style {
                Some((id, styling)) if id == style_id => styling,
                _ => {
                    cursor.select(column)?;
                    let styling = Styling::from(cursor.style()?);
                    last_style = Some((style_id, styling));
                    styling
                }
            }
        } else {
            Styling::default()
        };

        // A cell erased while a background colour was set has no text and no
        // style: the colour is stored in the cell itself. Missed, a cleared
        // screen comes out in the default background instead of the one the
        // program asked for.
        match tag {
            CellContentTag::BgColorPalette => {
                styling.bg = map_palette(raw.bg_color_palette()?);
            }
            CellContentTag::BgColorRgb => {
                styling.bg = map_rgb(raw.bg_color_rgb()?);
            }
            CellContentTag::Codepoint | CellContentTag::CodepointGrapheme => {}
        }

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

        out[x] = Cell::new(ch, styling.fg, styling.bg, styling.attrs);

        if tag == CellContentTag::CodepointGrapheme && ch != ' ' {
            cursor.select(column)?;
            cursor.graphemes_utf8(cluster)?;
            line.push_str(cluster);
        } else {
            line.push(ch);
        }
    }

    line.truncate(line.trim_end().len());
    agree_on_widths(out);

    Ok(())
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

    use super::{CursorPos, Emulator};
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
    }
}

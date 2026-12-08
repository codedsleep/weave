//! Turn a key press into the bytes a pane's program reads.
//!
//! What a key is spelled as depends on what the program asked its terminal
//! for: the kitty keyboard protocol and which of its flags, application
//! cursor keys, xterm's `modifyOtherKeys`, whether Backspace is DEL. All of
//! that is state the emulator already tracks because the program set it by
//! writing escape sequences, so the encoding is libghostty's too, taken
//! against the pane's own terminal on every key.
//!
//! What is weave's is the translation in front of it. libghostty encodes the
//! event a windowing system delivers: a key, the modifiers held, the text the
//! key produced and the character it would have produced unshifted. weave
//! has less than that. Its keys come from the terminal it is drawn in, already
//! encoded once, and arrive as a character or a named key plus modifiers.
//! [`describe`] fills in the rest, and says where it has to guess.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use libghostty_vt::key::{Action, Encoder, Event, Key, Mods};
use libghostty_vt::{Error, Terminal};

/// Encodes keys for one pane.
///
/// Owned by the pane's emulator, because every key is encoded against that
/// terminal's modes and the two objects here are only worth allocating once.
pub struct KeyEncoder {
    encoder: Encoder<'static>,
    event: Event<'static>,
}

impl KeyEncoder {
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            encoder: Encoder::new()?,
            event: Event::new()?,
        })
    }

    /// The bytes `key` sends to a program whose terminal is `terminal`.
    ///
    /// Empty when the key sends nothing: a key weave has no name for, or one
    /// the program did not ask to hear about, such as a release.
    pub fn encode(&mut self, terminal: &Terminal<'static>, key: &KeyEvent) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        // An error reading the flags is treated as none set: the legacy
        // encoding is the one every program reads.
        let legacy = terminal
            .kitty_keyboard_flags()
            .map_or(true, |flags| flags.is_empty());
        let Some(described) = describe(key, legacy) else {
            return Ok(bytes);
        };

        // Every field is set on every key: the event is reused, and one left
        // over from the last key would be encoded as part of this one.
        self.event
            .set_action(match key.kind {
                KeyEventKind::Press => Action::Press,
                KeyEventKind::Repeat => Action::Repeat,
                KeyEventKind::Release => Action::Release,
            })
            .set_key(described.key)
            .set_mods(described.mods)
            .set_consumed_mods(described.consumed)
            .set_utf8(described.text.map(String::from))
            .set_unshifted_codepoint(described.unshifted);

        self.encoder
            .set_options_from_terminal(terminal)
            .encode_to_vec(&self.event, &mut bytes)?;

        Ok(bytes)
    }
}

/// A key as libghostty wants it described.
struct Described {
    key: Key,
    mods: Mods,
    /// The modifiers that went into producing `text` rather than modifying
    /// it. Shift is spent on turning `a` into `A`, so Shift+A is the letter
    /// `A` and not a shifted key.
    consumed: Mods,
    /// What the key types, before Ctrl or Alt have their say.
    text: Option<char>,
    /// What the key types with Shift up, or NUL for a key that types nothing.
    unshifted: char,
}

/// Describe `event`, for a program reading the `legacy` encoding or not.
fn describe(event: &KeyEvent, legacy: bool) -> Option<Described> {
    let mut mods = Mods::empty();
    mods.set(Mods::SHIFT, event.modifiers.contains(KeyModifiers::SHIFT));
    mods.set(Mods::ALT, event.modifiers.contains(KeyModifiers::ALT));
    mods.set(Mods::CTRL, event.modifiers.contains(KeyModifiers::CONTROL));
    mods.set(Mods::SUPER, event.modifiers.contains(KeyModifiers::SUPER));
    mods.set(Mods::CAPS_LOCK, event.state.contains(KeyEventState::CAPS_LOCK));
    mods.set(Mods::NUM_LOCK, event.state.contains(KeyEventState::NUM_LOCK));

    let named = |key| Described {
        key,
        mods,
        consumed: Mods::empty(),
        text: None,
        unshifted: '\0',
    };

    Some(match event.code {
        KeyCode::Char(ch) => match alias(ch, mods).filter(|_| legacy) {
            Some(key) => Described {
                mods: mods.difference(Mods::CTRL),
                ..named(key)
            },
            None => character(ch, mods),
        },
        KeyCode::Esc => named(Key::Escape),
        KeyCode::Enter => named(Key::Enter),
        KeyCode::Backspace => named(Key::Backspace),
        KeyCode::Tab => named(Key::Tab),
        // Not a key of its own: it is what the outer terminal calls Shift+Tab.
        KeyCode::BackTab => Described {
            mods: mods | Mods::SHIFT,
            ..named(Key::Tab)
        },
        KeyCode::Up => named(Key::ArrowUp),
        KeyCode::Down => named(Key::ArrowDown),
        KeyCode::Right => named(Key::ArrowRight),
        KeyCode::Left => named(Key::ArrowLeft),
        KeyCode::Home => named(Key::Home),
        KeyCode::End => named(Key::End),
        KeyCode::PageUp => named(Key::PageUp),
        KeyCode::PageDown => named(Key::PageDown),
        KeyCode::Insert => named(Key::Insert),
        KeyCode::Delete => named(Key::Delete),
        KeyCode::F(number) => named(function_key(number)?),
        _ => return None,
    })
}

/// The key a control chord has always been another way of pressing.
///
/// Ctrl+I is Tab's byte, Ctrl+M is Enter's and Ctrl+[ is Escape's, and for as
/// long as terminals sent only bytes nothing could tell the pairs apart. An
/// outer terminal speaking the kitty protocol can, and reports the chord.
/// libghostty would pass that distinction on to every program, as a `CSI u`
/// sequence, including to programs that read only the legacy encoding: a
/// shell that has never heard of it types `9;5u` where Enter was meant.
///
/// So this is the one place weave overrules the encoder. A program that has
/// not asked for the kitty protocol is sent the key it has always been sent.
/// One that has asked gets the chord, which is what asking is for. With Shift
/// held the chord is left alone, as every other Ctrl+Shift+letter is.
///
/// A program can also ask to tell these apart with xterm's `modifyOtherKeys`,
/// and that request cannot be read back from the emulator, so such a program
/// is sent the legacy key too. It is no worse off than it was.
fn alias(ch: char, mods: Mods) -> Option<Key> {
    if !mods.contains(Mods::CTRL) || mods.contains(Mods::SHIFT) {
        return None;
    }

    match ch {
        'i' => Some(Key::Tab),
        'm' => Some(Key::Enter),
        '[' => Some(Key::Escape),
        _ => None,
    }
}

/// A key that types `ch`.
///
/// The outer terminal reports such a key in one of two ways, and they have to
/// be told apart. Typed on its own it arrives as its text: `A`, with Shift
/// noted. Held with Ctrl or Alt it arrives as the key and its modifiers: `a`,
/// Shift and Ctrl. For a letter both say the same thing and either can be
/// turned into the other. For anything else the second form does not say what
/// Shift would have typed — that depends on a keyboard layout weave never
/// sees — so the key is described as what it was reported as, with Shift
/// still held.
///
/// The key itself is left unidentified. libghostty uses it for a character
/// key only to report which key that would be on a US layout, which is again
/// the layout weave does not know.
fn character(ch: char, mods: Mods) -> Described {
    let shifted = mods.contains(Mods::SHIFT);
    let (text, unshifted) = if let Some(lower) = single(ch.to_lowercase()).filter(|lower| *lower != ch) {
        (ch, lower)
    } else if let Some(upper) = single(ch.to_uppercase()).filter(|upper| shifted && *upper != ch) {
        (upper, ch)
    } else {
        (ch, ch)
    };

    Described {
        key: Key::Unidentified,
        mods,
        consumed: if shifted && text != unshifted {
            Mods::SHIFT
        } else {
            Mods::empty()
        },
        text: Some(text),
        unshifted,
    }
}

/// The one character a case mapping produced, if it produced exactly one.
fn single(mut mapped: impl Iterator<Item = char>) -> Option<char> {
    let first = mapped.next()?;

    mapped.next().is_none().then_some(first)
}

const fn function_key(number: u8) -> Option<Key> {
    Some(match number {
        1 => Key::F1,
        2 => Key::F2,
        3 => Key::F3,
        4 => Key::F4,
        5 => Key::F5,
        6 => Key::F6,
        7 => Key::F7,
        8 => Key::F8,
        9 => Key::F9,
        10 => Key::F10,
        11 => Key::F11,
        12 => Key::F12,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

    use crate::term::emulator::Emulator;

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;

    /// Asks for the kitty keyboard protocol's first flag: tell keys apart.
    const DISAMBIGUATE: &[u8] = b"\x1b[>1u";
    /// DECCKM: cursor keys in application mode.
    const APPLICATION_CURSOR_KEYS: &[u8] = b"\x1b[?1h";

    /// A terminal whose program has written `setup` to it.
    fn terminal(setup: &[u8]) -> Emulator {
        let mut emulator = Emulator::new(80, 24).expect("the emulator allocates");
        emulator.feed(setup);
        emulator
    }

    /// What a key sends, as text, so a failure shows the escape sequence.
    fn sent(emulator: &mut Emulator, code: KeyCode, modifiers: KeyModifiers) -> String {
        emulator
            .encode_key(&KeyEvent::new(code, modifiers))
            .map_or_else(String::new, |bytes| bytes.escape_ascii().to_string())
    }

    /// What a key sends to a program that has asked nothing of its terminal.
    fn legacy(code: KeyCode, modifiers: KeyModifiers) -> String {
        sent(&mut terminal(b""), code, modifiers)
    }

    /// What a key sends to a program that asked to tell keys apart.
    fn kitty(code: KeyCode, modifiers: KeyModifiers) -> String {
        sent(&mut terminal(DISAMBIGUATE), code, modifiers)
    }

    #[test]
    fn typing_sends_the_text_whatever_the_program_asked_for() {
        // An uppercase letter arrives with Shift noted, and Shift is what made
        // it uppercase, not a modifier on top.
        for (code, modifiers, text) in [
            (KeyCode::Char('a'), NONE, "a"),
            (KeyCode::Char('A'), SHIFT, "A"),
            (KeyCode::Char('?'), NONE, "?"),
            (KeyCode::Char('é'), NONE, "\\xc3\\xa9"),
            (KeyCode::Char('界'), NONE, "\\xe7\\x95\\x8c"),
        ] {
            assert_eq!(legacy(code, modifiers), text);
            assert_eq!(kitty(code, modifiers), text);
        }
    }

    #[test]
    fn control_with_a_letter_is_its_control_byte() {
        assert_eq!(legacy(KeyCode::Char('a'), CTRL), "\\x01");
        assert_eq!(legacy(KeyCode::Char('c'), CTRL), "\\x03");
        assert_eq!(legacy(KeyCode::Char('z'), CTRL), "\\x1a");
        // The ones that are not letters but have always had a byte.
        assert_eq!(legacy(KeyCode::Char(' '), CTRL), "\\x00");
        assert_eq!(legacy(KeyCode::Char('/'), CTRL), "\\x1f");
    }

    /// Ctrl+C collapses to a control byte for a program using the legacy
    /// encoding, and stays a distinct key for one that asked for the protocol.
    #[test]
    fn a_control_key_follows_what_the_program_asked_for() {
        assert_eq!(legacy(KeyCode::Char('c'), CTRL), "\\x03");
        assert_eq!(kitty(KeyCode::Char('c'), CTRL), "\\x1b[99;5u");
    }

    /// Ctrl+I, Ctrl+M and Ctrl+[ have always been Tab, Enter and Escape. An
    /// outer terminal that can tell them apart says so, and only a program
    /// that asked to be told is. To any other, the `CSI u` form is noise: a
    /// shell types `9;5u` at its prompt where Enter was pressed.
    #[test]
    fn the_control_keys_that_alias_other_keys_are_told_apart_only_on_request() {
        assert_eq!(legacy(KeyCode::Char('i'), CTRL), "\\t");
        assert_eq!(legacy(KeyCode::Char('m'), CTRL), "\\r");
        assert_eq!(legacy(KeyCode::Char('['), CTRL), "\\x1b");
        // Alt still prefixes them, as it does the keys they stand for.
        assert_eq!(legacy(KeyCode::Char('i'), CTRL | ALT), "\\x1b\\t");
        assert_eq!(legacy(KeyCode::Char('m'), CTRL | ALT), "\\x1b\\r");

        assert_eq!(kitty(KeyCode::Char('i'), CTRL), "\\x1b[105;5u");
        assert_eq!(kitty(KeyCode::Char('m'), CTRL), "\\x1b[109;5u");
        assert_eq!(kitty(KeyCode::Char('['), CTRL), "\\x1b[91;5u");

        // With Shift they are chords like any other Ctrl+Shift+letter.
        assert_eq!(legacy(KeyCode::Char('i'), CTRL | SHIFT), "\\x1b[105;6u");
    }

    /// The legacy encoding has no control byte that carries Shift, so
    /// Ctrl+Shift+C used to arrive as Ctrl+C. It is its own key now.
    #[test]
    fn control_and_shift_with_a_letter_keeps_the_shift() {
        // Reported by the outer terminal as the key and its modifiers.
        assert_eq!(legacy(KeyCode::Char('c'), CTRL | SHIFT), "\\x1b[99;6u");
        // Reported as the text Shift produced. The same key, the same bytes.
        assert_eq!(legacy(KeyCode::Char('C'), CTRL | SHIFT), "\\x1b[99;6u");
    }

    #[test]
    fn alt_prefixes_what_the_key_would_have_sent() {
        assert_eq!(legacy(KeyCode::Char('a'), ALT), "\\x1ba");
        assert_eq!(legacy(KeyCode::Char('é'), ALT), "\\x1b\\xc3\\xa9");
        // Shift still chooses the letter under Alt.
        assert_eq!(legacy(KeyCode::Char('a'), ALT | SHIFT), "\\x1bA");
        assert_eq!(legacy(KeyCode::Char('A'), ALT | SHIFT), "\\x1bA");
        // What readline binds: Alt+Backspace deletes a word, Alt+Enter is a
        // newline in most prompts.
        assert_eq!(legacy(KeyCode::Backspace, ALT), "\\x1b\\x7f");
        assert_eq!(legacy(KeyCode::Enter, ALT), "\\x1b\\r");
    }

    /// A nested weave's leader is `Ctrl+Alt`, and the pane it is running in is
    /// how those chords reach it. The inner weave asks its terminal — this
    /// pane — to tell keys apart, and with that asked every chord has a
    /// spelling, digits and Enter included.
    #[test]
    fn a_nested_weave_is_sent_its_leader_chords() {
        assert_eq!(kitty(KeyCode::Char('h'), CTRL | ALT), "\\x1b[104;7u");
        assert_eq!(kitty(KeyCode::Char('1'), CTRL | ALT), "\\x1b[49;7u");
        assert_eq!(kitty(KeyCode::Enter, CTRL | ALT), "\\x1b[13;7u");
    }

    /// Without the protocol the letters still get through, as the meta prefix
    /// in front of the control byte. A digit has no control byte, so the Ctrl
    /// is lost and it reads as Alt+1.
    #[test]
    fn control_and_alt_without_the_protocol_reaches_only_as_far_as_the_letters() {
        assert_eq!(legacy(KeyCode::Char('h'), CTRL | ALT), "\\x1b\\x08");
        assert_eq!(legacy(KeyCode::Char('1'), CTRL | ALT), "\\x1b1");
    }

    /// The whole point of the protocol: a program that asked to tell ESC apart
    /// gets a sequence that cannot be confused with the start of another one.
    #[test]
    fn esc_is_unambiguous_only_for_a_program_that_asked_for_it() {
        assert_eq!(legacy(KeyCode::Esc, NONE), "\\x1b");
        assert_eq!(kitty(KeyCode::Esc, NONE), "\\x1b[27u");
    }

    /// Shift+Enter has no legacy byte, so dropping the modifier would send a
    /// plain Enter — a different keypress than the one made. A program that
    /// asked for the protocol gets its form; one that did not gets xterm's
    /// `modifyOtherKeys` form, the older way of saying the same thing.
    #[test]
    fn a_modified_enter_never_arrives_as_a_plain_one() {
        assert_eq!(kitty(KeyCode::Enter, SHIFT), "\\x1b[13;2u");
        assert_eq!(legacy(KeyCode::Enter, SHIFT), "\\x1b[27;2;13~");
        assert_eq!(legacy(KeyCode::Enter, CTRL), "\\x1b[27;5;13~");
    }

    /// The protocol leaves these three alone unmodified, so that a shell is
    /// still usable after a program that turned it on dies without turning it
    /// off.
    #[test]
    fn enter_tab_and_backspace_keep_their_bytes_under_the_protocol() {
        for (code, bytes) in [
            (KeyCode::Enter, "\\r"),
            (KeyCode::Tab, "\\t"),
            (KeyCode::Backspace, "\\x7f"),
        ] {
            assert_eq!(legacy(code, NONE), bytes);
            assert_eq!(kitty(code, NONE), bytes);
        }
    }

    #[test]
    fn shift_tab_is_the_back_tab_sequence_however_it_is_reported() {
        assert_eq!(legacy(KeyCode::BackTab, NONE), "\\x1b[Z");
        assert_eq!(legacy(KeyCode::BackTab, SHIFT), "\\x1b[Z");
        assert_eq!(legacy(KeyCode::Tab, SHIFT), "\\x1b[Z");
    }

    #[test]
    fn modified_backspace_has_its_conventional_bytes() {
        assert_eq!(legacy(KeyCode::Backspace, CTRL), "\\x08");
        assert_eq!(legacy(KeyCode::Backspace, SHIFT), "\\x7f");
    }

    /// Modified arrows have had a legacy encoding since xterm; it was the
    /// modifier being dropped that lost them, not the lack of a spelling.
    #[test]
    fn modified_arrows_carry_their_modifier() {
        assert_eq!(legacy(KeyCode::Up, NONE), "\\x1b[A");
        assert_eq!(legacy(KeyCode::Up, CTRL), "\\x1b[1;5A");
        assert_eq!(legacy(KeyCode::Left, SHIFT), "\\x1b[1;2D");
    }

    /// A full-screen program switches the cursor keys to their application
    /// form and reads only that. Sending the other is how arrow keys end up
    /// typing letters into an editor.
    #[test]
    fn cursor_keys_follow_application_mode() {
        let mut emulator = terminal(APPLICATION_CURSOR_KEYS);

        assert_eq!(sent(&mut emulator, KeyCode::Up, NONE), "\\x1bOA");
        assert_eq!(sent(&mut emulator, KeyCode::Left, NONE), "\\x1bOD");
        assert_eq!(sent(&mut emulator, KeyCode::Home, NONE), "\\x1bOH");
        assert_eq!(sent(&mut emulator, KeyCode::End, NONE), "\\x1bOF");
        // A modifier needs a parameter, and only the CSI form has room for one.
        assert_eq!(sent(&mut emulator, KeyCode::Up, CTRL), "\\x1b[1;5A");

        // The program leaves, and puts the mode back.
        emulator.feed(b"\x1b[?1l");

        assert_eq!(sent(&mut emulator, KeyCode::Up, NONE), "\\x1b[A");
        assert_eq!(sent(&mut emulator, KeyCode::Home, NONE), "\\x1b[H");
        assert_eq!(sent(&mut emulator, KeyCode::End, NONE), "\\x1b[F");
    }

    #[test]
    fn the_editing_keys_keep_their_tilde_sequences() {
        assert_eq!(legacy(KeyCode::Insert, NONE), "\\x1b[2~");
        assert_eq!(legacy(KeyCode::Delete, NONE), "\\x1b[3~");
        assert_eq!(legacy(KeyCode::PageUp, NONE), "\\x1b[5~");
        assert_eq!(legacy(KeyCode::PageDown, NONE), "\\x1b[6~");
        assert_eq!(legacy(KeyCode::Delete, SHIFT), "\\x1b[3;2~");
    }

    #[test]
    fn modified_function_keys_switch_to_the_parameterised_form() {
        assert_eq!(legacy(KeyCode::F(1), NONE), "\\x1bOP");
        assert_eq!(legacy(KeyCode::F(1), SHIFT), "\\x1b[1;2P");
        assert_eq!(legacy(KeyCode::F(5), NONE), "\\x1b[15~");
        assert_eq!(legacy(KeyCode::F(5), CTRL), "\\x1b[15;5~");
        assert_eq!(legacy(KeyCode::F(12), NONE), "\\x1b[24~");
        // F3 with a parameter would end in `R`, which is how a cursor position
        // report ends. It takes the tilde form instead.
        assert_eq!(legacy(KeyCode::F(3), NONE), "\\x1bOR");
        assert_eq!(legacy(KeyCode::F(3), SHIFT), "\\x1b[13;2~");
    }

    /// The encoding is taken from the terminal on every key, so it changes
    /// the moment the program changes its mind and not a key later.
    #[test]
    fn the_encoding_changes_as_soon_as_the_program_asks() {
        let mut emulator = terminal(b"");
        assert_eq!(sent(&mut emulator, KeyCode::Esc, NONE), "\\x1b");

        emulator.feed(DISAMBIGUATE);
        assert_eq!(sent(&mut emulator, KeyCode::Esc, NONE), "\\x1b[27u");

        // Popped again, as a program does on the way out.
        emulator.feed(b"\x1b[<u");
        assert_eq!(sent(&mut emulator, KeyCode::Esc, NONE), "\\x1b");
    }

    /// DECBKM, a mode weave's own encoder never knew existed: the program
    /// asks for Backspace to be BS rather than DEL.
    #[test]
    fn backspace_follows_the_backarrow_key_mode() {
        let mut emulator = terminal(b"\x1b[?67h");

        assert_eq!(sent(&mut emulator, KeyCode::Backspace, NONE), "\\x08");
    }

    /// One event object is reused for every key. Nothing of the last key may
    /// be left in it: not its text, not its modifiers.
    #[test]
    fn a_key_carries_nothing_over_from_the_one_before() {
        let mut emulator = terminal(b"");

        assert_eq!(sent(&mut emulator, KeyCode::Char('C'), CTRL | SHIFT), "\\x1b[99;6u");
        assert_eq!(sent(&mut emulator, KeyCode::Up, NONE), "\\x1b[A");
        assert_eq!(sent(&mut emulator, KeyCode::Char('A'), SHIFT), "A");
        assert_eq!(sent(&mut emulator, KeyCode::Enter, NONE), "\\r");
        assert_eq!(sent(&mut emulator, KeyCode::Char('b'), NONE), "b");
    }

    /// A release is only something to send to a program that asked for
    /// releases, and nothing weave runs under reports them anyway.
    #[test]
    fn a_key_release_sends_nothing() {
        let release = KeyEvent::new_with_kind(KeyCode::Char('a'), NONE, KeyEventKind::Release);

        assert_eq!(terminal(b"").encode_key(&release), None);
        assert_eq!(terminal(DISAMBIGUATE).encode_key(&release), None);
    }

    #[test]
    fn a_key_weave_has_no_name_for_sends_nothing() {
        for code in [KeyCode::F(13), KeyCode::Null, KeyCode::CapsLock, KeyCode::Menu] {
            assert_eq!(legacy(code, NONE), "", "{code:?}");
            assert_eq!(kitty(code, NONE), "", "{code:?}");
        }
    }

    /// The outer terminal says whether Num Lock was on, and the protocol has
    /// a bit for it. It is passed on as it arrived; the legacy encoding has no
    /// way to say it and is unchanged.
    #[test]
    fn lock_keys_are_passed_on_only_where_the_protocol_can_say_them() {
        let ctrl_c = KeyEvent::new_with_kind_and_state(
            KeyCode::Char('c'),
            CTRL,
            KeyEventKind::Press,
            KeyEventState::NUM_LOCK,
        );

        assert_eq!(terminal(b"").encode_key(&ctrl_c), Some(vec![0x03]));
        assert_eq!(
            terminal(DISAMBIGUATE).encode_key(&ctrl_c),
            Some(b"\x1b[99;133u".to_vec())
        );
    }
}

//! Input module exports.
//!
//! What is here turns the keys a client sends into what weave does with them:
//! [`keymap`] decides whether a key is a binding, [`keys`] reads the key names
//! `send-keys` is given, and [`nesting`] works out whether this weave is the
//! inner of two.
//!
//! What is not here is the encoding of a key into bytes for a pane. That
//! depends on what the pane's program asked its terminal for, which only the
//! pane's emulator knows, so it is [`crate::term::pane::Pane::encode_key`].

pub mod keymap;
pub mod keys;
pub mod nesting;

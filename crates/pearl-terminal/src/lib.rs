//! The terminal lease every pearl screen shares.
//!
//! Three things two screens otherwise each wrote for themselves: asking the
//! terminal what it is before the event reader owns the tty, borrowing the
//! terminal and giving it back on every way out including a panic, and waiting
//! for input without polling a frame nobody asked for.
//!
//! Nothing here knows what a screen shows. `probe` speaks the terminal's own
//! queries; `screen` owns raw mode, the alternate buffer, paste, mouse and the
//! keyboard flag stack; `runtime` turns terminal events and thread wake-ups
//! into one blocking `next`, and `rejoin` puts a mouse report back together
//! when the tty read cut it in two.

pub mod notice;
pub mod probe;
pub mod rejoin;
pub mod runtime;
pub mod screen;

pub use notice::{acknowledge, ground, notice};
pub use probe::{
    AMBIGUOUS_PROBE, Encoding, Platform, Support, Terminal, WIDTH_ENV, Width, platform, probe,
    suggest, width_from_columns, width_override,
};
pub use runtime::{Event, Runtime, Waker};
pub use screen::{Enter, Screen};

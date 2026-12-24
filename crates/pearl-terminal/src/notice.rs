//! What a person is told before a screen on a terminal that cannot hold it.
//!
//! A full terminal is not told anything; a degraded one is not told anything
//! either, because the screen simply leaves the chords it cannot read unbound
//! and the person notices nothing. A legacy one is told once per start, with
//! the name of a terminal to install for the platform the person is on, and
//! then asked to press Enter -- the frame is still drawn afterwards, because
//! the point is a suggestion and not a refusal.

use std::io::{self, BufRead, Write};

use crate::probe::{Platform, Support, Terminal, platform, suggest};

/// The message to show before a screen enters, or `None` when this terminal
/// reaches a tier that needs no words.
pub fn notice(terminal: &Terminal, platform: Platform) -> Option<String> {
    if terminal.support() != Support::Legacy {
        return None;
    }
    let suggestion = match suggest(platform) {
        Some(suggestion) => suggestion,
        // No honest suggestion for this platform: say what was seen and that
        // it may draw squares, without naming something that may not install.
        None => {
            return Some(format!(
                "Terminal: {}\n\nThis terminal did not answer the startup probe, so\n\
                 box-drawing characters may arrive as squares and some keys may\n\
                 not be read as themselves.\n\n\
                 Press Enter to continue.",
                terminal.name()
            ));
        }
    };
    Some(format!(
        "Terminal: {}\n\nThis terminal did not answer the startup probe, so box-drawing\n\
         characters may arrive as squares and some keys may not be read as\n\
         themselves. Better support takes no setup beyond installing one:\n\n\
         \x20  {suggestion}\n\n\
         Press Enter to continue, or Ctrl-C to quit.",
        terminal.name()
    ))
}

/// Show a notice on the borrowed screen and wait for Enter.
///
/// Reads through `keys` rather than stdin so a story can answer it, and writes
/// through `out` so the caller decides where the notice goes. The notice and
/// the hint are removed afterwards: the frame that follows draws from the first
/// row, and a person who has already read the advice does not need it left in
/// the scrollback of the screen they are entering.
pub fn acknowledge(out: &mut impl Write, keys: &mut impl BufRead, message: &str) -> io::Result<()> {
    write!(out, "\x1b[2J\x1b[H{message}")?;
    out.flush()?;
    let mut line = String::new();
    loop {
        line.clear();
        let read = keys.read_line(&mut line)?;
        // End of input is a fine answer: the person can decline to press Enter
        // and still get the screen the notice promised.
        if read == 0 || line.contains('\n') {
            break;
        }
    }
    write!(out, "\x1b[2J\x1b[H")?;
    out.flush()
}

/// The notice for this machine, if the terminal needs one, shown and answered.
pub fn ground(
    out: &mut impl Write,
    keys: &mut impl BufRead,
    terminal: &Terminal,
) -> io::Result<()> {
    if let Some(message) = notice(terminal, platform()) {
        acknowledge(out, keys, &message)?;
    }
    Ok(())
}

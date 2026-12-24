//! Borrow the terminal and give it back on every way out.
//!
//! Raw mode, the alternate buffer, bracketed paste, mouse capture and the kitty
//! keyboard flags are one lease: a screen that takes them has to hand them back
//! when the last frame ends, when an error leaves early, and when a panic
//! unwinds past the code that would have restored them. The guard here is what
//! runs on every one of those paths, and the panic hook is what runs on the
//! last.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::cursor::SetCursorStyle;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
#[cfg(not(windows))]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

use crate::probe::Encoding;

/// What the screen is asked to borrow besides the alternate buffer.
#[derive(Debug, Clone, Copy, Default)]
pub struct Enter {
    /// Capture the wheel and mouse movement while the screen is live.
    pub mouse: bool,
}

/// Whether the kitty keyboard flags are on the terminal's stack, for the
/// panic hook that runs where no guard is in reach.
static ASKED: AtomicBool = AtomicBool::new(false);
/// Whether a screen is currently borrowed, so a panic before one was entered
/// does not write leave-screen sequences at a shell that never left.
static ENTERED: AtomicBool = AtomicBool::new(false);
/// Whether the panic hook has been installed; installing twice would keep the
/// previous hook and call it twice.
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Push the enhanced keyboard encoding onto the terminal's stack.
///
/// The three flags ask for what the surface prints: disambiguated escape
/// codes so `C-i` is not `Tab`, event types so a held key repeats and a
/// released key is told apart, and alternate keys so a shifted key reports
/// its base. The runtime drops the release events before a screen sees them.
pub fn push_key_flags(out: &mut impl Write) -> io::Result<()> {
    // The Windows console has no such request, and asking anyway fails the
    // surface on a terminal that was working: there is nothing to push.
    #[cfg(windows)]
    {
        let _ = out;
        Ok(())
    }
    #[cfg(not(windows))]
    execute!(
        out,
        PushKeyboardEnhancementFlags(
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
        )
    )
}

/// Pop the enhanced encoding the surface pushed.
pub fn pop_key_flags(out: &mut impl Write) -> io::Result<()> {
    #[cfg(windows)]
    {
        let _ = out;
        Ok(())
    }
    #[cfg(not(windows))]
    execute!(out, PopKeyboardEnhancementFlags)
}

/// Give the terminal back: the flags that were pushed, paste that was
/// bracketed, the mouse capture and the screen that was borrowed.
///
/// Each command gets its own execution. A chain is short-circuiting: one
/// command that the console refuses would stop every command after it, and on
/// Windows the mouse command is exactly one the console can refuse -- it is
/// sent through WinAPI, not as bytes. The screen and the paste mode must come
/// back even when the mouse capture cannot be released.
pub fn restore(out: &mut impl Write, asked: bool) {
    // Leave the alternate screen before popping the flags. Some terminals
    // save the keyboard mode on entry and put it back on exit; a pop sent
    // while still inside the alternate buffer is then undone by that restore,
    // leaving the shell reading keys the next program never asked for.
    // Popping last works either way: a terminal that does not save the mode
    // sees the same two operations, only in the other order.
    execute!(out, DisableBracketedPaste).ok();
    execute!(out, DisableMouseCapture).ok();
    execute!(out, LeaveAlternateScreen).ok();
    if asked {
        pop_key_flags(out).ok();
    }
}

/// The terminal the surface borrowed, held so that it is given back on every
/// way out -- the last frame, an error on the way to it, or a panic.
///
/// A function that ends with `disable_raw_mode(); restore(...)` only hands the
/// terminal back when it gets that far. This one hands it back when it is
/// dropped, which is the one thing Rust runs on every path.
pub struct Screen<W: Write> {
    out: W,
    asked: bool,
    armed: bool,
}

impl<W: Write> Screen<W> {
    /// Guard a terminal the caller already borrowed. The `asked` flag says
    /// whether the keyboard flag stack is pushed and therefore owed a pop.
    pub fn new(out: W, asked: bool) -> Self {
        Screen {
            out,
            asked,
            armed: true,
        }
    }

    /// Borrow the terminal for a live screen: raw mode, the alternate buffer,
    /// bracketed paste, and the mouse when asked. The guard is armed the
    /// moment raw mode is on, so a failure of any later command still hands
    /// the terminal back.
    pub fn enter(out: W, how: Enter) -> io::Result<Self> {
        // Virtual terminal processing is a mode of the console, not of this
        // screen: it is what makes `execute!` write escape sequences instead
        // of falling back to WinAPI calls that some of these commands have no
        // equivalent for. `supports_ansi` is the one place crossterm asks for
        // it, it is idempotent, and crossterm never turns it off again --
        // nothing to pair with in `restore`. A console that refuses the mode
        // is not an error here: it only means the fallback stays.
        #[cfg(windows)]
        crossterm::ansi_support::supports_ansi();
        enable_raw_mode()?;
        let mut screen = Screen {
            out,
            asked: false,
            armed: true,
        };
        ENTERED.store(true, Ordering::SeqCst);
        install_panic_hook();
        // Each command on its own, for the reason `restore` spells out: the
        // mouse request is the one a console can refuse, and a chain would
        // stop everything after it.
        execute!(screen.out, EnterAlternateScreen)?;
        execute!(screen.out, EnableBracketedPaste)?;
        if how.mouse {
            execute!(screen.out, EnableMouseCapture)?;
        }
        Ok(screen)
    }

    /// Push the enhanced keyboard encoding when the terminal speaks it.
    /// Returns whether the flag stack is now pushed and therefore owed a pop.
    pub fn enhance(&mut self, encoding: Encoding) -> bool {
        if encoding == Encoding::Plain {
            return false;
        }
        let pushed = push_key_flags(&mut self.out).is_ok();
        if pushed {
            self.asked = true;
            ASKED.store(true, Ordering::SeqCst);
        }
        pushed
    }

    /// Give it back now. The first call does the work and the second does
    /// nothing, so a caller that has already handed it back is not a caller
    /// who pops a flag stack that is no longer pushed.
    pub fn hand_back(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        restore(&mut self.out, self.asked);
        // `restore` writes through `execute!`, which flushes; the raw mode
        // comes off last so the terminal is not asked to echo the sequences on
        // their way out.
        self.out.flush().ok();
        disable_raw_mode().ok();
        ENTERED.store(false, Ordering::SeqCst);
        ASKED.store(false, Ordering::SeqCst);
    }
}

impl<W: Write> Drop for Screen<W> {
    fn drop(&mut self) {
        self.hand_back();
    }
}

/// Leave the terminal's own default cursor shape behind for whatever runs
/// next: a vim caret shape is a mode of the terminal, not of this screen.
pub fn leave_cursor_shape(out: &mut impl Write) {
    execute!(out, SetCursorStyle::DefaultUserShape).ok();
}

/// Give the terminal back even when a frame panics.
///
/// A flag stack left pushed is a terminal whose next program reads keys it
/// never asked for, and a panic is exactly the way out that skips the code
/// that would have popped it.
fn install_panic_hook() {
    if HOOKED.swap(true, Ordering::SeqCst) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if ENTERED.swap(false, Ordering::SeqCst) {
            let mut out = io::stdout();
            restore(&mut out, ASKED.load(Ordering::SeqCst));
            out.flush().ok();
            disable_raw_mode().ok();
        }
        previous(info);
    }));
}

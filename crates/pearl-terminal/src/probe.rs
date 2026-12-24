//! Ask the terminal what it is before the first key is read.
//!
//! Guessing from `$TERM` is not enough: macOS Terminal.app and Ghostty can
//! both claim `xterm-256color`, yet only one can tell `C-s` from flow control
//! and `M-f` from an accented letter. This module sends three short queries
//! at startup -- the terminal's name, the kitty keyboard flags, and a device
//! attribute fence -- and reads the answers before crossterm starts its event
//! thread. Everything that parses a reply is pure and can be tried in a
//! story; only `probe` touches a tty.

use std::env;
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::time::Instant;

/// Query order matters: DA1 is the fence. Every terminal that answers at all
/// answers it, so once it arrives the earlier queries are done answering.
#[cfg(unix)]
const QUERY: &[u8] = b"\x1b[>0q\x1b[?u\x1b[c";
/// Long enough for a slow terminal, short enough that a silent one starts
/// the screen without a noticeable pause.
#[cfg(unix)]
const PROBE_MS: u64 = 600;

/// Whether chords such as `C-i` and `M-f` arrive as distinct keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// A legacy terminal that folds shifted keys into the same byte.
    Plain,
    /// The kitty keyboard protocol, where the modifiers are in the sequence.
    Enhanced,
}

/// What the probe learned. The name is for the person; the encoding is for
/// the editors, which need to know whether chords arrive intact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    name: String,
    encoding: Encoding,
}

impl Terminal {
    /// A terminal identified by name and the key encoding it speaks.
    pub fn new(name: impl Into<String>, encoding: Encoding) -> Self {
        Self {
            name: name.into(),
            encoding,
        }
    }

    /// The fallback when nothing answers: plain keys, no certain identity.
    pub fn unknown() -> Self {
        Self::new("unknown terminal", Encoding::Plain)
    }

    /// The name shown to the person under a banner.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether chords such as `C-i` and `M-f` arrive as distinct keys.
    pub fn encoding(&self) -> Encoding {
        self.encoding
    }
}

/// Read an XTVERSION reply as a human-readable name.
///
/// The answer is a DCS string: `ESC P > | Ghostty 1.3.1 ESC \`. Some
/// terminals put the version in parentheses; both shapes are accepted.
pub fn parse_name(reply: &[u8]) -> Option<String> {
    let at = reply.windows(4).position(|part| part == b"\x1bP>|")?;
    let tail = &reply[at + 4..];
    let end = tail
        .windows(2)
        .position(|part| part == b"\x1b\\" || part == b"\x1b7" || part == b"\x1b8")
        .unwrap_or(tail.len());
    let payload = String::from_utf8_lossy(&tail[..end]).trim().to_string();
    if payload.is_empty() {
        None
    } else {
        Some(normalize(&payload))
    }
}

/// Whether a reply carries the kitty keyboard flags query answer.
///
/// `ESC [ ? u` means zero flags: the terminal still speaks the protocol,
/// which is all the host needs to know before pushing enhancements.
pub fn parse_keyboard_flags(reply: &[u8]) -> bool {
    let mut at = 0;
    while at + 3 <= reply.len() {
        if reply[at] == 0x1b && reply[at + 1] == b'[' && reply[at + 2] == b'?' {
            let mut digit = at + 3;
            while digit < reply.len() && reply[digit].is_ascii_digit() {
                digit += 1;
            }
            if digit < reply.len() && reply[digit] == b'u' {
                return true;
            }
        }
        at += 1;
    }
    false
}

/// Whether the primary device attributes fence has arrived.
#[cfg(unix)]
fn has_da1(reply: &[u8]) -> bool {
    let mut at = 0;
    while at + 3 <= reply.len() {
        if reply[at] == 0x1b && reply[at + 1] == b'[' && reply[at + 2] == b'?' {
            let mut digit = at + 3;
            while digit < reply.len() && (reply[digit].is_ascii_digit() || reply[digit] == b';') {
                digit += 1;
            }
            if digit < reply.len() && reply[digit] == b'c' {
                return true;
            }
        }
        at += 1;
    }
    false
}

/// Turn a reported name or `$TERM_PROGRAM` into the short name the screen
/// shows. Unknown names are kept so a person can still see what answered.
fn normalize(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("ghostty") {
        String::from("Ghostty")
    } else if lower.contains("apple_terminal") || lower.contains("terminal.app") {
        String::from("Terminal.app")
    } else if lower.contains("wezterm") {
        String::from("WezTerm")
    } else if lower.contains("iterm") {
        String::from("iTerm2")
    } else if lower.contains("kitty") {
        String::from("kitty")
    } else {
        raw.to_string()
    }
}

/// The name the environment gives when the terminal itself stayed silent.
///
/// `WT_SESSION` is what Windows Terminal puts in every tab it opens, and it is
/// the one thing that tells a terminal that draws box characters from a bare
/// conhost whose font has no glyphs for them. Separating the two lets a screen
/// tell a person why their frame arrives as squares, instead of guessing that
/// the terminal is merely strange.
fn env_name(wt_session: bool) -> Option<String> {
    if wt_session {
        return Some(String::from("Windows Terminal"));
    }
    env::var("TERM_PROGRAM").ok().map(|value| normalize(&value))
}

/// Use the probe's answers, falling back to the environment when a terminal
/// stays silent about its name.
fn from_replies(reply: &[u8], enhanced: bool) -> Terminal {
    let name = parse_name(reply)
        .or_else(|| env_name(false))
        .unwrap_or_else(|| String::from("unknown terminal"));
    Terminal::new(
        name,
        if enhanced {
            Encoding::Enhanced
        } else {
            Encoding::Plain
        },
    )
}

/// Send the three queries and collect their answers.
///
/// This must run before any crossterm event poll: its reader thread owns
/// `/dev/tty` from then on and would eat the replies. On a platform without
/// a usable tty, the environment is the whole answer.
#[cfg(unix)]
pub fn probe() -> Terminal {
    use std::os::fd::AsRawFd;

    let Ok(mut tty) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
    else {
        return from_replies(&[], false);
    };
    if tty.write_all(QUERY).is_err() || tty.flush().is_err() {
        return from_replies(&[], false);
    }

    let fd = tty.as_raw_fd();
    let mut reply = Vec::new();
    let mut chunk = [0u8; 1024];
    let deadline = Instant::now() + std::time::Duration::from_millis(PROBE_MS);
    while Instant::now() < deadline {
        let mut poll_fd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut poll_fd, 1, 50) };
        if ready <= 0 {
            continue;
        }
        match tty.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                reply.extend_from_slice(&chunk[..count]);
                if has_da1(&reply) {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    from_replies(&reply, parse_keyboard_flags(&reply))
}

/// No terminal here answers a query -- the Windows console says nothing to
/// XTVERSION and has no kitty keyboard protocol to report -- so the environment
/// is the whole answer, and the encoding stays plain because nothing better
/// was asked for.
#[cfg(not(unix))]
pub fn probe() -> Terminal {
    match env_name(env::var_os("WT_SESSION").is_some()) {
        Some(name) => Terminal::new(name, Encoding::Plain),
        None => from_replies(&[], false),
    }
}

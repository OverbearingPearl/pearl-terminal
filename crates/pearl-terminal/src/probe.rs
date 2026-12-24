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

/// How much of the lease the terminal can honour.
///
/// The order is the order of preference: a screen picks the highest tier its
/// host reaches. See [`Terminal::support`] for what each tier asks of the
/// screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Support {
    /// The terminal is old or could not be identified: the frame may arrive as
    /// squares and the keys may not be the ones the screen expects. Ask the
    /// person before borrowing the screen and name a terminal to install.
    Legacy,
    /// The frame draws and keys arrive, but chords such as `C-i` and `M-f`
    /// fold into the same byte, so a screen that reads them has to stay off
    /// those bindings. Nothing is asked of the person.
    Degraded,
    /// Box-drawing, blocks, mouse, paste and the kitty keyboard protocol all
    /// work. Nothing to do.
    Full,
}

/// What the probe learned. The name is for the person; the encoding is for
/// the editors, which need to know whether chords arrive intact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    name: String,
    encoding: Encoding,
    /// Whether anything at all answered a query, or named the host in the
    /// environment. Silence is the only evidence a legacy terminal leaves.
    answered: bool,
}

impl Terminal {
    /// A terminal identified by name and the key encoding it speaks.
    pub fn new(name: impl Into<String>, encoding: Encoding) -> Self {
        Self {
            name: name.into(),
            encoding,
            answered: true,
        }
    }

    /// The fallback when nothing answers: plain keys, no certain identity.
    pub fn unknown() -> Self {
        Self {
            name: String::from("unknown terminal"),
            encoding: Encoding::Plain,
            answered: false,
        }
    }

    /// Whether the host answered a query or named itself in the environment.
    /// A terminal that did neither is one nothing is known about.
    pub fn answered(&self) -> bool {
        self.answered
    }

    /// The name shown to the person under a banner.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether chords such as `C-i` and `M-f` arrive as distinct keys.
    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// Which support tier this terminal reaches.
    ///
    /// The kitty protocol is the one signal that is *known* rather than
    /// guessed: a terminal that answered the query reads every chord, and one
    /// that did not answers `C-i` and `Tab` with the same byte, so the screen
    /// must not bind them. A name the probe recognises and did not answer the
    /// query for is a terminal whose frame draws and whose chords do not; any
    /// other name is a terminal we know nothing about, which is the tier that
    /// has to ask.
    pub fn support(&self) -> Support {
        if self.encoding == Encoding::Enhanced {
            Support::Full
        } else if self.answered || is_known(&self.name) {
            Support::Degraded
        } else {
            Support::Legacy
        }
    }
}

/// Whether the name is one the probe has learned enough about to say the frame
/// draws. Matching is on the lowercased needle because `normalize` already
/// spelled the known hosts out and unknown names arrive however the terminal
/// spelled itself.
pub fn is_known(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "ghostty",
        "terminal.app",
        "wezterm",
        "iterm",
        "kitty",
        "vscode",
        "windows terminal",
        "conemu",
        "mintty",
        "rio",
        "alacritty",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// The terminal to suggest to a person whose host is the legacy tier, or
/// `None` when no honest suggestion exists for the platform.
///
/// The suggestion has to be something that can be installed the same way on
/// the platform it names, because the person reading it is being asked to do
/// one thing: install this, come back.
pub fn suggest(platform: Platform) -> Option<&'static str> {
    match platform {
        Platform::Windows => Some("Windows Terminal (winget install Microsoft.WindowsTerminal)"),
        Platform::MacOs => Some("Ghostty (brew install --cask ghostty) or WezTerm"),
        Platform::Linux => Some("kitty, WezTerm or Ghostty from your package manager"),
    }
}

/// What the platform has to say about the person. A parameter rather than a
/// call to `cfg!` so a story can try the advice of a platform it is not on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    Linux,
}

/// The platform this build runs on.
pub fn platform() -> Platform {
    platform_of(env::consts::OS)
}

/// The platform named by an `env::consts::OS` spelling.
pub fn platform_of(os: &str) -> Platform {
    match os {
        "windows" => Platform::Windows,
        "macos" => Platform::MacOs,
        _ => Platform::Linux,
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
    } else if lower.contains("vscode") {
        String::from("VS Code")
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
    if let Ok(program) = env::var("TERM_PROGRAM") {
        return Some(normalize(&program));
    }
    env::var("TERM")
        .ok()
        .filter(|term| is_known(term))
        .map(|term| normalize(&term))
}

/// Use the probe's answers, falling back to the environment when a terminal
/// stays silent about its name.
fn from_replies(reply: &[u8], enhanced: bool) -> Terminal {
    let named = parse_name(reply).or_else(|| env_name(false));
    // A terminal that answers DA1 is a terminal that speaks CSI and will draw
    // the frame; one that answers nothing at all is the one to ask about.
    let answered = named.is_some() || answered_fence(reply);
    Terminal {
        name: named.unwrap_or_else(|| String::from("unknown terminal")),
        encoding: if enhanced {
            Encoding::Enhanced
        } else {
            Encoding::Plain
        },
        answered,
    }
}

/// Whether the device attributes fence arrived. Nothing answers on the
/// Windows console, so silence there is the whole answer.
#[cfg(unix)]
fn answered_fence(reply: &[u8]) -> bool {
    has_da1(reply)
}

#[cfg(not(unix))]
fn answered_fence(_reply: &[u8]) -> bool {
    false
}

/// Put a probe's tty into the mode the queries need and hand it back as it was.
///
/// The shell still owns the tty while the probe speaks: canonical mode holds
/// bytes back until a newline that will never come, and echo prints the
/// terminal's replies as `^[P>|...` over the prompt. The saved attributes go
/// back on drop, on every exit including a failed write or a panic.
#[cfg(unix)]
struct Quiet {
    fd: std::os::fd::RawFd,
    saved: libc::termios,
}

#[cfg(unix)]
impl Quiet {
    fn enter(fd: std::os::fd::RawFd) -> Option<Self> {
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: fd is an open tty and `saved` is a valid termios buffer.
        if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
            return None;
        }
        let quiet = quieted(saved);
        // SAFETY: `quiet` is a copy of attributes just read from this tty.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) } != 0 {
            return None;
        }
        Some(Self { fd, saved })
    }
}

#[cfg(unix)]
impl Drop for Quiet {
    fn drop(&mut self) {
        // SAFETY: `saved` came from tcgetattr on this tty.
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved);
        }
    }
}

/// The attributes a probe speaks through: no canonical line buffering, no
/// echo, and a read that returns each reply byte as it arrives.
#[cfg(unix)]
fn quieted(mut attrs: libc::termios) -> libc::termios {
    attrs.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ECHONL);
    attrs.c_cc[libc::VMIN] = 1;
    attrs.c_cc[libc::VTIME] = 0;
    attrs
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
    let fd = tty.as_raw_fd();
    let _quiet = Quiet::enter(fd);
    if tty.write_all(QUERY).is_err() || tty.flush().is_err() {
        return from_replies(&[], false);
    }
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_probe_turns_off_line_buffering_and_echo_but_keeps_the_rest() {
        let mut attrs: libc::termios = unsafe { std::mem::zeroed() };
        attrs.c_lflag = libc::ICANON | libc::ECHO | libc::ECHONL | libc::ISIG;
        attrs.c_iflag = libc::ICRNL;
        let quiet = quieted(attrs);
        assert_eq!(
            quiet.c_lflag & (libc::ICANON | libc::ECHO | libc::ECHONL),
            0
        );
        assert_ne!(quiet.c_lflag & libc::ISIG, 0);
        assert_eq!(quiet.c_iflag, libc::ICRNL);
        assert_eq!(quiet.c_cc[libc::VMIN], 1);
        assert_eq!(quiet.c_cc[libc::VTIME], 0);
    }
}

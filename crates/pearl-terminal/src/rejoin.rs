//! Put a mouse report back together when the tty read split it in two.
//!
//! crossterm's parser reads an `ESC` that ends a read as the Esc key: it only
//! waits for the rest of a sequence when the read filled its buffer. The bytes
//! after it -- `[<64;10;5M` for one wheel notch -- then arrive as ten character
//! keys, and the `M` at the end of them opens whatever a screen binds to it.
//! A wheel turning while a long report is drawn hits this every time the read
//! boundary falls after the first byte.
//!
//! The `ESC` is therefore held for [`ESC_HOLD`]: long enough for the rest of a
//! report to arrive, short enough that a person pressing Esc sees no delay.
//! When the keys that follow spell a mouse report, the report is rebuilt and
//! handed over as the one [`Event::Mouse`] it always was; when they do not,
//! the `ESC` and the keys are given back exactly as they came.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::runtime::Event;

/// How long a lone `ESC` waits for the rest of a report before it is handed
/// over as the Esc key a person may have pressed.
pub const ESC_HOLD: Duration = Duration::from_millis(30);

/// Holds a lone `ESC` long enough to see whether a mouse report follows it,
/// and queues the events the screen is owed in the order they have to be given.
#[derive(Debug, Default)]
pub struct Rejoin {
    queue: VecDeque<Event>,
    held: Option<Held>,
}

/// What is held back while the report is put back together.
#[derive(Debug)]
struct Held {
    /// The Esc key the parser made of the report's first byte.
    escape: KeyEvent,
    /// The keys the rest of the report was read as.
    keys: Vec<KeyEvent>,
    /// Those keys as the text they spell.
    text: String,
    /// When the hold is given up on: refreshed by every key that keeps it.
    deadline: Instant,
}

/// What the keys after a lone `ESC` spell so far.
#[derive(Debug)]
enum Tail {
    /// Still a prefix of a mouse report: wait for the next key.
    Partial,
    /// The keys spell this mouse event.
    Report(MouseEvent),
    /// The keys spell a mouse report this crate cannot name -- a button it has
    /// no event for, or numbers no report is that long. Nothing is typed.
    Unknown,
    /// Not a mouse report: the keys are typing.
    Not,
}

/// The encodings a report can be in, after its `ESC [ `.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// `Cb;Cx;Cy` closed by `M` for a press and `m` for a release.
    Sgr,
    /// `Cb;Cx;Cy` closed by `M`, with `Cb` offset by 32.
    Rxvt,
}

impl Rejoin {
    /// A rejoin with nothing held and nothing waiting for the screen.
    pub fn new() -> Self {
        Rejoin {
            queue: VecDeque::new(),
            held: None,
        }
    }

    /// Take one event, hold it if it may be the start of a report, and queue
    /// whatever the screen can be given now.
    pub fn push(&mut self, event: Event, now: Instant) {
        if self.held.is_some() {
            let typed = match &event {
                Event::Key(key) => plain_char(key).map(|text| (*key, text)),
                _ => None,
            };
            if let Some((key, text)) = typed {
                let held = self.held.as_mut().expect("a key is held");
                held.keys.push(key);
                held.text.push(text);
                held.deadline = now + ESC_HOLD;
                match shape(&held.text) {
                    Tail::Partial => return,
                    Tail::Report(mouse) => {
                        self.held = None;
                        self.queue.push_back(Event::Mouse(mouse));
                        return;
                    }
                    Tail::Unknown => {
                        self.held = None;
                        return;
                    }
                    Tail::Not => {
                        self.release();
                        return;
                    }
                }
            }
            // Anything that is not a key the report is made of ends the hold:
            // the Esc was pressed, and what came after it is its own event.
            self.release();
        }
        if let Event::Key(key) = &event
            && is_escape(key)
        {
            self.held = Some(Held {
                escape: *key,
                keys: Vec::new(),
                text: String::new(),
                deadline: now + ESC_HOLD,
            });
            return;
        }
        self.queue.push_back(event);
    }

    /// The next event the screen can be given, oldest first.
    pub fn pop(&mut self) -> Option<Event> {
        self.queue.pop_front()
    }

    /// When a held `ESC` is given up on, or `None` while nothing is held.
    pub fn deadline(&self) -> Option<Instant> {
        self.held.as_ref().map(|held| held.deadline)
    }

    /// The hold's deadline has passed: the `ESC` was the Esc key.
    pub fn expire(&mut self, now: Instant) {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.release();
        }
    }

    /// Give the held `ESC` and the keys after it back as they came.
    fn release(&mut self) {
        if let Some(held) = self.held.take() {
            self.queue.push_back(Event::Key(held.escape));
            for key in held.keys {
                self.queue.push_back(Event::Key(key));
            }
        }
    }
}

/// The character a key types, when it is one the bytes of a report are read
/// as: a plain or shifted character, never a chord.
fn plain_char(key: &KeyEvent) -> Option<char> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if !key.modifiers.is_empty() && key.modifiers != KeyModifiers::SHIFT {
        return None;
    }
    match key.code {
        KeyCode::Char(text) => Some(text),
        _ => None,
    }
}

/// Whether the key is a lone `ESC`, the first byte of a sequence the read
/// boundary cut in two.
fn is_escape(key: &KeyEvent) -> bool {
    key.code == KeyCode::Esc && key.modifiers.is_empty() && key.kind != KeyEventKind::Release
}

/// What the text after a held `ESC` spells so far.
fn shape(text: &str) -> Tail {
    let Some(rest) = text.strip_prefix('[') else {
        return Tail::Not;
    };
    match rest.as_bytes().first() {
        None => Tail::Partial,
        Some(b'<') => report(&rest[1..], Form::Sgr),
        Some(b'M') => normal_report(&rest[1..]),
        Some(b'0'..=b'9') => report(rest, Form::Rxvt),
        Some(_) => Tail::Not,
    }
}

/// An SGR or rxvt report: three `;`-separated numbers and the byte closing it.
fn report(text: &str, form: Form) -> Tail {
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        match ch {
            '0'..='9' => {}
            ';' if parts.len() < 2 => {
                parts.push(&text[start..index]);
                start = index + 1;
            }
            'M' | 'm' => {
                if form == Form::Rxvt && ch == 'm' {
                    return Tail::Not;
                }
                parts.push(&text[start..index]);
                if parts.len() != 3 || parts.iter().any(|part| part.is_empty()) {
                    return Tail::Unknown;
                }
                return mouse(&parts, form, ch);
            }
            // A `;` where no number belongs, or a letter that closes nothing:
            // whatever this is, it is not a report.
            ';' => return Tail::Unknown,
            _ => return Tail::Not,
        }
    }
    parts.push(&text[start..]);
    if parts.len() > 3 {
        return Tail::Unknown;
    }
    Tail::Partial
}

/// The report from the three numbers it spells.
fn mouse(parts: &[&str], form: Form, close: char) -> Tail {
    let Ok(cb) = parts[0].parse::<u8>() else {
        return Tail::Unknown;
    };
    let cb = match form {
        Form::Sgr => cb,
        Form::Rxvt => match cb.checked_sub(32) {
            Some(cb) => cb,
            None => return Tail::Unknown,
        },
    };
    let Ok(column) = parts[1].parse::<u16>() else {
        return Tail::Unknown;
    };
    let Ok(row) = parts[2].parse::<u16>() else {
        return Tail::Unknown;
    };
    let Some((kind, modifiers)) = decode(cb) else {
        return Tail::Unknown;
    };
    let kind = match kind {
        MouseEventKind::Down(button) if close == 'm' => MouseEventKind::Up(button),
        other => other,
    };
    Tail::Report(MouseEvent {
        kind,
        column: column.saturating_sub(1),
        row: row.saturating_sub(1),
        modifiers,
    })
}

/// The normal report: `ESC [ M Cb Cx Cy`, whose three bytes the split leaves
/// as three keys.
fn normal_report(text: &str) -> Tail {
    let mut bytes = [0u8; 3];
    let mut count = 0;
    for ch in text.chars() {
        if count == 3 {
            return Tail::Unknown;
        }
        if !(' '..='~').contains(&ch) {
            return Tail::Not;
        }
        bytes[count] = ch as u8;
        count += 1;
    }
    if count < 3 {
        return Tail::Partial;
    }
    let Some((kind, modifiers)) = decode(bytes[0].saturating_sub(32)) else {
        return Tail::Unknown;
    };
    let column = u16::from(bytes[1].saturating_sub(32)).saturating_sub(1);
    let row = u16::from(bytes[2].saturating_sub(32)).saturating_sub(1);
    Tail::Report(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    })
}

/// The button and the modifiers a `Cb` byte names. The bit layout is the
/// terminal's, not this crate's: two bits of button, shift, meta, control,
/// dragging, and two more bits of button.
fn decode(cb: u8) -> Option<(MouseEventKind, KeyModifiers)> {
    let button = (cb & 0b0000_0011) | ((cb & 0b1100_0000) >> 4);
    let dragging = cb & 0b0010_0000 == 0b0010_0000;
    let kind = match (button, dragging) {
        (0, false) => MouseEventKind::Down(MouseButton::Left),
        (1, false) => MouseEventKind::Down(MouseButton::Middle),
        (2, false) => MouseEventKind::Down(MouseButton::Right),
        (0, true) => MouseEventKind::Drag(MouseButton::Left),
        (1, true) => MouseEventKind::Drag(MouseButton::Middle),
        (2, true) => MouseEventKind::Drag(MouseButton::Right),
        (3, false) => MouseEventKind::Up(MouseButton::Left),
        (3, true) | (4, true) | (5, true) => MouseEventKind::Moved,
        (4, false) => MouseEventKind::ScrollUp,
        (5, false) => MouseEventKind::ScrollDown,
        (6, false) => MouseEventKind::ScrollLeft,
        (7, false) => MouseEventKind::ScrollRight,
        _ => return None,
    };
    let mut modifiers = KeyModifiers::empty();
    if cb & 0b0000_0100 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if cb & 0b0000_1000 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if cb & 0b0001_0000 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    Some((kind, modifiers))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> Instant {
        Instant::now() + Duration::from_millis(millis)
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::empty()))
    }

    /// The keys a report's tail is read as when its first byte arrived on its
    /// own, in the order the parser makes them.
    fn cut(text: &str, start: Instant) -> Rejoin {
        let mut rejoin = Rejoin::new();
        rejoin.push(key(KeyCode::Esc), start);
        for ch in text.chars() {
            rejoin.push(key(KeyCode::Char(ch)), start);
        }
        rejoin
    }

    /// The mouse event `text` spells, or a panic naming what came instead.
    fn report(text: &str) -> Option<MouseEvent> {
        let mut rejoin = cut(text, at(0));
        match rejoin.pop() {
            Some(Event::Mouse(mouse)) => {
                assert!(rejoin.pop().is_none(), "{text}: more than one event");
                assert!(rejoin.deadline().is_none(), "{text}: still holding");
                Some(mouse)
            }
            Some(other) => panic!("{text}: {other:?}"),
            None => None,
        }
    }

    #[test]
    fn a_wheel_report_cut_after_its_escape_is_one_mouse_event() {
        let mouse = report("[<64;10;5M").expect("a mouse event");
        assert_eq!(mouse.kind, MouseEventKind::ScrollUp);
        assert_eq!((mouse.column, mouse.row), (9, 4));
        assert_eq!(mouse.modifiers, KeyModifiers::empty());
    }

    #[test]
    fn a_release_report_carries_the_modifiers_it_spells() {
        let mouse = report("[<16;3;7m").expect("a mouse event");
        assert_eq!(mouse.kind, MouseEventKind::Up(MouseButton::Left));
        assert_eq!((mouse.column, mouse.row), (2, 6));
        assert_eq!(mouse.modifiers, KeyModifiers::CONTROL);
    }

    #[test]
    fn an_rxvt_report_is_read_with_its_offset_and_its_three_bytes() {
        let mouse = report("[M`*%").expect("a mouse event");
        assert_eq!(mouse.kind, MouseEventKind::ScrollUp);
        assert_eq!((mouse.column, mouse.row), (9, 4));
    }

    #[test]
    fn an_escape_alone_is_handed_over_once_its_hold_is_out() {
        let now = at(0);
        let mut rejoin = Rejoin::new();
        rejoin.push(key(KeyCode::Esc), now);
        assert!(rejoin.pop().is_none(), "held, not yet given");
        rejoin.expire(rejoin.deadline().expect("a deadline"));
        assert!(matches!(rejoin.pop(), Some(Event::Key(k)) if k.code == KeyCode::Esc));
        assert!(rejoin.pop().is_none());
        assert!(rejoin.deadline().is_none());
    }

    #[test]
    fn an_escape_before_typing_is_given_back_before_the_keys_typed() {
        let now = at(0);
        let mut rejoin = Rejoin::new();
        rejoin.push(key(KeyCode::Esc), now);
        rejoin.push(key(KeyCode::Char('x')), now);
        assert!(matches!(rejoin.pop(), Some(Event::Key(k)) if k.code == KeyCode::Esc));
        assert!(matches!(rejoin.pop(), Some(Event::Key(k)) if k.code == KeyCode::Char('x')));
        assert!(rejoin.pop().is_none());
    }

    #[test]
    fn an_escape_before_another_event_hands_both_over() {
        let now = at(0);
        let mut rejoin = Rejoin::new();
        rejoin.push(key(KeyCode::Esc), now);
        rejoin.push(Event::Resize(80, 24), now);
        assert!(matches!(rejoin.pop(), Some(Event::Key(k)) if k.code == KeyCode::Esc));
        assert!(matches!(rejoin.pop(), Some(Event::Resize(80, 24))));
    }

    #[test]
    fn a_report_with_a_button_this_crate_cannot_name_types_nothing() {
        assert!(report("[<98;10;5M").is_none(), "no key and no event");
    }

    #[test]
    fn a_sequence_that_is_not_a_report_is_given_back_as_it_came() {
        let mut rejoin = cut("[Az", at(0));
        let mut given = Vec::new();
        while let Some(event) = rejoin.pop() {
            given.push(event);
        }
        let codes: Vec<KeyCode> = given
            .iter()
            .map(|event| match event {
                Event::Key(k) => k.code,
                other => panic!("{other:?}"),
            })
            .collect();
        let expected: Vec<KeyCode> = "\x1b[Az".chars().map(KeyCode::Char).collect();
        assert_eq!(&codes[1..], &expected[1..]);
        assert_eq!(codes[0], KeyCode::Esc);
    }

    #[test]
    fn a_chord_after_the_escape_ends_the_hold_without_joining_it() {
        let now = at(0);
        let mut rejoin = Rejoin::new();
        rejoin.push(key(KeyCode::Esc), now);
        let chord = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        rejoin.push(chord, now);
        assert!(matches!(rejoin.pop(), Some(Event::Key(k)) if k.code == KeyCode::Esc));
        assert!(
            matches!(rejoin.pop(), Some(Event::Key(k)) if k.modifiers == KeyModifiers::CONTROL)
        );
    }
}

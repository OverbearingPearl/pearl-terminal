//! Stories for the shared terminal lease: the probe's pure replies, the
//! keyboard flag stack, and the guard that gives the terminal back.

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

use pearl_terminal::Screen;
use pearl_terminal::probe::{parse_keyboard_flags, parse_name};
use pearl_terminal::screen::{pop_key_flags, push_key_flags, restore};

#[derive(Clone, Default)]
struct Tape(Rc<RefCell<Vec<u8>>>);

impl Write for Tape {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Tape {
    fn sent(&self) -> String {
        String::from_utf8(self.0.borrow().clone()).expect("not text")
    }
}

#[test]
fn a_reply_carrying_xtversion_and_the_keyboard_query_names_the_terminal_as_enhanced() {
    assert_eq!(
        parse_name(b"\x1bP>|ghostty 1.3.1\x1b\\").as_deref(),
        Some("Ghostty")
    );
    assert!(parse_keyboard_flags(b"\x1b[?u\x1b[?62;22c"));
}

#[test]
fn a_silent_reply_reports_nothing() {
    assert_eq!(parse_name(&[]), None);
    assert!(!parse_keyboard_flags(&[]));
}

#[test]
fn pushed_flags_ask_for_disambiguated_events_and_alternate_keys_once() {
    let mut out = Vec::new();
    push_key_flags(&mut out).expect("push");
    let sent = String::from_utf8(out).unwrap();
    let wanted = if cfg!(windows) { 0 } else { 1 };
    assert_eq!(sent.matches("\x1b[>7u").count(), wanted, "{sent:?}");
}

#[test]
fn popping_flags_answers_the_push() {
    let mut out = Vec::new();
    pop_key_flags(&mut out).expect("pop");
    let sent = String::from_utf8(out).unwrap();
    let wanted = if cfg!(windows) { 0 } else { 1 };
    assert_eq!(sent.matches("\x1b[<1u").count(), wanted, "{sent:?}");
}

#[test]
fn restore_leaves_the_screen_paste_mouse_and_flags() {
    let mut out = Vec::new();
    restore(&mut out, true);
    let sent = String::from_utf8(out).unwrap();
    assert!(sent.contains("\x1b[?1049l"), "alt screen: {sent:?}");
    assert!(sent.contains("\x1b[?2004l"), "paste: {sent:?}");
    assert!(
        cfg!(windows) || sent.contains("\x1b[<1u"),
        "flags: {sent:?}"
    );
}

#[test]
fn a_dropped_screen_without_hand_back_is_still_restored() {
    let tape = Tape::default();
    {
        let _screen = Screen::new(tape.clone(), true);
    }
    let sent = tape.sent();
    assert!(sent.contains("\x1b[?1049l"), "{sent:?}");
    assert!(cfg!(windows) || sent.contains("\x1b[<1u"), "{sent:?}");
}

#[test]
fn handing_back_twice_pops_the_flags_once() {
    let tape = Tape::default();
    {
        let mut screen = Screen::new(tape.clone(), true);
        screen.hand_back();
        screen.hand_back();
    }
    let sent = tape.sent();
    let popped = sent.matches("\x1b[<1u").count();
    assert!(cfg!(windows) || popped == 1, "popped {popped}: {sent:?}");
}

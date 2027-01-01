//! Stories for the shared terminal lease: the probe's pure replies, the
//! keyboard flag stack, and the guard that gives the terminal back.

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

use pearl_terminal::Screen;
use pearl_terminal::notice::notice;
use pearl_terminal::probe::{
    Encoding, Platform, Support, Terminal, Width, parse_keyboard_flags, parse_name, suggest,
    width_from_columns, width_override,
};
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
fn a_terminal_that_answered_the_kitty_query_is_full_support() {
    let terminal = Terminal::new("Ghostty", Encoding::Enhanced);
    assert_eq!(terminal.support(), Support::Full);
    assert!(notice(&terminal, Platform::Linux).is_none(), "quiet");
}

#[test]
fn a_named_terminal_without_the_kitty_query_copy_is_degraded_and_silent() {
    let terminal = Terminal::new("Terminal.app", Encoding::Plain);
    assert_eq!(terminal.support(), Support::Degraded);
    assert!(
        notice(&terminal, Platform::MacOs).is_none(),
        "no words, the screen just unbinds the chords"
    );
}

#[test]
fn a_silent_terminal_is_legacy_and_is_told_what_to_install() {
    let terminal = Terminal::unknown();
    assert_eq!(terminal.support(), Support::Legacy);

    let windows = notice(&terminal, Platform::Windows).expect("notice");
    assert!(windows.contains("unknown terminal"), "{windows}");
    assert!(windows.contains("Microsoft.WindowsTerminal"), "{windows}");
    assert!(windows.contains("Press Enter"), "{windows}");

    let mac = notice(&terminal, Platform::MacOs).expect("notice");
    assert!(mac.contains("Ghostty"), "{mac}");
    let linux = notice(&terminal, Platform::Linux).expect("notice");
    assert!(linux.contains("kitty"), "{linux}");
    assert!(suggest(Platform::Linux).is_some());
}

#[test]
fn a_silent_terminal_that_does_not_claim_a_known_name_is_still_legacy() {
    // The Windows console without Windows Terminal sets neither WT_SESSION nor
    // TERM_PROGRAM, so the probe has no name and no reply: nothing to trust.
    let terminal = Terminal::unknown();
    assert!(!terminal.answered());
    assert_eq!(terminal.support(), Support::Legacy);
}

#[test]
fn the_notice_waits_for_enter_and_clears_before_the_frame() {
    let tape = Tape::default();
    let mut out = tape.clone();
    let mut keys: &[u8] = b"\n";
    notice_for_test(&mut out, &mut keys, "boom");
    let sent = tape.sent();
    assert!(sent.starts_with("\x1b[2J\x1b[Hboom"), "{sent:?}");
    assert!(sent.ends_with("\x1b[2J\x1b[H"), "{sent:?}");
}

#[test]
fn an_ambiguous_glyph_two_columns_wide_means_a_wide_terminal() {
    assert_eq!(width_from_columns(5, 7), Width::Wide);
    assert_eq!(width_from_columns(5, 6), Width::Narrow);
    // A console that could not move the cursor tells us nothing.
    assert_eq!(width_from_columns(5, 5), Width::Narrow);
    assert_eq!(width_from_columns(5, 3), Width::Narrow);
}

#[test]
fn the_environment_word_overrides_the_measurement_and_auto_leaves_it_alone() {
    assert_eq!(width_override(Some("wide")), Some(Width::Wide));
    assert_eq!(width_override(Some(" NARROW ")), Some(Width::Narrow));
    assert_eq!(width_override(Some("auto")), None);
    assert_eq!(width_override(None), None);
}

#[test]
fn a_terminal_carries_the_width_settled_on_it() {
    let terminal = Terminal::unknown();
    assert_eq!(terminal.width(), Width::Narrow);
    assert_eq!(terminal.with_width(Width::Wide).width(), Width::Wide);
}

fn notice_for_test(out: &mut Tape, keys: &mut &[u8], message: &str) {
    pearl_terminal::acknowledge(out, keys, message).expect("acknowledge");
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

#[test]
fn a_wheel_report_the_tty_read_cut_in_two_is_one_mouse_event_not_a_key() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
    use pearl_terminal::Event;
    use pearl_terminal::rejoin::Rejoin;

    let now = std::time::Instant::now();
    let mut rejoin = Rejoin::new();
    rejoin.push(
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty())),
        now,
    );
    for ch in "[<64;10;5M".chars() {
        rejoin.push(
            Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty())),
            now,
        );
    }
    match rejoin.pop() {
        Some(Event::Mouse(mouse)) => assert_eq!(mouse.kind, MouseEventKind::ScrollUp),
        other => panic!("{other:?}"),
    }
    assert!(rejoin.pop().is_none(), "no M key reaches the screen");
}

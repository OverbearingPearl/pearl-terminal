# pearl-terminal

The terminal lease the pearl screens share: ask the terminal what it is before
the first key is read, borrow and return raw mode, the alternate buffer, paste,
mouse and the keyboard flag stack on every way out, and wait for input without
polling a frame nobody asked for.

## In the family

- **Built on:** nothing from PEARL.
- **Used by:** [pearl-tui](https://github.com/OverbearingPearl/pearl-tui),
  `pearl-ui` in [pearl-agent](https://github.com/OverbearingPearl/pearl-agent),
  and [pearl-keys-playground](https://github.com/OverbearingPearl/pearl-keys-playground).

See [the family map](https://github.com/OverbearingPearl/pearl-agent#the-family)
for where this crate sits among the rest.

```rust
let mut screen = Screen::enter(io::stdout(), Enter { mouse: true })?;
let info = probe();
let enhanced = screen.enhance(info.encoding());
let mut runtime = Runtime::new();
loop {
    draw(...)?;
    match runtime.next()? {
        Event::Key(key) => ...,
        Event::Tick => ...,
        Event::Wake => ...,
        _ => {}
    }
}
```

`probe` speaks XTVERSION, the kitty keyboard query and a DA1 fence; its reply
parsers are pure and tested. `Screen` is a guard: dropping it hands the terminal
back, and its panic hook does the same for a panic. `Runtime::next` blocks until
a terminal event, a `Waker::wake` from any thread, or a tick the screen asked
for -- a screen at rest sets no tick and draws nothing.

A mouse report whose first byte ends a tty read arrives cut in two -- a lone
`ESC`, then `[<64;10;5M` as ten keys -- and the `M` at the end of it opens what
a screen binds there. `Runtime::next` holds the lone `ESC` for 30ms, puts the
report back together as the one mouse event it always was, and only gives the
`ESC` back as the Esc key when nothing follows it. The hold costs no tick: the
runtime wakes for it on its own, and a screen at rest still sets none.

## Support tiers

`probe()` answers with a name and an encoding, and `Terminal::support()` turns
both into one of three tiers. Nothing is asked of the person in the first two.

- `Support::Full`: the terminal answered the kitty keyboard query, so chords
  such as `C-i` and `M-f` arrive distinct. Draw and bind everything.
- `Support::Degraded`: the terminal draws the frame and reads keys, but folds
  shifted keys into the same byte. The screen leaves the chords its editors
  cannot read unbound; the person sees nothing. Being named by the probe or by
  `$TERM_PROGRAM`/`$TERM` is what separates this from the tier below: nothing
  answered, but something identified the host.
- `Support::Legacy`: nothing answered and nothing named the host. The frame may
  arrive as squares. `notice()` gives the message to show -- it names a terminal
  to install for the platform (`suggest(platform())`), and `acknowledge()` shows
  it, waits for Enter and clears it. `ground()` does both when a notice is due.
  The screen is still drawn afterwards: the notice is advice, not a refusal.

```rust
let info = probe();
let mut screen = Screen::enter(io::stdout(), Enter { mouse: true })?;
ground(&mut io::stdout(), &mut io::stdin().lock(), &info)?;
```

Do not downgrade the frame's characters to ASCII on a legacy terminal. The
missing-glyph signal cannot be probed -- a silent terminal is silent -- and a
guessed downgrade looks worse than squares and splits rendering in two.

## Windows

`Screen::enter` turns on virtual terminal processing for the console before it
takes raw mode, so `execute!` writes escape sequences instead of falling back to
WinAPI calls. That is a mode of the console, not of the screen, so nothing
turns it back off on the way out.

The console's default font still decides whether box-drawing and block
characters have glyphs. A bare `cmd.exe` window on Windows 10 starts on Raster
Fonts, which has none of them, and the frame arrives as a row of squares. Use
Windows Terminal there (`winget install Microsoft.WindowsTerminal`), or set the
window's font to Consolas or Cascadia Mono. `probe` reports `Windows Terminal`
when `WT_SESSION` is set and `unknown terminal` otherwise, which is the one
thing a screen can tell the two apart by: the console answers nothing to
XTVERSION.

```sh
cargo test
```

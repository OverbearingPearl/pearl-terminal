# pearl-terminal

The terminal lease the pearl screens share: ask the terminal what it is before
the first key is read, borrow and return raw mode, the alternate buffer, paste,
mouse and the keyboard flag stack on every way out, and wait for input without
polling a frame nobody asked for.

Used by [pearl-agent](https://github.com/OverbearingPearl/pearl-agent) and
[pearl-keys-playground](https://github.com/OverbearingPearl/pearl-keys-playground).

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

```sh
cargo test
```

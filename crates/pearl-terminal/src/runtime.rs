//! Wait for something to happen instead of asking every hundred milliseconds.
//!
//! One blocking `next` returns the first of: a terminal event, a wake from any
//! thread holding a [`Waker`], or -- when the screen has something moving on it
//! -- one tick. A screen with nothing to draw parks in the terminal's own
//! reader, so an idle surface costs no frames and no wake-ups. The runtime
//! carries no policy about what is drawn or when: the screen sets the tick
//! while work is live and clears it when the screen settles.

use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossterm::event::{Event as TerminalEvent, EventStream, KeyEvent, KeyEventKind, MouseEvent};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::executor::block_on;
use futures::{FutureExt, StreamExt};

use crate::rejoin::Rejoin;

/// What a live screen waits on.
#[derive(Debug)]
pub enum Event {
    /// A key press or repeat. Releases are dropped before a screen sees them.
    Key(KeyEvent),
    /// Bracketed paste: text handed over whole.
    Paste(String),
    /// The glass changed size, in columns and rows.
    Resize(u16, u16),
    /// A mouse button, wheel or movement event.
    Mouse(MouseEvent),
    /// The tick period the screen asked for has elapsed.
    Tick,
    /// A thread holding a [`Waker`] has something for the screen.
    Wake,
}

/// Wake the runtime from any thread. Cloning is cheap; a wake is one send on
/// an unbounded channel, so a worker never waits for a frame.
#[derive(Clone)]
pub struct Waker {
    tx: UnboundedSender<Signal>,
}

impl Waker {
    /// Ask the runtime to return [`Event::Wake`] to the screen.
    pub fn wake(&self) {
        let _ = self.tx.unbounded_send(Signal::Wake);
    }
}

#[derive(Debug, Clone, Copy)]
enum Signal {
    Wake,
    Tick,
    /// A held `ESC` has waited out its hold and is the Esc key after all.
    Release,
}

struct TickerState {
    period: Option<Duration>,
    /// When the next tick is due, kept absolute so a release armed in between
    /// does not push the tick back.
    next_tick: Option<Instant>,
    /// When a held `ESC` is given up on, set by the runtime and cleared here
    /// the one time it fires.
    release: Option<Instant>,
    stopped: bool,
}

struct Ticker {
    state: Arc<(Mutex<TickerState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl Ticker {
    fn spawn(tx: UnboundedSender<Signal>) -> Self {
        let state = Arc::new((
            Mutex::new(TickerState {
                period: None,
                next_tick: None,
                release: None,
                stopped: false,
            }),
            Condvar::new(),
        ));
        let shared = state.clone();
        let handle = thread::Builder::new()
            .name(String::from("pearl-terminal-ticker"))
            .spawn(move || ticker_loop(shared, tx))
            .ok();
        Ticker { state, handle }
    }

    fn set(&self, period: Option<Duration>) {
        let (lock, cv) = &*self.state;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.period = period;
        state.next_tick = period.map(|period| Instant::now() + period);
        cv.notify_all();
    }

    /// Arm the one-shot release at `deadline`, or disarm it when nothing is
    /// held. Every call is the whole truth: a hold that was released cannot
    /// leave a release behind to wake the screen for nothing.
    fn arm_release(&self, deadline: Option<Instant>) {
        let (lock, cv) = &*self.state;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if state.release != deadline {
            state.release = deadline;
            cv.notify_all();
        }
    }

    fn stop(&mut self) {
        let (lock, cv) = &*self.state;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.stopped = true;
        cv.notify_all();
        drop(state);
        if let Some(handle) = self.handle.take() {
            handle.join().ok();
        }
    }
}

fn ticker_loop(shared: Arc<(Mutex<TickerState>, Condvar)>, tx: UnboundedSender<Signal>) {
    let (lock, cv) = &*shared;
    loop {
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopped {
            return;
        }
        let now = Instant::now();
        let due = match (state.next_tick, state.release) {
            (Some(tick), Some(release)) => Some(tick.min(release)),
            (tick, release) => tick.or(release),
        };
        let Some(due) = due else {
            state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        if due > now {
            let (next, _) = cv
                .wait_timeout(state, due - now)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
            continue;
        }
        let mut tick = false;
        if state.next_tick == Some(due) {
            tick = true;
            // The next tick is measured from now, not from the one that
            // should have fired: a screen that paused for a second is owed
            // one tick, not thirty to catch up with.
            state.next_tick = state.period.map(|period| Instant::now() + period);
        }
        let mut release = false;
        if state.release == Some(due) {
            release = true;
            state.release = None;
        }
        drop(state);
        if tick {
            let _ = tx.unbounded_send(Signal::Tick);
        }
        if release {
            let _ = tx.unbounded_send(Signal::Release);
        }
    }
}

/// The screen's single blocking wait over terminal events, wakes and ticks.
pub struct Runtime {
    stream: EventStream,
    signals: UnboundedReceiver<Signal>,
    /// Keeping one sender in the runtime means the signal channel never closes
    /// while the runtime is alive: `next` sees `None` only after a drop.
    keep: UnboundedSender<Signal>,
    waker: Waker,
    ticker: Ticker,
    /// Puts a mouse report the tty read cut in two back together.
    rejoin: Rejoin,
}

impl Runtime {
    /// Start reading the terminal. Call after the startup probe: the reader
    /// owns the tty from here on and would eat a query's reply.
    pub fn new() -> Runtime {
        let (tx, rx) = unbounded();
        Runtime {
            stream: EventStream::new(),
            signals: rx,
            keep: tx.clone(),
            waker: Waker { tx: tx.clone() },
            ticker: Ticker::spawn(tx),
            rejoin: Rejoin::new(),
        }
    }

    /// A handle other threads can hold to wake this runtime.
    pub fn waker(&self) -> Waker {
        self.waker.clone()
    }

    /// Ask for a tick every `period`, or `None` to park until input or a
    /// wake arrives. The screen sets a period only while something is moving.
    pub fn set_tick(&mut self, period: Option<Duration>) {
        self.ticker.set(period);
    }

    /// Block until the next event, wake or tick.
    pub fn next(&mut self) -> io::Result<Event> {
        loop {
            self.rejoin.expire(Instant::now());
            if let Some(event) = self.rejoin.pop() {
                return Ok(event);
            }
            // Wake once more when a held `ESC` has waited out its hold, even
            // when the screen asked for no tick at all.
            self.ticker.arm_release(self.rejoin.deadline());
            let stream = &mut self.stream;
            let signals = &mut self.signals;
            let _keep = &self.keep;
            let outcome: io::Result<Step> = block_on(async {
                futures::select! {
                    event = stream.next().fuse() => match event {
                        Some(Ok(event)) => Ok(match map_event(event) {
                            Some(event) => Step::Terminal(event),
                            // A release or focus event is not something a
                            // screen acts on; wait for the next event instead
                            // of returning an empty one.
                            None => Step::Wait,
                        }),
                        Some(Err(error)) => Err(error),
                        None => Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "the terminal event stream ended",
                        )),
                    },
                    signal = signals.next().fuse() => Ok(match signal {
                        Some(Signal::Wake) => Step::Event(Event::Wake),
                        Some(Signal::Tick) => Step::Event(Event::Tick),
                        // Nothing to hand over: the loop expires the hold and
                        // gives the screen its Esc.
                        Some(Signal::Release) | None => Step::Wait,
                    }),
                }
            });
            match outcome? {
                Step::Event(event) => return Ok(event),
                Step::Terminal(event) => self.rejoin.push(event, Instant::now()),
                Step::Wait => {}
            }
        }
    }
}

/// What one wait handed back: something for the screen, something to put
/// through the rejoin, or nothing to do yet.
enum Step {
    Event(Event),
    Terminal(Event),
    Wait,
}

impl Default for Runtime {
    fn default() -> Self {
        Runtime::new()
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.ticker.stop();
        self.keep.close_channel();
    }
}

/// One crossterm event as the screen sees it. Releases never change state and
/// are dropped here, once, so no screen has to remember the filter.
fn map_event(event: TerminalEvent) -> Option<Event> {
    match event {
        TerminalEvent::Key(key) if key.kind == KeyEventKind::Release => None,
        TerminalEvent::Key(key) => Some(Event::Key(key)),
        TerminalEvent::Paste(text) => Some(Event::Paste(text)),
        TerminalEvent::Resize(columns, rows) => Some(Event::Resize(columns, rows)),
        TerminalEvent::Mouse(mouse) => Some(Event::Mouse(mouse)),
        // Focus changes do not change what a screen shows.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticker_with_no_period_is_silent_and_wakes_when_asked() {
        let (tx, mut rx) = unbounded();
        let mut ticker = Ticker::spawn(tx);
        ticker.set(Some(Duration::from_millis(10)));
        let first = block_on(rx.next());
        assert!(matches!(first, Some(Signal::Tick)));
        ticker.set(None);
        ticker.stop();
    }

    #[test]
    fn an_armed_release_wakes_a_ticker_that_has_no_period() {
        let (tx, mut rx) = unbounded();
        let mut ticker = Ticker::spawn(tx);
        ticker.arm_release(Some(Instant::now() + Duration::from_millis(10)));
        let first = block_on(rx.next());
        assert!(matches!(first, Some(Signal::Release)), "{first:?}");
        ticker.stop();
    }

    #[test]
    fn a_tick_and_a_release_take_turns_without_one_pushing_the_other_back() {
        let (tx, mut rx) = unbounded();
        let mut ticker = Ticker::spawn(tx);
        ticker.set(Some(Duration::from_millis(40)));
        ticker.arm_release(Some(Instant::now() + Duration::from_millis(10)));
        assert!(matches!(block_on(rx.next()), Some(Signal::Release)));
        assert!(matches!(block_on(rx.next()), Some(Signal::Tick)));
        ticker.set(None);
        ticker.stop();
    }

    #[test]
    fn a_waker_sends_a_wake_that_the_runtime_would_return() {
        let (tx, mut rx) = unbounded();
        let waker = Waker { tx: tx.clone() };
        waker.wake();
        let got = block_on(rx.next());
        assert!(matches!(got, Some(Signal::Wake)));
    }
}

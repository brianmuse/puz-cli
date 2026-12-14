//! Watch a search at work: a host can ask for the letters the letter-by-letter search
//! (`letters::Search`) holds as it runs, a few times a second, to draw them on the grid.
//!
//! The watcher belongs to one thread: [`with`] sets it, runs the work and takes it away. A search
//! on another thread at the same time sends nothing. With no watcher a search pays one
//! thread-local read every 32 steps.

use instant::Instant;
use std::cell::RefCell;
use std::time::Duration;

/// The squares a search holds now: (x, y, letter).
pub type Squares = Vec<(usize, usize, char)>;

struct Watcher {
    send: Box<dyn FnMut(&Squares)>,
    every: Duration,
    last: Option<Instant>,
}

thread_local! {
    static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) };
}

/// Run `work` with `send` getting the search's letters at most once per `every`.
pub fn with<T>(every: Duration, send: impl FnMut(&Squares) + 'static, work: impl FnOnce() -> T) -> T {
    WATCHER.with(|w| *w.borrow_mut() = Some(Watcher { send: Box::new(send), every, last: None }));
    // Take the watcher away again even when `work` panics.
    struct Off;
    impl Drop for Off {
        fn drop(&mut self) {
            WATCHER.with(|w| *w.borrow_mut() = None);
        }
    }
    let _off = Off;
    work()
}

/// Whether a watcher waits for letters now (and it is time to send them).
pub fn due() -> bool {
    WATCHER.with(|w| match &*w.borrow() {
        Some(x) => x.last.is_none_or(|t| t.elapsed() >= x.every),
        None => false,
    })
}

/// Send the letters to the watcher (when there is one).
pub fn send(squares: &Squares) {
    WATCHER.with(|w| {
        if let Some(x) = &mut *w.borrow_mut() {
            x.last = Some(Instant::now());
            (x.send)(squares);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn sends_only_inside_with_and_not_too_often() {
        assert!(!due());
        let got = Rc::new(RefCell::new(0));
        let g = got.clone();
        with(Duration::from_secs(60), move |_| *g.borrow_mut() += 1, || {
            assert!(due());
            send(&vec![(0, 0, 'A')]);
            // Sent a moment ago: not due again for a minute.
            assert!(!due());
        });
        assert_eq!(*got.borrow(), 1);
        assert!(!due());
        send(&vec![]);
        assert_eq!(*got.borrow(), 1);
    }
}

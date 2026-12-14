//! Running engine work on several threads. In WebAssembly there are no threads, so the same calls
//! run one item at a time on the calling thread (a Web Worker, so the page stays responsive).

use anyhow::Result;

/// Engine work (word lists are ~100MB each) runs on at most this many threads.
pub const MAX_THREADS: usize = 4;

/// One-thread mode (`set_one_thread`).
static ONE_THREAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Run all engine work on the calling thread (true): no thread is started, here or in
/// ingrid_core, and autofill runs one search at a time (`autofill::autofill_repair` runs one
/// first-fill search instead of four). For a fair one-core comparison and for hosts that want one
/// core. Set it before any work starts (it applies to the whole program).
pub fn set_one_thread(on: bool) {
    ONE_THREAD.store(on, std::sync::atomic::Ordering::Relaxed);
    ingrid_core::util::set_one_thread(on);
}

/// Whether one-thread mode is on (`set_one_thread`). False in WebAssembly, which has one thread
/// anyway and its own one-at-a-time paths.
pub fn one_thread() -> bool {
    ONE_THREAD.load(std::sync::atomic::Ordering::Relaxed)
}

/// How many threads to use, at most `max`. Always 1 in WebAssembly and in one-thread mode.
pub fn threads(max: usize) -> usize {
    if cfg!(target_arch = "wasm32") || one_thread() {
        return 1;
    }
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, max.max(1))
}

/// How many items run at once with `parallel`. Callers use it to split a time budget.
pub fn max_threads() -> usize {
    if cfg!(target_arch = "wasm32") || one_thread() { 1 } else { MAX_THREADS }
}

/// Run `f` on each item, at most MAX_THREADS at a time, keeping the order.
pub fn parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    parallel_upto(items, MAX_THREADS, f)
}

/// Run `f` on each item, at most `max` at a time (and no more than the machine has), keeping the
/// order.
pub fn parallel_upto<T: Sync, R: Send>(items: &[T], max: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let n = threads(max);
    if n == 1 {
        return items.iter().map(&f).collect();
    }
    let mut out = vec![];
    for chunk in items.chunks(n) {
        let r: Vec<R> = std::thread::scope(|s| {
            let hs: Vec<_> = chunk.iter().map(|t| s.spawn(|| f(t))).collect();
            hs.into_iter().map(|h| h.join().expect("engine thread panicked")).collect()
        });
        out.extend(r);
    }
    out
}

/// Like `parallel`, but each thread takes the next item as soon as it is free, instead of waiting
/// for its whole batch. So a thread keeps its word list from one item to the next.
pub fn queue<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let n = threads(MAX_THREADS).min(items.len());
    if n <= 1 {
        return items.iter().map(&f).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<(usize, R)> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..n)
            .map(|_| {
                s.spawn(|| {
                    let mut mine = vec![];
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(t) = items.get(i) else { break };
                        mine.push((i, f(t)));
                    }
                    mine
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().expect("engine thread panicked")).collect()
    });
    out.sort_by_key(|(i, _)| *i);
    out.into_iter().map(|(_, r)| r).collect()
}

/// Run `n` copies of a worker loop at once and wait for them all. With one thread the worker runs
/// on the calling thread.
pub fn workers(n: usize, f: impl Fn() -> Result<()> + Sync) -> Result<()> {
    if n <= 1 {
        return f();
    }
    std::thread::scope(|s| -> Result<()> {
        let hs: Vec<_> = (0..n).map(|_| s.spawn(&f)).collect();
        for h in hs {
            h.join().expect("engine thread panicked")?;
        }
        Ok(())
    })
}

/// Timing probe for start-up work (`ingrid_core::util::phase`): with `PUZ_PHASES` set, print
/// `PHASE name ms` to stderr.
pub fn phase(name: &str) {
    ingrid_core::util::phase(name);
}

//! Swords Fill searches for an initial assignment and then repairs weak entries.
//! The public entry point is [`run`]. See [`autofill_repair`] for the default method.
//! [`autofill`] retains the earlier search for controlled comparisons.
//!
//! Letters supplied by the constructor stay fixed. Only new answers are judged.
//! Block suggestions use a separate time budget after the fill.

use crate::engine::{self, FillStatus, Heat, Options};
use crate::par::parallel;
use crate::puzzle::{Dir, Puzzle, SlotInfo};
use crate::pattern::add_block_closing;
use crate::suggest::grid_problems;
use crate::words::{self, Flag, GOOD};
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use instant::Instant;
use std::time::Duration;

pub struct AutofillOptions {
    /// Total time.
    pub seconds: Duration,
    /// The lowest word-list score allowed where the grid needs weaker words.
    pub relax_to: u16,
    /// Stop at the first complete fill: no extra starts, no polish. The
    /// web app shows that fill at once, then runs the full autofill. The command line leaves it off.
    pub first_only: bool,
    /// Random starts per round (default 4) and the first start's number (default 0). The web app
    /// runs autofill on several workers at once, each with its own starts, and keeps the best.
    pub starts: usize,
    pub seed_base: u64,
    /// Which searches to use (internal: the benchmark compares old and new).
    pub search: Searches,
}

/// The search improvements autofill uses. All on by default; `Searches::OLD` is autofill as it
/// was before them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Searches {
    /// Before anything else, a short complete search with the loosest word list autofill can
    /// ever use (`relax_to`, every answer). If it proves there is no fill, stop at once.
    pub quick_proof: bool,
    /// In each round of random starts, one runs Ingrid's search with no restarts, so a long
    /// search or a proof that there is no fill can finish.
    pub uncapped: bool,
    /// The letter search (`letters.rs`) takes some of the starts: more on tight grids
    /// (low flexibility), none on roomy ones.
    pub letters: bool,
}

impl Searches {
    pub const OLD: Searches = Searches { quick_proof: false, uncapped: false, letters: false };
    pub const ALL: Searches = Searches { quick_proof: true, uncapped: true, letters: true };
}

impl Default for Searches {
    fn default() -> Self {
        Searches::ALL
    }
}

/// Time for the quick proof (stage 1 of `Searches`).
const PROOF_TIME: Duration = Duration::from_millis(1500);

/// A search started with less time than this left rarely finishes, and setting it up can run past
/// the end time. So autofill starts no search with less time left.
const MIN_ATTEMPT: Duration = Duration::from_millis(500);

/// Which search one random start runs.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// Ingrid's search with its restarts.
    Ingrid,
    /// Ingrid's search with no backtrack cap.
    Uncapped,
    /// The letter search.
    Letters,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Start {
    seed: u64,
    kind: Kind,
}

fn plain(seeds: &[u64]) -> Vec<Start> {
    seeds.iter().map(|&seed| Start { seed, kind: Kind::Ingrid }).collect()
}

/// Letter-search starts for a grid with this flexibility (of `n` starts). Tight grids (where Orca's
/// kind of search did best in the benchmark) get half, middling ones one, roomy ones none.
fn letter_starts(n: usize, flex: Option<f64>) -> usize {
    if n < 2 {
        return 0;
    }
    match flex {
        Some(f) if f < 1.45 => n / 2,
        Some(f) if f < 1.65 => 1,
        Some(_) => 0,
        None => 1,
    }
}

/// The starts of one round: Ingrid's search first (the first keeps today's fill), the last of
/// those uncapped, then the letter searches.
fn mixed(seeds: &[u64], sx: &Searches, flex: Option<f64>) -> Vec<Start> {
    let n = seeds.len();
    let letters = if sx.letters { letter_starts(n, flex) } else { 0 };
    let ingrid = n - letters;
    seeds
        .iter()
        .enumerate()
        .map(|(i, &seed)| {
            let kind = if i >= ingrid {
                Kind::Letters
            } else if sx.uncapped && ingrid >= 2 && i == ingrid - 1 {
                Kind::Uncapped
            } else {
                Kind::Ingrid
            };
            Start { seed, kind }
        })
        .collect()
}

/// One start: `timeout` of search after its setup, and never past `deadline`.
fn run_start(p: &Puzzle, o: &Options, timeout: Duration, deadline: Instant, s: &Start, stop: Option<Arc<std::sync::atomic::AtomicBool>>) -> Result<engine::FillReport> {
    match s.kind {
        Kind::Ingrid => engine::fill_search_until(p, o, timeout, deadline, s.seed, stop, false),
        Kind::Uncapped => engine::fill_search_until(p, o, timeout, deadline, s.seed, stop, true),
        Kind::Letters => crate::letters::fill_until(p, o, timeout, deadline, s.seed, stop),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WeakWord {
    pub key: String,
    pub label: String,
    pub word: String,
    pub quality: i32,
    pub flags: Vec<Flag>,
    /// Weak words that cross each other share an area number.
    pub area: usize,
}

/// A weak word a good new word could replace.
#[derive(Debug, Clone, Serialize)]
pub struct Need {
    pub label: String,
    pub word: String,
    /// The letters already in the grid before the fill (theme answers, the user's letters),
    /// '.' for squares the fill chose.
    pub pattern: String,
    /// Good words in the word lists that match the pattern.
    pub good_fits: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockFix {
    /// New black squares: a square, its symmetric partner, and any squares that keep answers at
    /// 3+ letters.
    pub squares: Vec<(usize, usize)>,
    pub weak: usize,
    pub score: f32,
    pub weak_words: Vec<String>,
    /// The fill with the new black squares.
    pub fill: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct AutofillReport {
    pub status: FillStatus,
    /// True when every new answer is a good word.
    pub clean: bool,
    pub grid: Option<Vec<String>>,
    /// Average quality of the new answers.
    pub score: Option<f32>,
    pub new_answers: usize,
    pub weak: Vec<WeakWord>,
    pub needs: Vec<Need>,
    pub block_fixes: Vec<BlockFix>,
    /// What it tried, in order.
    pub steps: Vec<String>,
    pub seconds: f32,
    /// Seconds to the first complete fill (with `first_only` set, or from `autofill_repair`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_fill_seconds: Option<f32>,
    /// Where the search got stuck, when nothing filled.
    pub hotspots: Option<Heat>,
}

// ---------------------------------------------------------------- scoring

/// On: `autofill_repair` with `first_only` returns its one first fill as it is (`set_bare_first`).
static BARE_FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// For a program that only wants the first fill's grid (a `-first` bench worker, scored again by
/// its caller): `autofill_repair` with `first_only` skips scoring the fill and the report on its
/// weak words (no quality is read, so the puzzle history does not load). The report then has the
/// grid, the status and the times, and no score, weak words or needs. Off by default.
pub fn set_bare_first(on: bool) {
    BARE_FIRST.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn bare_first() -> bool {
    BARE_FIRST.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone)]
struct Scored {
    grid: Vec<String>,
    /// (key, label, word, quality, flags), worst first.
    weak: Vec<(String, String, String, i32, Vec<Flag>)>,
    penalty: i32,
    avg: f32,
    count: usize,
    /// The lowest quality of any new answer, and the sum of their qualities.
    worst: i32,
    total: i64,
    /// Every new answer: (key, word, quality), worst first.
    all: Vec<(String, String, i32)>,
}

impl Scored {
    fn better_than(&self, o: &Scored) -> bool {
        self.penalty < o.penalty || (self.penalty == o.penalty && self.avg > o.avg + 0.01)
    }

    /// The goal, in order: fewest weak words, then the highest worst quality, then the highest
    /// total. Lower is better.
    fn goal(&self) -> (usize, i32, i64) {
        (self.weak.len(), -self.worst, -self.total)
    }
}

fn label(s: &SlotInfo) -> String {
    format!("{}{}", s.number, if s.dir == Dir::Across { "A" } else { "D" })
}

/// Keys of the answers that have an empty square in `p`: the ones a fill writes.
fn open_keys(p: &Puzzle) -> HashSet<String> {
    p.slots().into_iter().filter(|s| !s.rebus && s.pattern.contains('.')).map(|s| s.key).collect()
}

fn score(p: &Puzzle, open: &HashSet<String>, grid: &[String]) -> Scored {
    let mut q = p.clone();
    q.grid = grid.to_vec();
    let mut weak = vec![];
    let mut all = vec![];
    let (mut total, mut count, mut penalty) = (0i64, 0usize, 0i32);
    for s in q.slots() {
        if !open.contains(&s.key) {
            continue;
        }
        let Some(a) = s.answer() else { continue };
        let qual = words::judge(&a, engine::list_score(&a).map(|v| v.min(u16::MAX as u32) as u16));
        total += qual.score.max(0) as i64;
        count += 1;
        all.push((s.key.clone(), a.clone(), qual.score));
        if !qual.good() {
            penalty += (GOOD - qual.score).max(1);
            weak.push((s.key.clone(), label(&s), a, qual.score, qual.flags));
        }
    }
    weak.sort_by_key(|w| w.3);
    all.sort_by_key(|w| w.2);
    let worst = all.first().map_or(GOOD, |w| w.2);
    Scored { grid: grid.to_vec(), weak, penalty, avg: if count > 0 { total as f32 / count as f32 } else { 0.0 }, count, worst, total, all }
}

// ---------------------------------------------------------------- fill attempts

struct Attempt {
    fills: Vec<Vec<String>>,
    heat: Option<Heat>,
    impossible: bool,
}

/// Once one start has filled, the others get this much more time: twice as long as the first fill
/// took, at least 2s. A start still stuck by then rarely fills well, so stop waiting for it.
fn grace(first: Duration) -> Duration {
    (first * 2).max(Duration::from_secs(2))
}

/// Time for more starts once a fill exists. In WebAssembly the starts run one at a time, so a
/// stuck one would hold up the rest: give each no more than `grace` of the first fill's time.
fn more_time(round: Duration, first: Option<f32>) -> Duration {
    match first {
        Some(f) if crate::par::max_threads() == 1 => round.min(grace(Duration::from_secs_f32(f))),
        _ => round,
    }
}

/// Fill `p` from several random starts at once (one after another in WebAssembly), each with
/// `timeout` of search, and never past `deadline`. Starts still stuck a short while after the first
/// fill stop early (`grace`). With less than `MIN_ATTEMPT` left before `deadline`, it starts nothing.
fn attempt(p: &Puzzle, o: &Options, timeout: Duration, deadline: Instant, variants: &[Start]) -> Result<Attempt> {
    let t0 = Instant::now();
    let left = || deadline.saturating_duration_since(Instant::now());
    // Too little time to set a search up and run it: start nothing.
    let min = MIN_ATTEMPT + engine::last_setup();
    if left() < min {
        return Ok(Attempt { fills: vec![], heat: None, impossible: false });
    }
    let results: Vec<Result<engine::FillReport>> = if crate::par::max_threads() == 1 || variants.len() == 1 {
        // One start at a time: give each a short try first, so one stuck start does not hold up
        // the others; only when none fills, give the stuck ones the full time.
        let short = timeout.min(Duration::from_secs(3));
        let mut out: Vec<Result<engine::FillReport>> = vec![];
        let mut first: Option<Duration> = None;
        for &v in variants {
            // Too little time left for another start: the rest count as out of time.
            if left() < min && !out.is_empty() {
                break;
            }
            let t = match first {
                Some(f) => grace(f).min(short),
                None => short,
            };
            let r = run_start(p, o, t, deadline, &v, None);
            if first.is_none() && r.as_ref().is_ok_and(|r| matches!(r.status, FillStatus::Filled)) {
                first = Some(t0.elapsed());
            }
            // A proof that there is no fill holds for every start.
            let proved = r.as_ref().is_ok_and(|r| matches!(r.status, FillStatus::Impossible));
            out.push(r);
            if proved {
                return finish(out);
            }
        }
        if first.is_none() && short < timeout {
            for (i, &v) in variants.iter().enumerate() {
                if !out.get(i).is_some_and(|r| r.as_ref().is_ok_and(|r| matches!(r.status, FillStatus::Timeout))) {
                    continue;
                }
                let t = match first {
                    Some(f) => grace(f),
                    None => timeout,
                }
                .min(timeout.saturating_sub(t0.elapsed()));
                if t < MIN_ATTEMPT || left() < min {
                    break;
                }
                let r = run_start(p, o, t, deadline, &v, None);
                if first.is_none() && r.as_ref().is_ok_and(|r| matches!(r.status, FillStatus::Filled)) {
                    first = Some(t0.elapsed());
                }
                out[i] = r;
            }
        }
        out
    } else {
        attempt_threads(p, o, timeout, deadline, variants, t0)
    };
    finish(results)
}

/// The fills of a set of starts. Any start that proves there is no fill settles it: every search
/// here is complete when it finishes (Ingrid's when one restart empties its stack).
fn finish(results: Vec<Result<engine::FillReport>>) -> Result<Attempt> {
    let mut a = Attempt { fills: vec![], heat: None, impossible: false };
    for r in results {
        let r = r?;
        match r.status {
            FillStatus::Filled => a.fills.extend(r.grid),
            FillStatus::Timeout => {}
            FillStatus::Impossible => a.impossible = true,
        }
        if a.heat.is_none() {
            a.heat = r.hotspots;
        }
    }
    if !a.fills.is_empty() {
        a.impossible = false;
    }
    Ok(a)
}

/// The starts on threads, with a watcher that stops the stuck ones `grace` after the first fill.
#[cfg(not(target_arch = "wasm32"))]
fn attempt_threads(p: &Puzzle, o: &Options, timeout: Duration, deadline: Instant, variants: &[Start], t0: Instant) -> Vec<Result<engine::FillReport>> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let stop = Arc::new(AtomicBool::new(false));
    let first: Mutex<Option<Duration>> = Mutex::new(None);
    let running = AtomicUsize::new(variants.len());
    std::thread::scope(|s| {
        s.spawn(|| {
            while running.load(Ordering::Relaxed) > 0 {
                if let Some(f) = *first.lock().unwrap()
                    && t0.elapsed() >= f + grace(f)
                {
                    stop.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        parallel(variants, |v| {
            let r = run_start(p, o, timeout, deadline, v, Some(stop.clone()));
            if r.as_ref().is_ok_and(|r| matches!(r.status, FillStatus::Filled)) {
                first.lock().unwrap().get_or_insert(t0.elapsed());
            }
            // A proof that there is no fill: the other starts can stop now.
            if r.as_ref().is_ok_and(|r| matches!(r.status, FillStatus::Impossible)) {
                stop.store(true, Ordering::Relaxed);
            }
            running.fetch_sub(1, Ordering::Relaxed);
            r
        })
    })
}

#[cfg(target_arch = "wasm32")]
fn attempt_threads(p: &Puzzle, o: &Options, timeout: Duration, deadline: Instant, variants: &[Start], _: Instant) -> Vec<Result<engine::FillReport>> {
    parallel(variants, |v| run_start(p, o, timeout, deadline, v, None))
}

fn best_of(p: &Puzzle, open: &HashSet<String>, fills: &[Vec<String>]) -> Option<Scored> {
    let mut best: Option<Scored> = None;
    for f in fills {
        let s = score(p, open, f);
        if best.as_ref().is_none_or(|b| s.better_than(b)) {
            best = Some(s);
        }
    }
    best
}

/// Slot key -> keys of the open answers that cross it.
fn crossings(p: &Puzzle, open: &HashSet<String>) -> HashMap<String, Vec<String>> {
    let slots = p.slots();
    let mut by_cell: HashMap<(usize, usize), Vec<String>> = HashMap::new();
    for s in &slots {
        for c in s.cells() {
            by_cell.entry(c).or_default().push(s.key.clone());
        }
    }
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for s in &slots {
        let mut v: Vec<String> = s.cells().iter().flat_map(|c| by_cell[c].iter()).filter(|k| **k != s.key && open.contains(*k)).cloned().collect();
        v.sort();
        v.dedup();
        out.insert(s.key.clone(), v);
    }
    out
}

/// `grid` with the squares of these answers emptied, where `p` had them empty.
fn clear_answers(p: &Puzzle, grid: &[String], keys: &BTreeSet<String>) -> Puzzle {
    let mut q = p.clone();
    q.grid = grid.to_vec();
    let mut rows: Vec<Vec<char>> = q.grid.iter().map(|r| r.chars().collect()).collect();
    for s in p.slots() {
        if keys.contains(&s.key) {
            for (x, y) in s.cells() {
                if p.cell(x, y) == '.' {
                    rows[y][x] = '.';
                }
            }
        }
    }
    q.grid = rows.into_iter().map(|r| r.into_iter().collect()).collect();
    q
}

// ---------------------------------------------------------------- autofill

/// The method `run` uses. True: "fill fast, then repair" (`autofill_repair`). False: the older
/// rounds (`autofill`). Set it back to false to return to the old method everywhere.
pub const REPAIR: bool = true;

/// Autofill with the default method (see `REPAIR`). The CLI, the server, the browser build and
/// the MCP server call this.
pub fn run(p: &Puzzle, o: &Options, ao: &AutofillOptions) -> Result<AutofillReport> {
    if REPAIR { autofill_repair(p, o, ao) } else { autofill(p, o, ao) }
}

/// The older method: clean-fill rounds, then a fallback with weak words in the hotspots, then
/// polish. Kept for the switch above and the benchmark.
pub fn autofill(p: &Puzzle, o: &Options, ao: &AutofillOptions) -> Result<AutofillReport> {
    // One end time for every step, set before any word list loads.
    let start = Instant::now();
    let deadline = start + ao.seconds;
    let left = || deadline.saturating_duration_since(Instant::now());
    // Parse a word list for each start that runs at once, all at the same time, so no start
    // waits for a list or parses its own in a later round.
    engine::reserve(p, o, ao.starts.max(2).min(crate::par::max_threads()));
    let open = open_keys(p);
    let mut steps: Vec<String> = vec![];
    let strict = Options { min_score: ao.relax_to.min(o.min_score), quality_floor: Some(GOOD), relaxed: None, ..o.clone() };
    let round = |frac: f32| left().mul_f32(frac).clamp(Duration::from_secs(2), Duration::from_secs(20)).min(left());
    let n = ao.starts.max(1) as u64;
    let sx = ao.search;

    // 0. Quick proof: a short complete search with the loosest list autofill can ever use. A proof
    //    that it has no fill holds for every later step, so stop. A fill it finds is kept in case
    //    nothing better turns up.
    let mut flex: Option<f64> = None;
    let mut fallback: Option<Vec<String>> = None;
    if sx.quick_proof {
        let loose = Options { min_score: ao.relax_to.min(o.min_score), quality_floor: None, relaxed: None, ..o.clone() };
        if sx.letters {
            flex = engine::flexibility(p, &loose).ok().flatten().map(|f| f.value);
        }
        let kind = if sx.uncapped { Kind::Uncapped } else { Kind::Ingrid };
        let mut proof = vec![Start { seed: ao.seed_base, kind }];
        if sx.letters {
            proof.push(Start { seed: ao.seed_base, kind: Kind::Letters });
        }
        let a = attempt(p, &loose, PROOF_TIME.min(ao.seconds / 8), deadline, &proof)?;
        if a.impossible {
            return Ok(AutofillReport {
                status: FillStatus::Impossible,
                clean: false,
                grid: None,
                score: None,
                new_answers: 0,
                weak: vec![],
                needs: vec![],
                block_fixes: vec![],
                steps: vec![format!("No fill exists, even with weaker words (score {}+) in every answer.", loose.min_score)],
                seconds: start.elapsed().as_secs_f32(),
                first_fill_seconds: None,
                hotspots: a.heat,
            });
        }
        fallback = best_of(p, &open, &a.fills).map(|b| b.grid);
    }
    let seeds = |from: u64| -> Vec<Start> { mixed(&(0..n).map(|i| ao.seed_base + from + i).collect::<Vec<_>>(), &sx, flex) };
    let variants = seeds(0);

    let quick = ao.first_only;
    // 1. Clean fill. With `first_only`, one start at a time, and stop at the first fill.
    let a = if quick {
        let mut a = Attempt { fills: vec![], heat: None, impossible: true };
        for &v in &variants {
            let b = attempt(p, &strict, round(0.2), deadline, &[v])?;
            a.impossible &= b.impossible;
            a.heat = a.heat.or(b.heat);
            if !b.fills.is_empty() || b.impossible {
                a.fills = b.fills;
                break;
            }
        }
        a.impossible &= a.fills.is_empty();
        a
    } else {
        attempt(p, &strict, round(0.2), deadline, &variants)?
    };
    let hotspots = a.heat;
    let mut best = best_of(p, &open, &a.fills);
    // The fill came from the quick proof's loose list: polish gets the time left.
    let mut from_fallback = false;
    let mut first_fill_seconds = best.as_ref().map(|_| start.elapsed().as_secs_f32());
    // True when the last fill tried was proven impossible (not just out of time).
    let mut impossible = a.impossible;
    if best.is_some() {
        steps.push("Clean fill: found one with only good words.".into());
        if !quick && left() > ao.seconds / 2 {
            let more = attempt(p, &strict, more_time(round(0.25), first_fill_seconds), deadline, &seeds(n))?;
            if let Some(m) = best_of(p, &open, &more.fills)
                && m.better_than(best.as_ref().unwrap())
            {
                best = Some(m);
            }
        }
    } else {
        steps.push(format!("Clean fill: {}.", if a.impossible { "none exists with only good words" } else { "none found in time" }));
        // 2. Concentrate the weak words where the search got stuck.
        let cross = crossings(p, &open);
        let mut relaxed: HashSet<String> = HashSet::new();
        if let Some(h) = &hotspots {
            let max = h.slots.first().map(|s| s.heat).unwrap_or(0.0);
            relaxed = h.slots.iter().filter(|s| open.contains(&s.key) && s.heat >= max * 0.35).take(6).map(|s| s.key.clone()).collect();
        }
        if relaxed.is_empty() {
            relaxed = open.clone();
        }
        let labels: HashMap<String, String> = p.slots().iter().map(|s| (s.key.clone(), label(s))).collect();
        let mut grows = 0;
        // With a fill from the quick proof in hand, keep some time to polish it.
        let keep = if fallback.is_some() && !quick { ao.seconds.mul_f32(0.4) } else { Duration::ZERO };
        // With `first_only`, the quick proof's fill is the first fill: show it at once.
        while left() > keep + Duration::from_secs(1) && !(quick && fallback.is_some()) {
            let o2 = Options { relaxed: Some(Arc::new(relaxed.clone())), ..strict.clone() };
            let a = attempt(p, &o2, round(0.2), deadline, &variants)?;
            impossible = a.impossible;
            let names = if relaxed.len() == open.len() {
                "every answer".to_string()
            } else {
                let mut l: Vec<&str> = relaxed.iter().filter_map(|k| labels.get(k).map(|s| s.as_str())).collect();
                l.sort();
                format!("{} answers ({})", relaxed.len(), l.iter().take(8).cloned().collect::<Vec<_>>().join(", ") + if l.len() > 8 { ", …" } else { "" })
            };
            if let Some(mut b) = best_of(p, &open, &a.fills) {
                first_fill_seconds = Some(start.elapsed().as_secs_f32());
                // More random starts with the same area, while there is time: fills differ a lot.
                let mut extra = 0;
                while !quick && left() > ao.seconds / 2 && extra < 3 {
                    let more = attempt(p, &o2, more_time(round(0.1), first_fill_seconds), deadline, &seeds(10 + extra * n))?;
                    if let Some(m) = best_of(p, &open, &more.fills)
                        && m.better_than(&b)
                    {
                        b = m;
                    }
                    extra += 1;
                }
                steps.push(format!("Weaker words allowed in {names}: filled ({} weak).", b.weak.len()));
                best = Some(b);
                break;
            }
            steps.push(format!("Weaker words allowed in {names}: {}.", if a.impossible { "no fill" } else { "no fill in time" }));
            if relaxed.len() == open.len() {
                break;
            }
            // Grow toward where this search got stuck. If it points nowhere new, add the
            // crossings. After many rounds, give up on keeping the weak words together.
            grows += 1;
            let mut grown = relaxed.clone();
            if let Some(h) = &a.heat {
                let max = h.slots.iter().filter(|s| open.contains(&s.key) && !relaxed.contains(&s.key)).map(|s| s.heat).fold(0.0, f32::max);
                grown.extend(h.slots.iter().filter(|s| open.contains(&s.key) && !relaxed.contains(&s.key) && s.heat >= max * 0.5).take(4).map(|s| s.key.clone()));
            }
            if grown.len() == relaxed.len() {
                grown.extend(relaxed.iter().flat_map(|k| cross.get(k).into_iter().flatten().cloned()));
            }
            relaxed = if grown.len() == relaxed.len() || grows >= 12 { open.clone() } else { grown };
        }
        if best.is_none()
            && let Some(f) = fallback.take()
        {
            steps.push("Weaker words allowed in every answer: filled (the first check's fill).".into());
            from_fallback = true;
            first_fill_seconds = Some(start.elapsed().as_secs_f32());
            impossible = false;
            best = Some(score(p, &open, &f));
        }
    }

    // 3. Polish weak words, worst first.
    if let Some(mut b) = best.clone().filter(|_| !quick) {
        let cross = crossings(p, &open);
        // First, all at once: clear every weak answer and its crossings and refill them with good
        // words, the rest of the fill kept.
        if from_fallback && b.weak.len() > 1 && left() > Duration::from_secs(2) {
            let weak: BTreeSet<String> = b.weak.iter().map(|w| w.0.clone()).collect();
            let region: BTreeSet<String> = weak.iter().flat_map(|k| cross.get(k).into_iter().flatten().cloned()).chain(weak.iter().cloned()).collect();
            let q = clear_answers(p, &b.grid, &region);
            let a = attempt(&q, &strict, left().mul_f32(0.4), deadline, &plain(&[0, 1]))?;
            let before = b.weak.len();
            if let Some(c) = best_of(p, &open, &a.fills)
                && c.better_than(&b)
            {
                b = c;
                steps.push(format!("Polish: refilled the {before} weak words and their crossings: {} weak left.", b.weak.len()));
            }
        }
        let mut tried: HashSet<String> = HashSet::new();
        let mut fixed = 0;
        let mut fixed_at_pass = 0;
        while left() > Duration::from_secs(1) {
            let Some(w) = b.weak.iter().find(|w| !tried.contains(&w.2)).cloned() else {
                // Another pass if the last one changed the grid: words that were stuck may move now.
                if fixed > fixed_at_pass {
                    fixed_at_pass = fixed;
                    tried.clear();
                    continue;
                }
                break;
            };
            tried.insert(w.2.clone());
            let near: BTreeSet<String> = std::iter::once(w.0.clone()).chain(cross.get(&w.0).into_iter().flatten().cloned()).collect();
            let wide: BTreeSet<String> = near.iter().flat_map(|k| cross.get(k).into_iter().flatten().cloned()).chain(near.iter().cloned()).collect();
            let avoid = Some(Arc::new(HashSet::from([words::norm(&w.2)])));
            let t = Duration::from_secs(3).min(left());
            let mut improved = false;
            for (region, loose) in [(&near, false), (&near, true), (&wide, false), (&wide, true)] {
                if left() < MIN_ATTEMPT {
                    break;
                }
                let q = clear_answers(p, &b.grid, region);
                let o2 = Options {
                    avoid: avoid.clone(),
                    relaxed: loose.then(|| Arc::new(region.iter().cloned().collect::<HashSet<_>>())),
                    ..strict.clone()
                };
                let a = attempt(&q, &o2, t, deadline, &plain(&[0, 1]))?;
                if let Some(c) = best_of(p, &open, &a.fills)
                    && c.better_than(&b)
                {
                    b = c;
                    improved = true;
                    break;
                }
            }
            // Then a box of squares around the word: frees nearby answers in both directions
            // without clearing all of a long crossing answer.
            if !improved {
                let cells: Vec<(usize, usize)> = p.slots().into_iter().find(|s| s.key == w.0).map(|s| s.cells()).unwrap_or_default();
                for pad in [1, 2, 3] {
                    if left() < MIN_ATTEMPT {
                        break;
                    }
                    let q = clear_near(p, p, &b.grid, cells.iter(), pad);
                    let o2 = Options { avoid: avoid.clone(), ..strict.clone() };
                    let a = attempt(&q, &o2, t, deadline, &plain(&[0, 1]))?;
                    if let Some(c) = best_of(p, &open, &a.fills)
                        && c.better_than(&b)
                    {
                        b = c;
                        improved = true;
                        break;
                    }
                }
            }
            if improved {
                fixed += 1;
            }
        }
        if !tried.is_empty() {
            steps.push(format!("Polish: tried {} weak word(s), improved the grid {fixed} time(s).", tried.len()));
        }
        best = Some(b);
    }

    // 4. Areas and debut patterns for the weak words left.
    // Reported only with `first_only`, so the command line's JSON stays as it was.
    let first_fill_seconds = first_fill_seconds.filter(|_| ao.first_only);
    Ok(report(p, &open, best, steps, start, first_fill_seconds, hotspots, impossible, None))
}

/// The good words of some lengths (`good_words`), read on another thread meanwhile (not in
/// WebAssembly), so the report after a fill need not wait for a pass over the word list.
struct GoodSoon(Option<std::thread::JoinHandle<HashMap<usize, Vec<String>>>>);

impl GoodSoon {
    /// Start reading the good words of the lengths of `p`'s open answers (`open`). Not in
    /// one-thread mode: then the report reads them.
    fn start(p: &Puzzle, open: &HashSet<String>) -> GoodSoon {
        #[cfg(not(target_arch = "wasm32"))]
        if !crate::par::one_thread() && !ingrid_core::util::startup_off("good_soon") {
            let lens: HashSet<usize> = p.slots().into_iter().filter(|s| open.contains(&s.key)).map(|s| s.len).collect();
            return GoodSoon(Some(std::thread::spawn(move || good_words(&lens))));
        }
        let _ = (p, open);
        GoodSoon(None)
    }

    /// The good words of each of `lens` (a subset of the open answers' lengths), by length.
    fn get(self, lens: &HashSet<usize>) -> HashMap<usize, Vec<String>> {
        match self.0.map(std::thread::JoinHandle::join) {
            Some(Ok(good)) => good,
            _ => good_words(lens),
        }
    }
}

/// The report for the best fill (or none): weak words by area, and the letter patterns where a
/// good new word would replace a weak one.
#[allow(clippy::too_many_arguments)]
fn report(p: &Puzzle, open: &HashSet<String>, best: Option<Scored>, steps: Vec<String>, start: Instant, first_fill_seconds: Option<f32>, hotspots: Option<Heat>, impossible: bool, good: Option<GoodSoon>) -> AutofillReport {
    let seconds = start.elapsed().as_secs_f32();
    let Some(b) = best else {
        let status = if impossible { FillStatus::Impossible } else { FillStatus::Timeout };
        return AutofillReport {
            status,
            clean: false,
            grid: None,
            score: None,
            new_answers: 0,
            weak: vec![],
            needs: vec![],
            block_fixes: vec![],
            steps,
            seconds,
            first_fill_seconds,
            hotspots,
        };
    };
    let cross = crossings(p, open);
    let area = areas(&b.weak, &cross);
    let mut filled = p.clone();
    filled.grid = b.grid.clone();
    let slots: HashMap<String, SlotInfo> = filled.slots().into_iter().map(|s| (s.key.clone(), s)).collect();
    let pats: Vec<(&(String, String, String, i32, Vec<words::Flag>), String)> = b
        .weak
        .iter()
        .filter_map(|w| {
            let s = slots.get(&w.0)?;
            let pattern: String = s
                .cells()
                .iter()
                .map(|&(x, y)| {
                    if p.cell(x, y) != '.' { filled.cell(x, y) } else { '.' }
                })
                .collect();
            Some((w, pattern))
        })
        .collect();
    // With no good words read ahead (one-thread mode), count the good words that fit each
    // pattern in one pass over a plain list, judging only the words that fit (`good_counts`).
    let direct = good.as_ref().is_none_or(|g| g.0.is_none())
        && words::choices().liked.is_empty()
        && engine::plain_list()
        && pats.iter().all(|(w, pat)| pat.is_ascii() && w.2.is_ascii())
        && !ingrid_core::util::startup_off("good_direct");
    let fits: Vec<usize> = if direct {
        good_counts(&pats.iter().map(|(w, pat)| (pat.as_str(), w.2.as_str())).collect::<Vec<_>>())
    } else {
        // The good words of each length a weak answer has, read from the list once.
        let lens: HashSet<usize> = b.weak.iter().filter_map(|w| slots.get(&w.0)).map(|s| s.len).collect();
        let good = match good {
            Some(g) => g.get(&lens),
            None => good_words(&lens),
        };
        pats.iter().map(|(w, pat)| good_fits(&good, pat, &w.2)).collect()
    };
    let needs = pats
        .into_iter()
        .zip(fits)
        .map(|((w, pattern), good_fits)| Need { label: w.1.clone(), word: w.2.clone(), good_fits, pattern })
        .collect();
    let weak = b.weak.iter().map(|w| WeakWord { key: w.0.clone(), label: w.1.clone(), word: w.2.clone(), quality: w.3, flags: w.4.clone(), area: area[&w.0] }).collect();
    AutofillReport {
        status: FillStatus::Filled,
        clean: b.weak.is_empty(),
        score: Some(b.avg),
        new_answers: b.count,
        grid: Some(b.grid),
        weak,
        needs,
        block_fixes: vec![],
        steps,
        seconds,
        first_fill_seconds,
        hotspots: None,
    }
}

/// Score a host engine's first fill using the same output and word-quality
/// rules as Swords. The host validates the grid before calling this function.
pub fn first_fill_report(p: &Puzzle, name: &str, grid: Option<Vec<String>>, exhausted: bool, start: Instant) -> AutofillReport {
    let first = grid.as_ref().map(|_| start.elapsed().as_secs_f32());
    let open = open_keys(p);
    let best = grid.map(|rows| score(p, &open, &rows));
    let steps = vec![format!("{name} · first fill")];
    report(p, &open, best, steps, start, first, None, exhausted, None)
}

// ---------------------------------------------------------------- fill fast, then repair

/// One goal of the first fill: a quality floor for every new answer, or (None) the whole list with
/// better words tried first.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Goal {
    Floor(i32),
    Whole,
    /// The whole list in Ingrid's own order: the same search as `xwh fill` with no floor, so the
    /// first fill is never slower than Ingrid alone.
    Plain,
    /// The whole list with the letter-by-letter search (`letters.rs`): it fills tight grids that
    /// Ingrid's word-by-word search does not.
    Letters,
    /// The letter search branching on the most certain square of the grid (first-moment
    /// marginals, `ValueOrder::marginal`). Runs only on tight grids, in place of another goal
    /// (`MARGINAL_ARM`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    /// The number picks the search's variant (`ValueOrder::mix`).
    Marginal(u8),
}

impl Goal {
    fn name(self) -> String {
        match self {
            Goal::Floor(f) => format!("words {f}+"),
            Goal::Whole => "the whole list".into(),
            Goal::Plain => "the whole list in Ingrid's order".into(),
            Goal::Letters => "the whole list, letter by letter".into(),
            Goal::Marginal(_) => "the whole list, most certain square first".into(),
        }
    }

    fn options(self, base: &Options, open: &HashSet<String>) -> Options {
        match self {
            Goal::Floor(f) => Options { quality_floor: Some(f), relaxed: None, value_order: if FLOOR_VALUE_ORDER { base.value_order } else { engine::ValueOrder::OFF }, ..base.clone() },
            // Every answer may use any word, but good words come first.
            Goal::Whole => Options { quality_floor: Some(GOOD), relaxed: Some(Arc::new(open.clone())), ..base.clone() },
            // Ingrid's own order (no quality weight), so it is exactly `xwh fill`'s search.
            Goal::Plain => Options { quality_floor: None, relaxed: None, value_order: engine::ValueOrder::OFF, ..base.clone() },
            // Plain letter order: the quality weight made it miss tight grids it fills without.
            Goal::Letters => Options { quality_floor: None, relaxed: None, value_order: engine::ValueOrder::OFF, ..base.clone() },
            Goal::Marginal(mix) => Options { quality_floor: None, relaxed: None, value_order: engine::ValueOrder { marginal: true, mix, ..engine::ValueOrder::OFF }, ..base.clone() },
        }
    }

    /// The random start for this goal. The plain search uses the run's own seed, the same start
    /// as `xwh fill`.
    fn seed(self, base: u64, i: usize) -> u64 {
        if self == Goal::Plain { base } else { base + 1 + i as u64 }
    }

    /// Run this goal's search on `p` for `t`, stopping at `deadline` or when `stop` is set.
    fn search(self, p: &Puzzle, o: &Options, t: Duration, deadline: Instant, seed: u64, stop: Option<Arc<std::sync::atomic::AtomicBool>>) -> Result<engine::FillReport> {
        match self {
            Goal::Letters | Goal::Marginal(_) => crate::letters::fill_until(p, o, t, deadline, seed, stop),
            _ => engine::fill_search_until(p, o, t, deadline, seed, stop, false),
        }
    }
}

/// Whether the floor goals (words 50+ and 45+) also put better words first within their floor
/// (`Options::value_order`). The whole-list goal and repair always do.
const FLOOR_VALUE_ORDER: bool = false;

/// The first-fill goals, strictest first. Three of the four search the whole list in different
/// ways, so a grid that fills at all fills fast; the floor looks for a clean fill from the start.
/// Repair then raises the quality.
const GOALS: [Goal; 4] = [Goal::Floor(GOOD), Goal::Whole, Goal::Plain, Goal::Letters];

/// A goal that may use any word in the list.
fn whole_list(g: Goal) -> bool {
    matches!(g, Goal::Whole | Goal::Plain | Goal::Letters | Goal::Marginal(_))
}

/// A goal that puts good words first (the floors and `Goal::Whole`). The other goals do not look at
/// word quality, so a fill from one of them says nothing about what the quality goals would find.
#[cfg(not(target_arch = "wasm32"))]
fn quality_goal(g: Goal) -> bool {
    matches!(g, Goal::Floor(_) | Goal::Whole)
}

/// On a tight grid (flexibility under `TIGHT_FLEX` with the words scored 50 or more, `flex.rs`),
/// the first fill runs the
/// most-certain-square letter search (`Goal::Marginal`) in place of `GOALS[MARGINAL_REPLACES]`. The
/// replaced goal's search works out the flexibility first, so no other search waits for it.
///
/// It replaces the good-words-only goal: on a tight grid the good words alone are too few for a
/// fill (that is what tight means), while the good-words-first goal (`Goal::Whole`) often gives
/// the best first fill, so it keeps running.
pub const MARGINAL_ARM: bool = true;
#[cfg(not(target_arch = "wasm32"))]
const TIGHT_FLEX: f64 = 1.1;
#[cfg(not(target_arch = "wasm32"))]
const MARGINAL_REPLACES: usize = 0;

#[cfg(not(target_arch = "wasm32"))]
/// The goal search `i` of the first fill runs: `GOALS[i]`, or the marginal search on a tight grid.
fn goal_for(i: usize, p: &Puzzle, base: &Options) -> Goal {
    let replaces = std::env::var("PUZ_MARGINAL_REPLACES").ok().and_then(|v| v.parse().ok()).unwrap_or(MARGINAL_REPLACES);
    let on = MARGINAL_ARM && std::env::var_os("PUZ_NO_MARGINAL").is_none();
    // Flexibility on the good part of the list (score 50 or more), so "tight" means the same with
    // any score cutoff (the benchmark's flexibility, crossword-bench run 2).
    let good = Options { min_score: base.min_score.max(50), ..base.clone() };
    if on && open_grid(p) {
        if let Some(g) = open_arm(i) {
            return g;
        }
    }
    if on && i == replaces && (open_grid(p) ||engine::flexibility(p, &good).ok().flatten().is_some_and(|f| f.value < TIGHT_FLEX)) {
        return Goal::Marginal(if open_grid(p) { 0 } else { crate::letters::Flavor::TIGHT });
    }
    GOALS[i]
}

/// An open grid: every open answer has `OPEN_MIN_LEN` or more letters (an open cavern such as a
/// 7x7 with no black square). There the most-certain-square search (`Goal::Marginal`) fills far
/// faster than the plain letter order (open 7x7 with 2 black squares, one thread, 3 seeds: 0.67 s
/// against 4.6 s), while on other small grids it is 10-30 ms slower. Switch:
/// `PUZ_STARTUP_OFF=open_marginal`.
#[cfg(not(target_arch = "wasm32"))]
fn open_grid(p: &Puzzle) -> bool {
    if ingrid_core::util::startup_off("open_marginal") {
        return false;
    }
    let lens: Vec<usize> = p.slots().iter().filter(|s| s.pattern.contains('.')).map(|s| s.len).collect();
    !lens.is_empty() && lens.iter().all(|&l| l >= OPEN_MIN_LEN)
}
#[cfg(not(target_arch = "wasm32"))]
const OPEN_MIN_LEN: usize = 6;

/// The first-fill searches on an open grid: three variants of the marginal search
/// (`letters::Flavor`) and the good-words-first search, which often gives the cleanest first fill.
/// The time to fill an open grid varies a lot with the search tree, so three different trees fill
/// much sooner than one; Ingrid's order and the plain letter order rarely fill open grids first.
#[cfg(not(target_arch = "wasm32"))]
const OPEN_ARMS: &str = "m,-,m,m";

/// The goal of search `i` on an open grid (`open_grid`), or None for the usual goal
/// (`OPEN_ARMS`). Testing: `PUZ_OPEN_ARMS`, a comma list of four (m = marginal, variant `i`;
/// l = letters; - = the usual goal).
#[cfg(not(target_arch = "wasm32"))]
fn open_arm(i: usize) -> Option<Goal> {
    let spec = std::env::var("PUZ_OPEN_ARMS").unwrap_or_else(|_| OPEN_ARMS.into());
    match spec.split(',').nth(i).unwrap_or("-") {
        "m" => Some(Goal::Marginal(i as u8)),
        "l" => Some(Goal::Letters),
        _ => None,
    }
}

/// What the first-fill searches found: the fill of each goal that filled (in `GOALS` order), the
/// time of the first fill, the hotspots, and whether the whole list has no fill.
struct FirstFills {
    fills: Vec<(Goal, Vec<String>, f32)>,
    heat: Option<Heat>,
    impossible: bool,
    /// When each goal's search came back, in seconds (for the report).
    back: Vec<(Goal, f32)>,
}

/// Time the stricter goals get after the first fill: half the first fill's time, at least 1.5 s.
/// Then repair takes over, which improves a fill faster than a whole new search.
#[cfg(not(target_arch = "wasm32"))]
fn portfolio_grace(first: Duration) -> Duration {
    (first / 2).max(Duration::from_millis(1500))
}

/// When a goal that ignores word quality fills first and repair follows, the other such goals get
/// this much more time (10% of the budget, at most 0.5 s): a fill with fewer weak words saves
/// repair more time than this. The quality goals keep `portfolio_grace` (or `QUALITY_WAIT`). With
/// `first_only` every goal stops at the first fill. Switch: `BLIND_GRACE`.
#[cfg(not(target_arch = "wasm32"))]
fn blind_grace(budget: Duration) -> Duration {
    (budget / 10).min(Duration::from_millis(500))
}
#[cfg(not(target_arch = "wasm32"))]
pub const BLIND_GRACE: bool = true;

/// After a first fill from a goal that ignores quality, with repair to follow, the quality goals
/// run at least this share of the budget (at most `QUALITY_WAIT_MAX`) past the first fill, when that
/// is more than `portfolio_grace`. Testing: `PUZ_QUALITY_WAIT` sets the share (0 turns it off).
///
/// The good-words-first goal often finds a fill with fewer weak words a little after a letter
/// search, and on some grids repair cannot make up the difference (sweep-long-15x15-l4-p7: 24 weak
/// against 34 to 36). Once a quality goal fills, `portfolio_grace` applies again.
#[cfg(not(target_arch = "wasm32"))]
const QUALITY_WAIT: f64 = 0.2;
#[cfg(not(target_arch = "wasm32"))]
const QUALITY_WAIT_MAX: Duration = Duration::from_secs(10);

/// Step 1: one search per goal, all at once. When a quality goal (`quality_goal`) fills, looser
/// goals stop; stricter ones get `portfolio_grace` more time, then stop. When a goal that ignores
/// quality fills, the quality goals still get `portfolio_grace` (or `QUALITY_WAIT`), and the other
/// goals `blind_grace`. With `first_only` the first fill stops every goal at once: the caller waits
/// for it. A proof of no fill stops every stricter goal too.
#[cfg(not(target_arch = "wasm32"))]
fn first_fills(p: &Puzzle, base: &Options, open: &HashSet<String>, seed: u64, start: Instant, deadline: Instant, first_only: bool) -> Result<FirstFills> {
    if crate::par::one_thread() {
        return first_fills_one(p, base, open, seed, start, deadline);
    }
    if !first_only || ingrid_core::util::startup_off("early_first") {
        return first_fills_all(p, base, open, seed, start, deadline, None);
    }
    // With `first_only`, answer as soon as the first fill exists. The other searches stop in the
    // background: a search notices the stop only after its setup (building its config), which can
    // take 0.5 s on a big grid, and waiting for that would add it to the wait for the first fill.
    let (tx, rx) = std::sync::mpsc::channel::<Result<FirstFills>>();
    let (p, base, open) = (p.clone(), base.clone(), open.clone());
    let early = tx.clone();
    std::thread::spawn(move || {
        let r = first_fills_all(&p, &base, &open, seed, start, deadline, Some(early));
        let _ = tx.send(r);
    });
    rx.recv()?
}

/// The first-fill search in one-thread mode (`par::one_thread`): `ONE_THREAD_GOAL`. Testing: `PUZ_ONE_ARM` names the goal
/// (floor, whole, plain, letters, marginal), with "+marginal" for the marginal search on a tight
/// grid; "a,b" runs a for half the time, then b if a found no fill.
#[cfg(not(target_arch = "wasm32"))]
fn first_fills_one(p: &Puzzle, base: &Options, open: &HashSet<String>, seed: u64, start: Instant, deadline: Instant) -> Result<FirstFills> {
    // On an open grid the one search is the most-certain-square search (`open_grid`).
    let default = if MARGINAL_ARM && open_grid(p) { "marginal" } else { ONE_THREAD_GOAL };
    let spec = std::env::var("PUZ_ONE_ARM").unwrap_or_else(|_| default.into());
    let parts: Vec<&str> = spec.split(',').collect();
    let mut results = vec![];
    let mut goals = [Goal::Whole; 4];
    for (k, part) in parts.iter().enumerate() {
        let (name, tight) = match part.strip_suffix("+marginal") {
            Some(n) => (n, true),
            None => (*part, false),
        };
        let mut g = match name {
            "floor" => Goal::Floor(GOOD),
            "plain" => Goal::Plain,
            "letters" => Goal::Letters,
            "marginal" => Goal::Marginal(0),
            _ => Goal::Whole,
        };
        if tight && !matches!(g, Goal::Marginal(_)) {
            let good = Options { min_score: base.min_score.max(50), ..base.clone() };
            if engine::flexibility(p, &good).ok().flatten().is_some_and(|f| f.value < TIGHT_FLEX) {
                g = Goal::Marginal(crate::letters::Flavor::TIGHT);
            }
        }
        goals[k.min(3)] = g;
        let left = deadline.saturating_duration_since(Instant::now());
        let t = if k + 1 < parts.len() { left / 2 } else { left };
        let i = GOALS.iter().position(|&x| x == g).unwrap_or(0);
        let r = g.search(p, &g.options(base, open), t, deadline, g.seed(seed, i), None);
        let done = r.as_ref().map_or(true, |r| matches!(r.status, FillStatus::Filled) || (whole_list(g) && matches!(r.status, FillStatus::Impossible)));
        results.push(Some(r.map(|r| (r, start.elapsed()))));
        if done || k >= 3 {
            break;
        }
    }
    collect_first(results, &goals)
}

/// The goal of the one first-fill search in one-thread mode (`first_fills_one`): the letter
/// search, which wins the first fill in the four-search portfolio on almost every grid. On 8 run 3
/// tuning grids at 10 s it filled 6, 2-5x faster than Ingrid's order; the whole list with good words
/// first took 9 s on an 11x11 the letter search fills in 0.9 s.
#[cfg(not(target_arch = "wasm32"))]
const ONE_THREAD_GOAL: &str = "letters";

/// `first_fills` with every search joined. `early` (with `first_only`) gets the first fill the
/// moment it exists, and every goal stops then.
#[cfg(not(target_arch = "wasm32"))]
fn first_fills_all(p: &Puzzle, base: &Options, open: &HashSet<String>, seed: u64, start: Instant, deadline: Instant, early: Option<std::sync::mpsc::Sender<Result<FirstFills>>>) -> Result<FirstFills> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let n = GOALS.len();
    let stops: Vec<Arc<AtomicBool>> = (0..n).map(|_| Arc::new(AtomicBool::new(false))).collect();
    let first: Mutex<Option<Duration>> = Mutex::new(None);
    // When each goal stops after a looser goal that ignores word quality fills (`blind_grace`).
    let stop_at: Mutex<[Option<Duration>; 4]> = Mutex::new([None; 4]);
    // How long the quality goals may run after a fill from a goal that ignores quality, until a
    // quality goal fills (`QUALITY_WAIT`; testing: `PUZ_QUALITY_WAIT` = share of the budget).
    let quality_wait: Mutex<Option<Duration>> = Mutex::new(None);
    let wait_share = std::env::var("PUZ_QUALITY_WAIT").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(QUALITY_WAIT);
    let grace = if !BLIND_GRACE { Duration::ZERO } else { blind_grace(deadline.saturating_duration_since(start)) };
    let running = AtomicUsize::new(n);
    let idx: Vec<usize> = (0..n).collect();
    let goals: Mutex<[Goal; 4]> = Mutex::new(GOALS);
    let results = std::thread::scope(|sc| {
        sc.spawn(|| {
            while running.load(Ordering::Relaxed) > 0 {
                if let Some(f) = *first.lock().unwrap()
                    && start.elapsed() >= f + portfolio_grace(f).max(quality_wait.lock().unwrap().unwrap_or_default())
                {
                    for s in &stops {
                        s.store(true, Ordering::Relaxed);
                    }
                    return;
                }
                let now = start.elapsed();
                for (s, t) in stops.iter().zip(*stop_at.lock().unwrap()) {
                    if t.is_some_and(|t| now >= t) {
                        s.store(true, Ordering::Relaxed);
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        parallel(&idx, |&i| {
            let g = goal_for(i, p, base);
            goals.lock().unwrap()[i] = g;
            let o = g.options(base, open);
            let left = deadline.saturating_duration_since(Instant::now());
            let r = g.search(p, &o, left, deadline, g.seed(seed, i), Some(stops[i].clone()));
            let at = start.elapsed();
            if let Ok(r) = &r {
                match r.status {
                    FillStatus::Filled => {
                        first.lock().unwrap().get_or_insert(at);
                        if let Some(tx) = &early {
                            // The caller waits for this fill: stop every other goal now. A grace
                            // here adds its whole length to the wait for the first fill.
                            for s in &stops {
                                s.store(true, Ordering::Relaxed);
                            }
                            if let Some(grid) = &r.grid {
                                let t = at.as_secs_f32();
                                let _ = tx.send(Ok(FirstFills { fills: vec![(g, grid.clone(), t)], heat: None, impossible: false, back: vec![(g, t)] }));
                            }
                        } else if quality_goal(g) || !BLIND_GRACE {
                            // A quality fill: the stricter goals get `portfolio_grace` only.
                            *quality_wait.lock().unwrap() = Some(Duration::ZERO);
                            // Looser goals can only find fills with more weak words.
                            for s in &stops[i + 1..] {
                                s.store(true, Ordering::Relaxed);
                            }
                        } else {
                            // A goal that ignores quality: a looser goal may still find a fill
                            // with fewer weak words. A looser quality goal keeps running (to
                            // `portfolio_grace`, as the stricter goals do); the others get
                            // `blind_grace`.
                            let budget = deadline.saturating_duration_since(start);
                            quality_wait.lock().unwrap().get_or_insert(budget.mul_f64(wait_share).min(QUALITY_WAIT_MAX));
                            let goals = *goals.lock().unwrap();
                            let mut stop_at = stop_at.lock().unwrap();
                            for j in i + 1..n {
                                if !quality_goal(goals[j]) {
                                    stop_at[j] = Some(stop_at[j].map_or(at + grace, |t| t.min(at + grace)));
                                }
                            }
                        }
                    }
                    // No fill with this floor: none with a stricter one either. No fill from the whole
                    // list: none at all.
                    FillStatus::Impossible => {
                        let end = if whole_list(g) { stops.len() } else { i };
                        for s in &stops[..end] {
                            s.store(true, Ordering::Relaxed);
                        }
                    }
                    FillStatus::Timeout => {}
                }
            }
            running.fetch_sub(1, Ordering::Relaxed);
            Some(r.map(|r| (r, at)))
        })
    });
    let goals = *goals.lock().unwrap();
    collect_first(results, &goals)
}

/// Step 1 in WebAssembly: one goal at a time. The whole list in Ingrid's order first, with half
/// the time; with no fill, the letter-by-letter search with the rest; after a fill, a short try at
/// only good words (not with `first_only`: the caller waits for the first fill).
#[cfg(target_arch = "wasm32")]
fn first_fills(p: &Puzzle, base: &Options, open: &HashSet<String>, seed: u64, start: Instant, deadline: Instant, first_only: bool) -> Result<FirstFills> {
    let mut results: Vec<Option<Result<(engine::FillReport, Duration)>>> = (0..GOALS.len()).map(|_| None).collect();
    let mut filled = false;
    for i in [2, 3, 0] {
        let left = deadline.saturating_duration_since(Instant::now());
        if left < MIN_ATTEMPT + engine::last_setup() {
            break;
        }
        let t = match GOALS[i] {
            Goal::Plain => left / 2,
            Goal::Letters if filled => continue,
            Goal::Letters => left,
            _ if !filled || first_only => break,
            _ => left.mul_f32(0.25).min(Duration::from_secs(3)),
        };
        let r = GOALS[i].search(p, &GOALS[i].options(base, open), t, deadline, GOALS[i].seed(seed, i), None);
        filled |= r.as_ref().is_ok_and(|r| matches!(r.status, FillStatus::Filled));
        let none = whole_list(GOALS[i]) && r.as_ref().is_ok_and(|r| matches!(r.status, FillStatus::Impossible));
        results[i] = Some(r.map(|r| (r, start.elapsed())));
        if none {
            break;
        }
    }
    collect_first(results, &GOALS)
}

/// The goals' results, in `GOALS` order; None for a goal that did not run.
fn collect_first(results: Vec<Option<Result<(engine::FillReport, Duration)>>>, goals: &[Goal; 4]) -> Result<FirstFills> {
    let mut out = FirstFills { fills: vec![], heat: None, impossible: false, back: vec![] };
    for (i, r) in results.into_iter().enumerate() {
        let Some(r) = r else { continue };
        let (r, at) = r?;
        out.back.push((goals[i], at.as_secs_f32()));
        match r.status {
            FillStatus::Filled => {
                if let Some(g) = r.grid {
                    out.fills.push((goals[i], g, at.as_secs_f32()));
                }
            }
            FillStatus::Impossible if whole_list(goals[i]) => out.impossible = true,
            _ => {}
        }
        if out.heat.is_none() || whole_list(goals[i]) {
            out.heat = r.hotspots.or(out.heat.take());
        }
    }
    Ok(out)
}

/// Find a first fill and improve it within a shared deadline.
///
/// 1. Select word and letter searches according to grid shape and available threads.
///    Keep the strongest complete assignment found. First-fill mode returns here.
/// 2. Repair until the end time: clear the worst word and the answers that cross it, and refill
///    that area so the grid gets strictly better (fewest weak words, then the best worst word,
///    then the best total). A failed refill grows the area; a success starts small again. Now and
///    then a refill that is just as good is kept, so the search can move on from a dead end.
///
/// The best fill so far is always kept, and the result comes back at the end time.
pub fn autofill_repair(p: &Puzzle, o: &Options, ao: &AutofillOptions) -> Result<AutofillReport> {
    let start = Instant::now();
    let deadline = start + ao.seconds;
    let left = || deadline.saturating_duration_since(Instant::now());
    // The word-list scores (`engine::list_score`) score every fill; build their table meanwhile.
    #[cfg(not(target_arch = "wasm32"))]
    if !crate::par::one_thread() && !ingrid_core::util::startup_off("score_prewarm") {
        std::thread::spawn(|| engine::list_score("A"));
    }
    crate::par::phase("autofill_start");
    engine::reserve(p, o, crate::par::max_threads());
    crate::par::phase("reserve_done");
    let open = open_keys(p);
    let mut steps: Vec<String> = vec![];
    let base = Options { relaxed: None, quality_floor: None, ..o.clone() };
    let bare = ao.first_only && bare_first();
    let good = if bare { GoodSoon(None) } else { GoodSoon::start(p, &open) };

    // 1. First fill.
    let ff = first_fills(p, &base, &open, ao.seed_base, start, deadline, ao.first_only)?;
    crate::par::phase("first_fills_done");
    let first_fill_seconds = ff.fills.iter().map(|f| f.2).reduce(f32::min);
    // A bare first fill (`set_bare_first`) with one fill: the grid as it is, no scoring and no report.
    if bare && ff.fills.len() <= 1 {
        let grid = ff.fills.first().map(|f| f.1.clone());
        steps.push(match ff.fills.first() {
            Some(f) => format!("First fill: {} at {:.1}s.", f.0.name(), f.2),
            None => "No fill found in time.".into(),
        });
        let status = if grid.is_some() { FillStatus::Filled } else if ff.impossible { FillStatus::Impossible } else { FillStatus::Timeout };
        return Ok(AutofillReport { status, clean: false, grid, score: None, new_answers: 0, weak: vec![], needs: vec![], block_fixes: vec![], steps, seconds: start.elapsed().as_secs_f32(), first_fill_seconds, hotspots: ff.heat });
    }
    let mut best: Option<(Scored, Goal)> = None;
    for (goal, g, _) in &ff.fills {
        let s = score(p, &open, g);
        if best.as_ref().is_none_or(|(b, _)| s.goal() < b.goal()) {
            best = Some((s, *goal));
        }
    }
    let Some((mut cur, goal)) = best else {
        let back: Vec<String> = ff.back.iter().map(|b| format!("{} {:.1}s", b.0.name(), b.1)).collect();
        steps.push(if ff.impossible { "No fill exists with this word list.".into() } else { format!("No fill found in time (searches stopped: {}).", back.join(", ")) });
        return Ok(report(p, &open, None, steps, start, None, ff.heat, ff.impossible, Some(good)));
    };
    let goals: Vec<String> = ff.fills.iter().map(|f| format!("{} at {:.1}s", f.0.name(), f.2)).collect();
    steps.push(format!("First fill: {}. Kept the one with {} ({} weak).", goals.join(", "), goal.name(), cur.weak.len()));
    if ao.first_only {
        crate::par::phase("scored");
        let r = report(p, &open, Some(cur), steps, start, first_fill_seconds, None, false, Some(good));
        crate::par::phase("report_done");
        return Ok(r);
    }

    // 1b. One thread: the one first-fill search (the letter search) ignores word quality, while
    // four threads also run the good-words-first search beside it (`QUALITY_WAIT`). Give that
    // search the same share of the budget here, after the first fill, and keep the better fill.
    // Repair improves a fill a few words at a time; on a big grid a fill that starts with fewer
    // weak words is more than repair makes up in that time.
    #[cfg(not(target_arch = "wasm32"))]
    if crate::par::one_thread() && !quality_goal(goal) && !quality_off("one_quality") {
        let t = ao.seconds.mul_f64(QUALITY_WAIT).min(left());
        if t >= MIN_ATTEMPT + engine::last_setup() {
            let g = Goal::Whole;
            let r = g.search(p, &g.options(&base, &open), t, deadline, g.seed(ao.seed_base, 1), None)?;
            if let Some(grid) = r.grid {
                let s = score(p, &open, &grid);
                steps.push(format!("Then {}: {} weak, total {} (was {}).", g.name(), s.weak.len(), s.total, cur.total));
                if s.goal() < cur.goal() {
                    cur = s;
                }
            }
        }
    }

    // 2. Repair.
    let first_weak = cur.weak.len();
    let mut best = cur.clone();
    let mut best_at = start.elapsed().as_secs_f32();
    let cross = crossings(p, &open);
    let cells: HashMap<String, Vec<(usize, usize)>> = p.slots().into_iter().map(|s| (s.key.clone(), s.cells())).collect();
    let mut rng = ao.seed_base.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    // Areas, smallest first: the word and its crossings, then theirs, then boxes around the word.
    const LEVELS: usize = 5;
    let per_level = [0.6f32, 1.0, 1.0, 1.5, 2.5];
    let mut level: HashMap<String, usize> = HashMap::new();
    let mut stuck: HashSet<String> = HashSet::new();
    let (mut moves, mut sideways, mut tries, mut restarts) = (0usize, 0usize, 0usize, 0usize);
    // Repair with no gain for this long tries new whole fills (for this long too).
    const STALL: Duration = Duration::from_millis(2500);
    let mut last_gain = Instant::now();
    let mut last_restart = Instant::now();
    // Refill outcomes: filled, proved impossible, out of time.
    let (mut filled, mut dead, mut slow) = (0usize, 0usize, 0usize);
    let mut gained_since_reset = false;
    let mut seed = ao.seed_base.wrapping_add(1000);
    while left() >= repair_min(MIN_ATTEMPT) + engine::last_setup() {
        // The worst answer not given up on.
        let target = cur.all.iter().find(|w| !stuck.contains(&w.0)).cloned();
        // Every area tried with no gain, or no gain for a while: look for a whole new fill, with
        // new random starts on the two strictest goals for a few seconds. A clean fill often comes
        // from a new start, not from repair. Repair then works on any better fill.
        let stalled = last_gain.elapsed() > STALL && last_restart.elapsed() > STALL;
        if ((target.is_none() && !gained_since_reset) || (stalled && cur.weak.len() > 0)) && left() >= MIN_ATTEMPT + engine::last_setup() {
            {
                last_restart = Instant::now();
                restarts += 1;
                let goals: Vec<(Goal, u64)> = vec![(Goal::Floor(GOOD), seed), (Goal::Floor(GOOD), seed + 1), (Goal::Floor(GOOD), seed + 2), (Goal::Floor(45), seed + 3)];
                seed += goals.len() as u64;
                // One thread: the starts run one after another, so each gets a quarter of the time.
                let t = if crate::par::one_thread() { STALL / goals.len() as u32 } else { STALL }.min(left());
                let run = |&(g, sd): &(Goal, u64)| engine::fill_search_until(p, &g.options(&base, &open), t, deadline, sd, None, false);
                let results = if crate::par::one_thread() { until_better(&goals, deadline, run, |r| better_fill(p, &open, r, &cur)) } else { parallel(&goals, run) };
                for r in results {
                    if let Some(g) = r?.grid {
                        let c = score(p, &open, &g);
                        if c.goal() < cur.goal() {
                            cur = c;
                            last_gain = Instant::now();
                            if cur.goal() < best.goal() {
                                best = cur.clone();
                                best_at = start.elapsed().as_secs_f32();
                            }
                        }
                    }
                }
            }
            stuck.clear();
            level.clear();
            gained_since_reset = false;
            continue;
        }
        let Some((key, word, q)) = target else {
            if quality_off("stuck_spin") {
                continue;
            }
            // Every answer was tried since the last gain, but the grid changed since some were
            // given up on: try them all again on this grid, as after a new whole fill. (Before,
            // the loop spun here with no work until `STALL` passed.)
            if gained_since_reset {
                stuck.clear();
                level.clear();
                gained_since_reset = false;
                continue;
            }
            // Too little time left for a new whole fill.
            break;
        };
        // A fill with every answer at least this good is already as good as it gets here.
        if q >= 100 {
            break;
        }
        let lv = *level.get(&key).unwrap_or(&0);
        let near: BTreeSet<String> = std::iter::once(key.clone()).chain(cross.get(&key).into_iter().flatten().cloned()).collect();
        let q_area = match lv {
            0 => clear_answers(p, &cur.grid, &near),
            1 => {
                let wide: BTreeSet<String> = near.iter().flat_map(|k| cross.get(k).into_iter().flatten().cloned()).chain(near.iter().cloned()).collect();
                clear_answers(p, &cur.grid, &wide)
            }
            l => clear_near(p, p, &cur.grid, cells.get(&key).into_iter().flatten(), l - 1),
        };
        let avoid = Some(Arc::new(HashSet::from([words::norm(&word)])));
        // Four refills at once, from tight to loose: every new word good; every new word better
        // than the one replaced; and only the replaced word held to good (or better), with the
        // answers around it free but good words first. Only a better grid is kept.
        let up = if quality_off("repair_floor") { (q + 1).min(GOOD) } else { q + 1 };
        let others: HashSet<String> = open_keys(&q_area).into_iter().filter(|k| *k != key).collect();
        let others = Arc::new(others);
        let starts: Vec<(i32, bool, u64)> = vec![(GOOD, false, seed), (up, false, seed + 1), (GOOD, true, seed + 2), (up, true, seed + 3)];
        seed += starts.len() as u64;
        let t = Duration::from_secs_f32(per_level[lv]).min(left());
        let run = |&(f, free, sd): &(i32, bool, u64)| {
            let o2 = Options { quality_floor: Some(f), relaxed: free.then(|| others.clone()), avoid: avoid.clone(), ..base.clone() };
            engine::fill_search_until(&q_area, &o2, t, deadline, sd, None, false)
        };
        // One thread: one refill at a time, tight to loose, up to the first that is better.
        let results = if crate::par::one_thread() { until_better(&starts, deadline, run, |r| better_fill(p, &open, r, &cur)) } else { parallel(&starts, run) };
        tries += 1;
        let mut found: Option<Scored> = None;
        for r in results {
            let r = r?;
            match r.status {
                FillStatus::Filled => filled += 1,
                FillStatus::Impossible => dead += 1,
                FillStatus::Timeout => slow += 1,
            }
            if let Some(g) = r.grid {
                let c = score(p, &open, &g);
                if found.as_ref().is_none_or(|f| c.goal() < f.goal()) {
                    found = Some(c);
                }
            }
        }
        match found {
            Some(c) if c.goal() < cur.goal() => {
                cur = c;
                moves += 1;
                last_gain = Instant::now();
                gained_since_reset = true;
                level.clear();
                if cur.goal() < best.goal() {
                    best = cur.clone();
                    best_at = start.elapsed().as_secs_f32();
                }
            }
            // Just as good, but different: sometimes move there, to leave a dead end.
            Some(c) if c.goal() == cur.goal() && c.grid != cur.grid && next() % 4 == 0 => {
                cur = c;
                sideways += 1;
                level.clear();
            }
            _ => {
                if lv + 1 < LEVELS {
                    level.insert(key, lv + 1);
                } else {
                    stuck.insert(key);
                }
            }
        }
    }
    steps.push(format!(
        "Repair: {tries} areas ({filled} filled, {dead} no fill, {slow} out of time), {moves} better, {sideways} sideways, {restarts} new starts. Weak words {first_weak} -> {}, worst word {}; best at {best_at:.1}s.",
        best.weak.len(),
        best.worst
    ));
    Ok(report(p, &open, Some(best), steps, start, first_fill_seconds, None, false, Some(good)))
}

/// A quality change turned off for a test (`PUZ_QUALITY_OFF`, a comma list of names). Nothing is
/// off by default.
fn quality_off(name: &str) -> bool {
    static OFF: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    OFF.get_or_init(|| std::env::var("PUZ_QUALITY_OFF").unwrap_or_default().split(',').map(str::to_string).collect()).iter().any(|n| n == name)
}

/// The least time left for one more repair refill. A refill clears a small area, so its setup and
/// search take milliseconds, not the `MIN_ATTEMPT` a whole-grid search needs; with `MIN_ATTEMPT`
/// the last 5% of a 10 s budget went unused. The 100 ms left over cover the last refill's setup
/// on a busy machine, the final report and the exit. A new whole fill (`STALL`) still needs
/// `MIN_ATTEMPT`.
fn repair_min(whole: Duration) -> Duration {
    if quality_off("repair_end") { whole } else { REFILL_MIN }
}
const REFILL_MIN: Duration = Duration::from_millis(100);

/// One-thread mode (`par::one_thread`): run `f` on the items one after another, up to the first
/// result that `done` accepts.
///
/// A search's setup (building its config) runs before it reads the clock, so a search started
/// close to `deadline` ends past it. Items after the first start only with more than the last
/// setup time (plus `REFILL_MIN`) left: four whole-grid starts in a row ran up to 1 s past the
/// end time on a 21x21 grid, and the harness then lost the fill.
fn until_better<T, R>(items: &[T], deadline: Instant, f: impl Fn(&T) -> R, done: impl Fn(&R) -> bool) -> Vec<R> {
    let mut out = vec![];
    for t in items {
        if !out.is_empty() && deadline.saturating_duration_since(Instant::now()) < engine::last_setup() + REFILL_MIN {
            break;
        }
        let r = f(t);
        let stop = done(&r);
        out.push(r);
        if stop {
            break;
        }
    }
    out
}

/// Whether a search result is a fill better than `cur`.
fn better_fill(p: &Puzzle, open: &HashSet<String>, r: &Result<engine::FillReport>, cur: &Scored) -> bool {
    r.as_ref().ok().and_then(|r| r.grid.as_ref()).is_some_and(|g| score(p, open, g).goal() < cur.goal())
}

/// Time for `add_block_fixes` after an autofill of `seconds`: 30% of it, 2 to 20 seconds.
pub fn block_fix_time(seconds: Duration) -> Duration {
    seconds.mul_f32(0.3).clamp(Duration::from_secs(2), Duration::from_secs(20))
}

/// Black-square fixes for an autofill result, with their own time (`seconds`), after the fill:
/// add a pair near each area of weak words (or near the hotspots when nothing filled), clear the
/// squares near it, and refill only that part with good words. Keeps the best 3 that beat the
/// fill, in `r.block_fixes`, and adds a line to `r.steps`. Does nothing when the fill is clean.
pub fn add_block_fixes(p: &Puzzle, o: &Options, r: &mut AutofillReport, relax_to: u16, seconds: Duration) -> Result<()> {
    if r.grid.is_some() && r.weak.is_empty() {
        return Ok(());
    }
    let start = Instant::now();
    let deadline = start + seconds;
    let left = || deadline.saturating_duration_since(Instant::now());
    let strict = Options { min_score: relax_to.min(o.min_score), quality_floor: Some(GOOD), relaxed: None, ..o.clone() };
    let slots: HashMap<String, SlotInfo> = p.slots().into_iter().map(|s| (s.key.clone(), s)).collect();
    // Groups of squares to work on: each area's weak answers, or the hotspots.
    let groups: Vec<Vec<(usize, usize)>> = if r.grid.is_some() {
        let mut g: Vec<Vec<(usize, usize)>> = vec![vec![]; r.weak.iter().map(|w| w.area + 1).max().unwrap_or(0)];
        for w in &r.weak {
            if let Some(s) = slots.get(&w.key) {
                g[w.area].extend(s.cells());
            }
        }
        g.into_iter().take(4).collect()
    } else {
        vec![r.hotspots.iter().flat_map(|h| h.cells.iter().take(16).map(|c| (c.x, c.y))).collect()]
    };
    let (w, h) = (p.width() as i64, p.height() as i64);
    let mut seen = HashSet::new();
    let mut trials: Vec<(Vec<(usize, usize)>, Vec<(usize, usize)>, Puzzle)> = vec![];
    for g in &groups {
        let mut tried_here = 0;
        for &(x, y) in g {
            for (dx, dy) in [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || ny < 0 || nx >= w || ny >= h || tried_here >= 8 {
                    continue;
                }
                let (nx, ny) = (nx as usize, ny as usize);
                if p.cell(nx, ny) != '.' {
                    continue;
                }
                // The square plus any squares needed to avoid 1- and 2-letter answers.
                let Some((t, sq)) = add_block_closing(p, nx, ny, 6) else { continue };
                if !seen.insert(sq.clone()) || !grid_problems(&t).is_empty() {
                    continue;
                }
                trials.push((sq, g.clone(), t));
                tried_here += 1;
            }
        }
    }
    let n = trials.len();
    // No pair to test: say nothing, as before the tests moved out of autofill.
    if n == 0 {
        return Ok(());
    }
    engine::reserve(p, o, n.min(crate::par::max_threads()));
    let per = Duration::from_secs_f32((left().as_secs_f32() / ((n as f32 / crate::par::max_threads() as f32).ceil().max(1.0))).clamp(1.0, 6.0));
    let current = r.grid.as_ref().map(|_| (r.weak.len(), r.score.unwrap_or(0.0)));
    let results = parallel(&trials, |(sq, group, t)| -> Result<Option<BlockFix>> {
        let now = Instant::now();
        if deadline.saturating_duration_since(now) < MIN_ATTEMPT {
            return Ok(None);
        }
        let q = match &r.grid {
            Some(g) => clear_near(p, t, g, group.iter().chain(sq.iter()), 2),
            None => t.clone(),
        };
        let f = engine::fill_search_until(&q, &strict, per, deadline, 0, None, false)?;
        Ok(f.grid.map(|g| {
            let s = score(t, &open_keys(t), &g);
            BlockFix { squares: sq.clone(), weak: s.weak.len(), score: s.avg, weak_words: s.weak.iter().map(|w| w.2.clone()).collect(), fill: g }
        }))
    });
    let mut fixes = vec![];
    for f in results {
        if let Some(f) = f?
            && current.is_none_or(|(weak, avg)| f.weak < weak || (f.weak == weak && f.score > avg + 0.3))
        {
            fixes.push(f);
        }
    }
    fixes.sort_by(|a, b| a.weak.cmp(&b.weak).then(b.score.total_cmp(&a.score)));
    fixes.truncate(3);
    r.steps.push(match fixes.len() {
        0 => format!("Black squares: none of {n} pairs near the weak words helped."),
        k => format!("Black squares: {k} of {n} pairs near the weak words help."),
    });
    r.block_fixes = fixes;
    Ok(())
}

/// Good words in the word lists (and liked words) that match a pattern, other than `except`.
/// Weak answers that cross each other share an area number (0, 1, …), worst area first.
fn areas(weak: &[(String, String, String, i32, Vec<Flag>)], cross: &HashMap<String, Vec<String>>) -> HashMap<String, usize> {
    let keys: HashSet<&String> = weak.iter().map(|w| &w.0).collect();
    let mut area: HashMap<String, usize> = HashMap::new();
    let mut next = 0;
    for w in weak {
        if area.contains_key(&w.0) {
            continue;
        }
        let mut stack = vec![w.0.clone()];
        while let Some(k) = stack.pop() {
            if area.insert(k.clone(), next).is_some() {
                continue;
            }
            for c in cross.get(&k).into_iter().flatten() {
                if keys.contains(c) && !area.contains_key(c) {
                    stack.push(c.clone());
                }
            }
        }
        next += 1;
    }
    area
}

/// `t` (the grid with new black squares) filled from `grid`, except the squares within `pad` of
/// `near`, which are emptied where `p` had them empty.
fn clear_near<'a>(p: &Puzzle, t: &Puzzle, grid: &[String], near: impl Iterator<Item = &'a (usize, usize)>, pad: usize) -> Puzzle {
    let near: Vec<(usize, usize)> = near.cloned().collect();
    let close = |x: usize, y: usize| near.iter().any(|&(a, b)| a.abs_diff(x) <= pad && b.abs_diff(y) <= pad);
    let rows: Vec<Vec<char>> = grid.iter().map(|r| r.chars().collect()).collect();
    let mut q = t.clone();
    q.grid = (0..t.height())
        .map(|y| {
            (0..t.width())
                .map(|x| {
                    let c = t.cell(x, y);
                    if c != '.' || p.cell(x, y) != '.' {
                        c
                    } else if close(x, y) {
                        '.'
                    } else {
                        rows[y][x]
                    }
                })
                .collect()
        })
        .collect();
    q
}

/// The good words in the word list with one of these lengths, by length. One pass over the list,
/// so every weak word's count after it is quick.
fn good_words(lens: &HashSet<usize>) -> HashMap<usize, Vec<String>> {
    let mut out: HashMap<usize, Vec<String>> = HashMap::new();
    if lens.is_empty() {
        return out;
    }
    crate::par::phase("good_words_start");
    let judge = words::Judge::new();
    // A word under GOOD on the list is never good unless liked (judging only takes points away),
    // so with no liked words it needs no judging.
    let skip_low = words::choices().liked.is_empty() && !ingrid_core::util::startup_off("good_fast");
    for line in engine::wordlist_text().unwrap_or(engine::ListText::Static("")).lines() {
        let Some((w, s)) = line.split_once(';') else { continue };
        // The length `words::norm` gives, without building the word: most words have the wrong length.
        if !lens.contains(&w.bytes().filter(u8::is_ascii_alphabetic).count()) {
            continue;
        }
        let score: Option<u16> = s.trim().parse().ok();
        if skip_low && score.is_none_or(|v| i32::from(v) < GOOD) {
            continue;
        }
        let w = words::norm(w);
        if judge.judge_norm(&w, score).good() {
            out.entry(w.len()).or_default().push(w);
        }
    }
    out
}

/// For each (pattern, word) pair, the good words of the plain list (`engine::plain_list`) that fit
/// the pattern ('.' = any letter), other than the word: the same counts as `good_fits` over
/// `good_words` with no liked words. Only words that fit some pattern are judged, with no new
/// strings.
fn good_counts(pats: &[(&str, &str)]) -> Vec<usize> {
    let mut by_len: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, (pat, _)) in pats.iter().enumerate() {
        by_len.entry(pat.len()).or_default().push(i);
    }
    let mut out = vec![0; pats.len()];
    if by_len.is_empty() {
        return out;
    }
    let judge = words::Judge::new();
    let mut buf = [0u8; 64];
    for line in engine::wordlist_text().unwrap_or(engine::ListText::Static("")).lines() {
        let Some((w, s)) = line.split_once(';') else { continue };
        let Some(ix) = by_len.get(&w.len()) else { continue };
        let Ok(score) = s.parse::<u16>() else { continue };
        if i32::from(score) < GOOD || w.len() > buf.len() {
            continue;
        }
        for (d, c) in buf.iter_mut().zip(w.bytes()) {
            *d = c.to_ascii_uppercase();
        }
        let up = std::str::from_utf8(&buf[..w.len()]).unwrap_or("");
        let mut good = None;
        for &i in ix {
            let (pat, except) = pats[i];
            if up != except && pat.bytes().zip(up.bytes()).all(|(p, c)| p == b'.' || p == c) && *good.get_or_insert_with(|| judge.judge_norm(up, Some(score)).good()) {
                out[i] += 1;
            }
        }
    }
    out
}

fn good_fits(good: &HashMap<usize, Vec<String>>, pattern: &str, except: &str) -> usize {
    let n = pattern.chars().count();
    let fits = |w: &str| w.len() == n && w != except && w.chars().zip(pattern.chars()).all(|(a, b)| b == '.' || a == b);
    let count = good.get(&n).map_or(0, |v| v.iter().filter(|w| fits(w)).count());
    count + words::choices().liked.iter().filter(|w| fits(w)).count()
}

// ---------------------------------------------------------------- many fast fills

/// One fill found by `many_fills`.
#[derive(Debug, Clone, Serialize)]
pub struct FoundFill {
    pub grid: Vec<String>,
    /// Average quality of the new answers.
    pub score: f32,
    /// Weak new answers, and their total shortfall under the good mark (lower is better).
    pub weak: usize,
    pub penalty: i32,
    /// Seconds from the start to this fill.
    pub seconds: f32,
}

#[derive(Debug, Serialize)]
pub struct ManyReport {
    pub status: FillStatus,
    /// The best fill, then the next best (as many as asked for), all different.
    pub top: Vec<FoundFill>,
    /// Distinct full fills found, and the rounds of random starts run.
    pub fills: usize,
    pub rounds: usize,
    pub seconds: f32,
    pub hotspots: Option<Heat>,
}

/// "Many fast fills": instead of one quality-driven fill, run the fast searches again and again
/// with new random starts (Ingrid's and the letter search), keep every distinct full fill, score
/// each with autofill's word score, and return the best `keep`. Every other round leaves out a
/// random quarter of the best fill's new answers, so fills spread out instead of repeating.
/// Good words only first; if no round finds a fill that way, weaker words (down to `relax_to`)
/// are allowed everywhere. Uses `ao.seconds`, `relax_to`, `starts`, `seed_base` and `search`.
pub fn many_fills(p: &Puzzle, o: &Options, ao: &AutofillOptions, keep: usize) -> Result<ManyReport> {
    let start = Instant::now();
    let deadline = start + ao.seconds;
    let left = || deadline.saturating_duration_since(Instant::now());
    let open = open_keys(p);
    let sx = ao.search;
    let loose = Options { min_score: ao.relax_to.min(o.min_score), quality_floor: None, relaxed: None, ..o.clone() };
    let strict = Options { quality_floor: Some(GOOD), ..loose.clone() };
    let flex = if sx.letters { engine::flexibility(p, &loose).ok().flatten().map(|f| f.value) } else { None };
    let n = ao.starts.max(1) as u64;
    let mut rng = ao.seed_base.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut found: Vec<(Scored, f32)> = vec![];
    let mut seen: HashSet<Vec<String>> = HashSet::new();
    let mut hotspots = None;
    let (mut rounds, mut empty_rounds) = (0usize, 0usize);
    let mut use_loose = false;
    let mut impossible = false;
    // Each start's time: short while fills come easily, longer after rounds with none.
    let mut per = Duration::from_millis(1500);
    while left() > MIN_ATTEMPT {
        let base = if use_loose { &loose } else { &strict };
        let best = found.iter().map(|f| &f.0).reduce(|a, b| if b.better_than(a) { b } else { a }).cloned();
        let avoid = match (&best, rounds % 2) {
            (Some(b), 1) => {
                let mut q = p.clone();
                q.grid = b.grid.clone();
                let mut a: HashSet<String> = o.avoid.as_deref().cloned().unwrap_or_default();
                for s in q.slots() {
                    if open.contains(&s.key)
                        && let Some(w) = s.answer()
                        && next() % 4 == 0
                    {
                        a.insert(words::norm(&w));
                    }
                }
                Some(Arc::new(a))
            }
            _ => o.avoid.clone(),
        };
        let opts = Options { avoid: avoid.clone(), ..base.clone() };
        let seeds: Vec<u64> = (0..n).map(|i| ao.seed_base + rounds as u64 * n + i).collect();
        let starts = mixed(&seeds, &sx, flex);
        let a = attempt(p, &opts, per, deadline, &starts)?;
        rounds += 1;
        if hotspots.is_none() {
            hotspots = a.heat.clone();
        }
        let mut new = 0;
        for g in a.fills {
            if seen.insert(g.clone()) {
                found.push((score(p, &open, &g), start.elapsed().as_secs_f32()));
                new += 1;
            }
        }
        if new == 0 {
            empty_rounds += 1;
            // A proof with no extra words left out holds for good.
            if a.impossible && avoid == o.avoid {
                if use_loose {
                    impossible = true;
                    break;
                }
                use_loose = true;
                continue;
            }
            per = (per * 2).min(Duration::from_secs(20));
            if found.is_empty() && empty_rounds >= 2 {
                use_loose = true;
            }
        } else {
            empty_rounds = 0;
        }
    }
    found.sort_by(|a, b| a.0.penalty.cmp(&b.0.penalty).then(b.0.avg.total_cmp(&a.0.avg)));
    let fills = found.len();
    let top: Vec<FoundFill> = found
        .into_iter()
        .take(keep.max(1))
        .map(|(s, t)| FoundFill { score: s.avg, weak: s.weak.len(), penalty: s.penalty, grid: s.grid, seconds: t })
        .collect();
    let status = if !top.is_empty() {
        FillStatus::Filled
    } else if impossible {
        FillStatus::Impossible
    } else {
        FillStatus::Timeout
    };
    Ok(ManyReport { status, hotspots: if top.is_empty() { hotspots } else { None }, top, fills, rounds, seconds: start.elapsed().as_secs_f32() })
}

pub fn render(r: &AutofillReport) -> String {
    let mut out = String::new();
    for s in &r.steps {
        out += &format!("- {s}\n");
    }
    match &r.grid {
        None => {
            out += &format!("\nNo fill ({:?}) in {:.0}s.\n", r.status, r.seconds);
            if let Some(h) = &r.hotspots {
                let l: Vec<&str> = h.slots.iter().take(6).map(|s| s.label.as_str()).collect();
                out += &format!("Stuck around: {}\n", l.join(", "));
            }
        }
        Some(g) => {
            out += "\n";
            for row in g {
                out += row;
                out += "\n";
            }
            out += &format!(
                "\n{} new answers, average quality {:.1}. {}\n",
                r.new_answers,
                r.score.unwrap_or(0.0),
                if r.clean { "Every new answer is a good word.".to_string() } else { format!("{} weak:", r.weak.len()) }
            );
            for w in &r.weak {
                let flags: Vec<&str> = w.flags.iter().map(|f| f.name()).collect();
                out += &format!("  area {}  {:<5} {:<15} {:>4}  {}\n", w.area + 1, w.label, w.word, w.quality, flags.join(", "));
            }
            if !r.needs.is_empty() {
                out += "\nWeak spots (letters fixed before the fill; '.' = open):\n";
                for n in &r.needs {
                    out += &format!(
                        "  {:<5} {:<15} {}  {}\n",
                        n.label,
                        n.word,
                        n.pattern,
                        if n.good_fits == 0 { "no good word fits these letters: needs a debut or a black-square change".to_string() } else { format!("{} good words fit; the crossings around it are the problem", n.good_fits) }
                    );
                }
            }
        }
    }
    if !r.block_fixes.is_empty() {
        out += "\nBlack-square changes that help:\n";
        for (i, f) in r.block_fixes.iter().enumerate() {
            let sq: Vec<String> = f.squares.iter().map(|(x, y)| format!("{x},{y}")).collect();
            out += &format!(
                "  {}. add {}: {}, average {:.1}{}\n",
                i + 1,
                sq.join(" and "),
                if f.weak == 0 { "clean fill".to_string() } else { format!("{} weak", f.weak) },
                f.score,
                if f.weak_words.is_empty() { String::new() } else { format!(" ({})", f.weak_words.join(", ")) }
            );
        }
    }
    out += &format!("\n{:.0}s.\n", r.seconds);
    out
}

// ---------------------------------------------------------------- improve (after autofill)

/// A better fill for the area around one weak word.
#[derive(Debug, Serialize)]
pub struct Improvement {
    /// The weak word's answer key and label (`23A`).
    pub key: String,
    pub label: String,
    pub word: String,
    /// The whole grid with the better area.
    pub grid: Vec<String>,
    /// Squares whose letter changed.
    pub cells: Vec<(usize, usize)>,
    /// Average quality of the answers through the changed squares, before and after.
    pub before: f32,
    pub after: f32,
}

/// Average quality of the open answers through `cells` in `grid`.
fn area_avg(p: &Puzzle, open: &HashSet<String>, grid: &[String], cells: &HashSet<(usize, usize)>) -> f32 {
    let mut q = p.clone();
    q.grid = grid.to_vec();
    let (mut t, mut n) = (0i64, 0i64);
    for s in q.slots() {
        if !open.contains(&s.key) || !s.cells().iter().any(|c| cells.contains(c)) {
            continue;
        }
        let Some(a) = s.answer() else { continue };
        t += words::judge(&a, engine::list_score(&a).map(|v| v.min(u16::MAX as u32) as u16)).score.max(0) as i64;
        n += 1;
    }
    if n == 0 { 0.0 } else { t as f32 / n as f32 }
}

/// Keep working on autofill's result: for one weak word (the `round`-th, worst first, wrapping),
/// clear it and its crossings (then a wider area, then a box around it) and refill with new random
/// starts (`seed`). `p` is the puzzle before the fill (its letters stay); `grid` is the fill.
/// Returns a better grid when one is found within `timeout`. The web app calls it again and
/// again in the background; it never writes.
pub fn improve(p: &Puzzle, grid: &[String], o: &Options, relax_to: u16, round: usize, seed: u64, timeout: Duration) -> Result<Option<Improvement>> {
    let start = Instant::now();
    let deadline = start + timeout;
    let left = || timeout.saturating_sub(start.elapsed());
    let open = open_keys(p);
    let strict = Options { min_score: relax_to.min(o.min_score), quality_floor: Some(GOOD), relaxed: None, ..o.clone() };
    let b = score(p, &open, grid);
    if b.weak.is_empty() {
        return Ok(None);
    }
    let w = b.weak[round % b.weak.len()].clone();
    let cross = crossings(p, &open);
    let near: BTreeSet<String> = std::iter::once(w.0.clone()).chain(cross.get(&w.0).into_iter().flatten().cloned()).collect();
    let wide: BTreeSet<String> = near.iter().flat_map(|k| cross.get(k).into_iter().flatten().cloned()).chain(near.iter().cloned()).collect();
    let avoid = Some(Arc::new(HashSet::from([words::norm(&w.2)])));
    let cells: Vec<(usize, usize)> = p.slots().into_iter().find(|s| s.key == w.0).map(|s| s.cells()).unwrap_or_default();
    // The same steps as autofill's polish: the word and its crossings, then wider, each first with
    // good words only and then with weak words allowed there; then boxes around the word.
    let (qn, qw) = (clear_answers(p, grid, &near), clear_answers(p, grid, &wide));
    let tries: Vec<Puzzle> = [qn.clone(), qn, qw.clone(), qw].into_iter().chain([1, 2, 3].map(|pad| clear_near(p, p, grid, cells.iter(), pad))).collect();
    let regions: Vec<Option<HashSet<String>>> = vec![None, Some(near.iter().cloned().collect()), None, Some(wide.iter().cloned().collect()), None, None, None];
    let per = Duration::from_millis(1500);
    for (q, relaxed) in tries.iter().zip(regions) {
        if left().is_zero() {
            break;
        }
        let o2 = Options { avoid: avoid.clone(), relaxed: relaxed.map(Arc::new), ..strict.clone() };
        let a = attempt(q, &o2, per, deadline, &plain(&[seed, seed + 1]))?;
        if let Some(c) = best_of(p, &open, &a.fills)
            && c.better_than(&b)
        {
            let old: Vec<Vec<char>> = grid.iter().map(|r| r.chars().collect()).collect();
            let changed: Vec<(usize, usize)> = c
                .grid
                .iter()
                .enumerate()
                .flat_map(|(y, r)| r.chars().enumerate().filter(|&(x, ch)| old[y][x] != ch).map(move |(x, _)| (x, y)).collect::<Vec<_>>())
                .collect();
            let set: HashSet<(usize, usize)> = changed.iter().cloned().chain(cells.iter().cloned()).collect();
            let (before, after) = (area_avg(p, &open, grid, &set), area_avg(p, &open, &c.grid, &set));
            return Ok(Some(Improvement { key: w.0, label: w.1, word: w.2, grid: c.grid, cells: changed, before, after }));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> Options {
        Options { min_score: 50, ..Default::default() }
    }

    #[test]
    fn mini_fills_clean_and_keeps_letters() {
        crate::need_list!();
        let mut p = Puzzle::blank("t", 5, 5, "rotational");
        p.grid[0] = "CRANE".into();
        let ao = AutofillOptions { seconds: Duration::from_secs(20), relax_to: 40, first_only: false, starts: 4, seed_base: 0, search: Searches::ALL };
        let r = autofill(&p, &opts(), &ao).unwrap();
        let g = r.grid.expect("a 5x5 with one word fills");
        assert_eq!(g[0], "CRANE");
        assert!(g.iter().all(|row| !row.contains('.')));
        assert!(r.clean, "weak: {:?}", r.weak);
        assert_eq!(r.new_answers, 9);
    }

    #[test]
    fn good_counts_match_good_fits() {
        crate::need_list!();
        if !engine::plain_list() || !words::choices().liked.is_empty() {
            return;
        }
        let pats = [("....", "ERNE"), ("C.T", "CAT"), (".....", "AREAS"), ("S..S.", "XXXXX"), ("..........", "QQQQQQQQQQ")];
        let lens: HashSet<usize> = pats.iter().map(|p| p.0.len()).collect();
        let good = good_words(&lens);
        let want: Vec<usize> = pats.iter().map(|(p, w)| good_fits(&good, p, w)).collect();
        assert_eq!(good_counts(&pats), want);
        assert!(want.iter().all(|&n| n > 0));
    }

    #[test]
    fn sorted_list_score_matches_table() {
        crate::need_list!();
        for w in ["ERA", "era", "OREO", "zzzzqx", "AREA", "A", "ONEONONE", "x-ray"] {
            let fast = engine::list_score(w);
            let list = engine::wordlist_text().unwrap_or(engine::ListText::Static(""));
            let table = list.lines().filter_map(|l| l.split_once(';')).filter(|(x, _)| words::normalize_answer(x) == words::normalize_answer(w)).filter_map(|(_, s)| s.trim().parse::<u32>().ok()).last();
            assert_eq!(fast, table, "{w}");
        }
    }

    fn ao(seconds: u64, search: Searches) -> AutofillOptions {
        AutofillOptions { seconds: Duration::from_secs(seconds), relax_to: 40, first_only: false, starts: 4, seed_base: 0, search }
    }

    #[test]
    fn starts_mix_by_flexibility() {
        let kinds = |sx: Searches, flex: Option<f64>| mixed(&[0, 1, 2, 3], &sx, flex).iter().map(|s| s.kind).collect::<Vec<_>>();
        use Kind::*;
        assert_eq!(kinds(Searches::OLD, Some(1.0)), [Ingrid, Ingrid, Ingrid, Ingrid]);
        assert_eq!(kinds(Searches { letters: false, ..Searches::ALL }, Some(1.0)), [Ingrid, Ingrid, Ingrid, Uncapped]);
        assert_eq!(kinds(Searches::ALL, Some(1.2)), [Ingrid, Uncapped, Letters, Letters]);
        assert_eq!(kinds(Searches::ALL, Some(1.5)), [Ingrid, Ingrid, Uncapped, Letters]);
        assert_eq!(kinds(Searches::ALL, Some(2.5)), [Ingrid, Ingrid, Ingrid, Uncapped]);
        // The first start always keeps today's first fill (Ingrid, seed as given).
        assert_eq!(mixed(&[7], &Searches::ALL, Some(1.0)), [Start { seed: 7, kind: Ingrid }]);
    }

    #[test]
    fn quick_proof_stops_at_once_on_a_dead_grid() {
        crate::need_list!();
        let mut p = Puzzle::blank("t", 5, 5, "none");
        p.grid = vec!["QZX.#".into(), ".....".into(), ".....".into(), ".....".into(), "#....".into()];
        let r = autofill(&p, &opts(), &ao(20, Searches::ALL)).unwrap();
        assert!(matches!(r.status, FillStatus::Impossible), "{:?}", r.status);
        // Seconds here include loading word lists, slow when tests run side by side.
        assert!(r.seconds < 15.0, "took {}s", r.seconds);
        assert!(r.hotspots.is_some(), "the same hotspot report as before");
        assert_eq!(r.steps.len(), 1);
        assert!(r.steps[0].starts_with("No fill exists"), "{:?}", r.steps);
        // Without it, autofill still says no fill, after its rounds.
        let old = autofill(&p, &opts(), &ao(20, Searches::OLD)).unwrap();
        assert!(matches!(old.status, FillStatus::Impossible));
        assert!(old.steps.len() > 1);
    }

    #[test]
    fn new_searches_fill_tight_grids() {
        crate::need_list!();
        // Benchmark grid square-7x7-standard: Ingrid's search alone timed out here.
        let mut p = Puzzle::blank("t", 7, 7, "none");
        p.grid = ["#....##", ".......", ".......", ".......", ".......", ".......", "##....#"].map(String::from).to_vec();
        // The default method (its letter-by-letter arm fills this grid).
        let r = run(&p, &opts(), &AutofillOptions { first_only: true, ..ao(90, Searches::ALL) }).unwrap();
        let g = r.grid.expect("a fill");
        assert!(g.iter().all(|row| !row.contains('.')));
    }

    #[test]
    fn many_fills_keeps_distinct_scored_fills() {
        crate::need_list!();
        let mut p = Puzzle::blank("t", 5, 5, "rotational");
        p.grid[0] = "CRANE".into();
        // A long budget: tests run side by side, and loading the word list takes part of it.
        let r = many_fills(&p, &opts(), &ao(30, Searches::ALL), 3).unwrap();
        assert!(matches!(r.status, FillStatus::Filled), "{:?} after {:.1}s, {} rounds", r.status, r.seconds, r.rounds);
        assert!(r.fills >= 3, "{} fills", r.fills);
        assert_eq!(r.top.len(), 3);
        let grids: HashSet<&Vec<String>> = r.top.iter().map(|f| &f.grid).collect();
        assert_eq!(grids.len(), 3, "different fills");
        assert!(r.top.windows(2).all(|w| (w[0].penalty, -w[0].score) <= (w[1].penalty, -w[1].score)), "best first");
        assert!(r.top.iter().all(|f| f.grid[0] == "CRANE"));
        // A dead grid: no fill, proved.
        let mut d = Puzzle::blank("t", 5, 5, "none");
        d.grid = vec!["QZX.#".into(), ".....".into(), ".....".into(), ".....".into(), "#....".into()];
        let r = many_fills(&d, &opts(), &ao(10, Searches::ALL), 3).unwrap();
        assert!(matches!(r.status, FillStatus::Impossible), "{:?}", r.status);
    }

    #[test]
    fn avoided_words_stay_out() {
        crate::need_list!();
        let mut p = Puzzle::blank("t", 5, 5, "rotational");
        p.grid[0] = "CRANE".into();
        let first = engine::fill(&p, &opts(), Duration::from_secs(10)).unwrap().grid.unwrap();
        let word: String = first[1].clone();
        let o = Options { avoid: Some(Arc::new(HashSet::from([word.clone()]))), ..opts() };
        let again = engine::fill(&p, &o, Duration::from_secs(10)).unwrap().grid.unwrap();
        assert!(again.iter().all(|row| *row != word));
        let cols: Vec<String> = (0..5).map(|x| again.iter().map(|r| r.as_bytes()[x] as char).collect()).collect();
        assert!(!cols.contains(&word));
    }

    #[test]
    fn block_fixes_run_on_their_own_time() {
        crate::need_list!();
        let mut p = Puzzle::blank("t", 5, 5, "rotational");
        p.grid[0] = "CRANE".into();
        let mut g = engine::fill(&p, &opts(), Duration::from_secs(10)).unwrap().grid.unwrap();
        g[4] = "ZZZZZ".into();
        let open = open_keys(&p);
        let s = score(&p, &open, &g);
        let cross = crossings(&p, &open);
        let area = areas(&s.weak, &cross);
        let mut r = AutofillReport {
            status: FillStatus::Filled,
            clean: false,
            score: Some(s.avg),
            new_answers: s.count,
            grid: Some(g),
            weak: s.weak.iter().map(|w| WeakWord { key: w.0.clone(), label: w.1.clone(), word: w.2.clone(), quality: w.3, flags: w.4.clone(), area: area[&w.0] }).collect(),
            needs: vec![],
            block_fixes: vec![],
            steps: vec![],
            seconds: 0.0,
            first_fill_seconds: None,
            hotspots: None,
        };
        let t0 = Instant::now();
        add_block_fixes(&p, &opts(), &mut r, 40, Duration::from_secs(3)).unwrap();
        assert!(t0.elapsed().as_secs_f32() <= 4.5, "took {:.1}s", t0.elapsed().as_secs_f32());
        // A step only when some pair was tested; a grid this small may have none.
        assert!(r.steps.iter().all(|s| s.starts_with("Black squares:")), "{:?}", r.steps);
        assert!(r.block_fixes.len() <= 3);
    }

    #[test]
    fn clear_near_empties_only_new_squares() {
        let p = Puzzle::blank("t", 5, 5, "none");
        let mut q = p.clone();
        q.grid[0] = "CRANE".into();
        let grid: Vec<String> = vec!["ABCDE".into(); 5];
        let c = clear_near(&q, &q, &grid, [(0, 4)].iter(), 1);
        assert_eq!(c.grid[0], "CRANE");
        assert_eq!(c.grid[3], "..CDE");
        assert_eq!(c.grid[2], "ABCDE");
    }

    #[test]
    fn improve_fixes_a_bad_area_and_nothing_else() {
        crate::need_list!();
        let mut p = Puzzle::blank("t", 5, 5, "rotational");
        p.grid[0] = "CRANE".into();
        let mut g = engine::fill(&p, &opts(), Duration::from_secs(10)).unwrap().grid.unwrap();
        g[4] = "ZZZZZ".into();
        let imp = improve(&p, &g, &opts(), 40, 0, 1000, Duration::from_secs(10)).unwrap().expect("a better fill");
        assert!(imp.after > imp.before);
        assert_eq!(imp.grid[0], "CRANE");
        assert_ne!(imp.grid[4], "ZZZZZ");
        for (y, row) in imp.grid.iter().enumerate() {
            for (x, c) in row.chars().enumerate() {
                assert_eq!(c != g[y].as_bytes()[x] as char, imp.cells.contains(&(x, y)));
            }
        }
    }

    #[test]
    fn typed_answers_are_never_weak_or_cleared() {
        crate::need_list!();
        let mut p = Puzzle::blank("t", 5, 5, "none");
        p.grid[0] = "QZXJV".into();
        let open = open_keys(&p);
        let g: Vec<String> = vec!["QZXJV".into(), "ZZZZZ".into(), "ZZZZZ".into(), "ZZZZZ".into(), "ZZZZZ".into()];
        let s = score(&p, &open, &g);
        assert!(s.weak.iter().all(|w| w.2 != "QZXJV"), "a typed answer is never weak");
        let q = clear_answers(&p, &g, &open.iter().cloned().collect());
        assert_eq!(q.grid[0], "QZXJV");
        assert_eq!(clear_near(&p, &p, &g, [(2, 0)].iter(), 3).grid[0], "QZXJV");
    }
}

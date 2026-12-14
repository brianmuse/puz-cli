//! A second fill search for autofill's portfolio: it branches on one letter at a time.
//!
//! Ingrid's search (`ingrid_core`) picks a whole word for one answer at each step. This search
//! picks one letter for one square where two open answers cross. One letter choice cuts the word
//! lists of both answers at once, so on tight grids (long answers, open centres) its proofs and
//! searches are much smaller. The ideas come from Orca by John Hawksley (MIT,
//! https://rainjacket.github.io/orca-solver). This module implements the following search rules.
//!
//! - Which square: of the open squares in the answers with the fewest words left, the one with the
//!   smallest sum over letters of (across words with that letter) x (down words with that letter).
//! - Which letter first: the one with the largest such product (the most fills left). With
//!   `ValueOrder::beta` > 0 (the default) each word counts by its quality in this product: 1 at
//!   score 50 or more, e^(beta x (score - 50) / 10) under 50 (`quality_weight`). A word 10 points
//!   under 50 counts e^-beta, so letters that leave good crossing words go first. Each answer's words are then kept best score first, so the
//!   words of one score sit together and the weighted count costs no more than the plain one.
//! - Propagation: each answer's words are a bitset. A square's letters are the ones both answers
//!   still have there; when a letter goes, one AND per answer removes its words.
//! - Repeated words: when an answer is down to one word, that word leaves every other open answer
//!   at once.
//! - Restarts: after a backtrack budget it starts again with a new random order and a 1.5x budget,
//!   so one bad early choice does not hold it forever. Only a complete search that exhausts all branches without a solution
//!   establishes that the grid has no fill under the given constraints.
//!
//! It works on the same config as Ingrid (`engine::build_config`): the same word list, bans,
//! quality floor and relaxed answers. It never reads the clock with `std::time` (WebAssembly).
//!
//! Where it helps: proving that no fill exists, and searching one tight area completely. On a
//! whole open grid with many loosely joined areas, a complete search multiplies their choices, so
//! autofill keeps Ingrid's word-by-word search as its main search.
//!
//! [`fill_traced`] also records the first search events (which square, which letter, what the
//! crossings lost, each dead end and step back) for `fill --trace`. The record is off in every
//! other call: then no event is built, and the search order and the random numbers are the same.
//!
//! [`region_fills`] lists every fill of one area: "fill" answers (the search branches on them),
//! "check" answers (kept fillable by the crossing check, never branched on) and the rest ignored.

use crate::engine::{self, FillReport, FillStatus, Options};
use crate::puzzle::Puzzle;
use anyhow::Result;
use ingrid_core::grid_config::{quality_weight, Choice, OwnedGridConfig};
use ingrid_core::types::WordId;
use instant::Instant;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Backtracks before the first restart, and the growth per restart.
const FIRST_BUDGET: usize = 2_000;
const BUDGET_GROWTH: f64 = 1.5;
/// Squares compared when choosing where to branch.
const BRANCH_CELLS: usize = 16;
const NONE: u32 = u32::MAX;

/// Test switches for the search on tight grids (`PUZ_L`, a comma list; all off by default):
/// `window` (Orca's fixed square order, `Search::window`), `norestart`, `luby` (Luby restarts of
/// `budget` backtracks in place of 1.5x growth), `budget=N`, `growth=X`, `norand` (no random
/// second letter), `viable` (ties between squares go to fewer letters), `wdeg` (a square's sum is
/// divided by 1 + its dead ends so far, dom/wdeg style), `cand=N` (squares compared).
#[derive(Debug, Clone, Copy)]
struct Tune {
    window: bool,
    restart: bool,
    luby: bool,
    budget: usize,
    growth: f64,
    rand: bool,
    viable: bool,
    wdeg: bool,
    cand: usize,
    nowit: bool,
    noskip: bool,
    /// Marginal search: odds 1/rp of the second letter first (0: never).
    rp: u64,
    /// Marginal search: a square's marginal x (1 + mwdeg x sqrt(its dead ends)).
    mwdeg: f64,
    /// Marginal search: the square with the fewest fills, marginal letter order.
    msize: bool,
    /// Marginal search: rounds of belief propagation (1: one step, the default).
    biter: usize,
    /// Marginal search: no randomness before this many restarts.
    rpafter: usize,
    /// Marginal search: each square's marginal x (1 + noise x (u - 1/2)), u uniform in [0, 1).
    noise: f64,
    /// Marginal search: each word counts by its quality weight with this beta (0: plain).
    mbeta: f32,
}

fn tune() -> Tune {
    static T: std::sync::OnceLock<Tune> = std::sync::OnceLock::new();
    *T.get_or_init(|| {
        let mut t = Tune { window: false, restart: true, luby: false, budget: FIRST_BUDGET, growth: BUDGET_GROWTH, rand: true, viable: false, wdeg: false, cand: BRANCH_CELLS, nowit: false, noskip: false, rp: 4, mwdeg: 0.0, msize: false, biter: 1, rpafter: 0, noise: 0.0, mbeta: 0.0 };
        for part in std::env::var("PUZ_L").unwrap_or_default().split(',') {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            match k {
                "window" => t.window = true,
                "norestart" => t.restart = false,
                "luby" => t.luby = true,
                "budget" => t.budget = v.parse().unwrap_or(t.budget),
                "growth" => t.growth = v.parse().unwrap_or(t.growth),
                "norand" => t.rand = false,
                "viable" => t.viable = true,
                "wdeg" => t.wdeg = true,
                "cand" => t.cand = v.parse().unwrap_or(t.cand),
                "nowit" => t.nowit = true,
                "noskip" => t.noskip = true,
                "rp" => t.rp = v.parse().unwrap_or(t.rp),
                "mwdeg" => t.mwdeg = v.parse().unwrap_or(t.mwdeg),
                "msize" => t.msize = true,
                "biter" => t.biter = v.parse().unwrap_or(t.biter),
                "rpafter" => t.rpafter = v.parse().unwrap_or(t.rpafter),
                "noise" => t.noise = v.parse().unwrap_or(t.noise),
                "mbeta" => t.mbeta = v.parse().unwrap_or(t.mbeta),
                _ => {}
            }
        }
        t
    })
}

/// The Luby sequence (1, 1, 2, 1, 1, 2, 4, ...), from i = 1.
fn luby(i: usize) -> usize {
    let mut k = 1;
    while (1usize << k) - 1 < i {
        k += 1;
    }
    if (1usize << k) - 1 == i { 1 << (k - 1) } else { luby(i - (1 << (k - 1)) + 1) }
}

/// How a search ended.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// One word per answer (`Choice` per slot of the config).
    Filled(Vec<Choice>),
    /// The search finished without a fill: there is none.
    NoFill,
    /// Out of time, stopped, or a grid this search does not take.
    Stopped,
}

/// What the search does with one answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Branch on it: every fill gives it one word.
    Fill,
    /// Keep it fillable (the crossing check), but never branch on it.
    Check,
    /// Leave it out: its squares do not limit the other answers.
    Wild,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    /// Seconds in `choose` and in `apply` (only with `PUZ_LSTATS`).
    pub t_choose: f64,
    pub t_apply: f64,
    pub nodes: usize,
    pub backtracks: usize,
    pub restarts: usize,
}

/// Events kept by a trace: the first ones of the search. The last event (a fill, or the proof
/// that there is none) is always kept.
pub const TRACE_CAP: usize = 200;

/// An answer's words before and after one step.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Change {
    /// The answer, as "4A" or "2D".
    pub answer: String,
    pub before: usize,
    pub after: usize,
}

/// Where a step hit a dead end.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Dead {
    /// This answer has no word left.
    Answer(String),
    /// The two answers through this square ("r2c3": row 2, column 3) share no letter there.
    Square(String),
}

/// One event of a traced search, in order.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// The crossing check before any choice: what each answer's word list lost.
    Start { changes: Vec<Change>, dead: Option<Dead>, grid: Option<Vec<String>> },
    /// The variable to decide next: a square ("r2c3") with the letters it can still take and the
    /// answers through it, or an answer ("4A") with its words left.
    Choose { variable: String, values: usize, options: String, answers: Vec<Change> },
    /// The value tried: a letter for a square, a word for an answer.
    Try { variable: String, value: String },
    /// What the last try or exclusion removed from the crossing answers, a dead end if one came
    /// up, and else the grid so far ('.' for an open square).
    Propagate { changes: Vec<Change>, dead: Option<Dead>, grid: Option<Vec<String>> },
    /// A step back: the try is undone, and its value is excluded from here on.
    Backtrack { variable: String, value: String },
    /// The search starts again in a new random order.
    Restart,
    /// Every answer has one word.
    Solution { grid: Vec<String> },
    /// The search finished without a fill: a proof that there is none.
    NoFill,
}

/// The record of a traced search.
#[derive(Debug, Clone, Default)]
pub struct Trace {
    pub events: Vec<Event>,
    /// Events left out after the first [`TRACE_CAP`].
    pub dropped: usize,
    /// "4A" per slot of the config.
    labels: Vec<String>,
    /// The grid's rows as given.
    base: Vec<Vec<char>>,
    /// The first dead end of the step in progress, by search ids (true: an answer).
    dead: Option<(bool, usize)>,
}

impl Trace {
    fn push(&mut self, e: Event) {
        if self.events.len() < TRACE_CAP {
            self.events.push(e);
        } else {
            self.dropped += 1;
        }
    }
}

struct SlotData {
    len: usize,
    /// Candidate words (the config's options, best first), shared by slots with the same ones.
    words: Arc<Vec<WordId>>,
    /// u64 words per bitset.
    nw: usize,
    /// Offset of this slot's domain in `State::dom`.
    dom_off: usize,
    /// masks[pos * glyphs + glyph]: offset into `Search::masks`, NONE when no candidate has it.
    masks: Vec<u32>,
    /// The square index (into `Search::cells`) at each position, None for unchecked squares.
    cells: Vec<Option<usize>>,
    /// Every letter given: the word stays, and repeats of it elsewhere are allowed.
    fixed: bool,
    /// Candidate index of each word, for removing repeats (shared as `words` is).
    index: Arc<WordIndex>,
    /// Offset of this slot's positions in `Search::witness` (in positions).
    wit_off: usize,
}

/// A slot's candidate index of each word id. Dense (one entry per word of the length) when the
/// slot has many of them: far faster to build than a map on a big grid.
enum WordIndex {
    Dense(Vec<u32>),
    Sparse(rustc_hash::FxHashMap<WordId, u32>),
}

impl WordIndex {
    fn new(words: &[WordId], list_len: usize) -> WordIndex {
        if words.len() * 8 >= list_len {
            let mut v = vec![u32::MAX; list_len];
            for (i, &w) in words.iter().enumerate() {
                if let Some(e) = v.get_mut(w) {
                    *e = i as u32;
                }
            }
            if words.iter().all(|&w| w < list_len) {
                return WordIndex::Dense(v);
            }
        }
        WordIndex::Sparse(words.iter().enumerate().map(|(i, &w)| (w, i as u32)).collect())
    }

    fn get(&self, w: WordId) -> Option<u32> {
        match self {
            WordIndex::Dense(v) => v.get(w).copied().filter(|&i| i != u32::MAX),
            WordIndex::Sparse(m) => m.get(&w).copied(),
        }
    }
}

struct Cell {
    /// (slot, position) of each answer through the square.
    sides: [(usize, usize); 2],
    crossing_id: usize,
}

/// The mutable search state, restored on backtrack through the trail.
struct State {
    dom: Vec<u64>,
    count: Vec<usize>,
    /// Letters still possible per square (bit per glyph).
    letters: Vec<u64>,
    /// The slot's single word has been taken out of the other open answers.
    committed: Vec<bool>,
}

enum Undo {
    Dom { slot: usize, words: Vec<u64>, count: usize },
    Letters { cell: usize, old: u64 },
    Committed { slot: usize },
}

#[derive(Clone, Copy, Debug)]
enum Decision {
    Letter { cell: usize, glyph: usize },
    Word { slot: usize, idx: usize },
}

struct Frame {
    decision: Decision,
    trail_mark: usize,
    /// Scope id of the parent (to restore `scope`).
    parent_scope: u64,
}

pub struct Search<'a> {
    cfg: &'a OwnedGridConfig,
    glyphs: usize,
    /// Each slot's packed letters (`WordList::packed_glyphs` of its length): word id x length.
    tabs: Vec<&'a [u8]>,
    slots: Vec<SlotData>,
    cells: Vec<Cell>,
    masks: Vec<u64>,
    /// Open (not fixed) slots by length, for repeats.
    open_by_len: HashMap<usize, Vec<usize>>,
    /// Use the word list's dupe index (a shared-substring rule), not only exact repeats.
    substrings: bool,
    st: State,
    trail: Vec<Undo>,
    /// When each slot's domain was last saved (scope id), so it is saved once per scope.
    saved: Vec<u64>,
    scope: u64,
    next_scope: u64,
    queue: Vec<usize>,
    in_queue: Vec<bool>,
    rng: u64,
    pub stats: Stats,
    /// Dead ends per crossing id (for hotspots).
    pub wipeouts: Vec<f32>,
    role: Vec<Role>,
    /// Branch order per square: squares with a lower tier first (all 0 when not given).
    tier: Vec<u8>,
    tiers: bool,
    /// List every fill (up to this many) in place of stopping at the first.
    collect: Option<usize>,
    /// Squares by the total length of their two answers, longest first: `choose` looks at the
    /// first open ones in this fixed order (else at the squares of the answers with fewest words).
    /// Off by default: on the benchmark it helped one long-answer grid and lost the 15x16 proofs.
    pub window: bool,
    by_length: Vec<usize>,
    /// Propagate the answer with the fewest words first (else the newest in the queue). On by
    /// default: the same search tree, 2.5-3x faster on the benchmark's no-fill proofs.
    pub smallest_first: bool,
    /// The fills found in collect mode: one word per slot (Fill slots; others u32::MAX as WordId).
    pub found: Vec<Vec<WordId>>,
    /// The event record. None (the default) records nothing.
    trace: Option<Box<Trace>>,
    /// Per slot, for the quality-weighted letter order: (first, end, weight) for each run of
    /// candidates with one word-list score. Empty with the weighting off.
    groups: Vec<Vec<(usize, usize, f64)>>,
    /// Branch on the most certain square (`ValueOrder::certain`).
    certain: bool,
    /// Branch on the square with the highest first-moment marginal, over every open square
    /// (`ValueOrder::marginal`).
    marginal: bool,
    /// Marginals from plain counts only (no word weights): a test switch.
    marginal_simple: bool,
    /// The config is in word-list order (`engine::build_config_for_letters`): a word decision
    /// takes the word with the best list score, not the first.
    pub best_word_by_score: bool,
    /// Words counted per answer by the marginals before sampling (0: all; `MARGINAL_CAP`).
    mcap: usize,
    /// Sample masks, level 1.. (`sample_mask`), `sample_nw` blocks per level.
    samples: Vec<u64>,
    sample_nw: usize,
    /// Time `choose` and `apply` (`PUZ_LSTATS`).
    timing: bool,
    /// Supporting word per (slot position, letter), for `support_witnessed`.
    witness: Vec<u32>,
    witnesses: bool,
    /// `narrow_cell_from` skips the answer the letters came from.
    skip_source: bool,
    /// Per slot, each candidate's quality weight for the marginals (empty: all 1; `MARGINAL_BETA`).
    mquality: Vec<Vec<f32>>,
    /// The marginal search's variant (`Flavor::of`).
    flavor: Flavor,
}

/// Sample levels of the capped marginals (level L keeps about 1 word in 2^L).
const SAMPLE_LEVELS: usize = 8;

/// Words per answer the marginals count before they sample (`Search::sample_level`); 0 counts
/// every word. Testing: `PUZ_MCAP`.
const MARGINAL_CAP: usize = 512;

/// Testing: stop after `PUZ_LNODES` nodes (a fixed search tree, to time the work per node).
fn node_cap() -> usize {
    static C: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *C.get_or_init(|| std::env::var("PUZ_LNODES").ok().and_then(|v| v.parse().ok()).unwrap_or(usize::MAX))
}

/// One variant of the marginal search. Variants differ in how they break ties and estimate, so on
/// four threads they search different trees: the time to fill an open grid varies a lot from tree
/// to tree, and the fastest of four is much faster than any one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Flavor {
    /// Count at most about this many words per answer for the marginals (`sample_level`; 0: all).
    cap: usize,
    /// Try the second-best letter first with odds 1/`rp` (0: never).
    rp: u64,
    /// Scale each square's marginal by a random 1 +- noise/2 before picking the square.
    noise: f64,
    /// Rounds of message passing for the marginals (1: one step).
    iters: usize,
}

impl Flavor {
    /// The variant for tight grids that are not open (`autofill::MARGINAL_ARM`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const TIGHT: u8 = 4;

    /// Variant `mix` (`ValueOrder::mix`). Testing: `PUZ_MCAP` and `PUZ_L` keys `rp`, `noise`,
    /// `biter` replace the variant's values.
    pub(crate) fn of(mix: u8) -> Flavor {
        let mut f = match mix {
            0 => Flavor { cap: MARGINAL_CAP, rp: 8, noise: 0.0, iters: 1 },
            1 => Flavor { cap: 0, rp: 0, noise: 0.0, iters: 1 },
            2 => Flavor { cap: MARGINAL_CAP, rp: 0, noise: 0.2, iters: 1 },
            3 => Flavor { cap: MARGINAL_CAP, rp: 0, noise: 0.0, iters: 2 },
            // `TIGHT`: the search as it was before the variants, for tight grids that are not open.
            _ => Flavor { cap: 0, rp: 4, noise: 0.0, iters: 1 },
        };
        if let Some(c) = std::env::var("PUZ_MCAP").ok().and_then(|v| v.parse().ok()) {
            f.cap = c;
        }
        let spec = std::env::var("PUZ_L").unwrap_or_default();
        let has = |k: &str| spec.split(',').any(|kv| kv.split('=').next() == Some(k));
        let t = tune();
        if has("rp") { f.rp = t.rp; }
        if has("noise") { f.noise = t.noise; }
        if has("biter") { f.iters = t.biter; }
        f
    }
}

/// Fixed pseudo-random masks: level L (1..) keeps each bit with odds 2^-L (an AND of L random
/// words), `nw` blocks per level.
fn sample_masks(nw: usize) -> Vec<u64> {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let mut out = Vec::with_capacity((SAMPLE_LEVELS - 1) * nw);
    for lv in 1..SAMPLE_LEVELS {
        for _ in 0..nw {
            let mut m = u64::MAX;
            for _ in 0..lv {
                m &= next();
            }
            out.push(m);
        }
    }
    out
}

fn by_length(cells: &[Cell], slots: &[SlotData]) -> Vec<usize> {
    let mut v: Vec<usize> = (0..cells.len()).collect();
    v.sort_by_key(|&c| std::cmp::Reverse(cells[c].sides.iter().map(|&(s, _)| slots[s].len).sum::<usize>()));
    v
}

fn intersects(a: &[u64], b: &[u64]) -> bool {
    a.iter().zip(b).any(|(x, y)| x & y != 0)
}

fn and_count(a: &[u64], b: &[u64]) -> u64 {
    a.iter().zip(b).map(|(x, y)| (x & y).count_ones() as u64).sum()
}

/// (plain, weighted): the words in both `a` and `b`, and their sum of weights, where `groups`
/// gives a weight to each run of word indexes (first, end, weight).
fn and_count_weighted(a: &[u64], b: &[u64], groups: &[(usize, usize, f64)]) -> (u64, f64) {
    let (mut all, mut sum) = (0u64, 0f64);
    for &(lo, hi, w) in groups {
        let mut n = 0u64;
        let mut i = lo;
        while i < hi {
            let k = i / 64;
            let end = hi.min((k + 1) * 64);
            // Bits i..end of word k.
            let width = end - i;
            let bits = if width == 64 { u64::MAX } else { ((1u64 << width) - 1) << (i % 64) };
            n += (a[k] & b[k] & bits).count_ones() as u64;
            i = end;
        }
        all += n;
        sum += w * n as f64;
    }
    (all, sum)
}

fn bits(mut m: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if m == 0 {
            return None;
        }
        let i = m.trailing_zeros() as usize;
        m &= m - 1;
        Some(i)
    })
}

impl<'a> Search<'a> {
    /// None when the grid is one this search does not take: more than 64 letters in the word list.
    /// With `o.max_shared_substring` set, words that share a longer run of letters with a placed
    /// word leave the other answers too (the word list's dupe index, as in Ingrid).
    pub fn new(cfg: &'a OwnedGridConfig, o: &Options, seed: u64) -> Option<Search<'a>> {
        Self::with_roles(cfg, o, seed, vec![Role::Fill; cfg.slot_configs.len()], &HashMap::new())
    }

    /// A search over part of the grid: `roles` per slot of the config, and an optional branch tier
    /// per square (x, y), lower first. A complete answer that is Wild is checked anyway, so its
    /// word is not repeated.
    pub fn with_roles(cfg: &'a OwnedGridConfig, o: &Options, seed: u64, mut roles: Vec<Role>, tiers: &HashMap<(usize, usize), u8>) -> Option<Search<'a>> {
        let glyphs = cfg.word_list.glyphs.len();
        if glyphs == 0 || glyphs > 64 {
            return None;
        }
        // Slots with the same candidates (blank answers of one length, when the config is in
        // word-list order) share one copy of the candidates, their letter bitsets and their index.
        // Idea from Orca (orca-solver, MIT: one letter index per word length, `dict.rs`
        // `letter_bits`, shared by every slot).
        let mut reps: Vec<&ingrid_core::grid_config::SlotConfig> = vec![];
        let mut group_of: Vec<usize> = Vec::with_capacity(cfg.slot_configs.len());
        {
            let mut seen: HashMap<(usize, u64), Vec<usize>> = HashMap::new();
            for sc in &cfg.slot_configs {
                let opts = &cfg.slot_options[sc.id];
                let h = {
                    use std::hash::{Hash, Hasher};
                    let mut h = rustc_hash::FxHasher::default();
                    opts.hash(&mut h);
                    h.finish()
                };
                let same = seen.entry((sc.length, h)).or_default();
                let g = match same.iter().find(|&&g| cfg.slot_options[reps[g].id] == *opts) {
                    Some(&g) => g,
                    None => {
                        reps.push(sc);
                        same.push(reps.len() - 1);
                        reps.len() - 1
                    }
                };
                group_of.push(g);
            }
        }
        // Each distinct slot's candidates and letter bitsets, on their own (on several threads for
        // a big grid); then the bitsets go into `masks` in slot order.
        let one = |sc: &&ingrid_core::grid_config::SlotConfig| {
            let mut words = cfg.slot_options[sc.id].clone();
            if o.value_order.beta > 0.0 {
                // Best score first (stable: the config's order within a score), so each score's
                // words are one run of indexes for the weighted counts.
                let list = &cfg.word_list.words[sc.length];
                words.sort_by_key(|&w| std::cmp::Reverse(list[w].score));
            }
            let n = words.len();
            let nw = n.div_ceil(64).max(1);
            // One pass over the words (each word's letters read once), into one bitset per
            // (position, letter).
            let mut by_cell: Vec<u64> = vec![0; sc.length * glyphs * nw];
            let table = cfg.word_list.packed_glyphs(sc.length).expect("64 glyphs or fewer");
            let len = sc.length;
            for (i, &w) in words.iter().enumerate() {
                let (k, bit) = (i / 64, 1u64 << (i % 64));
                for (pos, &g) in table[w * len..(w + 1) * len].iter().enumerate() {
                    by_cell[(pos * glyphs + g as usize) * nw + k] |= bit;
                }
            }
            let index = WordIndex::new(&words, cfg.word_list.words[sc.length].len());
            (Arc::new(words), nw, by_cell, Arc::new(index))
        };
        let big = reps.iter().map(|sc| cfg.slot_options[sc.id].len()).sum::<usize>() >= 200_000;
        let built: Vec<_> = if big && !ingrid_core::util::startup_off("par_letters") { crate::par::queue(&reps, one) } else { reps.iter().map(one).collect() };
        let mut masks: Vec<u64> = vec![];
        let mut slots: Vec<SlotData> = vec![];
        let mut dom_len = 0;
        let mut wit_off = 0;
        // Per distinct slot: its candidates, index and offsets into `masks`, once they are in.
        let mut shared: Vec<Option<(Arc<Vec<WordId>>, Arc<WordIndex>, Vec<u32>)>> = vec![None; reps.len()];
        for (sc, &g) in cfg.slot_configs.iter().zip(&group_of) {
            let (_, nw, by_cell, _) = &built[g];
            let nw = *nw;
            if shared[g].is_none() {
                // The letters that occur go into `masks`.
                let mut slot_masks = vec![NONE; sc.length * glyphs];
                for pc in 0..sc.length * glyphs {
                    let m = &by_cell[pc * nw..(pc + 1) * nw];
                    if m.iter().any(|&x| x != 0) {
                        slot_masks[pc] = masks.len() as u32;
                        masks.extend_from_slice(m);
                    }
                }
                shared[g] = Some((built[g].0.clone(), built[g].3.clone(), slot_masks));
            }
            let (words, index, slot_masks) = shared[g].clone().unwrap();
            let fixed = sc.complete_fill(&cfg.fill, cfg.width).is_some();
            if fixed && roles[sc.id] == Role::Wild {
                roles[sc.id] = Role::Check;
            }
            slots.push(SlotData { len: sc.length, words, nw, dom_off: dom_len, masks: slot_masks, cells: vec![None; sc.length], fixed, index, wit_off });
            dom_len += nw;
            wit_off += sc.length;
        }
        let mut cells: Vec<Cell> = vec![];
        let mut tier: Vec<u8> = vec![];
        for sc in &cfg.slot_configs {
            let coords = sc.cell_coords();
            for (pos, c) in sc.crossings.iter().enumerate() {
                let Some(c) = c else { continue };
                // A crossing with an ignored answer is an unchecked square here.
                if c.other_slot_id < sc.id || roles[sc.id] == Role::Wild || roles[c.other_slot_id] == Role::Wild {
                    continue;
                }
                let id = cells.len();
                tier.push(tiers.get(&coords[pos]).copied().unwrap_or(0));
                cells.push(Cell { sides: [(sc.id, pos), (c.other_slot_id, c.other_slot_cell)], crossing_id: c.crossing_id });
                slots[sc.id].cells[pos] = Some(id);
                slots[c.other_slot_id].cells[c.other_slot_cell] = Some(id);
            }
        }
        // Runs of one score per slot, for the quality-weighted letter order.
        let beta = o.value_order.beta;
        let groups: Vec<Vec<(usize, usize, f64)>> = slots
            .iter()
            .map(|sd| {
                let mut g: Vec<(usize, usize, f64)> = vec![];
                if beta <= 0.0 {
                    return g;
                }
                let list = &cfg.word_list.words[sd.len];
                let mut start = 0;
                for i in 1..=sd.words.len() {
                    if i == sd.words.len() || list[sd.words[i]].score != list[sd.words[start]].score {
                        g.push((start, i, f64::from(quality_weight(list[sd.words[start]].score, beta))));
                        start = i;
                    }
                }
                g
            })
            .collect();
        let mut dom = vec![0u64; dom_len];
        let mut count = vec![0; slots.len()];
        for (s, sd) in slots.iter().enumerate() {
            let n = sd.words.len();
            for i in 0..n {
                dom[sd.dom_off + i / 64] |= 1 << (i % 64);
            }
            count[s] = n;
        }
        let mut open_by_len: HashMap<usize, Vec<usize>> = HashMap::new();
        for (s, sd) in slots.iter().enumerate() {
            if !sd.fixed && roles[s] != Role::Wild {
                open_by_len.entry(sd.len).or_default().push(s);
            }
        }
        let all = if glyphs == 64 { u64::MAX } else { (1u64 << glyphs) - 1 };
        let n_slots = slots.len();
        let n_cells = cells.len();
        let order = by_length(&cells, &slots);
        let tabs = slots.iter().map(|sd| cfg.word_list.packed_glyphs(sd.len).expect("64 glyphs or fewer")).collect();
        let sample_nw = slots.iter().map(|sd| sd.nw).max().unwrap_or(1);
        let mb = tune().mbeta;
        let mquality: Vec<Vec<f32>> = if o.value_order.marginal && mb > 0.0 {
            slots.iter().map(|sd| sd.words.iter().map(|&w| quality_weight(cfg.word_list.words[sd.len][w].score, mb)).collect()).collect()
        } else {
            vec![]
        };
        let flavor = Flavor::of(o.value_order.mix);
        let samples = if o.value_order.marginal && flavor.cap > 0 { sample_masks(sample_nw) } else { vec![u64::MAX; (SAMPLE_LEVELS - 1) * sample_nw] };
        Some(Search {
            cfg,
            glyphs,
            tabs,
            slots,
            cells,
            masks,
            open_by_len,
            substrings: o.max_shared_substring.is_some(),
            st: State { dom, count, letters: vec![all; n_cells], committed: vec![false; n_slots] },
            trail: vec![],
            saved: vec![u64::MAX; n_slots],
            scope: 0,
            next_scope: 1,
            queue: vec![],
            in_queue: vec![false; n_slots],
            rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03,
            stats: Stats::default(),
            wipeouts: vec![0.0; cfg.crossing_count],
            role: roles,
            tiers: tier.iter().any(|&t| t != 0),
            tier,
            collect: None,
            found: vec![],
            window: tune().window,
            by_length: order,
            smallest_first: true,
            trace: None,
            groups,
            certain: o.value_order.certain,
            marginal: o.value_order.marginal,
            marginal_simple: std::env::var_os("PUZ_MARGINAL_SIMPLE").is_some(),
            best_word_by_score: false,
            mcap: flavor.cap,
            flavor,
            samples,
            sample_nw,
            timing: std::env::var_os("PUZ_LSTATS").is_some(),
            witness: vec![NONE; wit_off * glyphs],
            witnesses: !crate::letters::tune().nowit,
            skip_source: !crate::letters::tune().noskip,
            mquality,
        })
    }

    /// Record events from here on (the first [`TRACE_CAP`]). `p` gives the answers their names.
    fn start_trace(&mut self, p: &Puzzle) {
        let numbers: HashMap<String, usize> = p.slots().into_iter().map(|s| (s.key, s.number)).collect();
        let labels = (0..self.slots.len())
            .map(|s| {
                let key = engine::slot_key(self.cfg, s);
                format!("{}{}", numbers.get(&key).copied().unwrap_or(0), if key.ends_with("across") { "A" } else { "D" })
            })
            .collect();
        self.trace = Some(Box::new(Trace { labels, base: p.grid.iter().map(|r| r.chars().collect()).collect(), ..Default::default() }));
    }

    /// The first dead end of a step, for the trace. Nothing when the trace is off.
    fn note_dead(&mut self, answer: bool, id: usize) {
        if let Some(t) = &mut self.trace {
            t.dead.get_or_insert((answer, id));
        }
    }

    /// With the trace on: the word counts now, to compare after a step.
    fn trace_counts(&mut self) -> Option<Vec<usize>> {
        let t = self.trace.as_mut()?;
        t.dead = None;
        Some(self.st.count.clone())
    }

    fn glyph(&self, g: usize) -> String {
        self.cfg.word_list.glyphs[g].to_uppercase().collect()
    }

    fn square_name(&self, cell: usize) -> String {
        let (s, pos) = self.cells[cell].sides[0];
        let (x, y) = self.cfg.slot_configs[s].cell_coords()[pos];
        format!("r{}c{}", y + 1, x + 1)
    }

    /// The grid so far: given letters, each answer that is down to one word, and each crossing
    /// square that is down to one letter.
    fn trace_grid(&self) -> Vec<String> {
        let Some(t) = &self.trace else { return vec![] };
        let mut g = t.base.clone();
        for (s, sd) in self.slots.iter().enumerate() {
            if self.role[s] == Role::Wild {
                continue;
            }
            let coords = self.cfg.slot_configs[s].cell_coords();
            let word = (self.st.count[s] == 1).then(|| &self.cfg.word_list.words[sd.len][sd.words[self.first(s)]].glyphs);
            for (pos, &(x, y)) in coords.iter().enumerate() {
                let one = |m: u64| (m.count_ones() == 1).then(|| m.trailing_zeros() as usize);
                let glyph = word.map(|w| w[pos] as usize).or_else(|| sd.cells[pos].and_then(|c| one(self.st.letters[c])));
                if let Some(ch) = glyph.and_then(|gl| self.glyph(gl).chars().next()) {
                    g[y][x] = ch;
                }
            }
        }
        g.into_iter().map(|r| r.into_iter().collect()).collect()
    }

    /// The letters the search holds now in the answers it fills (for `watch`): each answer down
    /// to one word, and each crossing square down to one letter.
    fn held(&self) -> crate::watch::Squares {
        let mut out = vec![];
        for (s, sd) in self.slots.iter().enumerate() {
            if self.role[s] != Role::Fill {
                continue;
            }
            let word = (self.st.count[s] == 1).then(|| &self.cfg.word_list.words[sd.len][sd.words[self.first(s)]].glyphs);
            for (pos, &(x, y)) in self.cfg.slot_configs[s].cell_coords().iter().enumerate() {
                let one = |m: u64| (m.count_ones() == 1).then(|| m.trailing_zeros() as usize);
                let glyph = word.map(|w| w[pos] as usize).or_else(|| sd.cells[pos].and_then(|c| one(self.st.letters[c])));
                if let Some(ch) = glyph.and_then(|gl| self.glyph(gl).chars().next()) {
                    out.push((x, y, ch));
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Record what a step changed since `before` (from [`Self::trace_counts`]).
    fn trace_result(&mut self, before: Option<Vec<usize>>, start: bool) {
        let Some(before) = before else { return };
        let labels = &self.trace.as_ref().unwrap().labels;
        let changes: Vec<Change> = (0..self.slots.len())
            .filter(|&s| self.role[s] != Role::Wild && before[s] != self.st.count[s])
            .map(|s| Change { answer: labels[s].clone(), before: before[s], after: self.st.count[s] })
            .collect();
        let dead = self.trace.as_ref().unwrap().dead.map(|(answer, id)| if answer { Dead::Answer(labels[id].clone()) } else { Dead::Square(self.square_name(id)) });
        let grid = dead.is_none().then(|| self.trace_grid());
        let e = if start { Event::Start { changes, dead, grid } } else { Event::Propagate { changes, dead, grid } };
        self.trace.as_mut().unwrap().push(e);
    }

    /// (variable, value) of a decision, as the trace names them.
    fn trace_names(&self, d: Decision) -> (String, String) {
        match d {
            Decision::Letter { cell, glyph } => (self.square_name(cell), self.glyph(glyph)),
            Decision::Word { slot, idx } => {
                let sd = &self.slots[slot];
                (self.trace.as_ref().map(|t| t.labels[slot].clone()).unwrap_or_default(), self.cfg.word_list.words[sd.len][sd.words[idx]].normalized_string.to_uppercase())
            }
        }
    }

    /// Record the variable chosen and the value tried first.
    fn trace_choice(&mut self, d: Decision) {
        let Some(t) = &self.trace else { return };
        let now = |s: usize| Change { answer: t.labels[s].clone(), before: self.st.count[s], after: self.st.count[s] };
        let (variable, value) = self.trace_names(d);
        let (values, options, answers) = match d {
            Decision::Letter { cell, .. } => {
                let m = self.st.letters[cell];
                let mut letters: Vec<String> = bits(m).map(|g| self.glyph(g)).collect();
                letters.sort();
                (m.count_ones() as usize, letters.join(" "), self.cells[cell].sides.iter().map(|&(s, _)| now(s)).collect())
            }
            Decision::Word { slot, .. } => (self.st.count[slot], String::new(), vec![now(slot)]),
        };
        let t = self.trace.as_mut().unwrap();
        t.push(Event::Choose { variable: variable.clone(), values, options, answers });
        t.push(Event::Try { variable, value });
    }

    /// Record the last event, past the cap too.
    fn trace_end(&mut self, e: Event) {
        if let Some(t) = &mut self.trace {
            t.events.push(e);
        }
    }

    fn rand(&mut self) -> u64 {
        // splitmix64
        self.rng = self.rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn mask(&self, slot: usize, pos: usize, glyph: usize) -> Option<&[u64]> {
        let sd = &self.slots[slot];
        let off = sd.masks[pos * self.glyphs + glyph];
        (off != NONE).then(|| &self.masks[off as usize..off as usize + sd.nw])
    }

    fn dom(&self, slot: usize) -> &[u64] {
        let sd = &self.slots[slot];
        &self.st.dom[sd.dom_off..sd.dom_off + sd.nw]
    }

    fn save_dom(&mut self, slot: usize) {
        if self.saved[slot] != self.scope {
            self.saved[slot] = self.scope;
            let words = self.dom(slot).to_vec();
            self.trail.push(Undo::Dom { slot, words, count: self.st.count[slot] });
        }
    }

    fn push(&mut self, slot: usize) {
        if !self.in_queue[slot] {
            self.in_queue[slot] = true;
            self.queue.push(slot);
        }
    }

    /// Remove the words of `slot` that have `glyph` at `pos`. Err on an empty domain.
    fn remove_letter(&mut self, slot: usize, pos: usize, glyph: usize) -> Result<(), ()> {
        let sd = &self.slots[slot];
        let off = sd.masks[pos * self.glyphs + glyph];
        if off == NONE {
            return Ok(());
        }
        let (off, nw, d) = (off as usize, sd.nw, sd.dom_off);
        if !intersects(&self.st.dom[d..d + nw], &self.masks[off..off + nw]) {
            return Ok(());
        }
        self.save_dom(slot);
        let mut c = 0;
        for i in 0..nw {
            self.st.dom[d + i] &= !self.masks[off + i];
            c += self.st.dom[d + i].count_ones() as usize;
        }
        self.st.count[slot] = c;
        self.push(slot);
        if c == 0 {
            self.note_dead(true, slot);
            Err(())
        } else {
            Ok(())
        }
    }

    fn remove_word(&mut self, slot: usize, idx: usize) -> Result<(), ()> {
        let d = self.slots[slot].dom_off;
        if self.st.dom[d + idx / 64] & (1 << (idx % 64)) == 0 {
            return Ok(());
        }
        self.save_dom(slot);
        self.st.dom[d + idx / 64] &= !(1 << (idx % 64));
        self.st.count[slot] -= 1;
        self.push(slot);
        if self.st.count[slot] == 0 {
            self.note_dead(true, slot);
            Err(())
        } else {
            Ok(())
        }
    }

    fn keep_only_word(&mut self, slot: usize, idx: usize) -> Result<(), ()> {
        let (d, nw) = (self.slots[slot].dom_off, self.slots[slot].nw);
        if self.st.dom[d + idx / 64] & (1 << (idx % 64)) == 0 {
            return Err(());
        }
        if self.st.count[slot] == 1 {
            return Ok(());
        }
        self.save_dom(slot);
        for i in 0..nw {
            self.st.dom[d + i] = 0;
        }
        self.st.dom[d + idx / 64] = 1 << (idx % 64);
        self.st.count[slot] = 1;
        self.push(slot);
        Ok(())
    }

    /// Narrow a square's letters to `keep`, and drop the words with other letters there from both
    /// answers.
    fn narrow_cell(&mut self, cell: usize, keep: u64) -> Result<(), ()> {
        self.narrow_cell_from(cell, keep, usize::MAX)
    }

    /// `narrow_cell`, where answer `from` (whose words gave `keep`) already has only letters of
    /// `keep` there, so only the crossing answer is narrowed.
    fn narrow_cell_from(&mut self, cell: usize, keep: u64, from: usize) -> Result<(), ()> {
        let cur = self.st.letters[cell];
        let new = cur & keep;
        if new == cur {
            return Ok(());
        }
        self.trail.push(Undo::Letters { cell, old: cur });
        self.st.letters[cell] = new;
        if new == 0 {
            self.note_dead(false, cell);
            return Err(());
        }
        let sides = self.cells[cell].sides;
        for &(s, p) in &sides {
            if s != from || !self.skip_source {
                self.narrow_side(s, p, cur, new)?;
            }
        }
        Ok(())
    }

    /// The letter of `slot`'s candidate `idx` at `pos`.
    fn letter(&self, slot: usize, idx: usize, pos: usize) -> usize {
        let len = self.slots[slot].len;
        self.tabs[slot][self.slots[slot].words[idx] as usize * len + pos] as usize
    }

    /// Whether one pass over `slot`'s words left is cheaper than `per` passes over its bitset.
    fn few(&self, slot: usize, per: u32) -> bool {
        let nw = self.slots[slot].nw;
        nw + 4 * self.st.count[slot] < per as usize * nw
    }

    /// Call `f` with each candidate index still in `slot`'s domain; stop when it returns false.
    fn each_word(&self, slot: usize, mut f: impl FnMut(usize) -> bool) {
        for (k, &w) in self.dom(slot).iter().enumerate() {
            let mut m = w;
            while m != 0 {
                if !f(k * 64 + m.trailing_zeros() as usize) {
                    return;
                }
                m &= m - 1;
            }
        }
    }

    /// Drop `slot`'s words whose letter at `pos` was in `cur` but is not in `new`. The same result
    /// as `remove_letter` for each dropped letter, by the cheapest way: one pass over the words
    /// left, the bitsets of the letters kept, or those of the letters dropped.
    fn narrow_side(&mut self, slot: usize, pos: usize, cur: u64, new: u64) -> Result<(), ()> {
        let gone = cur & !new;
        let (n_gone, n_new) = (gone.count_ones(), new.count_ones());
        if self.few(slot, n_gone.min(n_new)) {
            let mut drop: Vec<usize> = vec![];
            self.each_word(slot, |i| {
                if gone >> self.letter(slot, i, pos) & 1 == 1 {
                    drop.push(i);
                }
                true
            });
            if drop.is_empty() {
                return Ok(());
            }
            self.save_dom(slot);
            let d = self.slots[slot].dom_off;
            for &i in &drop {
                self.st.dom[d + i / 64] &= !(1u64 << (i % 64));
            }
            self.st.count[slot] -= drop.len();
            self.push(slot);
            if self.st.count[slot] == 0 {
                self.note_dead(true, slot);
                return Err(());
            }
            return Ok(());
        }
        if n_new < n_gone {
            // Keep the words with a letter of `new` there (every word left has a letter of `cur`
            // at each of its squares).
            let (d, nw) = (self.slots[slot].dom_off, self.slots[slot].nw);
            let mut keep = vec![0u64; nw];
            for g in bits(new) {
                if let Some(m) = self.mask(slot, pos, g) {
                    keep.iter_mut().zip(m).for_each(|(k, x)| *k |= x);
                }
            }
            if self.st.dom[d..d + nw].iter().zip(&keep).all(|(x, k)| x & !k == 0) {
                return Ok(());
            }
            self.save_dom(slot);
            let mut c = 0;
            for i in 0..nw {
                self.st.dom[d + i] &= keep[i];
                c += self.st.dom[d + i].count_ones() as usize;
            }
            self.st.count[slot] = c;
            self.push(slot);
            if c == 0 {
                self.note_dead(true, slot);
                return Err(());
            }
            return Ok(());
        }
        for g in bits(gone) {
            self.remove_letter(slot, pos, g)?;
        }
        Ok(())
    }

    /// Letters `slot` still has at `pos`, among `among`.
    fn support(&mut self, slot: usize, pos: usize, among: u64) -> u64 {
        if self.few(slot, among.count_ones()) {
            let mut sup = 0u64;
            self.each_word(slot, |i| {
                sup |= 1 << self.letter(slot, i, pos);
                sup & among != among
            });
            return sup & among;
        }
        if self.witnesses {
            return self.support_witnessed(slot, pos, among);
        }
        let dom = self.dom(slot);
        let mut sup = 0;
        for g in bits(among) {
            if self.mask(slot, pos, g).is_some_and(|m| intersects(dom, m)) {
                sup |= 1 << g;
            }
        }
        sup
    }

    /// `support` through cached witnesses: for each (slot, position, letter) the last word found
    /// with that letter there. A witness still in the domain proves the letter at once; else the
    /// bitsets are searched for a new one. Witnesses are never undone: each is checked on use.
    fn support_witnessed(&mut self, slot: usize, pos: usize, among: u64) -> u64 {
        let (d, nw) = (self.slots[slot].dom_off, self.slots[slot].nw);
        let base = (self.slots[slot].wit_off + pos) * self.glyphs;
        let mut sup = 0;
        for g in bits(among) {
            let w = self.witness[base + g];
            if w != NONE && self.st.dom[d + w as usize / 64] >> (w % 64) & 1 == 1 {
                sup |= 1 << g;
                continue;
            }
            let off = self.slots[slot].masks[pos * self.glyphs + g];
            if off == NONE {
                continue;
            }
            let off = off as usize;
            for k in 0..nw {
                let x = self.st.dom[d + k] & self.masks[off + k];
                if x != 0 {
                    self.witness[base + g] = (k * 64) as u32 + x.trailing_zeros();
                    sup |= 1 << g;
                    break;
                }
            }
        }
        sup
    }

    /// Run the queue to a fixed point. Err on a dead end (recorded in `wipeouts`).
    fn propagate(&mut self) -> Result<(), ()> {
        while !self.queue.is_empty() {
            let s = if self.smallest_first {
                let i = (0..self.queue.len()).min_by_key(|&i| self.st.count[self.queue[i]]).unwrap();
                self.queue.swap_remove(i)
            } else {
                self.queue.pop().unwrap()
            };
            self.in_queue[s] = false;
            if self.st.count[s] == 0 {
                self.fail_slot(s);
                return Err(());
            }
            if self.st.count[s] == 1 && !self.st.committed[s] {
                self.trail.push(Undo::Committed { slot: s });
                self.st.committed[s] = true;
                let idx = self.first(s);
                let w = self.slots[s].words[idx];
                let len = self.slots[s].len;
                // Words that repeat this one: the same word, and with a shared-substring rule
                // every word (any length) that shares too long a run of letters with it.
                let dupes: Vec<(usize, Vec<WordId>)> = if self.substrings {
                    self.cfg.word_list.dupe_index.get_dupes_by_length((len, w)).into_iter().map(|(l, set)| (l, set.into_iter().collect())).collect()
                } else {
                    vec![(len, vec![w])]
                };
                for (l, ids) in dupes {
                    let others: Vec<usize> = self.open_by_len.get(&l).cloned().unwrap_or_default();
                    for t in others {
                        if t == s {
                            continue;
                        }
                        for wid in &ids {
                            if let Some(j) = self.slots[t].index.get(*wid)
                                && self.remove_word(t, j as usize).is_err()
                            {
                                self.fail_slot(t);
                                return Err(());
                            }
                        }
                    }
                }
            }
            // With few words left, one pass finds the letters at every square. A square narrowed
            // here can shrink this answer's words, and then the answer is queued again: the same
            // fixed point.
            let len = self.slots[s].len;
            let all_sup = (len <= 32 && self.few(s, len as u32)).then(|| {
                let mut sup = [0u64; 32];
                let tab = self.tabs[s];
                let words = &self.slots[s].words;
                self.each_word(s, |i| {
                    let w = &tab[words[i] as usize * len..(words[i] as usize + 1) * len];
                    for (p, &g) in w.iter().enumerate() {
                        sup[p] |= 1 << g;
                    }
                    true
                });
                sup
            });
            for pos in 0..len {
                let Some(c) = self.slots[s].cells[pos] else { continue };
                let cur = self.st.letters[c];
                let sup = match &all_sup {
                    Some(a) => a[pos] & cur,
                    None => self.support(s, pos, cur),
                };
                if sup == cur {
                    continue;
                }
                if self.narrow_cell_from(c, sup, s).is_err() {
                    self.wipeouts[self.cells[c].crossing_id] += 1.0;
                    return Err(());
                }
            }
        }
        Ok(())
    }

    fn fail_slot(&mut self, s: usize) {
        self.note_dead(true, s);
        for c in self.slots[s].cells.iter().flatten() {
            self.wipeouts[self.cells[*c].crossing_id] += 1.0 / self.slots[s].len as f32;
        }
    }

    fn clear_queue(&mut self) {
        for s in self.queue.drain(..) {
            self.in_queue[s] = false;
        }
    }

    /// The best word left in `slot`: the first (in a config sorted for the search), or with
    /// `best_word_by_score` (a config in word-list order) the first with the highest list score.
    fn best_word(&self, slot: usize) -> usize {
        if !self.best_word_by_score {
            return self.first(slot);
        }
        let sd = &self.slots[slot];
        let list = &self.cfg.word_list.words[sd.len];
        let mut best: Option<(u16, usize)> = None;
        self.each_word(slot, |i| {
            let sc = list[sd.words[i]].score;
            if best.is_none_or(|(b, _)| sc > b) {
                best = Some((sc, i));
            }
            true
        });
        best.map_or(0, |(_, i)| i)
    }

    fn first(&self, slot: usize) -> usize {
        let dom = self.dom(slot);
        for (i, &w) in dom.iter().enumerate() {
            if w != 0 {
                return i * 64 + w.trailing_zeros() as usize;
            }
        }
        0
    }

    fn undo_to(&mut self, mark: usize) {
        while self.trail.len() > mark {
            match self.trail.pop().unwrap() {
                Undo::Dom { slot, words, count } => {
                    let d = self.slots[slot].dom_off;
                    self.st.dom[d..d + words.len()].copy_from_slice(&words);
                    self.st.count[slot] = count;
                }
                Undo::Letters { cell, old } => self.st.letters[cell] = old,
                Undo::Committed { slot } => self.st.committed[slot] = false,
            }
        }
    }

    fn apply(&mut self, d: Decision, positive: bool) -> Result<(), ()> {
        self.clear_queue();
        let r = match (d, positive) {
            (Decision::Letter { cell, glyph }, true) => self.narrow_cell(cell, 1 << glyph),
            (Decision::Letter { cell, glyph }, false) => self.narrow_cell(cell, !(1u64 << glyph)),
            (Decision::Word { slot, idx }, true) => self.keep_only_word(slot, idx),
            (Decision::Word { slot, idx }, false) => self.remove_word(slot, idx),
        };
        if r.is_err() {
            if let Decision::Letter { cell, .. } = d {
                self.wipeouts[self.cells[cell].crossing_id] += 1.0;
            }
            return Err(());
        }
        self.propagate()
    }

    /// Where to branch next; None when every answer has one word (a fill).
    fn choose(&mut self) -> Option<Decision> {
        // Answers with the fewest words left first; their open squares are the candidates.
        let mut order: Vec<usize> = (0..self.slots.len()).filter(|&s| self.role[s] == Role::Fill && self.st.count[s] > 1).collect();
        if order.is_empty() {
            return None;
        }
        order.sort_by_key(|&s| self.st.count[s]);
        // With tiers, only squares of the lowest open tier.
        let open = |c: usize| self.st.letters[c].count_ones() > 1;
        let low = if self.tiers {
            order.iter().flat_map(|&s| self.slots[s].cells.iter().flatten()).filter(|&&c| open(c)).map(|&c| self.tier[c]).min().unwrap_or(0)
        } else {
            0
        };
        if self.marginal {
            if let Some(d) = self.choose_marginal(low) {
                return Some(d);
            }
            // Only unchecked squares are open: take the best word left in the tightest answer.
            let slot = order[0];
            return Some(Decision::Word { slot, idx: self.best_word(slot) });
        }
        let mut cand: Vec<usize> = vec![];
        if self.window {
            let fill = |c: usize| self.cells[c].sides.iter().any(|&(s, _)| self.role[s] == Role::Fill);
            cand = self.by_length.iter().copied().filter(|&c| open(c) && self.tier[c] == low && fill(c)).take(tune().cand).collect();
        }
        for &s in if self.window { &[][..] } else { &order[..] } {
            for c in self.slots[s].cells.iter().flatten() {
                if open(*c) && self.tier[*c] == low && !cand.contains(c) {
                    cand.push(*c);
                }
            }
            if cand.len() >= tune().cand {
                break;
            }
        }
        if cand.is_empty() {
            // Only unchecked squares are open: take the best word left in the tightest answer.
            let slot = order[0];
            return Some(Decision::Word { slot, idx: self.best_word(slot) });
        }
        // Smallest sum over letters of across x down words; then its letters by product, largest
        // first. The letter order uses the quality-weighted counts (`weighted`); the square choice
        // uses plain counts (the research search tested weighting only for the letter order).
        // With `certain`: the square whose best letter has the largest share of its weighted sum.
        let tn = tune();
        let mut best: Option<(f64, usize, Vec<(f64, usize)>)> = None;
        for &c in &cand {
            let [(a, pa), (b, pb)] = self.cells[c].sides;
            let mut sum = 0u64;
            let (mut wsum, mut wmax) = (0f64, 0f64);
            let mut per: Vec<(f64, usize)> = vec![];
            let among = self.st.letters[c];
            let (ka, kb) = (self.letter_counts(a, pa, among), self.letter_counts(b, pb, among));
            for g in bits(among) {
                let ((ca, wa), (cb, wb)) = (ka[g], kb[g]);
                sum += ca * cb;
                let w = wa * wb;
                wsum += w;
                wmax = wmax.max(w);
                per.push((w, g));
            }
            // Lower key first: the plain sum, or minus the best letter's share.
            let mut key = if self.certain { if wsum > 0.0 { -wmax / wsum } else { 0.0 } } else { sum as f64 };
            if tn.wdeg {
                key /= 1.0 + self.wipeouts[self.cells[c].crossing_id] as f64;
            }
            let n = per.len();
            if best.as_ref().is_none_or(|(s, _, bp)| key < *s || (tn.viable && key == *s && n < bp.len())) {
                best = Some((key, c, per));
            }
        }
        let (_, cell, mut per) = best.unwrap();
        per.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
        // A little randomness: sometimes the second-best letter first.
        let pick = if tune().rand && per.len() > 1 && self.rand() % 4 == 0 { 1 } else { 0 };
        Some(Decision::Letter { cell, glyph: per[pick].1 })
    }

    /// `ValueOrder::marginal`: of every open square of tier `low` with an answer to fill, the one
    /// whose best letter has the highest marginal (its across x down product over the square's
    /// sum of products); ties go to the square with fewer fills. Its letters in marginal order,
    /// with the same small randomness as `choose`. None when no checked square is open.
    fn choose_marginal(&mut self, low: u8) -> Option<Decision> {
        if !self.marginal_simple {
            return self.choose_marginal_words(low);
        }
        // (best marginal, plain sum, square, letters by weight)
        let mut best: Option<(f64, u64, usize, Vec<(f64, usize)>)> = None;
        let mut per: Vec<(f64, usize)> = Vec::with_capacity(self.glyphs);
        for c in 0..self.cells.len() {
            let letters = self.st.letters[c];
            if letters.count_ones() <= 1 || self.tier[c] != low {
                continue;
            }
            let [(a, pa), (b, pb)] = self.cells[c].sides;
            if self.role[a] != Role::Fill && self.role[b] != Role::Fill {
                continue;
            }
            per.clear();
            let (mut sum, mut wsum, mut wmax) = (0u64, 0f64, 0f64);
            let (ka, kb) = (self.letter_counts(a, pa, letters), self.letter_counts(b, pb, letters));
            for g in bits(letters) {
                let (ca, wa) = ka[g];
                if ca == 0 {
                    continue;
                }
                let (cb, wb) = kb[g];
                sum += ca * cb;
                let w = wa * wb;
                wsum += w;
                wmax = wmax.max(w);
                per.push((w, g));
            }
            if per.is_empty() || wsum <= 0.0 {
                continue;
            }
            let m = wmax / wsum;
            if best.as_ref().is_none_or(|(bm, bs, _, _)| m > *bm || (m == *bm && sum < *bs)) {
                best = Some((m, sum, c, per.clone()));
            }
        }
        let (_, _, cell, mut per) = best?;
        per.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
        let pick = if tune().rand && per.len() > 1 && self.rand() % 4 == 0 { 1 } else { 0 };
        Some(Decision::Letter { cell, glyph: per[pick].1 })
    }

    /// `choose_marginal` with word weights (one step of belief propagation): each word of an
    /// answer counts by how likely its letters are at the squares it crosses, where a square's
    /// letter odds are the crossing answer's letter distribution there. A letter's marginal at a
    /// square is (weighted across words with it, leaving out the square's own factor) x (the same
    /// for down), over the square's sum.
    fn choose_marginal_words(&mut self, low: u8) -> Option<Decision> {
        let gl = self.glyphs;
        let nc = self.cells.len();
        // q[(c * 2 + side) * gl + g]: share of side `side`'s words at square c with letter g.
        let mut q = vec![0f64; nc * 2 * gl];
        // With a sample cap, an answer with many words counts only a fixed pseudo-random part of
        // them (`sample_level`): the shares and the marginal ratios are estimates, at a fraction
        // of the cost.
        let capped = self.mcap > 0;
        if capped {
            let mut cnt = vec![0u32; 32 * gl];
            for s in 0..self.slots.len() {
                if self.role[s] == Role::Wild || self.st.count[s] == 0 {
                    continue;
                }
                let len = self.slots[s].len;
                if len > 32 || self.slots[s].cells.iter().all(|c| c.is_none()) {
                    continue;
                }
                cnt[..len * gl].iter_mut().for_each(|v| *v = 0);
                let lv = self.sample_level(s);
                let tab = self.tabs[s];
                let words = &self.slots[s].words;
                let d = self.slots[s].dom_off;
                let mut n = 0u32;
                for k in 0..self.slots[s].nw {
                    let mut m = self.st.dom[d + k] & self.sample_mask(lv, k);
                    while m != 0 {
                        let i = k * 64 + m.trailing_zeros() as usize;
                        m &= m - 1;
                        let w = words[i];
                        for (pos, &g) in tab[w * len..(w + 1) * len].iter().enumerate() {
                            cnt[pos * gl + g as usize] += 1;
                        }
                        n += 1;
                    }
                }
                if n == 0 {
                    continue;
                }
                for pos in 0..len {
                    let Some(c) = self.slots[s].cells[pos] else { continue };
                    let side = if self.cells[c].sides[0] == (s, pos) { 0 } else { 1 };
                    for g in bits(self.st.letters[c]) {
                        q[(c * 2 + side) * gl + g] = f64::from(cnt[pos * gl + g]) / f64::from(n);
                    }
                }
            }
        } else {
            for c in 0..nc {
                let letters = self.st.letters[c];
                for side in 0..2 {
                    let (s, pos) = self.cells[c].sides[side];
                    let n = self.st.count[s] as f64;
                    if n == 0.0 {
                        continue;
                    }
                    for g in bits(letters) {
                        let k = self.mask(s, pos, g).map_or(0, |m| and_count(self.dom(s), m));
                        q[(c * 2 + side) * gl + g] = k as f64 / n;
                    }
                }
            }
        }
        // sums[c * 2 + side][g]: weighted words of that side with letter g at c.
        let mut sums = vec![0f64; nc * 2 * gl];
        let iters = self.flavor.iters.max(1);
        for it in 0..iters {
        if it > 0 {
            // One more round of belief propagation: each side's message to a square (its weighted
            // words by letter there, without the square's own factor), normalized, is the new q.
            let mut nq = vec![0f64; nc * 2 * gl];
            for c in 0..nc {
                for side in 0..2 {
                    let (a, b) = ((c * 2 + side) * gl, (c * 2 + 1 - side) * gl);
                    let mut tot = 0f64;
                    for g in bits(self.st.letters[c]) {
                        let v = if q[b + g] > 0.0 { sums[a + g] / q[b + g] } else { 0.0 };
                        nq[a + g] = v;
                        tot += v;
                    }
                    if tot > 0.0 {
                        for g in bits(self.st.letters[c]) {
                            nq[a + g] /= tot;
                        }
                    }
                }
            }
            q = nq;
            sums.iter_mut().for_each(|v| *v = 0.0);
        }
        for s in 0..self.slots.len() {
            if self.role[s] == Role::Wild || self.st.count[s] == 0 {
                continue;
            }
            let len = self.slots[s].len;
            let cells: Vec<Option<(usize, usize, usize)>> = (0..len)
                .map(|pos| {
                    self.slots[s].cells[pos].map(|c| {
                        let side = if self.cells[c].sides[0] == (s, pos) { 0 } else { 1 };
                        (c, side, 1 - side)
                    })
                })
                .collect();
            if cells.iter().all(|c| c.is_none()) {
                continue;
            }
            let table = self.cfg.word_list.packed_glyphs(len).expect("64 glyphs or fewer");
            let words = &self.slots[s].words;
            let d = self.slots[s].dom_off;
            let lv = if capped { self.sample_level(s) } else { 0 };
            let mq: &[f32] = self.mquality.get(s).map_or(&[], |v| &v[..]);
            for k in 0..self.slots[s].nw {
                let mut m = self.st.dom[d + k] & self.sample_mask(lv, k);
                while m != 0 {
                    let i = k * 64 + m.trailing_zeros() as usize;
                    m &= m - 1;
                    let w = words[i];
                    let g = &table[w * len..(w + 1) * len];
                    let mut wt = if mq.is_empty() { 1f64 } else { f64::from(mq[i]) };
                    for (pos, cell) in cells.iter().enumerate() {
                        if let Some((c, _, other)) = cell {
                            wt *= q[(c * 2 + other) * gl + g[pos] as usize];
                        }
                    }
                    if wt == 0.0 {
                        continue;
                    }
                    for (pos, cell) in cells.iter().enumerate() {
                        if let Some((c, side, _)) = cell {
                            sums[(c * 2 + side) * gl + g[pos] as usize] += wt;
                        }
                    }
                }
            }
        }
        }
        let mut best: Option<(f64, u64, usize, Vec<(f64, usize)>)> = None;
        let mut per: Vec<(f64, usize)> = Vec::with_capacity(gl);
        for c in 0..nc {
            let letters = self.st.letters[c];
            if letters.count_ones() <= 1 || self.tier[c] != low {
                continue;
            }
            let [(a, _), (b, _)] = self.cells[c].sides;
            if self.role[a] != Role::Fill && self.role[b] != Role::Fill {
                continue;
            }
            per.clear();
            let (mut tot, mut top, mut fills) = (0f64, 0f64, 0f64);
            for g in bits(letters) {
                let (qa, qb) = (q[(c * 2) * gl + g], q[(c * 2 + 1) * gl + g]);
                if qa == 0.0 || qb == 0.0 {
                    continue;
                }
                // Leave out the square's own factor (the other side's odds of g here).
                let v = (sums[(c * 2) * gl + g] / qb) * (sums[(c * 2 + 1) * gl + g] / qa);
                tot += v;
                top = top.max(v);
                fills += qa * qb;
                per.push((v, g));
            }
            if per.is_empty() || tot <= 0.0 {
                continue;
            }
            let tn = tune();
            let mut m = top / tot;
            if tn.mwdeg > 0.0 {
                m *= 1.0 + tn.mwdeg * f64::from(self.wipeouts[self.cells[c].crossing_id]).sqrt();
            }
            if tn.msize {
                // Orca's square (fewest fills left), marginal letter order.
                m = -fills;
            }
            if self.flavor.noise > 0.0 && self.stats.restarts >= tn.rpafter {
                m *= 1.0 + self.flavor.noise * ((self.rand() % 1024) as f64 / 1024.0 - 0.5);
            }
            let size = (fills * 1e9) as u64;
            if best.as_ref().is_none_or(|(bm, bs, _, _)| m > *bm || (m == *bm && size < *bs)) {
                best = Some((m, size, c, per.clone()));
            }
        }
        let (_, _, cell, mut per) = best?;
        per.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
        let rp = self.flavor.rp;
        let pick = if tune().rand && rp > 0 && self.stats.restarts >= tune().rpafter && per.len() > 1 && self.rand() % rp == 0 { 1 } else { 0 };
        Some(Decision::Letter { cell, glyph: per[pick].1 })
    }

    /// The sample level of `slot` for the capped marginals: each level halves the words counted,
    /// down to at most `mcap` (level 0: every word).
    fn sample_level(&self, slot: usize) -> usize {
        let n = self.st.count[slot];
        let mut lv = 0;
        while lv < SAMPLE_LEVELS - 1 && (n >> lv) > self.mcap {
            lv += 1;
        }
        lv
    }

    /// The sample mask of block `k` at level `lv`: about 1 bit in 2^lv set.
    fn sample_mask(&self, lv: usize, k: usize) -> u64 {
        if lv == 0 { u64::MAX } else { self.samples[(lv - 1) * self.sample_nw + k] }
    }

    /// (plain, weighted): the words of `slot` with `glyph` at `pos`, and their sum of quality
    /// weights (the plain count when the weighting is off).
    /// `weighted` for each letter of `among` (by glyph; 0 for the others), in one pass over the
    /// words left when that is cheaper. The weighted sums add up per score run in the same order
    /// as `and_count_weighted`, so they are the same numbers.
    fn letter_counts(&self, slot: usize, pos: usize, among: u64) -> [(u64, f64); 64] {
        let mut out = [(0u64, 0f64); 64];
        if !self.few(slot, among.count_ones()) {
            for g in bits(among) {
                out[g] = self.weighted(slot, pos, g);
            }
            return out;
        }
        let groups = &self.groups[slot];
        if groups.is_empty() {
            self.each_word(slot, |i| {
                out[self.letter(slot, i, pos)].0 += 1;
                true
            });
            for (g, o) in out.iter_mut().enumerate() {
                *o = if among >> g & 1 == 1 { (o.0, o.0 as f64) } else { (0, 0.0) };
            }
            return out;
        }
        // Counts per (score run, letter), then the sums run by run.
        let mut per: Vec<[u32; 64]> = vec![[0; 64]; groups.len()];
        self.each_word(slot, |i| {
            let r = groups.partition_point(|&(_, hi, _)| hi <= i);
            per[r][self.letter(slot, i, pos)] += 1;
            true
        });
        for g in bits(among) {
            let (mut all, mut sum) = (0u64, 0f64);
            for (r, &(_, _, w)) in groups.iter().enumerate() {
                let n = u64::from(per[r][g]);
                all += n;
                sum += w * n as f64;
            }
            out[g] = (all, sum);
        }
        out
    }

    fn weighted(&self, slot: usize, pos: usize, glyph: usize) -> (u64, f64) {
        let Some(m) = self.mask(slot, pos, glyph) else { return (0, 0.0) };
        if self.groups[slot].is_empty() {
            let n = and_count(self.dom(slot), m);
            return (n, n as f64);
        }
        and_count_weighted(self.dom(slot), m, &self.groups[slot])
    }

    fn solution(&self) -> Vec<Choice> {
        (0..self.slots.len()).map(|s| Choice { slot_id: s, word_id: self.slots[s].words[self.first(s)] }).collect()
    }

    /// Search until a fill, a proof of none, the deadline or `stop`.
    pub fn run(&mut self, deadline: Option<Instant>, stop: Option<&AtomicBool>) -> Outcome {
        // The root: every answer's own words, then the crossing check.
        let before = self.trace_counts();
        for s in 0..self.slots.len() {
            if self.role[s] == Role::Wild {
                continue;
            }
            if self.st.count[s] == 0 {
                self.fail_slot(s);
                self.trace_result(before, true);
                self.trace_end(Event::NoFill);
                return Outcome::NoFill;
            }
            self.push(s);
        }
        let root = self.propagate();
        self.trace_result(before, true);
        if root.is_err() {
            self.trace_end(Event::NoFill);
            return Outcome::NoFill;
        }
        let root_scope = self.scope;
        let tn = tune();
        let mut budget = if tn.luby { tn.budget * luby(1) } else { tn.budget };
        let mut stack: Vec<Frame> = vec![];
        let mut since_restart = 0usize;
        loop {
            self.stats.nodes += 1;
            if self.stats.nodes % 32 == 0 {
                if deadline.is_some_and(|d| Instant::now() > d) || stop.is_some_and(|s| s.load(Ordering::Relaxed)) || self.stats.nodes >= node_cap() {
                    return Outcome::Stopped;
                }
                if crate::watch::due() {
                    crate::watch::send(&self.held());
                }
            }
            let tc = self.timing.then(Instant::now);
            let chosen = self.choose();
            if let Some(t) = tc {
                self.stats.t_choose += t.elapsed().as_secs_f64();
            }
            match chosen {
                None => {
                    if self.trace.is_some() {
                        let grid = self.trace_grid();
                        self.trace_end(Event::Solution { grid });
                    }
                    let Some(cap) = self.collect else {
                        return Outcome::Filled(self.solution());
                    };
                    // Collect mode: keep the fill, then go on as if it failed.
                    let words = (0..self.slots.len()).map(|s| if self.role[s] == Role::Fill { self.slots[s].words[self.first(s)] } else { WordId::MAX }).collect();
                    self.found.push(words);
                    if self.found.len() >= cap {
                        return Outcome::Stopped;
                    }
                }
                Some(d) => {
                    // New scope for the positive branch.
                    let frame = Frame { decision: d, trail_mark: self.trail.len(), parent_scope: self.scope };
                    self.scope = self.next_scope;
                    self.next_scope += 1;
                    stack.push(frame);
                    self.trace_choice(d);
                    let before = self.trace_counts();
                    let ta = self.timing.then(Instant::now);
                    let tried = self.apply(d, true);
                    if let Some(t) = ta {
                        self.stats.t_apply += t.elapsed().as_secs_f64();
                    }
                    self.trace_result(before, false);
                    if tried.is_ok() {
                        continue;
                    }
                }
            }
            // Backtrack: undo the newest choice and take its negation in the parent's scope; if
            // that fails too, go up.
            loop {
                self.stats.backtracks += 1;
                since_restart += 1;
                let Some(f) = stack.pop() else {
                    self.trace_end(Event::NoFill);
                    return Outcome::NoFill;
                };
                self.undo_to(f.trail_mark);
                self.scope = f.parent_scope;
                if self.trace.is_some() {
                    let (variable, value) = self.trace_names(f.decision);
                    self.trace.as_mut().unwrap().push(Event::Backtrack { variable, value });
                }
                let before = self.trace_counts();
                let ta = self.timing.then(Instant::now);
                let excluded = self.apply(f.decision, false);
                if let Some(t) = ta {
                    self.stats.t_apply += t.elapsed().as_secs_f64();
                }
                self.trace_result(before, false);
                if excluded.is_ok() {
                    break;
                }
                if stack.is_empty() {
                    // The negation of the first choice fails at the root: no fill.
                    self.trace_end(Event::NoFill);
                    return Outcome::NoFill;
                }
            }
            if tn.restart && since_restart > budget && self.collect.is_none() {
                self.stats.restarts += 1;
                if let Some(t) = &mut self.trace {
                    t.push(Event::Restart);
                }
                since_restart = 0;
                budget = if tn.luby { tn.budget * luby(self.stats.restarts + 1) } else { (budget as f64 * tn.growth) as usize };
                // Keep what the root learned (negations that held with no choice made).
                let mark = stack.first().map_or(self.trail.len(), |f| f.trail_mark);
                stack.clear();
                self.undo_to(mark);
                self.scope = root_scope;
                self.saved.iter_mut().for_each(|v| *v = u64::MAX);
            }
        }
    }
}

/// Fill `p` with the letter search: the same word lists and options as `engine::fill_variant`.
pub fn fill(p: &Puzzle, o: &Options, timeout: Duration, seed: u64, stop: Option<Arc<AtomicBool>>) -> Result<FillReport> {
    Ok(fill_with(p, o, timeout, None, seed, stop, false)?.0)
}

/// `fill` that also never runs past the time `until`: the search gets `timeout` after building its
/// config, but stops at `until` if that comes first.
pub fn fill_until(p: &Puzzle, o: &Options, timeout: Duration, until: Instant, seed: u64, stop: Option<Arc<AtomicBool>>) -> Result<FillReport> {
    Ok(fill_with(p, o, timeout, Some(until), seed, stop, false)?.0)
}

/// What a traced search did: [`fill_traced`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct TraceReport {
    /// The search traced: always "letters" (the letter-branching search).
    pub search: &'static str,
    pub seed: u64,
    /// The first [`TRACE_CAP`] events, and the last one.
    pub events: Vec<Event>,
    /// Events left out.
    pub dropped: usize,
    /// Choices made, steps back and restarts in the whole search.
    pub nodes: usize,
    pub backtracks: usize,
    pub restarts: usize,
}

/// [`fill`] with a record of the search events. The fill and the search order are those of
/// [`fill`] with the same seed.
pub fn fill_traced(p: &Puzzle, o: &Options, timeout: Duration, seed: u64) -> Result<(FillReport, TraceReport)> {
    let (r, stats, trace) = fill_with(p, o, timeout, None, seed, None, true)?;
    let t = trace.unwrap_or_default();
    Ok((r, TraceReport { search: "letters", seed, events: t.events, dropped: t.dropped, nodes: stats.nodes, backtracks: stats.backtracks, restarts: stats.restarts }))
}

/// A trace as text: one numbered line per event.
pub fn trace_text(t: &TraceReport) -> String {
    let list = |c: &[Change]| c.iter().map(|c| format!("{} {} -> {}", c.answer, c.before, c.after)).collect::<Vec<_>>().join(", ");
    let result = |changes: &[Change], dead: &Option<Dead>| {
        let lost = if changes.is_empty() { "no answer lost a word".to_string() } else { list(changes) };
        match dead {
            Some(Dead::Answer(a)) => format!("{lost}. Dead end: {a} has no word left"),
            Some(Dead::Square(q)) => format!("{lost}. Dead end: {q} has no letter left"),
            None => lost,
        }
    };
    let mut out = format!("Letter search, seed {}:\n", t.seed);
    for (i, e) in t.events.iter().enumerate() {
        if i == TRACE_CAP && t.dropped > 0 {
            out.push_str(&format!("     ... {} events left out\n", t.dropped));
        }
        let (name, text) = match e {
            Event::Start { changes, dead, .. } => ("check", result(changes, dead)),
            Event::Choose { variable, values, options, answers } => {
                let through = answers.iter().map(|a| format!("{} has {}", a.answer, a.before)).collect::<Vec<_>>().join(", ");
                if options.is_empty() { ("choose", format!("{variable}: {values} words left")) } else { ("choose", format!("{variable}: {values} letters possible ({options}); {through}")) }
            }
            Event::Try { variable, value } => ("try", format!("{variable} = {value}")),
            Event::Propagate { changes, dead, .. } => ("crossings", result(changes, dead)),
            Event::Backtrack { variable, value } => ("back up", format!("undo {variable} = {value}; from here {variable} is not {value}")),
            Event::Restart => ("restart", "start again in a new order".to_string()),
            Event::Solution { grid } => ("filled", grid.join(" ")),
            Event::NoFill => ("no fill", "the search finished: there is no fill".to_string()),
        };
        out.push_str(&format!("{:>4} {name:<10} {text}\n", i + 1));
    }
    out.push_str(&format!("{} choices, {} steps back, {} restarts\n", t.nodes, t.backtracks, t.restarts));
    out
}

/// `until`: an end time that also covers building the config (see `fill_until`).
fn fill_with(p: &Puzzle, o: &Options, timeout: Duration, until: Option<Instant>, seed: u64, stop: Option<Arc<AtomicBool>>, trace: bool) -> Result<(FillReport, Stats, Option<Trace>)> {
    let t0 = Instant::now();
    let (cfg, unsorted) = engine::build_config_for_letters(p, o)?;
    crate::par::phase("letters_config");
    let start = Instant::now();
    engine::note_setup(start - t0);
    let end = until.map_or(start + timeout, |u| u.min(start + timeout));
    let rebus = engine::rebus_answers(p);
    let s0 = Search::new(&cfg, o, seed);
    crate::par::phase("letters_search_new");
    let Some(mut s) = s0 else {
        return Ok((FillReport { status: FillStatus::Timeout, grid: None, seconds: 0.0, backtracks: None, hotspots: None, rebus, steps: 0 }, Stats::default(), None));
    };
    s.best_word_by_score = unsorted;
    if trace {
        s.start_trace(p);
    }
    let out = s.run(Some(end), stop.as_deref());
    crate::par::phase("letters_run_done");
    let seconds = start.elapsed().as_secs_f32();
    if std::env::var_os("PUZ_LSTATS").is_some() {
        eprintln!("LSTATS nodes {} backtracks {} restarts {} secs {:.3} choose {:.2} apply {:.2}", s.stats.nodes, s.stats.backtracks, s.stats.restarts, seconds, s.stats.t_choose, s.stats.t_apply);
    }
    let heat = |s: &Search| {
        let vals: HashMap<usize, f32> = s.wipeouts.iter().cloned().enumerate().filter(|(_, v)| *v > 0.0).collect();
        engine::heat_for(p, &cfg, &vals)
    };
    let report = match out {
        Outcome::Filled(choices) => {
            let grid = engine::fill_grid(p, &cfg.to_config_ref(), &choices);
            FillReport { status: FillStatus::Filled, grid: Some(grid), seconds, backtracks: Some(s.stats.backtracks), hotspots: None, rebus, steps: 0 }
        }
        Outcome::NoFill => FillReport { status: FillStatus::Impossible, grid: None, seconds, backtracks: Some(s.stats.backtracks), hotspots: Some(heat(&s)), rebus, steps: 0 },
        Outcome::Stopped => FillReport { status: FillStatus::Timeout, grid: None, seconds, backtracks: Some(s.stats.backtracks), hotspots: Some(heat(&s)), rebus, steps: 0 },
    };
    let trace = s.trace.take().map(|t| *t);
    Ok((report, s.stats.clone(), trace))
}

/// What to search in [`region_fills`]. Answers are slot keys "x,y,across" / "x,y,down".
#[derive(Debug, Clone, Default)]
pub struct RegionRequest {
    /// Answers to fill: each fill gives every one of them a word.
    pub fill: Vec<String>,
    /// Answers that must stay fillable (crossing check only; they get no word).
    pub check: Vec<String>,
    /// Optional branch tier per square (x, y): the search decides lower tiers first.
    pub tiers: HashMap<(usize, usize), u8>,
    /// Stop after this many fills (0: 10,000).
    pub cap: usize,
    /// Fills to return, best first (0: 20).
    pub keep: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RegionFill {
    /// (slot key, word) per fill answer, in request order.
    pub answers: Vec<(String, String)>,
    /// Mean and lowest word-list score of the answers.
    pub mean: f32,
    pub min: u16,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RegionReport {
    /// The best fills: highest mean score first, then highest lowest score.
    pub fills: Vec<RegionFill>,
    /// Distinct fills found.
    pub found: usize,
    /// The search finished: `found` is every fill there is.
    pub complete: bool,
    pub seconds: f32,
}

/// List the fills of one area of `p`: every distinct way to fill `req.fill` that leaves
/// `req.check` fillable, scored and ranked. Other answers are ignored. A complete search
/// (`complete`) with no fills is a proof the area cannot be filled as asked.
pub fn region_fills(p: &Puzzle, o: &Options, req: &RegionRequest, timeout: Duration, stop: Option<Arc<AtomicBool>>) -> Result<RegionReport> {
    let cfg = engine::build_config(p, o)?;
    let start = Instant::now();
    let keys: Vec<String> = (0..cfg.slot_configs.len()).map(|i| engine::slot_key(&cfg, i)).collect();
    let find = |k: &String| keys.iter().position(|x| x == k).ok_or_else(|| anyhow::anyhow!("no answer {k} in this grid"));
    let mut roles = vec![Role::Wild; keys.len()];
    for k in &req.check {
        roles[find(k)?] = Role::Check;
    }
    let mut fill_ids = vec![];
    for k in &req.fill {
        let i = find(k)?;
        roles[i] = Role::Fill;
        fill_ids.push(i);
    }
    let Some(mut s) = Search::with_roles(&cfg, o, 0, roles, &req.tiers) else {
        anyhow::bail!("this word list has more than 64 letters");
    };
    s.collect = Some(if req.cap == 0 { 10_000 } else { req.cap });
    let out = s.run(Some(start + timeout), stop.as_deref());
    let mut seen = std::collections::HashSet::new();
    let mut fills: Vec<RegionFill> = vec![];
    for words in &s.found {
        let picked: Vec<WordId> = fill_ids.iter().map(|&i| words[i]).collect();
        if !seen.insert(picked.clone()) {
            continue;
        }
        let scored: Vec<(String, String, u16)> = fill_ids
            .iter()
            .zip(&picked)
            .map(|(&i, &w)| {
                let word = &cfg.word_list.words[cfg.slot_configs[i].length][w];
                (keys[i].clone(), word.normalized_string.to_uppercase(), word.score)
            })
            .collect();
        let mean = if scored.is_empty() { 0.0 } else { scored.iter().map(|x| x.2 as f32).sum::<f32>() / scored.len() as f32 };
        let min = scored.iter().map(|x| x.2).min().unwrap_or(0);
        fills.push(RegionFill { answers: scored.into_iter().map(|(k, w, _)| (k, w)).collect(), mean, min });
    }
    let found = fills.len();
    fills.sort_by(|a, b| b.mean.total_cmp(&a.mean).then(b.min.cmp(&a.min)));
    fills.truncate(if req.keep == 0 { 20 } else { req.keep });
    Ok(RegionReport { fills, found, complete: matches!(out, Outcome::NoFill), seconds: start.elapsed().as_secs_f32() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn opts() -> Options {
        Options { min_score: 50, ..Default::default() }
    }

    fn puzzle(rows: &[&str]) -> Puzzle {
        let mut p = Puzzle::blank("t", rows[0].len(), rows.len(), "none");
        p.grid = rows.iter().map(|r| r.to_string()).collect();
        p
    }

    /// Every answer of a full grid is a listed word at the score floor, and none repeats.
    fn check_fill(p: &Puzzle, grid: &[String], min: u32) {
        let mut q = p.clone();
        q.grid = grid.to_vec();
        let mut seen = HashSet::new();
        for s in q.slots() {
            let a = s.answer().expect("full answer");
            let given = !s.pattern.contains('.');
            if !given {
                assert!(engine::list_score(&a).is_some_and(|v| v >= min), "{a} not in the list at {min}+");
                assert!(seen.insert(a.clone()), "{a} repeats");
            }
        }
    }

    #[test]
    fn fills_small_grids() {
        crate::need_list!();
        for (rows, seeds) in [(vec![".....", ".....", ".....", ".....", "....."], 0..3), (vec!["CRANE", ".....", ".....", ".....", "....#"], 0..3), (vec!["#....##", ".......", ".......", ".......", ".......", ".......", "##....#"], 0..1)] {
            let p = puzzle(&rows);
            for seed in seeds {
                let r = fill(&p, &opts(), Duration::from_secs(20), seed, None).unwrap();
                assert!(matches!(r.status, FillStatus::Filled), "{rows:?} seed {seed}: {:?}", r.status);
                let g = r.grid.unwrap();
                if rows[0] == "CRANE" {
                    assert_eq!(g[0], "CRANE");
                }
                check_fill(&p, &g, 50);
            }
        }
    }

    /// Every value order (plain counts, quality-weighted, most certain square) fills, and at a low
    /// floor the weighted order's fills have no more weak words in total than plain counts.
    #[test]
    fn value_orders_fill() {
        crate::need_list!();
        let grids = [vec![".....", ".....", ".....", ".....", "....."], vec!["#....##", ".......", ".......", ".......", ".......", ".......", "##....#"]];
        let weak = |vo: engine::ValueOrder| {
            let mut n = 0;
            for rows in &grids {
                let p = puzzle(rows);
                for seed in 0..3 {
                    let o = Options { min_score: 30, value_order: vo, ..Default::default() };
                    let r = fill(&p, &o, Duration::from_secs(30), seed, None).unwrap();
                    assert!(matches!(r.status, FillStatus::Filled), "{rows:?} {vo:?} seed {seed}: {:?}", r.status);
                    let g = r.grid.unwrap();
                    check_fill(&p, &g, 30);
                    let mut q = p.clone();
                    q.grid = g;
                    n += q.slots().iter().filter(|s| engine::list_score(&s.answer().unwrap()).unwrap_or(0) < 50).count();
                }
            }
            n
        };
        let off = weak(engine::ValueOrder::OFF);
        let on = weak(engine::ValueOrder::default());
        weak(engine::ValueOrder { certain: true, ..Default::default() });
        assert!(on <= off, "weighted {on} weak words, plain {off}");
    }

    #[test]
    fn proves_no_fill() {
        crate::need_list!();
        // Dead at the crossing check.
        let r = fill(&puzzle(&["QZX.#", ".....", ".....", ".....", "#...."]), &opts(), Duration::from_secs(10), 0, None).unwrap();
        assert!(matches!(r.status, FillStatus::Impossible), "{:?}", r.status);
        assert!(r.hotspots.is_some());
        // Passes the crossing check, but has no fill at score 50: a proof by search. Ingrid's
        // search runs out of time here (benchmark grid nonsquare-15x16-standard).
        let p = puzzle(&[
            "#...#...##.....",
            "....#..........",
            "...............",
            "..........##...",
            "#....#...###...",
            "#.............#",
            "....#...#......",
            "...#...##......",
            "......##...#...",
            "......#...#....",
            "#.............#",
            "...###...#....#",
            "...##..........",
            "...............",
            "..........#....",
            ".....##...#...#",
        ]);
        assert!(engine::check(&p, &opts()).unwrap().consistent);
        let r = fill(&p, &opts(), Duration::from_secs(60), 0, None).unwrap();
        assert!(matches!(r.status, FillStatus::Impossible), "{:?}", r.status);
    }

    #[test]
    fn no_repeats_and_shared_substrings() {
        crate::need_list!();
        // A given answer may not come back elsewhere.
        let p = puzzle(&["ERA##", ".....", ".....", ".....", "##..."]);
        for seed in 0..4 {
            let g = fill(&p, &opts(), Duration::from_secs(20), seed, None).unwrap().grid.expect("fills");
            check_fill(&p, &g, 50);
            let mut q = p.clone();
            q.grid = g;
            assert_eq!(q.slots().iter().filter(|s| s.answer().as_deref() == Some("ERA")).count(), 1);
        }
        // With a shared-substring rule of 3, no two new answers share 4 letters in a row.
        let o = Options { max_shared_substring: Some(3), ..opts() };
        let p = puzzle(&["#.....", "......", "......", "......", "......", ".....#"]);
        let g = fill(&p, &o, Duration::from_secs(30), 1, None).unwrap().grid.expect("fills");
        let mut q = p.clone();
        q.grid = g;
        let answers: Vec<String> = q.slots().iter().filter_map(|s| s.answer()).collect();
        for (i, a) in answers.iter().enumerate() {
            for b in &answers[i + 1..] {
                for k in 0..a.len().saturating_sub(3) {
                    assert!(!b.contains(&a[k..k + 4]), "{a} and {b} share {}", &a[k..k + 4]);
                }
            }
        }
    }

    /// A 3x3 open grid and a made-up list of 3-letter words.
    fn region_setup(words: &[&str]) -> (Puzzle, Options, std::path::PathBuf) {
        let f = std::env::temp_dir().join(format!("swords-fill-region-{}-{}.dict", words.len(), std::process::id()));
        std::fs::write(&f, words.iter().map(|w| format!("{w};50\n")).collect::<String>()).unwrap();
        let o = Options { min_score: 50, no_default_list: true, wordlists: vec![f.clone()], ..Default::default() };
        (Puzzle::blank("t", 3, 3, "none"), o, f)
    }

    #[test]
    fn region_lists_every_fill_and_keeps_checked_answers_fillable() {
        let (p, o, f) = region_setup(&["abc", "abd", "qrs", "azz", "bzz", "czz"]);
        let downs: Vec<String> = (0..3).map(|x| format!("{x},0,down")).collect();
        // Top answer alone, the rest ignored: every word fits.
        let req = RegionRequest { fill: vec!["0,0,across".into()], ..Default::default() };
        let r = region_fills(&p, &o, &req, Duration::from_secs(10), None).unwrap();
        assert!(r.complete);
        assert_eq!(r.found, 6);
        // With the downs checked, only ABC leaves a word for every down: ABD has no D word, QRS
        // would need QRS again, the Z words need a Z word.
        let req = RegionRequest { fill: vec!["0,0,across".into()], check: downs.clone(), ..Default::default() };
        let r = region_fills(&p, &o, &req, Duration::from_secs(10), None).unwrap();
        assert!(r.complete);
        assert_eq!(r.found, 1);
        assert_eq!(r.fills[0].answers, vec![("0,0,across".to_string(), "ABC".to_string())]);
        // Tiers change the order of the search, not the fills.
        let tiers = [((2, 0), 0u8), ((0, 0), 1), ((1, 0), 2)].into_iter().collect();
        let r2 = region_fills(&p, &o, &RegionRequest { tiers, ..req.clone() }, Duration::from_secs(10), None).unwrap();
        assert_eq!(r2.found, 1);
        // Fill the downs too: ABC on top, then ABD or AZZ down the left (never ABC twice).
        let mut fill = vec!["0,0,across".to_string()];
        fill.extend(downs.clone());
        let r = region_fills(&p, &o, &RegionRequest { fill, ..Default::default() }, Duration::from_secs(10), None).unwrap();
        assert!(r.complete);
        assert_eq!(r.found, 2);
        let lefts: HashSet<&str> = r.fills.iter().map(|f| f.answers[1].1.as_str()).collect();
        assert_eq!(lefts, ["ABD", "AZZ"].into_iter().collect());
        assert!(r.fills.iter().all(|f| f.answers[0].1 == "ABC" && f.answers[2].1 == "BZZ" && f.answers[3].1 == "CZZ"));
        // A cap stops early and says so.
        let r = region_fills(&p, &o, &RegionRequest { fill: vec!["0,0,across".into()], cap: 2, ..Default::default() }, Duration::from_secs(10), None).unwrap();
        assert!(!r.complete);
        assert_eq!(r.found, 2);
        let _ = std::fs::remove_file(f);
    }

    /// The trace's events come in a legal order and end with the verdict.
    fn check_trace(t: &TraceReport) {
        assert!(matches!(t.events[0], Event::Start { .. }), "{:?}", t.events[0]);
        assert!(matches!(t.events.last().unwrap(), Event::Solution { .. } | Event::NoFill));
        for (i, e) in t.events.iter().enumerate() {
            let next = t.events.get(i + 1);
            match e {
                Event::Choose { variable, values, .. } => {
                    assert!(*values > 1, "a choice needs two values");
                    assert!(matches!(next, Some(Event::Try { variable: v, .. }) if v == variable), "a try follows its choice");
                }
                Event::Try { .. } | Event::Backtrack { .. } => assert!(matches!(next, Some(Event::Propagate { .. })), "a result follows event {i}"),
                Event::Start { changes, dead, grid } | Event::Propagate { changes, dead, grid } => {
                    assert!(changes.iter().all(|c| c.after < c.before));
                    assert_eq!(dead.is_some(), grid.is_none());
                    // A dead end is followed by a step back, or by the proof of no fill.
                    if dead.is_some() {
                        assert!(matches!(next, Some(Event::Backtrack { .. } | Event::NoFill)), "after a dead end: {next:?}");
                    } else {
                        assert!(matches!(next, Some(Event::Choose { .. } | Event::Solution { .. } | Event::Restart)), "after a step: {next:?}");
                    }
                }
                Event::Solution { .. } | Event::NoFill => assert!(next.is_none()),
                Event::Restart => {}
            }
        }
        let tries = t.events.iter().filter(|e| matches!(e, Event::Try { .. })).count();
        let backs = t.events.iter().filter(|e| matches!(e, Event::Backtrack { .. })).count();
        assert!(backs <= tries);
    }

    #[test]
    fn trace_is_in_order_and_ends_with_the_verdict() {
        // A fill that needs a step back: with A in the corner first (the letter with the most
        // fills by the product rule), no set of words fits.
        let (p, o, f) = region_setup(&["cat", "oro", "wen", "cow", "are", "ton", "abc", "abd", "ace", "bbb", "add"]);
        let plain = fill(&p, &o, Duration::from_secs(10), 0, None).unwrap();
        let (r, t) = fill_traced(&p, &o, Duration::from_secs(10), 0).unwrap();
        check_trace(&t);
        assert_eq!(r.grid, plain.grid, "the trace does not change the fill");
        assert_eq!(r.backtracks, plain.backtracks, "nor the search");
        let grid = r.grid.expect("fills");
        assert_eq!(t.events.last(), Some(&Event::Solution { grid: grid.clone() }));
        check_fill(&p, &grid, 0);
        assert_eq!(t.backtracks, t.events.iter().filter(|e| matches!(e, Event::Backtrack { .. })).count());
        assert!(trace_text(&t).contains("filled"));
        let _ = std::fs::remove_file(f);
        // No fill: the trace ends with the proof.
        let (p, o, f) = region_setup(&["abc", "abd", "qrs"]);
        let (r, t) = fill_traced(&p, &o, Duration::from_secs(10), 0).unwrap();
        assert!(matches!(r.status, FillStatus::Impossible));
        check_trace(&t);
        assert_eq!(t.events.last(), Some(&Event::NoFill));
        let _ = std::fs::remove_file(f);
    }

    /// With the trace off or on, the same seed gives the same fill and the same search.
    #[test]
    fn trace_changes_nothing() {
        crate::need_list!();
        for rows in [vec![".....", ".....", ".....", ".....", "....."], vec!["#....", ".....", ".....", ".....", "....#"], vec!["#....##", ".......", ".......", ".......", ".......", ".......", "##....#"], vec!["QZX.#", ".....", ".....", ".....", "#...."]] {
            let p = puzzle(&rows);
            for seed in 0..4 {
                let (a, sa, _) = fill_with(&p, &opts(), Duration::from_secs(60), None, seed, None, false).unwrap();
                let (b, sb, t) = fill_with(&p, &opts(), Duration::from_secs(60), None, seed, None, true).unwrap();
                assert_eq!(a.grid, b.grid, "{rows:?} seed {seed}");
                assert_eq!((sa.nodes, sa.backtracks, sa.restarts), (sb.nodes, sb.backtracks, sb.restarts), "{rows:?} seed {seed}");
                let t = t.unwrap();
                assert!(t.events.len() <= TRACE_CAP + 1);
                assert!(matches!(t.events.last().unwrap(), Event::Solution { .. } | Event::NoFill));
            }
        }
    }

    #[test]
    fn region_fills_are_ranked() {
        crate::need_list!();
        let p = puzzle(&["#....", ".....", ".....", ".....", "....#"]);
        let req = RegionRequest { fill: vec!["1,0,across".into(), "1,0,down".into()], check: p.slots().iter().map(|s| s.key.clone()).collect(), cap: 300, keep: 10, ..Default::default() };
        let r = region_fills(&p, &opts(), &req, Duration::from_secs(20), None).unwrap();
        assert!(r.found >= 10, "{} fills", r.found);
        assert_eq!(r.fills.len(), 10);
        assert!(r.fills.windows(2).all(|w| w[0].mean >= w[1].mean));
        for fl in &r.fills {
            assert_eq!(fl.answers[0].1.as_bytes()[0], fl.answers[1].1.as_bytes()[0], "the shared square");
        }
    }

    #[test]
    fn stops_on_the_flag() {
        crate::need_list!();
        let p = puzzle(&["...............", "...............", "...............", "...............", "..............."]);
        let stop = Arc::new(AtomicBool::new(true));
        let r = fill(&p, &opts(), Duration::from_secs(30), 0, Some(stop)).unwrap();
        assert!(!matches!(r.status, FillStatus::Impossible));
    }

    /// A watched search sends the letters it holds, inside the grid, and the same search with no
    /// watcher finds the same fill.
    #[test]
    fn a_watched_search_sends_its_letters() {
        crate::need_list!();
        let p = puzzle(&["#....##", ".......", ".......", ".......", ".......", ".......", "##....#"]);
        let got = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let g = got.clone();
        let watched = crate::watch::with(Duration::ZERO, move |sq| g.borrow_mut().push(sq.clone()), || fill(&p, &opts(), Duration::from_secs(30), 0, None).unwrap());
        let plain = fill(&p, &opts(), Duration::from_secs(30), 0, None).unwrap();
        assert_eq!(watched.grid, plain.grid);
        let got = got.borrow();
        assert!(!got.is_empty(), "no letters sent");
        assert!(got.iter().flatten().all(|&(x, y, ch)| x < 7 && y < 7 && p.cell(x, y) == '.' && ch.is_ascii_uppercase()));
    }

    /// How much a watcher slows a search: the same search (same seed, run to the end) with and
    /// without one sending ~15 times a second. Run with PUZ_FILL_WORDLIST set and
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn watch_cost() {
        crate::need_list!();
        let p = puzzle(&[
            "....#....#.....", "....#....#.....", "....#....#.....", "...............", "###...#...#....", "......#....#...", ".....#.....#...", "...#.......#...",
            "...#.....#.....", "...#....#......", "....#...#...###", "...............", ".....#....#....", ".....#....#....", ".....#....#....",
        ]);
        let o = Options { min_score: 50, ..Default::default() };
        let (mut plain, mut watched) = (0.0, 0.0);
        let sends = std::rc::Rc::new(std::cell::Cell::new(0usize));
        for seed in 0..6 {
            let t = Instant::now();
            let a = fill(&p, &o, Duration::from_secs(60), seed, None).unwrap();
            plain += t.elapsed().as_secs_f64();
            let n = sends.clone();
            let t = Instant::now();
            let b = crate::watch::with(Duration::from_millis(66), move |sq| n.set(n.get() + serde_json::to_string(sq).unwrap().len().min(1)), || fill(&p, &o, Duration::from_secs(60), seed, None).unwrap());
            watched += t.elapsed().as_secs_f64();
            assert_eq!(a.steps, b.steps);
        }
        eprintln!("plain {plain:.2} s, watched {watched:.2} s ({:+.1}%), {} sends", (watched / plain - 1.0) * 100.0, sends.get());
    }
}

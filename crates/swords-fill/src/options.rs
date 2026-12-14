//! Region fill: ways to fill one region of the room map (`region.rs`), ranked for the whole puzzle,
//! and the steps that use them (fill a region, lock it, clear it, fill every region in turn).
//!
//! How a region's options are found:
//!
//! Every answer outside the region is kept fillable by the crossing check during the search (the
//! border answers and the rest), but only the region's own answers are ever given words.
//!
//! - A **tough** region (room under `flex::ROOMY`, and not too many fills to list) gets every fill:
//!   the letter search in list mode (`letters::region_fills`), with its inner answers to fill and
//!   its border answers kept fillable but never filled ("check-only"). The list is complete unless
//!   it hits the cap or the time.
//! - A **roomy** region gets many fast fills: the letter search again and again from new random
//!   starts, good words only first (weaker words only if that finds nothing), each other round
//!   leaving out a quarter of the best fill's words so the fills spread out. The same check-only
//!   border.
//!
//! Each option is then put in the grid and measured: its weak answers, the **glue** it forces on
//! each border answer (the best word that answer can still take, and its score), the room each
//! neighbouring region has before and after, and (for the first few, on request) whether the rest
//! of the grid still fills: "rest checked" (a fill was found), "fits" (every border answer keeps a
//! word; not proved) or "rest fails" (proved).
//!
//! **Balanced** ranking: options that keep every neighbour fillable first; then the fewest weak
//! answers in the region plus forced weak glue on its border; then the most room left for the
//! tightest neighbour; then the best mean word score.
//!
//! **Weak-word budget**: the most weak answers the finished puzzle should have. Each option carries
//! a forecast for the whole puzzle: weak answers already in the grid, plus its own, plus forced glue,
//! plus the open answers elsewhere that have only weak words left (a lower bound; a checked rest
//! fill gives the real count instead).
//!
//! **Seam squares** (where only border answers pass) belong to the first neighbouring region
//! filled: when a region's option goes in, each empty seam square on its border answers takes the
//! letter that leaves those answers the most words.
//!
//! No `std::time::Instant` here (WebAssembly): time comes from the `instant` crate.

use crate::engine::{self, FillStatus, Options};
use crate::flex;
use crate::letters::{self, Outcome, RegionRequest, Role, Search};
use crate::puzzle::{square_key, Puzzle};
use crate::region::{self, Answer, Region, Report, Split};
use crate::words::{self, Fresh, GOOD};
use anyhow::{anyhow, bail, Result};
use ingrid_core::types::WordId;
use instant::Instant;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Fills listed at most for a tough region.
pub const CAP: usize = 10_000;
/// Options measured (glue, neighbour room) at most, best first by their own words.
pub const MEASURE_MAX: usize = 300;
/// A tough region with more estimated fills than this is sampled with fast fills, not listed.
pub const LIST_MAX_LOG: f64 = 13.815_510_557_964_274; // ln(10^6)
/// Words looked at per answer for its best word.
const BEST_SCAN: usize = 12;
/// The score bars a region's search climbs down, best first: every new word must score at least
/// the bar. The default list tops out at 55; 60 is for lists with a higher scale.
pub const LADDER: [u16; 4] = [60, 55, 50, 45];
/// Words under this score are glue: allowed, but they count against an option.
pub const TOP: i32 = 55;

/// Short abbreviations, partials, foreign words and Roman numerals the list scores at the top
/// anyway (most others score lower there): `data/glue.txt`, words only, built from clue data by
/// a script outside this repo (it reads a puzzle history).
const GLUE_LIST: &str = include_str!("../data/glue.txt");

fn glue_list() -> &'static HashSet<&'static str> {
    static SET: std::sync::OnceLock<HashSet<&'static str>> = std::sync::OnceLock::new();
    SET.get_or_init(|| GLUE_LIST.lines().map(str::trim).filter(|w| !w.is_empty()).collect())
}

/// Glue: a word under the top score (most abbreviations, partials and lesser-known names score
/// lower on the list), a word on the crosswordese list, or one on `data/glue.txt`.
pub fn is_glue(word: &str, score: i32) -> bool {
    let w: String = word.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_uppercase()).collect();
    score < TOP || crate::crosswordese::is_crosswordese(&w) || glue_list().contains(w.as_str())
}

/// A partial phrase: a listed word plus TO, INTO or ONTO (DARESTO, CALLSTO, RANINTO). The list
/// often scores these as high as real words.
pub fn is_partial(word: &str) -> bool {
    let w: String = word.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_uppercase()).collect();
    ["INTO", "ONTO", "TO"].iter().any(|t| {
        w.len() >= 6
            && w.strip_suffix(t).is_some_and(|head| head.len() >= if *t == "TO" { 4 } else { 3 } && engine::list_score(head).is_some_and(|s| s >= 50))
    })
}

/// Filler: words a clean fill avoids, whatever the list scores them: the fill's glue rule
/// (`is_glue` without the score test: the fill's frequent-answer list and `data/glue.txt`), partial
/// phrases and green paint. Not the glue tag that pages show (`wordtags`).
pub fn is_filler(word: &str) -> bool {
    let w: String = word.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_uppercase()).collect();
    crate::crosswordese::is_crosswordese(&w) || glue_list().contains(w.as_str()) || is_partial(&w) || crate::green_paint::is_green_paint(&w)
}

fn crosswordese_avoid(o: &Options) -> Option<Arc<HashSet<String>>> {
    let mut a: HashSet<String> = o.avoid.as_deref().cloned().unwrap_or_default();
    a.extend(crate::crosswordese::words().into_iter().map(str::to_string));
    a.extend(glue_list().iter().map(|w| w.to_string()));
    Some(Arc::new(a))
}

/// `o.avoid` plus `data/glue.txt` (abbreviations, foreign words, unpleasant words), but not the
/// crosswordese list: the middle step when the user's letters force some crosswordese.
fn glue_avoid(o: &Options) -> Option<Arc<HashSet<String>>> {
    let mut a: HashSet<String> = o.avoid.as_deref().cloned().unwrap_or_default();
    a.extend(glue_list().iter().map(|w| w.to_string()));
    Some(Arc::new(a))
}

/// How to order a region's options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    /// Keeps neighbours fillable, then fewest weak answers (here and forced glue), then most room
    /// next door, then best words.
    #[default]
    Balanced,
    /// Fewest weak answers here, then best mean score.
    Words,
    /// Most room left for the tightest neighbour.
    Room,
}

impl Sort {
    pub fn parse(s: &str) -> Result<Sort> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "" | "balanced" => Sort::Balanced,
            "words" | "best-words" => Sort::Words,
            "room" => Sort::Room,
            other => bail!("unknown sort {other:?} (use balanced, words or room)"),
        })
    }
}

/// What to ask for.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Ask {
    /// Options to return (0: every one found, up to `MEASURE_MAX`).
    pub limit: usize,
    pub sort: Sort,
    /// The most weak answers the finished puzzle should have (None: `default_budget`).
    pub budget: Option<usize>,
    /// Check the rest of the grid for this many options, best first.
    pub check_rest: usize,
    /// Seconds for each rest check.
    pub rest_seconds: f64,
    /// Seconds for the search (listing or fast fills).
    pub seconds: f64,
    /// With no fill found: say why (`OptionsReport::stuck`), in up to `WHY_SECONDS` more.
    pub why: bool,
    /// Squares whose letters are a page's unsaved fill of other regions, not the user's (for `why`).
    pub preview: Vec<(usize, usize)>,
}

impl Default for Ask {
    fn default() -> Self {
        Ask { limit: 20, sort: Sort::Balanced, budget: None, check_rest: 0, rest_seconds: 2.0, seconds: 10.0, why: false, preview: vec![] }
    }
}

/// The most seconds `Ask::why` adds.
pub const WHY_SECONDS: f64 = 4.0;

/// One answer of an option.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Word {
    pub key: String,
    pub label: String,
    pub word: String,
    pub score: i32,
    pub weak: bool,
    /// Glue (`is_glue`): crosswordese, or under the top score.
    pub glue: bool,
    /// Possible green paint (`green_paint.rs`): an arbitrary pair of words.
    #[serde(default)]
    pub green_paint: bool,
    /// How often published puzzles ran it, when a history says (`words::freshness`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh: Option<Fresh>,
}

/// What an option leaves one border answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Glue {
    pub key: String,
    pub label: String,
    /// Its letters with the option in (`_` empty).
    pub pattern: String,
    /// Words it can still take.
    pub words: usize,
    /// Its best word left, and that word's score.
    pub best: Option<String>,
    pub best_score: Option<i32>,
    /// Every word left is weak (or none is left): a weak answer is forced here.
    pub forced_weak: bool,
    /// The best word left is glue (or none is left).
    pub forced_glue: bool,
}

/// A neighbouring region's room before and after an option.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Neighbour {
    pub region: String,
    pub before: Option<f64>,
    pub after: Option<f64>,
    /// dead, very tough, tough, medium, roomy or filled, after.
    pub difficulty_after: String,
}

/// Does the rest of the grid still fill with this option in?
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rest {
    /// A fill of the whole grid was found with it.
    Checked,
    /// Every border answer keeps a word (not proved).
    Fits,
    /// Proved: the rest has no fill.
    Fails,
}

/// One way to fill a region.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionOption {
    /// Its place in the chosen order, from 1.
    pub rank: usize,
    /// The new answers of the region (answers that had an empty square), in grid order.
    pub answers: Vec<Word>,
    /// Letters it writes: (x, y, letter).
    pub squares: Vec<(usize, usize, char)>,
    pub mean: f32,
    /// Weak new answers in the region, and their shortfall under the good mark.
    pub weak: usize,
    pub penalty: i32,
    pub glue: Vec<Glue>,
    /// Border answers where every word left is weak.
    pub glue_weak: usize,
    pub glue_penalty: i32,
    pub neighbours: Vec<Neighbour>,
    /// The tightest neighbour's room after (None: no open neighbour).
    pub room_after: Option<f64>,
    /// Every border answer keeps a word, no neighbour is left with no room, and the rest is not
    /// proved to fail.
    pub keeps_neighbours: bool,
    pub rest: Rest,
    /// Weak answers expected in the finished puzzle with this option in.
    pub forecast: usize,
    /// The forecast is a real count (from the rest check's fill), not a lower bound.
    pub forecast_exact: bool,
    /// `forecast` minus the budget (0 or less: within it).
    pub over_budget: i64,
    /// Glue words among the new answers.
    pub glue_words: usize,
    /// Border answers whose best word left is glue.
    pub forced_glue: usize,
    /// The lowest score among the new answers.
    pub lowest: i32,
    /// Possible green paint among the new answers.
    #[serde(default)]
    pub green_paint: usize,
    /// New answers among the ones published puzzles use most (when a history says).
    #[serde(default)]
    pub overused: usize,
    /// Good new answers (not glue) that published puzzles have rarely or never run (when a history says).
    #[serde(default)]
    pub fresh: usize,
}

/// A region's options.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptionsReport {
    pub region: String,
    pub place: String,
    pub difficulty: String,
    /// "every" (a listing) or "sample" (many fast fills).
    pub method: String,
    /// Distinct fills found.
    pub found: usize,
    /// The listing finished: `found` is every fill there is.
    pub complete: bool,
    /// Weaker words were needed (no fill with good words only).
    pub weaker_words: bool,
    /// The score bar the options were found at: every new word scores at least this (None: the
    /// usual minimum score).
    pub bar: Option<u16>,
    pub seconds: f32,
    pub sort: Sort,
    pub budget: usize,
    /// Weak answers already in the grid (complete answers).
    pub spent: Vec<Word>,
    pub options: Vec<RegionOption>,
    /// The region's empty squares when searched, (x, y) in reading order.
    pub cells: Vec<(usize, usize)>,
    /// Found fills, best first by their own words (at most `FILLS_MAX`): one letter per square of
    /// `cells`. A page can pick the first that agrees with letters typed since, with no new search.
    pub fills: Vec<String>,
    /// For each of `fills`, its glue words (`is_glue`), so a page can tell which words lead to
    /// clean fills.
    #[serde(default)]
    pub fills_glue: Vec<Vec<String>>,
    /// For each answer inside the region, the words it takes in the found fills, best fill first.
    pub alternatives: Vec<Alternatives>,
    /// One plain sentence: what was found.
    pub summary: String,
    /// Why no fill was found (with `Ask::why`, when there is none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stuck: Option<Stuck>,
}

/// A sensible weak-word budget for a grid: about one per 20 answers, at least 2.
pub fn default_budget(p: &Puzzle) -> usize {
    let n = p.slots().iter().filter(|s| !s.rebus).count();
    ((n + 10) / 20).max(2)
}

fn quality(word: &str, list: Option<u16>) -> i32 {
    words::judge(word, list).score
}

fn word_quality(word: &str) -> i32 {
    quality(word, engine::list_score(word).map(|v| v.min(u16::MAX as u32) as u16))
}

/// Weak complete answers in `p`, with labels.
fn weak_complete(p: &Puzzle, q: Option<&HashMap<String, i32>>) -> Vec<Word> {
    p.slots()
        .into_iter()
        .filter(|s| !s.rebus)
        .filter_map(|s| {
            let a = s.answer()?;
            let score = q.and_then(|m| m.get(&a).copied()).unwrap_or_else(|| word_quality(&a));
            (score < GOOD).then(|| Word { key: s.key.clone(), label: crate::edit::label(&s), glue: true, word: a, score, weak: true, green_paint: false, fresh: None })
        })
        .collect()
}

/// Weak complete answers of `p`, scored on the word list `o` builds.
fn weak_in(p: &Puzzle, o: &Options) -> Result<Vec<Word>> {
    Ok(weak_complete(p, Some(&qualities(p, o, std::iter::empty())?)))
}

fn set_cell(p: &mut Puzzle, x: usize, y: usize, c: char) {
    let row: Vec<char> = p.grid[y].chars().collect();
    let mut row = row;
    row[x] = c;
    p.grid[y] = row.into_iter().collect();
}

/// The region by name ("2"), from a report.
fn find<'a>(report: &'a Report, name: &str) -> Result<(usize, &'a Region)> {
    let name = name.trim().trim_start_matches(['r', 'R']);
    report.regions.iter().enumerate().find(|(_, r)| r.name == name).ok_or_else(|| anyhow!("no region {name}: this grid has regions 1 to {}", report.regions.len()))
}

/// The most fills (`OptionsReport::fills`) and words per answer (`Alternatives`) a report holds.
pub const FILLS_MAX: usize = 300;
pub const ALTERNATIVES_MAX: usize = 40;

/// The words one answer takes in a region's found fills.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alternatives {
    pub key: String,
    pub label: String,
    /// (word, quality), best fill first, each word once.
    pub words: Vec<(String, i32)>,
}

/// The letters a fill writes into empty squares.
fn fill_letters(p: &Puzzle, slots: &HashMap<String, crate::puzzle::SlotInfo>, words: &[(String, String)]) -> HashMap<(usize, usize), char> {
    let mut m = HashMap::new();
    for (k, w) in words {
        let Some(s) = slots.get(k) else { continue };
        for (i, ch) in w.chars().enumerate() {
            let (x, y) = match s.dir {
                crate::puzzle::Dir::Across => (s.x + i, s.y),
                crate::puzzle::Dir::Down => (s.x, s.y + i),
            };
            if p.cell(x, y) == '.' {
                m.insert((x, y), ch.to_ascii_uppercase());
            }
        }
    }
    m
}

/// A found fill of the region: one word per inner answer key.
#[derive(Debug, Clone)]
struct Found {
    words: Vec<(String, String)>,
    /// Quality of each word (`words::judge` on its score in the word list used).
    scores: Vec<i32>,
    /// Each word's marks (`Marks::of`): possible green paint, and its band in the history.
    marks: Vec<(bool, Option<Fresh>)>,
}

/// Green paint and history bands per word, looked up once per search (a search sees each word in
/// many fills).
#[derive(Default)]
struct Marks {
    memo: HashMap<String, (bool, Option<Fresh>)>,
}

impl Marks {
    fn of(&mut self, word: &str) -> (bool, Option<Fresh>) {
        if let Some(&m) = self.memo.get(word) {
            return m;
        }
        let m = (crate::green_paint::is_green_paint(word), words::freshness(word));
        self.memo.insert(word.to_string(), m);
        m
    }

    fn found(&mut self, scores: Vec<i32>, words: Vec<(String, String)>) -> Found {
        let marks = words.iter().map(|(_, w)| self.of(w)).collect();
        Found { words, scores, marks }
    }
}

/// A fresh word: good, not glue, and new or rare in published puzzles.
fn is_fresh(word: &str, score: i32, band: Option<Fresh>) -> bool {
    band == Some(Fresh::New) && score >= GOOD && !is_glue(word, score)
}

/// A word's quality from its score in a built word list (falls back to the default list).
fn quality_in(cfg: &engine::Cfg, word: &str) -> i32 {
    let n = words::norm(word).to_lowercase();
    let list = cfg.word_list.word_id_by_string.get(&n).map(|&id| cfg.word_list.words[n.chars().count()][id].score);
    match list {
        Some(s) => quality(word, Some(s)),
        None => word_quality(word),
    }
}

/// Qualities of the complete answers of `p` and of `extra` words, from one built list.
fn qualities<'a>(p: &Puzzle, o: &Options, extra: impl Iterator<Item = &'a str>) -> Result<HashMap<String, i32>> {
    let cfg = engine::build_config(p, o)?;
    let mut m = HashMap::new();
    for s in p.slots() {
        if let Some(a) = s.answer() {
            let q = quality_in(&cfg, &a);
            m.insert(a, q);
        }
    }
    for w in extra {
        if !m.contains_key(w) {
            m.insert(w.to_string(), quality_in(&cfg, w));
        }
    }
    Ok(m)
}

/// How good the answers are that `grid` completes and `p` leaves open, as fills are ranked: the
/// glue words, the lowest score and the mean score.
#[derive(Debug, Clone, Serialize)]
pub struct NewWords {
    pub words: usize,
    pub glue: Vec<String>,
    /// Answers that score under the good score.
    pub weak: usize,
    pub lowest: i32,
    pub mean: f32,
    /// Possible green paint among them (`green_paint.rs`).
    pub green_paint: usize,
}

pub fn new_words(p: &Puzzle, grid: &[String], o: &Options) -> Result<NewWords> {
    let mut q = p.clone();
    q.grid = grid.to_vec();
    let quality = qualities(&q, o, std::iter::empty())?;
    let mut out = NewWords { words: 0, glue: vec![], weak: 0, lowest: 0, mean: 0.0, green_paint: 0 };
    let mut scores = vec![];
    for (before, after) in p.slots().iter().zip(q.slots().iter()) {
        let (None, Some(word)) = (before.answer(), after.answer()) else { continue };
        let score = quality.get(&word).copied().unwrap_or(0);
        if crate::green_paint::is_green_paint(&word) {
            out.green_paint += 1;
        }
        if is_glue(&word, score) {
            out.glue.push(word);
        }
        scores.push(score);
    }
    out.words = scores.len();
    out.weak = scores.iter().filter(|&&q| q < crate::words::GOOD).count();
    out.lowest = scores.iter().copied().min().unwrap_or(0);
    out.mean = scores.iter().map(|&q| q.max(0) as f32).sum::<f32>() / scores.len().max(1) as f32;
    Ok(out)
}

/// What the crossing check says about a grid: room per region, and per answer the words left and
/// the best of them.
struct Look {
    consistent: bool,
    rooms: Vec<Option<f64>>,
    best: HashMap<String, (usize, Option<(String, i32)>)>,
}

fn look(q: &Puzzle, o: &Options, sp: &Split, keys: &[String]) -> Result<Look> {
    let cfg = engine::build_config(q, o)?;
    let (check, elim) = engine::check_with(q, o, &cfg);
    let lists: Vec<Vec<WordId>> = (0..cfg.slot_configs.len())
        .map(|i| if check.consistent { cfg.slot_options[i].iter().copied().filter(|&w| !elim[i].contains(w)).collect() } else { cfg.slot_options[i].clone() })
        .collect();
    let at = &sp.at;
    let rooms = flex::estimate_groups(&cfg, &lists, &q.grid, &|x, y| at.get(y).and_then(|r| r.get(x)).copied().flatten(), sp.regions.len()).into_iter().map(|f| f.map(|f| f.value)).collect();
    let slot_of: HashMap<String, usize> = (0..cfg.slot_configs.len()).map(|i| (engine::slot_key(&cfg, i), i)).collect();
    let mut best = HashMap::new();
    for k in keys {
        let Some(&i) = slot_of.get(k) else { continue };
        let list = &lists[i];
        let len = cfg.slot_configs[i].length;
        let n = if check.consistent { list.len() } else { 0 };
        let b = list
            .iter()
            .take(if check.consistent { BEST_SCAN } else { 0 })
            .map(|&w| {
                let word = &cfg.word_list.words[len][w];
                let text = word.normalized_string.to_uppercase();
                let s = quality(&text, Some(word.score));
                (text, s)
            })
            .max_by_key(|x| x.1);
        best.insert(k.clone(), (n, b));
    }
    Ok(Look { consistent: check.consistent, rooms, best })
}

// ---------------------------------------------------------------- searching a region

/// Many fast fills of one region (fill answers branched, check answers check-only).
fn fast_fills(p: &Puzzle, o: &Options, fill: &[String], check: &[String], time: Duration, relax_to: u16, marks: &mut Marks) -> Result<(Vec<Found>, bool, bool)> {
    let start = Instant::now();
    let deadline = start + time;
    let loose = Options { min_score: relax_to.min(o.min_score), quality_floor: None, relaxed: None, ..o.clone() };
    let strict = Options { quality_floor: Some(GOOD), ..loose.clone() };
    let mut found: Vec<Found> = vec![];
    let mut seen: HashSet<Vec<String>> = HashSet::new();
    let mut use_loose = false;
    let mut impossible = false;
    let (mut rounds, mut stale, mut empty) = (0u64, 0usize, 0usize);
    let mut best: Option<FoundRank> = None;
    let mut rng: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    while Instant::now() < deadline && stale < 6 {
        let base = if use_loose { &loose } else { &strict };
        // Every other round, leave out a quarter of the best fill's words.
        let avoid = match (found.first(), rounds % 2) {
            (Some(_), 1) => {
                let mut a: HashSet<String> = o.avoid.as_deref().cloned().unwrap_or_default();
                let b = found.iter().min_by(|x, y| rank_found(x).partial_cmp(&rank_found(y)).unwrap()).unwrap();
                for (_, w) in &b.words {
                    if next() % 4 == 0 {
                        a.insert(words::norm(w));
                    }
                }
                Some(Arc::new(a))
            }
            _ => o.avoid.clone(),
        };
        let plain = avoid == o.avoid;
        let opts = Options { avoid, ..base.clone() };
        let cfg = engine::build_config(p, &opts)?;
        let keys: Vec<String> = (0..cfg.slot_configs.len()).map(|i| engine::slot_key(&cfg, i)).collect();
        let mut roles = vec![Role::Wild; keys.len()];
        let mut fill_ids = vec![];
        for (i, k) in keys.iter().enumerate() {
            if fill.contains(k) {
                roles[i] = Role::Fill;
                fill_ids.push(i);
            } else if check.contains(k) {
                roles[i] = Role::Check;
            }
        }
        let mut new = 0;
        let mut proved = false;
        for i in 0..4u64 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let Some(mut s) = Search::with_roles(&cfg, &opts, rounds * 4 + i + 1, roles.clone(), &HashMap::new()) else {
                bail!("this word list has more than 64 letters");
            };
            match s.run(Some(Instant::now() + left.min(Duration::from_millis(600))), None) {
                Outcome::Filled(choices) => {
                    let mut words: Vec<(String, String)> = vec![];
                    let mut scores = vec![];
                    for &i in &fill_ids {
                        let w = &cfg.word_list.words[cfg.slot_configs[i].length][choices[i].word_id];
                        let text = w.normalized_string.to_uppercase();
                        scores.push(quality(&text, Some(w.score)));
                        words.push((keys[i].clone(), text));
                    }
                    if seen.insert(words.iter().map(|x| x.1.clone()).collect()) {
                        found.push(marks.found(scores, words));
                        new += 1;
                    }
                }
                Outcome::NoFill => {
                    proved = true;
                    break;
                }
                Outcome::Stopped => {}
            }
        }
        rounds += 1;
        if proved && plain {
            if use_loose {
                impossible = true;
                break;
            }
            use_loose = true;
            continue;
        }
        if new == 0 {
            empty += 1;
            if found.is_empty() && empty >= 2 {
                use_loose = true;
            }
        }
        // Stop after 6 rounds with no better fill.
        let b = found.iter().map(rank_found).min_by(|a, b| a.partial_cmp(b).unwrap());
        if b.is_some() && b == best {
            stale += 1;
        } else {
            stale = 0;
            best = b;
        }
    }
    Ok((found, use_loose, impossible))
}

/// One line on an option's quality: "No filler · every word 55+", or "1 filler word: ESNE · every
/// word 30+", plus filler it forces next door. The text says "filler", not "glue": these are the
/// fill's ranking rule (`is_glue`: a frequent short answer or under the top score), and "glue" on a
/// page means the display list (`wordtags::is_glue`).
pub fn cost_line(o: &RegionOption) -> String {
    let glue: Vec<&str> = o.answers.iter().filter(|a| a.glue).map(|a| a.word.as_str()).collect();
    let mut s = match glue.len() {
        0 => "No filler".to_string(),
        1 => format!("1 filler word: {}", glue[0]),
        n => format!("{n} filler words: {}", glue.join(", ")),
    };
    s += &format!(" · every word {}+", o.lowest.max(0));
    match o.forced_glue {
        0 => {}
        1 => s += " · forces 1 filler word next door",
        n => s += &format!(" · forces {n} filler words next door"),
    }
    s
}

/// How a found fill's own words rank, lower first: (glue words, green paint, -lowest score,
/// overused answers, -fresh answers, -mean). The weakest word counts more than the average; the
/// history counts only break ties between fills with equally good words.
type FoundRank = (usize, usize, i32, usize, i32, f32);

fn rank_found(f: &Found) -> FoundRank {
    let glue = f.words.iter().zip(&f.scores).filter(|((_, w), q)| is_glue(w, **q)).count();
    let green = f.marks.iter().filter(|m| m.0).count();
    let lowest = f.scores.iter().copied().min().unwrap_or(0);
    let overused = f.marks.iter().filter(|m| m.1 == Some(Fresh::Overused)).count();
    let fresh = f.words.iter().zip(&f.scores).zip(&f.marks).filter(|(((_, w), q), m)| is_fresh(w, **q, m.1)).count() as i32;
    let sum: f32 = f.scores.iter().map(|&q| q.max(0) as f32).sum();
    (glue, green, -lowest, overused, -fresh, -(sum / f.words.len().max(1) as f32))
}

/// `rank_found` order, ties by `i`.
fn cmp_found(a: &(FoundRank, usize), b: &(FoundRank, usize)) -> std::cmp::Ordering {
    a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1))
}

// ---------------------------------------------------------------- options

/// The open inner answers (keys) of a region, and its border answers.
fn region_keys(p: &Puzzle, reg: &Region) -> (Vec<String>, Vec<String>) {
    let open: HashSet<String> = p.slots().into_iter().filter(|s| !s.rebus && s.pattern.contains('.')).map(|s| s.key).collect();
    let fill = reg.inner.iter().filter(|a| open.contains(&a.key)).map(|a| a.key.clone()).collect();
    let border = reg.border.iter().map(|a| a.key.clone()).collect();
    (fill, border)
}

/// Neighbouring regions: regions that share a border answer with `r`.
fn neighbours(report: &Report, r: usize) -> Vec<usize> {
    let name = &report.regions[r].name;
    let mut out: Vec<usize> = report
        .borders
        .iter()
        .filter(|b| b.regions.contains(name))
        .flat_map(|b| b.regions.iter())
        .filter(|n| *n != name)
        .filter_map(|n| report.regions.iter().position(|g| &g.name == n))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Squares and their letters: (x, y, letter).
type Letters = Vec<(usize, usize, char)>;

/// Put an option's words into a copy of the grid.
fn with_words(p: &Puzzle, words: &[(String, String)]) -> Result<(Puzzle, Letters)> {
    let mut q = p.clone();
    let slots: HashMap<String, crate::puzzle::SlotInfo> = p.slots().into_iter().map(|s| (s.key.clone(), s)).collect();
    let mut squares = vec![];
    for (k, w) in words {
        let s = slots.get(k).ok_or_else(|| anyhow!("no answer {k}"))?;
        for (i, ch) in w.chars().enumerate() {
            let (x, y) = match s.dir {
                crate::puzzle::Dir::Across => (s.x + i, s.y),
                crate::puzzle::Dir::Down => (s.x, s.y + i),
            };
            if q.cell(x, y) == '.' {
                set_cell(&mut q, x, y, ch);
                squares.push((x, y, ch));
            }
        }
    }
    squares.sort_by_key(|&(x, y, _)| (y, x));
    squares.dedup();
    Ok((q, squares))
}

/// Measure one fill of region `r`.
#[allow(clippy::too_many_arguments)]
fn measure(p: &Puzzle, o: &Options, sp: &Split, report: &Report, r: usize, near: &[usize], f: &Found, labels: &HashMap<String, String>, others: &[String], budget: usize, spent: usize) -> Result<(RegionOption, Puzzle)> {
    let (q, squares) = with_words(p, &f.words)?;
    let reg = &report.regions[r];
    let border: Vec<&Answer> = reg.border.iter().collect();
    let mut keys: Vec<String> = border.iter().map(|a| a.key.clone()).collect();
    keys.extend(others.iter().cloned());
    let lk = look(&q, o, sp, &keys)?;
    let answers: Vec<Word> = f
        .words
        .iter()
        .zip(&f.scores)
        .zip(&f.marks)
        .map(|(((k, w), &score), &(green_paint, fresh))| Word {
            key: k.clone(),
            label: labels.get(k).cloned().unwrap_or_default(),
            glue: is_glue(w, score),
            word: w.clone(),
            score,
            weak: score < GOOD,
            green_paint,
            fresh,
        })
        .collect();
    let weak = answers.iter().filter(|a| a.weak).count();
    let penalty = answers.iter().filter(|a| a.weak).map(|a| (GOOD - a.score).max(1)).sum();
    let mean = if answers.is_empty() { 0.0 } else { answers.iter().map(|a| a.score.max(0) as f32).sum::<f32>() / answers.len() as f32 };
    let qslots: HashMap<String, String> = q.slots().into_iter().map(|s| (s.key.clone(), s.pattern)).collect();
    let pslots: HashMap<String, String> = p.slots().into_iter().map(|s| (s.key.clone(), s.pattern)).collect();
    let mut glue = vec![];
    for a in &border {
        // Only border answers still open before this option count as glue it forces.
        if !pslots.get(&a.key).is_some_and(|s| s.contains('.')) {
            continue;
        }
        let pat = qslots.get(&a.key).cloned().unwrap_or_default();
        let (n, best) = lk.best.get(&a.key).cloned().unwrap_or((0, None));
        let (best, best_score) = match best {
            Some((w, s)) => (Some(w), Some(s)),
            None => (None, None),
        };
        let forced_weak = best_score.is_none_or(|s| s < GOOD);
        let forced_glue = match (&best, best_score) {
            (Some(w), Some(s)) => is_glue(w, s),
            _ => true,
        };
        glue.push(Glue { key: a.key.clone(), label: a.label.clone(), pattern: pat.replace('.', "_"), words: n, best, best_score, forced_weak, forced_glue });
    }
    let glue_weak = glue.iter().filter(|g| g.forced_weak).count();
    let glue_penalty = glue.iter().map(|g| (GOOD - g.best_score.unwrap_or(0)).max(0)).sum();
    let nb: Vec<Neighbour> = near
        .iter()
        .map(|&n| {
            let after = if lk.consistent { lk.rooms.get(n).copied().flatten() } else { Some(0.0) };
            Neighbour { region: report.regions[n].name.clone(), before: report.regions[n].room, after, difficulty_after: region::difficulty(after).to_string() }
        })
        .collect();
    let room_after = nb.iter().filter_map(|n| n.after).min_by(|a, b| a.total_cmp(b));
    let keeps = lk.consistent && glue.iter().all(|g| g.words > 0) && nb.iter().all(|n| n.after.is_none_or(|v| v > 0.0));
    let elsewhere = others.iter().filter(|k| lk.best.get(*k).is_some_and(|(_, b)| b.as_ref().is_none_or(|b| b.1 < GOOD))).count();
    let forecast = spent + weak + glue_weak + elsewhere;
    let forced_glue = glue.iter().filter(|g| g.forced_glue).count();
    let mut opt = RegionOption {
        rank: 0,
        green_paint: answers.iter().filter(|a| a.green_paint).count(),
        overused: 0,
        fresh: 0,
        forced_glue,
        squares,
        mean,
        weak,
        penalty,
        glue,
        glue_weak,
        glue_penalty,
        neighbours: nb,
        room_after,
        keeps_neighbours: keeps,
        rest: if lk.consistent { Rest::Fits } else { Rest::Fails },
        forecast,
        forecast_exact: false,
        over_budget: forecast as i64 - budget as i64,
        glue_words: answers.iter().filter(|a| a.glue).count(),
        lowest: answers.iter().map(|a| a.score).min().unwrap_or(0),
        answers,
    };
    count_fresh(&mut opt);
    Ok((opt, q))
}

/// Set an option's `overused` and `fresh` counts from its answers' history bands.
fn count_fresh(o: &mut RegionOption) {
    o.overused = o.answers.iter().filter(|a| a.fresh == Some(Fresh::Overused)).count();
    o.fresh = o.answers.iter().filter(|a| is_fresh(&a.word, a.score, a.fresh)).count();
}

/// The room band (dead ... roomy) of a neighbour's room, worst first: a coarse step for ranking, so
/// fresh words can break ties between options that leave about the same room.
fn room_band(v: Option<f64>) -> u8 {
    match v {
        Some(v) if v <= 0.0 => 0,
        Some(v) if v < flex::TIGHT => 1,
        Some(v) if v < flex::ROOMY => 2,
        Some(v) if v < 1.5 => 3,
        _ => 4,
    }
}

/// Order options. Ties keep the order they came in.
///
/// Balanced: keeps every neighbour fillable; then the fewest glue words (here and forced next
/// door); then the least green paint; then the best lowest score; then a checked rest within the
/// budget; then the fewest weak answers; then the fewest overused answers; then the most room next
/// door by band; then the most fresh answers; then the most room; then the best mean. Green paint
/// and the history only order options that are equal on the steps before them, so they never trade
/// a fill for a weaker one.
pub fn sort_options(v: &mut [RegionOption], sort: Sort) {
    // A rest check that found a fill within the budget beats no check; one over the budget comes after.
    let proven = |o: &RegionOption| if !o.forecast_exact { 1 } else if o.over_budget <= 0 { 0 } else { 2 };
    let room = |o: &RegionOption| o.room_after.unwrap_or(f64::INFINITY);
    match sort {
        Sort::Balanced => v.sort_by(|a, b| {
            b.keeps_neighbours
                .cmp(&a.keeps_neighbours)
                .then((a.glue_words + a.forced_glue).cmp(&(b.glue_words + b.forced_glue)))
                .then(a.green_paint.cmp(&b.green_paint))
                .then(b.lowest.cmp(&a.lowest))
                .then(proven(a).cmp(&proven(b)))
                .then((a.weak + a.glue_weak).cmp(&(b.weak + b.glue_weak)))
                .then(a.overused.cmp(&b.overused))
                .then(room_band(b.room_after).cmp(&room_band(a.room_after)))
                .then(b.fresh.cmp(&a.fresh))
                .then(room(b).total_cmp(&room(a)))
                .then(b.mean.total_cmp(&a.mean))
        }),
        Sort::Words => v.sort_by(|a, b| {
            a.glue_words
                .cmp(&b.glue_words)
                .then(a.green_paint.cmp(&b.green_paint))
                .then(b.lowest.cmp(&a.lowest))
                .then(a.weak.cmp(&b.weak))
                .then(a.overused.cmp(&b.overused))
                .then(a.penalty.cmp(&b.penalty))
                .then(b.fresh.cmp(&a.fresh))
                .then(b.mean.total_cmp(&a.mean))
        }),
        Sort::Room => v.sort_by(|a, b| b.keeps_neighbours.cmp(&a.keeps_neighbours).then(room(b).total_cmp(&room(a))).then((a.weak + a.glue_weak).cmp(&(b.weak + b.glue_weak)))),
    }
    for (i, o) in v.iter_mut().enumerate() {
        o.rank = i + 1;
    }
}

/// Rank a report's options again with history bands from the host, for a host that looks words up
/// after the search (the browser asks a website): sets each answer's band where `band` knows it,
/// counts the options' overused and fresh answers, and sorts them in the report's order.
pub fn rerank(r: &mut OptionsReport, band: &dyn Fn(&str) -> Option<Fresh>) {
    for o in &mut r.options {
        for a in &mut o.answers {
            if let Some(b) = band(&words::norm(&a.word)) {
                a.fresh = Some(b);
            }
        }
        count_fresh(o);
    }
    sort_options(&mut r.options, r.sort);
}

/// Check the rest of the grid with an option in: a fill, a proof of none, or no answer in time.
/// Gives the fill's weak answers (every answer of the grid) when one is found.
pub fn check_rest(q: &Puzzle, o: &Options, seconds: Duration) -> Result<(Rest, Option<usize>)> {
    if !q.grid.iter().any(|r| r.contains('.')) {
        return Ok((Rest::Checked, Some(weak_in(q, o)?.len())));
    }
    let loose = Options { min_score: region::RELAX_TO.min(o.min_score), quality_floor: None, relaxed: None, ..o.clone() };
    let first = engine::fill_search(q, o, seconds / 2, 0, None, false)?;
    let r = match first.status {
        FillStatus::Filled => first,
        _ => letters::fill(q, &loose, seconds / 2, 0, None)?,
    };
    Ok(match (r.status, r.grid) {
        (FillStatus::Filled, Some(g)) => {
            let mut full = q.clone();
            full.grid = g;
            (Rest::Checked, Some(weak_in(&full, o)?.len()))
        }
        (FillStatus::Impossible, _) => (Rest::Fails, None),
        _ => (Rest::Fits, None),
    })
}

/// The options for one region of `p`: found, measured, ranked.
pub fn region_options(p: &Puzzle, o: &Options, name: &str, ask: &Ask) -> Result<OptionsReport> {
    let start = Instant::now();
    let report = region::map(p, o)?;
    let sp = region::split(p);
    let (r, reg) = find(&report, name)?;
    if reg.empty == 0 {
        bail!("region {} is already filled", reg.name);
    }
    let (fill, border) = region_keys(p, reg);
    // Every other answer of the region's part of the grid is checked (kept fillable by the
    // crossing check), not only the border: the search never picks their words, but a fill that
    // leaves one of them with no word is not an option. Parts walled off by black squares can't
    // be touched by this region, so a dead end there doesn't block it.
    let fill_set: HashSet<&String> = fill.iter().collect();
    let part = reg.squares.iter().find_map(|&(x, y)| sp.at[y][x]).map(|i| sp.regions[i].part);
    let same_part: HashSet<&String> = sp
        .answers
        .iter()
        .filter(|(_, sq)| sq.iter().any(|&(x, y)| sp.at[y][x].is_none_or(|i| Some(sp.regions[i].part) == part)))
        .map(|(a, _)| &a.key)
        .collect();
    let check: Vec<String> = p.slots().into_iter().filter(|s| !s.rebus && !fill_set.contains(&s.key) && same_part.contains(&s.key)).map(|s| s.key).collect();
    let budget = ask.budget.unwrap_or_else(|| default_budget(p));
    let spent_words = weak_in(p, o)?;
    let spent = spent_words.len();
    let time = Duration::from_secs_f64(ask.seconds.clamp(0.2, 600.0));
    let list = reg.tough && reg.log_fills.is_some_and(|l| l <= LIST_MAX_LOG);
    // Quality first: climb down the score ladder. At each bar, every new word (and every word the
    // rest of this part of the grid can still take) scores at least the bar. The first bar with
    // any fill wins. Below the ladder, the usual search.
    //
    // Each bar still to try gets an even share of the time left, so a bar that is proved empty
    // (or one above the list's top score) hands its time on and a lower bar always gets a turn.
    // At a bar the plain search runs first: when it proves there is no fill, the bar is done.
    // When its fills have glue, the time left for the bar looks for fills without the glue list,
    // then without crosswordese too; what they find ranks first. Those searches also leave out the
    // green paint found so far, so a fill without it can rank first.
    let deadline = start + time;
    let mut marks = Marks::default();
    let mut bar = None;
    let mut got: Option<(Vec<Found>, bool, bool, &'static str)> = None;
    let bars: Vec<u16> = LADDER.iter().copied().filter(|&b| b > o.min_score).collect();
    'ladder: for (at, &b) in bars.iter().enumerate() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left < Duration::from_millis(200) {
            break;
        }
        let bar_end = Instant::now() + left / (bars.len() - at) as u32;
        let mut all: Vec<Found> = vec![];
        let mut whole = false;
        for step in 0..3 {
            let mut avoid = match step {
                0 => o.avoid.clone(),
                1 => glue_avoid(o),
                _ => crosswordese_avoid(o),
            };
            let green: Vec<String> = all.iter().flat_map(|f| f.words.iter().zip(&f.marks).filter(|(_, m)| m.0).map(|((_, w), _)| words::norm(w))).collect();
            if step > 0 && !green.is_empty() {
                let mut a: HashSet<String> = avoid.as_deref().cloned().unwrap_or_default();
                a.extend(green);
                avoid = Some(Arc::new(a));
            }
            let left = bar_end.saturating_duration_since(Instant::now());
            if left < Duration::from_millis(100) {
                break;
            }
            // The plain search leaves half its bar's time for the stricter lists.
            let left = if step == 0 { left.mul_f64(0.5).max(Duration::from_millis(200)) } else { left.mul_f64(if step == 1 { 0.5 } else { 1.0 }) };
            let ob = Options { min_score: b, quality_floor: None, relaxed: None, avoid, ..o.clone() };
            let (found, complete, proved) = if list {
                let req = RegionRequest { fill: fill.clone(), check: check.clone(), cap: CAP, keep: CAP, ..Default::default() };
                let rep = letters::region_fills(p, &ob, &req, left, None)?;
                let q = qualities(p, o, rep.fills.iter().flat_map(|f| f.answers.iter().map(|a| a.1.as_str())))?;
                let proved = rep.found == 0 && rep.complete;
                (rep.fills.into_iter().map(|f| marks.found(f.answers.iter().map(|a| q.get(&a.1).copied().unwrap_or(0)).collect::<Vec<_>>(), f.answers)).collect::<Vec<_>>(), rep.complete, proved)
            } else {
                let (found, _, impossible) = fast_fills(p, &ob, &fill, &check, left, b, &mut marks)?;
                (found, false, impossible)
            };
            if found.is_empty() {
                // No fill from the plain search: on to the next bar. A stricter list that finds
                // none leaves the fills on hand.
                if step == 0 && !proved && all.is_empty() {
                    continue 'ladder;
                }
                break;
            }
            if step == 0 {
                whole = complete;
                all = found;
            } else {
                let seen: HashSet<Vec<String>> = all.iter().map(|f| f.words.iter().map(|w| w.1.clone()).collect()).collect();
                all.extend(found.into_iter().filter(|f| !seen.contains(&f.words.iter().map(|w| w.1.clone()).collect::<Vec<_>>())));
            }
            // A fill with no glue and no green paint: the stricter lists have nothing better to add.
            if all.iter().any(|f| matches!(rank_found(f), (0, 0, ..))) {
                break;
            }
        }
        if !all.is_empty() {
            bar = Some(b);
            got = Some((all, whole, false, if list { "every" } else { "sample" }));
            break 'ladder;
        }
    }
    let time = deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
    let (found, complete, weaker, method) = if let Some(g) = got {
        g
    } else if list {
        let req = RegionRequest { fill: fill.clone(), check: check.clone(), cap: CAP, keep: CAP, ..Default::default() };
        let rep = letters::region_fills(p, o, &req, time, None)?;
        let (rep, weaker) = if rep.found == 0 && rep.complete {
            let loose = Options { min_score: region::RELAX_TO.min(o.min_score), quality_floor: None, relaxed: None, ..o.clone() };
            (letters::region_fills(p, &loose, &req, time, None)?, true)
        } else {
            (rep, false)
        };
        let q = qualities(p, o, rep.fills.iter().flat_map(|f| f.answers.iter().map(|a| a.1.as_str())))?;
        let found: Vec<Found> = rep.fills.into_iter().map(|f| marks.found(f.answers.iter().map(|a| q.get(&a.1).copied().unwrap_or(0)).collect(), f.answers)).collect();
        (found, rep.complete, weaker, "every")
    } else {
        let (found, weaker, impossible) = fast_fills(p, o, &fill, &check, time, region::RELAX_TO, &mut marks)?;
        (found, impossible, weaker, "sample")
    };
    let total = found.len();
    // Measure the best by their own words first.
    let mut ranked: Vec<(FoundRank, usize)> = found.iter().enumerate().map(|(i, f)| (rank_found(f), i)).collect();
    ranked.sort_by(cmp_found);
    let want = if ask.limit == 0 { MEASURE_MAX } else { ask.limit.clamp(30, MEASURE_MAX) };
    let labels: HashMap<String, String> = report.regions.iter().flat_map(|g| g.inner.iter().chain(&g.border)).map(|a| (a.key.clone(), a.label.clone())).collect();
    let near = neighbours(&report, r);
    let mine: HashSet<&String> = fill.iter().chain(&border).collect();
    let others: Vec<String> = p.slots().into_iter().filter(|s| !s.rebus && s.pattern.contains('.') && !mine.contains(&s.key)).map(|s| s.key).collect();
    let mut opts = vec![];
    let mut grids = vec![];
    for &(_, i) in ranked.iter().take(want) {
        let (opt, q) = measure(p, o, &sp, &report, r, &near, &found[i], &labels, &others, budget, spent)?;
        opts.push(opt);
        grids.push(q);
    }
    // Sort, check the rest for the first few, sort again (a proved failure drops).
    let mut idx: Vec<usize> = (0..opts.len()).collect();
    let order = |opts: &mut Vec<RegionOption>, idx: &mut Vec<usize>, sort: Sort| {
        let mut pairs: Vec<(RegionOption, usize)> = opts.drain(..).zip(idx.drain(..)).collect();
        let mut v: Vec<RegionOption> = pairs.iter().map(|x| x.0.clone()).collect();
        // Stable sort of the pairs by the same rule.
        sort_options(&mut v, sort);
        let mut used = vec![false; pairs.len()];
        let mut out_idx = vec![];
        for o in &v {
            let j = (0..pairs.len()).find(|&j| !used[j] && pairs[j].0.squares == o.squares).unwrap();
            used[j] = true;
            out_idx.push(pairs[j].1);
        }
        pairs.clear();
        *opts = v;
        *idx = out_idx;
    };
    order(&mut opts, &mut idx, ask.sort);
    let rest_time = Duration::from_secs_f64(ask.rest_seconds.clamp(0.2, 120.0));
    let mut checked = 0;
    for k in 0..opts.len() {
        if checked >= ask.check_rest {
            break;
        }
        if opts[k].rest == Rest::Fails {
            continue;
        }
        checked += 1;
        let (rest, weak) = check_rest(&grids[idx[k]], o, rest_time)?;
        opts[k].rest = rest;
        if rest == Rest::Fails {
            opts[k].keeps_neighbours = false;
        }
        if let Some(w) = weak {
            opts[k].forecast = w;
            opts[k].forecast_exact = true;
            opts[k].over_budget = w as i64 - budget as i64;
        }
    }
    if checked > 0 {
        order(&mut opts, &mut idx, ask.sort);
    }
    if ask.limit > 0 {
        opts.truncate(ask.limit);
    }
    // The found fills as letters, and each answer's words, best fill first.
    let slots: HashMap<String, crate::puzzle::SlotInfo> = p.slots().into_iter().map(|s| (s.key.clone(), s)).collect();
    let mut cells: Vec<(usize, usize)> = reg.squares.iter().copied().filter(|&(x, y)| p.cell(x, y) == '.').collect();
    cells.sort_by_key(|&(x, y)| (y, x));
    let fills: Vec<String> = ranked
        .iter()
        .take(FILLS_MAX)
        .map(|&(_, i)| {
            let m = fill_letters(p, &slots, &found[i].words);
            cells.iter().map(|c| m.get(c).copied().unwrap_or('.')).collect()
        })
        .collect();
    let fills_glue: Vec<Vec<String>> = ranked
        .iter()
        .take(FILLS_MAX)
        .map(|&(_, i)| found[i].words.iter().zip(&found[i].scores).filter(|((_, w), q)| is_glue(w, **q)).map(|((_, w), _)| w.to_uppercase()).collect())
        .collect();
    let mut alternatives: Vec<Alternatives> = fill.iter().map(|k| Alternatives { key: k.clone(), label: labels.get(k).cloned().unwrap_or_default(), words: vec![] }).collect();
    let at: HashMap<&String, usize> = fill.iter().enumerate().map(|(i, k)| (k, i)).collect();
    let mut seen: Vec<HashSet<String>> = vec![HashSet::new(); fill.len()];
    for &(_, i) in &ranked {
        for ((k, w), &q) in found[i].words.iter().zip(&found[i].scores) {
            let Some(&j) = at.get(k) else { continue };
            if alternatives[j].words.len() < ALTERNATIVES_MAX && seen[j].insert(w.to_uppercase()) {
                alternatives[j].words.push((w.to_uppercase(), q));
            }
        }
    }
    let summary = summary(reg, method, total, complete, weaker);
    let stuck = if total == 0 && ask.why {
        let preview: HashSet<(usize, usize)> = ask.preview.iter().copied().collect();
        Some(why_stuck(p, o, &sp, &report, r, &fill, &check, &preview, Duration::from_secs_f64(WHY_SECONDS))?)
    } else {
        None
    };
    Ok(OptionsReport {
        region: reg.name.clone(),
        place: reg.place.clone(),
        difficulty: reg.difficulty.to_string(),
        method: method.to_string(),
        found: total,
        complete,
        weaker_words: weaker,
        bar,
        seconds: start.elapsed().as_secs_f32(),
        sort: ask.sort,
        budget,
        spent: spent_words,
        options: opts,
        cells,
        fills,
        fills_glue,
        alternatives,
        summary,
        stuck,
    })
}

// ---------------------------------------------------------------- why a region is stuck

/// What keeps a stuck region from filling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    /// Letters a fill of the region next door put in it: another fill there frees this region.
    Neighbour,
    /// Letters already in the grid: other letters there free this region.
    Letters,
    /// No word fits its letters.
    NoWord,
    /// The search fails most often where it crosses the region.
    Crossing,
}

/// A crossing answer that keeps a region from filling.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Blocker {
    pub key: String,
    pub label: String,
    /// Its letters now, `_` for an empty square.
    pub pattern: String,
    pub block: Block,
    /// The region next door whose fill put letters in it (`Block::Neighbour`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
}

/// Why a region has no fill.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stuck {
    /// Where the search fails, 0 to 1 per square (rows, then columns), like autofill's hotspots.
    pub heat: Vec<Vec<f32>>,
    /// The answers that block it, likeliest first (at most `BLOCKERS_MAX`).
    pub blockers: Vec<Blocker>,
}

pub const BLOCKERS_MAX: usize = 4;

/// Why region `r` of `p` has no fill, with words down to `region::RELAX_TO`. Tests each border
/// answer: does the region fill with that answer's letters outside it cleared? First only the
/// letters in `preview` (a fill of the region next door), then the letters already in the grid.
/// With no single answer to blame: an answer no word fits, the user's letters inside the region, or
/// the crossing where the search fails most.
#[allow(clippy::too_many_arguments)]
fn why_stuck(p: &Puzzle, o: &Options, sp: &Split, report: &Report, r: usize, fill: &[String], check: &[String], preview: &HashSet<(usize, usize)>, time: Duration) -> Result<Stuck> {
    let end = Instant::now() + time;
    let loose = Options { min_score: region::RELAX_TO.min(o.min_score), quality_floor: None, relaxed: None, ..o.clone() };
    let reg = &report.regions[r];
    let inside: HashSet<(usize, usize)> = reg.squares.iter().copied().collect();
    // One search of the region on `q` until `until`: Some(fills) when it settles, and with `heat`
    // the heat of its dead ends and the crossing where they are worst.
    let run = |q: &Puzzle, until: Instant, heat: bool| -> Result<(Option<bool>, Option<engine::Heat>, Option<(String, String)>)> {
        let cfg = engine::build_config(q, &loose)?;
        let keys: Vec<String> = (0..cfg.slot_configs.len()).map(|i| engine::slot_key(&cfg, i)).collect();
        let roles = keys.iter().map(|k| if fill.contains(k) { Role::Fill } else if check.contains(k) { Role::Check } else { Role::Wild }).collect();
        let Some(mut s) = Search::with_roles(&cfg, &loose, 0, roles, &HashMap::new()) else {
            bail!("this word list has more than 64 letters");
        };
        let fills = match s.run(Some(until), None) {
            Outcome::Filled(_) => Some(true),
            Outcome::NoFill => Some(false),
            Outcome::Stopped => None,
        };
        if !heat {
            return Ok((fills, None, None));
        }
        let values: HashMap<usize, f32> = s.wipeouts.iter().enumerate().filter(|(_, v)| **v > 0.0).map(|(i, v)| (i, *v)).collect();
        let h = engine::heat_for(q, &cfg, &values);
        let mine = |x: usize, y: usize| inside.contains(&(x, y));
        let worst = region::worst_crossing(&cfg, &s.wipeouts, Some(&mine)).map(|(a, b)| (keys[a].clone(), keys[b].clone()));
        Ok((fills, Some(h), worst))
    };
    let first = Instant::now() + (time / 4).min(Duration::from_secs(1));
    let (_, h, worst) = run(p, first, true)?;
    // The heat, or the region's empty squares when the search left none.
    let mut heat = h.map(|h| h.grid).filter(|g| g.iter().flatten().any(|v| *v > 0.0)).unwrap_or_default();
    if heat.is_empty() {
        heat = vec![vec![0.0; p.width()]; p.height()];
        for &(x, y) in &reg.squares {
            if p.cell(x, y) == '.' {
                heat[y][x] = 0.5;
            }
        }
    }
    let squares_of: HashMap<&str, &Vec<(usize, usize)>> = sp.answers.iter().map(|(a, sq)| (a.key.as_str(), sq)).collect();
    let pattern = |q: &Puzzle, key: &str| -> String { squares_of.get(key).map(|sq| sq.iter().map(|&(x, y)| if q.cell(x, y) == '.' { '_' } else { q.cell(x, y) }).collect()).unwrap_or_default() };
    let label_of = |key: &str| -> String { reg.inner.iter().chain(&reg.border).find(|a| a.key == key).map(|a| a.label.clone()).or_else(|| report.regions.iter().flat_map(|g| g.inner.iter().chain(&g.border)).find(|a| a.key == key).map(|a| a.label.clone())).unwrap_or_else(|| key.to_string()) };
    let blocker = |key: &str, block: Block, region: Option<String>| Blocker { key: key.to_string(), label: label_of(key), pattern: pattern(p, key), block, region };
    let cleared = |sq: &[(usize, usize)]| {
        let mut q = p.clone();
        for &(x, y) in sq {
            set_cell(&mut q, x, y, '.');
        }
        q
    };
    let mut blockers: Vec<Blocker> = vec![];
    // An answer here that no word fits.
    let mine: HashSet<&str> = reg.inner.iter().chain(&reg.border).map(|a| a.key.as_str()).collect();
    for s in engine::check(p, &loose)?.slots {
        if s.pattern_matches == 0 && mine.contains(s.key.as_str()) && blockers.len() < BLOCKERS_MAX {
            blockers.push(blocker(&s.key, Block::NoWord, None));
        }
    }
    if !blockers.is_empty() {
        return Ok(Stuck { heat, blockers });
    }
    // Each border answer's letters outside the region: a neighbour's fill, then the grid's letters.
    let region_at = |x: usize, y: usize| sp.at.get(y).and_then(|row| row.get(x)).copied().flatten().and_then(|i| report.regions.get(i)).map(|g| g.name.clone());
    let tests: Vec<(&str, Vec<(usize, usize)>, Vec<(usize, usize)>)> = reg
        .border
        .iter()
        .filter_map(|a| {
            let sq = squares_of.get(a.key.as_str())?;
            let outside: Vec<(usize, usize)> = sq.iter().copied().filter(|s| !inside.contains(s) && p.cell(s.0, s.1) != '.').collect();
            let (prev, own): (Vec<_>, Vec<_>) = outside.into_iter().partition(|s| preview.contains(s));
            (!prev.is_empty() || !own.is_empty()).then_some((a.key.as_str(), prev, own))
        })
        .collect();
    let n_tests: usize = tests.iter().map(|t| usize::from(!t.1.is_empty()) + usize::from(!t.2.is_empty())).sum::<usize>() + 1;
    let mut done = 0;
    let slice = |done: usize| {
        let left = end.saturating_duration_since(Instant::now());
        Instant::now() + (left / (n_tests - done).max(1) as u32).min(Duration::from_millis(600))
    };
    for (key, prev, own) in &tests {
        if blockers.len() >= BLOCKERS_MAX || Instant::now() >= end {
            break;
        }
        if !prev.is_empty() {
            let freed = run(&cleared(prev), slice(done), false)?.0 == Some(true);
            done += 1;
            if freed {
                blockers.push(blocker(key, Block::Neighbour, prev.iter().find_map(|&(x, y)| region_at(x, y))));
                continue;
            }
        }
        if !own.is_empty() {
            let all: Vec<(usize, usize)> = prev.iter().chain(own).copied().collect();
            let freed = run(&cleared(&all), slice(done), false)?.0 == Some(true);
            done += 1;
            if freed {
                blockers.push(blocker(key, Block::Letters, None));
            }
        }
    }
    // The user's letters inside the region.
    if blockers.is_empty() && Instant::now() < end {
        let own: Vec<(usize, usize)> = reg.squares.iter().copied().filter(|&(x, y)| p.cell(x, y) != '.' && !preview.contains(&(x, y))).collect();
        if !own.is_empty() && run(&cleared(&own), slice(done), false)?.0 == Some(true) {
            for a in &reg.inner {
                let has = squares_of.get(a.key.as_str()).is_some_and(|sq| sq.iter().any(|s| own.contains(s)));
                if has && blockers.len() < BLOCKERS_MAX {
                    blockers.push(blocker(&a.key, Block::Letters, None));
                }
            }
        }
    }
    if blockers.is_empty() {
        if let Some((a, b)) = worst {
            blockers.push(blocker(&a, Block::Crossing, None));
            blockers.push(blocker(&b, Block::Crossing, None));
        }
    }
    Ok(Stuck { heat, blockers })
}

fn summary(reg: &Region, method: &str, found: usize, complete: bool, weaker: bool) -> String {
    let weak = if weaker { " It needs weaker words." } else { "" };
    let n = |n: usize| if n == 1 { "1 way".to_string() } else { format!("{} ways", region::about((n as f64).ln())) };
    match (method, found, complete) {
        (_, 0, true) => format!("Region {} has no fill with the letters around it now.", reg.name),
        (_, 0, false) => format!("No fill found for region {} in the time. It may still have one.", reg.name),
        ("every", n_, true) => format!("Region {} has exactly {} to fill it.{weak}", reg.name, n(n_)),
        ("every", n_, false) => format!("Region {}: {} found so far (not every one).{weak}", reg.name, n(n_)),
        (_, n_, _) => format!("Region {}: the best of {} found.{weak}", reg.name, n(n_)),
    }
}

// ---------------------------------------------------------------- using an option

/// Letters to try in a seam square, most words first.
const SEAM_TRIES: usize = 6;

/// Fill each empty seam square on region `r`'s border answers: the letter that leaves the answers
/// through it the most words that also passes the crossing check. A square stays
/// empty if no letter does.
pub fn take_seams(q: &mut Puzzle, o: &Options, sp: &Split, report: &Report, r: usize) -> Result<Vec<(usize, usize, char)>> {
    let keys: HashSet<&String> = report.regions[r].border.iter().map(|a| &a.key).collect();
    let mut seams: Vec<(usize, usize)> = sp.answers.iter().filter(|(a, _)| keys.contains(&a.key)).flat_map(|(_, sq)| sq.iter().copied()).filter(|&(x, y)| sp.at[y][x].is_none()).collect();
    seams.sort_by_key(|&(x, y)| (y, x));
    seams.dedup();
    let mut out = vec![];
    for (x, y) in seams {
        if q.cell(x, y) != '.' {
            continue;
        }
        let cfg = engine::build_config(q, o)?;
        let (check, elim) = engine::check_with(q, o, &cfg);
        if !check.consistent {
            break;
        }
        let mut sides = vec![];
        for sc in &cfg.slot_configs {
            if let Some(pos) = sc.cell_coords().iter().position(|&c| c == (x, y)) {
                sides.push((sc.id, pos, sc.length));
            }
        }
        let glyphs = cfg.word_list.glyphs.len();
        let mut ranked: Vec<(f64, char)> = vec![];
        for g in 0..glyphs {
            let mut prod = 1.0f64;
            for &(s, pos, len) in &sides {
                let n = cfg.slot_options[s].iter().filter(|&&w| !elim[s].contains(w) && cfg.word_list.words[len][w].glyphs[pos] as usize == g).count();
                prod *= n as f64;
            }
            if prod > 0.0 {
                ranked.push((prod, cfg.word_list.glyphs[g].to_ascii_uppercase()));
            }
        }
        drop(cfg);
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        // The most words is not enough: the letter must also pass the crossing check of the whole
        // grid (two answers can each keep words but none that fit together).
        for &(_, ch) in ranked.iter().take(SEAM_TRIES) {
            set_cell(q, x, y, ch);
            if engine::check(q, o)?.consistent {
                out.push((x, y, ch));
                break;
            }
            set_cell(q, x, y, '.');
        }
    }
    Ok(out)
}

/// What filling a region did.
#[derive(Debug, Clone, Serialize)]
pub struct Filled {
    pub region: String,
    /// The grid after.
    pub grid: Vec<String>,
    /// Letters written: the option's, then seam squares taken.
    pub squares: Vec<(usize, usize, char)>,
    pub seams: Vec<(usize, usize, char)>,
    /// Squares locked ("x,y"), when asked.
    pub locked: Vec<String>,
    /// The option used.
    pub option: Option<RegionOption>,
    /// Options there were to pick from.
    pub of: usize,
}

/// Write letters (an option's squares) into region `name`, take its seam squares, and lock the
/// region if asked. Letters already in the grid stay; a square outside the region is refused.
pub fn use_letters(p: &Puzzle, o: &Options, name: &str, letters: &[(usize, usize, char)], lock: bool) -> Result<(Puzzle, Filled)> {
    let report = region::map(p, o)?;
    let sp = region::split(p);
    let (r, reg) = find(&report, name)?;
    let mine: HashSet<(usize, usize)> = reg.squares.iter().copied().collect();
    let mut q = p.clone();
    let mut squares = vec![];
    for &(x, y, ch) in letters {
        if !mine.contains(&(x, y)) {
            bail!("square {x},{y} is not in region {}", reg.name);
        }
        if q.cell(x, y) == '.' {
            set_cell(&mut q, x, y, ch.to_ascii_uppercase());
            squares.push((x, y, ch.to_ascii_uppercase()));
        }
    }
    let seams = take_seams(&mut q, o, &sp, &report, r)?;
    q.tidy();
    let locked = if lock { lock_squares(&mut q, &reg.squares, true) } else { vec![] };
    let name = reg.name.clone();
    Ok((q.clone(), Filled { region: name, grid: q.grid.clone(), squares, seams, locked, option: None, of: 0 }))
}

/// Fill region `name` with option `pick` (1 = first in the order asked for).
pub fn fill_region(p: &Puzzle, o: &Options, name: &str, ask: &Ask, pick: usize, lock: bool) -> Result<(Puzzle, Filled)> {
    let ask = Ask { limit: ask.limit.max(pick), ..ask.clone() };
    let rep = region_options(p, o, name, &ask)?;
    let Some(opt) = rep.options.get(pick.max(1) - 1).cloned() else {
        if rep.options.is_empty() {
            bail!("{}", rep.summary);
        }
        bail!("region {} has only {} option(s)", rep.region, rep.options.len());
    };
    let (q, mut f) = use_letters(p, o, name, &opt.squares, lock)?;
    f.of = rep.found;
    f.option = Some(opt);
    Ok((q, f))
}

/// Lock (or unlock) the filled squares among `squares`. Returns the squares changed.
fn lock_squares(p: &mut Puzzle, squares: &[(usize, usize)], on: bool) -> Vec<String> {
    let mut changed = vec![];
    for &(x, y) in squares {
        let k = square_key(x, y);
        let c = p.cell(x, y);
        let done = if on { c != '.' && c != '#' && p.locked.insert(k.clone()) } else { p.locked.remove(&k) };
        if done {
            changed.push(k);
        }
    }
    changed
}

/// Lock or unlock a region's filled squares.
pub fn lock_region(p: &mut Puzzle, name: &str, on: bool) -> Result<(String, Vec<String>)> {
    let sp = region::split(p);
    let idx: usize = name.trim().trim_start_matches(['r', 'R']).parse().ok().filter(|&n: &usize| n >= 1 && n <= sp.regions.len()).ok_or_else(|| anyhow!("no region {name}: this grid has regions 1 to {}", sp.regions.len()))?;
    let sq = sp.regions[idx - 1].squares.clone();
    let changed = lock_squares(p, &sq, on);
    let word = if on { "Locked" } else { "Unlocked" };
    Ok((format!("{word} {} square(s) in region {idx}.", changed.len()), changed))
}

/// Clear a region's letters (locked squares keep theirs).
pub fn clear_region(p: &mut Puzzle, name: &str) -> Result<(String, usize, usize)> {
    let sp = region::split(p);
    let idx: usize = name.trim().trim_start_matches(['r', 'R']).parse().ok().filter(|&n: &usize| n >= 1 && n <= sp.regions.len()).ok_or_else(|| anyhow!("no region {name}: this grid has regions 1 to {}", sp.regions.len()))?;
    let (mut cleared, mut kept) = (0, 0);
    for &(x, y) in &sp.regions[idx - 1].squares {
        let c = p.cell(x, y);
        if c == '.' || c == '#' {
            continue;
        }
        if p.locked.contains(&square_key(x, y)) {
            kept += 1;
            continue;
        }
        set_cell(p, x, y, '.');
        cleared += 1;
    }
    p.tidy();
    let msg = if kept > 0 { format!("Cleared {cleared} square(s) in region {idx}; {kept} locked square(s) kept their letters.") } else { format!("Cleared {cleared} square(s) in region {idx}.") };
    Ok((msg, cleared, kept))
}

// ---------------------------------------------------------------- fill all

#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub region: String,
    /// "1 of N": the option used and how many there were.
    pub pick: usize,
    pub of: usize,
    pub weak: usize,
    pub glue_weak: usize,
    pub words: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FillAll {
    pub status: FillStatus,
    pub grid: Vec<String>,
    pub steps: Vec<Step>,
    /// Weak answers in the grid after.
    pub weak: Vec<Word>,
    pub budget: usize,
    pub message: String,
    pub seconds: f32,
}

/// When `fill_all` stops at a region after the first, it starts again with that region first, at
/// most this many times: the hardest spot filled first usually leaves room for the rest.
const FILL_ALL_RESTARTS: usize = 3;

/// Fill every region in turn, toughest first (the map is measured again after each), each with
/// its first option in the Balanced order. A region with no fill after the first starts a new try
/// with it first (`FILL_ALL_RESTARTS`). Squares left over (none, usually) get a plain fill.
pub fn fill_all(p: &Puzzle, o: &Options, ask: &Ask) -> Result<FillAll> {
    let start = Instant::now();
    let budget = ask.budget.unwrap_or_else(|| default_budget(p));
    // The region each stuck try filled first.
    let mut tried: Vec<String> = vec![];
    let mut first: Option<String> = None;
    let (mut q, steps, mut status, mut message) = loop {
        let (q, steps, stopped) = fill_regions(p, o, ask, budget, first.as_deref())?;
        let Some((at, e)) = stopped else { break (q, steps, FillStatus::Filled, String::new()) };
        tried.push(steps.first().map_or_else(|| at.clone(), |s| s.region.clone()));
        // Stuck in the region filled first: it has no fill on its own, so another start can't help.
        if steps.is_empty() || tried.contains(&at) || tried.len() > FILL_ALL_RESTARTS {
            break (q, steps, FillStatus::Impossible, format!("Stopped at region {at}: {e}"));
        }
        first = Some(at);
    };
    if matches!(status, FillStatus::Filled) && q.grid.iter().any(|r| r.contains('.')) {
        let left = Duration::from_secs_f64(ask.seconds.max(2.0));
        let r = engine::fill_search(&q, o, left, 0, None, false)?;
        match (r.status, r.grid) {
            (FillStatus::Filled, Some(g)) => q.grid = g,
            (s, _) => {
                status = s;
                message = "Every region filled, but squares between them did not.".into();
            }
        }
    }
    let weak = weak_in(&q, o)?;
    if message.is_empty() {
        let order = match tried.len() {
            0 => "toughest first".to_string(),
            n => format!("region {} first after {n} stuck tr{}", steps[0].region, if n == 1 { "y" } else { "ies" }),
        };
        message = format!("Filled {} region(s), {order}. {} weak answer(s) in the grid (budget {budget}).", steps.len(), weak.len());
    }
    Ok(FillAll { status, grid: q.grid.clone(), steps, weak, budget, message, seconds: start.elapsed().as_secs_f32() })
}

/// One try of `fill_all`: `first` (when it still has empty squares), then the toughest region with
/// empty squares, again and again. Returns the grid, the steps, and the region it stopped at with
/// why (None: every region filled).
fn fill_regions(p: &Puzzle, o: &Options, ask: &Ask, budget: usize, first: Option<&str>) -> Result<(Puzzle, Vec<Step>, Option<(String, anyhow::Error)>)> {
    let mut q = p.clone();
    let mut steps = vec![];
    for _ in 0..200 {
        let report = region::map(&q, o)?;
        let open = report.by_rank().into_iter().filter(|g| g.empty > 0).map(|g| g.name.clone()).collect::<Vec<_>>();
        let Some(next) = first.filter(|f| steps.is_empty() && open.iter().any(|g| g == f)).map(str::to_string).or_else(|| open.first().cloned()) else { break };
        let a = Ask { limit: 1, sort: Sort::Balanced, budget: Some(budget), ..ask.clone() };
        match fill_region(&q, o, &next, &a, 1, false) {
            Ok((nq, f)) => {
                let opt = f.option.as_ref().expect("an option");
                steps.push(Step { region: f.region.clone(), pick: 1, of: f.of, weak: opt.weak, glue_weak: opt.glue_weak, words: opt.answers.iter().map(|w| w.word.clone()).collect() });
                q = nq;
            }
            Err(e) => return Ok((q, steps, Some((next, e)))),
        }
    }
    Ok((q, steps, None))
}

// ---------------------------------------------------------------- text

/// The options as text for the command line.
pub fn render(r: &OptionsReport, cmd: &str) -> String {
    let mut s = format!("{}\n", r.summary);
    let complete = if r.method == "every" && r.complete { "complete list" } else if r.method == "every" { "not complete" } else { "a sample of fast fills" };
    s += &format!("Region {} ({}), {}. {} found, {complete}, {:.1} s. Sorted: {}. Budget: {} weak answer(s) in the whole puzzle.\n", r.region, r.place, r.difficulty, r.found, r.seconds, sort_word(r.sort), r.budget);
    if let Some(b) = r.bar {
        s += &format!("Every new word scores {b}+. * marks filler (a frequent short answer, or under {TOP}).\n");
    }
    if !r.spent.is_empty() {
        s += &format!("Already in the grid: {} weak ({}).\n", r.spent.len(), r.spent.iter().map(|w| format!("{} {}", w.label, w.word)).collect::<Vec<_>>().join(", "));
    }
    for o in &r.options {
        s += "\n";
        let words = o.answers.iter().map(|w| if w.glue { format!("{}*", w.word) } else { w.word.clone() }).collect::<Vec<_>>().join(" ");
        s += &format!("#{:<3} {words}\n", o.rank);
        let rest = match o.rest {
            Rest::Checked => "rest checked",
            Rest::Fits => "fits",
            Rest::Fails => "rest fails",
        };
        let fc = if o.forecast_exact { format!("{}", o.forecast) } else { format!("at least {}", o.forecast) };
        let budget = if o.over_budget > 0 { format!("over budget by {}", o.over_budget) } else { "within budget".into() };
        s += &format!("     {}\n", cost_line(o));
        s += &format!("     words {:.1} · {} weak here · {} forced next door · whole puzzle: {fc} weak, {budget} · {rest}\n", o.mean, o.weak, o.glue_weak);
        if !o.glue.is_empty() {
            let g = o.glue.iter().map(|g| match (&g.best, g.best_score) {
                (Some(w), Some(sc)) => format!("{} {} best {w} {sc}{}", g.label, g.pattern, if g.forced_weak { " (weak, forced)" } else { "" }),
                _ => format!("{} {} no word", g.label, g.pattern),
            }).collect::<Vec<_>>().join(" · ");
            s += &format!("     border: {g}\n");
        }
        if !o.neighbours.is_empty() {
            let n = o.neighbours.iter().map(|n| format!("region {} {} -> {}", n.region, room(n.before), room(n.after))).collect::<Vec<_>>().join(" · ");
            s += &format!("     room next door: {n}\n");
        }
    }
    if !r.options.is_empty() && !cmd.is_empty() {
        s += &format!("\nUse one: {cmd} --pick 1   (add --lock to lock it)\n");
    }
    s
}

fn room(v: Option<f64>) -> String {
    v.map_or("-".into(), |v| format!("{v:.2}"))
}

fn sort_word(s: Sort) -> &'static str {
    match s {
        Sort::Balanced => "balanced",
        Sort::Words => "best words here",
        Sort::Room => "most room next door",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn puzzle(rows: &[&str]) -> Puzzle {
        let mut p = Puzzle::blank("t", rows[0].len(), rows.len(), "none");
        p.grid = rows.iter().map(|r| r.to_string()).collect();
        p
    }

    fn list(tag: &str, words: &[(&str, u16)]) -> (Options, std::path::PathBuf) {
        let f = std::env::temp_dir().join(format!("swords-fill-options-{tag}-{}.dict", std::process::id()));
        std::fs::write(&f, words.iter().map(|(w, s)| format!("{w};{s}\n")).collect::<String>()).unwrap();
        (Options { min_score: 30, no_default_list: true, wordlists: vec![f.clone()], ..Default::default() }, f)
    }

    fn opt(score: f32, weak: usize, glue: usize, room: Option<f64>, keeps: bool) -> RegionOption {
        RegionOption {
            rank: 0,
            answers: vec![],
            squares: vec![(0, 0, (b'A' + (score as u8 % 26)) as char)],
            mean: score,
            weak,
            penalty: weak as i32 * 10,
            glue: vec![],
            glue_weak: glue,
            glue_penalty: 0,
            neighbours: vec![],
            room_after: room,
            keeps_neighbours: keeps,
            rest: if keeps { Rest::Fits } else { Rest::Fails },
            forecast: 0,
            forecast_exact: false,
            over_budget: 0,
            glue_words: weak,
            forced_glue: glue,
            lowest: 50,
            green_paint: 0,
            overused: 0,
            fresh: 0,
        }
    }

    fn word(w: &str, score: i32) -> Word {
        Word { key: w.into(), label: w.into(), word: w.into(), score, weak: score < GOOD, glue: is_glue(w, score), green_paint: false, fresh: None }
    }

    /// Green paint ranks just after glue; the history breaks ties only: overused answers before the
    /// room band, fresh answers after it.
    #[test]
    fn partial_phrases() {
        crate::need_list!();
        for w in ["DARESTO", "CALLSTO", "RANINTO", "TAPINTO"] {
            assert!(is_partial(w), "{w}");
        }
        for w in ["CANASTA", "BARISTA", "LOTTO", "TOMATO", "GHETTO"] {
            assert!(!is_partial(w), "{w}");
        }
    }

    #[test]
    fn green_paint_and_history_tiers() {
        let mut gp = opt(60.0, 0, 0, Some(1.4), true);
        gp.green_paint = 1;
        let mut low = opt(50.0, 0, 0, Some(1.4), true);
        low.lowest = 45;
        let mut stale = opt(59.0, 0, 0, Some(1.4), true);
        stale.overused = 1;
        let mut fresh = opt(51.0, 0, 0, Some(1.4), true);
        fresh.fresh = 2;
        let tight = { let mut o = opt(58.0, 0, 0, Some(1.1), true); o.fresh = 3; o };
        let plain = opt(57.0, 0, 0, Some(1.45), true);
        let mut v = vec![gp, low, stale, tight, plain, fresh];
        sort_options(&mut v, Sort::Balanced);
        // Fresh words beat a little more room in the same band; less room by a band beats fresh
        // words; an overused answer ranks after both; a lower lowest score comes next, and green
        // paint last, even with the best words.
        let means: Vec<f32> = v.iter().map(|o| o.mean).collect();
        assert_eq!(means, [51.0, 57.0, 58.0, 59.0, 50.0, 60.0]);
    }

    #[test]
    fn rerank_uses_bands_from_the_host() {
        let mut a = opt(60.0, 0, 0, Some(1.4), true);
        a.answers = vec![word("AREA", 55), word("OBOE", 55)];
        let mut b = opt(58.0, 0, 0, Some(1.4), true);
        b.answers = vec![word("SNOWGLOBE", 55), word("ODES", 55)];
        let r = OptionsReport {
            region: "1".into(),
            place: String::new(),
            difficulty: "medium".into(),
            method: "sample".into(),
            found: 2,
            complete: false,
            weaker_words: false,
            bar: None,
            seconds: 0.0,
            sort: Sort::Balanced,
            budget: 2,
            spent: vec![],
            options: vec![a, b],
            cells: vec![],
            fills: vec![],
            fills_glue: vec![],
            alternatives: vec![],
            summary: String::new(),
            stuck: None,
        };
        // Through JSON, as the page sends it back.
        let mut r: OptionsReport = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        rerank(&mut r, &|w| match w {
            "AREA" => Some(Fresh::Overused),
            "SNOWGLOBE" => Some(Fresh::New),
            _ => None,
        });
        assert_eq!(r.options[0].mean, 58.0);
        assert_eq!((r.options[0].fresh, r.options[1].overused), (1, 1));
        assert_eq!(r.options.iter().map(|o| o.rank).collect::<Vec<_>>(), [1, 2]);
    }

    /// Balanced: keeps neighbours > fewest weak here + glue > most room next door > best words.
    #[test]
    fn balanced_ranking_order() {
        let mut v = vec![
            opt(70.0, 0, 0, Some(1.5), false), // best words but the rest fails
            opt(60.0, 1, 0, Some(1.5), true),  // one weak here
            opt(58.0, 0, 1, Some(1.6), true),  // forces weak glue
            opt(55.0, 0, 0, Some(1.1), true),  // clean, little room next door
            opt(54.0, 0, 0, Some(1.4), true),  // clean, more room
            opt(56.0, 0, 0, Some(1.4), true),  // clean, same room, better words
        ];
        sort_options(&mut v, Sort::Balanced);
        let means: Vec<f32> = v.iter().map(|o| o.mean).collect();
        assert_eq!(means[..5], [56.0, 54.0, 55.0, 58.0, 60.0]);
        assert_eq!(*means.last().unwrap(), 70.0);
        assert_eq!(v.iter().map(|o| o.rank).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
        // Best words here ignores the neighbours.
        sort_options(&mut v, Sort::Words);
        assert_eq!(v[0].mean, 70.0);
        // Most room next door.
        sort_options(&mut v, Sort::Room);
        assert_eq!(v[0].mean, 58.0);
    }

    #[test]
    fn budget_defaults_by_size() {
        assert_eq!(default_budget(&Puzzle::blank("t", 3, 3, "none")), 2);
        // A 15x15 with no black squares has 30 answers: (30 + 10) / 20 = 2.
        assert_eq!(default_budget(&Puzzle::blank("t", 15, 15, "none")), 2);
        let p = puzzle(&["...#...", "...#...", "...#...", ".......", "...#...", "...#...", "...#..."]);
        let n = p.slots().len();
        assert_eq!(default_budget(&p), ((n + 10) / 20).max(2));
    }

    /// A grid with one region and no border: the 3x3 square. With a made-up list the exact
    /// number of fills is known, and the listing finds exactly that many.
    #[test]
    fn exact_option_count_on_a_small_region() {
        // Rows ABC/DEF/GHI and columns ADG/BEH/CFI; plus XYZ, which crosses nothing that fits.
        // Fills: rows {abc,def,ghi} with columns {adg,beh,cfi}, or the transpose (rows adg/beh/cfi,
        // columns abc/def/ghi). Exactly 2.
        let words = [("abc", 50), ("def", 50), ("ghi", 50), ("adg", 50), ("beh", 50), ("cfi", 50), ("xyz", 50)];
        let (o, f) = list("exact", &words);
        let mut p = Puzzle::blank("t", 3, 3, "none");
        p.grid = vec!["...".into(), "...".into(), "...".into()];
        // Make it tough so it is listed: one region; room is low with this list.
        let report = region::map(&p, &o).unwrap();
        assert_eq!(report.regions.len(), 1);
        let req = RegionRequest { fill: report.regions[0].inner.iter().map(|a| a.key.clone()).collect(), cap: CAP, keep: CAP, ..Default::default() };
        let r = letters::region_fills(&p, &o, &req, Duration::from_secs(10), None).unwrap();
        assert!(r.complete);
        assert_eq!(r.found, 2);
        let rep = region_options(&p, &o, "1", &Ask { limit: 0, seconds: 10.0, ..Default::default() }).unwrap();
        let _ = std::fs::remove_file(&f);
        if rep.method == "every" {
            assert!(rep.complete);
            assert_eq!(rep.found, 2);
        }
        assert_eq!(rep.options.len(), 2);
        assert!(rep.options.iter().all(|o| o.weak == 0 && o.squares.len() == 9));
        assert!(rep.summary.contains('2'), "{}", rep.summary);
    }

    #[test]
    fn why_a_region_is_stuck() {
        let words = [("abc", 50), ("def", 50), ("ghi", 50), ("adg", 50), ("beh", 50), ("cfi", 50)];
        let (o, f) = list("why", &words);
        let ask = Ask { limit: 0, seconds: 3.0, why: true, ..Default::default() };
        // An H in the middle: the middle row and column each fit GHI, but no fill has both.
        let mut p = Puzzle::blank("t", 3, 3, "none");
        p.grid = vec!["...".into(), ".H.".into(), "...".into()];
        let r = region_options(&p, &o, "1", &ask).unwrap();
        assert_eq!(r.found, 0);
        let s = r.stuck.expect("why was asked");
        assert_eq!(s.heat.len(), 3);
        assert!(s.blockers.iter().all(|b| b.block == Block::Letters), "{:?}", s.blockers);
        assert!(s.blockers.iter().any(|b| b.pattern == "_H_"), "{:?}", s.blockers);
        // An X in the corner: no word fits the column.
        p.grid = vec!["X..".into(), "...".into(), "...".into()];
        let r = region_options(&p, &o, "1", &ask).unwrap();
        let s = r.stuck.expect("why was asked");
        assert!(s.blockers.iter().any(|b| b.block == Block::NoWord), "{:?}", s.blockers);
        // Not asked: no reason.
        let r = region_options(&p, &o, "1", &Ask { why: false, ..ask }).unwrap();
        let _ = std::fs::remove_file(&f);
        assert!(r.stuck.is_none());
    }

    #[test]
    fn glue_words() {
        assert!(is_glue("CEL", 55) && is_glue("cel", 55) && is_glue("FIE", 55) && is_glue("ARSE", 55));
        assert!(is_glue("ERA", 55)); // crosswordese
        assert!(is_glue("SYR", 40)); // under the top score
        assert!(!is_glue("TOWER", 55));
    }

    /// Quality first: with a fill at the top score and one that needs a lower word, only the top
    /// one is found, and the report says which bar it reached.
    #[test]
    fn score_ladder_finds_the_top_fill_first() {
        // Fill A: rows abc/def/ghi, columns adg/beh/cfi (all 55). Fill B: rows abx/dey/ghz,
        // columns adg/beh/xyz, where xyz scores 50.
        let words = [("abc", 55), ("def", 55), ("ghi", 55), ("adg", 55), ("beh", 55), ("cfi", 55), ("abx", 55), ("dey", 55), ("ghz", 55), ("xyz", 50)];
        let (o, f) = list("ladder", &words);
        let p = puzzle(&["...", "...", "..."]);
        let rep = region_options(&p, &o, "1", &Ask { limit: 0, seconds: 5.0, ..Default::default() });
        let _ = std::fs::remove_file(&f);
        let rep = rep.unwrap();
        assert_eq!(rep.bar, Some(55));
        // The raw fills and each answer's words come with the report.
        assert_eq!(rep.cells.len(), 9);
        assert!(!rep.fills.is_empty() && rep.fills.iter().all(|f| f.len() == 9 && !f.contains('.')));
        assert_eq!(rep.alternatives.len(), 6);
        assert!(rep.alternatives.iter().all(|a| !a.words.is_empty() && !a.label.is_empty()));
        assert!(!rep.options.is_empty());
        for op in &rep.options {
            assert_eq!(op.lowest, 55);
            // ABC is on the crosswordese list: allowed (no fill avoids it at 55), but counted.
            assert_eq!(op.glue_words, 1);
            assert!(op.answers.iter().any(|w| w.word == "ABC" && w.glue));
            assert!(op.answers.iter().all(|w| w.word != "XYZ"));
        }
    }

    /// Budget math: weak answers already in the grid count, then the option's own.
    #[test]
    fn budget_counts_spent_and_option_words() {
        let words = [("abc", 50), ("def", 50), ("ghi", 50), ("adg", 50), ("beh", 50), ("cfi", 50), ("aaa", 30), ("bbb", 30)];
        let (o, f) = list("budget", &words);
        // Top row typed as AAA (weak), the rest open: fills need columns starting A, A, A: none
        // fit except AAA itself, which repeats. So use a grid where a weak word is already there
        // apart: two separate parts.
        let p = puzzle(&["BBB#...", "...#...", "...#..."]);
        let rep = region_options(&p, &o, "2", &Ask { limit: 0, budget: Some(1), seconds: 5.0, ..Default::default() });
        let _ = std::fs::remove_file(&f);
        let rep = rep.unwrap();
        assert_eq!(rep.spent.len(), 1);
        assert_eq!(rep.spent[0].word, "BBB");
        assert_eq!(rep.budget, 1);
        for op in &rep.options {
            assert!(op.forecast >= 1 + op.weak);
            assert_eq!(op.over_budget, op.forecast as i64 - 1);
        }
        assert!(!rep.options.is_empty());
    }

    /// A seam square (only border answers pass) is taken by the first region filled next to it,
    /// and filling, locking and clearing a region work on its squares only.
    #[test]
    fn seams_lock_and_clear() {
        crate::need_list!();
        let rows = ["....###....", "....###....", "....###....", "...........", "###.....###", "###.....###", "###.....###", "...........", "....###....", "....###....", "....###...."];
        let p = puzzle(&rows);
        let o = Options { min_score: 50, ..Default::default() };
        let report = region::map(&p, &o).unwrap();
        let sp = region::split(&p);
        let first = report.regions.iter().find(|g| g.squares.contains(&(0, 0))).unwrap();
        let (q, f) = fill_region(&p, &o, &first.name, &Ask { seconds: 3.0, ..Default::default() }, 1, true).unwrap();
        // Only the region's squares and seam squares on its border changed.
        let mine: HashSet<(usize, usize)> = first.squares.iter().copied().collect();
        for &(x, y, _) in &f.squares {
            assert!(mine.contains(&(x, y)));
        }
        for &(x, y, _) in &f.seams {
            assert!(sp.at[y][x].is_none(), "a seam square has no region");
        }
        assert!(f.squares.iter().all(|&(x, y, c)| q.cell(x, y) == c));
        assert!(!f.locked.is_empty());
        // The rest still fills.
        let (rest, _) = check_rest(&q, &o, Duration::from_secs(20)).unwrap();
        assert_ne!(rest, Rest::Fails);
        // Clear keeps locked squares; unlock then clear empties the region.
        let mut q2 = q.clone();
        let (_, cleared, kept) = clear_region(&mut q2, &first.name).unwrap();
        assert_eq!(cleared, 0);
        assert!(kept > 0);
        lock_region(&mut q2, &first.name, false).unwrap();
        let (_, cleared, _) = clear_region(&mut q2, &first.name).unwrap();
        assert!(cleared > 0);
        assert!(first.squares.iter().all(|&(x, y)| q2.cell(x, y) == '.'));
    }

    /// Roomy regions get many fast fills; Fill all fills the grid region by region.
    #[test]
    fn roomy_options_and_fill_all() {
        crate::need_list!();
        let rows = ["....###....", "....###....", "....###....", "...........", "###.....###", "###.....###", "###.....###", "...........", "....###....", "....###....", "....###...."];
        let p = puzzle(&rows);
        let o = Options { min_score: 50, ..Default::default() };
        let rep = region_options(&p, &o, "1", &Ask { seconds: 2.0, check_rest: 2, rest_seconds: 5.0, ..Default::default() }).unwrap();
        assert!(rep.found >= 2, "{}", rep.summary);
        assert!(rep.options.windows(2).all(|w| w[0].keeps_neighbours >= w[1].keeps_neighbours));
        assert!(rep.options.iter().take(2).any(|o| o.rest == Rest::Checked));
        let all = fill_all(&p, &o, &Ask { seconds: 3.0, ..Default::default() }).unwrap();
        assert!(matches!(all.status, FillStatus::Filled), "{}", all.message);
        assert!(!all.grid.iter().any(|r| r.contains('.')));
        assert!(all.steps.len() >= 4);
        assert!(all.steps.iter().all(|s| s.pick == 1 && s.of >= 1));
    }
}

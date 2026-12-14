//! Black-square suggestions: the fewest black squares that make a stuck grid fill, and the black
//! squares a grid can lose and still fill (cheater squares first).
//!
//! How adding works:
//!
//! 1. A fill attempt on the grid as it is. If it fills, there is nothing to do.
//! 2. Every legal placement of one symmetric group of black squares (a pair, for most
//!    symmetries) gets the flexibility score (`flex.rs`). It needs no search, so it is quick and
//!    gives the same number on any machine.
//! 3. The placements with the best score get a real fill attempt. If one fills, stop.
//! 4. If none fills, the best placements each get a second group, then a third, the same way (a
//!    small beam search). A round whose best score is under `WORTH_A_FILL` skips its fill
//!    attempts: they would use their whole budget and find nothing.
//!
//! How removing works: every symmetric group of black squares that can go without breaking a
//! grid rule gets the flexibility score. Cheater squares come first, then the removals that leave
//! the most room. The best few with a score of `WORTH_A_FILL` or more get a fill attempt, and only
//! the ones that fill are suggested.
//! Gaps never go, and no letter changes.
//!
//! Each fill attempt has a budget in search steps, not seconds. A busy machine takes longer and
//! gives the same answer. The time limits are only a safety net.

use crate::engine::{self, FillStatus, Options};
use crate::puzzle::Puzzle;
use anyhow::Result;
pub use puz_core::blocks::{grid_problems, partner, set_block};
use serde::Serialize;
use std::collections::HashSet;
use std::time::Duration;

/// The most groups (pairs) of black squares one fix may hold.
pub const MAX_PAIRS: usize = 3;
/// Search steps for each fill attempt. A step is one word tried in one answer. A grid with room
/// fills in about one step per answer; a grid that is stuck uses them all.
pub const TRIAL_STEPS: usize = 400;
/// A round's placements get fill attempts only from this flexibility up (`flex::ROOMY`). In test
/// runs, placements from 1.3 filled in under 250 steps and ones under 1.2 did not fill in 400.
/// So a round under it moves straight on to one more group. The last round is always tried.
pub const WORTH_A_FILL: f64 = crate::flex::ROOMY;
/// How many placements each round keeps to build on. Fewer in the browser, which has one thread.
const BEAM: usize = if cfg!(target_arch = "wasm32") { 3 } else { 6 };
/// How many single groups a later round may add to a kept placement.
const POOL: usize = 30;

/// What a suggestion does with its squares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The squares become black.
    Add,
    /// The squares become white.
    Remove,
}

#[derive(Debug, Serialize)]
pub struct Suggestion {
    /// `add`: the squares become black. `remove`: they become white.
    pub kind: Kind,
    /// The squares that change: every group of the fix, each with its symmetric partners.
    pub squares: Vec<(usize, usize)>,
    /// `add`: one of the new black squares is a cheater (it does not change the answer count).
    /// `remove`: the squares are cheaters, so the answer count stays the same without them.
    pub cheater: bool,
    pub status: FillStatus,
    pub seconds: f32,
    /// Search steps the fill attempt used. The same on any machine.
    pub steps: usize,
    /// The resulting grid with the change (not filled).
    pub grid: Vec<String>,
    /// A sample fill, when one was found.
    pub sample_fill: Option<Vec<String>>,
    pub word_count: usize,
    /// How many symmetric groups (pairs) the fix adds or removes.
    pub pairs: usize,
    /// The grid's flexibility with the change.
    pub flexibility: Option<f64>,
    /// The grid's flexibility before the change (the report's `flexibility`).
    pub flexibility_before: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct SuggestReport {
    pub already_fillable: bool,
    pub probe_status: FillStatus,
    /// Placements that got a fill attempt.
    pub tried: usize,
    pub skipped_breaks_rules: usize,
    /// Both kinds in one list. A grid that does not fill: squares to add first (fixes that fill,
    /// fewest black squares first, then the last round's other tries), then removals. A grid that
    /// fills: removals only. Every removal listed fills; cheater squares come first.
    pub suggestions: Vec<Suggestion>,
    pub hotspots: Option<engine::Heat>,
    /// Placements scored (no fill attempt).
    pub scored: usize,
    /// The most groups (pairs) in one fix that the search reached.
    pub pairs_tried: usize,
    /// The grid's flexibility before any change.
    pub flexibility: Option<f64>,
    pub seconds: f32,
    /// Removals that keep the grid rules (scored, no fill attempt).
    pub removals_scored: usize,
    /// Removals that got a fill attempt. The ones that fill are in `suggestions`.
    pub removals_tried: usize,
}

pub struct SuggestOptions {
    /// Safety limits in seconds. The step budgets end a fill attempt long before these.
    pub probe_timeout: Duration,
    pub trial_timeout: Duration,
    /// How many placements get a fill attempt in each round.
    pub max_squares: usize,
    /// The most groups (pairs) of black squares in one fix (1 to `MAX_PAIRS`).
    pub max_pairs: usize,
    /// Search steps for each trial fill.
    pub steps: usize,
    /// Look for black squares to add (when the grid does not fill).
    pub add: bool,
    /// Look for black squares that can go.
    pub remove: bool,
    /// How many removals get a fill attempt.
    pub max_removals: usize,
}

impl Default for SuggestOptions {
    fn default() -> Self {
        SuggestOptions { probe_timeout: Duration::from_secs(120), trial_timeout: Duration::from_secs(120), max_squares: default_tries(), max_pairs: MAX_PAIRS, steps: TRIAL_STEPS, add: true, remove: true, max_removals: default_tries() }
    }
}

/// Fill attempts per round: two batches of threads. The browser has one thread, so it tries fewer.
pub fn default_tries() -> usize {
    if cfg!(target_arch = "wasm32") { 3 } else { 2 * crate::par::max_threads() }
}

/// One placement: the grid, its new black squares and its score.
#[derive(Clone)]
struct Placement {
    puzzle: Puzzle,
    squares: Vec<(usize, usize)>,
    /// The square the last group was built from.
    seed: (usize, usize),
    flex: f64,
}

/// How many squares one symmetric group holds: 2 for most symmetries, 1 for none.
fn group_size(p: &Puzzle) -> usize {
    (0..p.height()).flat_map(|y| (0..p.width()).map(move |x| (x, y))).map(|(x, y)| 1 + puz_core::blocks::orbit(p, x, y).len()).max().unwrap_or(1)
}

/// The grids made by one more group on `from`, built from each seed square. A group is the
/// square, its symmetric partners, and any squares needed to close a 1- or 2-letter answer it
/// makes. Grids with more than `cap` new squares in all, or that break a grid rule `base` did not
/// break, are left out; `skipped` counts those.
fn grow(base: &Puzzle, base_problems: &[String], from: &Puzzle, seeds: &[(usize, usize)], cap: usize, seen: &mut HashSet<Vec<(usize, usize)>>, skipped: &mut usize) -> Vec<(Puzzle, (usize, usize))> {
    let have = new_squares(base, from).len();
    let mut out = vec![];
    for &(x, y) in seeds {
        if from.cell(x, y) != '.' {
            continue;
        }
        let Some((t, _)) = crate::pattern::add_block_closing(from, x, y, cap.saturating_sub(have)) else {
            *skipped += 1;
            continue;
        };
        if grid_problems(&t).iter().any(|q| !base_problems.contains(q)) {
            *skipped += 1;
            continue;
        }
        if seen.insert(new_squares(base, &t)) {
            out.push((t, (x, y)));
        }
    }
    out
}

fn new_squares(base: &Puzzle, t: &Puzzle) -> Vec<(usize, usize)> {
    (0..base.height()).flat_map(|y| (0..base.width()).map(move |x| (x, y))).filter(|&(x, y)| base.cell(x, y) != '#' && t.cell(x, y) == '#').collect()
}

/// Score grids on a few threads. A dead grid scores 0.
fn score(base: &Puzzle, o: &Options, grids: Vec<(Puzzle, (usize, usize))>) -> Result<Vec<Placement>> {
    let scored = crate::par::queue(&grids, |(t, _)| -> Result<f64> { Ok(engine::flexibility(t, o)?.map_or(0.0, |f| f.value)) });
    grids.into_iter().zip(scored).map(|((t, seed), f)| Ok(Placement { squares: new_squares(base, &t), puzzle: t, seed, flex: f? })).collect()
}

/// Best score first. Ties: fewer squares, then the lower squares, so the order never depends on
/// timing.
fn rank(v: &mut [Placement]) {
    v.sort_by(|a, b| b.flex.total_cmp(&a.flex).then(a.squares.len().cmp(&b.squares.len())).then(a.squares.cmp(&b.squares)));
}

/// Every removal that keeps the grid rules: a black square with its symmetric partners that are
/// black, turned white. Each comes with its grid, its squares, and whether they are cheaters (the
/// answer count stays the same without them). Gaps never go. A removal that leaves a 1- or
/// 2-letter answer, or breaks any grid rule the grid kept before, is left out.
pub fn removal_candidates(p: &Puzzle) -> Vec<(Puzzle, Vec<(usize, usize)>, bool)> {
    let base_problems = grid_problems(p);
    let cheats: HashSet<(usize, usize)> = crate::stats::cheater_squares(p).into_iter().map(|[x, y]| (x, y)).collect();
    let answers = p.slots().len();
    let mut seen: HashSet<Vec<(usize, usize)>> = HashSet::new();
    let mut grids = vec![];
    for y in 0..p.height() {
        for x in 0..p.width() {
            if p.cell(x, y) != '#' {
                continue;
            }
            let mut squares = vec![(x, y)];
            squares.extend(puz_core::blocks::orbit(p, x, y).into_iter().filter(|&(a, b)| p.cell(a, b) == '#'));
            squares.sort();
            squares.dedup();
            if squares.iter().any(|&(a, b)| p.is_absent(a, b)) || !seen.insert(squares.clone()) {
                continue;
            }
            let mut t = p.clone();
            for &(a, b) in &squares {
                t.grid[b].replace_range(a..a + 1, ".");
            }
            if grid_problems(&t).iter().any(|q| !base_problems.contains(q)) {
                continue;
            }
            let cheater = squares.iter().all(|s| cheats.contains(s)) && t.slots().len() == answers;
            grids.push((t, squares, cheater));
        }
    }
    grids
}

/// Black squares that can go: the removals of `removal_candidates`, cheater squares first, then
/// the most flexibility. The best `max_removals` with a score of `WORTH_A_FILL` or more get a
/// fill attempt; the ones that fill are returned, with how many were scored and tried.
fn removals(p: &Puzzle, o: &Options, so: &SuggestOptions, before: Option<f64>) -> Result<(Vec<Suggestion>, usize, usize)> {
    struct Removal {
        puzzle: Puzzle,
        squares: Vec<(usize, usize)>,
        cheater: bool,
        flex: f64,
    }
    let grids = removal_candidates(p);
    let scored = crate::par::queue(&grids, |(t, _, _)| -> Result<f64> { Ok(engine::flexibility(t, o)?.map_or(0.0, |f| f.value)) });
    let mut all = grids.into_iter().zip(scored).map(|((puzzle, squares, cheater), f)| Ok(Removal { puzzle, squares, cheater, flex: f? })).collect::<Result<Vec<Removal>>>()?;
    // Cheaters first, then the most room, then the lower squares: no clock in the order. The
    // score is rounded, so mirror-image removals tie and keep the order of their squares.
    let room = |c: &Removal| (c.flex * 1e6).round();
    all.sort_by(|a, b| b.cheater.cmp(&a.cheater).then(room(b).total_cmp(&room(a))).then(a.squares.cmp(&b.squares)));
    // A removal that leaves too little room gets no fill attempt, as in the add rounds: it would
    // use its whole budget and find nothing.
    let tests: Vec<&Removal> = all.iter().filter(|c| c.flex >= WORTH_A_FILL).take(so.max_removals).collect();
    let results = crate::par::queue(&tests, |c| -> Result<Suggestion> {
        let r = engine::fill_steps(&c.puzzle, o, so.steps, so.trial_timeout)?;
        Ok(Suggestion {
            kind: Kind::Remove,
            squares: c.squares.clone(),
            cheater: c.cheater,
            status: r.status,
            seconds: r.seconds,
            steps: r.steps,
            grid: c.puzzle.grid.clone(),
            sample_fill: r.grid,
            word_count: c.puzzle.slots().len(),
            pairs: 1,
            flexibility: Some(c.flex),
            flexibility_before: before,
        })
    });
    let results = results.into_iter().collect::<Result<Vec<Suggestion>>>()?;
    let tried = results.len();
    Ok((results.into_iter().filter(|s| matches!(s.status, FillStatus::Filled)).collect(), all.len(), tried))
}

pub fn suggest(p: &Puzzle, o: &Options, so: &SuggestOptions) -> Result<SuggestReport> {
    let start = instant::Instant::now();
    let flexibility = engine::flexibility(p, o)?.map(|f| f.value);
    // The grid as it is. A grid with no room almost never fills, so it gets a shorter try.
    let tight = flexibility.is_some_and(|f| f < crate::flex::TIGHT);
    let probe = engine::fill_steps(p, o, if tight { so.steps / 2 } else { so.steps }, so.probe_timeout)?;
    let fills = matches!(probe.status, FillStatus::Filled);
    let (removals, removals_scored, removals_tried) = if so.remove { removals(p, o, so, flexibility)? } else { (vec![], 0, 0) };
    if fills || !so.add {
        return Ok(SuggestReport {
            already_fillable: fills,
            probe_status: probe.status,
            tried: 0,
            skipped_breaks_rules: 0,
            suggestions: removals,
            hotspots: if fills { None } else { probe.hotspots },
            scored: 0,
            pairs_tried: 0,
            flexibility,
            seconds: start.elapsed().as_secs_f32(),
            removals_scored,
            removals_tried,
        });
    }
    let base_problems = grid_problems(p);
    let max_pairs = so.max_pairs.clamp(1, MAX_PAIRS);
    let group = group_size(p);
    let cap = max_pairs * group;
    let pairs_of = |c: &Placement| c.squares.len().div_ceil(group).clamp(1, max_pairs);

    // Placements by how many groups they hold. `rounds[k]` holds the ones with k + 1 groups.
    let mut rounds: Vec<Vec<Placement>> = vec![vec![]; max_pairs];
    let mut seen: HashSet<Vec<(usize, usize)>> = HashSet::new();
    let mut skipped = 0;
    let every: Vec<(usize, usize)> = (0..p.height()).flat_map(|y| (0..p.width()).map(move |x| (x, y))).collect();
    let mut first = score(p, o, grow(p, &base_problems, p, &every, cap, &mut seen, &mut skipped))?;
    rank(&mut first);
    let mut scored = first.len();
    // The seeds later rounds add: the ones that help most on their own.
    let pool: Vec<(usize, usize)> = first.iter().take(POOL).map(|c| c.seed).collect();
    for c in first {
        let k = pairs_of(&c) - 1;
        rounds[k].push(c);
    }

    let (mut tried, mut pairs_tried) = (0, 0);
    let mut out: Vec<Suggestion> = vec![];
    for k in 0..max_pairs {
        let last = k + 1 == max_pairs;
        rank(&mut rounds[k]);
        let round = &rounds[k];
        if !round.is_empty() {
            pairs_tried = k + 1;
        }
        let tests: Vec<&Placement> = round.iter().filter(|c| last || c.flex >= WORTH_A_FILL).take(so.max_squares.max(1)).collect();
        // A few at a time: each fill holds a big word list.
        let results = crate::par::queue(&tests, |c| -> Result<Suggestion> {
            let r = engine::fill_steps(&c.puzzle, o, so.steps, so.trial_timeout)?;
            let cheats = crate::stats::cheater_squares(&c.puzzle);
            Ok(Suggestion {
                kind: Kind::Add,
                cheater: c.squares.iter().any(|&(x, y)| cheats.contains(&[x, y])),
                flexibility_before: flexibility,
                squares: c.squares.clone(),
                status: r.status,
                seconds: r.seconds,
                steps: r.steps,
                grid: c.puzzle.grid.clone(),
                sample_fill: r.grid,
                word_count: c.puzzle.slots().len(),
                pairs: pairs_of(c),
                flexibility: Some(c.flex),
            })
        });
        let results = results.into_iter().collect::<Result<Vec<Suggestion>>>()?;
        tried += results.len();
        let any = results.iter().any(|s| matches!(s.status, FillStatus::Filled));
        if !results.is_empty() {
            // Keep only the newest round's tries: they are the most likely to fill.
            out = results;
        }
        if any || last {
            break;
        }
        // Build on the best placements of this round: one more group each.
        let mut grids = vec![];
        for c in round.iter().take(BEAM) {
            grids.extend(grow(p, &base_problems, &c.puzzle, &pool, cap, &mut seen, &mut skipped));
        }
        let next = score(p, o, grids)?;
        scored += next.len();
        for c in next {
            let n = pairs_of(&c) - 1;
            rounds[n.max(k + 1)].push(c);
        }
    }

    // Fixes that fill first, fewest squares first, then ones that make no cheater square, then
    // the least search work. No clock in the order, so a busy machine gives the same list.
    let status_rank = |s: &Suggestion| match s.status {
        FillStatus::Filled => 0,
        FillStatus::Timeout => 1,
        FillStatus::Impossible => 2,
    };
    out.sort_by(|a, b| {
        status_rank(a)
            .cmp(&status_rank(b))
            .then(a.squares.len().cmp(&b.squares.len()))
            .then(a.cheater.cmp(&b.cheater))
            .then(a.steps.cmp(&b.steps))
            .then(b.flexibility.unwrap_or(0.0).total_cmp(&a.flexibility.unwrap_or(0.0)))
            .then(a.squares.cmp(&b.squares))
    });
    out.extend(removals);
    Ok(SuggestReport {
        removals_scored,
        removals_tried,
        already_fillable: false,
        probe_status: probe.status,
        tried,
        skipped_breaks_rules: skipped,
        suggestions: out,
        hotspots: probe.hotspots,
        scored,
        pairs_tried,
        flexibility,
        seconds: start.elapsed().as_secs_f32(),
    })
}

/// The squares of a fix as text, as `puz block` takes them (x,y from 0): "4,2 + 10,13".
pub fn squares_text(squares: &[(usize, usize)]) -> String {
    squares.iter().map(|(x, y)| format!("{x},{y}")).collect::<Vec<_>>().join(" + ")
}

/// The report as text, the same for every command that prints it.
pub fn render(p: &Puzzle, r: &SuggestReport) -> String {
    let adds = r.suggestions.iter().filter(|g| g.kind == Kind::Add).count();
    let removes = r.suggestions.len() - adds;
    let mut s = String::new();
    if r.already_fillable {
        s += "The grid already fills. No black squares needed.\n";
    } else {
        if let Some(h) = &r.hotspots {
            s += &format!("Hotspots from the first fill attempt:\n{}\n", engine::render_heat(p, h));
        }
        // Nothing was scored or tried when the run looked only for removals.
        if r.scored > 0 || r.skipped_breaks_rules > 0 || adds > 0 {
            let fills = r.suggestions.iter().filter(|g| g.kind == Kind::Add && matches!(g.status, FillStatus::Filled)).count();
            let unit = match (group_size(p) == 2, r.pairs_tried == 1) {
                (true, true) => "pair",
                (true, false) => "pairs",
                (false, true) => "group",
                (false, false) => "groups",
            };
            s += &format!(
                "Scored {} placements with up to {} {unit} of black squares ({} skipped for breaking grid rules). Fill attempts: {}. Took {:.0}s.\n",
                r.scored, r.pairs_tried, r.skipped_breaks_rules, r.tried, r.seconds
            );
            if fills == 0 {
                let what = match r.suggestions.iter().filter(|g| g.kind == Kind::Add).map(|g| g.squares.len()).max() {
                    Some(n) => format!("No fix with up to {n} black squares fills."),
                    None => "No black square fits here.".into(),
                };
                s += &format!("{what} Clear some letters or change the pattern (`pattern`), then run this again.\n");
            }
        } else {
            s += "The grid does not fill as it is.\n";
        }
    }
    let squares = |n: usize| if n == 1 { "1 square ".to_string() } else { format!("{n} squares") };
    let row = |i: usize, g: &Suggestion| {
        let status = match g.status {
            FillStatus::Filled => format!("FILLS in {:.1}s", g.seconds),
            FillStatus::Timeout => "no fill found".into(),
            FillStatus::Impossible => "impossible".into(),
        };
        let room = match (g.flexibility_before, g.flexibility) {
            (Some(a), Some(b)) => format!("flexibility {a:.2} -> {b:.2}"),
            (None, Some(b)) => format!("flexibility {b:.2}"),
            _ => String::new(),
        };
        let verb = if g.kind == Kind::Add { "add" } else { "remove" };
        let cheater = match (g.cheater, g.kind) {
            (false, _) => "",
            (true, Kind::Add) => "  (makes a cheater square)",
            (true, Kind::Remove) => "  (cheater)",
        };
        format!("{:>3}. {verb:<6} {}  {:<16} {} words  {}  {}{cheater}\n", i + 1, squares(g.squares.len()), status, g.word_count, room, squares_text(&g.squares))
    };
    for (i, g) in r.suggestions.iter().enumerate().filter(|(_, g)| g.kind == Kind::Add) {
        s += &row(i, g);
    }
    if let Some(best) = r.suggestions.first().filter(|g| g.kind == Kind::Add && matches!(g.status, FillStatus::Filled)) {
        s += "\nBest fix (#1) with a sample fill:\n";
        for (g, f) in best.grid.iter().zip(best.sample_fill.as_ref().unwrap()) {
            s += &format!("  {g}   {f}\n");
        }
    }
    if removes > 0 {
        let lead = if r.already_fillable { "Black squares that can go: the grid still fills without them." } else { "Black squares to remove: the grid fills without them." };
        s += &format!("{}{lead} Fill attempts: {} of {} removals that keep the grid rules.\n", if r.already_fillable { "" } else { "\n" }, r.removals_tried, r.removals_scored);
        for (i, g) in r.suggestions.iter().enumerate().filter(|(_, g)| g.kind == Kind::Remove) {
            s += &row(i, g);
        }
    } else if r.already_fillable && r.removals_scored > 0 {
        s += &match r.removals_tried {
            0 => "No black square can go: every removal leaves too little room to fill.\n".to_string(),
            n => format!("No black square can go: none of the best {n} removals fills.\n"),
        };
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn puzzle(rows: &[&str]) -> Puzzle {
        let mut p = Puzzle::blank("t", rows[0].len(), rows.len(), "rotational");
        p.grid = rows.iter().map(|r| r.to_string()).collect();
        p
    }

    fn options(max_pairs: usize) -> (Options, SuggestOptions) {
        (Options { min_score: 50, ..Default::default() }, SuggestOptions { max_squares: 4, max_pairs, steps: 200, ..Default::default() })
    }

    #[test]
    fn a_grid_that_fills_needs_nothing() {
        crate::need_list!();
        let (o, so) = options(3);
        let r = suggest(&puzzle(&["....#", ".....", ".....", ".....", "#...."]), &o, &so).unwrap();
        assert!(r.already_fillable);
        // Nothing to add. It may still list black squares that can go.
        assert!(r.suggestions.iter().all(|s| s.kind == Kind::Remove));
        assert_eq!(r.tried, 0);
    }

    #[test]
    fn fixes_keep_the_grid_rules_and_do_not_change_between_runs() {
        crate::need_list!();
        // An open 7x7 does not fill; it needs more than one pair.
        let p = puzzle(&[".......", ".......", ".......", ".......", ".......", ".......", "......."]);
        let (o, so) = options(3);
        let r = suggest(&p, &o, &so).unwrap();
        assert!(!r.already_fillable);
        assert!(!r.suggestions.is_empty());
        let mut filled_before = true;
        for s in &r.suggestions {
            assert!(s.squares.len() <= 2 * MAX_PAIRS, "{:?}", s.squares);
            assert!(s.pairs >= 1 && s.pairs <= MAX_PAIRS);
            // Every square has its partner, and each is black in the fix's grid.
            for &(x, y) in &s.squares {
                assert_eq!(p.cell(x, y), '.');
                assert_eq!(s.grid[y].as_bytes()[x], b'#');
                assert!(s.squares.contains(&partner(&p, x, y).unwrap()), "{:?}", s.squares);
            }
            let fixed = Puzzle { grid: s.grid.clone(), ..p.clone() };
            assert!(grid_problems(&fixed).is_empty(), "{:?}", grid_problems(&fixed));
            // Fixes that fill come first, each with its fill.
            let filled = matches!(s.status, FillStatus::Filled);
            assert_eq!(filled, s.sample_fill.is_some());
            assert!(filled_before || !filled, "a fix that fills comes after one that does not");
            filled_before = filled;
        }
        assert!(matches!(r.suggestions[0].status, FillStatus::Filled), "no fix filled the open 7x7");
        // The budget is in search steps, so a second run gives the same list.
        let again = suggest(&p, &o, &so).unwrap();
        let key = |r: &SuggestReport| r.suggestions.iter().map(|s| (s.squares.clone(), s.steps, s.sample_fill.clone())).collect::<Vec<_>>();
        assert_eq!(key(&r), key(&again));
    }

    #[test]
    fn max_pairs_limits_the_squares() {
        crate::need_list!();
        let p = puzzle(&[".......", ".......", ".......", ".......", ".......", ".......", "......."]);
        let (o, so) = options(1);
        let r = suggest(&p, &o, &so).unwrap();
        assert_eq!(r.pairs_tried, 1);
        assert!(r.suggestions.iter().all(|s| s.squares.len() <= 2 && s.pairs == 1), "{:?}", r.suggestions.iter().map(|s| &s.squares).collect::<Vec<_>>());
    }
    #[test]
    fn removals_keep_the_grid_rules_and_mark_cheaters() {
        // Corner squares are cheaters: without them 1-Across and 1-Down are one letter longer.
        let corners = puzzle(&["#...#", ".....", ".....", ".....", "#...#"]);
        let c = removal_candidates(&corners);
        assert_eq!(c.iter().map(|(_, s, cheater)| (s.clone(), *cheater)).collect::<Vec<_>>(), [(vec![(0, 0), (4, 4)], true), (vec![(0, 4), (4, 0)], true)]);
        // 3,0 and 3,6 can't go: that would leave 1-letter down answers. 3,1 and 3,5 can, but they
        // are not cheaters: without them two across answers join.
        let bars = puzzle(&["...#...", "...#...", ".......", ".......", ".......", "...#...", "...#..."]);
        let d = removal_candidates(&bars);
        assert_eq!(d.iter().map(|(_, s, cheater)| (s.clone(), *cheater)).collect::<Vec<_>>(), [(vec![(3, 1), (3, 5)], false)]);
        for (p, list) in [(&corners, &c), (&bars, &d)] {
            for (t, squares, _) in list {
                assert!(grid_problems(t).is_empty(), "{:?}", t.grid);
                for &(x, y) in squares {
                    // A black square goes with its symmetric partner, and only black squares change.
                    assert_eq!((p.cell(x, y), t.cell(x, y)), ('#', '.'));
                    assert!(squares.contains(&partner(p, x, y).unwrap()));
                }
                let changed = (0..p.height()).flat_map(|y| (0..p.width()).map(move |x| (x, y))).filter(|&(x, y)| p.cell(x, y) != t.cell(x, y)).count();
                assert_eq!(changed, squares.len());
            }
        }
    }

    #[test]
    fn removals_leave_gaps_letters_and_the_centre_alone() {
        // The centre square is its own partner: it goes alone.
        let p = puzzle(&[".....", ".....", "..#..", ".....", "....."]);
        assert_eq!(removal_candidates(&p).iter().map(|(_, s, _)| s.clone()).collect::<Vec<_>>(), [vec![(2, 2)]]);
        // A gap never goes, and neither does its partner.
        let mut p = puzzle(&["#....", ".....", ".....", ".....", "....#"]);
        p.absent.insert("0,0".into());
        assert!(removal_candidates(&p).is_empty());
        // Letters stay as they are.
        let p = puzzle(&["#CAT.", ".....", ".....", ".....", "....#"]);
        let c = removal_candidates(&p);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0.grid, [".CAT.", ".....", ".....", ".....", "....."]);
        // With no symmetry each square goes alone.
        let mut p = puzzle(&["#....", ".....", ".....", ".....", "....#"]);
        p.symmetry = "none".into();
        assert_eq!(removal_candidates(&p).len(), 2);
    }

    #[test]
    fn a_grid_that_fills_gets_removals_that_fill() {
        crate::need_list!();
        let p = puzzle(&["#...#", ".....", ".....", ".....", "#...#"]);
        let (o, so) = options(3);
        let r = suggest(&p, &o, &so).unwrap();
        assert!(r.already_fillable);
        assert_eq!(r.removals_scored, 2);
        assert!(!r.suggestions.is_empty(), "no removal fills");
        let mut cheater_before = true;
        for s in &r.suggestions {
            assert_eq!(s.kind, Kind::Remove);
            assert!(matches!(s.status, FillStatus::Filled));
            // The sample fill has a letter in every square that opened.
            let fill = s.sample_fill.as_ref().unwrap();
            for &(x, y) in &s.squares {
                assert_eq!(s.grid[y].as_bytes()[x], b'.');
                assert!(fill[y].as_bytes()[x].is_ascii_alphabetic());
            }
            let t = Puzzle { grid: s.grid.clone(), ..p.clone() };
            assert!(grid_problems(&t).is_empty());
            assert_eq!(s.flexibility_before, r.flexibility);
            // Cheater squares come first, and they leave the answer count as it was.
            assert!(cheater_before || !s.cheater);
            cheater_before = s.cheater;
            assert!(!s.cheater || s.word_count == p.slots().len());
        }
        assert!(r.suggestions[0].cheater);
        // The budget is in search steps, so a second run gives the same list.
        let again = suggest(&p, &o, &so).unwrap();
        let key = |r: &SuggestReport| r.suggestions.iter().map(|s| (s.squares.clone(), s.steps, s.sample_fill.clone())).collect::<Vec<_>>();
        assert_eq!(key(&r), key(&again));
        // Removals off: the old answer.
        let r = suggest(&p, &o, &SuggestOptions { remove: false, ..so }).unwrap();
        assert!(r.already_fillable && r.suggestions.is_empty());
    }

    #[test]
    fn a_fix_says_when_it_makes_a_cheater() {
        crate::need_list!();
        let p = puzzle(&[".......", ".......", ".......", ".......", ".......", ".......", "......."]);
        let (o, so) = options(3);
        let r = suggest(&p, &o, &so).unwrap();
        for s in r.suggestions.iter().filter(|s| s.kind == Kind::Add) {
            let t = Puzzle { grid: s.grid.clone(), ..p.clone() };
            let cheats = crate::stats::cheater_squares(&t);
            assert_eq!(s.cheater, s.squares.iter().any(|&(x, y)| cheats.contains(&[x, y])), "{:?}", s.squares);
        }
        // Among fixes that fill with the same number of squares, ones with no cheater come first.
        let fills: Vec<&Suggestion> = r.suggestions.iter().filter(|s| s.kind == Kind::Add && matches!(s.status, FillStatus::Filled)).collect();
        for w in fills.windows(2) {
            assert!(w[0].squares.len() < w[1].squares.len() || w[0].cheater <= w[1].cheater, "{:?} before {:?}", w[0].squares, w[1].squares);
        }
    }
}

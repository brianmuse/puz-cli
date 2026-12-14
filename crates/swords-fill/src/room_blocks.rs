//! Black-square suggestions ranked by room: which black square (with its symmetric partner) gives
//! a stuck grid the most room, and does the grid then fill?
//!
//! How it works:
//!
//! 1. Every empty square whose block (with its partner) keeps the grid legal is a candidate:
//!    no 1- or 2-letter answer, every white square in an across and a down answer, the grid in
//!    one piece (`puz_core::blocks::grid_problems`; problems the grid already had do not count).
//! 2. Each candidate gets the room map (`region::map`): the whole grid's room and each region's.
//!    No search, so this is quick.
//! 3. Candidates are ranked by the whole grid's room after the block, then by the tightest
//!    region's room, then by fewer new 3-letter answers. With a region, only blocks in that region
//!    count, ranked by the room of that region's squares after the block.
//! 4. The best few get the bounded fill check (`region::prove`), so "fills" is shown only when a
//!    fill was found.
//!
//! Why this order (a study on 129 benchmark grids): whole-grid room predicted which grids any
//! engine filled (held-out AUC 0.93; success rises from 10% to 90% between room 1.04 and 1.34). On 54 stuck grids, the block with the most whole-grid room after it gave a fill in 28%
//! of grids against 7% for a random legal block; ranking by the tightest region did less well
//! (19%). One pair adds about 0.1 to 0.3 room, so it rescues a grid near that band, not one far
//! below it.

use crate::engine::Options;
use crate::puzzle::{Puzzle, SlotInfo};
use crate::region::{self, Fillable, Report};
use anyhow::{Result, bail};
use instant::Instant;
use puz_core::blocks::{grid_problems, orbit, set_block};
use serde::Serialize;
use std::collections::HashSet;
use std::time::Duration;

/// Below this whole-grid room, one block pair is unlikely to be enough (the benchmark's fill
/// success crosses 50% near room 1.2; one pair adds about 0.1 to 0.3).
pub const ONE_PAIR_REACH: f64 = 0.95;

#[derive(Debug, Clone)]
pub struct BlockOptions {
    /// Only blocks in this region (its name in the room map: "1", "2", ...).
    pub region: Option<String>,
    /// How many suggestions to return.
    pub limit: usize,
    /// How many of the best to run the fill check on (0: none, room only).
    pub verify: usize,
    /// Time for each fill check.
    pub check: Duration,
    /// The weakest word-list score the fill check allows (as `puz regions`).
    pub relax_to: u16,
}

impl Default for BlockOptions {
    fn default() -> Self {
        BlockOptions { region: None, limit: 3, verify: 3, check: Duration::from_secs(3), relax_to: region::RELAX_TO }
    }
}

/// One region of the grid before the block, and its room after.
#[derive(Debug, Clone, Serialize)]
pub struct RegionChange {
    /// Its name in the room map before the block.
    pub name: String,
    pub place: String,
    pub before: Option<f64>,
    /// The room of the region that holds most of its squares after the block. None when it has
    /// no empty square left, or no region holds its squares.
    pub after: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockSuggestion {
    /// 1 = best.
    pub rank: usize,
    /// The new black squares (x, y): the chosen square and its symmetric partner.
    pub squares: Vec<(usize, usize)>,
    /// The grid with the new black squares (not filled).
    pub grid: Vec<String>,
    /// Whole-grid room before and after.
    pub room_before: Option<f64>,
    pub room_after: Option<f64>,
    /// The tightest region's room before and after.
    pub tightest_before: Option<f64>,
    pub tightest_after: Option<f64>,
    /// Each region's room before and after (regions as named before the block).
    pub regions: Vec<RegionChange>,
    pub words_before: usize,
    pub words_after: usize,
    /// Answers added (negative: answers removed).
    pub word_change: isize,
    /// New 3-letter answers: the glue cost (short answers tend to be weak words).
    pub new_short: usize,
    /// The fill check after the block; None when not checked.
    pub fillable: Option<Fillable>,
    /// Seconds the fill check took.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_seconds: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlocksReport {
    pub room: Option<f64>,
    pub tightest: Option<f64>,
    /// The fill check before any block; None when not checked.
    pub fillable: Option<Fillable>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Legal placements tried.
    pub tried: usize,
    /// Placements left out for breaking grid rules.
    pub illegal: usize,
    pub suggestions: Vec<BlockSuggestion>,
    /// A plain sentence about what to expect (for example: one pair is likely not enough).
    pub note: String,
    pub seconds: f32,
}

fn tightest(r: &Report) -> Option<f64> {
    r.regions.iter().filter_map(|g| g.room).min_by(|a, b| a.total_cmp(b))
}

fn short_keys(slots: &[SlotInfo]) -> HashSet<String> {
    slots.iter().filter(|s| s.len == 3).map(|s| s.key.clone()).collect()
}

/// The room after a block for each region before it: the room of the new region with the most
/// of its squares.
fn changes(before: &Report, after: &Report) -> Vec<RegionChange> {
    before
        .regions
        .iter()
        .map(|g| {
            let mine: HashSet<(usize, usize)> = g.squares.iter().copied().collect();
            let best = after.regions.iter().map(|n| (n.squares.iter().filter(|s| mine.contains(s)).count(), n)).filter(|(k, _)| *k > 0).max_by_key(|(k, _)| *k);
            RegionChange { name: g.name.clone(), place: g.place.clone(), before: g.room, after: best.and_then(|(_, n)| n.room) }
        })
        .collect()
}

fn check(p: &Puzzle, o: &Options, bo: &BlockOptions) -> Result<(Fillable, f32)> {
    let mut r = region::map(p, o)?;
    region::prove(p, o, &mut r, bo.check, bo.relax_to)?;
    Ok((r.verdict.fillable, r.verdict.seconds))
}

/// Ranked legal symmetric block placements, with room change per region, the fill check on the
/// best `verify`, the change in answer count and the new 3-letter answers.
pub fn suggest_blocks(p: &Puzzle, o: &Options, bo: &BlockOptions) -> Result<BlocksReport> {
    let start = Instant::now();
    let base = region::map(p, o)?;
    let focus: Option<HashSet<(usize, usize)>> = match &bo.region {
        None => None,
        Some(name) => match base.regions.iter().find(|g| &g.name == name) {
            Some(g) => Some(g.squares.iter().copied().collect()),
            None => bail!("no region {name}: the grid has regions 1 to {}", base.regions.len()),
        },
    };
    let base_problems = grid_problems(p);
    let base_slots = p.slots();
    let base_short = short_keys(&base_slots);
    let mut seen = HashSet::new();
    let (mut illegal, mut out) = (0, vec![]);
    for y in 0..p.height() {
        for x in 0..p.width() {
            if p.cell(x, y) != '.' {
                continue;
            }
            let mut squares = orbit(p, x, y);
            squares.push((x, y));
            squares.sort_by_key(|&(x, y)| (y, x));
            squares.dedup();
            if !seen.insert(squares.clone()) {
                continue;
            }
            if let Some(f) = &focus
                && !squares.iter().any(|s| f.contains(s))
            {
                continue;
            }
            // A partner square with a letter (or a lock) makes the block impossible.
            let Ok(t) = set_block(p, x, y, true) else { continue };
            if grid_problems(&t).iter().any(|q| !base_problems.contains(q)) {
                illegal += 1;
                continue;
            }
            let after = region::map(&t, o)?;
            let slots = t.slots();
            let new_short = short_keys(&slots).difference(&base_short).count();
            let regions = changes(&base, &after);
            out.push(BlockSuggestion {
                rank: 0,
                squares,
                grid: t.grid.clone(),
                room_before: base.room,
                room_after: after.room,
                tightest_before: tightest(&base),
                tightest_after: tightest(&after),
                regions,
                words_before: base_slots.len(),
                words_after: slots.len(),
                word_change: slots.len() as isize - base_slots.len() as isize,
                new_short,
                fillable: None,
                check_seconds: None,
            });
        }
    }
    let tried = out.len();
    // The score: whole-grid room (or the focus region's room), then the tightest region, then glue.
    let focus_room = |s: &BlockSuggestion| -> f64 {
        match &bo.region {
            Some(n) => s.regions.iter().find(|c| &c.name == n).and_then(|c| c.after).unwrap_or(0.0),
            None => s.room_after.unwrap_or(0.0),
        }
    };
    out.sort_by(|a, b| {
        focus_room(b)
            .total_cmp(&focus_room(a))
            .then(b.tightest_after.unwrap_or(0.0).total_cmp(&a.tightest_after.unwrap_or(0.0)))
            .then(a.new_short.cmp(&b.new_short))
            .then(a.squares.cmp(&b.squares))
    });
    out.truncate(bo.limit.max(bo.verify));
    let fillable = if bo.verify > 0 { Some(check(p, o, bo)?.0) } else { None };
    for s in out.iter_mut().take(bo.verify) {
        let t = Puzzle { grid: s.grid.clone(), ..p.clone() };
        let (f, secs) = check(&t, o, bo)?;
        s.fillable = Some(f);
        s.check_seconds = Some(secs);
    }
    // Checked placements that fill go first; otherwise the room order stands.
    let fills = |s: &BlockSuggestion| if s.fillable == Some(Fillable::Yes) { 0 } else { 1 };
    out.sort_by_key(fills);
    out.truncate(bo.limit);
    for (i, s) in out.iter_mut().enumerate() {
        s.rank = i + 1;
    }
    let note = note(base.room, &out, tried);
    Ok(BlocksReport { room: base.room, tightest: tightest(&base), fillable, region: bo.region.clone(), tried, illegal, suggestions: out, note, seconds: start.elapsed().as_secs_f32() })
}

fn note(room: Option<f64>, out: &[BlockSuggestion], tried: usize) -> String {
    if tried == 0 {
        return "No legal place for a black square pair: every one makes a 1- or 2-letter answer, leaves a square in only one answer, or splits the grid.".into();
    }
    let any_fill = out.iter().any(|s| s.fillable == Some(Fillable::Yes));
    match room {
        Some(r) if r <= 0.0 => "Some answer has no word that fits. A black square helps only if it shortens or removes that answer; check the trouble areas first.".into(),
        Some(r) if r < ONE_PAIR_REACH && !any_fill => format!("The grid's room is {r:.2}, far below where grids usually fill (about 1.2). One black square pair adds about 0.1 to 0.3, so expect to need several. Add the best one, then ask again."),
        _ if any_fill => "\"fills\": the fill check found a full fill with that block.".into(),
        _ => "Higher room after a block means a fill is more likely, but no fill was found for the ones checked.".into(),
    }
}

fn room_text(v: Option<f64>) -> String {
    v.map_or("-".into(), |v| format!("{v:.2}"))
}

fn fill_text(f: Option<Fillable>) -> &'static str {
    match f {
        None | Some(Fillable::NotChecked) => "not checked",
        Some(Fillable::Yes) => "fills",
        Some(Fillable::Probably) => "probably fills",
        Some(Fillable::No) => "no fill",
        Some(Fillable::Unknown) => "unknown",
        Some(Fillable::Full) => "full",
    }
}

fn squares_text(sq: &[(usize, usize)]) -> String {
    sq.iter().map(|(x, y)| format!("{x},{y}")).collect::<Vec<_>>().join(" + ")
}

/// The report as text. `cmd` is the command to apply a block, without the square
/// (e.g. "puz block my-puzzle.json").
pub fn render(r: &BlocksReport, cmd: &str) -> String {
    let mut s = String::new();
    let checked = r.fillable.map(|f| format!(" Fill check: {}.", fill_text(Some(f)))).unwrap_or_default();
    let place = r.region.as_ref().map(|n| format!(" in region {n}")).unwrap_or_default();
    s += &format!("Room now: {} (tightest region {}).{checked}\n", room_text(r.room), room_text(r.tightest));
    s += &format!("Tried {} legal black square placements{place} ({} broke grid rules).\n\n", r.tried, r.illegal);
    if r.suggestions.is_empty() {
        s += &format!("{}\n", r.note);
        return s;
    }
    s += &format!("  {:>2}  {:<14}  {:>12}  {:>14}  {:>6}  {:>9}  {}\n", "#", "Squares", "Room", "Tightest", "Words", "New 3s", "Fill check");
    for g in &r.suggestions {
        s += &format!(
            "  {:>2}  {:<14}  {:>12}  {:>14}  {:>+6}  {:>9}  {}\n",
            g.rank,
            squares_text(&g.squares),
            format!("{} → {}", room_text(g.room_before), room_text(g.room_after)),
            format!("{} → {}", room_text(g.tightest_before), room_text(g.tightest_after)),
            g.word_change,
            g.new_short,
            fill_text(g.fillable)
        );
    }
    if let Some(best) = r.suggestions.first() {
        let moved: Vec<String> = best.regions.iter().filter(|c| c.before != c.after).map(|c| format!("region {} {} → {}", c.name, room_text(c.before), room_text(c.after))).collect();
        if !moved.is_empty() {
            s += &format!("\n#1 changes: {}.\n", moved.join(", "));
        }
        let (x, y) = best.squares[0];
        s += &format!("Add #1: {cmd} {x},{y}\n");
    }
    s += &format!("{}\n", r.note);
    s
}

/// A few lines for the end of `regions --why` when the grid has no fill: the best blocks by room
/// (not checked, to stay quick) and the command that checks them.
pub fn render_hint(r: &BlocksReport, cmd: &str) -> String {
    if r.suggestions.is_empty() {
        return format!("\nBlack squares: {}\n", r.note);
    }
    let mut s = String::from("\nBlack squares that add the most room (not checked):\n");
    for g in &r.suggestions {
        s += &format!("  {:<14}  room {} → {}  {:+} words  {} new 3-letter\n", squares_text(&g.squares), room_text(g.room_before), room_text(g.room_after), g.word_change, g.new_short);
    }
    if r.room.is_some_and(|v| v < ONE_PAIR_REACH) {
        s += "  The room is far below where grids usually fill (about 1.2): expect to need several pairs.\n";
    }
    s += &format!("Check them with `{cmd}`.\n");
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

    /// An open 7x7 with two block pairs: a few legal places for more.
    const OPEN7: [&str; 7] = ["...#...", "...#...", ".......", ".......", ".......", "...#...", "...#..."];

    #[test]
    fn every_suggestion_is_legal_and_symmetric() {
        crate::need_list!();
        let p = puzzle(&OPEN7);
        let r = suggest_blocks(&p, &Options::default(), &BlockOptions { limit: 50, verify: 0, ..Default::default() }).unwrap();
        assert!(r.tried > 0);
        for s in &r.suggestions {
            let t = Puzzle { grid: s.grid.clone(), ..p.clone() };
            assert!(grid_problems(&t).is_empty(), "{:?}", s.squares);
            for &(x, y) in &s.squares {
                assert_eq!(t.cell(x, y), '#');
                assert_eq!(t.cell(6 - x, 6 - y), '#', "partner of {x},{y}");
            }
        }
        // Ranked by room after, best first.
        for w in r.suggestions.windows(2) {
            assert!(w[0].room_after.unwrap_or(0.0) >= w[1].room_after.unwrap_or(0.0));
        }
    }

    #[test]
    fn no_legal_block_says_so() {
        crate::need_list!();
        // Every square is in a 3-letter answer both ways: any block makes a 1- or 2-letter answer.
        let p = puzzle(&["...", "...", "..."]);
        let r = suggest_blocks(&p, &Options::default(), &BlockOptions { verify: 0, ..Default::default() }).unwrap();
        assert_eq!(r.tried, 0);
        assert!(r.suggestions.is_empty());
        assert!(r.note.contains("No legal place"));
    }

    #[test]
    fn a_block_adds_room_to_a_tight_open_grid() {
        crate::need_list!();
        // A wide-open 9x9 has little room; the best pair raises it and counts its new answers.
        let p = puzzle(&["....#....", ".........", ".........", ".........", "#.......#", ".........", ".........", ".........", "....#...."]);
        let r = suggest_blocks(&p, &Options::default(), &BlockOptions { limit: 3, verify: 1, check: Duration::from_millis(500), ..Default::default() }).unwrap();
        let best = &r.suggestions[0];
        assert!(best.room_after.unwrap() > r.room.unwrap(), "{:?} -> {:?}", r.room, best.room_after);
        assert!(best.word_change >= 0);
        assert!(best.fillable.is_some());
        assert_eq!(best.regions.len(), region::map(&p, &Options::default()).unwrap().regions.len());
    }

    #[test]
    fn a_region_limits_the_blocks() {
        crate::need_list!();
        let p = puzzle(&OPEN7);
        let map = region::map(&p, &Options::default()).unwrap();
        let reg = &map.regions[0];
        let mine: HashSet<(usize, usize)> = reg.squares.iter().copied().collect();
        let r = suggest_blocks(&p, &Options::default(), &BlockOptions { region: Some(reg.name.clone()), limit: 50, verify: 0, ..Default::default() }).unwrap();
        assert!(!r.suggestions.is_empty());
        assert!(r.suggestions.iter().all(|s| s.squares.iter().any(|q| mine.contains(q))));
        assert!(suggest_blocks(&p, &Options::default(), &BlockOptions { region: Some("99".into()), verify: 0, ..Default::default() }).is_err());
    }

    #[test]
    fn letters_and_existing_problems_are_respected() {
        crate::need_list!();
        let mut rows: Vec<String> = OPEN7.iter().map(|r| r.to_string()).collect();
        rows[0] = "CAT#...".into();
        let p = puzzle(&rows.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        let r = suggest_blocks(&p, &Options::default(), &BlockOptions { limit: 50, verify: 0, ..Default::default() }).unwrap();
        assert!(!r.suggestions.is_empty());
        for s in &r.suggestions {
            for &(x, y) in &s.squares {
                assert_eq!(p.cell(x, y), '.', "a block on a letter at {x},{y}");
            }
        }
    }
}

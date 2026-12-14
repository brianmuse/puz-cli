//! The web API's answers, as JSON. A server reads the puzzle file and
//! calls these; a WebAssembly build gets the puzzle from the page and calls the same
//! functions. So both give back the same JSON.

use crate::engine::{self, Options};
use crate::livework::Snapshot;
use crate::profile::Profile;
use crate::puzzle::Puzzle;
use crate::{autofill, collisions, live, print, stats, submission, submit, suggest, words};
use anyhow::{anyhow, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

/// A short hash of a puzzle file's text. The page sends it back on save, so the server can tell
/// when the file changed in between.
pub fn rev_of(text: &str) -> String {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// A puzzle from its file text, tidied and checked, with its rev.
pub fn parse_puzzle(text: &str) -> Result<(Puzzle, String)> {
    // ipuz (how files are saved now) or the older puz JSON.
    let mut p = Puzzle::from_json(text)?;
    p.tidy();
    p.validate()?;
    Ok((p, rev_of(text)))
}

/// A puzzle as the page gets it: with its path, rev and answers.
pub fn puzzle_payload(path: &str, p: &Puzzle, rev: &str) -> Value {
    json!({ "path": path, "rev": rev, "puzzle": p, "slots": p.slots() })
}

/// `GET /api/live`: a live check's snapshot, with the rev and the seconds since the check started.
pub fn live(snap: &Snapshot, rev: &str, elapsed: f32) -> Result<Value> {
    let mut v = serde_json::to_value(snap)?;
    v["rev"] = json!(rev);
    v["elapsed"] = json!(elapsed);
    Ok(v)
}

/// `GET /api/spots`: every answer a word fits, and whether the grid still fills with it there.
/// `per` is seconds per spot (default 5, at most 30).
pub fn spots(p: &Puzzle, rev: &str, o: &Options, word: &str, per: Option<u64>) -> Result<Value> {
    let per = per.unwrap_or(5).min(30);
    let (word, spots) = live::find_spots(p, o, word, Duration::from_secs(per))?;
    Ok(json!({ "rev": rev, "word": word, "spots": spots }))
}

/// The find-a-spot searches that `spots_step` goes on with: their keys (`spots_key`) and state,
/// oldest first. A few, so two pages (or tabs) don't throw away each other's search.
static SPOT_SEARCHES: std::sync::Mutex<Vec<(String, live::SpotSearch)>> = std::sync::Mutex::new(Vec::new());
/// The most searches `SPOT_SEARCHES` keeps.
const SPOT_SEARCHES_MAX: usize = 4;

/// What a find-a-spot search depends on: the grid, the word, the shard, the options and the word
/// list (its generation, `engine::list_gen`).
fn spots_key(rev: &str, o: &Options, word: &str, shard: (usize, usize)) -> String {
    spots_key_at(rev, o, word, shard, engine::list_gen())
}

fn spots_key_at(rev: &str, o: &Options, word: &str, shard: (usize, usize), list: u64) -> String {
    format!("{rev}|{word}|{shard:?}|{o:?}|{list}")
}

/// Find a spot, a step at a time. The first call for a grid and word gives every spot it fits with
/// the crossing check's verdict (`pending` until the fill check runs). Each later call with the same
/// grid and word judges more spots for about `budget_ms` and gives them all again. `done` is true
/// once every spot (in this `shard`, `(index, count)`) is judged. A new grid, word or word list
/// starts over.
pub fn spots_step(p: &Puzzle, rev: &str, o: &Options, word: &str, budget_ms: u64, shard: Option<(usize, usize)>) -> Result<Value> {
    let shard = shard.unwrap_or((0, 1));
    let key = spots_key(rev, o, word, shard);
    let mut held = SPOT_SEARCHES.lock().unwrap_or_else(|e| e.into_inner());
    let s = match held.iter().position(|(k, _)| *k == key) {
        Some(i) => {
            let (_, mut s) = held.remove(i);
            s.step(Duration::from_millis(budget_ms.min(10_000)));
            s
        }
        None => live::SpotSearch::new_shard(p, o, word, shard)?,
    };
    let (checked, total) = s.progress();
    let v = json!({ "rev": rev, "word": s.word(), "spots": s.spots(), "done": s.done(), "checked": checked, "total": total });
    if held.len() >= SPOT_SEARCHES_MAX {
        held.remove(0);
    }
    held.push((key, s));
    Ok(v)
}

/// `GET /api/stats`: grid stats and checks against a paper's rules (`rules` = "", auto or a preset id).
pub fn stats(p: &Puzzle, rev: &str, rules: &str) -> Result<Value> {
    let mut v = serde_json::to_value(stats::report(p, rules)?)?;
    v["rev"] = json!(rev);
    v["crosswordese"] = serde_json::to_value(crate::crosswordese::report(p))?;
    v["green_paint"] = serde_json::to_value(crate::green_paint::report(p))?;
    Ok(v)
}

/// `GET /api/check`: crossings, options per answer and hotspots.
pub fn check(p: &Puzzle, rev: &str, o: &Options) -> Result<Value> {
    Ok(json!({ "rev": rev, "report": engine::check(p, o)? }))
}

/// `GET /api/regions` settings: whether to run the fill check (default yes) and its time in
/// seconds (default 3, 0.5 to 30).
#[derive(Deserialize, Default)]
pub struct RegionParams {
    pub check: Option<bool>,
    pub seconds: Option<f64>,
}

/// `GET /api/regions`: the room map (regions, their room and border answers) and, unless
/// `check=false`, the fill check region by region (`region.rs`).
pub fn regions(p: &Puzzle, rev: &str, o: &Options, r: &RegionParams) -> Result<Value> {
    let check = r.check.unwrap_or(true).then(|| Duration::from_secs_f64(r.seconds.unwrap_or(3.0).clamp(0.5, 30.0)));
    Ok(json!({ "rev": rev, "report": crate::region::regions(p, o, check, crate::region::RELAX_TO)? }))
}

/// `POST /api/region/options` settings: the region's number, how many options (default 10,
/// 0 = all), the order (balanced, words or room), the weak-word budget, how many options to check
/// the rest of the grid for (default 0) and the search time in seconds (default 3, 0.5 to 30).
#[derive(Deserialize, Default)]
pub struct RegionOptionsParams {
    pub region: String,
    pub limit: Option<usize>,
    pub sort: Option<String>,
    pub budget: Option<usize>,
    pub check_rest: Option<usize>,
    pub seconds: Option<f64>,
    /// Letters to count as in the grid (`[x, y, "A"]`): the page's fill preview, not saved yet.
    pub given: Option<Vec<(usize, usize, char)>>,
    /// With no fill found: say why (`stuck` in the report: where it gets stuck and the crossing
    /// answers that block it). The `given` letters count as another region's fill.
    pub why: Option<bool>,
}

/// The puzzle with the `given` letters in its empty squares (a preview the page has not saved).
fn with_given(p: &Puzzle, given: &Option<Vec<(usize, usize, char)>>) -> Puzzle {
    let mut q = p.clone();
    for &(x, y, c) in given.iter().flatten() {
        let Some(row) = q.grid.get_mut(y) else { continue };
        let mut chars: Vec<char> = row.chars().collect();
        if chars.get(x) == Some(&'.') && c.is_ascii_alphabetic() {
            chars[x] = c.to_ascii_uppercase();
            *row = chars.into_iter().collect();
        }
    }
    q
}

/// `seconds` is the whole time for the call: the rest checks (`check_rest`) share up to a third
/// of it (at most 2 s each), and the search gets the rest. So a page that asks for 3 s gets its
/// answer in about 3 s.
fn ask_of(limit: Option<usize>, sort: Option<&str>, budget: Option<usize>, check_rest: Option<usize>, seconds: Option<f64>) -> Result<crate::options::Ask> {
    let total = seconds.unwrap_or(3.0).clamp(0.5, 30.0);
    let check_rest = check_rest.unwrap_or(0).min(10);
    let rest_seconds = if check_rest > 0 { (total / 3.0 / check_rest as f64).clamp(0.2, 2.0) } else { 2.0 };
    let spent = if check_rest > 0 { rest_seconds * check_rest as f64 } else { 0.0 };
    Ok(crate::options::Ask {
        limit: limit.unwrap_or(10),
        sort: crate::options::Sort::parse(sort.unwrap_or("balanced"))?,
        budget,
        check_rest,
        rest_seconds,
        seconds: (total - spent).max(0.4),
        ..Default::default()
    })
}

/// `POST /api/region/options`: ways to fill one region, best first (`options.rs`). Writes nothing.
pub fn region_options(p: &Puzzle, rev: &str, o: &Options, r: &RegionOptionsParams) -> Result<Value> {
    let mut ask = ask_of(r.limit, r.sort.as_deref(), r.budget, r.check_rest, r.seconds)?;
    ask.why = r.why.unwrap_or(false);
    ask.preview = r.given.iter().flatten().filter(|&&(x, y, _)| p.grid.get(y).and_then(|row| row.chars().nth(x)) == Some('.')).map(|&(x, y, _)| (x, y)).collect();
    Ok(json!({ "rev": rev, "report": crate::options::region_options(&with_given(p, &r.given), o, &r.region, &ask)? }))
}

/// `POST /api/region/fill` settings: the region, and either the option's `letters` (`[x, y, "A"]`,
/// from `region/options`) or `pick` (1 = the best option; default 1); `lock` locks the region.
#[derive(Deserialize, Default)]
pub struct RegionFillParams {
    pub region: String,
    pub letters: Option<Vec<(usize, usize, char)>>,
    pub pick: Option<usize>,
    pub lock: Option<bool>,
    pub budget: Option<usize>,
    pub seconds: Option<f64>,
    /// As in `RegionOptionsParams`.
    pub given: Option<Vec<(usize, usize, char)>>,
}

/// `POST /api/region/fill`: the grid with one region filled (and the seam squares it owns), and the
/// locked squares. Writes nothing; the page applies the grid as an edit.
pub fn region_fill(p: &Puzzle, rev: &str, o: &Options, r: &RegionFillParams) -> Result<Value> {
    let lock = r.lock.unwrap_or(false);
    let p = &with_given(p, &r.given);
    let (q, f) = match &r.letters {
        Some(l) => crate::options::use_letters(p, o, &r.region, l, lock)?,
        None => {
            let pick = r.pick.unwrap_or(1).max(1);
            let ask = ask_of(Some(pick), None, r.budget, None, r.seconds)?;
            crate::options::fill_region(p, o, &r.region, &ask, pick, lock)?
        }
    };
    Ok(json!({ "rev": rev, "filled": f, "grid": q.grid, "locked": q.locked }))
}

/// `POST /api/region/fill-all` settings: the weak-word budget and seconds for each region (default 3).
#[derive(Deserialize, Default)]
pub struct RegionFillAllParams {
    pub budget: Option<usize>,
    pub seconds: Option<f64>,
    /// As in `RegionOptionsParams`.
    pub given: Option<Vec<(usize, usize, char)>>,
}

/// `POST /api/region/fill-all`: fill every region in turn, toughest first. Writes nothing.
pub fn region_fill_all(p: &Puzzle, rev: &str, o: &Options, r: &RegionFillAllParams) -> Result<Value> {
    let ask = ask_of(None, None, r.budget, None, r.seconds)?;
    let report = crate::options::fill_all(&with_given(p, &r.given), o, &ask)?;
    // The answers the fill (with the `given` letters) adds to the saved grid, as fills are ranked.
    let new_words = if report.grid.iter().any(|row| row.contains('.')) { None } else { Some(crate::options::new_words(p, &report.grid, o)?) };
    Ok(json!({ "rev": rev, "report": report, "new_words": new_words }))
}

/// `GET /api/candidates`: the words that fit one answer (`slot`: 17a, 5d or x,y,across), best first.
pub fn candidates(p: &Puzzle, o: &Options, slot: &str) -> Result<Value> {
    let (label, words, total) = engine::candidates(p, o, slot, 200)?;
    Ok(json!({ "slot": label, "total": total, "words": words }))
}

/// `GET /api/around`: what each word that fits `slot` does to its crossings (`around::around`):
/// `limit` words (default 200, at most 2000) from `offset` in `candidates`' order, or the `words` given.
pub fn around(p: &Puzzle, o: &Options, slot: &str, offset: usize, limit: Option<usize>, words: Option<&[String]>) -> Result<Value> {
    Ok(serde_json::to_value(crate::around::around(p, o, slot, offset, limit.unwrap_or(200).min(2000), words)?)?)
}

/// `POST /api/fill` settings: seconds (default 60) and which random start (default 0).
#[derive(Deserialize, Default)]
pub struct FillParams {
    pub timeout: Option<u64>,
    pub variant: Option<u64>,
}

/// `POST /api/fill`: the raw engine fill.
pub fn fill(p: &Puzzle, rev: &str, o: &Options, f: &FillParams) -> Result<Value> {
    Ok(json!({ "rev": rev, "report": engine::fill_variant(p, o, Duration::from_secs(f.timeout.unwrap_or(60)), f.variant.unwrap_or(0))? }))
}

/// `POST /api/autofill` settings: seconds (default 45, 5 to 300), the weakest score to allow in
/// stuck spots (default 40), and whether to try black squares (default yes). The black-square tests
/// run after the fill with their own time (`autofill::block_fix_time`), so the call can take that
/// much longer than `seconds`.
#[derive(Deserialize, Default)]
pub struct AutofillParams {
    pub seconds: Option<u64>,
    pub relax_to: Option<u16>,
    pub blocks: Option<bool>,
    /// Stop at the first complete fill (`AutofillOptions::first_only`). Default no.
    pub first: Option<bool>,
    /// Random starts per round (default 4, 1 to 8) and the first start's number (default 0).
    pub starts: Option<usize>,
    pub seed_base: Option<u64>,
}

/// `POST /api/autofill`: fill with good words, then work on the weak spots. Writes nothing.
pub fn autofill(p: &Puzzle, rev: &str, o: &Options, a: &AutofillParams) -> Result<Value> {
    let ao = autofill::AutofillOptions {
        seconds: Duration::from_secs(a.seconds.unwrap_or(45).clamp(5, 300)),
        relax_to: a.relax_to.unwrap_or(40),
        first_only: a.first.unwrap_or(false),
        starts: a.starts.unwrap_or(4).clamp(1, 8),
        seed_base: a.seed_base.unwrap_or(0),
        search: Default::default(),
    };
    let mut r = autofill::run(p, o, &ao)?;
    // Black-square tests run after the fill, with their own time. Never after a first fill.
    if a.blocks.unwrap_or(true) && !ao.first_only {
        autofill::add_block_fixes(p, o, &mut r, ao.relax_to, autofill::block_fix_time(ao.seconds))?;
    }
    Ok(json!({ "rev": rev, "report": r }))
}

/// The browser's background improve step after autofill: `{fill, round?, seed?, seconds?, relax_to?}`.
#[derive(Deserialize, Default)]
pub struct ImproveParams {
    /// The grid before autofill (its letters stay). Default: the puzzle's own grid.
    pub base: Option<Vec<String>>,
    pub fill: Vec<String>,
    pub round: Option<usize>,
    pub seed: Option<u64>,
    pub seconds: Option<f32>,
    pub relax_to: Option<u16>,
}

/// One improve step: a better fill near one weak word, or `improvement: null`. Writes nothing.
pub fn improve(p: &Puzzle, rev: &str, o: &Options, a: &ImproveParams) -> Result<Value> {
    let t = Duration::from_secs_f32(a.seconds.unwrap_or(8.0).clamp(1.0, 60.0));
    let mut p = p.clone();
    if let Some(b) = &a.base {
        anyhow::ensure!(b.len() == p.grid.len(), "bad request: base has the wrong size");
        p.grid = b.clone();
    }
    anyhow::ensure!(a.fill.len() == p.grid.len(), "bad request: fill has the wrong size");
    let r = autofill::improve(&p, &a.fill, o, a.relax_to.unwrap_or(40), a.round.unwrap_or(0), a.seed.unwrap_or(1000), t)?;
    Ok(json!({ "rev": rev, "improvement": r }))
}

/// `POST /api/suggest` settings. All optional: `max_pairs` (the most black-square groups in one
/// fix, default 3), `max_squares` (fill attempts per round), `steps` (search steps per fill
/// attempt), and `probe_timeout` and `trial_timeout` (safety limits in seconds; the step budgets
/// end a fill attempt long before them). `add: false` skips the squares to add, `remove: false`
/// skips the squares that can go, and `max_removals` is how many removals get a fill attempt.
#[derive(Deserialize, Default)]
pub struct SuggestParams {
    pub probe_timeout: Option<u64>,
    pub trial_timeout: Option<u64>,
    pub max_squares: Option<usize>,
    pub max_pairs: Option<usize>,
    pub steps: Option<usize>,
    pub add: Option<bool>,
    pub remove: Option<bool>,
    pub max_removals: Option<usize>,
}

/// `POST /api/suggest`: the fewest black squares that make the grid fill, and the black squares
/// that can go.
pub fn suggest(p: &Puzzle, rev: &str, o: &Options, s: &SuggestParams) -> Result<Value> {
    let d = suggest::SuggestOptions::default();
    let so = suggest::SuggestOptions {
        probe_timeout: s.probe_timeout.map_or(d.probe_timeout, Duration::from_secs),
        trial_timeout: s.trial_timeout.map_or(d.trial_timeout, Duration::from_secs),
        max_squares: s.max_squares.unwrap_or(d.max_squares),
        max_pairs: s.max_pairs.unwrap_or(d.max_pairs),
        steps: s.steps.unwrap_or(d.steps),
        add: s.add.unwrap_or(d.add),
        remove: s.remove.unwrap_or(d.remove),
        max_removals: s.max_removals.unwrap_or(d.max_removals),
    };
    Ok(json!({ "rev": rev, "report": suggest::suggest(p, o, &so)? }))
}

/// `GET /api/words/check`: word quality for a comma-separated list.
pub fn words_check(list: &str) -> Value {
    let rows: Vec<words::WordReport> = list.split(',').map(str::trim).filter(|w| !w.is_empty()).map(words::report).collect();
    json!(rows)
}

/// A resize to work out. The page sends its own copy of the puzzle (it may have edits not yet
/// saved), gets the resized puzzle back and saves it like any edit, so undo works.
#[derive(Deserialize)]
pub struct ResizeBody {
    pub puzzle: Puzzle,
    pub size: Option<String>,
    pub anchor: Option<String>,
    #[serde(flatten)]
    pub edges: crate::edit::Edges,
}

/// `POST /api/resize`: the resized puzzle, its answers and what changed. It saves nothing.
pub fn resize(b: ResizeBody) -> Result<Value> {
    let mut p = b.puzzle;
    p.tidy();
    p.validate()?;
    let e = crate::edit::plan_resize(&p, b.size.as_deref(), b.anchor.as_deref(), b.edges)?;
    let report = crate::edit::resize(&mut p, e)?;
    Ok(json!({ "puzzle": p, "slots": p.slots(), "report": report }))
}

/// A file to download: its name, its media type and its bytes.
pub type File = (String, &'static str, Vec<u8>);

/// `GET /api/export`: the puzzle as `format` (jpz, puz, json, png, pdf, or pdf-preview: a PNG of
/// the PDF page). `answers` fills in the grid (png and pdf). `scale` is for png (default 2).
/// Fill in an empty author first if you have one (`profile::default_author`).
pub fn export(p: &Puzzle, format: &str, answers: bool, scale: Option<f32>) -> Result<File> {
    let stem = p.title.replace(['"', '/', '\\'], "");
    let stem = if stem.trim().is_empty() { "puzzle".to_string() } else { stem };
    let suffix = if answers { " (answers)" } else { "" };
    // A picture of the PDF page, for the export dialog's preview.
    if format == "pdf-preview" {
        return Ok((format!("{stem}{suffix}.png"), "image/png", print::page_png(p, print::PrintOptions { answers }, 1.0)?));
    }
    let e = crate::export::export(p, format, answers, scale.unwrap_or(2.0))?;
    let suffix = if matches!(format, "png" | "pdf") { suffix } else { "" };
    Ok((format!("{stem}{suffix}.{format}"), e.mime, e.bytes))
}

/// `GET /api/submit`: the NYT form answers and checks, with the rev and the PDF's page count.
/// `file_stem` is the puzzle file's name without `.json`.
pub fn submission(p: &Puzzle, rev: &str, file_stem: &str, kind: Option<&str>, blank: bool, prof: &Profile, look: submission::Look) -> Result<Value> {
    let kind = match kind.filter(|k| !k.is_empty()) {
        Some(k) => Some(submit::Kind::parse(k).ok_or_else(|| anyhow!("unknown type {k:?} (use themed, themeless or sunday)"))?),
        None => None,
    };
    let mut v = serde_json::to_value(submit::nyt(p, file_stem, kind, prof))?;
    v["rev"] = json!(rev);
    v["pages"] = json!(submission::submission_svgs(p, &submission::SubmissionOptions { look, ..submission::options(p, prof, blank) }).len());
    Ok(v)
}

/// `GET /api/submit/pdf` (with `page` None) and `/api/submit/page` (a PNG of one page, from 1).
pub fn submission_file(p: &Puzzle, file_stem: &str, blank: bool, prof: &Profile, look: submission::Look, page: Option<usize>) -> Result<File> {
    // The name the NYT asks for: LastName_PuzzleTitle.pdf.
    let name = submission::nyt_file_name(p, &prof.me.name, &submit::safe_file_name("", file_stem).trim_end_matches(".pdf").to_string());
    let o = submission::SubmissionOptions { look, ..submission::options(p, prof, blank) };
    if let Some(page) = page {
        return Ok((name.replace(".pdf", ".png"), "image/png", submission::submission_png(p, &o, page, 1.0)?));
    }
    Ok((name, "application/pdf", submission::submission_pdf(p, &o)?))
}

/// `GET /api/collisions`: answers that repeat across puzzles, given as (path, title, puzzle).
/// The puzzles are taken in path order.
pub fn collisions(folder: &str, recursive: bool, min_len: Option<usize>, mut puzzles: Vec<(String, String, Puzzle)>) -> Result<Value> {
    puzzles.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(serde_json::to_value(collisions::find(folder.trim_matches('/'), recursive, min_len.unwrap_or(3), &puzzles))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_key_changes_with_the_word_list() {
        let o = Options::default();
        // Uses a made-up generation: changing the real word list here would stop other tests' searches.
        let list = engine::list_gen();
        assert_eq!(spots_key("r1", &o, "CAT", (0, 1)), spots_key_at("r1", &o, "CAT", (0, 1), list));
        assert_ne!(spots_key_at("r1", &o, "CAT", (0, 1), list), spots_key_at("r1", &o, "CAT", (0, 1), list + 1));
    }

    #[test]
    fn spots_step_goes_on_from_the_last_call() {
        let path = std::env::temp_dir().join(format!("puz-api-spots-{}.dict", std::process::id()));
        std::fs::write(&path, "cat;60\ncot;60\nax;60\nix;60\n").unwrap();
        let o = Options { min_score: 50, max_shared_substring: None, wordlists: vec![path], no_default_list: true, ..Default::default() };
        let mut p = Puzzle::blank("t", 3, 2, "none");
        p.grid = vec!["C.T".into(), "#.#".into()];
        // The first call: the crossing check only.
        let v = spots_step(&p, "r1", &o, "CAT", 2000, None).unwrap();
        assert_eq!(v["spots"][0]["pending"], true);
        assert_eq!(v["done"], false);
        // The next call with the same grid and word runs the fill check.
        let v = spots_step(&p, "r1", &o, "CAT", 2000, None).unwrap();
        assert_eq!(v["spots"][0]["verdict"], "viable");
        assert_eq!((v["done"].as_bool(), v["checked"].as_u64(), v["total"].as_u64()), (Some(true), Some(1), Some(1)));
        // A new grid starts over.
        let v = spots_step(&p, "r2", &o, "CAT", 2000, None).unwrap();
        assert_eq!(v["spots"][0]["pending"], true);
    }
}

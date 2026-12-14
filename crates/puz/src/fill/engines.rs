//! Optional search engines for the native, one-command CLI. Each uses its own
//! upstream library with the same puzzle and active dictionary supplied by puz.
use anyhow::{Context, Result, bail, ensure};
use puz_core::puzzle::Puzzle;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use swords_fill::{autofill, engine, words};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Solver {
    /// Find a fill and improve weak answers (default).
    Swords,
    /// John Hawksley's Orca, first complete fill.
    Orca,
    /// Ryan Fitzgerald's Ingrid Core, first complete fill.
    Ingrid,
}

enum Outcome {
    Filled(String),
    Exhausted,
    Timeout,
}

type Dictionary = BTreeMap<String, u16>;

fn dictionary(p: &Puzzle, options: &engine::Options) -> Result<Dictionary> {
    let lengths: HashSet<_> = p.slots().iter().map(|s| s.len).collect();
    let prefs = words::choices();
    let mut scores = Dictionary::new();
    let mut add = |text: &str| {
        for entry in puz_core::lists::parse(text).entries {
            if lengths.contains(&entry.norm.len()) {
                scores.entry(entry.norm.into_string()).or_insert(entry.raw);
            }
        }
    };
    if !options.no_default_list {
        add(&engine::wordlist_text().context("No word list loaded")?);
    } else {
        ensure!(!options.wordlists.is_empty(), "Supply --wordlist FILE with --no-default-list.");
    }
    for file in &options.wordlists {
        add(&std::fs::read_to_string(file).with_context(|| format!("Reading {}", file.display()))?);
    }
    for word in &prefs.liked {
        scores.insert(word.to_ascii_lowercase(), words::LIKED_SCORE);
    }
    for word in &prefs.banned {
        scores.remove(&word.to_ascii_lowercase());
    }
    // The shared quality report must see the same scores as the selected engine.
    if !options.wordlists.is_empty() {
        engine::set_wordlist(Some(scored_text(&scores)));
    }
    scores.retain(|_, score| *score >= options.min_score);
    // A supplied theme answer may be missing from the list. Both solvers
    // enforce uniqueness, so it cannot subsequently be used as a new answer.
    for word in p.slots().iter().filter_map(|s| s.answer()) {
        scores.entry(word.to_ascii_lowercase()).or_insert(options.min_score);
    }
    Ok(scores)
}

fn scored_text(scores: &Dictionary) -> String {
    let mut text = String::new();
    for (word, score) in scores {
        writeln!(text, "{word};{score}").unwrap();
    }
    text
}

fn orca(p: &Puzzle, scores: &Dictionary, max_shared: Option<usize>) -> Result<Outcome> {
    let layout = format!("{} {}\n{}", p.height(), p.width(), p.grid.join("\n"));
    let grid = orca_core::Grid::parse(&layout)?;
    let dict = orca_core::Dictionary::parse(&scored_text(scores))?;
    let config = orca_solver::SearchConfig { max_solutions: 1, progress_interval: 0, ..Default::default() };
    // Orca takes the first forbidden length. puz takes the longest allowed.
    let result = orca_solver::solve_grid(&grid, &dict, &config, max_shared.map_or(0, |n| n + 1), None);
    Ok(match result.solutions.into_iter().next() {
        Some((grid, _)) => Outcome::Filled(grid),
        None if result.exhausted => Outcome::Exhausted,
        None => Outcome::Timeout,
    })
}

fn ingrid(p: &Puzzle, scores: &Dictionary, options: &engine::Options, remaining: Duration) -> Result<Outcome> {
    use ingrid_upstream::backtracking_search::{FillFailure, find_fill};
    use ingrid_upstream::grid_config::{generate_grid_config_from_template_string, render_grid};
    use ingrid_upstream::word_list::{WordList, WordListSourceConfig, WordListSourceConfigProvider};

    let source = WordListSourceConfig {
        id: "puz".into(),
        enabled: true,
        provider: WordListSourceConfigProvider::Memory { words: scores.iter().map(|(w, s)| (w.clone(), *s)).collect() },
        normalization: None,
    };
    let dict = WordList::new(vec![source], None, Some(p.width().max(p.height())), options.max_shared_substring);
    let grid = generate_grid_config_from_template_string(dict, &p.grid.join("\n"), options.min_score);
    let config = grid.to_config_ref();
    Ok(match find_fill(&config, Some(remaining), None) {
        Ok(solution) => Outcome::Filled(render_grid(&config, &solution.choices).replace('.', "#")),
        Err(FillFailure::HardFailure) => Outcome::Exhausted,
        Err(FillFailure::Timeout) => Outcome::Timeout,
        Err(_) => bail!("Ingrid stopped before completing the search."),
    })
}

fn checked_grid(p: &Puzzle, raw: &str, scores: &Dictionary, max_shared: Option<usize>) -> Result<Vec<String>> {
    let rows: Vec<_> = raw.lines().map(str::to_ascii_uppercase).collect();
    ensure!(p.height() == rows.len(), "Engine returned the wrong number of rows.");
    for (before, after) in p.grid.iter().zip(&rows) {
        ensure!(
            before.len() == after.len() && before.bytes().zip(after.bytes()).all(|(a, b)| if a == b'.' { b.is_ascii_uppercase() } else { a == b }),
            "Engine changed a given or returned an incomplete grid."
        );
    }
    let mut filled = p.clone();
    filled.grid.clone_from(&rows);
    let mut seen = HashSet::new();
    let mut substrings = HashSet::new();
    for slot in filled.slots() {
        let word = slot.pattern.to_ascii_lowercase();
        ensure!(scores.contains_key(&word) && seen.insert(word.clone()), "Invalid or repeated answer {word}.");
        if let Some(n) = max_shared {
            let parts: HashSet<_> = word.as_bytes().windows(n + 1).map(|s| s.to_vec()).collect();
            ensure!(parts.into_iter().all(|part| substrings.insert(part)), "Answers exceed --max-shared-substring.");
        }
    }
    Ok(rows)
}

pub fn run(which: Solver, p: &Puzzle, options: engine::Options, budget: Duration) -> Result<autofill::AutofillReport> {
    let name = match which {
        Solver::Ingrid => "Ingrid Core",
        Solver::Orca => "Orca",
        Solver::Swords => unreachable!(),
    };
    ensure!(p.bars.is_empty() && p.rebus.is_empty(), "Use --engine swords for barred grids or rebus squares.");
    ensure!(options.max_shared_substring.is_none_or(|n| (3..=10).contains(&n)), "--max-shared-substring must be 3 to 10.");
    let slots = p.slots();
    ensure!(!slots.is_empty(), "The puzzle has no answer slots.");
    if which == Solver::Orca && slots.iter().any(|s| s.len < 3) {
        bail!("Orca requires entries of at least three letters. Choose swords or ingrid for shorter entries.");
    }
    let start = Instant::now();
    let remaining = || budget.saturating_sub(start.elapsed());
    let scores = dictionary(p, &options)?;
    let lengths: HashSet<_> = scores.keys().map(String::len).collect();
    if slots.iter().any(|s| !lengths.contains(&s.len)) {
        return Ok(autofill::first_fill_report(p, name, None, true, start));
    }
    if remaining().is_zero() {
        return Ok(autofill::first_fill_report(p, name, None, false, start));
    }
    // Orca's serial API has no deadline. Only the CLI owns this worker, and
    // only the main thread may write a puzzle. On timeout this process exits.
    let (send, recv) = mpsc::sync_channel(1);
    let input = p.clone();
    let limit = remaining();
    let max_shared = options.max_shared_substring;
    let worker = std::thread::Builder::new().name(name.into()).stack_size(8 << 20).spawn(move || {
        let result = match which {
            Solver::Orca => orca(&input, &scores, max_shared),
            Solver::Ingrid => ingrid(&input, &scores, &options, limit),
            Solver::Swords => unreachable!(),
        };
        let _ = send.send((result, scores));
    })?;
    let (grid, exhausted) = match recv.recv_timeout(remaining()) {
        Ok((result, scores)) => {
            worker.join().map_err(|_| anyhow::anyhow!("{name} worker failed"))?;
            match result? {
                Outcome::Filled(raw) => (Some(checked_grid(p, &raw, &scores, max_shared)?), false),
                Outcome::Exhausted => (None, true),
                Outcome::Timeout => (None, false),
            }
        }
        Err(mpsc::RecvTimeoutError::Timeout) => (None, false),
        Err(mpsc::RecvTimeoutError::Disconnected) => bail!("{name} stopped unexpectedly."),
    };
    Ok(autofill::first_fill_report(p, name, grid, exhausted, start))
}

//! What each word that fits an answer does to its crossings.
//!
//! For one open answer, each word's letters are put in and each open crossing keeps only its words
//! (after the whole grid's crossing check) that have that letter in that square. The crossings do
//! not cross each other, so the best fill of the crossings alone is each crossing's best word that
//! is left. Per word:
//!
//! - `fill`: the weakest word in that best local fill, the word itself included. Higher is better.
//! - `tight`: the fewest words any open crossing keeps. A word that leaves a crossing one or two
//!   choices makes the fill around it hard.
//! - `room`: how many words the crossings keep (the sum of log2 of each crossing's count). A tie
//!   breaker: a word that leaves its crossings more choice fills more easily.
//!
//! - `flex`: the grid's flexibility (`flex.rs`, the builder's "Flexibility" chip) with the word
//!   placed, estimated locally: the answer itself and its crossings change, the rest of the
//!   estimate stays as it is. Higher is better.
//! - `filler`: the word itself is one a clean fill avoids: on the fill's frequent-answer list, on
//!   the fill's glue list, a partial phrase (DARESTO) or green paint (`options::is_filler`). Among
//!   words whose local fill is about as good (the same `FILL_BAND`), clean words come first.
//!
//! It looks one step out (the crossings, not the answers past them), so it needs one pass over each
//! crossing's words and then a few lookups per word: every word of the answer is ranked in one call.
//! Dead ends past the crossings are the live check's job (`live.rs`).
use crate::engine::{build_config, slot_key, Options};
use crate::puzzle::{Dir, Puzzle};
use anyhow::{bail, Result};
use ingrid_core::arc_consistency::{establish_arc_consistency_for_static_grid, EliminationSet};
use ingrid_core::grid_config::{OwnedGridConfig, SlotId};
use ingrid_core::types::WordId;
use serde::Serialize;
use std::cmp::Ordering;

/// One word's effect on its crossings.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WordFit {
    pub word: String,
    /// The word's own word-list score.
    pub score: u16,
    /// The weakest word in the best fill of the crossings with this word in (itself included).
    pub fill: u16,
    /// The fewest words any open crossing keeps (None when no crossing is open).
    pub tight: Option<usize>,
    /// log2 of the words the open crossings keep, summed (rounded to tenths).
    pub room: f32,
    /// The word itself is filler: on the fill's frequent-answer list, a partial phrase, green paint
    /// (`options::is_filler`).
    pub filler: bool,
    /// The grid's flexibility with the word placed (see the module docs; None: no empty square left).
    pub flex: Option<f32>,
}

/// Local fills within this many points count as about as good, so a clean word goes before filler.
pub const FILL_BAND: u16 = 10;

#[derive(Debug, Clone, Serialize)]
pub struct AroundReport {
    pub slot: String,
    /// Words that fit the answer (the crossing check), as in `candidates`.
    pub total: usize,
    /// The first word given, in the ranked order.
    pub offset: usize,
    /// Best first: the most flexibility left, to one decimal (as shown), then clean words before
    /// filler, then the best weakest word (by `FILL_BAND`), then the exact flexibility, then the best
    /// weakest word, then the most choice in the tightest crossing, then the most choice overall,
    /// then the word's own score, then A-Z.
    pub words: Vec<WordFit>,
}

/// Better first (see `AroundReport::words`).
pub fn compare(a: &WordFit, b: &WordFit) -> Ordering {
    let band = |t: Option<usize>| t.map_or(u32::MAX, |t| (t + 1).ilog2());
    let shown = |f: Option<f32>| f.map_or(i64::MAX, |f| (f * 10.0).round() as i64);
    let exact = |f: Option<f32>| f.unwrap_or(f32::INFINITY);
    shown(b.flex)
        .cmp(&shown(a.flex))
        .then(a.filler.cmp(&b.filler))
        .then((b.fill / FILL_BAND).cmp(&(a.fill / FILL_BAND)))
        .then(exact(b.flex).partial_cmp(&exact(a.flex)).unwrap_or(Ordering::Equal))
        .then(b.fill.cmp(&a.fill))
        .then(band(b.tight).cmp(&band(a.tight)))
        .then(b.room.partial_cmp(&a.room).unwrap_or(Ordering::Equal))
        .then(b.score.cmp(&a.score))
        .then(a.word.cmp(&b.word))
}

/// Rank every word that fits the answer `slot` by what it does to its crossings, and give `limit`
/// of them from `offset`. `words`, when given, ranks only those (words that don't fit are left out).
pub fn around(p: &Puzzle, o: &Options, slot: &str, offset: usize, limit: usize, words: Option<&[String]>) -> Result<AroundReport> {
    let info = p.find_slot(slot)?;
    if info.rebus {
        bail!("{} has a rebus square; the word list has no words for it", crate::edit::label(&info));
    }
    let cfg = build_config(p, o)?;
    let r = cfg.to_config_ref();
    let Some(sc) = cfg.slot_configs.iter().find(|s| slot_key(&cfg, s.id) == info.key) else {
        bail!("slot {} not found in engine config", info.key);
    };
    let s = sc.id;
    let label = format!("{}{}", info.number, if info.dir == Dir::Across { "A" } else { "D" });
    let mut base = EliminationSet::build_all(&cfg.slot_configs, &cfg.word_list);
    if establish_arc_consistency_for_static_grid(&r, &mut base).is_err() {
        // No fill as the grid is: no word works, so there is nothing to rank.
        return Ok(AroundReport { slot: label, total: 0, offset, words: vec![] });
    }
    let base = &base;
    let open = |i: SlotId| cfg.slot_options[i].iter().copied().filter(move |&w| !base[i].contains(w));
    let fixed = |i: SlotId| cfg.slot_configs[i].complete_fill(r.fill, r.width).is_some();
    // Per open crossing (by the square in this answer): per letter, how many of its words have that
    // letter there, and the best score among them.
    let glyphs = cfg.word_list.glyphs.len();
    let crossings: Vec<(usize, Vec<usize>, Vec<u16>)> = sc
        .crossings
        .iter()
        .enumerate()
        .filter_map(|(cell, c)| c.as_ref().map(|c| (cell, c)))
        .filter(|(_, c)| !fixed(c.other_slot_id))
        .map(|(cell, c)| {
            let len = cfg.slot_configs[c.other_slot_id].length;
            let mut count = vec![0usize; glyphs];
            let mut best = vec![0u16; glyphs];
            for w in open(c.other_slot_id) {
                let word = &cfg.word_list.words[len][w];
                let g = word.glyphs[c.other_slot_cell];
                count[g] += 1;
                best[g] = best[g].max(word.score);
            }
            (cell, count, best)
        })
        .collect();
    // The flexibility estimate as the grid is, and what this answer adds to it: log n_s and, at
    // each open crossing square, the log of the chance both answers agree on its letter.
    let lists: Vec<Vec<WordId>> = (0..cfg.slot_configs.len()).map(|i| open(i).collect()).collect();
    let whole = crate::flex::estimate(&cfg, &lists, &p.grid);
    let rows: Vec<Vec<char>> = p.grid.iter().map(|r| r.chars().collect()).collect();
    let empty_at = |(x, y): (usize, usize)| rows.get(y).and_then(|r| r.get(x)).is_some_and(|&c| c == '.');
    let coords = sc.cell_coords();
    let mine_empty = coords.iter().filter(|&&c| empty_at(c)).count();
    let n_s = lists[s].len().max(1) as f64;
    let mut own = n_s.ln();
    // Per open crossing whose square here is empty: (cell, words it keeps now).
    let mut cross_info: Vec<(usize, f64)> = vec![];
    for (cell, count, _) in &crossings {
        let n_c: usize = count.iter().sum();
        if !empty_at(coords[*cell]) || n_c == 0 {
            continue;
        }
        let mut p_s = vec![0.0f64; glyphs];
        for &w in &lists[s] {
            p_s[cfg.word_list.words[len_of(&cfg, s)][w].glyphs[*cell]] += 1.0;
        }
        let agree: f64 = p_s.iter().zip(count).map(|(a, b)| (a / n_s) * (*b as f64 / n_c as f64)).sum();
        if agree > 0.0 {
            own += agree.ln();
        }
        cross_info.push((*cell, n_c as f64));
    }
    let ids: Vec<WordId> = match words {
        Some(words) => {
            let by: std::collections::HashMap<String, WordId> = open(s).map(|w| (name(&cfg, s, w).to_lowercase(), w)).collect();
            words.iter().filter_map(|x| by.get(&x.to_lowercase()).copied()).collect()
        }
        None => open(s).collect(),
    };
    let len = sc.length;
    let mut out: Vec<WordFit> = ids
        .iter()
        .map(|&w| {
            let word = &cfg.word_list.words[len][w];
            let mut fill = word.score;
            let mut tight: Option<usize> = None;
            let mut room = 0.0f32;
            for (cell, count, best) in &crossings {
                let g = word.glyphs[*cell];
                // The crossing check keeps only words with support, so the count is at least 1.
                let n = count[g];
                fill = fill.min(best[g]);
                tight = Some(tight.map_or(n, |t| t.min(n)));
                room += (n.max(1) as f32).log2();
            }
            let filler = crate::options::is_filler(&word.canonical_string);
            let flex = whole.filter(|f| f.log_fills.is_finite() && f.empty > mine_empty).map(|f| {
                let mut log_n = f.log_fills - own;
                for (cell, count, _) in &crossings {
                    if let Some((_, n_c)) = cross_info.iter().find(|(c, _)| c == cell) {
                        log_n += (count[word.glyphs[*cell]].max(1) as f64).ln() - n_c.ln();
                    }
                }
                ((log_n / (f.empty - mine_empty) as f64).exp() as f32 * 100.0).round() / 100.0
            });
            WordFit { word: word.canonical_string.clone(), score: word.score, fill, tight, room: (room * 10.0).round() / 10.0, filler, flex }
        })
        .collect();
    out.sort_by(compare);
    let total = out.len();
    let words = out.into_iter().skip(offset).take(limit).collect();
    Ok(AroundReport { slot: label, total, offset, words })
}

fn len_of(cfg: &OwnedGridConfig, s: SlotId) -> usize {
    cfg.slot_configs[s].length
}

fn name(cfg: &OwnedGridConfig, s: SlotId, w: WordId) -> String {
    cfg.word_list.words[cfg.slot_configs[s].length][w].canonical_string.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Options that use only the given words with their scores.
    fn list(name: &str, words: &[(&str, u16)]) -> Options {
        let path = std::env::temp_dir().join(format!("puz-around-{name}-{}.dict", std::process::id()));
        std::fs::write(&path, words.iter().map(|(w, s)| format!("{w};{s}\n")).collect::<String>()).unwrap();
        Options { min_score: 0, max_shared_substring: None, wordlists: vec![path], no_default_list: true, ..Default::default() }
    }

    fn grid(rows: &[&str]) -> Puzzle {
        let mut p = Puzzle::blank("t", rows[0].len(), rows.len(), "none");
        p.grid = rows.iter().map(|r| r.to_string()).collect();
        p
    }

    #[test]
    fn ranks_words_by_their_crossings() {
        // 1A is D.G. DIG leaves 2D I? (IX 60), DOG leaves O? (OX 20), DUG leaves U? (UX 0).
        let o = list("rank", &[("dig", 50), ("dog", 70), ("dug", 60), ("ix", 60), ("ox", 20), ("ux", 0)]);
        let p = grid(&["D.G", "#.#"]);
        let r = around(&p, &o, "0,0,across", 0, 10, None).unwrap();
        let get = |w: &str| r.words.iter().find(|x| x.word.eq_ignore_ascii_case(w)).cloned().unwrap();
        assert_eq!(get("dig").fill, 50, "its own score is the weakest");
        assert_eq!(get("dog").fill, 20, "OX is the weakest");
        assert_eq!(r.words[0].word.to_lowercase(), "dig", "DIG's local fill is the best, though DOG scores higher");
        assert_eq!(get("dog").tight, Some(1), "O? keeps only OX");
        // Each word fills the answer and leaves 2D one word: the flexibility left is one fill over
        // the one empty square left, for every word.
        assert!(r.words.iter().all(|x| x.flex == Some(1.0)), "{:?}", r.words);
    }

    #[test]
    fn clean_words_before_filler_with_a_similar_fill() {
        let w = |word: &str, fill: u16, filler: bool| WordFit { word: word.into(), score: 55, fill, tight: None, room: 0.0, filler, flex: Some(1.5) };
        let mut v = vec![w("daresto", 55, true), w("canasta", 50, false), w("caramba", 60, false), w("barista", 40, false)];
        v.sort_by(compare);
        let order: Vec<&str> = v.iter().map(|x| x.word.as_str()).collect();
        assert_eq!(order, ["caramba", "canasta", "barista", "daresto"], "with the same flexibility left, filler goes below every clean word");
    }

    #[test]
    fn given_words_and_pages() {
        let o = list("page", &[("dig", 50), ("dog", 70), ("ix", 60), ("ox", 20)]);
        let p = grid(&["D.G", "#.#"]);
        let r = around(&p, &o, "0,0,across", 1, 1, None).unwrap();
        assert_eq!(r.total, 2);
        assert_eq!(r.words.len(), 1);
        assert!(r.words[0].word.eq_ignore_ascii_case("dog"), "ranked: DIG (fill 50), then DOG (fill 20)");
        let words = vec!["DIG".to_string(), "ZZZ".to_string()];
        let r = around(&p, &o, "0,0,across", 0, 10, Some(&words)).unwrap();
        assert_eq!(r.words.len(), 1);
    }

    /// The real list on a 15x15: time 200 words. Run with PUZ_FILL_WORDLIST set and --nocapture.
    #[test]
    fn speed_on_a_real_grid() {
        crate::need_list!();
        let p = grid(&[
            "....#.....#....",
            "....#.....#....",
            "...............",
            "...#....#......",
            "###.....#......",
            "......#....#...",
            ".....#.....#...",
            "....#.....#....",
            "...#.....#.....",
            "...#....#......",
            "......#.....###",
            "......#....#...",
            "...............",
            "....#.....#....",
            "....#.....#....",
        ]);
        let o = Options::default();
        let t = std::time::Instant::now();
        let r = around(&p, &o, "0,2,across", 0, 200, None).unwrap();
        eprintln!("{} of {} words in {:?}", r.words.len(), r.total, t.elapsed());
        let mut fills: Vec<_> = r.words.iter().map(|w| (w.fill, w.tight)).collect();
        fills.sort_unstable();
        fills.dedup();
        eprintln!("distinct (fill, tight): {}; top: {:?}; last: {:?}", fills.len(), &r.words[..3], r.words.last());
        let t = std::time::Instant::now();
        around(&p, &o, "0,2,across", 0, 200, None).unwrap();
        eprintln!("again (list loaded): {:?}", t.elapsed());
        assert!(!r.words.is_empty());
    }
}

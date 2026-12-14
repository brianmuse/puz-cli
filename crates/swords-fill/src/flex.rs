//! Flexibility: how much room the grid's empty squares have, as one number per empty square.
//!
//! The estimate (cheap: one pass over each open answer's word list, no search):
//!
//! - Each answer with an empty square has `n_s` words that still fit it (its pattern, the word
//!   list's score cutoff, bans and the quality floor, after the crossing check). If the answers
//!   were independent, there would be `Π n_s` ways to fill the grid.
//! - Each empty square where two open answers cross must get the same letter from both. If the
//!   across word's letter there has the distribution `p` (over its words) and the down word's has
//!   `q`, the two agree with probability `Σ_l p(l)·q(l)`. Multiplying every such factor in gives
//!   the standard independent-constraint estimate of the number of full fills:
//!   `log N ≈ Σ_s log n_s + Σ_c log Σ_l p_c(l)·q_c(l)`.
//!   (`1 / Σ p·q` is the square's effective alphabet: 26 for even, unrelated letters, 1 when both
//!   answers can only take one letter.)
//! - Flexibility = `exp(log N / U)`, with `U` the number of empty squares: the fills per empty
//!   square, as a geometric mean. Above 1: room to choose. About 1: tight. Below 1: the grid
//!   probably has no fill. An answer with no word left gives 0. A full grid has none.

use ingrid_core::grid_config::OwnedGridConfig;
use ingrid_core::types::WordId;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Flex {
    /// Estimated fills per empty square (geometric mean). 0 when some answer has no word left.
    pub value: f64,
    /// Natural log of the estimated number of full fills (minus infinity is sent as null).
    #[serde(serialize_with = "finite_or_null")]
    pub log_fills: f64,
    /// Empty squares counted.
    pub empty: usize,
}

fn finite_or_null<S: serde::Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
    if v.is_finite() { s.serialize_some(v) } else { s.serialize_none() }
}

/// Green at or above this, amber down to `TIGHT`, red below it. From runs on example and
/// test grids: open themeless grids are 2+, hard corners near 1, dead ends under 1.
pub const ROOMY: f64 = 1.2;
pub const TIGHT: f64 = 1.0;

/// The estimate for a built config. `options[s]` is the words still possible in answer `s`
/// (for example the crossing check's pruned lists). `grid` is the puzzle's rows (`.` = empty).
/// None when the grid has no empty square in any answer.
pub fn estimate(cfg: &OwnedGridConfig, options: &[Vec<WordId>], grid: &[String]) -> Option<Flex> {
    let rows: Vec<Vec<char>> = grid.iter().map(|r| r.chars().collect()).collect();
    let empty_at = |(x, y): (usize, usize)| rows.get(y).and_then(|r| r.get(x)).is_some_and(|&c| c == '.');
    let glyphs = cfg.word_list.glyphs.len().max(1);
    // Letter distribution per empty square of each open answer: dist[slot][cell] (empty for filled cells).
    let mut dist: Vec<Vec<Vec<f64>>> = vec![Vec::new(); cfg.slot_configs.len()];
    let mut log_n = 0.0;
    let mut dead = false;
    let mut cells = std::collections::HashSet::new();
    for s in &cfg.slot_configs {
        let coords = s.cell_coords();
        let open: Vec<bool> = coords.iter().map(|&c| empty_at(c)).collect();
        if !open.iter().any(|&o| o) {
            continue;
        }
        cells.extend(coords.iter().zip(&open).filter(|(_, o)| **o).map(|(c, _)| *c));
        let words = &options[s.id];
        if words.is_empty() {
            dead = true;
            continue;
        }
        log_n += (words.len() as f64).ln();
        let mut d = vec![Vec::new(); s.length];
        for (i, &o) in open.iter().enumerate() {
            if o && s.crossings[i].is_some() {
                d[i] = vec![0.0; glyphs];
            }
        }
        let list = &cfg.word_list.words[s.length];
        for &w in words {
            let g = &list[w].glyphs;
            for (i, cell) in d.iter_mut().enumerate() {
                if let Some(slot) = cell.get_mut(g[i]) {
                    *slot += 1.0;
                }
            }
        }
        let n = words.len() as f64;
        for cell in &mut d {
            cell.iter_mut().for_each(|v| *v /= n);
        }
        dist[s.id] = d;
    }
    if cells.is_empty() {
        return None;
    }
    let empty = cells.len();
    if dead {
        return Some(Flex { value: 0.0, log_fills: f64::NEG_INFINITY, empty });
    }
    // Each crossing once: from the answer with the lower id.
    for s in &cfg.slot_configs {
        for (i, c) in s.crossings.iter().enumerate() {
            let Some(c) = c else { continue };
            if c.other_slot_id < s.id {
                continue;
            }
            let (Some(p), Some(q)) = (dist[s.id].get(i), dist[c.other_slot_id].get(c.other_slot_cell)) else { continue };
            if p.is_empty() || q.is_empty() {
                continue;
            }
            let agree: f64 = p.iter().zip(q).map(|(a, b)| a * b).sum();
            if agree <= 0.0 {
                return Some(Flex { value: 0.0, log_fills: f64::NEG_INFINITY, empty });
            }
            log_n += agree.ln();
        }
    }
    Some(Flex { value: (log_n / empty as f64).exp(), log_fills: log_n, empty })
}

/// The same estimate for groups of empty squares (the regions of `region.rs`). `group(x, y)` is
/// the group of an empty square, or None to leave it out; `groups` is the number of groups.
///
/// Each group counts its own empty squares and the crossing squares it holds. An answer whose
/// empty squares fall in several groups gives each group a share of `log n_s`, by its share of
/// those squares. So the groups' `log_fills` add up to the whole grid's (when every square is in
/// a group). A group is 0 (dead) when an answer through it has no word left, or when a crossing
/// square it holds has no letter both answers can take. None for a group with no empty square.
pub fn estimate_groups(cfg: &OwnedGridConfig, options: &[Vec<WordId>], grid: &[String], group: &dyn Fn(usize, usize) -> Option<usize>, groups: usize) -> Vec<Option<Flex>> {
    let rows: Vec<Vec<char>> = grid.iter().map(|r| r.chars().collect()).collect();
    let empty_at = |(x, y): (usize, usize)| rows.get(y).and_then(|r| r.get(x)).is_some_and(|&c| c == '.');
    let glyphs = cfg.word_list.glyphs.len().max(1);
    let mut dist: Vec<Vec<Vec<f64>>> = vec![Vec::new(); cfg.slot_configs.len()];
    let mut log_n = vec![0.0; groups];
    let mut dead = vec![false; groups];
    let mut cells: Vec<std::collections::HashSet<(usize, usize)>> = vec![Default::default(); groups];
    for s in &cfg.slot_configs {
        let coords = s.cell_coords();
        let open: Vec<bool> = coords.iter().map(|&c| empty_at(c)).collect();
        // Empty squares of this answer per group.
        let mut share = vec![0usize; groups];
        let mut total = 0usize;
        for (&c, _) in coords.iter().zip(&open).filter(|(_, o)| **o) {
            total += 1;
            if let Some(g) = group(c.0, c.1).filter(|&g| g < groups) {
                share[g] += 1;
                cells[g].insert(c);
            }
        }
        if total == 0 {
            continue;
        }
        let words = &options[s.id];
        if words.is_empty() {
            for (g, &n) in share.iter().enumerate() {
                if n > 0 {
                    dead[g] = true;
                }
            }
            continue;
        }
        let ln = (words.len() as f64).ln();
        for (g, &n) in share.iter().enumerate() {
            log_n[g] += ln * n as f64 / total as f64;
        }
        let mut d = vec![Vec::new(); s.length];
        for (i, &o) in open.iter().enumerate() {
            if o && s.crossings[i].is_some() {
                d[i] = vec![0.0; glyphs];
            }
        }
        let list = &cfg.word_list.words[s.length];
        for &w in words {
            let g = &list[w].glyphs;
            for (i, cell) in d.iter_mut().enumerate() {
                if let Some(slot) = cell.get_mut(g[i]) {
                    *slot += 1.0;
                }
            }
        }
        let n = words.len() as f64;
        for cell in &mut d {
            cell.iter_mut().for_each(|v| *v /= n);
        }
        dist[s.id] = d;
    }
    for s in &cfg.slot_configs {
        let coords = s.cell_coords();
        for (i, c) in s.crossings.iter().enumerate() {
            let Some(c) = c else { continue };
            if c.other_slot_id < s.id {
                continue;
            }
            let (Some(p), Some(q)) = (dist[s.id].get(i), dist[c.other_slot_id].get(c.other_slot_cell)) else { continue };
            if p.is_empty() || q.is_empty() {
                continue;
            }
            let Some(g) = group(coords[i].0, coords[i].1).filter(|&g| g < groups) else { continue };
            let agree: f64 = p.iter().zip(q).map(|(a, b)| a * b).sum();
            if agree <= 0.0 {
                dead[g] = true;
            } else {
                log_n[g] += agree.ln();
            }
        }
    }
    (0..groups)
        .map(|g| {
            let empty = cells[g].len();
            if empty == 0 {
                None
            } else if dead[g] {
                Some(Flex { value: 0.0, log_fills: f64::NEG_INFINITY, empty })
            } else {
                Some(Flex { value: (log_n[g] / empty as f64).exp(), log_fills: log_n[g], empty })
            }
        })
        .collect()
}

/// A short word for a value: roomy, tight or overconstrained.
pub fn band(v: f64) -> &'static str {
    if v >= ROOMY {
        "roomy"
    } else if v >= TIGHT {
        "tight"
    } else {
        "overconstrained"
    }
}

/// One line for the status commands.
pub fn describe(f: Option<Flex>) -> String {
    match f {
        None => "Flexibility: none (no empty squares).".into(),
        Some(f) => format!("Flexibility: {:.2} ({}; {} empty squares).", f.value, band(f.value), f.empty),
    }
}

#[cfg(test)]
mod tests {
    use crate::engine::Options;
    use crate::live::Analysis;
    use crate::puzzle::Puzzle;

    fn flex(rows: &[&str]) -> Option<f64> {
        let mut p = Puzzle::blank("t", rows[0].len(), rows.len(), "rotational");
        p.grid = rows.iter().map(|r| r.to_string()).collect();
        let a = Analysis::new(&p, &Options { min_score: 50, ..Default::default() }, Default::default()).unwrap();
        a.flexibility.map(|f| f.value)
    }

    #[test]
    fn orders_open_tight_dead_and_full() {
        crate::need_list!();
        let open = flex(&["....#", ".....", ".....", ".....", "#...."]).unwrap();
        let tight = flex(&["QZ..#", ".....", ".....", ".....", "#...."]).unwrap();
        let dead = flex(&["QZX.#", ".....", ".....", ".....", "#...."]).unwrap();
        assert!(open > tight, "open {open} tight {tight}");
        assert!(open > 1.0, "open {open}");
        assert_eq!(dead, 0.0);
        assert_eq!(flex(&["CAT", "ARE", "BED"]), None);
    }
}

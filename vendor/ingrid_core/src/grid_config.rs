//! This module implements code for configuring a crossword-filling operation, independent of the
//! specific fill algorithm.

use fancy_regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[cfg(feature = "serde")]
use serde_derive::{Deserialize, Serialize};

#[cfg(feature = "serde")]
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::types::{GlyphId, WordId};
use crate::util::build_glyph_counts_by_cell;
use crate::word_list::WordList;

/// An identifier for the intersection between two slots; these correspond one-to-one with checked
/// squares in the grid and are used to track weights (i.e., how often each square is involved in
/// a domain wipeout).
pub type CrossingId = usize;

/// An identifier for a given slot, based on its index in the `GridConfig`'s `slot_configs` field.
pub type SlotId = usize;

/// Zero-indexed x and y coords for a cell in the grid, where y = 0 in the top row.
pub type GridCoord = (usize, usize);

/// The direction that a slot is facing.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
#[allow(dead_code)]
pub enum Direction {
    Across,
    Down,
}

/// A struct representing a crossing between one slot and another, referencing the other slot's id
/// and the location of the intersection within the other slot.
#[derive(Debug, Clone)]
pub struct Crossing {
    pub other_slot_id: SlotId,
    pub other_slot_cell: usize,
    pub crossing_id: CrossingId,
}

/// A struct representing the aspects of a slot in the grid that are static during filling.
#[derive(Debug, Clone)]
pub struct SlotConfig {
    pub id: SlotId,
    pub start_cell: GridCoord,
    pub direction: Direction,
    pub length: usize,
    pub crossings: Vec<Option<Crossing>>,
    pub min_score_override: Option<u16>,
    pub filter_pattern: Option<Regex>,
}

impl SlotConfig {
    /// Generate the coords for each cell of this slot.
    #[must_use]
    pub fn cell_coords(&self) -> Vec<GridCoord> {
        (0..self.length)
            .map(|cell_idx| match self.direction {
                Direction::Across => (self.start_cell.0 + cell_idx, self.start_cell.1),
                Direction::Down => (self.start_cell.0, self.start_cell.1 + cell_idx),
            })
            .collect()
    }

    /// Generate the indices of this slot's cells in a flat fill array like `GridConfig.fill`.
    #[must_use]
    pub fn cell_fill_indices(&self, grid_width: usize) -> Vec<usize> {
        self.cell_coords()
            .iter()
            .map(|loc| loc.0 + loc.1 * grid_width)
            .collect()
    }

    /// Get the values of this slot's cells in a flat fill array like `GridConfig.fill`.
    #[must_use]
    pub fn fill(&self, fill: &[Option<GlyphId>], grid_width: usize) -> Vec<Option<GlyphId>> {
        self.cell_fill_indices(grid_width)
            .iter()
            .map(|&idx| fill[idx])
            .collect()
    }

    /// Get this slot's `fill` if and only if all of its cells are populated.
    #[must_use]
    pub fn complete_fill(
        &self,
        fill: &[Option<GlyphId>],
        grid_width: usize,
    ) -> Option<Vec<GlyphId>> {
        self.fill(fill, grid_width).into_iter().collect()
    }

    /// Generate a `SlotSpec` identifying this slot.
    #[must_use]
    pub fn slot_spec(&self) -> SlotSpec {
        SlotSpec {
            start_cell: self.start_cell,
            direction: self.direction,
            length: self.length,
        }
    }

    /// Generate a string key identifying this slot.
    #[must_use]
    pub fn slot_key(&self) -> String {
        self.slot_spec().to_key()
    }
}

/// A struct holding references to all of the information needed as input to a crossword filling
/// operation.
#[allow(dead_code)]
#[derive(Clone)]
pub struct GridConfig<'a> {
    /// The word list used to fill the grid; see `word_list.rs`.
    pub word_list: &'a WordList,

    /// A flat array of letters filled into the grid, in order of row and then column. `None` can
    /// represent a block or an unfilled cell.
    pub fill: &'a [Option<GlyphId>],

    /// Config representing all of the slots in the grid and their crossings.
    pub slot_configs: &'a [SlotConfig],

    /// An array of available words for each (respective) slot, based on both the word list config
    /// and the existing letters filled into the grid.
    pub slot_options: &'a [Vec<WordId>],

    /// The width and height of the grid.
    pub width: usize,
    pub height: usize,

    /// The number of distinct crossings represented in all of the `slot_configs`.
    pub crossing_count: usize,

    /// An optional atomic flag that can be set to signal that the fill operation should be canceled.
    pub abort: Option<&'a AtomicBool>,
}

/// A struct that owns a copy of each piece of information needed by `GridConfig`.
pub struct OwnedGridConfig {
    /// puz: shared, read-only after the config is built, so many searches use one list. A config
    /// whose grid needs a new hidden word or letter gets its own copy (`Arc::make_mut`).
    pub word_list: Arc<WordList>,
    pub fill: Vec<Option<GlyphId>>,
    pub slot_configs: Vec<SlotConfig>,
    pub slot_options: Vec<Vec<WordId>>,
    pub width: usize,
    pub height: usize,
    pub crossing_count: usize,
    pub abort: Option<Arc<AtomicBool>>,
}

impl OwnedGridConfig {
    #[allow(dead_code)]
    #[must_use]
    pub fn to_config_ref(&self) -> GridConfig<'_> {
        GridConfig {
            word_list: &self.word_list,
            fill: &self.fill,
            slot_configs: &self.slot_configs,
            slot_options: &self.slot_options,
            width: self.width,
            height: self.height,
            crossing_count: self.crossing_count,
            abort: self.abort.as_deref(),
        }
    }
}

/// Given a configured grid, reorder the options for each slot so that the "best" choices are at the
/// front. This is a balance between fillability (the most important factor, since our odds of being
/// able to find a fill in a reasonable amount of time depend on how many tries it takes us to find
/// a usable word for each slot) and quality metrics like word score and letter score.
#[allow(clippy::cast_lossless)]
pub fn sort_slot_options(
    word_list: &WordList,
    slot_configs: &[SlotConfig],
    slot_options: &mut [Vec<WordId>],
) {
    sort_slot_options_weighted(word_list, slot_configs, slot_options, 0.0);
}

/// The word-list score where a word stops being weak (puz: `words::GOOD`).
pub const WEAK_BELOW: u16 = 50;

/// puz: the weight of a word in the quality-weighted counts: 1 for a word at 50 or more, and
/// e^(beta * (score - 50) / 10) under 50. So a word 10 points under 50 counts as e^-beta of a good
/// word. Good words all count 1: a bonus for 55 over 50 made tight grids (all good words, at a
/// quality floor) much slower to fill on the benchmark.
#[must_use]
pub fn quality_weight(score: u16, beta: f32) -> f32 {
    if score >= WEAK_BELOW {
        return 1.0;
    }
    (beta * (f32::from(score) - f32::from(WEAK_BELOW)) / 10.0).exp()
}

/// puz: `sort_slot_options` with quality-weighted counts. With `beta` > 0, each crossing word
/// counts by its quality (`quality_weight`), not as 1, and the word's own weight joins the fill
/// score as one more term. So a word whose crossings leave mostly good words goes first, and a
/// weak word goes later. `beta` = 0 is Ingrid's own order.
#[allow(clippy::cast_lossless, clippy::cast_precision_loss)]
pub fn sort_slot_options_weighted(
    word_list: &WordList,
    slot_configs: &[SlotConfig],
    slot_options: &mut [Vec<WordId>],
    beta: f32,
) {
    if beta > 0.0 {
        sort_weighted(word_list, slot_configs, slot_options, beta);
        return;
    }
    // To calculate the fillability score for each word, we need statistics about which letters are
    // most likely to appear in each position for each slot.
    let par = parallel_worth_it(slot_options);
    let mut glyph_counts_by_cell_by_slot: Vec<_> = vec![Vec::new(); slot_configs.len()];
    for_each_slot(par, &mut glyph_counts_by_cell_by_slot, |i, out| {
        let slot_config = &slot_configs[i];
        *out = build_glyph_counts_by_cell(word_list, slot_config.length, &slot_options[slot_config.id]);
    });

    // puz: log10 of each count once, not once per word (the same values, so the same order).
    let log_counts: Vec<Vec<Vec<f32>>> = glyph_counts_by_cell_by_slot
        .iter()
        .map(|cells| cells.iter().map(|c| c.iter().map(|&n| (n as f32).log10()).collect()).collect())
        .collect();

    // Now we can actually sort the options. puz: each slot on its own, so several at once.
    for_each_slot(par, slot_options, |slot_idx, slot_options| {
        let slot_config = &slot_configs[slot_idx];

        slot_options.sort_by_cached_key(|&option| {
            let word = &word_list.words[slot_config.length][option];

            // To calculate the fill score for a word, average the logarithms of the number of
            // crossing options that are compatible with each letter (based on the grid geometry).
            // This is kind of arbitrary, but it seems like it makes sense because we care a lot
            // more about the difference between 1 option and 5 options or 5 options and 20 options
            // than 100 options and 500 options.
            let fill_score = slot_config
                .crossings
                .iter()
                .zip(&word.glyphs)
                .map(|(crossing, &glyph)| match crossing {
                    Some(crossing) => log_counts[crossing.other_slot_id][crossing.other_slot_cell][glyph],
                    None => 0.0,
                })
                .fold(0.0, |a, b| a + b)
                / (slot_config.length as f32);

            // This is arbitrary, based on visual inspection of the ranges for each value. Generally
            // increasing the weight of `fill_score` relative to the other two will reduce fill
            // time.
            -((fill_score * 900.0) as i64
                + ((word.letter_score as f32) * 5.0) as i64
                + ((word.score as f32) * 5.0) as i64)
        });
    });
}

/// puz: run `f` on each slot's item, on up to 4 threads when `par` (not in WebAssembly). Each
/// item is worked on by itself, so the result is the same as one at a time.
fn for_each_slot<T: Send>(par: bool, items: &mut [T], f: impl Fn(usize, &mut T) + Sync) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let n = if par { crate::util::build_threads().min(items.len()) } else { 1 };
        if n > 1 {
            let next = std::sync::Mutex::new(items.iter_mut().enumerate());
            std::thread::scope(|s| {
                for _ in 0..n {
                    s.spawn(|| loop {
                        let item = next.lock().unwrap().next();
                        let Some((i, x)) = item else { break };
                        f(i, x);
                    });
                }
            });
            return;
        }
    }
    let _ = par;
    for (i, x) in items.iter_mut().enumerate() {
        f(i, x);
    }
}

/// puz: whether sorting these options is big enough work to share out over threads (a big
/// grid's first config, not a small refill area).
fn parallel_worth_it(slot_options: &[Vec<WordId>]) -> bool {
    slot_options.iter().map(Vec::len).sum::<usize>() >= 200_000
}

/// The weighted sort (`sort_slot_options_weighted` with `beta` > 0). Same key as Ingrid's, with
/// two changes: each crossing count is a sum of word weights, and the word's own weight is one
/// more term of the fill score (log10 of the weight, so the key stays a log of "weighted fills";
/// 0 for a good word, negative for a weak one).
#[allow(clippy::cast_lossless, clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn sort_weighted(word_list: &WordList, slot_configs: &[SlotConfig], slot_options: &mut [Vec<WordId>], beta: f32) {
    // Weight per score: the list's scores are small whole numbers, so look them up.
    let weight: Vec<f32> = (0..256u16).map(|s| quality_weight(s, beta)).collect();
    let w_of = |score: u16| weight.get(score as usize).copied().unwrap_or_else(|| quality_weight(score, beta));
    let par = parallel_worth_it(slot_options);
    let mut counts: Vec<Vec<Vec<f32>>> = vec![Vec::new(); slot_configs.len()];
    for_each_slot(par, &mut counts, |i, v| {
        let sc = &slot_configs[i];
        *v = vec![vec![0.0f32; word_list.glyphs.len()]; sc.length];
        for &id in &slot_options[sc.id] {
            let word = &word_list.words[sc.length][id];
            let w = w_of(word.score);
            for (cell, &glyph) in word.glyphs.iter().enumerate() {
                v[cell][glyph] += w;
            }
        }
    });
    // puz: each log10 once (the same values as per word, so the same order).
    let log_counts: Vec<Vec<Vec<f32>>> = counts.iter().map(|cells| cells.iter().map(|c| c.iter().map(|n| n.log10()).collect()).collect()).collect();
    let log_weight: Vec<f32> = weight.iter().map(|w| w.log10()).collect();
    let log_w_of = |score: u16| log_weight.get(score as usize).copied().unwrap_or_else(|| w_of(score).log10());
    for_each_slot(par, slot_options, |i, options| {
        let sc = &slot_configs[i];
        options.sort_by_cached_key(|&option| {
            let word = &word_list.words[sc.length][option];
            let cross: f32 = sc
                .crossings
                .iter()
                .zip(&word.glyphs)
                .map(|(crossing, &glyph)| match crossing {
                    // A weighted count under 1 (only weak words fit) adds a negative log: that
                    // letter is worse than one good crossing word. No word at all: -inf, last.
                    Some(c) => log_counts[c.other_slot_id][c.other_slot_cell][glyph],
                    None => 0.0,
                })
                .sum();
            let fill_score = (cross + log_w_of(word.score)) / (sc.length as f32);
            -((fill_score * 900.0) as i64 + ((word.letter_score as f32) * 5.0) as i64 + ((word.score as f32) * 5.0) as i64)
        });
    });
}

/// A struct identifying a specific slot in the grid.
#[derive(Debug, PartialEq, Eq, Hash, Clone)]
pub struct SlotSpec {
    pub start_cell: GridCoord,
    pub direction: Direction,
    pub length: usize,
}

impl SlotSpec {
    /// Parse a string like "1,2,down,5" into a `SlotSpec` struct.
    pub fn from_key(key: &str) -> Result<SlotSpec, String> {
        let key_parts: Vec<&str> = key.split(',').collect();
        if key_parts.len() != 4 {
            return Err(format!("invalid slot key: {key}"));
        }

        let x: Result<usize, _> = key_parts[0].parse();
        let y: Result<usize, _> = key_parts[1].parse();
        let direction: Option<Direction> = match key_parts[2] {
            "across" => Some(Direction::Across),
            "down" => Some(Direction::Down),
            _ => None,
        };
        let length: Result<usize, _> = key_parts[3].parse();

        if let (Ok(x), Ok(y), Some(direction), Ok(length)) = (x, y, direction, length) {
            Ok(SlotSpec {
                start_cell: (x, y),
                direction,
                length,
            })
        } else {
            Err(format!("invalid slot key: {key:?}"))
        }
    }

    /// Represent this slot as a string like "1,2,down,5".
    #[must_use]
    pub fn to_key(&self) -> String {
        let direction = match self.direction {
            Direction::Across => "across",
            Direction::Down => "down",
        };
        format!(
            "{},{},{},{}",
            self.start_cell.0, self.start_cell.1, direction, self.length,
        )
    }

    /// Does this spec match the given slot config?
    #[must_use]
    pub fn matches_slot(&self, slot: &SlotConfig) -> bool {
        self.start_cell == slot.start_cell
            && self.direction == slot.direction
            && self.length == slot.length
    }

    /// Generate the coords for each cell of this entry.
    #[must_use]
    pub fn cell_coords(&self) -> Vec<GridCoord> {
        (0..self.length)
            .map(|cell_idx| match self.direction {
                Direction::Across => (self.start_cell.0 + cell_idx, self.start_cell.1),
                Direction::Down => (self.start_cell.0, self.start_cell.1 + cell_idx),
            })
            .collect()
    }
}

/// Serialize a `SlotSpec` into a string key.
#[cfg(feature = "serde")]
impl Serialize for SlotSpec {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_key())
    }
}

/// Deserialize a `SlotSpec` from a string key.
#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for SlotSpec {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw_string = String::deserialize(deserializer)?;
        SlotSpec::from_key(&raw_string).map_err(serde::de::Error::custom)
    }
}

/// Given `GridEntry` structs specifying the positions of the slots in a grid, generate
/// `SlotConfig`s containing derived information about crossings, etc.
#[must_use]
pub fn generate_slot_configs(entries: &[SlotSpec]) -> (Vec<SlotConfig>, usize) {
    #[derive(Debug)]
    struct GridCell {
        entries: Vec<(usize, usize)>, // (entry index, cell index within entry)
        number: Option<u32>,
    }

    let mut slot_configs: Vec<SlotConfig> = vec![];

    // Build a map from cell location to entries involved, which we can then use to calculate
    // crossings.
    let mut cell_by_loc: HashMap<GridCoord, GridCell> = HashMap::new();

    for (entry_idx, entry) in entries.iter().enumerate() {
        for (cell_idx, &loc) in entry.cell_coords().iter().enumerate() {
            let grid_cell = cell_by_loc.entry(loc).or_insert_with(|| GridCell {
                entries: vec![],
                number: None,
            });
            grid_cell.entries.push((entry_idx, cell_idx));
        }
    }

    let mut ordered_coords: Vec<_> = cell_by_loc.keys().copied().collect();
    ordered_coords.sort_by_key(|&(x, y)| (y, x));
    let mut current_number = 1;
    for coord in ordered_coords {
        if cell_by_loc[&coord]
            .entries
            .iter()
            .any(|&(_, cell_idx)| cell_idx == 0)
        {
            cell_by_loc.get_mut(&coord).unwrap().number = Some(current_number);
            current_number += 1;
        }
    }

    // This is slightly tricky. When we're generating a Crossing, if
    // `(current_slot_id, crossing_slot_id)` is in this list, use its index; if not, use
    // `constraint_id_cache.len()` as the id and push `(crossing_slot_id, current_id)` into the list
    // so we can reuse it when we see the crossing from the other side. This wouldn't work if the
    // grid topology weren't 2D, so that each crossing is guaranteed to be seen by exactly two slots.
    let mut constraint_id_cache: Vec<(SlotId, SlotId)> = vec![];

    // Now we can build the actual slot configs.
    for (entry_idx, entry) in entries.iter().enumerate() {
        let crossings: Vec<Option<Crossing>> = entry
            .cell_coords()
            .iter()
            .map(|&loc| {
                let crossing_idxs: Vec<_> = cell_by_loc[&loc]
                    .entries
                    .iter()
                    .filter(|&&(e, _)| e != entry_idx)
                    .collect();

                if crossing_idxs.is_empty() {
                    None
                } else if crossing_idxs.len() > 1 {
                    panic!("More than two entries crossing in cell?");
                } else {
                    let &(other_slot_id, other_slot_cell) = crossing_idxs[0];

                    let crossing_id = if let Some(found_constraint_id) = constraint_id_cache
                        .iter()
                        .enumerate()
                        .find(|&(_, &id_pair)| id_pair == (entry_idx, other_slot_id))
                        .map(|(crossing_id, _)| crossing_id)
                    {
                        found_constraint_id
                    } else {
                        constraint_id_cache.push((other_slot_id, entry_idx));
                        constraint_id_cache.len() - 1
                    };

                    Some(Crossing {
                        other_slot_id,
                        other_slot_cell,
                        crossing_id,
                    })
                }
            })
            .collect();

        slot_configs.push(SlotConfig {
            id: entry_idx,
            start_cell: entry.start_cell,
            direction: entry.direction,
            length: entry.length,
            crossings,
            min_score_override: None,
            filter_pattern: None,
        });
    }

    (slot_configs, constraint_id_cache.len())
}

/// Given a single slot's fill, minimum score, and optional filter pattern, generate the possible
/// options for that slot by starting with the complete word list and then removing words that
/// contradict the criteria. If `allowed_word_ids` is provided, the given words will be included in
/// the options as long as they don't contradict the fill, regardless of whether they match the min
/// score and filter pattern.
pub fn generate_slot_options(
    word_list: &mut WordList,
    entry_fill: &[Option<GlyphId>],
    min_score: u16,
    filter_pattern: Option<&Regex>,
    allowed_word_ids: Option<&HashSet<WordId>>,
) -> Vec<WordId> {
    // If the slot is fully specified, we need to either use an existing word or create a new
    // (hidden) one.
    let complete_fill: Option<Vec<GlyphId>> = entry_fill.iter().copied().collect();

    if let Some(complete_fill) = complete_fill {
        let word_string: String = complete_fill
            .iter()
            .map(|&glyph_id| word_list.glyphs[glyph_id])
            .collect();

        let (_word_length, word_id) = word_list.get_word_id_or_add_hidden(&word_string);

        vec![word_id]
    } else {
        filter_slot_options(word_list, entry_fill, min_score, filter_pattern, allowed_word_ids)
    }
}

/// puz: the words of the list that fit a slot that is not complete (the read-only part of
/// `generate_slot_options`).
pub fn filter_slot_options(
    word_list: &WordList,
    entry_fill: &[Option<GlyphId>],
    min_score: u16,
    filter_pattern: Option<&Regex>,
    allowed_word_ids: Option<&HashSet<WordId>>,
) -> Vec<WordId> {
    let length = entry_fill.len();
    {
        let options: Vec<WordId> = (0..word_list.words[length].len())
            .filter(|&word_id| {
                let word = &word_list.words[length][word_id];
                let enforce_criteria = allowed_word_ids.map_or(true, |allowed_word_ids| {
                    !allowed_word_ids.contains(&word_id)
                });

                if enforce_criteria {
                    if word.hidden || word.score < min_score {
                        return false;
                    }

                    if let Some(filter_pattern) = filter_pattern.as_ref() {
                        if !filter_pattern
                            .is_match(&word.normalized_string)
                            .unwrap_or(false)
                        {
                            return false;
                        }
                    }
                }

                entry_fill.iter().enumerate().all(|(cell_idx, cell_fill)| {
                    cell_fill
                        .map(|g| g == word.glyphs[cell_idx])
                        .unwrap_or(true)
                })
            })
            .collect();

        options
    }
}

/// Given an input fill and an array of slot configs, generate the possible options for each slot
/// by starting with the complete word list and then removing words that contradict any fill that's
/// already present in the grid or violate criteria like minimum score or filter pattern.
pub fn generate_all_slot_options(
    word_list: &mut WordList,
    fill: &[Option<GlyphId>],
    slot_configs: &[SlotConfig],
    grid_width: usize,
    global_min_score: u16,
) -> Vec<Vec<WordId>> {
    slot_configs
        .iter()
        .map(|slot| {
            generate_slot_options(
                word_list,
                &slot.fill(fill, grid_width),
                slot.min_score_override.unwrap_or(global_min_score),
                slot.filter_pattern.as_ref(),
                None,
            )
        })
        .collect()
}

/// Generate an `OwnedGridConfig` representing a grid with specified entries.
#[must_use]
pub fn generate_grid_config<'a>(
    word_list: WordList,
    entries: &'a [SlotSpec],
    raw_fill: &'a [Option<String>],
    width: usize,
    height: usize,
    min_score: u16,
) -> OwnedGridConfig {
    generate_grid_config_weighted(word_list, entries, raw_fill, width, height, min_score, 0.0)
}

/// puz: `generate_grid_config` with the options sorted by `sort_slot_options_weighted`.
#[must_use]
pub fn generate_grid_config_weighted<'a>(
    word_list: WordList,
    entries: &'a [SlotSpec],
    raw_fill: &'a [Option<String>],
    width: usize,
    height: usize,
    min_score: u16,
    beta: f32,
) -> OwnedGridConfig {
    generate_grid_config_shared(Arc::new(word_list), entries, raw_fill, width, height, min_score, beta)
}

/// puz: add the letters and (hidden) words this grid's given entries need to the list, so a
/// config built from it later needs no copy. Copies the list only when something is missing and
/// the list is shared.
pub fn prepare_shared_word_list(word_list: &mut Arc<WordList>, entries: &[SlotSpec], raw_fill: &[Option<String>], width: usize) {
    let (slot_configs, _) = generate_slot_configs(entries);
    let mut fill: Vec<Option<GlyphId>> = Vec::with_capacity(raw_fill.len());
    for cell in raw_fill {
        fill.push(cell.as_ref().map(|c| {
            let ch = c.chars().next().unwrap();
            match word_list.glyph_id_by_char.get(&ch) {
                Some(&g) => g,
                None => Arc::make_mut(word_list).glyph_id_for_char(ch),
            }
        }));
    }
    for slot in &slot_configs {
        let entry_fill = slot.fill(&fill, width);
        if let Some(complete) = entry_fill.iter().copied().collect::<Option<Vec<GlyphId>>>() {
            let word: String = complete.iter().map(|&g| word_list.glyphs[g]).collect();
            if !word_list.word_id_by_string.contains_key(&word) {
                Arc::make_mut(word_list).get_word_id_or_add_hidden(&word);
            }
        }
    }
}

/// puz: `generate_grid_config_weighted` on a shared word list. The list is copied only when the
/// grid needs a letter or word it lacks (call `prepare_shared_word_list` first to avoid that).
#[must_use]
pub fn generate_grid_config_shared<'a>(
    word_list: Arc<WordList>,
    entries: &'a [SlotSpec],
    raw_fill: &'a [Option<String>],
    width: usize,
    height: usize,
    min_score: u16,
    beta: f32,
) -> OwnedGridConfig {
    generate_grid_config_sorted(word_list, entries, raw_fill, width, height, min_score, Some(beta))
}

/// puz: `generate_grid_config_shared`, with the options sorted by `sort_slot_options_weighted` at
/// `beta`, or (None) left in word-list order: enough for work that does not depend on the order,
/// such as the crossing check and the flexibility estimate.
#[must_use]
pub fn generate_grid_config_sorted<'a>(
    mut word_list: Arc<WordList>,
    entries: &'a [SlotSpec],
    raw_fill: &'a [Option<String>],
    width: usize,
    height: usize,
    min_score: u16,
    beta: Option<f32>,
) -> OwnedGridConfig {
    prepare_shared_word_list(&mut word_list, entries, raw_fill, width);
    let (slot_configs, crossing_count) = generate_slot_configs(entries);

    let fill: Vec<Option<GlyphId>> = raw_fill
        .iter()
        .map(|cell_str| cell_str.as_ref().map(|cell_str| word_list.glyph_id_by_char[&cell_str.chars().next().unwrap()]))
        .collect();

    // Slots with the same letters and score cutoff (and no pattern) have the same words: filter
    // the list once for each.
    let mut memo: HashMap<(Vec<Option<GlyphId>>, u16), Vec<WordId>> = HashMap::new();
    let mut slot_options: Vec<Vec<WordId>> = slot_configs
        .iter()
        .map(|slot| {
            let entry_fill = slot.fill(&fill, width);
            let min = slot.min_score_override.unwrap_or(min_score);
            match entry_fill.iter().copied().collect::<Option<Vec<GlyphId>>>() {
                Some(complete) => {
                    let word: String = complete.iter().map(|&g| word_list.glyphs[g]).collect();
                    vec![word_list.word_id_by_string[&word]]
                }
                None if slot.filter_pattern.is_none() => memo
                    .entry((entry_fill, min))
                    .or_insert_with_key(|(ef, _)| filter_slot_options(&word_list, ef, min, None, None))
                    .clone(),
                None => filter_slot_options(&word_list, &entry_fill, min, slot.filter_pattern.as_ref(), None),
            }
        })
        .collect();

    if let Some(beta) = beta {
        sort_slot_options_weighted(&word_list, &slot_configs, &mut slot_options, beta);
    }

    OwnedGridConfig {
        word_list,
        fill,
        slot_configs,
        slot_options,
        width,
        height,
        crossing_count,
        abort: None,
    }
}

/// Generate a list of `SlotSpec`s from a template string with . representing empty cells, # representing
/// blocks, and letters representing themselves.
#[allow(dead_code)]
#[must_use]
pub fn generate_slots_from_template_string(template: &str) -> Vec<SlotSpec> {
    fn build_words(template: &[Vec<char>]) -> Vec<Vec<GridCoord>> {
        let mut result: Vec<Vec<GridCoord>> = vec![];

        for (y, line) in template.iter().enumerate() {
            let mut current_word_coords: Vec<GridCoord> = vec![];

            for (x, &cell) in line.iter().enumerate() {
                if cell == '#' {
                    if current_word_coords.len() > 1 {
                        result.push(current_word_coords);
                    }
                    current_word_coords = vec![];
                } else {
                    current_word_coords.push((x, y));
                }
            }

            if current_word_coords.len() > 1 {
                result.push(current_word_coords);
            }
        }

        result
    }

    let template: Vec<Vec<char>> = template
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                None
            } else {
                Some(line.chars().collect())
            }
        })
        .collect();

    let mut slot_specs: Vec<SlotSpec> = vec![];

    for coords in build_words(&template) {
        slot_specs.push(SlotSpec {
            start_cell: coords[0],
            length: coords.len(),
            direction: Direction::Across,
        });
    }

    let transposed_template: Vec<Vec<char>> = (0..template[0].len())
        .map(|y| (0..template.len()).map(|x| template[x][y]).collect())
        .collect();

    for coords in build_words(&transposed_template) {
        let coords: Vec<GridCoord> = coords.iter().copied().map(|(y, x)| (x, y)).collect();
        slot_specs.push(SlotSpec {
            start_cell: coords[0],
            length: coords.len(),
            direction: Direction::Down,
        });
    }

    slot_specs
}

/// Generate an `OwnedGridConfig` from a template string with . representing empty cells, # representing
/// blocks, and letters representing themselves.
#[allow(dead_code)]
#[must_use]
pub fn generate_grid_config_from_template_string(
    word_list: WordList,
    template: &str,
    min_score: u16,
) -> OwnedGridConfig {
    let slot_specs = generate_slots_from_template_string(template);

    let fill: Vec<Vec<Option<String>>> = template
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                None
            } else {
                Some(
                    line.chars()
                        .map(|c| {
                            if c == '.' || c == '#' {
                                None
                            } else {
                                Some(c.to_lowercase().to_string())
                            }
                        })
                        .collect(),
                )
            }
        })
        .collect();

    let width = fill[0].len();
    let height = fill.len();

    generate_grid_config(
        word_list,
        &slot_specs,
        &fill.into_iter().flatten().collect::<Vec<_>>(),
        width,
        height,
        min_score,
    )
}

/// A struct recording a slot assignment made during a fill process.
#[derive(Debug, Clone)]
pub struct Choice {
    pub slot_id: SlotId,
    pub word_id: WordId,
}

/// Turn the given grid config and fill choices into a rendered string.
#[allow(dead_code)]
#[must_use]
pub fn render_grid(config: &GridConfig, choices: &[Choice]) -> String {
    let mut grid: Vec<Option<char>> = config
        .fill
        .iter()
        .map(|&cell| cell.map(|glyph_id| config.word_list.glyphs[glyph_id as usize]))
        .collect();

    for &Choice { slot_id, word_id } in choices {
        let slot_config = &config.slot_configs[slot_id];
        let word = &config.word_list.words[slot_config.length][word_id];

        for (cell_idx, &glyph) in word.glyphs.iter().enumerate() {
            let (x, y) = match slot_config.direction {
                Direction::Across => (
                    slot_config.start_cell.0 + cell_idx,
                    slot_config.start_cell.1,
                ),
                Direction::Down => (
                    slot_config.start_cell.0,
                    slot_config.start_cell.1 + cell_idx,
                ),
            };

            grid[y * config.width + x] = Some(config.word_list.glyphs[glyph]);
        }
    }

    grid.chunks(config.width)
        .map(|line| {
            line.iter()
                .map(|cell| cell.unwrap_or('.').to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(all(test, feature = "serde"))]
mod serde_tests {
    use crate::grid_config::{Direction, SlotSpec};

    #[test]
    fn test_slot_spec_serialization() {
        let slot_spec = SlotSpec {
            start_cell: (1, 2),
            direction: Direction::Across,
            length: 5,
        };

        let slot_key = serde_json::to_string(&slot_spec).unwrap();

        assert_eq!(slot_key, "\"1,2,across,5\"");
    }

    #[test]
    fn test_slot_spec_deserialization() {
        let slot_spec: SlotSpec = serde_json::from_str("\"3,4,down,12\"").unwrap();

        assert_eq!(
            slot_spec,
            SlotSpec {
                start_cell: (3, 4),
                direction: Direction::Down,
                length: 12,
            }
        );
    }
}

#[cfg(test)]
mod weight_tests {
    use crate::grid_config::quality_weight;

    #[test]
    fn test_quality_weight() {
        assert!((quality_weight(50, 3.0) - 1.0).abs() < 1e-6);
        assert!((quality_weight(40, 3.0) - (-3.0f32).exp()).abs() < 1e-6);
        assert!((quality_weight(60, 3.0) - 1.0).abs() < 1e-6);
        assert!((quality_weight(10, 0.0) - 1.0).abs() < 1e-6);
    }
}

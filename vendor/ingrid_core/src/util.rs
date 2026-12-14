use crate::types::WordId;
use crate::word_list::WordList;

/// Structure used to efficiently prune options based on their crossings. One of these reflects all
/// of the currently-available options for a single slot.
///
/// The outer `Vec` has an entry for each cell; each of these entries consists of a `SmallVec`
/// indexed by `GlyphId`, containing the number of times that glyph occurs in that position in
/// all of the available options.
///
pub type GlyphCountsByCell = Vec<Vec<u32>>;

/// puz: one thread only (`set_one_thread`): the config build and the word list's dupe index then
/// start no threads of their own.
static ONE_THREAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// puz: keep all of this crate's work on the calling thread (true), or let big builds use up to
/// 4 threads (false, the default).
pub fn set_one_thread(on: bool) {
    ONE_THREAD.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// puz: a start-up speed-up turned off for a timing test (`PUZ_STARTUP_OFF`, a comma list of
/// names such as `fast_dupes` or `par_build`). Off nothing by default.
#[must_use]
pub fn startup_off(name: &str) -> bool {
    static OFF: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    OFF.get_or_init(|| std::env::var("PUZ_STARTUP_OFF").unwrap_or_default().split(',').map(str::to_string).collect()).iter().any(|n| n == name)
}

/// puz: timing probe for start-up work: with `PUZ_PHASES` set, print `PHASE name ms` (time since
/// the first probe) to stderr. Off by default; one atomic load when off.
pub fn phase(name: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("PUZ_PHASES").is_some()) {
            return;
        }
        let t0 = *T0.get_or_init(std::time::Instant::now);
        eprintln!("PHASE {name} {:.1}", t0.elapsed().as_secs_f64() * 1000.0);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = name;
}

/// puz: how many threads a big build may use: 1 in one-thread mode, else up to 4 (as the
/// machine has).
#[must_use]
pub fn build_threads() -> usize {
    if ONE_THREAD.load(std::sync::atomic::Ordering::Relaxed) || startup_off("par_build") {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get).min(4)
}

/// Initialize the `glyph_counts_by_cell` structure for a slot.
#[must_use]
pub fn build_glyph_counts_by_cell(
    word_list: &WordList,
    slot_length: usize,
    options: &[WordId],
) -> GlyphCountsByCell {
    let mut result: GlyphCountsByCell = (0..slot_length)
        .map(|_| (0..word_list.glyphs.len()).map(|_| 0).collect())
        .collect();

    // puz: the packed table when there is one (fewer cache misses).
    if let Some(table) = word_list.packed_glyphs(slot_length) {
        for &word_id in options {
            let g = &table[word_id * slot_length..(word_id + 1) * slot_length];
            for (cell_idx, &glyph) in g.iter().enumerate() {
                result[cell_idx][glyph as usize] += 1;
            }
        }
        return result;
    }
    for &word_id in options {
        let word = &word_list.words[slot_length][word_id];
        for (cell_idx, &glyph) in word.glyphs.iter().enumerate() {
            result[cell_idx][glyph] += 1;
        }
    }

    result
}

//! Thin layer over ingrid_core: word lists, grid checks, fill, and hotspot reports.

use crate::puzzle::{Dir, Puzzle};
use anyhow::{bail, Result};
use ingrid_core::arc_consistency::{establish_arc_consistency_for_static_grid, ArcConsistencyFailure, EliminationSet};
use ingrid_core::backtracking_search::{find_fill_variant_with_budget, FillDiagnostics, FillFailure};
use ingrid_core::grid_config::{generate_grid_config_shared, generate_grid_config_sorted, prepare_shared_word_list, render_grid, Choice, Direction, GridConfig, OwnedGridConfig, SlotSpec};
use ingrid_core::word_list::{WordList, WordListSourceConfig, WordListSourceConfigProvider};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The default word list (Spread the Wordlist), built in only with the `bundled-wordlist` feature:
/// the build names the file in `PUZ_FILL_WORDLIST`. Otherwise the host loads it at run time with
/// `set_default_wordlist` (`puz` reads its downloaded copy; a browser downloads it from the source).
#[cfg(feature = "bundled-wordlist")]
const STWL: Option<&str> = Some(include_str!(env!("PUZ_FILL_WORDLIST")));
#[cfg(not(feature = "bundled-wordlist"))]
const STWL: Option<&str> = None;
static LOADED: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// The default word list's text: the merged view when the host set one (`set_wordlist`), else the
/// built-in or loaded list; None before a load.
fn stwl() -> Option<ListText> {
    if let Some(c) = custom() {
        return Some(ListText::Custom(c));
    }
    builtin_wordlist().map(ListText::Static)
}

/// A word list the host set in place of the default one, with its line starts (`line_starts`).
pub struct Custom {
    text: String,
    lines: Option<Vec<u32>>,
}
impl AsRef<str> for Custom {
    fn as_ref(&self) -> &str {
        &self.text
    }
}
/// The list `set_wordlist` set. Each parse or fill that uses it holds a clone of the `Arc`, so an
/// old list drops once the last one ends.
static CUSTOM: std::sync::RwLock<Option<Arc<Custom>>> = std::sync::RwLock::new(None);
/// Counts each `set_wordlist`, so pooled lists for an older list are not reused.
static LIST_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn custom() -> Option<Arc<Custom>> {
    CUSTOM.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The default word list's text (`wordlist_text`). It keeps a list that `set_wordlist` set in
/// memory while it lives.
#[derive(Clone)]
pub enum ListText {
    Static(&'static str),
    Custom(Arc<Custom>),
}

impl std::ops::Deref for ListText {
    type Target = str;
    fn deref(&self) -> &str {
        match self {
            ListText::Static(s) => s,
            ListText::Custom(c) => &c.text,
        }
    }
}

impl ListText {
    /// The text for an Ingrid word-list source; it shares the text, with no copy.
    fn source(&self) -> ingrid_core::word_list::SourceText {
        match self {
            ListText::Static(s) => ingrid_core::word_list::SourceText::Static(s),
            ListText::Custom(c) => ingrid_core::word_list::SourceText::Shared(c.clone()),
        }
    }
}

/// Use `text` ("word;score" per line: the merged view of several lists, `lists::merge`) in place
/// of the default word list, or go back to the default with None. Searches already running keep
/// the list they have; the next ones load the new one. The old list drops when the last search
/// that holds it ends.
pub fn set_wordlist(text: Option<String>) {
    let c = text.map(|text| {
        let lines = line_starts(&text);
        Arc::new(Custom { text, lines })
    });
    *CUSTOM.write().unwrap_or_else(|e| e.into_inner()) = c;
    LIST_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    POOL.lock().unwrap().clear();
}

/// The word list's generation: it changes with each `set_wordlist`, so a cached result can tell
/// it was made from an older list.
pub fn list_gen() -> u64 {
    LIST_GEN.load(std::sync::atomic::Ordering::Relaxed)
}

/// The default word list's text ("word;score" per line): the merged view when the host set one
/// (`set_wordlist`), else the built-in or loaded list; None before a load.
pub fn wordlist_text() -> Option<ListText> {
    stwl()
}

/// The built-in or loaded default list (Spread the Wordlist), even when `set_wordlist` replaced it.
pub fn builtin_wordlist() -> Option<&'static str> {
    STWL.or_else(|| LOADED.get().copied())
}

/// Whether `set_wordlist` replaced the default list.
pub fn custom_wordlist() -> bool {
    custom().is_some()
}

/// Load the default word list ("word;score" per line) when it isn't built in. Only the first load counts.
pub fn set_default_wordlist(text: String) {
    if STWL.is_none() {
        let _ = LOADED.set(Box::leak(text.into_boxed_str()));
    }
}

/// Tests: load the list named by `PUZ_FILL_WORDLIST` at run time, when it isn't built in. Returns
/// whether a list is there. Tests that need one skip without it (`need_list!`).
#[cfg(test)]
pub(crate) fn test_list() -> bool {
    if let Some(text) = std::env::var_os("PUZ_FILL_WORDLIST").and_then(|f| std::fs::read_to_string(f).ok()) {
        set_default_wordlist(text);
    }
    has_default_wordlist()
}

/// Whether the default word list is available (built in or loaded).
pub fn has_default_wordlist() -> bool {
    stwl().is_some()
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub min_score: u16,
    pub max_shared_substring: Option<usize>,
    /// Extra word lists (`word;score` per line). Loaded after Spread the Wordlist.
    pub wordlists: Vec<PathBuf>,
    pub no_default_list: bool,
    /// New fill uses only words of at least this quality (`words::judge`), and tries better words
    /// first. None: only `min_score` counts.
    pub quality_floor: Option<i32>,
    /// Answers (slot keys) that may use words under `quality_floor`, down to `min_score`.
    pub relaxed: Option<Arc<HashSet<String>>>,
    /// Words (letters, upper case) to leave out of new fill, on top of the user's banned words.
    pub avoid: Option<Arc<HashSet<String>>>,
    /// Which words and letters the searches try first. On by default.
    pub value_order: ValueOrder,
}

/// How the searches order the values they try. Each search counts the words a choice leaves in
/// the crossing answers and tries the choice with the most first. With `beta` > 0 the counts are
/// quality-weighted (`ingrid_core::grid_config::quality_weight`): a good word (word-list score 50
/// or more) counts 1, a weak one e^(beta x (score - 50) / 10), so a word 10 points under 50 counts
/// as e^-beta of a good word. So the first fill has fewer weak words, at about
/// the same speed (a research search: about half the weak words at beta 3, with no loss of fills).
/// Ingrid's search uses it in its word order (`sort_slot_options_weighted`), the letter search in
/// its letter order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueOrder {
    /// 0 turns the weighting off: plain counts, as before. Default 3.
    pub beta: f32,
    /// Letter search only: branch on the square whose best letter is the most likely (the
    /// quality-weighted share of its across x down fills), not on the square with the fewest
    /// fills. Off by default: it costs more per step; meant for tight grids.
    pub certain: bool,
    /// Letter search only: branch on the most certain square of the whole grid by first-moment
    /// marginals. A letter's marginal at a square is (across words with it) x (down words with
    /// it) over the square's sum of those products, from the domains after the crossing check;
    /// the square with the highest best marginal goes first, its letters in marginal order. Every
    /// open square is compared (not only those of the tightest answers), so a step costs about 10x
    /// more. Off by default: meant for tight grids (autofill uses it there, `autofill::MARGINAL_ARM`).
    pub marginal: bool,
    /// Marginal search only: which variant (`letters::Flavor::of`). 0 is the one-thread search on
    /// an open grid; autofill gives its other searches there 2 and 3, so they try different trees;
    /// 4 (`Flavor::TIGHT`) is the search for other tight grids.
    pub mix: u8,
}

impl Default for ValueOrder {
    fn default() -> Self {
        ValueOrder { beta: 3.0, certain: false, marginal: false, mix: 0 }
    }
}

impl ValueOrder {
    /// Plain counts, as before this option.
    pub const OFF: ValueOrder = ValueOrder { beta: 0.0, certain: false, marginal: false, mix: 0 };
}

/// Which word list a pooled `WordList` was built for.
#[derive(Clone, PartialEq)]
struct PoolKey {
    no_default_list: bool,
    wordlists: Vec<PathBuf>,
    max_shared_substring: Option<usize>,
    max_side: usize,
    /// The user's liked words, which the list includes.
    liked: Vec<String>,
    /// Only these word lengths (bit n = length n; 0 = every length): `set_exact_lengths`.
    lengths: u64,
    /// `LIST_GEN` when it was built.
    list_gen: u64,
}

/// Loaded word lists, kept so the next check doesn't parse the lists again (about 1s each time).
/// Each one is ~100MB, so keep only a few. Two layouts (`SHARED_LIST`):
/// - shared (default): one read-only list per setting, used by every search at once (`Arc`). A
///   grid that needs a word or letter the list lacks adds it to the pooled list first
///   (`prepare_shared_word_list`; a copy only while other searches hold the old one).
/// - copies (the old way): one list per engine thread, since a search changed its list.
static POOL: Mutex<Vec<(PoolKey, Arc<WordList>)>> = Mutex::new(Vec::new());
const POOL_MAX: usize = if cfg!(target_arch = "wasm32") { 2 } else { crate::par::MAX_THREADS };
/// One shared word list for every search (see `POOL`). False: one copy per search, as before.
pub const SHARED_LIST: bool = true;

/// `SHARED_LIST`, unless a timing test turns it off (`ingrid_core::util::startup_off`).
fn shared_list_on() -> bool {
    SHARED_LIST && !ingrid_core::util::startup_off("shared_list")
}
/// Word lists parsed since the program started. Tests use it to check that lists are reused.
static LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Word lists in use right now (checked out of the pool or newly built).
static IN_USE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A grid config whose word list goes back to the pool when it is dropped.
pub struct Cfg {
    inner: Option<OwnedGridConfig>,
    key: PoolKey,
}

impl std::ops::Deref for Cfg {
    type Target = OwnedGridConfig;
    fn deref(&self) -> &OwnedGridConfig {
        self.inner.as_ref().expect("config taken")
    }
}
impl std::ops::DerefMut for Cfg {
    fn deref_mut(&mut self) -> &mut OwnedGridConfig {
        self.inner.as_mut().expect("config taken")
    }
}
impl Drop for Cfg {
    fn drop(&mut self) {
        if let Some(c) = self.inner.take() {
            IN_USE.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            if shared_list_on() {
                // The pool keeps its own reference; a private copy goes back only when the pool
                // has none for this key.
                let mut pool = POOL.lock().unwrap();
                if !pool.iter().any(|(k, _)| *k == self.key) {
                    if pool.len() >= POOL_MAX {
                        pool.remove(0);
                    }
                    pool.push((self.key.clone(), c.word_list));
                }
                return;
            }
            let mut pool = POOL.lock().unwrap();
            // Drop the oldest list first, so a list for old settings (e.g. before a liked word
            // was added) doesn't hold a place forever.
            if pool.len() >= POOL_MAX {
                pool.remove(0);
            }
            pool.push((self.key.clone(), c.word_list));
        }
    }
}

/// The default word list's text ("word;score" per line); empty before it is loaded. Prefer
/// `wordlist_text`: for a list that `set_wordlist` set, this keeps one copy in memory for the rest
/// of the run (one per list, and only when it is called).
pub fn default_wordlist() -> &'static str {
    match stwl() {
        None => "",
        Some(ListText::Static(s)) => s,
        Some(ListText::Custom(c)) => {
            static KEPT: Mutex<Option<(Arc<Custom>, &'static str)>> = Mutex::new(None);
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            match &*kept {
                Some((k, s)) if Arc::ptr_eq(k, &c) => s,
                _ => {
                    let s: &'static str = Box::leak(c.text.clone().into_boxed_str());
                    *kept = Some((c, s));
                    s
                }
            }
        }
    }
}

/// A word's score in the bundled word list (letters only, any case), or None when it isn't listed.
/// Builds a lookup table on first use.
pub fn list_score(word: &str) -> Option<u32> {
    let list = stwl()?;
    if let ListText::Custom(c) = &list {
        if let Some(lines) = &c.lines {
            return sorted_score(&c.text, lines, word);
        }
    } else if !ingrid_core::util::startup_off("score_lookup")
        && let Some(lines) = static_sorted_lines(&list)
    {
        return sorted_score(&list, lines, word);
    }
    static SCORES: std::sync::OnceLock<HashMap<String, u32>> = std::sync::OnceLock::new();
    let scores = SCORES.get_or_init(|| {
        crate::par::phase("list_score_build");
        list.lines()
            .filter_map(|l| {
                let (w, s) = l.split_once(';')?;
                Some((crate::words::normalize_answer(w), s.trim().parse().ok()?))
            })
            .collect()
    });
    scores.get(&crate::words::normalize_answer(word)).copied()
}

/// Whether the default list is plain and sorted (`sorted_lines`), as the bundled list is.
pub fn plain_list() -> bool {
    match stwl() {
        None => false,
        Some(ListText::Custom(c)) => c.lines.is_some(),
        Some(ListText::Static(s)) => static_sorted_lines(s).is_some(),
    }
}

/// For `list_score`: the start of every line when the list is plain and sorted (every line is
/// `word;score` with a lower-case `word` of letters a-z, a score of at most 9 digits, words in
/// strictly rising byte order, as the bundled list is). Then a lookup is a binary search, with no
/// table of 300k strings to build (60 ms in one-thread mode). None for any other list. This is
/// for the built-in or loaded list; a list `set_wordlist` set keeps its own (`Custom.lines`).
fn static_sorted_lines(list: &str) -> Option<&'static [u32]> {
    static LINES: std::sync::OnceLock<Option<Vec<u32>>> = std::sync::OnceLock::new();
    LINES.get_or_init(|| line_starts(list)).as_deref()
}

/// The start of every line of a plain sorted list (`sorted_lines`), or None.
fn line_starts(list: &str) -> Option<Vec<u32>> {
    let b = list.as_bytes();
    if b.len() >= u32::MAX as usize {
        return None;
    }
    let mut starts = Vec::with_capacity(b.len() / 10);
    let mut prev: &[u8] = &[];
    let mut i = 0;
    while i < b.len() {
        let start = i;
        while i < b.len() && b[i].is_ascii_lowercase() {
            i += 1;
        }
        let word = &b[start..i];
        if word.is_empty() || i >= b.len() || b[i] != b';' || word <= prev {
            return None;
        }
        i += 1;
        let d = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == d || i - d > 9 || (i < b.len() && b[i] != b'\n') {
            return None;
        }
        i += 1;
        starts.push(start as u32);
        prev = word;
    }
    Some(starts)
}

/// `list_score` by binary search over a plain sorted list (`sorted_lines`).
fn sorted_score(list: &str, lines: &[u32], word: &str) -> Option<u32> {
    let key: Vec<u8> = word.bytes().filter(u8::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
    let b = list.as_bytes();
    let entry = |start: u32| {
        let rest = &b[start as usize..];
        let semi = rest.iter().position(|&c| c == b';').unwrap_or(rest.len());
        (&rest[..semi], &rest[(semi + 1).min(rest.len())..])
    };
    let i = lines.binary_search_by(|&s| entry(s).0.cmp(&key[..])).ok()?;
    let digits = entry(lines[i]).1;
    let end = digits.iter().position(|&c| c == b'\n').unwrap_or(digits.len());
    std::str::from_utf8(&digits[..end]).ok()?.parse().ok()
}

fn load_word_list(o: &Options, max_side: usize, liked: &[String], lengths: u64) -> Result<WordList> {
    LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut sources = vec![];
    if !liked.is_empty() {
        sources.push(WordListSourceConfig {
            id: "liked".into(),
            enabled: true,
            provider: WordListSourceConfigProvider::Memory { words: liked.iter().map(|w| (w.to_lowercase(), crate::words::LIKED_SCORE)).collect() },
            normalization: None,
        });
    }
    if !o.no_default_list {
        let Some(contents) = stwl() else { bail!("The word list is not loaded yet.") };
        sources.push(WordListSourceConfig {
            id: "stwl".into(),
            enabled: true,
            provider: WordListSourceConfigProvider::FileContents { contents: contents.source() },
            normalization: None,
        });
    }
    for (i, path) in o.wordlists.iter().enumerate() {
        sources.push(WordListSourceConfig {
            id: format!("extra{i}"),
            enabled: true,
            provider: WordListSourceConfigProvider::File { path: path.clone().into() },
            normalization: None,
        });
    }
    if sources.is_empty() {
        bail!("no word lists enabled");
    }
    let wl = WordList::new_for_lengths(sources, None, Some(max_side), o.max_shared_substring, lengths);
    for (id, errs) in wl.get_source_errors() {
        if let Some(e) = errs.first() {
            bail!("word list {id}: {e}");
        }
    }
    Ok(wl)
}

/// `load_word_list`, with word quality (the puzzle history, when there is one) loading on another
/// thread meanwhile, so neither waits for the other.
fn load_with_quality(o: &Options, max_side: usize, liked: &[String], lengths: u64) -> Result<WordList> {
    if !quality_warmup() {
        return load_word_list(o, max_side, liked, lengths);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if crate::par::one_thread() || ingrid_core::util::startup_off("par_history") {
        crate::par::phase("history_start");
        crate::words::judge("ERA", Some(50));
        crate::par::phase("history_done");
        let r = load_word_list(o, max_side, liked, lengths);
        crate::par::phase("list_done");
        return r;
    }
    #[cfg(not(target_arch = "wasm32"))]
    return std::thread::scope(|sc| {
        sc.spawn(|| crate::words::judge("ERA", Some(50)));
        load_word_list(o, max_side, liked, lengths)
    });
    #[cfg(target_arch = "wasm32")]
    load_word_list(o, max_side, liked, lengths)
}

/// Load the default word list now, so the first check in the UI is fast.
pub fn warm_up(o: &Options, max_side: usize) {
    warm_up_key(o, pool_key(o, max_side), max_side);
}

/// `warm_up` for one grid: with `set_exact_lengths`, the list has only its answer lengths.
pub fn warm_up_for(o: &Options, p: &Puzzle) {
    let side = p.width().max(p.height());
    warm_up_key(o, pool_key(o, side).for_puzzle(p), side);
}

/// The list is loaded up to `max_side` letters (the grid's size, as before), though its key says
/// at least 15.
fn warm_up_key(o: &Options, key: PoolKey, max_side: usize) {
    if let Ok(wl) = load_with_quality(o, max_side, &key.liked, key.lengths) {
        let mut pool = POOL.lock().unwrap();
        if pool.len() < POOL_MAX {
            pool.push((key, Arc::new(wl)));
        }
    }
}

/// The time the last search took to set up (build its config, maybe parse a word list), in
/// microseconds. A busy machine makes it long; autofill starts no search it can't set up in time.
static LAST_SETUP_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Record how long a search took to set up.
pub(crate) fn note_setup(d: Duration) {
    LAST_SETUP_US.store(d.as_micros().min(u64::MAX as u128) as u64, std::sync::atomic::Ordering::Relaxed);
}

/// How long the last search took to set up.
pub fn last_setup() -> Duration {
    Duration::from_micros(LAST_SETUP_US.load(std::sync::atomic::Ordering::Relaxed))
}

/// How many word lists this program has parsed so far.
pub fn word_list_loads() -> usize {
    LOADS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Make sure the pool holds `n` word lists for `p` and `o` (at most one per engine thread). The
/// missing ones are copies of a list already in the pool (far faster than parsing, which takes
/// seconds on a busy machine); with none there, one is parsed first. Call it before a round of
/// `n` searches at once: then no search waits for a list or parses its own.
pub fn reserve(p: &Puzzle, o: &Options, n: usize) {
    if shared_list_on() {
        // One list serves every search: load it if it is not there.
        let key = pool_key(o, p.width().max(p.height())).for_puzzle(p);
        if POOL.lock().unwrap().iter().any(|(k, _)| *k == key) {
            return;
        }
        if let Ok(wl) = load_with_quality(o, key.max_side, &key.liked, key.lengths) {
            pool_put(&key, Arc::new(wl));
        }
        return;
    }
    let Some((key, source, copies)) = to_copy(p, o, n) else { return };
    let mut lists = vec![];
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::scope(|sc| {
        let src = &source;
        let handles: Vec<_> = (0..copies).map(|_| sc.spawn(move || Arc::new(src.clone_list()))).collect();
        lists = handles.into_iter().filter_map(|h| h.join().ok()).collect();
    });
    #[cfg(target_arch = "wasm32")]
    {
        lists = (0..copies).map(|_| Arc::new(source.clone_list())).collect();
    }
    lists.push(source);
    for wl in lists {
        pool_put(&key, wl);
    }
}

/// For `reserve`: the pool key, a list to copy (borrowed from the pool, or parsed), and how many
/// copies make `n` lists. None when the pool already has `n`.
fn to_copy(p: &Puzzle, o: &Options, n: usize) -> Option<(PoolKey, Arc<WordList>, usize)> {
    let key = pool_key(o, p.width().max(p.height())).for_puzzle(p);
    let n = n.min(POOL_MAX);
    let (have, source) = {
        let mut pool = POOL.lock().unwrap();
        let have = pool.iter().filter(|(k, _)| *k == key).count();
        if have >= n {
            return None;
        }
        // Borrow one list to copy; it goes back with the copies.
        let source = pool.iter().position(|(k, _)| *k == key).map(|i| pool.swap_remove(i).1);
        (have, source)
    };
    let source = match source {
        Some(wl) => wl,
        None => Arc::new(load_word_list(o, key.max_side, &key.liked, key.lengths).ok()?),
    };
    // `have` counted the borrowed list; a new parse adds one more.
    Some((key, source, n - have.max(1)))
}

/// Put a list in the pool. When the pool is full, drop a list for other settings first, the
/// oldest first; with none, drop this one.
fn pool_put(key: &PoolKey, wl: Arc<WordList>) {
    let mut pool = POOL.lock().unwrap();
    if pool.len() >= POOL_MAX {
        match pool.iter().position(|(k, _)| k != key) {
            Some(i) => {
                pool.remove(i);
            }
            None => return,
        }
    }
    pool.push((key.clone(), wl));
}

fn pool_key(o: &Options, max_side: usize) -> PoolKey {
    PoolKey {
        no_default_list: o.no_default_list,
        wordlists: o.wordlists.clone(),
        max_shared_substring: o.max_shared_substring,
        // Bucket sizes so a 15x15 and a 13x13 share one list.
        max_side: max_side.max(15),
        liked: crate::words::choices().liked.clone(),
        lengths: 0,
        list_gen: LIST_GEN.load(std::sync::atomic::Ordering::Relaxed),
    }
}

/// Off: loading a list does not read the word quality (the puzzle history) too (`set_quality_warmup`).
static NO_QUALITY_WARMUP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether loading a word list also reads the word quality (the puzzle history) meanwhile: true
/// (the default). A program that only wants a first fill with no quality floor (a `-first` bench
/// worker) turns it off: the letter search never reads the quality, so the history would load for
/// nothing. Anything that judges a word later still loads it then.
pub fn set_quality_warmup(on: bool) {
    NO_QUALITY_WARMUP.store(!on, std::sync::atomic::Ordering::Relaxed);
}

fn quality_warmup() -> bool {
    !NO_QUALITY_WARMUP.load(std::sync::atomic::Ordering::Relaxed)
}

/// Lists for one grid's answer lengths only (`set_exact_lengths`).
static EXACT_LENGTHS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Load each word list with only the word lengths of the grid it is for (true), not every length
/// up to the grid's size (false, the default). For a program that fills one grid and exits: the
/// list loads in a fraction of the time (a 7x7 open grid needs 2 of 15 lengths). A program that
/// checks many layouts (the web UI) should leave it off: each new set of lengths loads a new
/// list. Glyph and word ids, and so every search, stay the same. Switch:
/// `PUZ_STARTUP_OFF=exact_lengths`.
pub fn set_exact_lengths(on: bool) {
    EXACT_LENGTHS.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn exact_lengths() -> bool {
    EXACT_LENGTHS.load(std::sync::atomic::Ordering::Relaxed) && !ingrid_core::util::startup_off("exact_lengths")
}

impl PoolKey {
    /// This key for `p`'s answer lengths, when lists are for exact lengths.
    fn for_puzzle(mut self, p: &Puzzle) -> PoolKey {
        if exact_lengths() {
            let mask = p.slots().iter().fold(0u64, |m, s| m | if s.len < 64 { 1 << s.len } else { 0 });
            // A grid with an answer of 64+ letters (none in practice) keeps every length.
            self.lengths = if p.slots().iter().any(|s| s.len >= 64) { 0 } else { mask };
        }
        self
    }
}

pub fn build_config(p: &Puzzle, o: &Options) -> Result<Cfg> {
    build_config_sorted(p, o, Some(o.value_order.beta))
}

/// The config for the letter search (`letters::fill`): with no quality weight (`beta` 0) the
/// options stay in word-list order, since the letter search branches on letter counts, not on
/// Ingrid's word order, and sorting a big grid's million options is a large part of its setup.
/// With a quality weight the letter search sorts each slot by score itself. Returns the config
/// and whether it is in word-list order. Switch: `PUZ_STARTUP_OFF=letters_unsorted`.
pub fn build_config_for_letters(p: &Puzzle, o: &Options) -> Result<(Cfg, bool)> {
    if o.value_order.beta == 0.0 && !ingrid_core::util::startup_off("letters_unsorted") {
        return Ok((build_config_unsorted(p, o)?, true));
    }
    Ok((build_config(p, o)?, false))
}

/// `build_config` with the options in word-list order (not sorted for the search): for work that
/// does not depend on the order, such as `flexibility`.
fn build_config_unsorted(p: &Puzzle, o: &Options) -> Result<Cfg> {
    build_config_sorted(p, o, None)
}

fn build_config_sorted(p: &Puzzle, o: &Options, beta: Option<f32>) -> Result<Cfg> {
    let key = pool_key(o, p.width().max(p.height())).for_puzzle(p);
    let (specs, fill) = engine_grid(p);
    if shared_list_on() {
        let wl = shared_list(&key, o, &specs, &fill, p.width())?;
        IN_USE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut inner = shared_config(wl, &specs, &fill, p.width(), p.height(), o.min_score, beta);
        apply_choices(p, o, &mut inner);
        return Ok(Cfg { inner: Some(inner), key });
    }
    let take = || {
        let mut pool = POOL.lock().unwrap();
        pool.iter().position(|(k, _)| *k == key).map(|i| pool.swap_remove(i).1)
    };
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut pooled = take();
    // A stopped job may be about to hand its list back; waiting a moment beats loading a new one (~1s).
    // WebAssembly has one thread and can't sleep, so nothing else can hand a list back there.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let deadline = std::time::Instant::now() + Duration::from_millis(600);
        while pooled.is_none() && IN_USE.load(std::sync::atomic::Ordering::Relaxed) > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            pooled = take();
        }
    }
    let wl = match pooled {
        Some(wl) => wl,
        None => Arc::new(load_word_list(o, key.max_side, &key.liked, key.lengths)?),
    };
    IN_USE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut inner = generate_grid_config_shared(wl, &specs, &fill, p.width(), p.height(), o.min_score, o.value_order.beta);
    apply_choices(p, o, &mut inner);
    Ok(Cfg { inner: Some(inner), key })
}

/// Which grid config a cached one is (`CONFIGS`): the list (its address), the grid, the score
/// cutoff and the sort (`beta`'s bits; None: not sorted).
#[derive(PartialEq)]
struct ConfigKey {
    list: usize,
    specs: Vec<SlotSpec>,
    fill: Vec<Option<String>>,
    width: usize,
    height: usize,
    min_score: u16,
    beta: Option<u32>,
}

/// A built grid config without its word list.
struct BuiltConfig {
    fill: Vec<Option<ingrid_core::types::GlyphId>>,
    slot_configs: Vec<ingrid_core::grid_config::SlotConfig>,
    slot_options: Vec<Vec<ingrid_core::types::WordId>>,
    crossing_count: usize,
}

/// One cached config: its key, a weak handle on its list (so the list's address is not reused for
/// another list while the entry exists), and the config, built once.
type ConfigEntry = (ConfigKey, std::sync::Weak<WordList>, Arc<std::sync::OnceLock<BuiltConfig>>);

/// Grid configs built lately, before the search's own changes (`apply_choices`). Searches on the
/// same grid at once (autofill's first-fill goals, the four refills of a repair step) need the
/// same one: it is built once (the others wait for it) and each gets a copy. Building a big grid's
/// config sorts millions of options; a copy is a few milliseconds.
static CONFIGS: Mutex<Vec<ConfigEntry>> = Mutex::new(Vec::new());
/// At most this many: a first fill uses three at once (Ingrid order, quality order, and the
/// unsorted one for the flexibility estimate); a big grid's is about 20 MB.
const CONFIGS_MAX: usize = 4;

/// The grid config for this list, grid, cutoff and sort: from `CONFIGS`, or built now. The same
/// as `generate_grid_config_sorted` (the list must already have the grid's letters and words:
/// `shared_list`).
fn shared_config(wl: Arc<WordList>, specs: &[SlotSpec], fill: &[Option<String>], width: usize, height: usize, min_score: u16, beta: Option<f32>) -> OwnedGridConfig {
    let key = ConfigKey { list: Arc::as_ptr(&wl) as usize, specs: specs.to_vec(), fill: fill.to_vec(), width, height, min_score, beta: beta.map(f32::to_bits) };
    if ingrid_core::util::startup_off("config_cache") {
        let c = generate_grid_config_sorted(wl.clone(), specs, fill, width, height, min_score, beta);
        return OwnedGridConfig { word_list: wl, fill: c.fill, slot_configs: c.slot_configs, slot_options: c.slot_options, width, height, crossing_count: c.crossing_count, abort: None };
    }
    let cell = {
        let mut cache = CONFIGS.lock().unwrap();
        // A list that is gone (or was moved by a change) has no use for its configs.
        cache.retain(|(_, list, _)| list.strong_count() > 0);
        match cache.iter().find(|(k, _, _)| *k == key) {
            Some((_, _, c)) => c.clone(),
            None => {
                if cache.len() >= CONFIGS_MAX {
                    cache.remove(0);
                }
                let c = Arc::new(std::sync::OnceLock::new());
                cache.push((key, Arc::downgrade(&wl), c.clone()));
                c
            }
        }
    };
    let built = cell.get_or_init(|| {
        let c = generate_grid_config_sorted(wl.clone(), specs, fill, width, height, min_score, beta);
        BuiltConfig { fill: c.fill, slot_configs: c.slot_configs, slot_options: c.slot_options, crossing_count: c.crossing_count }
    });
    OwnedGridConfig {
        word_list: wl,
        fill: built.fill.clone(),
        slot_configs: built.slot_configs.clone(),
        slot_options: built.slot_options.clone(),
        width,
        height,
        crossing_count: built.crossing_count,
        abort: None,
    }
}

/// The shared list for `key`, with every letter and word this grid's given entries need (added to
/// the pooled list, so later searches on the grid need no copy). Parses the list when the pool
/// has none; a search that comes while another parses waits for it.
fn shared_list(key: &PoolKey, o: &Options, specs: &[SlotSpec], fill: &[Option<String>], width: usize) -> Result<Arc<WordList>> {
    // One parse at a time, so searches that start together share one parse.
    static PARSING: Mutex<()> = Mutex::new(());
    let find = |pool: &mut Vec<(PoolKey, Arc<WordList>)>| -> Option<Arc<WordList>> {
        let i = pool.iter().position(|(k, _)| k == key)?;
        prepare_shared_word_list(&mut pool[i].1, specs, fill, width);
        Some(pool[i].1.clone())
    };
    if let Some(wl) = find(&mut POOL.lock().unwrap()) {
        return Ok(wl);
    }
    let _parsing = PARSING.lock().unwrap();
    if let Some(wl) = find(&mut POOL.lock().unwrap()) {
        return Ok(wl);
    }
    let wl = Arc::new(load_word_list(o, key.max_side, &key.liked, key.lengths)?);
    pool_put(key, wl);
    Ok(find(&mut POOL.lock().unwrap()).expect("list just pooled"))
}

/// Each word's quality (`Judge::score`) by length and word id, judged one length at a time when
/// first needed: for one word list, choices and history (`QUALITIES`).
type Qualities = Arc<Vec<std::sync::OnceLock<Vec<i32>>>>;

/// The qualities of the last word list and choices used. Every search with a quality floor needs
/// them (the first fill's quality goals, every repair refill); judging a big grid's words takes a
/// few hundred milliseconds. Weak handles keep the list's and the choices' addresses from being
/// reused by others while the entry exists.
#[allow(clippy::type_complexity)]
static QUALITIES: Mutex<Option<(usize, std::sync::Weak<WordList>, usize, std::sync::Weak<crate::words::Choices>, bool, Qualities)>> = Mutex::new(None);

fn word_qualities(wl: &Arc<WordList>, judge: &crate::words::Judge) -> Qualities {
    let (choices, hist) = judge.basis();
    // No bans and no liked words: the qualities depend only on the list and the history. Such
    // choices often come as a new empty `Arc` on every call (a host with no choices file), so
    // their address would never match and every repair refill judged every word again (a third
    // of a one-thread repair's time). They share key 0.
    let empty = choices.banned.is_empty() && choices.liked.is_empty() && !ingrid_core::util::startup_off("empty_choices_key");
    let (list, ch) = (Arc::as_ptr(wl) as usize, if empty { 0 } else { Arc::as_ptr(choices) as usize });
    if ingrid_core::util::startup_off("quality_cache") {
        return Arc::new((0..wl.words.len()).map(|_| std::sync::OnceLock::new()).collect());
    }
    let mut cache = QUALITIES.lock().unwrap();
    if let Some((l, lw, c, cw, h, q)) = cache.as_ref()
        && *l == list
        && *c == ch
        && *h == hist
        && lw.strong_count() > 0
        && (*c == 0 || cw.strong_count() > 0)
    {
        return q.clone();
    }
    let q: Qualities = Arc::new((0..wl.words.len()).map(|_| std::sync::OnceLock::new()).collect());
    *cache = Some((list, Arc::downgrade(wl), ch, Arc::downgrade(choices), hist, q.clone()));
    q
}

/// Take banned and avoided words out of the answers new fill writes. With a quality floor, also
/// drop weak words (except in relaxed answers) and put better words first. Answers that already
/// have every letter keep their word.
fn apply_choices(p: &Puzzle, o: &Options, cfg: &mut OwnedGridConfig) {
    let has_bans = !crate::words::choices().banned.is_empty() || o.avoid.as_ref().is_some_and(|a| !a.is_empty());
    if !has_bans && o.quality_floor.is_none() {
        return;
    }
    // After the early return: a search with no bans and no floor never reads the history.
    let judge = crate::words::Judge::new();
    let open: HashSet<String> = p.slots().into_iter().filter(|s| s.pattern.contains('.')).map(|s| s.key).collect();
    let memo = word_qualities(&cfg.word_list, &judge);
    for i in 0..cfg.slot_configs.len() {
        let key = slot_key(cfg, i);
        if !open.contains(&key) {
            continue;
        }
        let len = cfg.slot_configs[i].length;
        let floor = match o.quality_floor {
            Some(f) if !o.relaxed.as_ref().is_some_and(|r| r.contains(&key)) => Some(f),
            _ => None,
        };
        let words = &cfg.word_list.words[len];
        let known: &[i32] = if o.quality_floor.is_some() { memo.get(len).map_or(&[], |m| m.get_or_init(|| words.iter().map(|w| judge.score(&w.normalized_string, w.score)).collect())) } else { &[] };
        // A word added to the list after its qualities were cached is judged here.
        let quality = |w: usize| known.get(w).copied().unwrap_or_else(|| judge.score(&words[w].normalized_string, words[w].score));
        let mut opts = std::mem::take(&mut cfg.slot_options[i]);
        opts.retain(|&w| {
            let word = &words[w];
            if judge.banned(&word.normalized_string) {
                return false;
            }
            // A few avoided words (repair avoids the one it replaces): compare in place, with no
            // upper-case copy and hash per word.
            if o.avoid.as_ref().is_some_and(|a| if a.len() <= 8 { a.iter().any(|x| x.len() == word.normalized_string.len() && x.eq_ignore_ascii_case(&word.normalized_string)) } else { a.contains(&word.normalized_string.to_ascii_uppercase()) }) {
                return false;
            }
            match floor {
                Some(f) => quality(w) >= f,
                None => true,
            }
        });
        if let Some(f) = o.quality_floor {
            // Better words first; the engine's own order (easiest to fill around) within a tier.
            opts.sort_by_cached_key(|&w| {
                let q = quality(w);
                if q >= f + 5 { 0 } else if q >= f { 1 } else { 2 }
            });
        }
        cfg.slot_options[i] = opts;
    }
}

/// The answers and letters the engine works on. The answers come from `Puzzle::slots()`, so walls
/// split them the same way everywhere. Answers through a rebus square are left out: the engine has
/// one letter per square, so it can't fill or check them. Their other letters still sit in the grid,
/// so they still limit the answers that cross them.
fn engine_grid(p: &Puzzle) -> (Vec<SlotSpec>, Vec<Option<String>>) {
    let specs = p
        .slots()
        .into_iter()
        .filter(|s| !s.rebus)
        .map(|s| SlotSpec { start_cell: (s.x, s.y), direction: if s.dir == Dir::Across { Direction::Across } else { Direction::Down }, length: s.len })
        .collect();
    let fill = (0..p.height())
        .flat_map(|y| (0..p.width()).map(move |x| (x, y)))
        .map(|(x, y)| match p.cell(x, y) {
            '#' | '.' => None,
            c => Some(c.to_lowercase().to_string()),
        })
        .collect();
    (specs, fill)
}

/// An answer through a rebus square. The engine leaves it out: it doesn't fill it or check it
/// against the word list.
#[derive(Debug, Clone, Serialize)]
pub struct RebusAnswer {
    pub key: String,
    pub label: String,
    /// Letters with the rebus in brackets, e.g. `ST[STAR]T`. '.' is an empty square.
    pub pattern: String,
    /// False if some square is still empty. A fill won't check this answer, so type it by hand.
    pub complete: bool,
}

/// Every answer through a rebus square.
pub fn rebus_answers(p: &Puzzle) -> Vec<RebusAnswer> {
    p.slots()
        .into_iter()
        .filter(|s| s.rebus)
        .map(|s| RebusAnswer { label: crate::edit::label(&s), complete: !s.pattern.contains('.'), key: s.key, pattern: s.pattern })
        .collect()
}

/// Plain-language lines about rebus answers, for the CLI.
pub fn rebus_notes(answers: &[RebusAnswer]) -> Vec<String> {
    answers
        .iter()
        .map(|r| {
            if r.complete {
                format!("{} {} has a rebus; not checked against the word list.", r.label, r.pattern)
            } else {
                format!("{} {} has a rebus and empty squares. The engine doesn't check it, so a fill may put any letters there. Type it in by hand first.", r.label, r.pattern)
            }
        })
        .collect()
}

pub fn slot_key(cfg: &OwnedGridConfig, slot_id: usize) -> String {
    let s = &cfg.slot_configs[slot_id];
    let d = match s.direction {
        Direction::Across => "across",
        Direction::Down => "down",
    };
    format!("{},{},{}", s.start_cell.0, s.start_cell.1, d)
}

/// crossing id -> (x, y)
fn crossing_cells(cfg: &OwnedGridConfig) -> HashMap<usize, (usize, usize)> {
    let mut m = HashMap::new();
    for s in &cfg.slot_configs {
        let coords = s.cell_coords();
        for (i, c) in s.crossings.iter().enumerate() {
            if let Some(c) = c {
                m.insert(c.crossing_id, coords[i]);
            }
        }
    }
    m
}

/// Heat for slots that have no possible words at all (pattern already a dead end).
/// Used when the engine fails before it searches, so it has no crossing weights.
fn heat_from_dead_slots(p: &Puzzle, cfg: &OwnedGridConfig) -> Option<Heat> {
    let mut grid = vec![vec![0.0f32; p.width()]; p.height()];
    let mut any = false;
    for s in &cfg.slot_configs {
        if cfg.slot_options[s.id].is_empty() {
            any = true;
            for (x, y) in s.cell_coords() {
                grid[y][x] = 1.0;
            }
        }
    }
    any.then(|| heat_from_grid(p, cfg, grid))
}

/// Heat from per-crossing values (crossing id -> amount), as the other searches report it.
pub fn heat_for(p: &Puzzle, cfg: &OwnedGridConfig, values: &HashMap<usize, f32>) -> Heat {
    let h = heat_from_crossings(p, cfg, values);
    if h.cells.is_empty() { heat_from_dead_slots(p, cfg).unwrap_or(h) } else { h }
}

/// Turn per-crossing values into a normalized (0..1) heat grid plus a ranked list of slots.
fn heat_from_crossings(p: &Puzzle, cfg: &OwnedGridConfig, values: &HashMap<usize, f32>) -> Heat {
    let cells = crossing_cells(cfg);
    let mut grid = vec![vec![0.0f32; p.width()]; p.height()];
    for (cid, v) in values {
        if let Some(&(x, y)) = cells.get(cid) {
            grid[y][x] += *v;
        }
    }
    heat_from_grid(p, cfg, grid)
}

fn heat_from_grid(p: &Puzzle, cfg: &OwnedGridConfig, mut grid: Vec<Vec<f32>>) -> Heat {
    let max = grid.iter().flatten().cloned().fold(0.0f32, f32::max);
    if max > 0.0 {
        for v in grid.iter_mut().flatten() {
            *v /= max;
        }
    }
    let numbers: HashMap<String, usize> = p.slots().into_iter().map(|s| (s.key, s.number)).collect();
    let mut slots: Vec<SlotHeat> = cfg
        .slot_configs
        .iter()
        .map(|s| {
            let heat: f32 = s.cell_coords().iter().map(|&(x, y)| grid[y][x]).sum();
            let key = slot_key(cfg, s.id);
            let dir = if matches!(s.direction, Direction::Across) { "A" } else { "D" };
            SlotHeat { label: format!("{}{}", numbers.get(&key).copied().unwrap_or(0), dir), key, heat }
        })
        .filter(|s| s.heat > 0.0)
        .collect();
    slots.sort_by(|a, b| b.heat.total_cmp(&a.heat));
    let mut cells_ranked: Vec<CellHeat> = grid
        .iter()
        .enumerate()
        .flat_map(|(y, row)| row.iter().enumerate().map(move |(x, &heat)| CellHeat { x, y, heat }))
        .filter(|c| c.heat > 0.0)
        .collect();
    cells_ranked.sort_by(|a, b| b.heat.total_cmp(&a.heat));
    Heat { grid, slots, cells: cells_ranked }
}

#[derive(Debug, Clone, Serialize)]
pub struct Heat {
    /// Normalized 0..1 per square, rows then columns.
    pub grid: Vec<Vec<f32>>,
    pub slots: Vec<SlotHeat>,
    pub cells: Vec<CellHeat>,
}
#[derive(Debug, Clone, Serialize)]
pub struct SlotHeat {
    pub key: String,
    pub label: String,
    pub heat: f32,
}
#[derive(Debug, Clone, Serialize)]
pub struct CellHeat {
    pub x: usize,
    pub y: usize,
    pub heat: f32,
}

// ---------------------------------------------------------------- check

#[derive(Debug, Clone, Serialize)]
pub struct SlotReport {
    pub key: String,
    pub label: String,
    pub pattern: String,
    /// Words that fit the pattern and score cutoff, before looking at crossings.
    pub pattern_matches: usize,
    /// Words still possible once every crossing is taken into account.
    pub options: usize,
    pub complete: bool,
    /// For complete entries: is the word in an enabled word list (at or above min score)?
    pub in_word_list: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    /// False if some slot has no possible words once crossings are considered.
    pub consistent: bool,
    pub slots: Vec<SlotReport>,
    /// When inconsistent: which squares caused the dead end.
    pub hotspots: Option<Heat>,
    /// Answers through a rebus square. They are not in `slots`: the engine doesn't check them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rebus: Vec<RebusAnswer>,
}

pub fn check(p: &Puzzle, o: &Options) -> Result<CheckReport> {
    let cfg = build_config(p, o)?;
    Ok(check_with(p, o, &cfg).0)
}

/// The check report for a built config, plus the words arc consistency ruled out per slot.
pub fn check_with(p: &Puzzle, o: &Options, cfg: &OwnedGridConfig) -> (CheckReport, Vec<EliminationSet>) {
    let r = cfg.to_config_ref();
    let mut elim = EliminationSet::build_all(&cfg.slot_configs, &cfg.word_list);
    let ac = establish_arc_consistency_for_static_grid(&r, &mut elim);
    let info: HashMap<String, (usize, String)> = p.slots().into_iter().map(|s| (s.key.clone(), (s.number, s.pattern))).collect();
    let consistent = ac.is_ok();
    let slots = cfg
        .slot_configs
        .iter()
        .map(|s| {
            let key = slot_key(cfg, s.id);
            let (number, pattern) = info.get(&key).cloned().unwrap_or((0, String::new()));
            let opts = &cfg.slot_options[s.id];
            let complete = !pattern.contains('.');
            let in_word_list = complete.then(|| {
                opts.first().is_some_and(|&w| {
                    let word = &cfg.word_list.words[s.length][w];
                    !word.hidden && word.score >= o.min_score
                })
            });
            let options = if consistent { opts.iter().filter(|&&w| !elim[s.id].contains(w)).count() } else { opts.len() };
            let dir = if matches!(s.direction, Direction::Across) { "A" } else { "D" };
            SlotReport { label: format!("{number}{dir}"), key, pattern, pattern_matches: opts.len(), options, complete, in_word_list }
        })
        .collect();
    let hotspots = match ac {
        Err(ArcConsistencyFailure { weight_updates }) => {
            let h = heat_from_crossings(p, cfg, &weight_updates);
            Some(if h.cells.is_empty() { heat_from_dead_slots(p, cfg).unwrap_or(h) } else { h })
        }
        Ok(()) => None,
    };
    (CheckReport { consistent, slots, hotspots, rebus: rebus_answers(p) }, elim)
}

// ---------------------------------------------------------------- candidates

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub word: String,
    pub score: u16,
}

pub fn candidates(p: &Puzzle, o: &Options, slot: &str, limit: usize) -> Result<(String, Vec<Candidate>, usize)> {
    let info = p.find_slot(slot)?;
    let cfg = build_config(p, o)?;
    let r = cfg.to_config_ref();
    if info.rebus {
        bail!("{} has a rebus square; the word list has no words for it", crate::edit::label(&info));
    }
    let Some(sc) = cfg.slot_configs.iter().find(|s| slot_key(&cfg, s.id) == info.key) else {
        bail!("slot {} not found in engine config", info.key);
    };
    let mut elim = EliminationSet::build_all(&cfg.slot_configs, &cfg.word_list);
    let consistent = establish_arc_consistency_for_static_grid(&r, &mut elim).is_ok();
    let mut out: Vec<Candidate> = cfg.slot_options[sc.id]
        .iter()
        .filter(|&&w| !consistent || !elim[sc.id].contains(w))
        .map(|&w| {
            let word = &cfg.word_list.words[sc.length][w];
            Candidate { word: word.canonical_string.clone(), score: word.score }
        })
        .collect();
    out.sort_by(|a, b| b.score.cmp(&a.score).then(a.word.cmp(&b.word)));
    let total = out.len();
    out.truncate(limit);
    let label = format!("{}{}", info.number, if info.dir == Dir::Across { "A" } else { "D" });
    Ok((label, out, total))
}

// ---------------------------------------------------------------- fill

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FillStatus {
    Filled,
    /// Proven impossible with the current word lists and settings.
    Impossible,
    /// Ran out of time before finding a fill or proving it impossible.
    Timeout,
}

#[derive(Debug, Clone, Serialize)]
pub struct FillReport {
    pub status: FillStatus,
    pub grid: Option<Vec<String>>,
    pub seconds: f32,
    pub backtracks: Option<usize>,
    /// Where the search struggled. Present when the fill did not succeed.
    pub hotspots: Option<Heat>,
    /// Answers through a rebus square. The fill leaves them as they are.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rebus: Vec<RebusAnswer>,
    /// Search steps the fill used: a measure of work that does not depend on the machine.
    #[serde(skip)]
    pub steps: usize,
}

/// Where a search struggled, as heat. Falls back to the engine's weights, then to slots with no words.
pub fn search_heat(p: &Puzzle, cfg: &OwnedGridConfig, diag: &FillDiagnostics) -> Heat {
    let vals: HashMap<usize, f32> = diag.wipeout_totals.iter().cloned().enumerate().filter(|(_, v)| *v > 0.0).collect();
    // If the totals are empty (e.g. failure during the very first propagation), fall back to the engine's weights.
    let vals = if vals.is_empty() {
        diag.crossing_weights.iter().map(|w| w - 1.0).enumerate().filter(|(_, v)| *v > 0.0).collect()
    } else {
        vals
    };
    let h = heat_from_crossings(p, cfg, &vals);
    if h.cells.is_empty() { heat_from_dead_slots(p, cfg).unwrap_or(h) } else { h }
}

/// A finished fill as grid rows, with '#' for blocks.
pub fn fill_grid(p: &Puzzle, r: &GridConfig, choices: &[Choice]) -> Vec<String> {
    // render_grid shows blocks as '.', so restore '#' from the puzzle. Squares no answer in the
    // engine covers (e.g. unchecked squares in a rebus answer) keep what the puzzle has.
    render_grid(r, choices)
        .lines()
        .zip(&p.grid)
        .map(|(line, orig)| line.chars().zip(orig.chars()).map(|(c, o)| if o == '#' { '#' } else if c == '.' { o } else { c.to_ascii_uppercase() }).collect())
        .collect()
}

pub fn fill(p: &Puzzle, o: &Options, timeout: Duration) -> Result<FillReport> {
    fill_variant(p, o, timeout, 0)
}

/// Fill with another random start. Each `variant` usually gives a different fill; 0 is the
/// same fill as `fill` (and as the live check's sample fill).
pub fn fill_variant(p: &Puzzle, o: &Options, timeout: Duration, variant: u64) -> Result<FillReport> {
    fill_variant_until(p, o, timeout, variant, None)
}

/// `fill_variant` that also stops (as a timeout) when `stop` turns true.
pub fn fill_variant_until(p: &Puzzle, o: &Options, timeout: Duration, variant: u64, stop: Option<Arc<std::sync::atomic::AtomicBool>>) -> Result<FillReport> {
    fill_search(p, o, timeout, variant, stop, false)
}

/// `fill_variant_until`; with `uncapped` set, the search never restarts, so it can run a long
/// search, or a proof that there is no fill, to the end.
pub fn fill_search(p: &Puzzle, o: &Options, timeout: Duration, variant: u64, stop: Option<Arc<std::sync::atomic::AtomicBool>>, uncapped: bool) -> Result<FillReport> {
    fill_budget(p, o, timeout, None, variant, stop, uncapped, None)
}

/// `fill_search` that also never runs past the time `until`: the search gets `timeout` after its
/// setup (building the config, maybe loading a word list), but stops at `until` if that comes first.
pub fn fill_search_until(p: &Puzzle, o: &Options, timeout: Duration, until: instant::Instant, variant: u64, stop: Option<Arc<std::sync::atomic::AtomicBool>>, uncapped: bool) -> Result<FillReport> {
    fill_budget(p, o, timeout, Some(until), variant, stop, uncapped, None)
}

/// A fill with a work budget: it stops (as a timeout) after `steps` search steps. The same
/// budget gives the same answer on a slow or busy machine; it only takes longer. `timeout` is
/// then only a safety limit.
pub fn fill_steps(p: &Puzzle, o: &Options, steps: usize, timeout: Duration) -> Result<FillReport> {
    fill_budget(p, o, timeout, None, 0, None, false, Some(steps))
}

/// `until`: an end time that also covers building the config (see `fill_search_until`).
#[allow(clippy::too_many_arguments)]
fn fill_budget(p: &Puzzle, o: &Options, timeout: Duration, until: Option<instant::Instant>, variant: u64, stop: Option<Arc<std::sync::atomic::AtomicBool>>, uncapped: bool, steps: Option<usize>) -> Result<FillReport> {
    let t0 = instant::Instant::now();
    let mut cfg = build_config(p, o)?;
    let t0_setup = t0.elapsed();
    note_setup(t0_setup);
    cfg.abort = stop;
    let r = cfg.to_config_ref();
    let start = instant::Instant::now();
    let timeout = until.map_or(timeout, |u| u.saturating_duration_since(start).min(timeout));
    let (res, diag) = find_fill_variant_with_budget(&r, Some(timeout), variant, uncapped, steps);
    let seconds = start.elapsed().as_secs_f32();
    // A search that ran out of time came back this much late: the search's own setup (before it
    // first reads the clock) took that long. Count it as setup time too.
    let late = if steps.is_none() && matches!(res, Err(FillFailure::Timeout)) { start.elapsed().saturating_sub(timeout) } else { Duration::ZERO };
    note_setup(t0_setup + late);
    let heat = || search_heat(p, &cfg, &diag);
    Ok(match res {
        Ok(ok) => {
            let grid = fill_grid(p, &r, &ok.choices);
            FillReport { status: FillStatus::Filled, grid: Some(grid), seconds, backtracks: Some(ok.statistics.backtracks), hotspots: None, rebus: rebus_answers(p), steps: diag.steps }
        }
        Err(FillFailure::Timeout) | Err(FillFailure::Abort) => FillReport { status: FillStatus::Timeout, grid: None, seconds, backtracks: None, hotspots: Some(heat()), rebus: rebus_answers(p), steps: diag.steps },
        Err(_) => FillReport { status: FillStatus::Impossible, grid: None, seconds, backtracks: None, hotspots: Some(heat()), rebus: rebus_answers(p), steps: diag.steps },
    })
}

/// The flexibility estimate (`flex.rs`) for `p` with these options, after the crossing check.
/// Zero when the check finds a dead end.
pub fn flexibility(p: &Puzzle, o: &Options) -> Result<Option<crate::flex::Flex>> {
    // The crossing check and the estimate count words; their order does not matter.
    let cfg = build_config_unsorted(p, o)?;
    let (check, elim) = check_with(p, o, &cfg);
    let pruned: Vec<Vec<ingrid_core::types::WordId>> = (0..cfg.slot_configs.len())
        .map(|i| if check.consistent { cfg.slot_options[i].iter().copied().filter(|&w| !elim[i].contains(w)).collect() } else { cfg.slot_options[i].clone() })
        .collect();
    Ok(crate::flex::estimate(&cfg, &pruned, &p.grid).map(|f| if check.consistent { f } else { crate::flex::Flex { value: 0.0, log_fills: f64::NEG_INFINITY, ..f } }))
}

/// Text heat map: blocks as '#', letters kept, empty squares shown as heat 0-9 ('.' for none).
pub fn render_heat(p: &Puzzle, heat: &Heat) -> String {
    let mut out = String::new();
    for y in 0..p.height() {
        for x in 0..p.width() {
            let c = p.cell(x, y);
            let h = heat.grid[y][x];
            let s = if c == '#' {
                "##".to_string()
            } else if h > 0.0 {
                format!("{:>2}", ((h * 9.0).round() as u32).max(1))
            } else if c == '.' {
                " .".to_string()
            } else {
                format!(" {}", c.to_ascii_uppercase())
            };
            out.push_str(&s);
            out.push(' ');
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_list_drops_with_its_last_holder() {
        let c = Arc::new(Custom { text: "cat;60\n".into(), lines: line_starts("cat;60\n") });
        let weak = Arc::downgrade(&c);
        let text = ListText::Custom(c);
        let source = text.source();
        assert_eq!(&*source, "cat;60\n");
        drop(text);
        // An Ingrid source (and so a parsed word list) keeps the text alive, with no copy.
        assert!(weak.upgrade().is_some());
        drop(source);
        assert!(weak.upgrade().is_none());
    }
    use crate::puzzle::{BOTTOM, RIGHT};

    /// The merged view is a plain sorted list, so `list_score` finds words by binary search in it.
    #[test]
    fn merged_list_has_fast_lookup() {
        use crate::lists::{merge, parse, rules_for, ListIn};
        let a = parse("zebra;55\nera;50\n");
        let b = parse("Era;25\nI can't tell you;99\n");
        let (same, ned) = (rules_for("same").unwrap(), rules_for("nediger").unwrap());
        let text = merge(&[ListIn { id: "a", list: &a, rules: &same }, ListIn { id: "b", list: &b, rules: &ned }]);
        let lines = line_starts(&text).expect("plain sorted list");
        assert_eq!(sorted_score(&text, &lines, "I CAN'T TELL YOU"), Some(55));
        assert_eq!(sorted_score(&text, &lines, "era"), Some(50));
        assert_eq!(sorted_score(&text, &lines, "nope"), None);
    }

    fn opts() -> Options {
        Options { min_score: 50, max_shared_substring: None, wordlists: vec![], no_default_list: false, ..Default::default() }
    }

    #[test]
    fn rebus_answers_are_left_out() {
        crate::need_list!();
        let mut p = Puzzle::blank("t", 3, 3, "none");
        p.grid = vec!["SAT".into(), "...".into(), "...".into()];
        p.rebus.insert("0,0".into(), "STAR".into());
        let r = check(&p, &opts()).unwrap();
        // 1A and 1D go through the rebus square, so the engine doesn't see them.
        let keys: Vec<_> = r.slots.iter().map(|s| s.key.as_str()).collect();
        assert!(!keys.contains(&"0,0,across") && !keys.contains(&"0,0,down"), "{keys:?}");
        assert_eq!(r.rebus.len(), 2);
        assert!(r.rebus.iter().find(|a| a.key == "0,0,across").unwrap().complete);
        assert!(!r.rebus.iter().find(|a| a.key == "0,0,down").unwrap().complete);
        assert!(r.consistent);
        assert!(rebus_notes(&r.rebus).iter().any(|n| n.contains("empty squares")));
        assert!(candidates(&p, &opts(), "1a", 5).is_err());
        // The fill keeps the rebus square's first letter and fills the rest.
        let f = fill(&p, &opts(), Duration::from_secs(20)).unwrap();
        assert!(matches!(f.status, FillStatus::Filled), "{:?}", f.status);
        let g = f.grid.unwrap();
        assert_eq!(&g[0][..1], "S");
        assert_eq!(&g[0][1..], "AT", "letters of a rebus answer still bind its crossings");
        assert!(!g.iter().any(|r| r.contains('.')), "{g:?}");
        // Once complete, the note says it isn't checked.
        let mut q = p.clone();
        q.grid = g;
        assert!(rebus_notes(&rebus_answers(&q))[0].contains("not checked"));
    }

    #[test]
    fn engine_slots_follow_walls() {
        crate::need_list!();
        let mut p = Puzzle::blank("t", 4, 4, "none");
        p.bars.insert("1,0".into(), vec![RIGHT.into()]);
        p.bars.insert("1,2".into(), vec![BOTTOM.into()]);
        let cfg = build_config(&p, &opts()).unwrap();
        let mut engine: Vec<String> = cfg.slot_configs.iter().map(|s| format!("{},{}", slot_key(&cfg, s.id), s.length)).collect();
        let mut ours: Vec<String> = p.slots().iter().map(|s| format!("{},{}", s.key, s.len)).collect();
        engine.sort();
        ours.sort();
        assert_eq!(engine, ours);
        assert!(ours.contains(&"0,0,across,2".to_string()) && ours.contains(&"1,0,down,3".to_string()));
        assert!(matches!(fill(&p, &opts(), Duration::from_secs(20)).unwrap().status, FillStatus::Filled));
    }

    /// A word list file of `n` made-up words of `len` letters drawn from `letters`, from a fixed seed.
    pub(crate) fn tiny_list(tag: &str, n: usize, len: usize, letters: &[u8], seed: u64) -> PathBuf {
        let mut x = seed;
        let mut words = HashSet::new();
        while words.len() < n {
            let w: String = (0..len)
                .map(|_| {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    letters[((x >> 33) as usize) % letters.len()] as char
                })
                .collect();
            words.insert(w);
        }
        let mut v: Vec<String> = words.into_iter().collect();
        v.sort();
        let f = std::env::temp_dir().join(format!("swords-fill-test-{tag}-{}.dict", std::process::id()));
        std::fs::write(&f, v.iter().map(|w| format!("{w};50\n")).collect::<String>()).unwrap();
        f
    }

    #[test]
    fn uncapped_search_finishes_a_proof_restarts_cannot() {
        // 90 made-up 6-letter words over a-e: an open 6x6 passes the crossing check but has no
        // fill. Proving that takes one long search; with restarts (backtrack cap 500, x1.1)
        // Ingrid's search does not finish in the time. Found by trying list seeds 0-39.
        let f = tiny_list("uncapped", 90, 6, b"abcde", 1);
        let o = Options { min_score: 50, no_default_list: true, wordlists: vec![f.clone()], ..Default::default() };
        let p = Puzzle::blank("t", 6, 6, "none");
        assert!(check(&p, &o).unwrap().consistent);
        let capped = fill_search(&p, &o, Duration::from_secs(2), 0, None, false).unwrap();
        assert!(matches!(capped.status, FillStatus::Timeout), "{:?}", capped.status);
        let uncapped = fill_search(&p, &o, Duration::from_secs(30), 0, None, true).unwrap();
        assert!(matches!(uncapped.status, FillStatus::Impossible), "{:?}", uncapped.status);
        // The letter search proves it too.
        let letters = crate::letters::fill(&p, &o, Duration::from_secs(30), 0, None).unwrap();
        assert!(matches!(letters.status, FillStatus::Impossible), "{:?}", letters.status);
        let _ = std::fs::remove_file(f);
    }
}

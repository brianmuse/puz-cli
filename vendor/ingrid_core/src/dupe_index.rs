use crate::types::{GlobalWordId, GlyphId, WordId};
use crate::word_list::Word;
use std::collections::{HashMap, HashSet};

pub type FastMap<K, V> = HashMap<K, V, rustc_hash::FxBuildHasher>;
use std::{mem, vec};

/// A struct used to track which words in the list share N-letter substrings, so that we can
/// efficiently enforce rules against choosing overlapping words. This is generic over the window
/// size, because we use fixed-length arrays to represent the substrings for performance reasons.
#[derive(Debug, Clone)]
pub struct DupeIndex<const WINDOW_SIZE: usize> {
    /// An array of groups of words that share a given substring.
    pub groups: Vec<Vec<GlobalWordId>>,

    /// A map of extra pairwise dupe relationships that aren't based on substrings.
    pub extra_dupes_by_word: FastMap<GlobalWordId, Vec<GlobalWordId>>,

    /// For a given word, an array of group ids (indices of `groups`) that it belongs to.
    pub group_keys_by_word: FastMap<GlobalWordId, Vec<usize>>,

    /// For a given substring, the index in `groups` that represents words containing it.
    pub group_key_by_substring: FastMap<[GlyphId; WINDOW_SIZE], usize>,
}

impl<const WINDOW_SIZE: usize> Default for DupeIndex<WINDOW_SIZE> {
    /// Build an empty `DupeIndex`.
    fn default() -> Self {
        DupeIndex {
            groups: vec![],
            extra_dupes_by_word: FastMap::default(),
            group_keys_by_word: FastMap::default(),
            group_key_by_substring: FastMap::default(),
        }
    }
}

/// Interface representing a `DupeIndex` with any window size.
pub trait AnyDupeIndex {
    fn window_size(&self) -> usize;
    fn add_word(&mut self, word_id: WordId, word: &Word);
    fn add_dupe_pair(&mut self, global_word_id_1: GlobalWordId, global_word_id_2: GlobalWordId);
    fn remove_dupe_pair(&mut self, global_word_id_1: GlobalWordId, global_word_id_2: GlobalWordId);
    fn get_dupes_by_length(&self, global_word_id: GlobalWordId) -> HashMap<usize, HashSet<WordId>>;

    // Allow moving extra dupe pairs in and out to facilitate replacing the word list.
    fn take_extra_dupes(&mut self) -> FastMap<GlobalWordId, Vec<GlobalWordId>>;
    fn put_extra_dupes(&mut self, extra_dupes: FastMap<GlobalWordId, Vec<GlobalWordId>>);

    /// A copy of this index (for `WordList::clone_list`).
    fn box_clone(&self) -> BoxedDupeIndex;

    /// puz: add every word of a list (`words[length][id]`), as `add_word` for each.
    fn add_all(&mut self, words: &[Vec<Word>]) {
        for bucket in words {
            for (id, w) in bucket.iter().enumerate() {
                self.add_word(id, w);
            }
        }
    }
}

impl<const WINDOW_SIZE: usize> AnyDupeIndex for DupeIndex<WINDOW_SIZE> {
    /// Accessor for the index's window size (the number of sequential characters that have to be
    /// shared to count as a dupe).
    fn window_size(&self) -> usize {
        WINDOW_SIZE
    }

    /// Record a word in the index, adding it to the groups representing each of its
    /// `WINDOW_SIZE`-length substrings.
    fn add_word(&mut self, word_id: WordId, word: &Word) {
        // If `WINDOW_SIZE` is zero, this index only tracks extra dupes, not window-based dupes.
        if WINDOW_SIZE == 0 {
            return;
        }

        let global_word_id = (word.glyphs.len(), word_id);
        let mut group_keys: Vec<usize> = vec![];

        for substring_slice in word.glyphs.windows(WINDOW_SIZE) {
            let substring: [GlyphId; WINDOW_SIZE] = substring_slice.try_into().unwrap();
            let existing_group_key = self.group_key_by_substring.get(&substring);

            if let Some(&existing_group_key) = existing_group_key {
                self.groups[existing_group_key].push(global_word_id);
                group_keys.push(existing_group_key);
            } else {
                let group_key = self.groups.len();
                self.groups.push(vec![global_word_id]);
                self.group_key_by_substring.insert(substring, group_key);
                group_keys.push(group_key);
            }
        }

        self.group_keys_by_word.insert(global_word_id, group_keys);
    }

    /// Record that two arbitrary words should be considered duplicates of each other.
    fn add_dupe_pair(&mut self, global_word_id_1: GlobalWordId, global_word_id_2: GlobalWordId) {
        for (from_id, to_id) in [
            (global_word_id_1, global_word_id_2),
            (global_word_id_2, global_word_id_1),
        ] {
            if let Some(existing_group) = self.extra_dupes_by_word.get_mut(&from_id) {
                if !existing_group.contains(&to_id) {
                    existing_group.push(to_id);
                }
            } else {
                self.extra_dupes_by_word.insert(from_id, vec![to_id]);
            }
        }
    }

    /// Remove a word pair from the extra dupes index (note that they will still be considered dupes if they have a long enough overlapping substring, etc.).
    fn remove_dupe_pair(&mut self, global_word_id_1: GlobalWordId, global_word_id_2: GlobalWordId) {
        for (from_id, to_id) in [
            (global_word_id_1, global_word_id_2),
            (global_word_id_2, global_word_id_1),
        ] {
            if let Some(existing_group) = self.extra_dupes_by_word.get_mut(&from_id) {
                existing_group.retain(|id| *id != to_id);
            }
        }
    }

    /// For a given word, get a map containing all words that duplicate it, indexed by their length.
    fn get_dupes_by_length(&self, global_word_id: GlobalWordId) -> HashMap<usize, HashSet<WordId>> {
        let mut dupes_by_length: HashMap<usize, HashSet<WordId>> = HashMap::new();

        // All words duplicate themselves, regardless of length.
        dupes_by_length
            .entry(global_word_id.0)
            .or_default()
            .insert(global_word_id.1);

        let group_ids = self.group_keys_by_word.get(&global_word_id);
        let extra_dupes = self.extra_dupes_by_word.get(&global_word_id);

        if let Some(group_ids) = group_ids {
            for &group_id in group_ids {
                for &(length, word) in &self.groups[group_id] {
                    dupes_by_length.entry(length).or_default().insert(word);
                }
            }
        }

        if let Some(extra_dupes) = extra_dupes {
            for &(length, word) in extra_dupes {
                dupes_by_length.entry(length).or_default().insert(word);
            }
        }

        dupes_by_length
    }

    fn take_extra_dupes(&mut self) -> FastMap<GlobalWordId, Vec<GlobalWordId>> {
        mem::take(&mut self.extra_dupes_by_word)
    }

    fn put_extra_dupes(&mut self, extra_dupes: FastMap<GlobalWordId, Vec<GlobalWordId>>) {
        self.extra_dupes_by_word = extra_dupes;
    }

    fn box_clone(&self) -> BoxedDupeIndex {
        Box::new(self.clone())
    }
}

pub type BoxedDupeIndex = Box<dyn AnyDupeIndex + Send + Sync>;

/// puz: a `DupeIndex` built in one pass for a whole list (`AnyDupeIndex::add_all`), several times
/// faster to build than `DupeIndex` (the start-up of every fill with a shared-substring rule).
/// Same answers. A substring key packs its glyph ids, 8 bits each, into a u128 (window up to 16;
/// a glyph id over 254 falls back to a hash of the window). The bulk build sorts every window by
/// key (no hash map, so few cache misses): a group is a run of one key, and a word's groups sit
/// at a computed offset (all words of one length have the same number of windows). Words added
/// one at a time later go in small maps.
///
/// The usual case (a window of up to 6 letters, under 31 glyphs) packs a key into 30 bits
/// instead, sorts (key, window number) as one u64 with a radix sort, and stores each group
/// member as its 4-byte window number (the word is computed from it): about a quarter of the
/// memory, and several times faster to build.
#[derive(Debug, Clone, Default)]
pub struct FastDupeIndex {
    window: usize,
    /// Bulk groups: sorted distinct keys (group id = index) and their members,
    /// `members[starts[g]..starts[g + 1]]`. A member is a window number of the bulk build (its
    /// word: `owner`).
    keys: Vec<u128>,
    starts: Vec<u32>,
    members: Vec<u32>,
    /// Groups of keys first seen after the bulk build (ids from `keys.len()` on).
    more_keys: FastMap<u128, u32>,
    /// Members added after the bulk build, by group.
    more_members: FastMap<u32, Vec<GlobalWordId>>,
    groups_total: u32,
    /// Per length: words in the bulk build, and the offset of their groups in `word_groups`.
    bulk_words: Vec<usize>,
    bulk_offset: Vec<usize>,
    word_groups: Vec<u32>,
    /// Groups of words added after the bulk build.
    more_word_groups: FastMap<GlobalWordId, Vec<u32>>,
    extra_dupes_by_word: FastMap<GlobalWordId, Vec<GlobalWordId>>,
}

impl FastDupeIndex {
    /// An empty index for words that share `window` letters in a row (`window` > 0).
    #[must_use]
    pub fn new(window: usize) -> FastDupeIndex {
        FastDupeIndex { window, ..Default::default() }
    }

    fn key(win: &[GlyphId]) -> u128 {
        if win.len() <= 15 && win.iter().all(|&g| g < 255) {
            win.iter().fold(0u128, |k, &g| (k << 8) | (g as u128 + 1))
        } else {
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            win.hash(&mut h);
            (1u128 << 127) | u128::from(h.finish())
        }
    }

    fn windows_of(&self, len: usize) -> usize {
        (len + 1).saturating_sub(self.window)
    }

    fn groups_of(&self, gid: GlobalWordId) -> &[u32] {
        let (len, id) = gid;
        if len < self.bulk_words.len() && id < self.bulk_words[len] {
            let n = self.windows_of(len);
            let off = self.bulk_offset[len] + id * n;
            return &self.word_groups[off..off + n];
        }
        self.more_word_groups.get(&gid).map_or(&[], Vec::as_slice)
    }

    /// The word that owns window number `i` of the bulk build.
    fn owner(&self, i: usize) -> GlobalWordId {
        let mut len = self.bulk_offset.partition_point(|&o| o <= i) - 1;
        // Lengths with no window have no words in the range, so step back to one that has.
        while self.windows_of(len) == 0 || self.bulk_words[len] == 0 {
            len -= 1;
        }
        (len, (i - self.bulk_offset[len]) / self.windows_of(len))
    }

    /// A window's key in 30 bits (5 per glyph, glyph id + 1), when it fits: up to 6 glyphs, each
    /// under 31. Keys of one window size sort as their `key`s do.
    fn small_key(win: &[GlyphId]) -> Option<u32> {
        let mut k = 0u32;
        for &g in win {
            if g >= 31 {
                return None;
            }
            k = (k << 5) | (g as u32 + 1);
        }
        Some(k)
    }

    /// `key` of a window from its `small_key`.
    fn widen(&self, k: u32) -> u128 {
        (0..self.window).rev().fold(0u128, |acc, j| (acc << 8) | u128::from((k >> (5 * j)) & 31))
    }

    fn group_of_key(&self, k: u128) -> Option<u32> {
        match self.keys.binary_search(&k) {
            Ok(g) => Some(g as u32),
            Err(_) => self.more_keys.get(&k).copied(),
        }
    }
}

/// puz: sort (key << 32 | window number) values with keys under 2^30: an LSD radix sort on the
/// key, 10 bits a pass. Window numbers are distinct and already ascending, and the sort is
/// stable, so the order is the plain numeric order.
fn radix_sort_small(v: &mut Vec<u64>) {
    let mut buf = vec![0u64; v.len()];
    for pass in 0..3 {
        let shift = 32 + 10 * pass;
        let mut count = [0usize; 1025];
        for &x in v.iter() {
            count[((x >> shift) & 1023) as usize + 1] += 1;
        }
        // A pass where every value has the same digit changes nothing.
        if count.iter().any(|&c| c == v.len()) {
            continue;
        }
        for d in 0..1024 {
            count[d + 1] += count[d];
        }
        for &x in v.iter() {
            let d = ((x >> shift) & 1023) as usize;
            buf[count[d]] = x;
            count[d] += 1;
        }
        std::mem::swap(v, &mut buf);
    }
}

/// puz: sort the bulk build's (key, window) pairs. Every window number is distinct, so any sort
/// gives the same order: on several threads, four parts sorted at once and merged (not in
/// WebAssembly).
fn sort_pairs(pairs: &mut Vec<(u128, u32)>) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if crate::util::build_threads() >= 2 && pairs.len() >= 100_000 {
            let part = pairs.len().div_ceil(4);
            std::thread::scope(|s| {
                for chunk in pairs.chunks_mut(part) {
                    s.spawn(|| chunk.sort_unstable());
                }
            });
            let (a, b) = pairs.split_at(part.min(pairs.len()));
            let (b, c) = b.split_at(part.min(b.len()));
            let (c, d) = c.split_at(part.min(c.len()));
            let (ab, cd) = std::thread::scope(|s| {
                let h = s.spawn(|| merge(a, b));
                let cd = merge(c, d);
                (h.join().unwrap(), cd)
            });
            *pairs = merge(&ab, &cd);
            return;
        }
    }
    pairs.sort_unstable();
}

/// Two sorted runs merged into one.
#[cfg(not(target_arch = "wasm32"))]
fn merge(a: &[(u128, u32)], b: &[(u128, u32)]) -> Vec<(u128, u32)> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] <= b[j] {
            out.push(a[i]);
            i += 1;
        } else {
            out.push(b[j]);
            j += 1;
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

impl AnyDupeIndex for FastDupeIndex {
    fn window_size(&self) -> usize {
        self.window
    }

    fn add_word(&mut self, word_id: WordId, word: &Word) {
        let gid = (word.glyphs.len(), word_id);
        let mut groups = vec![];
        for win in word.glyphs.windows(self.window) {
            let k = Self::key(win);
            let g = match self.group_of_key(k) {
                Some(g) => g,
                None => {
                    let g = self.groups_total.max(self.keys.len() as u32);
                    self.groups_total = g + 1;
                    self.more_keys.insert(k, g);
                    g
                }
            };
            self.more_members.entry(g).or_default().push(gid);
            groups.push(g);
        }
        self.more_word_groups.insert(gid, groups);
    }

    fn add_all(&mut self, words: &[Vec<Word>]) {
        // Only into an empty index; otherwise one word at a time.
        if self.groups_total > 0 || !self.more_word_groups.is_empty() {
            for bucket in words {
                for (id, w) in bucket.iter().enumerate() {
                    self.add_word(id, w);
                }
            }
            return;
        }
        let w = self.window;
        self.bulk_words = words.iter().map(Vec::len).collect();
        self.bulk_offset = Vec::with_capacity(words.len());
        let mut total = 0;
        for (len, bucket) in words.iter().enumerate() {
            self.bulk_offset.push(total);
            total += bucket.len() * self.windows_of(len);
        }
        let mut keys: Vec<u128> = vec![];
        let mut starts: Vec<u32> = vec![];
        let mut members: Vec<u32> = Vec::with_capacity(total);
        let mut word_groups: Vec<u32> = vec![0; total];
        // The compact build: (30-bit key << 32 | window number) for every window, in word order,
        // radix sorted. Falls back to the u128 keys when a window does not fit.
        let small: Option<Vec<u64>> = (w <= 6 && !crate::util::startup_off("small_dupes"))
            .then(|| {
                let mut v: Vec<u64> = Vec::with_capacity(total);
                for bucket in words {
                    for word in bucket {
                        for win in word.glyphs.windows(w) {
                            v.push(u64::from(Self::small_key(win)?) << 32 | v.len() as u64);
                        }
                    }
                }
                Some(v)
            })
            .flatten();
        if let Some(mut v) = small {
            radix_sort_small(&mut v);
            let mut last = u64::MAX;
            for (j, &x) in v.iter().enumerate() {
                let (k, i) = (x >> 32, x as u32);
                if k != last {
                    keys.push(self.widen(k as u32));
                    starts.push(j as u32);
                    last = k;
                }
                word_groups[i as usize] = (keys.len() - 1) as u32;
                members.push(i);
            }
            starts.push(v.len() as u32);
        } else {
            // (key, window number) for every window, in word order; then sorted by key.
            let mut pairs: Vec<(u128, u32)> = Vec::with_capacity(total);
            for bucket in words {
                for word in bucket {
                    for win in word.glyphs.windows(w) {
                        pairs.push((Self::key(win), pairs.len() as u32));
                    }
                }
            }
            sort_pairs(&mut pairs);
            for (j, &(k, i)) in pairs.iter().enumerate() {
                if j == 0 || k != pairs[j - 1].0 {
                    keys.push(k);
                    starts.push(j as u32);
                }
                word_groups[i as usize] = (keys.len() - 1) as u32;
                members.push(i);
            }
            starts.push(pairs.len() as u32);
        }
        self.groups_total = keys.len() as u32;
        self.keys = keys;
        self.starts = starts;
        self.members = members;
        self.word_groups = word_groups;
    }

    fn add_dupe_pair(&mut self, a: GlobalWordId, b: GlobalWordId) {
        for (from, to) in [(a, b), (b, a)] {
            let e = self.extra_dupes_by_word.entry(from).or_default();
            if !e.contains(&to) {
                e.push(to);
            }
        }
    }

    fn remove_dupe_pair(&mut self, a: GlobalWordId, b: GlobalWordId) {
        for (from, to) in [(a, b), (b, a)] {
            if let Some(e) = self.extra_dupes_by_word.get_mut(&from) {
                e.retain(|id| *id != to);
            }
        }
    }

    fn get_dupes_by_length(&self, gid: GlobalWordId) -> HashMap<usize, HashSet<WordId>> {
        let mut out: HashMap<usize, HashSet<WordId>> = HashMap::new();
        out.entry(gid.0).or_default().insert(gid.1);
        for &g in self.groups_of(gid) {
            let gi = g as usize;
            if gi + 1 < self.starts.len() {
                for &i in &self.members[self.starts[gi] as usize..self.starts[gi + 1] as usize] {
                    let (len, w) = self.owner(i as usize);
                    out.entry(len).or_default().insert(w);
                }
            }
            if let Some(more) = self.more_members.get(&g) {
                for &(len, w) in more {
                    out.entry(len).or_default().insert(w);
                }
            }
        }
        if let Some(extra) = self.extra_dupes_by_word.get(&gid) {
            for &(len, w) in extra {
                out.entry(len).or_default().insert(w);
            }
        }
        out
    }

    fn take_extra_dupes(&mut self) -> FastMap<GlobalWordId, Vec<GlobalWordId>> {
        mem::take(&mut self.extra_dupes_by_word)
    }

    fn put_extra_dupes(&mut self, extra_dupes: FastMap<GlobalWordId, Vec<GlobalWordId>>) {
        self.extra_dupes_by_word = extra_dupes;
    }

    fn box_clone(&self) -> BoxedDupeIndex {
        Box::new(self.clone())
    }
}

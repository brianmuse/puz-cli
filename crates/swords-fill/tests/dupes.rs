//! The fast shared-substring index (`ingrid_core::dupe_index::FastDupeIndex`) gives the same
//! dupes as Ingrid's `DupeIndex`.

use ingrid_core::dupe_index::{AnyDupeIndex, DupeIndex, FastDupeIndex};
use ingrid_core::word_list::Word;

fn word(s: &str) -> Word {
    Word {
        normalized_string: s.into(),
        canonical_string: s.into(),
        glyphs: s.bytes().map(|b| (b - b'a') as usize).collect(),
        score: 50,
        letter_score: 0,
        hidden: false,
        source_index: None,
        personal_word_score: None,
    }
}

/// The fast index gives the same dupes as Ingrid's, for bulk and added words.
#[test]
fn fast_index_matches_ingrid() {
    let mut rng = 12345u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut words: Vec<Vec<Word>> = vec![vec![]; 13];
    for _ in 0..4000 {
        let len = 3 + (next() % 10) as usize;
        // Few letters, so words share substrings often.
        let s: String = (0..len).map(|_| (b'a' + (next() % 3) as u8) as char).collect();
        words[len].push(word(&s));
    }
    for window in [4usize, 5, 7] {
        let mut slow: Box<dyn AnyDupeIndex> = match window {
            4 => Box::<DupeIndex<4>>::default(),
            5 => Box::<DupeIndex<5>>::default(),
            _ => Box::<DupeIndex<7>>::default(),
        };
        let mut fast = FastDupeIndex::new(window);
        slow.add_all(&words);
        fast.add_all(&words);
        // Words added later, one at a time.
        for len in [4usize, 8, 12] {
            let id = words[len].len();
            let w = word(&"abcabcabcabc"[..len]);
            slow.add_word(id, &w);
            fast.add_word(id, &w);
        }
        slow.add_dupe_pair((3, 0), (9, 1));
        fast.add_dupe_pair((3, 0), (9, 1));
        for (len, bucket) in words.iter().enumerate() {
            for id in 0..=bucket.len() {
                assert_eq!(slow.get_dupes_by_length((len, id)), fast.get_dupes_by_length((len, id)), "window {window} word {len},{id}");
            }
        }
    }
}

/// The compact build (30-bit keys, radix sort, window numbers as members) gives the same dupes as
/// Ingrid's index on random word sets: windows of 3 to 6 letters, small and full alphabets, and a
/// list with a glyph id of 31 or more (which falls back to the u128 keys).
#[test]
fn compact_index_matches_ingrid_on_random_lists() {
    let mut rng = 987_654_321u64;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    for (round, letters) in [(0, 2u64), (1, 4), (2, 26), (3, 26), (4, 40)].into_iter() {
        let mut words: Vec<Vec<Word>> = vec![vec![]; 16];
        for _ in 0..3000 {
            let len = 3 + (next() % 13) as usize;
            let glyphs: Vec<usize> = (0..len).map(|_| (next() % letters) as usize).collect();
            let s: String = glyphs.iter().map(|&g| char::from_u32(0x61 + g as u32).unwrap()).collect();
            words[len].push(Word { glyphs: glyphs.into(), ..word(&"a".repeat(len)) }.with_strings(&s));
        }
        // Some lengths empty, as in a list for one grid.
        if round % 2 == 1 {
            words[7].clear();
            words[15].clear();
        }
        for window in [3usize, 4, 5, 6] {
            let mut slow: Box<dyn AnyDupeIndex> = match window {
                3 => Box::<DupeIndex<3>>::default(),
                4 => Box::<DupeIndex<4>>::default(),
                5 => Box::<DupeIndex<5>>::default(),
                _ => Box::<DupeIndex<6>>::default(),
            };
            let mut fast = FastDupeIndex::new(window);
            slow.add_all(&words);
            fast.add_all(&words);
            for (len, bucket) in words.iter().enumerate() {
                for id in 0..bucket.len() {
                    assert_eq!(slow.get_dupes_by_length((len, id)), fast.get_dupes_by_length((len, id)), "round {round} window {window} word {len},{id}");
                }
            }
        }
    }
}

trait WithStrings {
    fn with_strings(self, s: &str) -> Self;
}

impl WithStrings for Word {
    fn with_strings(mut self, s: &str) -> Self {
        self.normalized_string = s.into();
        self.canonical_string = s.into();
        self
    }
}

//! The glue and crosswordese tags a page shows on a word (`live::WordFlags`). Two hand-picked lists:
//!
//! - Glue (`data/tag-glue.txt`): overused short fill, 3 or 4 letters, most of all abbreviations
//!   and acronyms (NNE, ESS, ATM, ETA). Not a score test: a name the list scores low is not glue.
//! - Crosswordese (`data/tag-crosswordese.txt`): words of 3 to 6 letters that are not really in the
//!   language and show up mostly in crosswords (ETUI, ERNE, ADIT, OBIS).
//!
//! A word is on one list or the other, never both. These are what every page and command shows as
//! glue and crosswordese (the Words list tags, `crosswordese::report`, the editor's overlay). The
//! fill, its ranking and the benchmark keep their own rules (`options::is_glue`,
//! `crosswordese::is_crosswordese`), so changing these lists never changes a fill. A web app reads the same files; keep the two in step.

use std::collections::HashSet;
use std::sync::OnceLock;

const GLUE: &str = include_str!("../data/tag-glue.txt");
const CROSSWORDESE: &str = include_str!("../data/tag-crosswordese.txt");

fn parse(text: &'static str) -> HashSet<&'static str> {
    text.lines().map(str::trim).filter(|w| !w.is_empty() && !w.starts_with('#')).collect()
}

fn key(word: &str) -> String {
    word.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_uppercase()).collect()
}

fn glue() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| parse(GLUE))
}

fn crosswordese() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| parse(CROSSWORDESE))
}

/// Glue: overused short fill (any case; spaces and punctuation ignored).
pub fn is_glue(word: &str) -> bool {
    glue().contains(key(word).as_str())
}

/// Crosswordese: a word found mostly in crosswords (any case; spaces and punctuation ignored).
pub fn is_crosswordese(word: &str) -> bool {
    crosswordese().contains(key(word).as_str())
}

/// The crosswordese list, sorted (`puz crosswordese --list`).
pub fn crosswordese_words() -> Vec<&'static str> {
    let mut v: Vec<_> = crosswordese().iter().copied().collect();
    v.sort_unstable();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_examples() {
        for w in ["ESS", "NNE", "ERA", "ETA", "SSE", "ATM", "RNA", "EST", "OLE", "ALOE", "nne"] {
            assert!(is_glue(w), "{w} should be glue");
            assert!(!is_crosswordese(w), "{w} should not be crosswordese");
        }
        for w in ["ETUI", "ERNE", "ERNES", "ETUIS", "OBIS", "ALOES", "ANON", "ERST", "OLEO", "ESNE", "ADIT", "ALEE", "ORT", "a-dit"] {
            assert!(is_crosswordese(w), "{w} should be crosswordese");
            assert!(!is_glue(w), "{w} should not be glue");
        }
        // Names and ordinary words are neither, whatever their list score.
        for w in ["TRENT", "REYES", "AREA", "ONE", "TOWER", "ZEBRAS", "EERILY"] {
            assert!(!is_glue(w) && !is_crosswordese(w), "{w}");
        }
    }

    #[test]
    fn lists_are_clean() {
        assert!(glue().is_disjoint(crosswordese()));
        for w in glue() {
            assert!((3..=4).contains(&w.len()) && w.chars().all(|c| c.is_ascii_uppercase()), "glue {w}");
        }
        for w in crosswordese() {
            assert!((3..=6).contains(&w.len()) && w.chars().all(|c| c.is_ascii_uppercase()), "crosswordese {w}");
        }
    }
}

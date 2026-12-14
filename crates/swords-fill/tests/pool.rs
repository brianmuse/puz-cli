//! The word-list pool: autofill parses a list for each thread once and reuses them in every
//! round and every later call. Its own test binary, so no other test loads lists at the same time.

use swords_fill::autofill::{self, AutofillOptions, Searches};
use swords_fill::engine::{self, Options};
use swords_fill::puzzle::Puzzle;
use std::time::Duration;

#[test]
fn autofill_reuses_word_lists_across_rounds() {
    let Some(text) = std::env::var_os("PUZ_FILL_WORDLIST").and_then(|f| std::fs::read_to_string(f).ok()) else {
        eprintln!("skipped: no word list. Set PUZ_FILL_WORDLIST to a word list file to run this test.");
        return;
    };
    engine::set_default_wordlist(text);
    let o = Options { min_score: 50, ..Default::default() };
    // A tight grid: autofill runs several rounds of starts here.
    let mut p = Puzzle::blank("t", 7, 7, "none");
    p.grid = ["#....##", ".......", ".......", ".......", ".......", ".......", "##....#"].map(String::from).to_vec();
    let ao = AutofillOptions { seconds: Duration::from_secs(6), relax_to: 40, first_only: false, starts: 4, seed_base: 0, search: Searches::ALL };
    let before = engine::word_list_loads();
    let r = autofill::autofill(&p, &o, &ao).unwrap();
    let first = engine::word_list_loads() - before;
    assert!(first <= swords_fill::par::MAX_THREADS, "first autofill parsed {first} lists; steps {:?}", r.steps);
    // A second call, with new starts, finds every list in the pool.
    let again = AutofillOptions { seed_base: 100, ..ao };
    let mid = engine::word_list_loads();
    autofill::autofill(&p, &o, &again).unwrap();
    assert_eq!(engine::word_list_loads() - mid, 0, "a later autofill parses no list");
}

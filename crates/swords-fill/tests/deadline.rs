//! Autofill comes back on time. Its own test binary, so no other test takes the pooled word lists
//! or loads the machine while it is timed.

use swords_fill::autofill::{self, AutofillOptions, Searches};
use swords_fill::engine::{self, Options};
use swords_fill::puzzle::Puzzle;
use std::time::{Duration, Instant};

#[test]
fn autofill_returns_on_time() {
    let Some(text) = std::env::var_os("PUZ_FILL_WORDLIST").and_then(|f| std::fs::read_to_string(f).ok()) else {
        eprintln!("skipped: no word list. Set PUZ_FILL_WORDLIST to a word list file to run this test.");
        return;
    };
    engine::set_default_wordlist(text);
    let o = Options { min_score: 50, ..Default::default() };
    // Word lists ready first: this test checks the search's clock, not how fast a busy machine
    // parses a list.
    let open = Puzzle::blank("t", 11, 11, "none");
    engine::reserve(&open, &o, swords_fill::par::MAX_THREADS);
    // A tight grid (benchmark grid square-7x7-standard) and an open 11x11 with no clean fill.
    let mut tight = Puzzle::blank("t", 7, 7, "none");
    tight.grid = ["#....##", ".......", ".......", ".......", ".......", ".......", "##....#"].map(String::from).to_vec();
    for p in [&tight, &open] {
        for secs in [2, 4] {
            let ao = AutofillOptions { seconds: Duration::from_secs(secs), relax_to: 40, first_only: false, starts: 4, seed_base: 0, search: Searches::ALL };
            let t0 = Instant::now();
            let r = autofill::autofill(p, &o, &ao).unwrap();
            let wall = t0.elapsed().as_secs_f32();
            // A small margin for the last search to see the end time and stop.
            assert!(wall <= secs as f32 + 1.0, "{}x{} at {secs}s: back after {wall:.2}s ({:?}, steps {:?})", p.width(), p.height(), r.status, r.steps);
            assert!(r.block_fixes.is_empty(), "black-square tests are not part of autofill");
            // "Fill fast, then repair" keeps working until the end time, and stops there too.
            let t0 = Instant::now();
            let r = autofill::autofill_repair(p, &o, &ao).unwrap();
            let wall = t0.elapsed().as_secs_f32();
            assert!(wall <= secs as f32 + 1.0, "repair, {}x{} at {secs}s: back after {wall:.2}s ({:?}, steps {:?})", p.width(), p.height(), r.status, r.steps);
            // Repair keeps the best fill: never more weak words than the first fill had.
            if let Some(step) = r.steps.iter().find(|s| s.starts_with("Repair:")) {
                let nums: Vec<usize> = step.split("Weak words ").nth(1).unwrap().split(',').next().unwrap().split(" -> ").map(|n| n.trim().parse().unwrap()).collect();
                assert!(nums[1] <= nums[0] && nums[1] == r.weak.len(), "{step}");
            }
        }
    }
}

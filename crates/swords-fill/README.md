# Swords Fill

Swords Fill is the Rust crossword engine behind [`puz autofill`](../puz/README.md#fill) and the [Swords builder](https://swords.cx/puzzles/). The [benchmarks](https://swords.cx/benchmark) label it **Swords**. The desktop and browser hosts use different search settings.

## Try a fill

With [puz](../../README.md#install) installed, start with an empty 5×5 crossword. The first command downloads [Spread the Wordlist](https://www.spreadthewordlist.com), by Brooke Husic and Enrique Henestroza Anguiano. The list is distributed separately under [CC BY-NC-SA 4.0](https://creativecommons.org/licenses/by-nc-sa/4.0/).

```sh
puz wordlist install
puz new "Test Grid" --size 5x5
puz autofill test-grid.json --seconds 10 --no-blocks
```

This prints a proposed fill. Add `--write` to save it. To inspect the letter search one decision at a time, run `puz fill test-grid.json --trace`. To see which areas constrain the rest of a larger puzzle, run `puz regions puzzle.json --why`.

Use `puz lists add my-words.txt` to add a personal list. The file can contain one answer per line or entries such as `OREO;50`. Use `puz lists why OREO` to inspect the score from each source. See [word lists](../puz/README.md#more-word-lists) for scoring, merging and overrides.

## How the search works

Each across and down entry has a set of candidate words. At a crossing, a candidate must agree with at least one candidate in the other direction. Removing a word can eliminate the last occurrence of a letter at a crossing, which in turn removes words from the intersecting entry. If an entry runs out of candidates, the search backtracks.

Two searches make different decisions on the same grid.

- **Whole words.** [Ingrid Core](https://github.com/rf-/ingrid_core), by Ryan Fitzgerald, assigns a word to an entry. Swords Fill uses a [modified copy](../../vendor/ingrid_core) under the MIT license, with score-based ordering and search limits.
- **Crossing letters.** The [letter search](src/letters.rs) assigns a letter at a crossing. John Hawksley’s [Orca](https://rainjacket.github.io/orca-solver) inspired this approach, the use of bitsets for candidate sets and the crossing heuristic. If three across candidates and two down candidates have an A at a crossing, A supports six candidate pairs there. Summing these products over the alphabet gives one way to estimate how constrained a crossing is.

[Autofill](src/autofill.rs) selects searches according to the grid and the available threads. Once it has a complete assignment, it can reopen a low-scoring answer and its crossings, exclude the current answer and search for a replacement. If that fails, it expands the area. It preserves letters supplied by the constructor and keeps the best complete fill found within the search budget.

[Regional filling](src/region.rs) divides the grid along small sets of shared entries. The [options search](src/options.rs) ranks candidate fills for one region and can check whether the rest of the puzzle still has a solution. Running out of time leaves that question open.

For the word constraints used in the paper, pass `--min-score 50 --max-shared-substring 5`. The latter permits five shared letters and rules out six.

See the [Autofill paper](https://swords.cx/autofill) for a worked search trace, the scoring objective and details of the desktop and browser implementations.

## Use the Rust library

The Cargo package is `swords-fill` and the Rust import is `swords_fill`. It lives in this workspace. To depend on this release from another project, add the following to its Cargo manifest.

```toml
[dependencies]
swords-fill = { git = "https://github.com/brianmuse/puz-cli", tag = "v0.15.0" }
```

The host supplies the word list with [`engine::set_default_wordlist`](src/engine.rs). The CLI uses [`autofill::run`](src/autofill.rs). See the [CLI implementation](../puz/src/fill.rs) for how to construct the options, read the report and request block suggestions.

From the workspace root, run the engine tests with a local dictionary to include the tests that need one.

```sh
PUZ_FILL_WORDLIST=/path/to/wordlist.dict cargo test --release -p swords-fill
```

Swords Fill is available under the [MIT](../../LICENSE-MIT) or [Apache 2.0](../../LICENSE-APACHE) license. Word lists retain their own licenses.

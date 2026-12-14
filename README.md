<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img src="assets/logo-light.svg" alt="PUZ" width="186" height="66">
  </picture>
</p>

<h1 align="center">puz-cli</h1>

<p align="center">
  <b>Make crossword puzzles from the command line. Publish them on <a href="https://swords.cx">swords.cx</a> and get a link anyone can solve.</b>
</p>

<p align="center">
  <a href="https://github.com/brianmuse/puz-cli/actions/workflows/ci.yml"><img src="https://github.com/brianmuse/puz-cli/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="License: MIT OR Apache-2.0"></a>
  <a href="https://swords.cx"><img src="https://img.shields.io/badge/publish%20on-swords.cx-black" alt="Publish on swords.cx"></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#try-it">Try it</a> ·
  <a href="#commands">Commands</a> ·
  <a href="crates/swords-fill">Swords Fill</a> ·
  <a href="crates/puz/README.md">Full guide</a> ·
  <a href="https://swords.cx">swords.cx</a>
</p>

---

```sh
npm i -g @swords-cx/puz && puz setup && puz lists install
```

That installs `puz`, asks your name, and lets you choose word lists for autofill. No Node.js? See [Install](#install) for a one-line script.

```console
$ puz show hello-world.json
Hello, World (5x5)
S L A W #
H O N O R
A G G R O
H E L L O
# S O D S
   1A SLAW             Cabbage side at a cookout
   5A HONOR            Medal of ___
   8A HELLO            With 4-Down, a programmer's first words
   ...
```

- **One puzzle, one file.** A puzzle is a plain JSON file. Every command reads or changes one file. No account, no server.
- **Fill a grid.** `puz autofill` uses [Swords Fill](crates/swords-fill) by default. [Choose a search engine](crates/puz/README.md#choosing-an-engine) with `--engine swords`, `--engine orca` or `--engine ingrid`. Use `puz regions` to inspect difficult areas and `puz lists` to manage personal word lists.
- **Every common format.** Import Across Lite `.puz`. Export `.puz`, `.jpz`, a PNG, a printable PDF, or a newspaper submission PDF.
- **Publish in one command.** `puz publish` puts a finished puzzle on [swords.cx](https://swords.cx) and prints a link to solve it in the browser, on any device.
- **Built for scripts and AI agents.** Commands that report results take `--json`.

## Install

With npm, on macOS, Linux or Windows (needs [Node.js](https://nodejs.org)):

```sh
npm i -g @swords-cx/puz && puz setup && puz lists install
```

- `npm i -g @swords-cx/puz` installs the `puz` command. npm installs only the build for your computer, with no install script.
- `puz setup` asks your name (the author of your puzzles) and, if you like, an email to keep your Swords puzzles on any device.
- `puz lists install` offers Spread the Word(list), Nediger and Kugelman. Choose one or more, or press Enter to skip.

Update it with `npm i -g @swords-cx/puz@latest`.

Without Node.js, use the install script. It installs puz, runs setup and offers Spread the Word(list). Run `puz lists install` for more options.

macOS and Linux:

```sh
curl -fsSL https://swords.cx/install.sh | sh
```

This puts `puz` in `~/.local/bin`. `puz` tells you when a new version is out; `puz update` installs it.

Windows (PowerShell):

```powershell
irm https://swords.cx/install.ps1 | iex
```

This puts `puz.exe` in `%LOCALAPPDATA%\Programs\puz` and adds that folder to your PATH.

Pick one way to install. With both, the `puz` that comes first on your PATH runs (`which puz` shows which). Both use the same settings and puzzles.

There are builds for macOS (Apple silicon and Intel), Linux (x64 and arm64) and Windows (x64). Anything else: [build from source](#build-from-source).

## Try it

With a word list installed, try a 5×5 in an empty folder.

```sh
puz new Puzzle --size 5x5
puz autofill puzzle.json --seconds 5
```

This previews a fill. Add `--write` to save the next one. You can also open an existing `.ipuz` or `.puz` file. For `.puz` input, edits go into a separate `.ipuz` file.

`puz` comes with a small puzzle. Publish it and open the link:

```console
$ puz publish hello-world.puz
Saved hello-world.puz here: a small puzzle to try.
✓ Published Hello, World. Anyone with this link can solve it:
  https://swords.cx/p/…/
```

## Commands

```sh
puz new "My Puzzle" --size 15x15        # write my-puzzle.json
puz block my-puzzle.json 4,0            # a black square and its symmetric partner
puz place my-puzzle.json 1a ALPS        # write an answer
puz clue my-puzzle.json 1a "Swiss peaks"
puz show my-puzzle.json                 # the grid and every clue
puz stats my-puzzle.json                # grid stats and a paper's rules
puz export my-puzzle.json --format pdf  # also puz, jpz, png, json
puz import puzzle.puz                   # a .puz to a puzzle file
puz publish my-puzzle.json              # put it on swords.cx and print the link
puz autofill my-puzzle.json --write     # fill the rest of the grid
puz check my-puzzle.json                # check crossing candidates
puz regions my-puzzle.json --why        # inspect difficult regions
puz lists                               # manage word lists interactively
puz lists install all                   # download all three lists
puz lists update                        # refresh installed downloads
puz export my-puzzle.json --format nyt  # a NYT submission PDF
puz swords list                         # what you published, with solve stats
```

Run `puz --help` for every command. The [full guide](crates/puz/README.md) covers the fill commands, the word list, the file format, marks (rebus, circles, colors, walls), endings, stats, export and publishing.

## Publishing on swords.cx

[swords.cx](https://swords.cx) is a free place to share crosswords: push a puzzle, get a link.

- **No account needed.** Your computer keeps a key that owns each puzzle you publish.
- **Publish again to update.** `puz` remembers the link in the puzzle file, so the link stays the same.
- **Your puzzles on any device.** Run `puz swords login EMAIL` to add them to your account.
- **Manage them.** Add a PIN, see solve stats, or take a puzzle down with `puz swords`.

You can also drop a `.puz`, `.jpz` or `.ipuz` file on the swords.cx home page.

## Build from source

You need Rust 1.89 or newer.

```sh
git clone https://github.com/brianmuse/puz-cli
cd puz-cli
cargo build --release
./target/release/puz --help
```

Run the tests with `cargo test --release`.

This is one Cargo workspace with four packages:

| Folder | Package | What it is |
|---|---|---|
| `crates/puz` | `puz-cli` | The `puz` command. |
| `crates/puz-core` | `puz-core` | A library: the puzzle file model and everything that works on one file. |
| [`crates/swords-fill`](crates/swords-fill) | `swords-fill` | Swords Fill, the crossword engine for the CLI and WebAssembly builder. |
| `crates/swords` | `swords-client` | A library: publish to swords.cx and manage what you published. |

[Swords Fill](crates/swords-fill) combines Ryan Fitzgerald’s [Ingrid Core](https://github.com/rf-/ingrid_core) with a letter search inspired by John Hawksley’s [Orca](https://rainjacket.github.io/orca-solver). See the [algorithm](https://swords.cx/autofill) and [benchmarks](https://swords.cx/benchmark).

The [word list picker](crates/puz/README.md#more-word-lists) downloads lists from their publishers. With no lists installed, fill can offer [Spread the Wordlist](https://www.spreadthewordlist.com) by Brooke Husic and Enrique Henestroza Anguiano ([CC BY-NC-SA 4.0](https://creativecommons.org/licenses/by-nc-sa/4.0/)) on first use. No word lists are bundled.

## How to release

A tag starts the release. GitHub Actions (`.github/workflows/release.yml`) builds the five programs, writes `SHA256SUMS`, and makes the GitHub Release. Then it publishes `@swords-cx/puz` and its five platform packages to npm (`npm/build.mjs`). npm trusts this workflow (trusted publishing), so there is no npm token. swords.cx serves the newest release within 5 minutes, so the site needs no deploy.

1. Set the new version in `Cargo.toml` (`[workspace.package] version`, and the matching `puz-core` and `swords-fill` versions in `crates/puz/Cargo.toml`). Run `cargo build --release` to update `Cargo.lock`.
2. Commit: `git commit -am "puz X.Y.Z"`.
3. Tag: `git tag vX.Y.Z`. The tag must match the version, or the workflow stops.
4. Push both: `git push origin main vX.Y.Z`.

## License

Run `puz licenses` for the [Ingrid Core](vendor/ingrid_core/LICENSE) and [Orca](crates/puz/LICENSE-ORCA) license notices included in the executable.

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you say otherwise, any contribution you submit for inclusion in this project, as defined in the Apache-2.0 license, is licensed as above, with no additional terms or conditions.

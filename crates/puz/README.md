# puz

`puz` makes and edits a crossword puzzle file from the command line.

- A puzzle is one JSON file.
- Every editing command reads or changes one file. It needs nothing else: no account and no server.
- [Swords Fill](../swords-fill) is built in. `puz fill`, `puz autofill`, `puz check` and the other [fill commands](#fill) fill a grid and check it. They need a word list, which puz downloads once (see [The word list](#the-word-list)).
- `puz publish` puts a finished puzzle on a Swords solving site and gives you a link to share.
- Commands that report results take `--json`, so a script can read them.

The command is `puz`. The package is `puz-cli`.

## Install

With npm (needs Node.js):

```sh
npm i -g @swords-cx/puz && puz setup && puz lists install   # update with npm i -g @swords-cx/puz@latest
```

Without Node.js, macOS and Linux:

```sh
curl -fsSL https://swords.cx/install.sh | sh   # puts puz in ~/.local/bin, runs puz setup and offers the word list
```

Windows (PowerShell):

```powershell
irm https://swords.cx/install.ps1 | iex   # puts puz in %LOCALAPPDATA%\Programs\puz, adds it to your PATH, runs puz setup and offers the word list
```

Pick one way to install. With both, the `puz` that comes first on your PATH runs (`which puz` shows which). Both use the same settings and puzzles.

There are builds for macOS (Apple Silicon and Intel), Linux (x64 and arm64) and Windows (x64).

Or build it:

```sh
cargo build --release -p puz-cli
alias puz=target/release/puz   # or put target/release on your PATH
```

`puz setup` asks for your name (the author of your puzzles) and, if you like, an email to keep your Swords puzzles on any device.

`puz update` gets the newest puz. For a puz installed with npm, it tells you the npm command instead. Once a day, at a terminal, puz asks the Swords site for the newest version number and prints one line after a command when a newer puz is out. It sends only its own version. It does not check in scripts, in CI, in an AI agent's run, or with `--json`. Turn it off with `PUZ_NO_UPDATE_CHECK=1`.

## Quick start

```sh
puz new "My Puzzle" --size 15x15      # writes my-puzzle.json in the current folder
puz block my-puzzle.json 4,0          # a black square and its symmetric partner
puz place my-puzzle.json 1a ALPS      # write a word
puz clue my-puzzle.json 1a "Swiss peaks"
puz show my-puzzle.json               # the grid and every slot with its clue
puz stats my-puzzle.json              # grid stats and a paper's rules
puz export my-puzzle.json --format pdf
puz publish my-puzzle.json            # put it online and print the link
```

## The PUZZLE argument

`PUZZLE` is a file path: `my-puzzle.json`.

If you keep your puzzles in one folder, name the folder with `--library DIR` or the `PUZ_LIBRARY` environment variable. `PUZZLE` may then also be a name inside that folder:

```sh
export PUZ_LIBRARY=~/crosswords/puzzles
puz show my-puzzle                  # ~/crosswords/puzzles/my-puzzle.json
puz show drafts/my-puzzle.json      # a puzzle in a subfolder
```

`puz new` and `puz import` name the new file after the title (`<slug-of-title>.json`). The file goes:

1. to `-o FILE`, if you give one;
2. else into the folder of puzzles, if one is set (`--folder F` picks a subfolder);
3. else into the current folder.

## Commands

Slots can be `41a`, `17d`, or `5,7,across`. A square is `x,y`: column, then row, from `0,0` at the top left.

**Create and look**

| Command | What it does |
|---|---|
| `puz new "Title" [--size 15x15] [--symmetry rotational] [--folder F] [--from PUZZLE] [--author A] [-o FILE]` | Create a blank puzzle file and print the file name. `--from` copies the size, symmetry and black squares of another puzzle. The author is your name in `puz profile` unless you give one. |
| `puz import FILE [--folder F] [-o FILE]` | Read an Across Lite `.puz`, an `.ipuz`, an older `.swords` or a puzzle `.json` and write it as a puzzle file. |
| `puz show PUZZLE [--json]` | Print the grid and every slot with its clue. |
| `puz stats PUZZLE [--rules auto\|nyt-daily\|...] [--json]` | Grid stats and checks against a paper's rules. See [Stats and paper rules](#stats-and-paper-rules). |
| `puz guide [TOPIC] [--json]` | Print a built-in how-to guide about the puzzle file. `puz guide` lists them; `puz guide ending` says how to write an ending and its scene. |

**Edit**

| Command | What it does |
|---|---|
| `puz set PUZZLE [--title] [--author] [--copyright] [--notes TEXT\|-] [--symmetry] [--target PAPER] [--json]` | Set details. `--notes` is the constructor's note: plain text, line breaks kept, up to 1,000 characters, optional; `-` reads stdin and `""` removes it. It goes in the .puz notepad and the .jpz description, and Swords shows it under the grid. `--target` names the paper whose rules `puz stats` checks (`auto` clears it). |
| `puz place PUZZLE 41a WORD` | Write a word. `.` clears a square, `_` keeps it (`BE_R`), `[STAR]` puts a rebus in one square (`[STAR]FISH`). |
| `puz clear PUZZLE 41a` / `puz clear PUZZLE --all` | Clear letters. |
| `puz clue PUZZLE 41a ["Text"] [--link SLOT]... [--unlink] [--json]` | Set a clue. `""` removes it. The clue is stored under the answer, so it follows the word. `--link 17A` links it to another clue (a cross-reference like "See 17-Across"), so the number in the text stays right when the grid renumbers; repeat it for more links. `--unlink` removes the links. Leave out the text to change only the links. |
| `puz clues PUZZLE FILE [--json]` | Set many clues from `{"41a": "Text", ...}`: a file, `-` for stdin, or the JSON itself. |
| `puz clues PUZZLE [--unused] [--json]` | List every answer and its clue. `--unused` lists stored clues no answer shows now (the word was changed or removed). |
| `puz resize PUZZLE [WxH] [--top N] [--bottom N] [--left N] [--right N] [--anchor A] [--json]` | Make the grid bigger or smaller (2 to 40 a side). Give a new size with an anchor (`center` by default; `top-left`, `bottom`, ...), or rows and columns to add on each edge (a negative number removes them). New squares are empty. Marks, locks and clues move with their squares. Removing a locked square fails. |
| `puz block PUZZLE x,y [--remove]` | Add or remove a black square and its symmetric partner. Warns if the grid breaks the rules. |
| `puz copy PUZZLE x0,y0 x1,y1` | Print a rectangle as text: one line per row, `#` black, `.` empty. |
| `puz clear-region PUZZLE x0,y0 x1,y1` | Empty every letter in a rectangle. Black squares stay. |
| `puz paste PUZZLE x,y FILE` / `--text 'CAT/A#E'` | Write region text with its top-left at x,y. `#` adds a black square and its partner. A letter or `.` on a black square makes it white. Space, `_` and `?` keep the square. Use `-` for stdin. |
| `puz mark PUZZLE x,y [x2,y2] --circle\|--shade\|--color COLOR\|--gap [--remove] [--json]` | Circle, shade or color a square, or every square in a rectangle. Circles skip black squares. `--gap` leaves the squares out of the grid, for grids in any shape. |
| `puz rebus PUZZLE x,y LETTERS [--remove] [--json]` | Put a rebus (2 or more letters) in a square. `""` or `--remove` takes it out and keeps the first letter. |
| `puz wall PUZZLE x,y right\|bottom\|left\|top [--remove] [--json]` | Add or remove a wall (bar) on one side of a square. A wall ends answers. |
| `puz sprite PUZZLE x,y --emoji "⭐" \| --image FILE [--alt TEXT] \| --remove [--json]` | Put a picture on a square, white or black. Images: png, jpg, gif, svg or webp, up to 300 KB. |
| `puz lock PUZZLE 9A\|x,y [x2,y2] [--remove] [--json]`, `puz lock PUZZLE --all-filled\|--clear-all` | Lock squares so they keep their letters. Edits that would change a locked square fail; `puz clear` skips them. Locking an answer skips its empty squares. |
| `puz ending PUZZLE ...` | Set the celebration a solver sees on finishing the puzzle. See [Endings](#endings). |

To move a region: `puz copy my-puzzle.json 0,0 4,2 | puz paste my-puzzle.json 10,12 -`.

**Export and share**

| Command | What it does |
|---|---|
| `puz export PUZZLE [--format ipuz\|jpz\|puz\|json\|png\|pdf] [--answers] [--scale N] [-o FILE]` | Write the puzzle in another format. See [Export](#export). |
| `puz export PUZZLE --format nyt [-o FILE\|FOLDER] [--blank-grid] [--name N] [--address A] [--city C] [--email E]` | Write the PDF the NYT asks constructors to send. See [The NYT submission PDF](#the-nyt-submission-pdf). |
| `puz profile [--name N] [--address A] [--city C] [--email E] [--co-name N ...] [--no-co] [--json]` | Show or set your details as a constructor. See [Your details](#your-details). |
| `puz card PUZZLE [-o FILE] [--footer TEXT] [--json]` | Make a share card: a 1200 x 630 PNG with the empty grid, the title and the author, for link previews. |
| `puz publish PUZZLE [--pin PIN\|--no-pin] [--new] [--site URL] [--json]` | Put a finished puzzle on a Swords solving site and print its link. See [Publish on Swords](#publish-on-swords). |
| `puz swords COMMAND` | Manage your puzzles on Swords: `status`, `list`, `stats`, `pin`, `protect`, `unpublish`, `login` and more. |
| `puz setup [--name N] [--email E]` | Save your name, and sign in to Swords by email if you like. |
| `puz update` | Get the newest puz. |
| `puz wordlist install\|update\|status\|remove` | Download, refresh, show or delete the word list for the fill commands. See [The word list](#the-word-list). |
| `puz wordlist use FILE` | Use your own word list file in place of the download. |
| `puz lists [install\|update\|add\|enable\|disable\|remove\|why]` | Choose word lists for fill, refresh downloads and inspect scores. See [More word lists](#more-word-lists). |
| `puz fill`, `autofill`, `check`, `status`, ... | Fill and check a grid. See [Fill](#fill). |

## Fill

The fill commands use [Swords Fill](../swords-fill) and work on one puzzle file. They need a word list (see below); `crosswordese` and `collisions` do not. Each takes `--json`. The engine commands also take `--min-score N` (default 50), `--wordlist FILE` (an extra `word;score` list; repeat for more), `--no-default-list` (use only `--wordlist` files) and `--yes` (download the word list without asking).

| Command | What it does |
|---|---|
| `puz fill PUZZLE [--timeout S] [--variant N] [--write]` | Fill the empty squares with the raw engine. On failure, show where the grid is stuck. |
| `puz fill PUZZLE --trace [--variant N] [--json]` | Show how the search thinks. It runs the letter-branching search with seed N and prints its first 200 events in order: the square chosen, the letter tried, the words each crossing answer lost, each dead end and step back, and the fill. The same seed gives the same trace. It writes nothing. |
| `puz autofill PUZZLE [--engine NAME] [--seconds S] [--relax-to N] [--no-blocks] [--write]` | Preview a fill with Swords (default), Orca or Ingrid. See [Choosing an engine](#choosing-an-engine). |
| `puz check PUZZLE [--threshold N]` | Count the words that fit each answer, given its crossings. Fast, no search. |
| `puz status PUZZLE [--timeout S]` | Is the grid fillable? Searches for one full fill and writes nothing. It also prints the grid's flexibility: an estimate of how much room the empty squares have (roomy, tight or overconstrained; below 1 means the grid probably has no fill). |
| `puz regions PUZZLE [--why] [--seconds S] [--no-check]` | The room map. Splits the grid into regions that meet at only a few answers (border answers), and lists them toughest first with their room: the estimated fills per empty square (under 1.20 is tough). Then checks, region by region, whether the grid can be filled, and names a region with no fill and the answers that block it. `--why` explains each trouble area and, when the grid has no fill, names the black squares that add the most room. Black squares set the regions, not letters, so they stay put while you fill. |
| `puz blocks PUZZLE [--region N] [--limit 3] [--verify 3] [--seconds S]` | Black squares that give a stuck grid more room. Tries every legal place for a black square and its symmetric partner (no 1- or 2-letter answers, every square in two answers, the grid in one piece) and ranks them by the room after. Shows each region's room before and after, the change in answers and the new 3-letter answers. The best `--verify` get the fill check. Writes nothing: add one with `puz block`. |
| `puz viable PUZZLE SLOT [--limit N] [--fills]` | Which words in an answer can be part of a full fill. |
| `puz find-spot PUZZLE WORD` | Every answer a word fits, and whether the grid still fills with it there. |
| `puz candidates PUZZLE SLOT [--limit N]` | Words that fit an answer (41a, 17d or 5,7,across). |
| `puz forced PUZZLE [--write [SLOT\|x,y]]` | Letters and words with only one choice left. |
| `puz suggest-blocks PUZZLE [--apply N] [--max-pairs N] [--add-only] [--remove-only] [--max-removals N]` | Black squares to add or remove. A stuck grid: the fewest black squares that make it fill (one symmetric pair, then two, then three). Any grid: the black squares it can lose and still fill, cheater squares first. `--apply N` adds or removes every square of suggestion N. `--json` gives each suggestion's `kind` (`add` or `remove`), `squares`, `status`, `cheater`, and the flexibility before and after. |
| `puz pattern PUZZLE [--blocks N] [--entry x,y,across=WORD] [--write [N]]` | Build black-square patterns around the answers and rank the ones that fill. |
| `puz trim-blocks PUZZLE --to N [--write]` | Remove black squares in symmetric pairs while the grid still fills. |
| `puz crosswordese PUZZLE` (or `--list`) | Answers you see mostly in crosswords (ETUI, ERNE). |
| `puz green-paint PUZZLE` | Multiword answers that may not be a real phrase (GREENPAINT). |
| `puz collisions [PATH ...] [--recursive]` | Answers that repeat across puzzle files or folders. |
| `puz words [ban\|like\|forget\|check WORD ...]` | Your banned words (never in new fill) and liked words (always allowed). Kept in `words.json` beside your profile. |

### Choosing an engine

```sh
puz autofill puzzle.json --engine swords
puz autofill puzzle.json --engine orca
puz autofill puzzle.json --engine ingrid
```

All three engines run locally in the same executable. They use the active word lists, preserve supplied letters, respect banned words and accept `--seconds`, `--min-score`, `--max-shared-substring`, `--write` and `--json`. Omit `--write` for a preview. For an Across Lite `.puz`, edits go to a new `.ipuz` beside the original.

- [Swords Fill](../swords-fill) is the default. It can improve weak answers after the first fill, relax score limits and suggest block changes.
- [Orca](https://github.com/rainjacket/orca-solver/tree/7ae0dd324b3d351f3ebb297db312e4757c3f668e) by John Hawksley searches by letter. Entries must have at least three letters.
- [Ingrid Core](https://crates.io/crates/ingrid_core/2.0.0) by Ryan Fitzgerald searches by word. Selecting Ingrid uses the upstream library.

Orca and Ingrid run a single search and return the first fill at the requested minimum score (default 50). Use `--min-score 40` to allow lower scores. Only Swords uses `--relax-to` and tests block changes. Use Swords for grids with bars or rebus cells. The JSON result names the selected engine. A timeout leaves the puzzle unchanged.

### The word list

puz has no word list built in. The fill commands use [Spread the Word(list)](https://www.spreadthewordlist.com) by Brooke Husic and Enrique Henestroza Anguiano, downloaded straight from its site (about 4 MB). It is licensed [CC BY-NC-SA 4.0](https://creativecommons.org/licenses/by-nc-sa/4.0/): free for non-commercial use, with credit.

- The install script asks: "Install the Spread the Wordlist word list (about 4 MB download, CC BY-NC-SA)? [Y/n]". So does `puz update` when no list is installed. Each asks only at a terminal; otherwise it says how to install the list later.
- A fill command that finds no list asks the same question at a terminal. If you say no, or there is no terminal, it stops with: "Choose a word list with `puz lists install` or add your own with `puz lists add FILE`." Add `--yes` (`-y`) to download without asking.
- `puz wordlist install` downloads it (asking for it by name is the yes). `puz wordlist update` downloads it again. `puz wordlist status [--json]` shows the file, size, number of entries and download date. `puz wordlist remove` deletes it.
- `puz wordlist use FILE` uses your own list (one `word;score` per line, score 0 to 100) in place of the download. puz reads the file where it is. `puz wordlist remove` goes back to the download.
- The list lives in the puz data folder: `$PUZ_DATA_DIR`, else `$XDG_DATA_HOME/puz`, else `~/.local/share/puz` (`%LOCALAPPDATA%\puz` on Windows).

### More word lists

Run `puz lists install` to choose downloads. Type numbers such as `1 3`, names, or `all`. Press Enter to cancel. Each download comes directly from its publisher. New lists start enabled. Installing again leaves existing lists and their settings alone.

Run `puz lists` to manage the lists. Type a number to turn a list on or off, or choose an action to install, import, update, inspect a score or remove a copy. Press Enter when you’re done.

```sh
puz lists install spreadtheword   # Spread the Word(list)
puz lists install nediger kugelman
puz lists install all             # all three
puz lists update                  # refresh all installed downloads, including disabled ones
puz lists update nediger          # refresh just one
```

Updates preserve on/off settings and leave imported files alone. If you already use a custom main file, Spread installs alongside it. In scripts and with `--json`, `puz lists` reports installed lists and `puz lists install` shows the catalog without downloading anything. Pass a name or `all` to download without a prompt.

```sh
puz lists --json                   # names, on/off settings, answer counts, scales and credits
puz lists add theme-words.txt      # import a file again to pick up changes
puz lists disable 2                # by number or name; enable turns it back on
puz lists why etui "I can't tell you"   # where a word's score comes from
puz lists remove 2                 # delete puz's copy
```

```text
$ puz lists add theme-words.txt
Added theme-words: 1,204 answers, on.
Scale: 0-60, because it has no scores, so each answer counts as 50 (fine).
  Another scale: puz lists add theme-words.txt --scale 0-100 (or nediger, grawlix)
```

- **Formats.** One answer per line: `oreo;50`, `oreo;50;a note` (the note shows in `why`), `oreo<TAB>50`, `oreo,50`, or just `oreo` (counts as 50). Answers may hold letters, spaces, hyphens and apostrophes; puz says how many lines it left out.
- **Scale.** Lists score words in different ways, so puz maps each list onto one scale (Spread the Word(list)'s: 50 is fine, 55 the top, under 50 weak). It works out the scale from the file and says what it chose: `0-60` (scores already like Spread the Word(list)'s, or no scores), `0-100` (50 is fine), `nediger` or `grawlix`. Change it with `--scale`, which also takes rules such as `99=55,51@7+=50,51=45` (`RAW[-RAW][@LEN[-LEN|+]]=SCORE`, first match wins). puz keeps a scale you chose when you add the file again.
- **Merge.** Your own words win: liked words get the top score (60), banned words never go in (`puz words`). Then each answer gets its best score among the lists that are on.
- **Storage.** puz keeps a copy of each list in `lists` in the puz data folder, with its details in `lists.json`, and saves the merged view, so the next fill reads one file. `--name`, `--author` and `--license` set the name and credit.

List sources and scoring:

- [Nediger](https://codeberg.org/bewilderingly/Nediger-list) by Will Nediger (bewilderingly, MIT). 99 is 55; 51 is 50 from 7 letters and 45 under that; 25 is 40; 49 (racy) is 10.
- [Kugelman](https://github.com/jkugelman/wordlist#contents--licensing) by John Kugelman (MIT). This download uses the Grawlix score scale.
- [Grawlix](https://github.com/jkugelman/grawlix)'s merged export, on its 0-60 scale. It mixes lists under different licenses, some noncommercial, so keep it for personal use.

Rescoring each list onto one scale and merging them is an idea from Grawlix by John Kugelman (MIT); no Grawlix code is used.


## Puzzle files

`puz` saves puzzles as [ipuz](http://ipuz.org), the open JSON crossword standard, so the files open in other crossword apps. What ipuz has no field for (emoji on squares, the ending, locks, share links, and clues keyed by answer) goes in two extension fields, `cx.swords:puzzle` and `cx.swords:clues`. `puz` reads ipuz files from other apps, with or without these fields.

Older files in the puz JSON below still read. A file changes to ipuz on its next save and keeps its name. Before it saves, `puz` turns the puzzle into ipuz and back and checks that nothing changed; if anything would change, it saves the older JSON and prints a note. On that first change it keeps a copy of the old file beside it, as `.NAME.before-ipuz`.

Every command also reads an Across Lite `.puz` file, but `puz` never changes one: a `.puz` can't hold pictures, notes or animations. A command that edits a `.puz` saves the result to `NAME.ipuz` beside it (`NAME-2.ipuz` and so on when that file exists) and says so on stderr. Edit the `.ipuz` from then on.

The fields, as `puz` reads them in memory and as the older JSON stores them:

```json
{
  "title": "Corner to Fill",
  "symmetry": "rotational",
  "grid": ["ALP##MOORS#BASS", "..."],
  "clues": { "ALP": "Swiss peak" }
}
```

- `#` is a black square, `.` is an empty square, letters are fill.
- Clues are keyed by answer (`ALP`; a rebus square is spelled out, so `[STAR]FISH` is `STARFISH`). A clue follows its word: move the word and the clue moves with it. Change the letters and the clue hides, but stays in the file and comes back with the word. The same answer twice in a grid shows the same clue.
- A clue may use italics: wrap the text in `<i>…</i>` (`puz clue my-puzzle.json 17a "<i>Jaws</i> setting"`). This is the markup other crossword tools use. Other tags are dropped. `puz clues --json` returns the text with its tags. `.jpz` keeps the italics, the PDF prints them, and `.puz` (which has no text styles) gets plain text.
- An answer with an empty square has no answer yet, so its clue is keyed by slot start square and direction (`x,y,across`). When the answer is complete, the clue moves to the answer key.
- Older files keyed every clue by slot. Loading one moves each clue of a complete answer to its answer key. If that answer already has a different clue, the slot-keyed clue stays, so no text is lost.
- Other fields: `author`, `copyright`, `notes`, `target` (the paper whose rules `puz stats` checks), `locked` (locked squares) and `ending` (see [Endings](#endings)).
- Optional fields hold rebus squares, circles, shading, colors, gaps, walls and sprites. See the next section.
- A file may also hold `finished`, `published`, `meta`, `submission` and `swords`. `puz` does not use them. It keeps them as they are, so an edit never loses them.

### Rebus, circles, shading, colors, gaps, walls and sprites

A puzzle file can hold these optional fields. Each one is left out when empty, so older files load unchanged. A square is `x,y`: column, then row, from `0,0` at the top left.

```json
{
  "rebus":   { "3,4": "STAR" },
  "circles": ["3,4", "5,0"],
  "shaded":  ["3,4"],
  "colors":  { "6,6": "yellow" },
  "absent":  ["0,0", "14,14"],
  "bars":    { "3,4": ["bottom", "right"] },
  "sprites": { "0,6": { "emoji": "⭐" }, "2,2": { "src": "data:image/png;base64,...", "alt": "star" } }
}
```

- **Rebus:** 2 or more letters A-Z in one square. The grid holds the first letter, so a tool that doesn't know rebuses still sees a sensible grid. Patterns in `puz show` print the square as `[STAR]`.
- **Circles and shading:** visual only.
- **Colors:** red, orange, yellow, green, blue, purple or pink. Visual only. A color replaces grey shading on that square.
- **Gaps (`absent`):** squares left out of the grid, so the grid can have any shape. A gap is `#` in `grid`, so numbering and tools that don't know the field see a black square. Drawings leave it empty.
- **Walls (`bars`):** a wall on the `right` or `bottom` edge of a square. The `puz wall` command stores a left or top wall on the neighbor. A wall ends an answer like a black square does, and numbering follows. A run of one square is not an answer, so barred grids may have unchecked squares.
- **Sprites:** a picture on a square: exactly one of `emoji` or `src` (a `data:image/...` URI, up to 300 KB). Sprites may sit on black squares.

Edits drop marks that no longer make sense: a rebus on a black or empty square or whose first letter changed, a circle on a black square, and a wall next to a black square. Shading and sprites stay on black squares.

## Endings

A puzzle can have its own ending: the celebration a solver sees on the solving page when the grid is right. After it, the solving page shows its own "Solved!" popup.

```
puz ending PUZZLE --note "That one was on the house." --effects "confetti rain" --emoji "🍺 🍻" --highlight "0,0 1,1 2,2"
puz ending PUZZLE            # show it
puz ending PUZZLE --clear    # remove the ending
```

- Effects: `confetti` (colored paper falls), `rain` (the emoji fall), `burst` (the emoji fly out of the grid), `wave` (the squares flash in a wave). They play together.
- `--highlight` lights up squares (`x,y`, from `0,0` at the top left): a hidden word or a shape.
- The ending is the `ending` field of the puzzle file. It is data, never code: a solving page plays the effects it knows and skips the rest. `.jpz` and `.puz` exports leave it out.
- Solvers who ask their device for less motion get the popup without the effects.
- `--note` is one short line under the solve time in the popup, up to 140 characters.
- `message` and `link` from older files are kept in the file. Solving pages do not show the link, and show `message` only when there is no note.
- `puz guide ending` prints a longer how-to.

### Scenes

A scene is a custom reveal for one puzzle. It is a list of steps that play over the grid right after the solve: squares change color, letters change, a line is drawn, a picture or a caption appears. The last state stays on the grid, so a solver who comes back later still sees it.

Each of these commands adds one step. Steps play in the order you add them.

```
puz ending PUZZLE --paint "0,0 1,1 2,2" yellow --stagger 0.1    # recolor squares, one after another
puz ending PUZZLE --paint "0,1 1,1 2,1" pink --stagger 0.08 --enter sweep # each square fills from its left edge
puz ending PUZZLE --write "0,0 1,1 2,2" SUN                     # change what squares show
puz ending PUZZLE --line "0,0 2,2 4,0" blue --for 1.5           # draw a line through square middles
puz ending PUZZLE --image sun.svg --over "5,5,4,4" --enter grow # a picture over a rectangle of squares
puz ending PUZZLE --caption "Here comes the sun"                # a caption below the grid
puz ending PUZZLE --play confetti                               # one effect, at this point
puz ending PUZZLE --erase "1 2"                                 # remove what steps 1 and 2 drew ("all" for everything)
puz ending PUZZLE                                               # list the steps, with numbers and start times
puz ending PUZZLE --json --no-images                            # the ending as JSON, without the picture data
puz ending PUZZLE --scene scene.json                            # replace the scene from a file ("-" reads stdin)
puz ending PUZZLE --scene-remove 3                              # remove step 3
puz ending PUZZLE --scene-clear                                 # remove the scene
```

- Squares are `x,y` from `0,0` at the top left. A step may paint or write on black squares and left-out squares too.
- Timing: `--at SECONDS` says when the new step starts, counted from the solve. Left out, the step starts when the step before it ends. `--for SECONDS` says how long the change takes (0.6 by default). `--stagger SECONDS` makes the squares of a paint or write step change one after another.
- Colors: red, orange, yellow, green, blue, purple, pink, or hex (`#1e9e4a`, `#1e9e4a80`).
- `--write` takes one character for each square (`SUN`; a space empties a square), or one word for each square (`"STAR MOON"`).
- A line point is the middle of a square. `2.5,0` is on the border between squares 2 and 3. `--width` is in squares (0.12 by default). `--closed` joins the last point to the first.
- `--image` takes a png, jpg, gif, webp or svg file and embeds it in the puzzle file. `--over` is `grid` or a rectangle of squares `x,y,w,h` (fractions are fine). `--fit` is contain, cover or stretch. `--opacity` is 0 to 1. `--enter` is fade, grow or none.
- For anything the steps cannot do, draw it as an SVG picture and place it over the grid. An SVG may animate itself. It cannot run scripts or load other files.
- `--caption` goes below the grid. With `--over grid` or `--over "x,y,w,h"` it goes over the grid (`--size` in squares, `--color`).
- The solver sees the scene first, then the message. A tap on the grid skips to the end. "Replay" plays it again.
- Solvers who ask for less motion see the last state at once.
- Limits: 40 steps; every step ends within 60 seconds; 2,000 squares or points in a step; 200 characters in a caption; 750 KB of pictures in one scene (750,000 bytes of image data, all pictures together).

In the puzzle file a scene is `ending.scene`, a list of steps. Each step has a `kind`, may have `at` and `for`, and has the fields of its kind:

| `kind` | Fields |
| --- | --- |
| `paint` | `squares`, `color`, `stagger`, `enter` (`fade`, `sweep` or `none`) |
| `write` | `squares`, `text` (one string, or a list with a string for each square), `stagger` |
| `line` | `through` (points), `color`, `width`, `closed` |
| `image` | `src` (a `data:image/...;base64,` URL), `over` (`"grid"` or `{"x": 5, "y": 5, "w": 4, "h": 4}`), `fit`, `opacity`, `enter` |
| `text` | `text`, `over` (`"below"`, `"grid"` or a rectangle), `size`, `color` |
| `clear` | `steps` (step numbers, from 1; left out means all) |
| `effect` | `effect` (no `for`) |

`puz` refuses a step kind or a field it does not know, and names the step. The solving page skips a step it does not understand.

## Stats and paper rules

`puz stats PUZZLE` reports:

1. Size, answers (across, down, total), black squares (count and %), average answer length, and answers by length.
2. 3-letter answers, the longest answers, and 2-letter answers.
3. Unchecked squares: white squares in fewer than two answers. Barred grids have them on purpose; only the rule checks judge them.
4. Interlock: whether answers link every white square, and how many parts there are if not.
5. The symmetry the black squares and walls have (rotational, mirror left/right, mirror up/down), and whether it meets the `symmetry` setting.
6. Cheater squares: black squares that don't change the answer count.
7. Fill progress: filled squares, complete answers and clued answers.

It then checks the grid against a paper's rules. Each check passes, warns or fails.

| Rules | Size | Max answers | Notes |
|---|---|---|---|
| `nyt-daily` | 15x15 | 78 themed, 72 themeless | 3+ letters, every square checked, all-over interlock, rotational symmetry (mirror warns), black squares about 1/6 at most (warns). |
| `nyt-sunday` | 21x21 | 140 | Same as the daily. |
| `nyt-mini` | 5x5 | none | Light: short answers and unchecked squares only warn. No symmetry check. |
| `lat-daily` | 15x15 | 78 themed, 72 themeless | Under 43 black squares preferred (warns). |
| `wsj-daily` | 15x15 | 78 | Standard American rules. |
| `basic` | any | none | 3+ letters, interlock, symmetric. |

`auto` (the default) uses the puzzle's `target` (`puz set PUZZLE --target lat-daily`), or picks from the grid size: 5x5 Mini, 15x15 NYT daily, 21x21 NYT Sunday, any other size `basic`. These presets are common guidelines from constructor guides, not the papers' own spec sheets. Check the paper's current spec sheet before you submit.

## Export

`puz export PUZZLE --format FORMAT` writes the puzzle in another format. Without `-o FILE`, the file goes in the current folder under the puzzle's file name. A puzzle with no author takes your name from `puz profile`.

| Format | What it is | Keeps | Leaves out (with a warning) |
|---|---|---|---|
| `ipuz` (the default) | the open standard, with the extension fields | everything | |
| `jpz` | Amuse Labs / PuzzleMe. No linked words; Amuse Labs rejects them. | rebus (multi-letter `solution`), circles (`background-shape="circle"`), shading and colors (`background-color`), walls (`left-bar` / `top-bar` on the next square), gaps (`type="void"`), clue italics (`<i>`) | sprites |
| `puz` | Across Lite | rebus (`GRBS` / `RTBL`), circles (`GEXT`). `puz import` reads both. | shading, walls, sprites, clue italics (clues become plain text). Across Lite numbers the grid without walls, so clues may not line up. |
| `json` | the older puz JSON | everything | |
| `png` | the grid | everything: grey shading, colors, circles, thick walls, rebus letters in a smaller font (answer key only), sprites | |
| `pdf` | one printable page: title, grid and clues | the same as `png`, and clue italics | |

- `png` and `pdf` are blank unless you add `--answers` (an answer key).
- `--scale` sets the PNG size (default 2 = 80 pixels per square).

### The NYT submission PDF

```sh
puz export PUZZLE --format nyt [--blank-grid] [-o FILE|FOLDER]
```

This writes the PDF the NYT asks constructors to send:

1. Page 1: your details and the filled grid.
2. Then the clues, double-spaced, with each answer in a column on the right.

- `--blank-grid` adds a page with the blank, numbered grid after the filled grid.
- Your details come from `puz profile`. At a terminal, `puz` asks for any that are missing. In a script, give them with `--name`, `--address`, `--city` and `--email`; those apply to this run only.
- The file name is LastName_PuzzleTitle.pdf, as the NYT asks. `-o` takes a file, or a folder to put it in. At a terminal, with no file name given, `puz` asks you to confirm the name.
- To change the look: `--font standard|serif|sans`, `--header-size PT`, `--clue-size PT`, `--word-count`, `--page-numbers`, `--inksaver` (light grey black squares) and `--shade-circles`. These go only with `--format nyt`.

Check the paper's current spec sheet before you submit.

### Your details

`puz profile` holds your details as a constructor: name, street address, city line and email.

```sh
puz profile                                  # show them
puz profile --name "Your Name" --address "1 Main St" --city "Town, ST 00000" --email you@example.com
puz profile --co-name "Their Name" --co-email them@example.com   # a co-constructor
puz profile --no-co                          # remove the co-constructor
```

- The name is the author of new puzzles and of exports with no author.
- All four go at the top of page 1 of a submission PDF. A co-constructor's block goes to the right of yours.
- They are kept in one file. `puz` picks it in this order:
  1. `$PUZ_PROFILE`
  2. `profile.json` in `$PUZ_CONFIG_DIR`
  3. `profile.json` in `$XDG_CONFIG_HOME/puz`
  4. `~/.config/puz/profile.json`

## Publish on Swords

`puz publish` puts a finished puzzle on a Swords solving site and prints a link to share. Anyone with the link can solve it in a browser.

```sh
puz publish my-puzzle.json             # publish, or update the same link
puz publish my-puzzle.json --pin 4821  # solvers need the PIN to open it
puz swords status my-puzzle.json       # is it on Swords? is the published copy out of date?
puz swords list                        # every puzzle you published, with stats
puz swords protect my-puzzle.json       # no one can delete it until you run: puz swords unprotect
puz swords links my-puzzle.json --add Sam  # a link for one person, so you see their solve
puz swords unpublish my-puzzle.json --yes
puz swords --help                      # every swords command
```

- The puzzle needs a full grid and a clue for every answer.
- A protected puzzle cannot be taken down: `unpublish` fails with the site's message until you run `puz swords unprotect`. Updates, old versions and the PIN still work.
- The link is saved in the puzzle file (`swords`). Publish again to update the same link, even after you rename or move the file. `--new` makes a second link.
- The key that owns each puzzle stays on your computer, in `~/.config/swords/puzzles.json` (`$SWORDS_HOME` moves the folder). It is never written to the puzzle file.
- `puz swords links PUZZLE` lists your links for people, with how each solve went. `--add NAME` makes one: the puzzle's link plus `?s=CODE`. `--remove NAME|CODE` deletes one. Only you see the names. The solve page takes the code out of the address bar, so a link the person passes on is the plain one. Your owner page shows each person's solve under Solving.
- PUZZLE may also be a `.puz`, `.jpz` or `.ipuz` file. Its link is found by the file's path.
- A puzzle with no author takes your name (`puz setup` or `puz profile --name`).
- `puz swords login EMAIL` keeps your puzzles with your email, so you can manage them from any device.
- The site is `--site`, else `$SWORDS_SITE`, else the one set with `puz swords site URL`, else the one puz was built for.
- In an AI agent's run (`$PUZ_SCRATCH` is set), `puz publish`, `puz swords pin`, `puz swords protect`, `puz swords unprotect`, `puz swords unpublish` and `puz swords links --add|--remove` need `--confirmed`, which the agent adds only after you say yes. Sign-in and account commands do not run there at all.

The Swords code is the `swords-client` library in `crates/swords`.

## Source layout

- `crates/puz-core`: the library. The puzzle file model and everything that works on one puzzle file: edits, scenes, `.jpz` and `.puz`, export, stats, PNG and PDF, the profile and the built-in guides.
- `crates/swords-fill`: the fill engine library: word lists, checks, fill, autofill, black-square patterns and word quality. No disk or network, so it also builds for WebAssembly. It has no word list built in (the `bundled-wordlist` feature builds in a file named by `PUZ_FILL_WORDLIST` at build time). Its tests that need a list skip unless `PUZ_FILL_WORDLIST` names one.
- `vendor/ingrid_core`: the search under the fill engine, [ingrid_core](https://github.com/rf-/ingrid_core) by Ryan Fitzgerald (MIT), without its built-in word list.
- `crates/swords-fill/src/letters.rs`: a second fill search that autofill runs beside Ingrid's. It branches on one letter at a time. Our own code, on ideas from [Orca](https://rainjacket.github.io/orca-solver) by John Hawksley (MIT).
- `crates/puz`: the `puz` command. It parses input, calls `puz-core` and prints the result.
- `crates/swords` (package `swords-client`): the Swords library: the site calls, the keys, sign-in and setup.

## License

Licensed under either of [Apache License, Version 2.0](../../LICENSE-APACHE) or [MIT license](../../LICENSE-MIT), at your option.

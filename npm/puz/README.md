# puz

Make crossword puzzles from the command line. Publish them on [swords.cx](https://swords.cx) and get a link anyone can solve.

## Install

```sh
npm i -g {{name}} && puz setup && puz lists install
```

`puz setup` asks your name (the author of your puzzles) and, if you like, an email. `puz lists install` lets you choose Spread the Word(list), Nediger, Kugelman or all three. Use `puz lists` to manage them and `puz lists update` to refresh downloads.

With a word list installed, try a 5×5 in an empty folder.

```sh
puz new Puzzle --size 5x5
puz autofill puzzle.json --seconds 5
```

This previews a fill. Add `--write` to save the next one. You can also open an existing `.ipuz` or `.puz` file. For `.puz` input, edits go into a separate `.ipuz` file.

There are builds for macOS (Apple silicon and Intel), Linux (x64 and arm64) and Windows (x64). npm installs only the one for your computer, from a package like `{{name}}-darwin-arm64`. Nothing downloads at install time, and there is no install script.

## Swords Fill

The [Swords Fill engine](https://github.com/brianmuse/puz-cli/tree/main/crates/swords-fill) runs locally. Try `puz autofill puzzle.json` to preview a fill, `puz regions puzzle.json --why` to inspect the grid, or `puz lists` to manage additional word lists.

Swords is the default. Add `--engine orca` or `--engine ingrid` to get the first fill from [Orca or Ingrid Core](https://github.com/brianmuse/puz-cli/tree/main/crates/puz#choosing-an-engine). Both are included.

[Autofill paper](https://swords.cx/autofill) · [Benchmarks](https://swords.cx/benchmark)

## Update

```sh
npm i -g {{name}}@latest
```

`puz update` does not replace a puz that npm installed. It tells you to run the line above.

## Without npm

macOS and Linux:

```sh
curl -fsSL https://swords.cx/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://swords.cx/install.ps1 | iex
```

## More

- [The full guide](https://github.com/brianmuse/puz-cli/blob/main/crates/puz/README.md): every command.
- [Source code](https://github.com/brianmuse/puz-cli)

License: MIT OR Apache-2.0.

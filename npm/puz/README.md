# puz

Make crossword puzzles from the command line. Publish them on [swords.cx](https://swords.cx) and get a link anyone can solve.

## Run it

Run it once, with no install:

```sh
npx {{name}} --help
```

Install the `puz` command:

```sh
npm i -g {{name}}
puz setup
```

`puz setup` saves your name, the author of your puzzles.

There are builds for macOS (Apple silicon and Intel), Linux (x64 and arm64) and Windows (x64). npm installs only the one for your computer, from a package like `{{name}}-darwin-arm64`. Nothing downloads at install time, and there is no install script.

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

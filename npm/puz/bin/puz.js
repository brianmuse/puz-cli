#!/usr/bin/env node
// Runs the puz program from the platform package that npm installed for this computer
// (like @swords/puz-darwin-arm64). No dependencies, no downloads.
"use strict";

const { spawn } = require("child_process");
const path = require("path");

// The main package's own name, like "@swords/puz". The platform packages share it as a prefix.
const main = require("../package.json").name;

const platforms = {
  "darwin arm64": "darwin-arm64",
  "darwin x64": "darwin-x64",
  "linux arm64": "linux-arm64",
  "linux x64": "linux-x64",
  "win32 x64": "win32-x64",
};

const install = [
  "Or install puz without npm:",
  "  macOS and Linux:       curl -fsSL https://swords.cx/install.sh | sh",
  "  Windows (PowerShell):  irm https://swords.cx/install.ps1 | iex",
  "More: https://github.com/brianmuse/puz-cli#install",
].join("\n");

function fail(message) {
  process.stderr.write(`${message}\n\n${install}\n`);
  process.exit(1);
}

const platform = platforms[`${process.platform} ${process.arch}`];
if (!platform) {
  fail(`puz has no npm build for this computer (${process.platform} ${process.arch}).`);
}

const pkg = `${main}-${platform}`;
const exe = process.platform === "win32" ? "puz.exe" : "puz";
let file;
try {
  file = require.resolve(`${pkg}/bin/${exe}`);
} catch {
  fail(
    `Can't find ${pkg}, the part of ${main} that holds the puz program for this computer.\n` +
      `npm may have skipped it (for example with --no-optional or --omit=optional).\n` +
      `Install again with optional packages: npm i -g ${main}`
  );
}

const child = spawn(file, process.argv.slice(2), { stdio: "inherit", windowsHide: false });

// Pass signals on to puz, so stopping this launcher stops puz too.
const signals = ["SIGINT", "SIGTERM", "SIGHUP", "SIGQUIT"];
const forward = (sig) => {
  if (!child.killed) child.kill(sig);
};
for (const sig of signals) {
  try {
    process.on(sig, forward);
  } catch {
    // Some signals don't exist on Windows.
  }
}

child.on("error", (err) => {
  fail(`Can't run ${path.normalize(file)}: ${err.message}`);
});

child.on("exit", (code, signal) => {
  if (signal) {
    // End the same way puz ended, so the shell sees the same signal.
    for (const sig of signals) process.removeAllListeners(sig);
    process.kill(process.pid, signal);
    return;
  }
  process.exit(code ?? 1);
});

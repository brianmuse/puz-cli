#!/usr/bin/env node
// Build the npm packages for puz from the release programs. Plain Node, no dependencies.
//
//   node npm/build.mjs --bin-dir DIR [--out DIR] [--pack]
//   node npm/build.mjs --tag vX.Y.Z [--repo OWNER/NAME] [--out DIR] [--pack]
//
// --bin-dir   a folder with the release files (puz-macos-arm64, ..., puz-windows-x64.exe, SHA256SUMS)
// --tag       download the files of that GitHub Release with `gh release download` instead
// --out       where to write the packages (default: npm/out, which git ignores)
// --pack      also run `npm pack` in each package; the .tgz files land in OUT
// --only      build only these platforms, comma separated (like darwin-arm64), for local tests
//
// The version is the Cargo workspace version. The script stops when a tag, or the version that the
// program for this computer prints, disagrees with it.
//
// It writes one package per platform (SCOPE/puz-darwin-arm64, ...: package.json and the program
// only) and the main package SCOPE/puz (the launcher bin/puz.js and a README). Publish the
// platform packages first, then the main one; `npm publish` in each folder, in the order of
// OUT/publish-order.txt.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

// The npm scope. Change it here, and only here, to publish under another scope.
const SCOPE = "@swords-cx";

const MAIN = `${SCOPE}/puz`;
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "..");

// Release file -> npm platform. `os` and `cpu` are npm's names (process.platform, process.arch).
// The Linux programs are static musl builds, so they run on glibc and musl alike: no `libc` field.
const PLATFORMS = [
  { id: "darwin-arm64", file: "puz-macos-arm64", os: "darwin", cpu: "arm64", exe: "puz" },
  { id: "darwin-x64", file: "puz-macos-x64", os: "darwin", cpu: "x64", exe: "puz" },
  { id: "linux-arm64", file: "puz-linux-arm64", os: "linux", cpu: "arm64", exe: "puz" },
  { id: "linux-x64", file: "puz-linux-x64", os: "linux", cpu: "x64", exe: "puz" },
  { id: "win32-x64", file: "puz-windows-x64.exe", os: "win32", cpu: "x64", exe: "puz.exe" },
];

function die(message) {
  console.error(`npm/build.mjs: ${message}`);
  process.exit(1);
}

function parseArgs(argv) {
  const args = { repo: "brianmuse/puz-cli", out: path.join(here, "out"), pack: false };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const value = () => argv[++i] ?? die(`${a} needs a value`);
    if (a === "--bin-dir") args.binDir = path.resolve(value());
    else if (a === "--tag") args.tag = value();
    else if (a === "--repo") args.repo = value();
    else if (a === "--out") args.out = path.resolve(value());
    else if (a === "--only") args.only = value().split(",").map((s) => s.trim()).filter(Boolean);
    else if (a === "--pack") args.pack = true;
    else if (a === "-h" || a === "--help") {
      console.log(fs.readFileSync(fileURLToPath(import.meta.url), "utf8").split("\n").slice(1, 12).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
      process.exit(0);
    } else die(`unknown argument ${a}`);
  }
  if (!args.binDir === !args.tag) die("give one of --bin-dir DIR or --tag vX.Y.Z");
  return args;
}

/** The version in [workspace.package] of the top Cargo.toml. */
function cargoVersion() {
  const text = fs.readFileSync(path.join(root, "Cargo.toml"), "utf8");
  const section = text.split(/^\[workspace\.package\]\s*$/m)[1]?.split(/^\[/m)[0];
  const version = section?.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
  if (!version) die("can't find version in [workspace.package] of Cargo.toml");
  const puz = fs.readFileSync(path.join(root, "crates/puz/Cargo.toml"), "utf8");
  if (!/^version\.workspace\s*=\s*true/m.test(puz)) die("crates/puz/Cargo.toml must use version.workspace = true");
  return version;
}

function sha256(file) {
  return createHash("sha256").update(fs.readFileSync(file)).digest("hex");
}

/** Check each file against SHA256SUMS, when the folder has one. */
function checkSums(dir, platforms) {
  const sumsFile = path.join(dir, "SHA256SUMS");
  if (!fs.existsSync(sumsFile)) {
    console.warn("No SHA256SUMS in the folder: the files are not checked.");
    return;
  }
  const sums = new Map();
  for (const line of fs.readFileSync(sumsFile, "utf8").split("\n")) {
    const m = line.trim().match(/^([0-9a-fA-F]{64})\s+\*?(.+)$/);
    if (m) sums.set(m[2].trim(), m[1].toLowerCase());
  }
  for (const p of platforms) {
    const want = sums.get(p.file);
    if (!want) die(`SHA256SUMS does not list ${p.file}`);
    if (sha256(path.join(dir, p.file)) !== want) die(`${p.file} does not match SHA256SUMS`);
  }
}

/** The program for this computer, when it is one of the platforms: it must print `puz VERSION`. */
function checkHostVersion(dir, platforms, version) {
  const host = platforms.find((p) => p.os === process.platform && p.cpu === process.arch);
  if (!host) return;
  const file = path.join(dir, host.file);
  fs.chmodSync(file, 0o755);
  const said = execFileSync(file, ["--version"], { encoding: "utf8", env: { ...process.env, PUZ_NO_UPDATE_CHECK: "1" } }).trim();
  if (said !== `puz ${version}`) die(`${host.file} says "${said}", but Cargo.toml has version ${version}`);
  console.log(`${host.file} --version: ${said}`);
}

function writeJson(file, value) {
  fs.writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`);
}

function copyLicenses(dir) {
  for (const name of ["LICENSE-MIT", "LICENSE-APACHE"]) fs.copyFileSync(path.join(root, name), path.join(dir, name));
}

const common = (version) => ({
  version,
  license: "MIT OR Apache-2.0",
  homepage: "https://github.com/brianmuse/puz-cli#readme",
  repository: { type: "git", url: "git+https://github.com/brianmuse/puz-cli.git" },
  bugs: { url: "https://github.com/brianmuse/puz-cli/issues" },
});

function buildPlatform(p, binDir, out, version) {
  const name = `${MAIN}-${p.id}`;
  const dir = path.join(out, `puz-${p.id}`);
  fs.mkdirSync(path.join(dir, "bin"), { recursive: true });
  const exe = path.join(dir, "bin", p.exe);
  fs.copyFileSync(path.join(binDir, p.file), exe);
  fs.chmodSync(exe, 0o755);
  copyLicenses(dir);
  writeJson(path.join(dir, "package.json"), {
    name,
    ...common(version),
    description: `The puz program for ${p.os} ${p.cpu}. Install ${MAIN} instead.`,
    os: [p.os],
    cpu: [p.cpu],
    files: ["bin/", "LICENSE-MIT", "LICENSE-APACHE"],
    preferUnplugged: true,
  });
  fs.writeFileSync(path.join(dir, "README.md"), `# ${name}\n\nThe \`puz\` program for ${p.os} ${p.cpu}. Install [${MAIN}](https://www.npmjs.com/package/${MAIN}) instead: it picks this package for you.\n`);
  return { name, dir };
}

function buildMain(out, version) {
  const dir = path.join(out, "puz");
  fs.mkdirSync(path.join(dir, "bin"), { recursive: true });
  const launcher = path.join(dir, "bin", "puz.js");
  fs.copyFileSync(path.join(here, "puz", "bin", "puz.js"), launcher);
  fs.chmodSync(launcher, 0o755);
  const readme = fs.readFileSync(path.join(here, "puz", "README.md"), "utf8").replaceAll("{{name}}", MAIN);
  fs.writeFileSync(path.join(dir, "README.md"), readme);
  copyLicenses(dir);
  writeJson(path.join(dir, "package.json"), {
    name: MAIN,
    ...common(version),
    description: "puz: make crossword puzzles from the command line, and publish them on swords.cx",
    keywords: ["crossword", "puzzle", "cli", "puz", "jpz"],
    bin: { puz: "bin/puz.js" },
    files: ["bin/", "README.md", "LICENSE-MIT", "LICENSE-APACHE"],
    engines: { node: ">=16" },
    optionalDependencies: Object.fromEntries(PLATFORMS.map((p) => [`${MAIN}-${p.id}`, version])),
  });
  return { name: MAIN, dir };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const version = cargoVersion();
  if (args.tag && args.tag !== `v${version}`) die(`tag ${args.tag} does not match version ${version} in Cargo.toml`);

  const platforms = args.only ? PLATFORMS.filter((p) => args.only.includes(p.id)) : PLATFORMS;
  if (args.only) {
    const unknown = args.only.filter((id) => !PLATFORMS.some((p) => p.id === id));
    if (unknown.length) die(`unknown platform ${unknown.join(", ")}; known: ${PLATFORMS.map((p) => p.id).join(", ")}`);
  }

  let binDir = args.binDir;
  if (args.tag) {
    binDir = fs.mkdtempSync(path.join(os.tmpdir(), "puz-release-"));
    const patterns = [...platforms.map((p) => p.file), "SHA256SUMS"].flatMap((f) => ["--pattern", f]);
    execFileSync("gh", ["release", "download", args.tag, "--repo", args.repo, "--dir", binDir, ...patterns], { stdio: "inherit" });
  }
  for (const p of platforms) {
    if (!fs.existsSync(path.join(binDir, p.file))) die(`missing ${p.file} in ${binDir}`);
  }
  checkSums(binDir, platforms);
  checkHostVersion(binDir, platforms, version);

  fs.rmSync(args.out, { recursive: true, force: true });
  fs.mkdirSync(args.out, { recursive: true });
  const packages = [...platforms.map((p) => buildPlatform(p, binDir, args.out, version)), buildMain(args.out, version)];
  // Platform packages first, so the main package never points at a version that is not there yet.
  fs.writeFileSync(path.join(args.out, "publish-order.txt"), `${packages.map((p) => path.basename(p.dir)).join("\n")}\n`);

  if (args.pack) {
    for (const p of packages) {
      execFileSync("npm", ["pack", "--loglevel=warn", "--pack-destination", args.out], { cwd: p.dir, stdio: ["ignore", "ignore", "inherit"], shell: process.platform === "win32" });
    }
  }
  console.log(`Built ${packages.length} packages, version ${version}, in ${args.out}:`);
  for (const p of packages) console.log(`  ${p.name}  ${p.dir}`);
}

main();

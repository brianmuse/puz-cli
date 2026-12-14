//! Word lists on disk, and the merged view of them cached by content hash.
//!
//! Each list is kept as it came, in its own file (`<id>.txt`) in a lists folder the caller names,
//! with its details in `lists.json` there: name, author, license, source, version, score scale, on
//! or off. The caller may also give a base list (the list it already uses), which has no file
//! here. The merged view (`lists::merge`) is worked out from the lists that are on and saved in a
//! cache folder under a name made from the lists' content hashes, so a start with the same lists
//! reads one file. Adding a list again replaces only that list; the merged view is then worked out
//! again.
//!
//! The user's own liked and banned words are not stored here: the caller passes them to `why`.

use crate::lists::{self as core, ListIn, Mine, Parsed, GRAWLIX_CREDIT};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const LISTS_FILE: &str = "lists.json";
/// Change this when the merge changes, so old cached merges are not used.
const MERGE_VERSION: &str = "1";
/// Ids a list may not take: "mine" is the user's own words.
const TAKEN: &[&str] = &["mine"];

/// One list and its details.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// A short warning about its use, such as "not for hosting".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// How its scores map onto the common scale: a preset name or rules (`lists::rules_for`).
    pub scale: String,
    pub enabled: bool,
    /// The base list: the caller's own list, with no file here.
    #[serde(default)]
    pub builtin: bool,
    /// Answers in the list.
    #[serde(default)]
    pub entries: usize,
    /// Content hash of its file (FNV-1a 64, hex).
    #[serde(default)]
    pub hash: String,
    /// The file it was added from, so adding that file again replaces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The scale was chosen by hand (`--scale` or `--preset`), so adding the file again keeps it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub custom_scale: bool,
}

impl ListInfo {
    /// A list with no details yet, on, scored on the common scale.
    pub fn blank() -> ListInfo {
        ListInfo {
            id: String::new(),
            name: String::new(),
            author: None,
            license: None,
            url: None,
            version: None,
            note: None,
            scale: "same".into(),
            enabled: true,
            builtin: false,
            entries: 0,
            hash: String::new(),
            file: None,
            custom_scale: false,
        }
    }

    /// "Nediger, by bewilderingly (MIT)".
    pub fn credit(&self) -> String {
        let by = self.byline();
        if by.is_empty() {
            self.name.clone()
        } else if self.author.is_some() {
            format!("{}, by {by}", self.name)
        } else {
            format!("{} {by}", self.name)
        }
    }

    /// The credit without the name: "bewilderingly (MIT)".
    pub fn byline(&self) -> String {
        let mut s = self.author.clone().unwrap_or_default();
        if let Some(l) = &self.license {
            s += &format!("{}({l})", if s.is_empty() { "" } else { " " });
        }
        if let Some(n) = &self.note {
            s += &format!("{}{n}", if s.is_empty() { "" } else { ". " });
        }
        s
    }
}

/// Spread the Wordlist's details, for a caller whose base list is it.
pub fn stwl_info() -> ListInfo {
    ListInfo {
        id: "stwl".into(),
        name: "Spread the Wordlist".into(),
        author: Some("Brooke Husic and Enrique Henestroza Anguiano".into()),
        license: Some("CC BY-NC-SA 4.0".into()),
        url: Some("https://www.spreadthewordlist.com".into()),
        ..ListInfo::blank()
    }
}

/// Details for lists we know, so `lists add FILE --preset NAME` needs nothing else.
pub fn preset(name: &str) -> Option<ListInfo> {
    match name.to_ascii_lowercase().as_str() {
        "nediger" => Some(ListInfo {
            id: "nediger".into(),
            name: "Nediger".into(),
            author: Some("bewilderingly".into()),
            license: Some("MIT".into()),
            url: Some("https://codeberg.org/bewilderingly/Nediger-list".into()),
            scale: "nediger".into(),
            ..ListInfo::blank()
        }),
        "grawlix" => Some(ListInfo {
            id: "grawlix".into(),
            name: "Grawlix merged lists".into(),
            author: Some("John Kugelman and the lists' authors".into()),
            license: Some("mixed".into()),
            url: Some("https://github.com/jkugelman/grawlix".into()),
            note: Some("Mixed licenses, some noncommercial: personal use only".into()),
            scale: "grawlix".into(),
            ..ListInfo::blank()
        }),
        _ => None,
    }
}

/// The preset names, for messages.
pub const PRESET_NAMES: &str = "nediger, grawlix";

/// Biggest list file `add` takes. The largest lists we know are a few tens of MB.
pub const MAX_FILE_BYTES: u64 = 256 << 20;

/// A known list named in the file name or its `#` header lines.
fn known(stem: &str, header: &str) -> Option<&'static str> {
    let hay = format!("{stem}\n{header}").to_ascii_lowercase();
    ["nediger", "grawlix"].into_iter().find(|n| hay.contains(n))
}

/// FNV-1a, 64 bits: stable across builds and platforms.
pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// The caller's base list: its details and its text.
pub struct Base {
    pub info: ListInfo,
    pub text: Cow<'static, str>,
}

impl Base {
    /// A base list from its text. `info` gives the name and credit; the count and hash come from the text.
    pub fn new(info: ListInfo, text: Cow<'static, str>) -> Base {
        let info = ListInfo { builtin: true, entries: text.lines().count(), hash: format!("{:016x}", fnv(text.as_bytes())), ..info };
        Base { info, text }
    }
}

/// What `add` did.
#[derive(Debug, Clone)]
pub struct Added {
    pub info: ListInfo,
    /// It replaced a list that was there (same file or same id).
    pub replaced: bool,
    /// Why it has its scale: "its scores are Nediger's (25, 49, 51 and 99)".
    pub scale_why: String,
    /// Lines left out, and the first of them (line number, text).
    pub skipped: usize,
    pub first_skipped: Option<(usize, String)>,
}

impl Added {
    /// What to print after `add`, in a few lines. `file` is the path as the user wrote it.
    pub fn summary(&self, cmd: &str, file: &str) -> String {
        let i = &self.info;
        let mut out = format!(
            "{} {}: {} answers{}.\n",
            if self.replaced { "Replaced" } else { "Added" },
            i.name,
            thousands(i.entries),
            if i.enabled { ", on" } else { ", off" }
        );
        out += &format!("Scale: {}, because {}.\n", i.scale_label(), self.scale_why);
        let others: Vec<&str> = ["0-60", "0-100", "nediger", "grawlix"].into_iter().filter(|s| *s != i.scale_label()).collect();
        out += &format!("  Another scale: {cmd} add {} --scale {} (or {})\n", quote(file), others[0], others[1..].join(", "));
        if self.skipped > 0 {
            out += &format!("Left out {} line{} puz could not read", thousands(self.skipped), if self.skipped == 1 { "" } else { "s" });
            if let Some((n, t)) = &self.first_skipped {
                out += &format!(", such as line {n}: {t}");
            }
            out += ". Answers may hold only letters, spaces, hyphens and apostrophes.\n";
        }
        if let Some(n) = &i.note {
            out += &format!("Note: {n}.\n");
        }
        out
    }
}

/// A path for a command line: quoted when it holds a space.
fn quote(s: &str) -> String {
    if s.contains(char::is_whitespace) { format!("\"{s}\"") } else { s.to_string() }
}

/// 304410 as 304,410.
pub fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl ListInfo {
    /// The scale as shown: the preset's name, "0-60" for `same`, "0-100" for `wide`, or "rules".
    pub fn scale_label(&self) -> &str {
        match self.scale.as_str() {
            "same" => "0-60",
            "wide" => "0-100",
            s if crate::lists::PRESETS.iter().any(|(n, _)| *n == s) => s,
            _ => "rules",
        }
    }
}

/// What `add` takes. Fields left out come from the preset, then from the file name.
#[derive(Debug, Default, Clone)]
pub struct AddOptions {
    pub id: Option<String>,
    pub preset: Option<String>,
    pub name: Option<String>,
    pub author: Option<String>,
    pub license: Option<String>,
    pub url: Option<String>,
    pub version: Option<String>,
    pub scale: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    lists: Vec<ListInfo>,
}

/// The lists folder, the cache folder and the base list.
pub struct Store {
    pub dir: PathBuf,
    pub cache: PathBuf,
    pub base: Option<Base>,
    /// The command that lists them, for messages (`puz lists`).
    pub cmd: &'static str,
}

/// One list that has an answer, for `why`.
#[derive(Debug, Clone, Serialize)]
pub struct WhyList {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub raw: u16,
    pub score: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Where an answer comes from.
#[derive(Debug, Clone, Serialize)]
pub struct Why {
    pub answer: String,
    /// The answer as a list writes it ("I can't tell you"), when that is more than its letters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written: Option<String>,
    /// The first note a list has on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The user's own choice (liked or banned).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mine: Option<Mine>,
    /// Every list that has it, on or off.
    pub lists: Vec<WhyList>,
    /// Its score in the merged view (the merge rule over the lists that are on). None: not in fill.
    pub score: Option<u16>,
}

/// Parsed lists, kept for the run (a server asks for word sources often).
static PARSED: Mutex<Vec<(String, Arc<Parsed>)>> = Mutex::new(Vec::new());

/// A temp file name beside `file`, new on each call: the process id and a counter, so two
/// processes, or two threads of one, never write the same temp file.
fn tmp_name(file: &Path) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    file.with_extension(format!("tmp{}-{n}", std::process::id()))
}

fn write_atomic(file: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = tmp_name(file);
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, file).with_context(|| format!("writing {}", file.display()))?;
    Ok(())
}

fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

impl Store {
    fn list_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.txt"))
    }

    fn base_id(&self) -> Option<&str> {
        self.base.as_ref().map(|b| b.info.id.as_str())
    }

    /// Every list, the base list first.
    pub fn load(&self) -> Result<Vec<ListInfo>> {
        let file = self.dir.join(LISTS_FILE);
        let saved: Saved = match std::fs::read_to_string(&file) {
            Ok(t) => serde_json::from_str(&t).with_context(|| format!("{} is not valid JSON", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        let mut out = vec![];
        if let Some(b) = &self.base {
            let mut info = b.info.clone();
            if let Some(s) = saved.lists.iter().find(|l| l.id == info.id) {
                info.enabled = s.enabled;
            }
            out.push(info);
        }
        // A saved entry for a base list (`builtin`) is only its on/off switch.
        out.extend(saved.lists.into_iter().filter(|l| !l.builtin && Some(l.id.as_str()) != self.base_id()));
        Ok(out)
    }

    /// True when there is anything to merge: a list besides the base list is on.
    pub fn has_extra(&self) -> bool {
        self.load().map(|ls| ls.iter().any(|l| l.enabled && !l.builtin)).unwrap_or(false)
    }

    fn save(&self, lists: &[ListInfo]) -> Result<()> {
        std::fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))?;
        let saved = Saved {
            lists: lists
                .iter()
                .map(|l| if l.builtin { ListInfo { entries: 0, hash: String::new(), ..l.clone() } } else { l.clone() })
                .collect(),
        };
        write_atomic(&self.dir.join(LISTS_FILE), (serde_json::to_string_pretty(&saved)? + "\n").as_bytes())
    }

    /// Find a list by its number in `load` order (from 1), its id, its name (any case), or the
    /// start of its id or name when only one list matches.
    pub fn resolve(&self, lists: &[ListInfo], key: &str) -> Result<usize> {
        let k = key.trim();
        let low = k.to_ascii_lowercase();
        if let Ok(n) = k.parse::<usize>() {
            if (1..=lists.len()).contains(&n) {
                return Ok(n - 1);
            }
        }
        if let Some(i) = lists.iter().position(|l| l.id == k || l.name.eq_ignore_ascii_case(k)) {
            return Ok(i);
        }
        let hits: Vec<usize> = (0..lists.len())
            .filter(|&i| !low.is_empty() && (lists[i].id.starts_with(&low) || lists[i].name.to_ascii_lowercase().starts_with(&low)))
            .collect();
        if hits.len() == 1 {
            return Ok(hits[0]);
        }
        let names: Vec<String> = lists.iter().enumerate().map(|(i, l)| format!("{} {}", i + 1, l.name)).collect();
        if lists.is_empty() {
            bail!("there are no word lists yet. Add one with `{} add FILE`", self.cmd);
        }
        bail!("no list {k:?}. Give a number or a name: {}", names.join(", "))
    }

    /// Add a list from a file, or replace it: the same file added before, or the same id. The file
    /// is copied as it is. With no `--scale` or `--preset`, the scale and details come from the
    /// file: a known list by its name or header, else its scores (`lists::guess_scale`).
    pub fn add(&self, file: &Path, o: &AddOptions) -> Result<Added> {
        let shown = file.display();
        let meta = match std::fs::metadata(file) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("no file at {shown}"),
            Err(e) => return Err(e).with_context(|| format!("reading {shown}")),
        };
        if meta.is_dir() {
            bail!("{shown} is a folder. Give the word list file in it");
        }
        if meta.len() > MAX_FILE_BYTES {
            bail!("{shown} is {} MB, too big for a word list (the limit is {} MB)", meta.len() >> 20, MAX_FILE_BYTES >> 20);
        }
        let bytes = std::fs::read(file).with_context(|| format!("reading {shown}"))?;
        if bytes[..bytes.len().min(8192)].contains(&0) {
            bail!("{shown} is not a text file. A word list has one answer per line, like `oreo;50`");
        }
        let text = String::from_utf8_lossy(&bytes);
        let parsed = core::parse(&text);
        if parsed.entries.is_empty() {
            let mut msg = format!("{shown} has no answers puz can read");
            if let Some((n, t)) = &parsed.first_skipped {
                msg += &format!(" (line {n}: {t})");
            }
            bail!("{msg}. A word list has one answer per line, like `oreo;50` or just `oreo`");
        }
        if parsed.skipped > parsed.entries.len() {
            let (n, t) = parsed.first_skipped.clone().unwrap_or_default();
            bail!(
                "puz can read only {} of {} lines in {shown} (line {n}: {t}). Is it a word list? It needs one answer per line, like `oreo;50`",
                thousands(parsed.entries.len()),
                thousands(parsed.entries.len() + parsed.skipped)
            );
        }

        let path = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf()).display().to_string();
        let stem = file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let lists = self.load()?;
        // The list this replaces: the id asked for, else the same file added before.
        let asked_id = o.id.as_deref().or(o.name.as_deref()).map(slug);
        let old = match &asked_id {
            Some(id) => lists.iter().find(|l| !l.builtin && &l.id == id),
            None => lists.iter().find(|l| !l.builtin && l.file.as_deref() == Some(path.as_str())),
        }
        .cloned();

        // Details and scale: flags first, then the list this replaces, then a known list, then the scores.
        let (guess, guess_why) = core::guess_scale(&parsed);
        let mut details = ListInfo::blank();
        let scale_why: String;
        let mut custom = false;
        let scale = if let Some(sc) = &o.scale {
            custom = true;
            scale_why = "you chose it".into();
            core::canonical_scale(sc)
        } else if let Some(p) = &o.preset {
            details = preset(p).with_context(|| format!("no preset {p:?} (known: {PRESET_NAMES})"))?;
            custom = true;
            scale_why = format!("you chose --preset {p}");
            details.scale.clone()
        } else if let Some(l) = old.as_ref().filter(|l| l.custom_scale) {
            custom = true;
            scale_why = "you chose it before".into();
            l.scale.clone()
        } else if let Some(k) = known(&stem, &parsed.header) {
            details = preset(k).unwrap_or_else(ListInfo::blank);
            scale_why = format!("it looks like the {} list", details.name);
            details.scale.clone()
        } else {
            if guess == "nediger" || (guess == "grawlix" && parsed.notes * 2 > parsed.entries.len()) {
                details = preset(guess).unwrap_or_else(ListInfo::blank);
            }
            scale_why = guess_why.into();
            guess.to_string()
        };
        if let Some(sc) = &o.scale {
            core::rules_for(sc).with_context(|| format!("--scale {sc:?}: use 0-60, 0-100, {PRESET_NAMES}, or rules like 99=55,51=50"))?;
        }
        if let Some(l) = &old {
            // Adding again keeps what the user set by hand.
            details.name = l.name.clone();
            details.id = l.id.clone();
            details.author = details.author.or(l.author.clone());
            details.license = details.license.or(l.license.clone());
            details.url = details.url.or(l.url.clone());
            details.version = details.version.or(l.version.clone());
        }
        let name = o.name.clone().unwrap_or(if details.name.is_empty() { stem } else { details.name.clone() });
        let id = asked_id.unwrap_or_else(|| slug(if details.id.is_empty() { &name } else { &details.id }));
        if id.is_empty() {
            bail!("give the list a name with --name");
        }
        if TAKEN.contains(&id.as_str()) || Some(id.as_str()) == self.base_id() {
            bail!("the name {name:?} is taken: give another with --name");
        }
        if lists.iter().any(|l| l.id == id && l.file.is_none()) {
            bail!("{} is a download. Give your file a different name with --name.", name);
        }
        let replaced = lists.iter().any(|l| l.id == id);
        let info = ListInfo {
            id: id.clone(),
            name,
            author: o.author.clone().or(details.author),
            license: o.license.clone().or(details.license),
            url: o.url.clone().or(details.url),
            version: o.version.clone().or(details.version),
            note: details.note,
            scale,
            enabled: true,
            builtin: false,
            entries: parsed.entries.len(),
            hash: format!("{:016x}", fnv(&bytes)),
            file: Some(path),
            custom_scale: custom,
        };
        self.write_list(lists, &info, &bytes)?;
        Ok(Added { info, replaced, scale_why, skipped: parsed.skipped, first_skipped: parsed.first_skipped })
    }

    /// A catalog download has no source file on the user's computer. Never take over
    /// a file import with a matching name, even when its credit and URL match.
    pub fn install_download(&self, mut info: ListInfo, text: &str) -> Result<Added> {
        let id = &info.id;
        if id.is_empty() || *id != slug(id) || TAKEN.contains(&id.as_str()) || Some(id.as_str()) == self.base_id() {
            bail!("invalid download id {id:?}");
        }
        core::rules_for(&info.scale)?;
        let lists = self.load()?;
        let old = lists.iter().find(|l| l.id == *id);
        if let Some(previous) = old {
            if previous.file.is_some() || previous.builtin || previous.url != info.url {
                bail!("{} is already in use by another list", previous.name);
            }
            info.enabled = previous.enabled;
        }
        let parsed = core::parse(text);
        if parsed.scored < 1000 || parsed.skipped > parsed.entries.len() {
            bail!("{} did not return a valid scored word list", info.name);
        }
        info.file = None;
        info.builtin = false;
        info.entries = parsed.entries.len();
        info.hash = format!("{:016x}", fnv(text.as_bytes()));
        let replaced = old.is_some();
        self.write_list(lists, &info, text.as_bytes())?;
        Ok(Added { info, replaced, scale_why: "publisher's scale".into(), skipped: parsed.skipped, first_skipped: parsed.first_skipped })
    }

    fn write_list(&self, mut lists: Vec<ListInfo>, info: &ListInfo, bytes: &[u8]) -> Result<()> {
        std::fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))?;
        write_atomic(&self.list_file(&info.id), bytes)?;
        match lists.iter_mut().find(|l| l.id == info.id) {
            Some(l) => *l = info.clone(),
            None => lists.push(info.clone()),
        }
        self.save(&lists)
    }

    /// Turn a list on or off, found by number, id or name (`resolve`). At least one list stays on.
    /// Returns the list changed and every list.
    pub fn set_enabled(&self, key: &str, on: bool) -> Result<(ListInfo, Vec<ListInfo>)> {
        let mut lists = self.load()?;
        let i = self.resolve(&lists, key)?;
        lists[i].enabled = on;
        if !lists.iter().any(|l| l.enabled) {
            let name = &lists[i].name;
            match lists.iter().position(|l| l.id != lists[i].id) {
                Some(j) => bail!("{name} is the only list on. Turn another on first: `{} enable {}`", self.cmd, j + 1),
                None => bail!("{name} is your only list, so it stays on"),
            }
        }
        self.save(&lists)?;
        Ok((lists[i].clone(), lists))
    }

    /// Remove a list and its copy, found by number, id or name. The base list can only be turned
    /// off. Returns the list removed and the lists left.
    pub fn remove(&self, key: &str) -> Result<(ListInfo, Vec<ListInfo>)> {
        let mut lists = self.load()?;
        let i = self.resolve(&lists, key)?;
        let gone = lists.remove(i);
        if gone.builtin {
            bail!("{} is the main list. Turn it off with `{} disable {}`", gone.name, self.cmd, i + 1);
        }
        if !lists.is_empty() && !lists.iter().any(|l| l.enabled) {
            bail!("{} is the only list on. Turn another on first: `{} enable 1`", gone.name, self.cmd);
        }
        self.save(&lists)?;
        let _ = std::fs::remove_file(self.list_file(&gone.id));
        Ok((gone, lists))
    }

    fn parsed(&self, l: &ListInfo) -> Result<Arc<Parsed>> {
        let key = format!("{}:{}", l.id, l.hash);
        if let Some((_, p)) = PARSED.lock().unwrap().iter().find(|(k, _)| *k == key) {
            return Ok(p.clone());
        }
        let p = Arc::new(match (&self.base, l.builtin) {
            (Some(b), true) => core::parse(&b.text),
            _ => {
                let f = self.list_file(&l.id);
                let bytes = std::fs::read(&f).with_context(|| format!("reading {} (add the list again)", f.display()))?;
                core::parse(&String::from_utf8_lossy(&bytes))
            }
        });
        let mut cache = PARSED.lock().unwrap();
        cache.retain(|(k, _)| !k.starts_with(&format!("{}:", l.id)));
        cache.push((key, p.clone()));
        Ok(p)
    }

    /// The merged view's text for the lists that are on (`answer;score` lines), or None when only
    /// the base list is on (use it as it is). Read from the cache when the lists are the same.
    pub fn merged_text(&self, lists: &[ListInfo]) -> Result<Option<String>> {
        let on: Vec<&ListInfo> = lists.iter().filter(|l| l.enabled).collect();
        if on.is_empty() || (on.len() == 1 && on[0].builtin) {
            return Ok(None);
        }
        let mut key = MERGE_VERSION.to_string();
        for l in &on {
            key += &format!("|{}:{}:{}", l.id, l.hash, l.scale);
        }
        let file = self.cache.join(format!("merged-{:016x}.dict", fnv(key.as_bytes())));
        if let Ok(t) = std::fs::read_to_string(&file) {
            return Ok(Some(t));
        }
        let parsed: Vec<Arc<Parsed>> = on.iter().map(|l| self.parsed(l)).collect::<Result<_>>()?;
        let rules: Vec<Vec<core::Rule>> = on.iter().map(|l| core::rules_for(&l.scale)).collect::<Result<_>>()?;
        let ins: Vec<ListIn> = on.iter().zip(&parsed).zip(&rules).map(|((l, p), r)| ListIn { id: &l.id, list: p, rules: r }).collect();
        let text = core::merge(&ins);
        // A cache that can't be written only costs the next start a merge.
        if std::fs::create_dir_all(&self.cache).is_ok() {
            if let Ok(rd) = std::fs::read_dir(&self.cache) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().to_string();
                    if n.starts_with("merged-") && n.ends_with(".dict") {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
            let _ = write_atomic(&file, text.as_bytes());
        }
        Ok(Some(text))
    }

    /// Where each answer comes from: the user's choice (`mine`), and each list's own and rescored score.
    pub fn why(&self, answers: &[String], mine: &dyn Fn(&str) -> Option<Mine>) -> Result<Vec<Why>> {
        let lists = self.load()?;
        let parsed: Vec<Arc<Parsed>> = lists.iter().map(|l| self.parsed(l)).collect::<Result<_>>()?;
        let rules: Vec<Vec<core::Rule>> = lists.iter().map(|l| core::rules_for(&l.scale)).collect::<Result<_>>()?;
        let ins: Vec<ListIn> = lists.iter().zip(&parsed).zip(&rules).map(|((l, p), r)| ListIn { id: &l.id, list: p, rules: r }).collect();
        let by_id: HashMap<&str, &ListInfo> = lists.iter().map(|l| (l.id.as_str(), l)).collect();
        Ok(answers
            .iter()
            .map(|a| {
                let n: String = a.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_lowercase()).collect();
                let found = core::sources(&ins, &n);
                let m = mine(&n);
                let on: Vec<core::Source> = found.iter().filter(|s| by_id[s.list.as_str()].enabled).cloned().collect();
                Why {
                    answer: n.clone(),
                    written: found.iter().find_map(|s| s.written.clone()),
                    note: found.iter().find_map(|s| s.note.clone()),
                    mine: m,
                    score: core::merged_score(m, &on),
                    lists: found
                        .into_iter()
                        .map(|s| {
                            let l = by_id[s.list.as_str()];
                            WhyList { id: s.list, name: l.name.clone(), enabled: l.enabled, raw: s.raw, score: s.score, written: s.written, note: s.note }
                        })
                        .collect(),
                }
            })
            .collect())
    }
}

/// The lists, the counts of the user's own words and the credit, as JSON.
pub fn report(lists: &[ListInfo], liked: usize, banned: usize) -> serde_json::Value {
    serde_json::json!({ "lists": lists, "mine": { "liked": liked, "banned": banned }, "credit": GRAWLIX_CREDIT })
}

/// The lists as text: a numbered table, the user's own words, and how to change things. `mine` is
/// (liked, banned) and where they are kept ("puz words"); `cmd` is the command ("puz lists").
pub fn render(lists: &[ListInfo], mine: (usize, usize), mine_where: &str, cmd: &str) -> String {
    let mut out = String::new();
    if !lists.is_empty() {
        let w = lists.iter().map(|l| l.name.chars().count()).max().unwrap_or(0).max(4);
        let sw = lists.iter().map(|l| l.scale_label().len()).max().unwrap_or(0).max(5);
        out += &format!("  #  {:<3}  {:<w$}  {:>9}  {:<sw$}  Credit\n", "On", "List", "Answers", "Scale");
        for (i, l) in lists.iter().enumerate() {
            out += &format!(
                "{:>3}  {:<3}  {:<w$}  {:>9}  {:<sw$}  {}\n",
                i + 1,
                if l.enabled { "on" } else { "off" },
                l.name,
                thousands(l.entries),
                l.scale_label(),
                l.byline()
            )
            .trim_end()
            .to_string();
            out.push('\n');
        }
        out.push('\n');
    }
    if mine.0 + mine.1 > 0 {
        out += &format!("Your words come first: {} liked, {} banned ({mine_where}).\n", mine.0, mine.1);
    }
    let on = lists.iter().filter(|l| l.enabled).count();
    if on > 1 {
        out += "Fill gives each answer its best score among the lists that are on.\n";
    }
    out += &format!("Change: {cmd} add FILE, enable N, disable N, remove N, why WORD\n");
    if lists.iter().any(|l| !l.builtin) {
        out += GRAWLIX_CREDIT;
        out.push('\n');
    }
    out
}

/// A score in words: "55, great", "50, fine", "45, weak".
fn score_words(s: u16) -> String {
    let word = match s {
        55.. => "great",
        50..=54 => "fine",
        _ => "weak",
    };
    format!("{s}, {word}")
}

/// `lists why`, as text: a line per answer, then a line per list that has it.
///
/// ```text
/// ETUI: 45, weak
///   Spread the Wordlist  30
///   Nediger              51 -> 45
/// ```
pub fn render_why(rows: &[Why], uses: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    for w in rows {
        let head = w.written.clone().unwrap_or_else(|| w.answer.to_ascii_uppercase());
        let verdict = match (w.mine, w.score) {
            (Some(Mine::Banned), _) => "banned by you, so fill never uses it".to_string(),
            (Some(Mine::Liked), _) => format!("liked by you ({})", core::MAX_SCORE),
            (None, Some(s)) => score_words(s),
            (None, None) if w.lists.is_empty() => "in no list".to_string(),
            (None, None) => "in no list that is on".to_string(),
        };
        out += &format!("{head}: {verdict}\n");
        let nw = w.lists.iter().map(|l| l.name.chars().count()).max().unwrap_or(0);
        for l in &w.lists {
            let s = if l.raw == l.score { format!("{}", l.raw) } else { format!("{} -> {}", l.raw, l.score) };
            out += &format!("  {:<nw$}  {s}{}\n", l.name, if l.enabled { "" } else { " (off)" });
        }
        if let Some(n) = &w.note {
            out += &format!("  Note: {n}\n");
        }
        if let Some(u) = uses(&w.answer) {
            out += &format!("  {u}\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_temp_names_differ() {
        let f = Path::new("/x/lists.json");
        let names: std::collections::HashSet<PathBuf> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..4).map(|_| sc.spawn(|| (0..50).map(|_| tmp_name(f)).collect::<Vec<_>>())).collect();
            hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(names.len(), 200);
        assert!(names.iter().all(|n| n.parent() == f.parent()));
    }

    fn store(name: &str, base: Option<&'static str>) -> Store {
        let d = std::env::temp_dir().join(format!("puz-liststore-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        Store { dir: d.join("lists"), cache: d.join("cache"), base: base.map(|t| Base::new(stwl_info(), Cow::Borrowed(t))), cmd: "puz lists" }
    }

    #[test]
    fn download_updates_preserve_settings_and_local_files() {
        let s = store("downloads", Some("oreo;50\n"));
        let info = preset("nediger").unwrap();
        let mut text = String::new();
        for n in 0..1000 {
            let letters: String = [676, 26, 1].map(|div| (b'a' + ((n / div) % 26) as u8) as char).into_iter().collect();
            text.push_str(&format!("{letters};51\n"));
        }
        let first = s.install_download(info.clone(), &text).unwrap();
        assert!(!first.replaced && first.info.enabled && first.info.file.is_none());
        let local = s.dir.parent().unwrap().join("nediger.txt");
        std::fs::write(&local, "mine;51\n").unwrap();
        assert!(s.add(&local, &AddOptions::default()).is_err());
        assert!(s.merged_text(&s.load().unwrap()).unwrap().unwrap().contains("aaa;45"));
        s.set_enabled("nediger", false).unwrap();
        assert!(s.install_download(info.clone(), "<html>error</html>").is_err());
        assert_eq!(std::fs::read_to_string(s.list_file("nediger")).unwrap(), text);
        text.push_str("oreo;99\n");
        let updated = s.install_download(info.clone(), &text).unwrap();
        assert!(updated.replaced && !updated.info.enabled);
        assert_ne!(first.info.hash, updated.info.hash);
        let (_, lists) = s.set_enabled("nediger", true).unwrap();
        assert!(s.merged_text(&lists).unwrap().unwrap().contains("oreo;55"));
        s.remove("nediger").unwrap();
        s.add(&local, &AddOptions::default()).unwrap();
        assert!(s.install_download(info, &text).is_err());
        assert_eq!(std::fs::read_to_string(s.list_file("nediger")).unwrap(), "mine;51\n");
        std::fs::remove_dir_all(s.dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn add_enable_remove_and_merge_cache() {
        let s = store("a", Some("etui;30\noreo;50\n"));
        let src = s.dir.parent().unwrap().join("src.txt");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, "I can't tell you;99\netui;51\nracy word;49\n").unwrap();
        // Only the base list: no merged view.
        let lists = s.load().unwrap();
        assert_eq!(lists.len(), 1);
        assert!(s.merged_text(&lists).unwrap().is_none());
        assert!(!s.has_extra());

        let info = s.add(&src, &AddOptions { preset: Some("nediger".into()), ..Default::default() }).unwrap().info;
        assert_eq!((info.id.as_str(), info.entries, info.license.as_deref()), ("nediger", 3, Some("MIT")));
        assert_eq!(std::fs::read_to_string(s.list_file("nediger")).unwrap(), std::fs::read_to_string(&src).unwrap());
        let lists = s.load().unwrap();
        assert_eq!(lists.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), ["stwl", "nediger"]);
        assert!(s.has_extra());

        // Merged: the base list plus the new one, best score each, saved in the cache.
        let m = s.merged_text(&lists).unwrap().unwrap();
        assert_eq!(m, "etui;45\nicanttellyou;55\noreo;50\nracyword;10\n");
        assert_eq!(std::fs::read_dir(&s.cache).unwrap().count(), 1);
        assert_eq!(s.merged_text(&lists).unwrap().unwrap(), m);

        // Provenance: each list's own and rescored score; the user's choice wins.
        let why = s.why(&["ETUI".into(), "I can't tell you".into(), "zzz".into()], &|n| (n == "etui").then_some(Mine::Banned)).unwrap();
        assert_eq!(why[0].mine, Some(Mine::Banned));
        assert_eq!(why[0].score, None);
        assert_eq!(why[0].lists.iter().map(|l| (l.id.as_str(), l.raw, l.score)).collect::<Vec<_>>(), [("stwl", 30, 30), ("nediger", 51, 45)]);
        assert_eq!((why[1].written.as_deref(), why[1].score), (Some("I can't tell you"), Some(55)));
        assert!(why[2].lists.is_empty() && why[2].score.is_none());

        // Replacing the list: only it changes, and the merged view is new.
        std::fs::write(&src, "I can't tell you;99\nnew entry;99\n").unwrap();
        let info2 = s.add(&src, &AddOptions { preset: Some("nediger".into()), ..Default::default() }).unwrap().info;
        assert_ne!(info2.hash, info.hash);
        let lists = s.load().unwrap();
        assert_eq!(lists.len(), 2);
        let m2 = s.merged_text(&lists).unwrap().unwrap();
        assert!(m2.contains("newentry;55\n") && !m2.contains("racyword"));
        assert_eq!(std::fs::read_dir(&s.cache).unwrap().count(), 1);

        // Off and on; the last list on stays on.
        let (_, lists) = s.set_enabled("stwl", false).unwrap();
        assert_eq!(s.merged_text(&lists).unwrap().unwrap(), "icanttellyou;55\nnewentry;55\n");
        assert!(s.set_enabled("nediger", false).is_err());
        s.set_enabled("stwl", true).unwrap();
        assert!(s.remove("stwl").is_err());
        let (_, lists) = s.remove("nediger").unwrap();
        assert_eq!(lists.len(), 1);
        assert!(!s.list_file("nediger").exists());
        assert!(s.add(&src, &AddOptions { id: Some("stwl".into()), ..Default::default() }).is_err());
        assert!(s.add(&src, &AddOptions { id: Some("mine".into()), ..Default::default() }).is_err());
        assert!(s.add(&src, &AddOptions { scale: Some("51=99".into()), ..Default::default() }).is_err());
        let _ = std::fs::remove_dir_all(s.dir.parent().unwrap());
    }

    #[test]
    fn no_base_list() {
        let s = store("b", None);
        let src = s.dir.parent().unwrap().join("mine.txt");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, "Bonnie and Clyde;60;A 1967 film\n").unwrap();
        let info = s.add(&src, &AddOptions { preset: Some("grawlix".into()), ..Default::default() }).unwrap().info;
        assert!(info.note.is_some(), "the not-for-hosting warning comes with the preset");
        let lists = s.load().unwrap();
        assert_eq!(s.merged_text(&lists).unwrap().unwrap(), "bonnieandclyde;55\n");
        let why = s.why(&["bonnie and clyde".into()], &|_| None).unwrap();
        assert_eq!(why[0].note.as_deref(), Some("A 1967 film"));
        assert!(render_why(&why, &|_| None).contains("Note: A 1967 film"));
        // The only list: it can be removed.
        assert!(s.remove("grawlix").unwrap().1.is_empty());
        let _ = std::fs::remove_dir_all(s.dir.parent().unwrap());
    }

    fn write(s: &Store, name: &str, text: &str) -> PathBuf {
        let f = s.dir.parent().unwrap().join("src").join(name);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, text).unwrap();
        f
    }

    #[test]
    fn add_guesses_the_scale_and_details() {
        let s = store("guess", Some("etui;30\n"));
        // Nediger by its scores, whatever the file is called.
        let f = write(&s, "words.txt", "I can't tell you;99\netui;51\nesne;25\nracy;49\nzebra;51\n");
        let a = s.add(&f, &AddOptions::default()).unwrap();
        assert_eq!((a.info.id.as_str(), a.info.scale.as_str(), a.info.license.as_deref()), ("nediger", "nediger", Some("MIT")));
        assert!(!a.replaced && !a.info.custom_scale);
        assert!(a.summary("puz lists", "words.txt").contains("Scale: nediger, because its scores are Nediger's"));
        // The same file again replaces it.
        let a = s.add(&f, &AddOptions::default()).unwrap();
        assert!(a.replaced);
        assert_eq!(s.load().unwrap().len(), 2);
        // Grawlix by its name; plain words; a 0-100 list; tabs and commas.
        let f = write(&s, "grawlix-export.txt", "Bonnie and Clyde;60;A 1967 film\netui;0\n");
        let a = s.add(&f, &AddOptions::default()).unwrap();
        assert_eq!(a.info.scale, "grawlix");
        assert!(a.info.note.as_deref().unwrap().contains("personal use"));
        let f = write(&s, "My Theme Words.txt", "OREO\nhello, dolly\n");
        let a = s.add(&f, &AddOptions::default()).unwrap();
        assert_eq!((a.info.id.as_str(), a.info.name.as_str(), a.info.scale.as_str(), a.info.entries), ("my-theme-words", "My Theme Words", "same", 2));
        assert!(a.scale_why.contains("no scores"));
        let f = write(&s, "big.tsv", "apple\t90\nbanana\t50\ncherry\t20\n");
        let a = s.add(&f, &AddOptions::default()).unwrap();
        assert_eq!((a.info.scale.as_str(), a.info.scale_label()), ("wide", "0-100"));
        let f = write(&s, "c.csv", "apple,45\nbanana,55\n");
        assert_eq!(s.add(&f, &AddOptions::default()).unwrap().info.scale, "same");
        // A scale set by hand is kept when the file is added again.
        let a = s.add(&f, &AddOptions { scale: Some("0-100".into()), ..Default::default() }).unwrap();
        assert_eq!((a.info.scale.as_str(), a.info.custom_scale), ("wide", true));
        let a = s.add(&f, &AddOptions::default()).unwrap();
        assert_eq!((a.info.scale.as_str(), a.replaced), ("wide", true));
        // --name gives a new list from the same file.
        let a = s.add(&f, &AddOptions { name: Some("Fruit".into()), ..Default::default() }).unwrap();
        assert_eq!((a.info.id.as_str(), a.replaced), ("fruit", false));
        let _ = std::fs::remove_dir_all(s.dir.parent().unwrap());
    }

    #[test]
    fn add_errors_are_plain() {
        let s = store("errs", Some("etui;30\n"));
        let err = |f: &Path| format!("{:#}", s.add(f, &AddOptions::default()).unwrap_err());
        assert!(err(&s.dir.join("nope.txt")).starts_with("no file at"));
        let f = write(&s, "empty.txt", "\n# just a comment\n");
        assert!(err(&f).contains("has no answers"));
        let f = write(&s, "bad.txt", "3D;50\nR2D2;40\nok;50\n");
        assert!(err(&f).contains("only 1 of 3 lines"), "{}", err(&f));
        let f = write(&s, "bin.dat", "a\0b");
        assert!(err(&f).contains("not a text file"));
        assert!(err(s.dir.parent().unwrap()).contains("is a folder"));
        // Some lines left out: added, with the first one named.
        let f = write(&s, "some.txt", "oreo;50\netui;30\n3D printer;51\n");
        let a = s.add(&f, &AddOptions::default()).unwrap();
        assert_eq!((a.skipped, a.first_skipped.clone()), (1, Some((3, "3D printer;51".to_string()))));
        assert!(a.summary("puz lists", "some.txt").contains("such as line 3: 3D printer;51"));
        let _ = std::fs::remove_dir_all(s.dir.parent().unwrap());
    }

    #[test]
    fn resolve_by_number_name_or_start() {
        let s = store("resolve", Some("etui;30\n"));
        let f = write(&s, "Nediger.txt", "x;99\ny;51\n");
        s.add(&f, &AddOptions::default()).unwrap();
        let lists = s.load().unwrap();
        assert_eq!(s.resolve(&lists, "2").unwrap(), 1);
        assert_eq!(s.resolve(&lists, "nediger").unwrap(), 1);
        assert_eq!(s.resolve(&lists, "spread the wordlist").unwrap(), 0);
        assert_eq!(s.resolve(&lists, "Spread").unwrap(), 0);
        let e = format!("{:#}", s.resolve(&lists, "zzz").unwrap_err());
        assert!(e.contains("1 Spread the Wordlist, 2 Nediger"), "{e}");
        let (l, _) = s.set_enabled("1", false).unwrap();
        assert_eq!(l.id, "stwl");
        let e = format!("{:#}", s.set_enabled("2", false).unwrap_err());
        assert!(e.contains("only list on") && e.contains("enable 1"), "{e}");
        assert!(format!("{:#}", s.remove("1").unwrap_err()).contains("main list"));
        let table = render(&s.load().unwrap(), (2, 1), "puz words", "puz lists");
        assert!(table.contains("  1  off  Spread the Wordlist") && table.contains("  2  on   Nediger "), "{table}");
        assert!(table.contains("2 liked, 1 banned (puz words)"));
        let _ = std::fs::remove_dir_all(s.dir.parent().unwrap());
    }

    #[test]
    fn why_reads_well() {
        let s = store("why", Some("etui;30\n"));
        let f = write(&s, "n.txt", "etui;51\nI can't tell you;99\n");
        s.add(&f, &AddOptions { preset: Some("nediger".into()), ..Default::default() }).unwrap();
        let rows = s.why(&["etui".into(), "i cant tell you".into(), "qqq".into()], &|_| None).unwrap();
        let t = render_why(&rows, &|_| None);
        assert_eq!(
            t,
            "ETUI: 45, weak\n  Spread the Wordlist  30\n  Nediger              51 -> 45\nI can't tell you: 55, great\n  Nediger  99 -> 55\nQQQ: in no list\n"
        );
        let _ = std::fs::remove_dir_all(s.dir.parent().unwrap());
    }
}

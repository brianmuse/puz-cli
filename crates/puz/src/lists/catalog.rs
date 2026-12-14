//! Publisher downloads. Only these URLs are fetched. In particular, a local file's
//! name, scale and --url never opt it into automatic replacement.
use super::{ListInfo, Store, full, menu, print_lists, store, wordlist};
use anyhow::{Context, Result, bail};
use serde_json::json;

pub(super) struct Source {
    pub key: &'static str,
    pub url: &'static str,
    pub info: ListInfo,
}

pub(super) fn sources() -> [Source; 3] {
    [
        Source { key: "spreadtheword", url: wordlist::URL, info: store::stwl_info() },
        Source {
            key: "nediger",
            url: "https://codeberg.org/api/v1/repos/bewilderingly/Nediger-list/raw/nediger%20list.txt?ref=main",
            info: ListInfo { author: Some("Will Nediger (bewilderingly)".into()), ..store::preset("nediger").unwrap() },
        },
        Source {
            key: "kugelman",
            url: "https://raw.githubusercontent.com/jkugelman/wordlist/refs/heads/main/jkugelman-wordlist.txt",
            info: ListInfo {
                id: "kugelman".into(),
                name: "Kugelman".into(),
                author: Some("John Kugelman".into()),
                license: Some("MIT".into()),
                url: Some("https://github.com/jkugelman/wordlist".into()),
                scale: "grawlix".into(),
                ..ListInfo::blank()
            },
        },
    ]
}

impl Source {
    pub fn installed<'a>(&self, lists: &'a [ListInfo]) -> Option<&'a ListInfo> {
        lists.iter().find(|l| l.file.is_none() && (l.id == self.info.id || l.id == self.key) && l.url == self.info.url)
    }
}

// Keep the existing "stwl" id for the main word list and its saved on/off switch.
pub(super) fn list_key<'a>(s: &Store, key: &'a str) -> &'a str {
    if key.eq_ignore_ascii_case("spreadtheword") && s.base.as_ref().is_some_and(|b| b.info.id == "stwl") { "stwl" } else { key }
}

pub(super) fn select(names: &[String]) -> Result<Vec<Source>> {
    let catalog = sources();
    let mut picked = [false; 3];
    for name in names {
        if name.eq_ignore_ascii_case("all") {
            picked.fill(true);
        } else if let Some(i) = catalog.iter().position(|s| s.key.eq_ignore_ascii_case(name) || s.info.id.eq_ignore_ascii_case(name)) {
            picked[i] = true;
        } else {
            bail!("Unknown download {name:?}. Choose spreadtheword, nediger, kugelman or all.");
        }
    }
    Ok(catalog.into_iter().zip(picked).filter_map(|(s, yes)| yes.then_some(s)).collect())
}

pub(super) fn sync(s: &Store, names: &[String], update: bool, json: bool) -> Result<()> {
    let selected = if update && names.is_empty() { sources().into() } else { select(names)? };
    let lists = s.load()?;
    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    for source in selected {
        let installed = source.installed(&lists);
        if update && installed.is_none() {
            if !names.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case("all")) {
                bail!("{} isn't a managed download. Use `puz lists install {}` first.", source.info.name, source.key);
            }
            continue;
        }
        if !update && installed.is_some() {
            skipped.push(source.key);
            continue;
        }
        if installed.is_none() && lists.iter().any(|l| l.id == source.key && !l.builtin) {
            bail!("A local list already uses the name {}. It was left unchanged. Choose another download or rename the local list first.", source.key);
        }
        pending.push(source);
    }

    // Finish fetching before changing any files, so a network error during "all"
    // leaves the previous set intact.
    let mut downloads = Vec::new();
    for source in pending {
        if !json {
            eprintln!("Downloading {} …", source.info.name);
        }
        let text = wordlist::fetch(source.url, true).with_context(|| format!("Downloading {}", source.info.name))?;
        let scored = text.lines().filter(|line| line.split(';').nth(1).is_some_and(|n| n.trim().parse::<u16>().is_ok())).take(1000).count();
        if scored < 1000 || text.contains('\0') {
            bail!("{} did not return a scored word list.", source.info.name);
        }
        downloads.push((source, text));
    }

    let mut changes = Vec::new();
    for (source, text) in downloads {
        let credit = source.info.credit();
        // Use the original download location unless a personal file is the
        // main list. In that case Spread is an extra, just like the others.
        let existing = source.installed(&lists);
        let main = source.info.id == "stwl" && existing.map_or(s.base.is_none(), |l| l.builtin);
        let omitted = if main {
            wordlist::save_download(&text, true)?;
            0
        } else {
            let info = ListInfo { id: source.key.into(), ..source.info };
            s.install_download(info, &text)?.skipped
        };
        if !json {
            let action = if update { "Updated" } else { "Installed" };
            println!("{action} {credit}.");
            if omitted > 0 {
                println!("  Skipped {} lines with unsupported entries.", wordlist::thousands(omitted));
            }
            if source.key == "spreadtheword" {
                println!("  https://www.spreadthewordlist.com · https://creativecommons.org/licenses/by-nc-sa/4.0/");
            }
        }
        changes.push(json!({"name":source.key, "skipped_lines":omitted}));
    }
    if !json {
        if !skipped.is_empty() {
            println!("Already installed: {}. Run `puz lists update` to refresh.", skipped.join(", "));
        }
        if update && changes.is_empty() {
            println!("No downloads to update. Choose one with `puz lists install`.");
        }
    }
    let refreshed = full()?;
    refreshed.merged_text(&refreshed.load()?)?;
    if menu::interactive(json) {
        return Ok(());
    }
    let result = if update { json!({"updated":changes}) } else { json!({"installed":changes,"already_installed":skipped}) };
    print_lists(&refreshed, json, Some(result))
}

//! `puz lists`: more word lists next to the main one, and the merged view the fill commands use.
//!
//! The main list is the one `puz wordlist` set up (Spread the Word(list), or your own file from
//! `puz wordlist use`). `puz lists add FILE` keeps a copy of another list in the puz data folder.
//! When one is on, the fill commands use the merged view: your liked and banned words first, then
//! each answer's best score among the lists that are on, after each list's scores are mapped onto
//! one scale. The storage, scales and merge rule are in `puz_core::liststore` and `puz_core::lists`.

mod catalog;
mod menu;

use crate::wordlist;
use anyhow::Result;
use puz_core::lists::Mine;
use puz_core::liststore::{self as store, AddOptions, Base, ListInfo, Store};
use std::borrow::Cow;
use std::path::PathBuf;

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Choose downloads interactively, or name spreadtheword, nediger, kugelman or all.
    /// Already installed lists keep their current on/off setting.
    Install {
        #[arg(value_name = "LIST")]
        names: Vec<String>,
    },
    /// Refresh installed downloads. Omit LIST for all. Files added by hand are left alone.
    Update {
        #[arg(value_name = "LIST")]
        names: Vec<String>,
    },
    /// Add a word list file, or replace one you added before
    ///
    /// One answer per line: `oreo;50`, `oreo;50;a note`, `oreo<TAB>50`, `oreo,50`, or just `oreo`
    /// (counts as 50). puz works out the scale from the file and keeps a copy, so add the file
    /// again after you change it.
    Add {
        file: PathBuf,
        /// The name to show [default: from the file name]
        #[arg(long)]
        name: Option<String>,
        /// How its scores map onto fill's scale: 0-60 (like Spread the Wordlist), 0-100 (50 is
        /// fine), nediger, grawlix, or rules like `99=55,51@7+=50,51=45` [default: worked out from the file]
        #[arg(long)]
        scale: Option<String>,
        /// A known list's scale and credit: nediger or grawlix
        #[arg(long)]
        preset: Option<String>,
        #[arg(long, hide = true)]
        id: Option<String>,
        /// Credit: who made it
        #[arg(long)]
        author: Option<String>,
        /// Credit: its license
        #[arg(long)]
        license: Option<String>,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        version: Option<String>,
    },
    /// Use a list in fill. LIST is its number in `puz lists` or its name.
    Enable {
        list: String,
    },
    /// Stop using a list in fill (puz keeps it). LIST is its number or name.
    Disable {
        list: String,
    },
    /// Delete puz's copy of a list. LIST is its number or name.
    Remove {
        list: String,
    },
    /// Show where an answer's score comes from: your liked and banned words, and each list's score
    Why {
        #[arg(required = true)]
        answers: Vec<String>,
    },
}

fn dir() -> PathBuf {
    wordlist::data_dir().join("lists")
}

/// Lists without the main one: enough to see whether any other list is on.
fn bare() -> Store {
    Store { dir: dir(), cache: wordlist::data_dir().join("cache"), base: None, cmd: "puz lists" }
}

/// The lists with the main list (read from disk) as the base.
fn full() -> Result<Store> {
    let base = match wordlist::find() {
        Some(f) => {
            let text = std::fs::read_to_string(&f)?;
            let info = if wordlist::is_download(&f) {
                store::stwl_info()
            } else {
                let name = f.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Your list".into());
                ListInfo { id: "main".into(), name, note: Some("your file (puz wordlist use)".into()), ..ListInfo::blank() }
            };
            Some(Base::new(info, Cow::Owned(text)))
        }
        None => None,
    };
    Ok(Store { base, ..bare() })
}

/// The merged view, when a list besides the main one is on. None: use the main list as it is.
pub fn merged() -> Result<Option<String>> {
    if !bare().has_extra() {
        return Ok(None);
    }
    let s = full()?;
    s.merged_text(&s.load()?)
}

/// The names of the lists added with `puz lists add` that are on.
pub fn extra_on() -> Vec<String> {
    bare().load().unwrap_or_default().into_iter().filter(|l| l.enabled && !l.builtin).map(|l| l.name).collect()
}

fn mine() -> (usize, usize, Box<dyn Fn(&str) -> Option<Mine>>) {
    let p = crate::fill::prefs();
    let (liked, banned) = (p.liked.len(), p.banned.len());
    // words.json keeps words as typed (often upper case); answers here are lower-case letters.
    let norm = |w: &String| -> String { w.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_lowercase()).collect() };
    let (liked_set, banned_set): (Vec<String>, Vec<String>) = (p.liked.iter().map(norm).collect(), p.banned.iter().map(norm).collect());
    let f = move |n: &str| {
        if banned_set.iter().any(|b| b == n) {
            Some(Mine::Banned)
        } else if liked_set.iter().any(|b| b == n) {
            Some(Mine::Liked)
        } else {
            None
        }
    };
    (liked, banned, Box::new(f))
}

fn print_lists(s: &Store, json: bool, extra: Option<serde_json::Value>) -> Result<()> {
    let lists = s.load()?;
    let (liked, banned, _) = mine();
    if json {
        let mut v = store::report(&lists, liked, banned);
        if let (Some(serde_json::Value::Object(m)), serde_json::Value::Object(out)) = (extra, &mut v) {
            out.extend(m);
        }
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        if lists.is_empty() {
            println!("No word lists yet. Run `puz lists install` to choose or `puz lists add FILE` to import.\n");
        }
        print!("{}", store::render(&lists, (liked, banned), "puz words", "puz lists"));
    }
    Ok(())
}

/// `puz lists` with no subcommand.
pub fn show(json: bool) -> Result<()> {
    if menu::interactive(json) {
        return menu::manage(&mut swords_client::setup::Terminal);
    }
    print_lists(&full()?, json, None)
}

/// Run `puz lists ...`.
pub fn run(cmd: Cmd, json: bool) -> Result<()> {
    let s = full()?;
    let mut extra = None;
    match cmd {
        Cmd::Install { names } if names.is_empty() => {
            return menu::install(&mut swords_client::setup::Terminal, &s, json);
        }
        Cmd::Install { names } => return catalog::sync(&s, &names, false, json),
        Cmd::Update { names } => return catalog::sync(&s, &names, true, json),
        Cmd::Why { answers } => {
            let (_, _, m) = mine();
            let rows = s.why(&answers, &*m)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "words": rows }))?);
            } else {
                print!("{}", store::render_why(&rows, &|_| None));
            }
            return Ok(());
        }
        Cmd::Add { file, preset, id, name, author, license, url, version, scale, .. } => {
            let a = s.add(&file, &AddOptions { id, preset, name, author, license, url, version, scale })?;
            if json {
                extra = Some(serde_json::json!({ "added": a.info, "replaced": a.replaced, "scale_why": a.scale_why, "skipped": a.skipped }));
            } else {
                println!("{}", a.summary("puz lists", &file.display().to_string()));
            }
        }
        Cmd::Enable { list, .. } => {
            let (l, _) = s.set_enabled(catalog::list_key(&s, &list), true)?;
            if !json {
                println!("{} is on.\n", l.name);
            }
        }
        Cmd::Disable { list, .. } => {
            let (l, _) = s.set_enabled(catalog::list_key(&s, &list), false)?;
            if !json {
                println!("{} is off. Turn it back on with: puz lists enable {}\n", l.name, l.id);
            }
        }
        Cmd::Remove { list, .. } => {
            let (l, left) = s.remove(catalog::list_key(&s, &list))?;
            if !json {
                let again = match &l.file {
                    Some(f) => format!(" Add it again with: puz lists add {}", shell_quote(f)),
                    None => format!(" Install again with: puz lists install {}", l.id),
                };
                println!("Removed {}.{again}\n", l.name);
                if left.is_empty() && s.base.is_none() {
                    println!("There is no word list left. Run `puz wordlist install` to get one.\n");
                }
            }
        }
    }
    // Work out the merged view now, so the next fill starts fast.
    s.merged_text(&s.load()?)?;
    print_lists(&s, json, extra)
}

fn shell_quote(s: &str) -> String {
    if s.contains(char::is_whitespace) { format!("\"{s}\"") } else { s.to_string() }
}

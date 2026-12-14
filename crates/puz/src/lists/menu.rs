//! Same line-based terminal prompts as `puz setup`. A blank reply never changes anything.
use super::{Store, catalog, full, mine, store, wordlist};
use anyhow::{Result, bail};
use std::io::IsTerminal;
use swords_client::{setup::Ask, style::Pen};

pub(super) fn interactive(json: bool) -> bool {
    !json && wordlist::can_ask() && std::io::stdout().is_terminal() && std::env::var_os("CI").is_none_or(|v| v.is_empty())
}

fn choice(person: &mut dyn Ask, label: &str, hint: &str) -> Option<String> {
    person.ask(label, hint, "").filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("q"))
}

fn picks(input: &str) -> Result<Vec<String>> {
    let sources = catalog::sources();
    let mut names = vec![];
    for token in input.split([',', ' ']).filter(|s| !s.is_empty()) {
        let key = match token.parse::<usize>() {
            Ok(i) if (1..=sources.len()).contains(&i) => sources[i - 1].key,
            _ if token.eq_ignore_ascii_case("a") => "all",
            _ => token,
        };
        names.push(key.to_owned());
    }
    if names.is_empty() {
        bail!("Choose a list number or all.");
    }
    catalog::select(&names)?;
    Ok(names)
}

pub(super) fn install(person: &mut dyn Ask, s: &Store, json: bool) -> Result<()> {
    let lists = s.load()?;
    let sources = catalog::sources();
    if json {
        let available: Vec<_> = sources
            .iter()
            .map(|source| {
                let current = source.installed(&lists);
                serde_json::json!({"name":source.key,"title":source.info.name,"author":source.info.author,
                "license":source.info.license,"url":source.url,"installed":current.is_some(),"enabled":current.map(|l| l.enabled)})
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({"available":available}))?);
        return Ok(());
    }
    person.title("Install word lists", "New lists turn on automatically. Existing lists keep their settings.");
    for (i, source) in sources.iter().enumerate() {
        let status = match source.installed(&lists) {
            Some(l) if l.enabled => "  (installed, on)",
            Some(_) => "  (installed, off)",
            None => "",
        };
        person.tell(&format!("  {}  {}{status}\n     {}", i + 1, source.info.name, source.info.byline()));
    }
    if !interactive(json) {
        person.tell("puz lists install <spreadtheword|nediger|kugelman|all>");
        return Ok(());
    }
    while let Some(input) = choice(person, "Which lists?", "Type 1, 2 or 3, combine numbers (1 3), or type all. Press Enter to skip.") {
        match picks(&input) {
            Ok(names) => return catalog::sync(s, &names, false, false),
            Err(e) => person.tell(&e.to_string()),
        }
    }
    Ok(())
}

pub(super) fn manage(person: &mut dyn Ask) -> Result<()> {
    let pen = Pen::stdout();
    loop {
        let s = full()?;
        let lists = s.load()?;
        person.title("Word lists", if lists.is_empty() { "No lists installed yet." } else { "Type a list number to turn it on or off." });
        for (i, l) in lists.iter().enumerate() {
            let state = if l.enabled { pen.bold("on ") } else { pen.dim("off") };
            person.tell(&format!("  {}  {state}  {:<24} {:>9} answers", i + 1, l.name, wordlist::thousands(l.entries)));
        }
        person.tell("\n  i  Install lists     a  Add a file");
        if !lists.is_empty() {
            person.tell("  u  Update downloads  w  Why a score?    r  Remove a list");
        }
        let Some(input) = choice(person, "Choose an action", "Press Enter to finish.") else { return Ok(()) };
        if let Err(e) = action(person, &s, &lists, &input) {
            person.tell(&pen.error(&format!("{e:#}")));
        }
        person.tell("");
    }
}

fn action(person: &mut dyn Ask, s: &Store, lists: &[store::ListInfo], input: &str) -> Result<()> {
    match input.to_ascii_lowercase().as_str() {
        "i" | "install" => install(person, s, false)?,
        "u" | "update" => catalog::sync(s, &[], true, false)?,
        "a" | "add" => {
            if let Some(path) = choice(person, "Word list file", "Enter the path to a file or press Enter to cancel.") {
                let file = std::path::Path::new(path.trim_matches(['"', '\'']));
                let added = s.add(file, &Default::default())?;
                person.tell(&added.summary("puz lists", &file.display().to_string()));
            }
        }
        "w" | "why" => {
            if let Some(answer) = choice(person, "Answer", "Press Enter to go back.") {
                let (_, _, prefs) = mine();
                let rows = s.why(&[answer], &*prefs)?;
                person.tell(&store::render_why(&rows, &|_| None));
            }
        }
        "r" | "remove" => {
            if let Some(key) = choice(person, "List to remove", "Enter its number or name, or press Enter to cancel.") {
                let list = &lists[s.resolve(lists, &key)?];
                if list.builtin {
                    bail!("{} is the main list. Turn it off by number instead.", list.name);
                }
                let label = format!("Remove puz's copy of {}?", list.name);
                if person.ask(&label, "Type yes to remove it. Enter cancels.", "").is_some_and(|v| v.eq_ignore_ascii_case("yes")) {
                    s.remove(&key)?;
                }
            }
        }
        _ => {
            let Ok(index) = s.resolve(lists, input) else { bail!("Choose a list number or a letter from the menu.") };
            s.set_enabled(input, !lists[index].enabled)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_accepts_numbers_or_names_and_rejects_bad_selections() {
        let keys = |value: &str| {
            let names = picks(value).unwrap();
            catalog::select(&names).unwrap().into_iter().map(|s| s.key).collect::<Vec<_>>()
        };
        assert_eq!(keys("1, 3 1"), ["spreadtheword", "kugelman"]);
        assert_eq!(keys("Nediger, kugelman"), ["nediger", "kugelman"]);
        assert_eq!(keys("all"), ["spreadtheword", "nediger", "kugelman"]);
        for input in ["0", "1 4", "2,unknown", ",", "all nope"] {
            assert!(picks(input).is_err());
        }
    }
}

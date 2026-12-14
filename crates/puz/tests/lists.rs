//! `puz lists` from the command line, in a throwaway home: add lists (the scale worked out from
//! the file), turn them on and off by number or name, `why`, add again, remove, the errors, and
//! fill using the merged view. Every folder puz reads or writes is under a temp folder.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

fn ok(out: Output) -> String {
    assert!(out.status.success(), "{}", text(&out));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn fails(out: Output) -> String {
    assert!(!out.status.success(), "should fail: {}", text(&out));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn lists_end_to_end() {
    let dir = std::env::temp_dir().join(format!("puz-lists-cli-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let puz = |args: &[&str]| -> Output {
        Command::new(env!("CARGO_BIN_EXE_puz"))
            .args(args)
            .current_dir(&dir)
            .env("HOME", dir.join("home"))
            .env("XDG_CONFIG_HOME", dir.join("home/.config"))
            .env("XDG_DATA_HOME", dir.join("home/.local/share"))
            .env("PUZ_DATA_DIR", dir.join("data"))
            .env("PUZ_CONFIG_DIR", dir.join("config"))
            .env("NO_COLOR", "1")
            .env_remove("PUZ_LIBRARY")
            .output()
            .unwrap()
    };
    let put = |name: &str, body: &str| fs::write(dir.join(name), body).unwrap();
    // The rows are in the main list; the columns only in a list added next to it.
    put("main.txt", "abc;50\ndef;50\nghi;50\n");
    put("Nediger.txt", "adg;99\nbeh;99\ncfi;99\nesne;51\n3D printer;51\n");
    put("theme words.txt", "OREO\nhello, dolly\n");
    put("mini.json", r#"{"title":"Mini","grid":["...","...","..."]}"#);
    let filled = |out: Output| -> bool {
        let v: serde_json::Value = serde_json::from_str(&ok(out)).unwrap();
        v["status"] == "filled"
    };

    ok(puz(&["wordlist", "use", "main.txt"]));
    let t = ok(puz(&["lists"]));
    assert!(t.contains("  1  on   main "), "{t}");
    assert!(!filled(puz(&["fill", "mini.json", "--json"])), "the main list alone has no columns");

    // Add: Nediger is known by its name; the line with a digit is left out and named.
    let t = ok(puz(&["lists", "add", "Nediger.txt"]));
    assert!(t.contains("Added Nediger: 4 answers, on."), "{t}");
    assert!(t.contains("Scale: nediger, because it looks like the Nediger list."), "{t}");
    assert!(t.contains("--scale 0-60"), "{t}");
    assert!(t.contains("such as line 5: 3D printer;51"), "{t}");
    assert!(t.contains("  2  on   Nediger ") && t.contains("bewilderingly (MIT)"), "{t}");
    assert!(t.contains("Grawlix by John Kugelman"), "{t}");
    assert!(filled(puz(&["fill", "mini.json", "--json"])), "the merged view has the columns");

    // Plain words, a name from the file name, and a phrase with a comma kept whole.
    let t = ok(puz(&["lists", "add", "theme words.txt"]));
    assert!(t.contains("Added theme words: 2 answers") && t.contains("it has no scores"), "{t}");

    // Off by number, on by name; the last list on stays on.
    let t = ok(puz(&["lists", "disable", "2"]));
    assert!(t.starts_with("Nediger is off.") && t.contains("  2  off  Nediger"), "{t}");
    assert!(!filled(puz(&["fill", "mini.json", "--json"])));
    ok(puz(&["lists", "disable", "theme"]));
    let e = fails(puz(&["lists", "disable", "1"]));
    assert!(e.contains("main is the only list on") && e.contains("puz lists enable"), "{e}");
    ok(puz(&["lists", "enable", "nediger"]));
    assert!(filled(puz(&["fill", "mini.json", "--json"])));

    // why: each list's own and mapped score; a banned word loses whatever the lists say.
    let t = ok(puz(&["lists", "why", "esne", "zzz"]));
    assert!(t.contains("ESNE: 45, weak\n  Nediger  51 -> 45\n"), "{t}");
    assert!(t.contains("ZZZ: in no list"), "{t}");
    ok(puz(&["words", "ban", "ADG"]));
    let t = ok(puz(&["lists", "why", "adg"]));
    assert!(t.starts_with("ADG: banned by you"), "{t}");
    assert!(!filled(puz(&["fill", "mini.json", "--json"])), "a banned word never goes in");
    ok(puz(&["words", "forget", "ADG"]));

    // Adding the same file again replaces it; a scale set by hand is kept next time.
    let t = ok(puz(&["lists", "add", "Nediger.txt", "--scale", "0-100"]));
    assert!(t.starts_with("Replaced Nediger") && t.contains("Scale: 0-100, because you chose it"), "{t}");
    let t = ok(puz(&["lists", "add", "Nediger.txt"]));
    assert!(t.contains("Scale: 0-100, because you chose it before"), "{t}");
    let v: serde_json::Value = serde_json::from_str(&ok(puz(&["lists", "--json"]))).unwrap();
    assert_eq!(v["lists"].as_array().unwrap().len(), 3);

    // wordlist status: one quiet line about the lists.
    let t = ok(puz(&["wordlist", "status"]));
    assert!(t.contains("Also on: Nediger (puz lists)"), "{t}");

    // Remove asks nothing and says how to add it again.
    let t = ok(puz(&["lists", "remove", "Nediger"]));
    assert!(t.starts_with("Removed Nediger. Add it again with: puz lists add "), "{t}");
    assert!(!dir.join("data/lists/nediger.txt").exists());

    // Errors say what to do.
    let e = fails(puz(&["lists", "add", "nope.txt"]));
    assert!(e.contains("no file at nope.txt"), "{e}");
    put("empty.txt", "# nothing\n\n");
    assert!(fails(puz(&["lists", "add", "empty.txt"])).contains("has no answers puz can read"));
    put("junk.txt", "R2D2;1\nC3PO;2\nok;3\n");
    assert!(fails(puz(&["lists", "add", "junk.txt"])).contains("only 1 of 3 lines"));
    let e = fails(puz(&["lists", "enable", "zzz"]));
    assert!(e.contains("Give a number or a name: 1 main, 2 theme words"), "{e}");
    assert!(fails(puz(&["lists", "remove", "1"])).contains("is the main list"));
    assert!(fails(puz(&["lists", "add", "main.txt", "--scale", "bogus"])).contains("--scale"));

    assert!(!Path::new(&dir).join("home/.config/puz/lists").exists(), "lists live in the data folder");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn catalog_without_a_terminal() {
    let dir = std::env::temp_dir().join(format!("puz-list-catalog-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let puz = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_puz"))
            .arg("lists")
            .args(args)
            .current_dir(&dir)
            .env("PUZ_DATA_DIR", dir.join("data"))
            .env("PUZ_CONFIG_DIR", dir.join("config"))
            .env("PUZ_NO_UPDATE_CHECK", "1")
            .env_remove("PUZ_LIBRARY")
            .output()
            .unwrap()
    };
    let report = |args: &[&str]| serde_json::from_str::<serde_json::Value>(&ok(puz(args))).unwrap();
    assert!(ok(puz(&[])).contains("No word lists"));
    assert!(ok(puz(&["install"])).contains("Kugelman"));
    let v = report(&["install", "--json"]);
    assert_eq!(v, report(&["--json", "install"]));
    let available = v["available"].as_array().unwrap();
    assert_eq!(available.iter().map(|l| l["name"].as_str().unwrap()).collect::<Vec<_>>(), ["spreadtheword", "nediger", "kugelman"]);
    assert!(available.iter().all(|l| l["installed"] == false && l["license"].is_string()));
    assert!(fails(puz(&["install", "all", "unknown"])).contains("Unknown download"));
    assert!(fails(puz(&["update", "nediger"])).contains("install nediger"));
    assert_eq!(report(&["update", "--json"])["updated"], serde_json::json!([]));
    assert!(!dir.join("data/spreadthewordlist.dict").exists());
    fs::write(dir.join("nediger.txt"), "oreo;51\n").unwrap();
    ok(puz(&["add", "nediger.txt"]));
    assert!(fails(puz(&["install", "nediger"])).contains("local list"));
    assert_eq!(report(&["update", "--json"])["updated"], serde_json::json!([]));
    assert_eq!(fs::read_to_string(dir.join("data/lists/nediger.txt")).unwrap(), "oreo;51\n");
    fs::write(dir.join("data/spreadthewordlist.dict"), "oreo;50\n").unwrap();
    ok(puz(&["disable", "spreadtheword"]));
    let out = report(&["install", "spreadtheword", "--json"]);
    assert_eq!(out["already_installed"], serde_json::json!(["spreadtheword"]));
    assert_eq!(out["lists"][0]["enabled"], false);
    ok(puz(&["enable", "spreadtheword"]));
    assert_eq!(report(&["--json"])["lists"][0]["enabled"], true);
    fs::remove_dir_all(dir).unwrap();
}

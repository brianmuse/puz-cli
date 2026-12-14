//! Exercise the installed CLI with local dictionaries. No network or user data.
use serde_json::{Value, json};
use std::{fs, process::Command};

#[test]
fn engines_fill_the_same_constrained_grid() {
    let root = std::env::temp_dir().join(format!("puz-engine-test-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_puz"))
            .args(args)
            .current_dir(&root)
            .env("PUZ_CONFIG_DIR", root.join("config"))
            .env("PUZ_DATA_DIR", root.join("data"))
            .env("PUZ_NO_UPDATE_CHECK", "1")
            .env_remove("PUZ_LIBRARY")
            .env_remove("PUZ_PROFILE")
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {err}");
        String::from_utf8(out.stdout).unwrap()
    };
    let lists = "abc;55\ndef;55\nghi;55\nadg;55\nbeh;55\ncfi;55\n";
    fs::write(root.join("words.txt"), lists).unwrap();
    run(&["wordlist", "use", "words.txt"]);
    let input = r#"{"title":"Fixture","grid":["AB.","...","..I"]}"#;
    fs::write(root.join("puzzle.json"), input).unwrap();
    for engine in ["orca", "ingrid", "swords", "default"] {
        let mut args = vec!["autofill", "puzzle.json", "--seconds", "2", "--no-blocks", "--json"];
        if engine != "default" {
            args.extend(["--engine", engine]);
        }
        let out: Value = serde_json::from_str(&run(&args)).unwrap();
        assert_eq!(out["engine"], if engine == "default" { "swords" } else { engine });
        assert_eq!(out["status"], "filled", "{out}");
        assert_eq!(out["grid"], json!(["ABC", "DEF", "GHI"]));
        assert_eq!(fs::read_to_string(root.join("puzzle.json")).unwrap(), input);
    }
    for engine in ["orca", "ingrid"] {
        let report = |flags: &[&str]| {
            let mut args = vec!["autofill", "puzzle.json", "--engine", engine, "--json"];
            args.extend(flags);
            serde_json::from_str::<Value>(&run(&args)).unwrap()
        };
        assert_eq!(report(&["--min-score", "56"])["status"], "impossible");
        assert_eq!(report(&["--seconds", "0", "--write"])["status"], "timeout");
        assert_eq!(fs::read_to_string(root.join("puzzle.json")).unwrap(), input);
        run(&["words", "ban", "DEF"]);
        assert_eq!(report(&[])["status"], "impossible");
        run(&["words", "forget", "DEF"]);
        assert_eq!(report(&["--no-default-list", "--wordlist", "words.txt"])["status"], "filled");
        assert_eq!(report(&["--write"])["status"], "filled");
        let saved = puz_core::puzzle::Puzzle::load(&root.join("puzzle.json")).unwrap();
        assert_eq!(saved.grid, ["ABC", "DEF", "GHI"]);
        fs::write(root.join("puzzle.json"), input).unwrap();
    }
    // Export an unfinished grid, reopen it, and keep the source intact on all three edits.
    run(&["export", "puzzle.json", "--format", "puz", "--out", "draft.puz"]);
    let original = fs::read(root.join("draft.puz")).unwrap();
    for (engine, file) in [("orca", "draft.ipuz"), ("ingrid", "draft-2.ipuz"), ("swords", "draft-3.ipuz")] {
        run(&["autofill", "draft.puz", "--engine", engine, "--seconds", "2", "--no-blocks", "--write"]);
        assert_eq!(puz_core::puzzle::Puzzle::load(&root.join(file)).unwrap().grid, ["ABC", "DEF", "GHI"]);
        assert_eq!(fs::read(root.join("draft.puz")).unwrap(), original);
    }
    let notices = run(&["licenses"]);
    assert!(notices.contains("John Hawksley") && notices.contains("Ryan Fitzgerald"));
    fs::remove_dir_all(root).unwrap();
}

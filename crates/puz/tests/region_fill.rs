//! Region fill from the command line: `options`, `fill --region`, `fill --all-regions`,
//! `lock --region` and `clear --region`, on a made-up word list.

use std::fs;
use std::process::{Command, Output};

use puz_core::puzzle::Puzzle;

fn own(w: &[&str]) -> Vec<String> {
    w.iter().map(|s| s.to_string()).collect()
}

fn ok(out: &Output) -> String {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn options_fill_lock_and_clear_a_region() {
    let dir = std::env::temp_dir().join(format!("puz-region-fill-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let list = dir.join("words.txt");
    fs::write(&list, "abc;50\ndef;50\nghi;50\nadg;50\nbeh;50\ncfi;50\nxyz;50\n").unwrap();
    let file = dir.join("mini.json");
    fs::write(&file, r#"{"title":"Mini","grid":["...","...","..."]}"#).unwrap();
    let f = file.to_str().unwrap();
    let puz = |words: &[String]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_puz"));
        c.args(words).env("PUZ_CONFIG_DIR", dir.join("config")).env_remove("PUZ_LIBRARY");
        c.output().unwrap()
    };
    let l = list.to_str().unwrap().to_string();
    let with = |words: &[&str]| -> Vec<String> { words.iter().map(|s| s.to_string()).chain(["--no-default-list".into(), "--wordlist".into(), l.clone()]).collect() };

    // Exactly two fills: the rows and the columns swap.
    let out = ok(&puz(&with(&["options", f, "--region", "1", "--limit", "all", "--json"])));
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["found"], 2);
    assert_eq!(v["complete"], true);
    assert_eq!(v["options"].as_array().unwrap().len(), 2);

    // Text output names the command to use one.
    let out = ok(&puz(&with(&["options", f, "--region", "1"])));
    assert!(out.contains("--region 1 --pick 1"), "{out}");

    // Without --write nothing changes; --lock writes and locks.
    ok(&puz(&with(&["fill", f, "--region", "1"])));
    assert_eq!(Puzzle::load(&file).unwrap().grid, ["...", "...", "..."]);
    ok(&puz(&with(&["fill", f, "--region", "1", "--pick", "2", "--lock"])));
    let p = Puzzle::load(&file).unwrap();
    assert!(p.grid.iter().all(|r| !r.contains('.')), "{:?}", p.grid);
    assert_eq!(p.locked.len(), 9);

    // Locked squares keep their letters on clear; unlocked, they go.
    ok(&puz(&own(&["clear", f, "--region", "1"])));
    assert!(Puzzle::load(&file).unwrap().grid.iter().all(|r| !r.contains('.')));
    ok(&puz(&own(&["lock", f, "--region", "1", "--remove"])));
    assert!(Puzzle::load(&file).unwrap().locked.is_empty());
    ok(&puz(&own(&["clear", f, "--region", "1"])));
    assert_eq!(Puzzle::load(&file).unwrap().grid, ["...", "...", "..."]);

    // Fill all regions writes a full grid.
    let out = ok(&puz(&with(&["fill", f, "--all-regions", "--write", "--json"])));
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["status"], "filled");
    assert!(Puzzle::load(&file).unwrap().grid.iter().all(|r| !r.contains('.')));

    // A bad region number is an error, not a crash.
    assert!(!puz(&with(&["options", f, "--region", "9"])).status.success());
    let _ = fs::remove_dir_all(&dir);
}

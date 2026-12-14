//! Run the commands shown at the end of interactive setup, using a local list.
use std::{fs, process::Command};

#[test]
fn setup_examples_work_in_an_empty_directory() {
    let dir = std::env::temp_dir().join(format!("puz-first-run-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&str], success: bool| {
        let out = Command::new(env!("CARGO_BIN_EXE_puz"))
            .args(args)
            .current_dir(&dir)
            .env("SWORDS_HOME", dir.join("keys"))
            .env("PUZ_CONFIG_DIR", dir.join("config"))
            .env("PUZ_DATA_DIR", dir.join("data"))
            .env("PUZ_NO_UPDATE_CHECK", "1")
            .env_remove("PUZ_LIBRARY")
            .env_remove("PUZ_PROFILE")
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.success(), success, "{args:?}: {text}");
        text
    };
    let [lists, new, preview] = swords_client::setup::TRY_IT.map(|line| {
        line.strip_prefix("puz ").unwrap().split_whitespace().collect::<Vec<_>>()
    });
    let choices = run(&lists, true);
    for name in ["spreadtheword", "kugelman", "nediger"] {
        assert!(choices.contains(name), "{choices}");
    }
    run(&new, true);
    let puzzle = dir.join("puzzle.json");
    let blank = fs::read(&puzzle).unwrap();
    let error = run(&preview, false);
    assert!(error.contains("puz lists install") && error.contains("puz lists add"), "{error}");
    fs::write(dir.join("words.txt"), "abcde\nfghij\nklmno\npqrst\nuvwxy\nafkpu\nbglqv\nchmrw\ndinsx\nejoty\n").unwrap();
    run(&["lists", "add", "words.txt"], true);
    let result = run(&preview, true);
    assert!(result.contains("10 new answers"), "{result}");
    assert_eq!(fs::read(&puzzle).unwrap(), blank);
    fs::remove_dir_all(dir).unwrap();
}

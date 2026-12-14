// The public command is still 'puz autofill'. Its help identifies the engine
// named Swords on the benchmark page.
use std::process::Command;

#[test]
fn autofill_help_names_swords_fill() {
    let output = Command::new(env!("CARGO_BIN_EXE_puz"))
        .args(["autofill", "--help"])
        .env("PUZ_NO_UPDATE_CHECK", "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("Swords Fill"), "{help}");
    assert!(help.contains("puz autofill"), "{help}");
}

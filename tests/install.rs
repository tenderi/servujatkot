use std::process::Command;

#[test]
fn missing_userdata_needs_explicit_consent_even_with_yes() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("game/dota/cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_servujatkot"))
            .env("SERVUJATKOT_STEAM_DIR", dir.path())
            .env_remove("SERVUJATKOT_TOKEN")
            .args(["dota", "install", "--yes", "--dota-dir"])
            .arg(dir.path())
            .args(extra)
            .output()
            .unwrap()
    };
    assert!(run(&["--dry-run"]).status.success());
    let refused = run(&[]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--allow-missing-userdata"));
    assert_eq!(cfg.read_dir().unwrap().count(), 0);
    assert!(run(&["--allow-missing-userdata"]).status.success());
    assert!(cfg.join("servujatkot_snapshot.json").exists());
}

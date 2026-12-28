#![cfg(feature = "config-file")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_okeanos"))
        .args(args)
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("OKEANOS_SESSIONS_DIR", root.join("sessions"))
        .env("OKEANOS_OFFLINE", "1")
        .env_remove("OKEANOS_REPLAY_SESSION")
        .output()
        .unwrap()
}

fn reported_session(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    stderr
        .lines()
        .find_map(|line| line.strip_prefix("Session ID: "))
        .expect("CLI must report the log it is writing")
        .to_string()
}

fn session_log(root: &Path, id: &str) -> PathBuf {
    std::fs::read_dir(root.join("sessions"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join(format!("{id}.jsonl")))
        .find(|path| path.is_file())
        .expect("reported session must have a persistent log")
}

#[test]
fn headless_resume_reports_the_new_log_and_preserves_each_continuation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = reported_session(&run(root, &["--headless", "run", "first turn"]));
    let original = std::fs::read_to_string(session_log(root, &first)).unwrap();
    let second = reported_session(&run(
        root,
        &["--headless", "--resume", &first, "run", "second turn"],
    ));
    assert_ne!(first, second);
    let continued = std::fs::read_to_string(session_log(root, &second)).unwrap();
    assert!(continued.lines().count() > original.lines().count());
    assert_eq!(
        std::fs::read_to_string(session_log(root, &first)).unwrap(),
        original
    );
    let third = reported_session(&run(
        root,
        &["--headless", "--resume", &second, "run", "third turn"],
    ));
    assert_ne!(second, third);
    let latest = std::fs::read_to_string(session_log(root, &third)).unwrap();
    assert!(latest.lines().count() > continued.lines().count());
}

#[test]
fn init_output_uses_provider_qualified_models() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["init"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config =
        okeanos::config::Config::load_from_raw(Some(&dir.path().join("okeanos.toml")), None)
            .unwrap();
    config.validate().unwrap();
    let model = config.model.as_ref().unwrap().name.as_deref().unwrap();
    let (provider, _) = model.split_once('/').unwrap();
    assert!(config.providers.contains_key(provider));
}

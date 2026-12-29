//! A config error is printed to stderr before `lock()`. A stderr nobody reads (EPIPE) must not make
//! that a panic: with `panic = "abort"` the locker would die and leave the session unlocked.

use std::process::{Command, ExitStatus, Stdio};

fn run_with_dead_stderr(args: &[&str]) -> ExitStatus {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.kdl");
    std::fs::write(&config, "ring-indicator { radius 0; }\n").unwrap();
    let (read, write) = std::io::pipe().unwrap();
    drop(read);
    Command::new(env!("CARGO_BIN_EXE_swaywardlock"))
        .args(args)
        .arg("-c")
        .arg(&config)
        // No compositor: a run that survives the config error ends with 1 (never locked).
        .env("WAYLAND_DISPLAY", dir.path().join("no-such-display"))
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(write)
        .status()
        .unwrap()
}

#[test]
fn a_bad_config_with_a_dead_stderr_does_not_abort() {
    // An abort has no exit code (SIGABRT).
    for args in [&[][..], &["validate"], &["--preview"]] {
        let status = run_with_dead_stderr(args);
        assert_eq!(status.code(), Some(1), "{args:?}: {status}");
    }
}

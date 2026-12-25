//! A reader that stops early (`| head`) must not make the program panic.
#![cfg(unix)]

use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};

/// Runs the binary, closes its stdout after `read` bytes, and returns the exit
/// code (None: killed by a signal) and stderr.
fn closed_after(args: &[&str], read: usize) -> (Option<i32>, String) {
    let home = std::env::temp_dir().join(format!(
        "algosearch-pipe-{}-{}",
        args.join("-"),
        std::process::id()
    ));
    // Far more sites than a pipe holds (64 KiB).
    let sites: serde_json::Map<String, serde_json::Value> = (0..2000)
        .map(|i| {
            let site = serde_json::json!({
                "url": "https://shop.example", "name": format!("site-{i}"), "indices": [],
                "discovery_method": "manual",
                "discovered_at": "2026-01-01T00:00:00Z", "last_verified": "2026-01-01T00:00:00Z"
            });
            (format!("site-{i}"), site)
        })
        .collect();
    // Linux reads XDG_CONFIG_HOME, macOS uses Library/Application Support.
    for dir in [
        home.join("algosearch"),
        home.join("Library/Application Support/algosearch"),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
        let registry = serde_json::json!({"version": 1, "sites": sites});
        std::fs::write(dir.join("sites.json"), registry.to_string()).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_algosearch"))
        .args(args)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    stdout.read_exact(&mut vec![0; read]).unwrap();
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    std::fs::remove_dir_all(&home).unwrap();
    assert_eq!(output.status.signal(), None);
    (
        output.status.code(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn a_closed_pipe_ends_the_program_quietly() {
    for args in [&["--json", "ls"][..], &["ls"]] {
        let (code, stderr) = closed_after(args, 50);
        assert_eq!(stderr, "", "{args:?}");
        assert_eq!(code, Some(141), "{args:?}");
    }
}

#[test]
fn completions_and_manpage_survive_a_closed_pipe() {
    // Both fit in the pipe, so close it before the program can write.
    for args in [&["completions", "bash"][..], &["manpage"]] {
        let (_, stderr) = closed_after(args, 0);
        assert_eq!(stderr, "", "{args:?}");
    }
}

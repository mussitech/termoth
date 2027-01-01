//! Output boundary of `termoth pack`: nothing hostile or secret reaches the terminal.
#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// A fresh directory, removed even when an assertion fails.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "termoth-pack-output-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Best effort: a leftover temporary directory must not mask the failure.
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn pack_output_never_leaks_secrets_or_terminal_controls() -> Result<(), Box<dyn Error>> {
    let config = TempDir::new()?;
    let packs = config.0.join("termoth").join("packs");
    fs::create_dir_all(&packs)?;
    let secret = format!("ghp_{}", "a1B2c3".repeat(6));
    fs::write(
        packs.join("good.toml"),
        format!(
            "[pack]\nid = \"good\"\nname = \"Good\"\nversion = \"1\"\n\
             [[hooks]]\nname = \"h\"\nevent = \"PreToolUse\"\ncommand = \"run {secret}\"\n"
        ),
    )?;
    // OSC 52 clipboard write plus a BiDi override, as a file name and as an argument.
    let hostile = "\x1b]52;c;aGk=\x07\u{202e}";
    let hostile_file = format!("{hostile}.toml");
    fs::write(packs.join(&hostile_file), "[pack")?;
    let flag = format!("--{hostile}");

    let cases: [(&[&str], i32); 9] = [
        (&["pack", "list"], 1),
        (&["pack", "list", "--json"], 1),
        (&["pack", "check", "good.toml"], 0),
        (&["pack", "check", "good.toml", "--json"], 0),
        (&["pack", "check", &hostile_file], 1),
        (&["pack", "check", &hostile_file, "--json"], 1),
        (&["pack", "check", "good.toml", &flag], 2),
        (&["pack", "check", "good.toml", "x\nok\tforged"], 2),
        (&["pack", "check", "good.toml", &secret], 2),
    ];
    for (args, code) in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_termoth"))
            .args(args)
            .current_dir(&packs)
            .env("XDG_CONFIG_HOME", &config.0)
            .output()?;
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        let text = String::from_utf8([out.stdout, out.stderr].concat())?;
        for forbidden in [
            secret.as_str(),
            "\x1b",
            "\x07",
            "\u{202e}",
            "\\u001b",
            "\\u0007",
        ] {
            assert!(!text.contains(forbidden), "{args:?}: {forbidden:?}");
        }
        // An argument quoted by a usage error must not start an output row.
        if code == 2 {
            let forged = text.lines().any(|line| line.trim_start().starts_with("ok"));
            assert!(!forged, "{args:?}: {text:?}");
        }
    }

    // With the reader already gone, every write fails; clap's exit code stays.
    for (args, code) in [(["--help"], 0), (["--version"], 0), (["--no-such-flag"], 2)] {
        let (reader, writer) = std::io::pipe()?;
        drop(reader);
        let status = Command::new(env!("CARGO_BIN_EXE_termoth"))
            .args(args)
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .status()?;
        assert_eq!(status.code(), Some(code), "{args:?}");
    }
    Ok(())
}

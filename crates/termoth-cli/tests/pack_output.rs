//! Output boundary of `termoth pack`: nothing hostile or secret reaches the terminal.
#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::process::Command;

#[test]
fn pack_output_never_leaks_secrets_or_terminal_controls() -> Result<(), Box<dyn Error>> {
    let config = std::env::temp_dir().join(format!("termoth-pack-output-{}", std::process::id()));
    let packs = config.join("termoth").join("packs");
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

    let cases: [(&[&str], i32); 7] = [
        (&["pack", "list"], 1),
        (&["pack", "list", "--json"], 1),
        (&["pack", "check", "good.toml"], 0),
        (&["pack", "check", "good.toml", "--json"], 0),
        (&["pack", "check", &hostile_file], 1),
        (&["pack", "check", &hostile_file, "--json"], 1),
        (&["pack", "check", "good.toml", &flag], 2),
    ];
    for (args, code) in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_termoth"))
            .args(args)
            .current_dir(&packs)
            .env("XDG_CONFIG_HOME", &config)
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
    }
    fs::remove_dir_all(&config)?;
    Ok(())
}

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use termoth_pty::{
    BoundedOutputQueue, ExitStatus, INHERITED_AGENT_SESSION_ENV_VARS, PtyConfig, PtyError, PtyRead,
    PtySession, PtySize, PtyState, discover_shells, is_scrubbed_nested_agent_env_key,
    stage_shell_integration_in,
};
#[cfg(unix)]
use termoth_pty::{SHELL_INTEGRATION_ENV_KEY, ShellKind};

fn strip_vt_escapes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    // CSI sequence: ESC [ <params/intermediates> <final 0x40..=0x7E>
                    i += 1;
                    while i < bytes.len() {
                        let b = bytes[i];
                        i += 1;
                        if (0x40..=0x7e).contains(&b) {
                            break;
                        }
                    }
                }
                b']' => {
                    // OSC sequence: ESC ] ... (BEL or ST)
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn read_until_contains(
    session: &PtySession,
    raw: &mut Vec<u8>,
    needle: &str,
    timeout: Duration,
) -> Result<String, Box<dyn Error>> {
    let deadline = Instant::now() + timeout;

    loop {
        let stripped = strip_vt_escapes(&String::from_utf8_lossy(raw));
        if stripped.contains(needle) {
            return Ok(stripped);
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "timed out waiting for '{needle}' in PTY output (captured: {stripped:?})"
            )
            .into());
        }

        match session.read_chunk_timeout(remaining) {
            PtyRead::Data(chunk) => raw.extend_from_slice(&chunk),
            PtyRead::Eof => {
                let final_stripped = strip_vt_escapes(&String::from_utf8_lossy(raw));
                if final_stripped.contains(needle) {
                    return Ok(final_stripped);
                }
                return Err(format!(
                    "PTY reached EOF before '{needle}' appeared (captured: {final_stripped:?})"
                )
                .into());
            }
            PtyRead::WouldBlock => {}
        }
    }
}

#[test]
fn pty_roundtrip_utf8_resize_and_exit_status_contract() -> Result<(), Box<dyn Error>> {
    if std::env::var_os("TERMOTH_ENV_SCRUB_CHILD_MODE").is_some() {
        return verify_inherited_claude_env_scrubbing_inside_pty();
    }

    // 1. Cross-platform shell discovery contract.
    let shells = discover_shells();
    assert!(
        !shells.is_empty(),
        "discover_shells() must find at least one shell on supported platforms"
    );
    assert!(
        shells[0].is_default,
        "first discovered shell must be marked as default"
    );

    // 2. Redacted Debug & nested-agent env scrub predicate contract.
    let canary_secret = "termoth-redaction-canary-9f3a";
    let redacted_cfg = PtyConfig {
        env: vec![("TERMOTH_ENV_CANARY".to_owned(), canary_secret.to_owned())],
        ..PtyConfig::default()
    };
    let debug_text = format!("{redacted_cfg:?}");
    assert!(debug_text.contains("TERMOTH_ENV_CANARY"));
    assert!(debug_text.contains("[REDACTED]"));
    assert!(!debug_text.contains(canary_secret));
    for var in INHERITED_AGENT_SESSION_ENV_VARS {
        assert!(
            is_scrubbed_nested_agent_env_key(var),
            "expected `{var}` to be recognized as a scrubbed nested-agent env key"
        );
    }
    assert!(!is_scrubbed_nested_agent_env_key("TERMOTH_EXPLICIT_PROBE"));

    // Reject NUL bytes and '=' in env keys/values before spawn.
    for invalid_env in [
        ("BAD=KEY", "ok"),
        ("BAD\0KEY", "ok"),
        ("OK_KEY", "bad\0val"),
        ("", "ok"),
    ] {
        let bad_cfg = PtyConfig {
            env: vec![(invalid_env.0.to_owned(), invalid_env.1.to_owned())],
            ..PtyConfig::default()
        };
        assert!(matches!(
            bad_cfg.validate(),
            Err(PtyError::InvalidConfig(_))
        ));
    }

    // End-to-end inherited nested coding-agent & launcher env scrubbing + explicit override
    // restoration in real spawned child processes (race-free via subprocess re-exec).
    let exe = std::env::current_exe()?;
    let mut scrub_cmd = std::process::Command::new(exe);
    scrub_cmd
        .args([
            "--exact",
            "pty_roundtrip_utf8_resize_and_exit_status_contract",
            "--test-threads=1",
        ])
        .env("TERMOTH_ENV_SCRUB_CHILD_MODE", "1")
        .env("CLAUDE_CODE_CUSTOM_NESTED", "leaked_parent_custom_val")
        .env("TERMOTH_KEEP_INHERITED", "kept_parent_val");
    for var in INHERITED_AGENT_SESSION_ENV_VARS {
        scrub_cmd.env(var, format!("leaked_parent_{var}"));
    }
    let scrub_out = scrub_cmd.output()?;
    assert!(
        scrub_out.status.success(),
        "end-to-end inherited env scrubbing subprocess failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&scrub_out.stdout),
        String::from_utf8_lossy(&scrub_out.stderr),
    );

    // 3. Interactive PTY spawn -> UTF-8 input/output roundtrip -> explicit env override ->
    //    resize -> clean exit code 0 contract.
    let mut cfg = PtyConfig {
        size: PtySize::new(80, 24),
        env: vec![
            (
                "TERMOTH_EXPLICIT_PROBE".to_owned(),
                "explicit_override_ok".to_owned(),
            ),
            (
                "CLAUDE_CODE_CHILD_SESSION".to_owned(),
                "explicit_kept".to_owned(),
            ),
        ],
        clear_inherited_claude_env: true,
        ..PtyConfig::default()
    };

    #[cfg(unix)]
    {
        cfg.program = Some("/bin/sh".to_owned());
    }
    #[cfg(windows)]
    {
        cfg.program = Some("cmd.exe".to_owned());
        cfg.args = vec![
            "/Q".to_owned(),
            "/K".to_owned(),
            "chcp 65001 >nul".to_owned(),
        ];
    }

    let session = PtySession::spawn(cfg)?;
    assert_eq!(session.state(), PtyState::Running);
    let writer = session.writer();
    let mut captured = Vec::new();

    #[cfg(unix)]
    writer.write_all(b"printf '%s%s\\n' 'TERMOTH_RT_' 'OK_\xc3\xa9\xe2\x9c\x93'\n")?;
    #[cfg(windows)]
    writer.write_all(b"echo TERMOTH_RT_^OK_\xc3\xa9\xe2\x9c\x93\r")?;

    let _ = read_until_contains(
        &session,
        &mut captured,
        "TERMOTH_RT_OK_\u{00e9}\u{2713}",
        Duration::from_secs(10),
    )?;

    #[cfg(unix)]
    writer.write_all(
        b"printf '%s=%s\\n' \"$TERMOTH_EXPLICIT_PROBE\" \"$CLAUDE_CODE_CHILD_SESSION\"\n",
    )?;
    #[cfg(windows)]
    writer.write_all(b"echo %TERMOTH_EXPLICIT_PROBE%=%CLAUDE_CODE_CHILD_SESSION%\r")?;

    let _ = read_until_contains(
        &session,
        &mut captured,
        "explicit_override_ok=explicit_kept",
        Duration::from_secs(10),
    )?;

    // While it draws a prompt, bash reads the terminal size and writes it back, which can
    // undo a resize made in between. Keep it in `read` until the size is checked.
    #[cfg(unix)]
    {
        writer.write_all(b"printf 'TERMOTH_%s\\n' WAITING; read -r go; exit 0\n")?;
        let _ = read_until_contains(
            &session,
            &mut captured,
            "TERMOTH_WAITING",
            Duration::from_secs(10),
        )?;
    }

    // Resize validation & live resize contract.
    assert!(matches!(
        writer.resize(PtySize::new(0, 24)),
        Err(PtyError::InvalidConfig(_))
    ));
    writer.resize(PtySize::new(112, 34))?;
    let resized = session.size()?;
    assert_eq!(resized.cols, 112);
    assert_eq!(resized.rows, 34);

    // Graceful exit status 0.
    #[cfg(unix)]
    writer.write_all(b"\n")?;
    #[cfg(windows)]
    writer.write_all(b"exit 0\r")?;

    let exit_zero = session
        .wait_timeout(Duration::from_secs(10))?
        .ok_or("interactive shell did not exit within 10s")?;
    assert_eq!(exit_zero, ExitStatus::exited(0));
    assert!(exit_zero.success());

    let reaped_zero = session.close()?;
    assert_eq!(reaped_zero, ExitStatus::exited(0));
    assert_eq!(session.state(), PtyState::Reaped);

    // 4. Non-zero exit status contract (exit code 42).
    let mut nz_cfg = PtyConfig::default();
    #[cfg(unix)]
    {
        nz_cfg.program = Some("/bin/sh".to_owned());
        nz_cfg.args = vec!["-c".to_owned(), "exit 42".to_owned()];
    }
    #[cfg(windows)]
    {
        nz_cfg.program = Some("cmd.exe".to_owned());
        nz_cfg.args = vec!["/C".to_owned(), "exit 42".to_owned()];
    }

    let nz_session = PtySession::spawn(nz_cfg)?;
    let exit_nz = nz_session
        .wait_timeout(Duration::from_secs(10))?
        .ok_or("non-zero child did not exit within 10s")?;
    assert_eq!(exit_nz.code, Some(42));
    assert!(!exit_nz.success());

    let reaped_nz = nz_session.close()?;
    assert_eq!(reaped_nz.code, Some(42));
    assert_eq!(nz_session.state(), PtyState::Reaped);

    Ok(())
}

fn verify_inherited_claude_env_scrubbing_inside_pty() -> Result<(), Box<dyn Error>> {
    for var in INHERITED_AGENT_SESSION_ENV_VARS {
        let expected = format!("leaked_parent_{var}");
        assert_eq!(
            std::env::var(var).as_deref(),
            Ok(expected.as_str()),
            "test subprocess did not inherit `{var}`"
        );
    }
    assert_eq!(
        std::env::var("CLAUDE_CODE_CUSTOM_NESTED").as_deref(),
        Ok("leaked_parent_custom_val")
    );

    // 1. Default PtyConfig strips ALL `INHERITED_AGENT_SESSION_ENV_VARS` + `CLAUDE_CODE_*`
    //    while preserving unrelated inherited variables.
    let mut cfg = PtyConfig {
        clear_inherited_claude_env: true,
        ..PtyConfig::default()
    };

    #[cfg(unix)]
    {
        let mut script = String::new();
        for var in INHERITED_AGENT_SESSION_ENV_VARS
            .iter()
            .copied()
            .chain(std::iter::once("CLAUDE_CODE_CUSTOM_NESTED"))
        {
            script.push_str(&format!(r#"[ -z "${{{var}+x}}" ] || echo "LEAK:{var}"; "#));
        }
        script.push_str(r#"printf 'SCRUB_DONE=%s\n' "$TERMOTH_KEEP_INHERITED""#);
        cfg.program = Some("/bin/sh".to_owned());
        cfg.args = vec!["-c".to_owned(), script];
    }
    #[cfg(windows)]
    {
        let mut script = String::new();
        for var in INHERITED_AGENT_SESSION_ENV_VARS
            .iter()
            .copied()
            .chain(std::iter::once("CLAUDE_CODE_CUSTOM_NESTED"))
        {
            script.push_str(&format!("(if defined {var} echo LEAK:{var}) & "));
        }
        script.push_str("echo SCRUB_DONE=%TERMOTH_KEEP_INHERITED%");
        cfg.program = Some("cmd.exe".to_owned());
        cfg.args = vec!["/Q".to_owned(), "/C".to_owned(), script];
    }

    let session = PtySession::spawn(cfg)?;
    let mut captured = Vec::new();
    let stripped = read_until_contains(
        &session,
        &mut captured,
        "SCRUB_DONE=kept_parent_val",
        Duration::from_secs(10),
    )?;
    let _ = session.close()?;

    assert!(
        !stripped.contains("LEAK:"),
        "one or more inherited nested-agent env vars leaked into child PTY (output: {stripped:?})"
    );
    assert!(
        !stripped.contains("leaked_parent_"),
        "inherited leaked_parent_* value reached child PTY (output: {stripped:?})"
    );

    // 2. Explicit `PtyConfig::env` overrides take precedence and restore specified variables
    //    while non-overridden nested-agent variables remain stripped.
    let mut override_cfg = PtyConfig {
        clear_inherited_claude_env: true,
        env: vec![
            ("MTHOP_SESSION".to_owned(), "override_mthop".to_owned()),
            (
                "ANTIGRAVITY_CONVERSATION_ID".to_owned(),
                "override_ag".to_owned(),
            ),
            ("CLAUDECODE".to_owned(), "override_cc".to_owned()),
            ("CODEX_THREAD_ID".to_owned(), "override_codex".to_owned()),
        ],
        ..PtyConfig::default()
    };

    #[cfg(unix)]
    {
        override_cfg.program = Some("/bin/sh".to_owned());
        override_cfg.args = vec![
            "-c".to_owned(),
            concat!(
                r#"[ -z "${MTHOP_LAUNCHER+x}" ] || echo "LEAK:MTHOP_LAUNCHER"; "#,
                r#"[ -z "${CODEX_SANDBOX+x}" ] || echo "LEAK:CODEX_SANDBOX"; "#,
                r#"printf 'OVERRIDE_OK=%s,%s,%s,%s\n' "$MTHOP_SESSION" "$ANTIGRAVITY_CONVERSATION_ID" "$CLAUDECODE" "$CODEX_THREAD_ID""#,
            )
            .to_owned(),
        ];
    }
    #[cfg(windows)]
    {
        override_cfg.program = Some("cmd.exe".to_owned());
        override_cfg.args = vec![
            "/Q".to_owned(),
            "/C".to_owned(),
            concat!(
                "(if defined MTHOP_LAUNCHER echo LEAK:MTHOP_LAUNCHER) & ",
                "(if defined CODEX_SANDBOX echo LEAK:CODEX_SANDBOX) & ",
                "echo OVERRIDE_OK=%MTHOP_SESSION%,%ANTIGRAVITY_CONVERSATION_ID%,%CLAUDECODE%,%CODEX_THREAD_ID%",
            )
            .to_owned(),
        ];
    }

    let override_session = PtySession::spawn(override_cfg)?;
    let mut override_captured = Vec::new();
    let override_stripped = read_until_contains(
        &override_session,
        &mut override_captured,
        "OVERRIDE_OK=override_mthop,override_ag,override_cc,override_codex",
        Duration::from_secs(10),
    )?;
    let _ = override_session.close()?;

    assert!(
        !override_stripped.contains("LEAK:"),
        "non-overridden nested-agent env var leaked during override check (output: {override_stripped:?})"
    );

    Ok(())
}

#[cfg(unix)]
#[test]
fn pty_unix_grandchild_holding_slave_does_not_hang_close() -> Result<(), Box<dyn Error>> {
    let cfg = PtyConfig {
        program: Some("/bin/sh".to_owned()),
        args: vec!["-c".to_owned(), "sleep 30 & exit 0".to_owned()],
        grace_period_ms: 200,
        ..PtyConfig::default()
    };

    let session = PtySession::spawn(cfg)?;
    let exit_status = session
        .wait_timeout(Duration::from_secs(5))?
        .ok_or("parent shell did not exit within 5s")?;
    assert_eq!(exit_status, ExitStatus::exited(0));

    let started = Instant::now();
    let closed_status = session.close()?;
    let elapsed = started.elapsed();

    assert_eq!(closed_status, ExitStatus::exited(0));
    assert_eq!(session.state(), PtyState::Reaped);
    assert!(
        elapsed < Duration::from_secs(5),
        "close() hung waiting on orphaned grandchild holding slave PTY (took {elapsed:?})"
    );
    Ok(())
}

/// One real process per case, told apart as closing does: what a person left apart from the shell
/// is named, however detached; a worker shaped as powerlevel10k's is not. Closing ends each, also
/// when it ignores the polite signals.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn pty_unix_close_names_each_job_but_not_a_worker_and_ends_them_all() -> Result<(), Box<dyn Error>>
{
    let cases = [
        (r#"sh -c "$stay" "$0" &"#, true),
        (r#"sh -c "$stay" "$0" >/dev/null 2>&1 &"#, true),
        (r#"nohup sh -c "$stay" "$0" &"#, true),
        (r#"sh -c "$stay" "$0" </dev/null >log 2>&1 &"#, true),
        // A worker: its own group, no input, and the shell reads what it writes.
        (
            r#"exec 3< <(set -m; sh -c "$stay" "$0" </dev/null 2>/dev/null &)"#,
            false,
        ),
    ];
    for (case, asks) in cases {
        let dir = TempTestDir::new("jobs")?;
        let pid_file = dir.path().join("pid");
        // The program writes its id once its redirections are done.
        let script = format!(
            r#"cd "$1" || exit
            set -m
            stay='trap "" HUP TERM; echo $$ > "$0"; exec sleep 60'
            {case}
            read -r _"#
        );
        let cfg = PtyConfig {
            program: Some("/bin/bash".to_owned()),
            args: vec![
                "-c".to_owned(),
                script,
                pid_file.display().to_string(),
                dir.path().display().to_string(),
            ],
            grace_period_ms: 300,
            ..PtyConfig::default()
        };
        let session = PtySession::spawn(cfg)?;
        let shell = session.pid().ok_or("no shell pid")?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid: u32 = loop {
            let text = fs::read_to_string(&pid_file).unwrap_or_default();
            if text.ends_with('\n')
                && let Ok(pid) = text.trim().parse()
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "{case}: did not start");
            thread::sleep(Duration::from_millis(10));
        };
        let job = || {
            let found = termoth_pty::shell_jobs(&[shell]).remove(&shell);
            found.and_then(|found| found.job).map(|job| job.name)
        };
        if asks {
            while job().as_deref() != Some("sleep") {
                assert!(Instant::now() < deadline, "{case}: not named");
                thread::sleep(Duration::from_millis(10));
            }
        } else {
            assert_eq!(job(), None, "{case}");
        }

        session.close()?;

        while termoth_pty::process_exists(pid) {
            assert!(Instant::now() < deadline, "{case}: outlived the close");
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

/// `nohup x &` then `exit`: the output can end before the shell is reaped, and what the person
/// left running must stay.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn pty_unix_a_shell_that_ends_by_itself_leaves_its_jobs() -> Result<(), Box<dyn Error>> {
    let pid_file = std::env::temp_dir().join(format!("tm-left-{}", std::process::id()));
    let script = r#"set -m
        sleep 60 </dev/null >/dev/null 2>&1 &
        echo $! > "$0""#;
    let cfg = PtyConfig {
        program: Some("/bin/bash".to_owned()),
        args: vec![
            "-c".to_owned(),
            script.to_owned(),
            pid_file.display().to_string(),
        ],
        grace_period_ms: 5_000,
        ..PtyConfig::default()
    };
    let session = PtySession::spawn(cfg)?;
    while session.read_chunk().is_some() {}

    session.close_ended(Duration::from_secs(5))?;

    let job: u32 = fs::read_to_string(&pid_file)?.trim().parse()?;
    let left = termoth_pty::process_exists(job);
    std::process::Command::new("kill")
        .arg(job.to_string())
        .status()?;
    fs::remove_file(&pid_file)?;
    assert!(left, "the job was ended with a shell nobody closed");
    Ok(())
}

/// Linux does not end a blocked PTY write when the child dies, so the close has to.
#[cfg(target_os = "linux")]
#[test]
fn pty_linux_close_ends_a_write_blocked_on_a_full_input_buffer() -> Result<(), Box<dyn Error>> {
    /// Kills every process with the marker in its command line, also when the test fails.
    struct Leftovers(String);
    impl Drop for Leftovers {
        fn drop(&mut self) {
            let Ok(processes) = fs::read_dir("/proc") else {
                return;
            };
            for process in processes.flatten() {
                let command = fs::read(process.path().join("cmdline")).unwrap_or_default();
                if String::from_utf8_lossy(&command).contains(&self.0) {
                    let _ = std::process::Command::new("kill")
                        .arg("-KILL")
                        .arg(process.file_name())
                        .status();
                }
            }
        }
    }

    // A sleep of about 30 s that no other process asks for. Declared before the session, so
    // that the session is closed first and can start nothing after the sweep.
    let leftovers = Leftovers(format!("30.{:010}", std::process::id()));
    // `setsid` puts the survivor, which keeps the terminal open, out of reach of the close's
    // signals. The child reads one byte and no more.
    let script = format!(
        "stty raw -echo; setsid sh -c 'printf \"ready;\"; exec sleep {marker}' & \
         head -c 1 >/dev/null; printf 'got;'; exec sleep {marker}",
        marker = leftovers.0
    );
    let cfg = PtyConfig {
        program: Some("/bin/sh".to_owned()),
        args: vec!["-c".to_owned(), script],
        grace_period_ms: 200,
        ..PtyConfig::default()
    };
    let session = PtySession::spawn(cfg)?;
    let mut output = Vec::new();
    read_until_contains(&session, &mut output, "ready;", Duration::from_secs(5))?;

    let writer = session.writer();
    let (thread_tx, thread_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = thread_tx.send(fs::read_link("/proc/thread-self"));
        done_tx.send(writer.write_all(&vec![b'x'; 1 << 20]))
    });
    let stat = Path::new("/proc")
        .join(thread_rx.recv_timeout(Duration::from_secs(5))??)
        .join("stat");

    // The child got a byte, so the write has started, and a megabyte cannot fit: once its
    // thread sleeps, it is waiting for room.
    read_until_contains(&session, &mut output, "got;", Duration::from_secs(5))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fs::read_to_string(&stat)?.contains(") S ") {
        if Instant::now() >= deadline {
            return Err("the writing thread never waited for room".into());
        }
        thread::yield_now();
    }
    assert!(done_rx.try_recv().is_err(), "the write did not block");

    session.close()?;
    let written = done_rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "write_all was still blocked after close")?;
    assert!(
        written.is_err(),
        "unread input cannot all have been written"
    );
    Ok(())
}

#[test]
fn pty_drain_on_close_stress_and_double_close_idempotency() -> Result<(), Box<dyn Error>> {
    const CYCLES: usize = 20;

    for cycle in 0..CYCLES {
        let mut cfg = PtyConfig {
            grace_period_ms: 150,
            high_water_bytes: 16 * 1024,
            low_water_bytes: 4 * 1024,
            ..PtyConfig::default()
        };

        #[cfg(unix)]
        {
            cfg.program = Some("/bin/sh".to_owned());
            cfg.args = vec![
                "-c".to_owned(),
                "i=0; while true; do echo NOISY_STRESS_LINE_$i; i=$((i+1)); done".to_owned(),
            ];
        }
        #[cfg(windows)]
        {
            cfg.program = Some("cmd.exe".to_owned());
            cfg.args = vec![
                "/Q".to_owned(),
                "/C".to_owned(),
                "for /L %i in (1,1,100000) do @echo NOISY_STRESS_LINE_%i".to_owned(),
            ];
        }

        let session = PtySession::spawn(cfg)?;
        let writer = session.writer();

        // Confirm child is actively emitting output before closing mid-stream without draining.
        match session.read_chunk_timeout(Duration::from_secs(10)) {
            PtyRead::Data(bytes) if !bytes.is_empty() => {}
            other => {
                return Err(format!(
                    "cycle {cycle}: expected live noisy output chunk before close, got {other:?}"
                )
                .into());
            }
        }

        let first_status = session.close()?;
        assert_eq!(session.state(), PtyState::Reaped);

        // Explicit double-close and writer close idempotency: must never panic or double-free.
        let second_status = session.close()?;
        assert_eq!(first_status, second_status);
        writer.try_close()?;
        assert!(writer.is_closed());
        assert!(matches!(writer.write_all(b"x"), Err(PtyError::Closed)));
        assert!(matches!(
            writer.resize(PtySize::new(90, 30)),
            Err(PtyError::Closed)
        ));
    }

    Ok(())
}

#[test]
fn pty_bounded_backpressure_watermark_contract() -> Result<(), Box<dyn Error>> {
    // Part A: Exact byte-for-byte hysteresis & lossless delivery on BoundedOutputQueue.
    {
        const HIGH: usize = 8 * 1024;
        const LOW: usize = 2 * 1024;
        const CHUNK: usize = 2 * 1024;
        const TOTAL: usize = 64 * 1024;

        let queue = Arc::new(BoundedOutputQueue::new(HIGH, LOW));
        let expected: Vec<u8> = (0..TOTAL).map(|i| ((i * 31 + 7) % 251) as u8).collect();

        let producer_q = Arc::clone(&queue);
        let producer_data = expected.clone();
        let producer = thread::spawn(move || {
            for slice in producer_data.chunks(CHUNK) {
                producer_q.wait_while_paused();
                producer_q.push(slice.to_vec());
            }
            producer_q.mark_eof(None);
        });

        assert!(
            queue.wait_until_paused(Duration::from_secs(5)),
            "producer must pause once buffered_bytes reaches high_water_bytes"
        );
        let paused_stats = queue.stats();
        assert!(paused_stats.paused);
        assert!(paused_stats.buffered_bytes >= HIGH);
        assert!(paused_stats.pause_events >= 1);

        // Pop one 2 KiB chunk (buffered drops to 6 KiB > 2 KiB low water): must stay paused.
        let mut received = Vec::with_capacity(TOTAL);
        match queue.pop_timeout(Duration::from_secs(5)) {
            PtyRead::Data(bytes) => received.extend_from_slice(&bytes),
            other => return Err(format!("expected queued chunk, got {other:?}").into()),
        }
        assert!(
            queue.stats().paused,
            "hysteresis violation: queue resumed before draining to low_water_bytes"
        );

        let mut saw_unpaused = false;
        loop {
            match queue.pop_timeout(Duration::from_secs(5)) {
                PtyRead::Data(bytes) => {
                    received.extend_from_slice(&bytes);
                    if !queue.stats().paused {
                        saw_unpaused = true;
                    }
                }
                PtyRead::Eof => break,
                PtyRead::WouldBlock => {
                    return Err("timed out draining BoundedOutputQueue after resume".into());
                }
            }
        }

        producer
            .join()
            .map_err(|_| "bounded queue producer thread panicked")?;
        assert!(
            saw_unpaused,
            "consumer draining below low_water must resume producer"
        );
        assert_eq!(
            received, expected,
            "all 64 KiB must arrive intact without loss"
        );
        assert_eq!(queue.stats().discarded_during_drain_bytes, 0);
    }

    // Part B: End-to-end real OS PTY backpressure watermark & decoupled writer contract.
    {
        const HIGH: usize = 8 * 1024;
        const LOW: usize = 2 * 1024;

        let mut cfg = PtyConfig {
            high_water_bytes: HIGH,
            low_water_bytes: LOW,
            grace_period_ms: 2_000,
            ..PtyConfig::default()
        };

        #[cfg(unix)]
        {
            cfg.program = Some("/bin/sh".to_owned());
            cfg.args = vec![
                "-c".to_owned(),
                "stty -echo 2>/dev/null; i=0; while [ $i -lt 1500 ]; do printf 'BP_LINE_%04d_XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX\\n' $i; i=$((i+1)); done; printf 'BP_DONE_SENTINEL\\n'"
                    .to_owned(),
            ];
        }
        #[cfg(windows)]
        {
            cfg.program = Some("cmd.exe".to_owned());
            cfg.args = vec![
                "/Q".to_owned(),
                "/C".to_owned(),
                "(for /L %i in (1,1,1500) do @echo BP_LINE_%i_XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX) & @echo BP_DONE_SENTINEL"
                    .to_owned(),
            ];
        }

        let session = PtySession::spawn(cfg)?;
        let writer = session.writer();

        assert!(
            session.wait_until_paused(Duration::from_secs(10)),
            "real PTY reader thread must pause at high_water_bytes"
        );
        let paused_stats = session.backpressure_stats();
        assert!(paused_stats.paused);
        assert!(paused_stats.pause_events >= 1);
        assert!(paused_stats.buffered_bytes >= HIGH);
        assert!(
            paused_stats.buffered_bytes <= HIGH + 4 * 1024,
            "buffered_bytes ({}) must stay strictly bounded near high_water_bytes ({HIGH})",
            paused_stats.buffered_bytes
        );

        // Writer operations must remain unblocked while output reading is paused.
        writer.resize(PtySize::new(96, 28))?;
        writer.write_all(b"ping")?;

        let deadline = Instant::now() + Duration::from_secs(15);
        let mut raw = Vec::new();
        let mut saw_unpaused = false;

        loop {
            let stripped = strip_vt_escapes(&String::from_utf8_lossy(&raw));
            if stripped.contains("BP_DONE_SENTINEL") {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "timed out waiting for BP_DONE_SENTINEL after resuming consumer (received {} bytes)",
                    raw.len()
                )
                .into());
            }
            match session.read_chunk_timeout(remaining) {
                PtyRead::Data(chunk) => {
                    raw.extend_from_slice(&chunk);
                    if !session.backpressure_stats().paused {
                        saw_unpaused = true;
                    }
                }
                PtyRead::Eof => break,
                PtyRead::WouldBlock => {}
            }
        }

        let stripped = strip_vt_escapes(&String::from_utf8_lossy(&raw));
        assert!(
            saw_unpaused || !session.backpressure_stats().paused,
            "resuming below low_water_bytes must unpause PTY reader"
        );
        assert!(
            stripped.contains("BP_DONE_SENTINEL"),
            "final sentinel must arrive after backpressure resumes"
        );

        #[cfg(unix)]
        {
            assert!(stripped.contains("BP_LINE_0000_"));
            assert!(stripped.contains("BP_LINE_1499_"));
            let line_count = stripped.matches("BP_LINE_").count();
            assert_eq!(
                line_count, 1500,
                "POSIX PTY backpressure must deliver all 1500 lines without dropping bytes"
            );
        }

        let exit_status = session
            .wait_timeout(Duration::from_secs(10))?
            .ok_or("backpressure child did not exit within 10s")?;
        assert!(exit_status.success());

        let reaped = session.close()?;
        assert!(reaped.success());
        assert_eq!(session.state(), PtyState::Reaped);
        assert_eq!(session.backpressure_stats().discarded_during_drain_bytes, 0);
    }

    Ok(())
}

#[test]
fn pty_overrides_inherited_dumb_term_and_honors_explicit_override() -> Result<(), Box<dyn Error>> {
    if std::env::var_os("TERMOTH_TERM_ENV_CHILD_MODE").is_some() {
        return verify_term_env_defaults_and_override_inside_pty();
    }

    let exe = std::env::current_exe()?;
    let output = std::process::Command::new(exe)
        .args([
            "--exact",
            "pty_overrides_inherited_dumb_term_and_honors_explicit_override",
            "--test-threads=1",
        ])
        .env("TERMOTH_TERM_ENV_CHILD_MODE", "1")
        .env("TERM", "dumb")
        .env("COLORTERM", "none")
        .env("TERM_PROGRAM", "foreign")
        .env("TERM_PROGRAM_VERSION", "legacy")
        .output()?;

    assert!(
        output.status.success(),
        "TERM env override subprocess failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(())
}

fn verify_term_env_defaults_and_override_inside_pty() -> Result<(), Box<dyn Error>> {
    assert_eq!(std::env::var("TERM").as_deref(), Ok("dumb"));

    let version = env!("CARGO_PKG_VERSION");

    // 1. Default PtyConfig overrides inherited TERM=dumb, COLORTERM, and TERM_PROGRAM.
    let mut default_cfg = PtyConfig::default();
    #[cfg(unix)]
    {
        default_cfg.program = Some("/bin/sh".to_owned());
        default_cfg.args = vec![
            "-c".to_owned(),
            r#"printf 'DEFAULT_ENV=%s,%s,%s,%s\n' "$TERM" "$COLORTERM" "$TERM_PROGRAM" "$TERM_PROGRAM_VERSION""#
                .to_owned(),
        ];
    }
    #[cfg(windows)]
    {
        default_cfg.program = Some("cmd.exe".to_owned());
        default_cfg.args = vec![
            "/Q".to_owned(),
            "/C".to_owned(),
            "echo DEFAULT_ENV=%TERM%,%COLORTERM%,%TERM_PROGRAM%,%TERM_PROGRAM_VERSION%".to_owned(),
        ];
    }

    let default_session = PtySession::spawn(default_cfg)?;
    let mut default_raw = Vec::new();
    let expected_default = format!("DEFAULT_ENV=xterm-256color,truecolor,Termoth,{version}");
    let _ = read_until_contains(
        &default_session,
        &mut default_raw,
        &expected_default,
        Duration::from_secs(10),
    )?;
    let _ = default_session.close()?;

    // 2. Explicit PtyConfig::env TERM override is honored while remaining defaults still apply.
    let mut explicit_cfg = PtyConfig {
        env: vec![("TERM".to_owned(), "vt220".to_owned())],
        ..PtyConfig::default()
    };
    #[cfg(unix)]
    {
        explicit_cfg.program = Some("/bin/sh".to_owned());
        explicit_cfg.args = vec![
            "-c".to_owned(),
            r#"printf 'EXPLICIT_ENV=%s,%s,%s,%s\n' "$TERM" "$COLORTERM" "$TERM_PROGRAM" "$TERM_PROGRAM_VERSION""#
                .to_owned(),
        ];
    }
    #[cfg(windows)]
    {
        explicit_cfg.program = Some("cmd.exe".to_owned());
        explicit_cfg.args = vec![
            "/Q".to_owned(),
            "/C".to_owned(),
            "echo EXPLICIT_ENV=%TERM%,%COLORTERM%,%TERM_PROGRAM%,%TERM_PROGRAM_VERSION%".to_owned(),
        ];
    }

    let explicit_session = PtySession::spawn(explicit_cfg)?;
    let mut explicit_raw = Vec::new();
    let expected_explicit = format!("EXPLICIT_ENV=vt220,truecolor,Termoth,{version}");
    let _ = read_until_contains(
        &explicit_session,
        &mut explicit_raw,
        &expected_explicit,
        Duration::from_secs(10),
    )?;
    let _ = explicit_session.close()?;

    Ok(())
}

static SHELL_INT_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(tag: &str) -> Result<Self, Box<dyn Error>> {
        let seq = SHELL_INT_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("termoth-pty-si-{}-{seq}-{tag}", std::process::id()));
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(unix)]
fn read_until_raw_contains(
    session: &PtySession,
    raw: &mut Vec<u8>,
    needle: &[u8],
    timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + timeout;
    loop {
        if contains_subslice(raw, needle) {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "timed out waiting for raw marker {:?} (captured {} bytes: {:?})",
                String::from_utf8_lossy(needle),
                raw.len(),
                String::from_utf8_lossy(raw),
            )
            .into());
        }
        match session.read_chunk_timeout(remaining) {
            PtyRead::Data(chunk) => raw.extend_from_slice(&chunk),
            PtyRead::Eof => {
                if contains_subslice(raw, needle) {
                    return Ok(());
                }
                return Err(format!(
                    "PTY reached EOF before raw marker {:?} appeared (captured: {:?})",
                    String::from_utf8_lossy(needle),
                    String::from_utf8_lossy(raw),
                )
                .into());
            }
            PtyRead::WouldBlock => {}
        }
    }
}

#[cfg(unix)]
fn find_bash_44_plus() -> Option<String> {
    let mut candidates = Vec::new();
    for shell in discover_shells() {
        if shell.kind == ShellKind::Bash {
            candidates.push(shell.path);
        }
    }
    for extra in [
        "/opt/homebrew/bin/bash",
        "/usr/local/bin/bash",
        "/usr/bin/bash",
        "/bin/bash",
    ] {
        let p = PathBuf::from(extra);
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    }

    for candidate in candidates {
        let Ok(out) = std::process::Command::new(&candidate)
            .args([
                "-c",
                "(( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) ))",
            ])
            .output()
        else {
            continue;
        };
        if out.status.success() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

#[test]
fn pty_shell_integration_staging_security_opt_out_and_zsh_osc133_contract()
-> Result<(), Box<dyn Error>> {
    // 1. Owner-only staging permissions (0700 dirs, 0600 files on Unix) and idempotency.
    let sandbox = TempTestDir::new("stage")?;
    let stage_root = sandbox.path().join("shell-integration");
    let staged = stage_shell_integration_in(&stage_root)?;
    let staged_again = stage_shell_integration_in(&stage_root)?;
    assert_eq!(staged, staged_again);
    assert_eq!(staged.fish_data_dir, staged.root.join("fish-xdg"));

    let expected_dirs = [
        staged.root.clone(),
        staged.zsh_dir.clone(),
        staged.root.join("bash"),
        staged.fish_data_dir.clone(),
        staged.fish_data_dir.join("fish"),
        staged.fish_data_dir.join("fish").join("vendor_conf.d"),
        staged.root.join("pwsh"),
    ];
    let expected_files = [
        staged.zsh_dir.join(".zshenv"),
        staged.zsh_dir.join(".zprofile"),
        staged.zsh_dir.join(".zshrc"),
        staged.bash_init.clone(),
        staged
            .fish_data_dir
            .join("fish")
            .join("vendor_conf.d")
            .join("termoth-integration.fish"),
        staged.pwsh_script.clone(),
    ];

    for dir in &expected_dirs {
        let meta = fs::symlink_metadata(dir)?;
        assert!(!meta.file_type().is_symlink());
        assert!(meta.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                meta.permissions().mode() & 0o7777,
                0o700,
                "staged directory `{}` must enforce exact 0o700 permissions",
                dir.display()
            );
        }
    }

    for file in &expected_files {
        let meta = fs::symlink_metadata(file)?;
        assert!(!meta.file_type().is_symlink());
        assert!(meta.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                meta.permissions().mode() & 0o7777,
                0o600,
                "staged script `{}` must enforce exact 0o600 permissions",
                file.display()
            );
        }
    }

    // 2. Staging security contracts: symlink refusal, wide-mode dir/file refusal without silent
    //    chmod, hardlink refusal (`nlink > 1`), and unexpected startup file refusal.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};

        let decoy_dir = sandbox.path().join("decoy-dir");
        fs::create_dir(&decoy_dir)?;

        let sym_root = sandbox.path().join("sym-root");
        symlink(&decoy_dir, &sym_root)?;
        assert!(
            stage_shell_integration_in(&sym_root).is_err(),
            "staging must refuse symlinked root directory"
        );
        assert!(fs::read_dir(&decoy_dir)?.next().is_none());

        let sub_case = sandbox.path().join("sub-case");
        fs::DirBuilder::new().mode(0o700).create(&sub_case)?;
        symlink(&decoy_dir, sub_case.join("zsh"))?;
        assert!(
            stage_shell_integration_in(&sub_case).is_err(),
            "staging must refuse symlinked shell subdirectory"
        );
        assert!(fs::read_dir(&decoy_dir)?.next().is_none());

        let file_case = sandbox.path().join("file-case");
        fs::DirBuilder::new().mode(0o700).create(&file_case)?;
        let file_case_zsh = file_case.join("zsh");
        fs::DirBuilder::new().mode(0o700).create(&file_case_zsh)?;
        let decoy_file = sandbox.path().join("decoy-file");
        fs::write(&decoy_file, b"DO_NOT_OVERWRITE")?;
        symlink(&decoy_file, file_case_zsh.join(".zshrc"))?;
        assert!(
            stage_shell_integration_in(&file_case).is_err(),
            "staging must refuse symlinked script target"
        );
        assert_eq!(fs::read(&decoy_file)?, b"DO_NOT_OVERWRITE");

        // Pre-existing 0777 directory must be rejected without silently chmod-ing it.
        let wide_dir = sandbox.path().join("wide-dir");
        fs::create_dir(&wide_dir)?;
        fs::set_permissions(&wide_dir, fs::Permissions::from_mode(0o777))?;
        assert!(
            stage_shell_integration_in(&wide_dir).is_err(),
            "staging must refuse pre-existing 0777 directory"
        );
        assert_eq!(
            fs::symlink_metadata(&wide_dir)?.permissions().mode() & 0o7777,
            0o777,
            "staging must not silently chmod rejected pre-existing directory"
        );

        // Pre-existing 0644 target file must be rejected without silently chmod-ing it.
        let wide_file_root = sandbox.path().join("wide-file-root");
        let _ = stage_shell_integration_in(&wide_file_root)?;
        let wide_zshrc = wide_file_root.join("zsh").join(".zshrc");
        fs::set_permissions(&wide_zshrc, fs::Permissions::from_mode(0o644))?;
        assert!(
            stage_shell_integration_in(&wide_file_root).is_err(),
            "staging must refuse pre-existing 0644 target file"
        );
        assert_eq!(
            fs::symlink_metadata(&wide_zshrc)?.permissions().mode() & 0o7777,
            0o644,
            "staging must not silently chmod rejected pre-existing file"
        );

        // Hardlinked target file (`nlink > 1`) inside a 0700 directory must be rejected.
        let hl_root = sandbox.path().join("hardlink-root");
        fs::DirBuilder::new().mode(0o700).create(&hl_root)?;
        let hl_zsh = hl_root.join("zsh");
        fs::DirBuilder::new().mode(0o700).create(&hl_zsh)?;
        let hl_source = sandbox.path().join("hardlink-source");
        let _ = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&hl_source)?;
        fs::hard_link(&hl_source, hl_zsh.join(".zshrc"))?;
        assert!(
            stage_shell_integration_in(&hl_root).is_err(),
            "staging must refuse hardlinked target file (nlink > 1)"
        );
    }

    // Defense-in-depth: benign stray Zsh history files self-heal, while symlinks, directories,
    // and unexpected startup files inside `zsh/` or `fish-xdg/fish/vendor_conf.d/` fail staging.
    {
        let extra_root = sandbox.path().join("extra-entry-root");
        let _ = stage_shell_integration_in(&extra_root)?;
        let extra_zsh = extra_root.join("zsh");

        let stray_hist = extra_zsh.join(".zsh_history");
        let stray_lock = extra_zsh.join(".zsh_history.LOCK");
        let stray_new = extra_zsh.join(".zsh_history.new");
        fs::write(&stray_hist, b": 1700000000:0;echo stray\n")?;
        fs::write(&stray_lock, b"")?;
        fs::write(&stray_new, b"")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&stray_hist, fs::Permissions::from_mode(0o600))?;
            fs::set_permissions(&stray_lock, fs::Permissions::from_mode(0o600))?;
            fs::set_permissions(&stray_new, fs::Permissions::from_mode(0o600))?;
        }
        let _ = stage_shell_integration_in(&extra_root)?;
        assert!(
            fs::symlink_metadata(&stray_hist).is_err(),
            "staging must self-heal benign regular .zsh_history in zsh/"
        );
        assert!(
            fs::symlink_metadata(&stray_lock).is_err(),
            "staging must self-heal benign regular .zsh_history.LOCK in zsh/"
        );
        assert!(
            fs::symlink_metadata(&stray_new).is_err(),
            "staging must self-heal benign regular .zsh_history.new in zsh/"
        );

        // Directory masquerading as `.zsh_history` must NOT be removed and must fail staging.
        fs::create_dir(&stray_hist)?;
        assert!(
            stage_shell_integration_in(&extra_root).is_err(),
            "staging must reject directory named .zsh_history in zsh/"
        );
        assert!(fs::symlink_metadata(&stray_hist)?.is_dir());
        fs::remove_dir(&stray_hist)?;

        // Symlinked `.zsh_history` must NOT be removed and must fail staging.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let hist_decoy = sandbox.path().join("hist-decoy");
            fs::write(&hist_decoy, b"KEEP_ME")?;
            symlink(&hist_decoy, &stray_hist)?;
            assert!(
                stage_shell_integration_in(&extra_root).is_err(),
                "staging must reject symlinked .zsh_history in zsh/"
            );
            assert!(fs::symlink_metadata(&stray_hist)?.file_type().is_symlink());
            assert_eq!(fs::read(&hist_decoy)?, b"KEEP_ME");
            fs::remove_file(&stray_hist)?;
        }

        let unexpected_zlogin = extra_zsh.join(".zlogin");
        fs::write(&unexpected_zlogin, b"# unexpected\n")?;
        assert!(
            stage_shell_integration_in(&extra_root).is_err(),
            "staging must reject unexpected entry in zsh/"
        );
        fs::remove_file(&unexpected_zlogin)?;

        let unexpected_fish = extra_root
            .join("fish-xdg")
            .join("fish")
            .join("vendor_conf.d")
            .join("unexpected.fish");
        fs::write(&unexpected_fish, b"# unexpected\n")?;
        assert!(
            stage_shell_integration_in(&extra_root).is_err(),
            "staging must reject unexpected entry in fish-xdg/fish/vendor_conf.d/"
        );
    }

    #[cfg(unix)]
    let tricky_cwd = {
        let dir = sandbox.path().join("dir with space #hash %pct caf\u{00f8}");
        fs::create_dir(&dir)?;
        dir
    };

    // 3. End-to-end interactive Zsh contract: preserves user ZDOTDIR + user rc files + HISTFILE,
    //    guards trailing odd `%` in PS1, emits OSC 133 A(redraw=1)/B/C/D and percent-encoded
    //    OSC 7 for space/#/ %/UTF-8 paths, and cleanly honors TERMOTH_SHELL_INTEGRATION=0.
    #[cfg(unix)]
    if let Some(zsh_info) = discover_shells()
        .into_iter()
        .find(|s| s.kind == ShellKind::Zsh)
    {
        let user_zdot = sandbox.path().join("user-zdot");
        fs::create_dir(&user_zdot)?;
        fs::write(
            user_zdot.join(".zshenv"),
            concat!(
                "export TERMOTH_TEST_ZSHENV=env_ok\n",
                "if [[ -n \"${TERMOTH_TEST_SET_HISTFILE:-}\" ]]; then\n",
                "  HISTFILE=\"$TERMOTH_TEST_SET_HISTFILE\"\n",
                "fi\n",
            ),
        )?;
        fs::write(
            user_zdot.join(".zshrc"),
            concat!(
                "export TERMOTH_TEST_ZSHRC=rc_ok\n",
                "HISTSIZE=100\n",
                "SAVEHIST=100\n",
                "PS1='TERMOTH_ZPROMPT%'\n",
            ),
        )?;
        let user_zdot_str = user_zdot.to_string_lossy().into_owned();
        let custom_hist_str = user_zdot
            .join("custom.zsh_history")
            .to_string_lossy()
            .into_owned();
        let zsh_program = zsh_info.path.to_string_lossy().into_owned();

        // 3a. Enabled: ZDOTDIR & custom HISTFILE restored, user rc ran, OSC 133 & OSC 7 emitted.
        let enabled_cfg = PtyConfig {
            program: Some(zsh_program.clone()),
            cwd: Some(tricky_cwd.clone()),
            size: PtySize::new(200, 24),
            env: vec![
                ("ZDOTDIR".to_owned(), user_zdot_str.clone()),
                (
                    "TERMOTH_TEST_SET_HISTFILE".to_owned(),
                    custom_hist_str.clone(),
                ),
                (SHELL_INTEGRATION_ENV_KEY.to_owned(), "1".to_owned()),
            ],
            ..PtyConfig::default()
        };
        let session = PtySession::spawn(enabled_cfg)?;
        let writer = session.writer();
        let mut raw = Vec::new();
        let _ = read_until_contains(
            &session,
            &mut raw,
            "TERMOTH_ZPROMPT%",
            Duration::from_secs(10),
        )?;

        writer.write_all(
            b"printf 'ZSTATE=%s|%s|%s\\nZCUSTOMHIST=%s\\n' \"$ZDOTDIR\" \"$TERMOTH_TEST_ZSHENV\" \"$TERMOTH_TEST_ZSHRC\" \"$HISTFILE\"\n",
        )?;
        let expected_state = format!("ZSTATE={user_zdot_str}|env_ok|rc_ok");
        let _ = read_until_contains(&session, &mut raw, &expected_state, Duration::from_secs(10))?;
        let expected_custom_hist = format!("ZCUSTOMHIST={custom_hist_str}");
        let _ = read_until_contains(
            &session,
            &mut raw,
            &expected_custom_hist,
            Duration::from_secs(10),
        )?;
        read_until_raw_contains(
            &session,
            &mut raw,
            b"\x1b]133;D;0\x07",
            Duration::from_secs(10),
        )?;

        writer.write_all(b"exit 0\n")?;
        let status = session
            .wait_timeout(Duration::from_secs(10))?
            .ok_or("zsh session did not exit within 10s")?;
        assert!(status.success());
        let _ = session.close()?;

        assert!(
            contains_subslice(&raw, b"\x1b]133;A;redraw=1;cl=line\x07"),
            "missing OSC 133;A;redraw=1;cl=line in Zsh PTY output"
        );
        assert!(
            contains_subslice(&raw, b"TERMOTH_ZPROMPT%\x1b]133;B\x07"),
            "missing OSC 133;B cleanly after trailing-percent Zsh PS1"
        );
        assert!(
            contains_subslice(&raw, b"\x1b]133;C\x07"),
            "missing OSC 133;C in Zsh PTY output"
        );
        assert!(
            contains_subslice(&raw, b"\x1b]133;D;0\x07"),
            "missing OSC 133;D;0 in Zsh PTY output"
        );
        assert!(
            contains_subslice(&raw, b"\x1b]7;file://localhost"),
            "missing OSC 7 file://localhost URI in Zsh PTY output"
        );
        assert!(
            contains_subslice(
                &raw,
                b"/dir%20with%20space%20%23hash%20%25pct%20caf%C3%B8\x07"
            ),
            "Zsh OSC 7 failed to percent-encode space/#/percent/UTF-8 path bytes"
        );

        // 3b. Simulate macOS `/etc/zshrc` setting `HISTFILE=$ZDOTDIR/.zsh_history` while ZDOTDIR
        //     points at `staged.zsh_dir`: ZSH_ZSHRC must restore HISTFILE to `$user_zdot/.zsh_history`,
        //     leak zero helper vars, and never create `.zsh_history` inside `staged.zsh_dir`.
        let staged_hist_str = staged
            .zsh_dir
            .join(".zsh_history")
            .to_string_lossy()
            .into_owned();
        let hist_cfg = PtyConfig {
            program: Some(zsh_program.clone()),
            cwd: Some(sandbox.path().to_path_buf()),
            size: PtySize::new(200, 24),
            env: vec![
                (
                    "ZDOTDIR".to_owned(),
                    staged.zsh_dir.to_string_lossy().into_owned(),
                ),
                ("TERMOTH_ORIG_ZDOTDIR".to_owned(), user_zdot_str.clone()),
                ("TERMOTH_ORIG_ZDOTDIR_SET".to_owned(), "1".to_owned()),
                ("HISTFILE".to_owned(), staged_hist_str),
                (SHELL_INTEGRATION_ENV_KEY.to_owned(), "0".to_owned()),
            ],
            ..PtyConfig::default()
        };
        let hist_session = PtySession::spawn(hist_cfg)?;
        let hist_writer = hist_session.writer();
        let mut hist_raw = Vec::new();
        let _ = read_until_contains(
            &hist_session,
            &mut hist_raw,
            "TERMOTH_ZPROMPT%",
            Duration::from_secs(10),
        )?;
        hist_writer.write_all(
            b"printf 'ZHIST=%s|%s|%s|%s\\n' \"$HISTFILE\" \"${_termoth_orig_histfile:-}\" \"${_termoth_orig_histfile_set:-}\" \"${_termoth_zsh_stage_dir:-}\"\n",
        )?;
        let expected_hist_state = format!("ZHIST={user_zdot_str}/.zsh_history|||");
        let _ = read_until_contains(
            &hist_session,
            &mut hist_raw,
            &expected_hist_state,
            Duration::from_secs(10),
        )?;
        hist_writer.write_all(b"exit 0\n")?;
        let hist_status = hist_session
            .wait_timeout(Duration::from_secs(10))?
            .ok_or("zsh histfile session did not exit within 10s")?;
        assert!(hist_status.success());
        let _ = hist_session.close()?;

        for stray in [".zsh_history", ".zsh_history.LOCK", ".zsh_history.new"] {
            assert!(
                fs::symlink_metadata(staged.zsh_dir.join(stray)).is_err(),
                "interactive Zsh must never write `{stray}` inside staged zsh_dir"
            );
        }
        assert!(
            user_zdot.join(".zsh_history").is_file(),
            "interactive Zsh must save history to restored user ZDOTDIR/.zsh_history"
        );
        let _ = stage_shell_integration_in(&stage_root)?;

        // 3c. Opt-out via TERMOTH_SHELL_INTEGRATION=0: user rc runs, ZERO OSC 133 emitted.
        let optout_cfg = PtyConfig {
            program: Some(zsh_program),
            cwd: Some(sandbox.path().to_path_buf()),
            size: PtySize::new(200, 24),
            env: vec![
                ("ZDOTDIR".to_owned(), user_zdot_str.clone()),
                (SHELL_INTEGRATION_ENV_KEY.to_owned(), "0".to_owned()),
            ],
            ..PtyConfig::default()
        };
        let optout_session = PtySession::spawn(optout_cfg)?;
        let optout_writer = optout_session.writer();
        let mut optout_raw = Vec::new();
        // Zsh natively discards a bare trailing `%` in PS1 when integration is disabled.
        let _ = read_until_contains(
            &optout_session,
            &mut optout_raw,
            "TERMOTH_ZPROMPT",
            Duration::from_secs(10),
        )?;
        optout_writer
            .write_all(b"printf 'OPTOUT=%s|%s\\n' \"$ZDOTDIR\" \"$TERMOTH_TEST_ZSHRC\"\n")?;
        let expected_optout = format!("OPTOUT={user_zdot_str}|rc_ok");
        let _ = read_until_contains(
            &optout_session,
            &mut optout_raw,
            &expected_optout,
            Duration::from_secs(10),
        )?;
        optout_writer.write_all(b"exit 0\n")?;
        let optout_status = optout_session
            .wait_timeout(Duration::from_secs(10))?
            .ok_or("opt-out zsh session did not exit within 10s")?;
        assert!(optout_status.success());
        let _ = optout_session.close()?;

        assert!(
            !contains_subslice(&optout_raw, b"\x1b]133;A"),
            "TERMOTH_SHELL_INTEGRATION=0 must skip OSC 133 injection"
        );
    }

    // 4. End-to-end interactive Bash (>= 4.4) contract: newline-safe PROMPT_COMMAND with
    //    trailing semicolon + comment, single-quoted DEBUG trap unescaping + `$?` preservation,
    //    OSC 133 A(redraw=last)/B/C/D, and percent-encoded OSC 7.
    #[cfg(unix)]
    if let Some(bash_program) = find_bash_44_plus() {
        let bash_home = sandbox.path().join("bash-home");
        fs::create_dir(&bash_home)?;
        fs::write(
            bash_home.join(".bashrc"),
            concat!(
                "PS1='TERMOTH_BPROMPT> '\n",
                "TERMOTH_PC_COUNT=0\n",
                "TERMOTH_DBG_SEEN=''\n",
                "_user_pc() { TERMOTH_PC_COUNT=$((TERMOTH_PC_COUNT + 1)); }\n",
                "unset PROMPT_COMMAND\n",
                "PROMPT_COMMAND='_user_pc; # trailing comment'\n",
                "trap '[[ $? -eq 7 ]] && TERMOTH_DBG_SEEN=\"it'\\''s_7\"' DEBUG\n",
            ),
        )?;

        let bash_cfg = PtyConfig {
            program: Some(bash_program),
            cwd: Some(tricky_cwd),
            size: PtySize::new(200, 24),
            env: vec![
                ("HOME".to_owned(), bash_home.to_string_lossy().into_owned()),
                (SHELL_INTEGRATION_ENV_KEY.to_owned(), "1".to_owned()),
            ],
            ..PtyConfig::default()
        };
        let session = PtySession::spawn(bash_cfg)?;
        let writer = session.writer();
        let mut raw = Vec::new();
        let _ = read_until_contains(
            &session,
            &mut raw,
            "TERMOTH_BPROMPT>",
            Duration::from_secs(10),
        )?;

        writer.write_all(b"(exit 7)\n")?;
        read_until_raw_contains(
            &session,
            &mut raw,
            b"\x1b]133;D;7\x07",
            Duration::from_secs(10),
        )?;

        writer
            .write_all(b"printf 'BSTATE=%s|%s\\n' \"$TERMOTH_PC_COUNT\" \"$TERMOTH_DBG_SEEN\"\n")?;
        let _ = read_until_contains(
            &session,
            &mut raw,
            "BSTATE=2|it's_7",
            Duration::from_secs(10),
        )?;

        writer.write_all(b"exit 0\n")?;
        let status = session
            .wait_timeout(Duration::from_secs(10))?
            .ok_or("bash session did not exit within 10s")?;
        assert!(status.success());
        let _ = session.close()?;

        assert!(
            contains_subslice(&raw, b"\x1b]133;A;redraw=last;cl=line;aid="),
            "missing OSC 133;A;redraw=last;cl=line;aid= in Bash PTY output"
        );
        assert!(
            contains_subslice(&raw, b"\x1b]133;B\x07"),
            "missing OSC 133;B in Bash PTY output"
        );
        assert!(
            contains_subslice(&raw, b"\x1b]133;C\x07"),
            "missing OSC 133;C in Bash PTY output"
        );
        assert!(
            contains_subslice(&raw, b"\x1b]133;D;7\x07"),
            "missing OSC 133;D;7 in Bash PTY output"
        );
        assert!(
            contains_subslice(&raw, b"\x1b]7;file://localhost"),
            "missing OSC 7 file://localhost URI in Bash PTY output"
        );
        assert!(
            contains_subslice(
                &raw,
                b"/dir%20with%20space%20%23hash%20%25pct%20caf%C3%B8\x07"
            ),
            "Bash OSC 7 failed to percent-encode space/#/percent/UTF-8 path bytes"
        );
    }

    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
fn process_lineage_gives_the_real_parent_and_start_time() -> Result<(), Box<dyn std::error::Error>>
{
    use std::process::{Command, Stdio};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Room for a loaded machine and a clock being adjusted.
    const TOLERANCE_MS: u128 = 2_000;
    let now_ms = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
    };
    let before = now_ms()?;
    // Both wait on the open pipe, so the child is alive while it is read.
    let mut child = Command::new(if cfg!(windows) { "cmd" } else { "cat" })
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let lineage = termoth_pty::process_lineage_reader();
    let own = lineage(std::process::id());
    let found = lineage(child.id());
    let after = now_ms()?;
    drop(child.stdin.take());
    child.wait()?;

    let (own, found) = (own.ok_or("own process")?, found.ok_or("child process")?);
    assert_eq!(found.parent_pid, std::process::id());
    let started = u128::from(found.started_at_ms);
    assert!(started + TOLERANCE_MS >= before && started <= after + TOLERANCE_MS);
    assert!(own.started_at_ms <= found.started_at_ms);
    Ok(())
}

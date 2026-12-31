use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use termoth_pty::{
    BoundedOutputQueue, ExitStatus, PtyConfig, PtyError, PtyRead, PtySession, PtySize, PtyState,
    discover_shells, is_scrubbed_nested_agent_env_key, is_shell_integration_disabled_value,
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
    assert!(is_scrubbed_nested_agent_env_key(
        "CLAUDE_CODE_CHILD_SESSION"
    ));
    assert!(is_scrubbed_nested_agent_env_key("CLAUDECODE"));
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

    // End-to-end inherited `CLAUDE_CODE_CHILD_SESSION` / `CLAUDECODE` / `CLAUDE_CODE_*`
    // env scrubbing in a real spawned child process (race-free via subprocess re-exec).
    let exe = std::env::current_exe()?;
    let scrub_out = std::process::Command::new(exe)
        .args([
            "--exact",
            "pty_roundtrip_utf8_resize_and_exit_status_contract",
            "--test-threads=1",
        ])
        .env("TERMOTH_ENV_SCRUB_CHILD_MODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "leaked_parent_session_val")
        .env("CLAUDECODE", "leaked_parent_claudecode_val")
        .env("CLAUDE_CODE_CUSTOM_NESTED", "leaked_parent_custom_val")
        .env("TERMOTH_KEEP_INHERITED", "kept_parent_val")
        .output()?;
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
    writer.write_all(b"exit 0\n")?;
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
    assert_eq!(
        std::env::var("CLAUDE_CODE_CHILD_SESSION").as_deref(),
        Ok("leaked_parent_session_val")
    );
    assert_eq!(
        std::env::var("CLAUDECODE").as_deref(),
        Ok("leaked_parent_claudecode_val")
    );
    assert_eq!(
        std::env::var("CLAUDE_CODE_CUSTOM_NESTED").as_deref(),
        Ok("leaked_parent_custom_val")
    );

    let mut cfg = PtyConfig {
        clear_inherited_claude_env: true,
        ..PtyConfig::default()
    };

    #[cfg(unix)]
    {
        cfg.program = Some("/bin/sh".to_owned());
        cfg.args = vec![
            "-c".to_owned(),
            concat!(
                r#"[ -z "${CLAUDE_CODE_CHILD_SESSION+x}" ] && echo SCRUB_CCS_OK || echo LEAK_CCS; "#,
                r#"[ -z "${CLAUDECODE+x}" ] && echo SCRUB_CC_OK || echo LEAK_CC; "#,
                r#"[ -z "${CLAUDE_CODE_CUSTOM_NESTED+x}" ] && echo SCRUB_CUSTOM_OK || echo LEAK_CUSTOM; "#,
                r#"printf 'SCRUB_KEEP=%s\n' "$TERMOTH_KEEP_INHERITED""#,
            )
            .to_owned(),
        ];
    }
    #[cfg(windows)]
    {
        cfg.program = Some("cmd.exe".to_owned());
        cfg.args = vec![
            "/Q".to_owned(),
            "/C".to_owned(),
            concat!(
                "(if defined CLAUDE_CODE_CHILD_SESSION (echo LEAK_CCS) else (echo SCRUB_CCS_OK)) & ",
                "(if defined CLAUDECODE (echo LEAK_CC) else (echo SCRUB_CC_OK)) & ",
                "(if defined CLAUDE_CODE_CUSTOM_NESTED (echo LEAK_CUSTOM) else (echo SCRUB_CUSTOM_OK)) & ",
                "echo SCRUB_KEEP=%TERMOTH_KEEP_INHERITED%",
            )
            .to_owned(),
        ];
    }

    let session = PtySession::spawn(cfg)?;
    let mut captured = Vec::new();
    let stripped = read_until_contains(
        &session,
        &mut captured,
        "SCRUB_KEEP=kept_parent_val",
        Duration::from_secs(10),
    )?;
    let _ = session.close()?;

    assert!(
        stripped.contains("SCRUB_CCS_OK"),
        "CLAUDE_CODE_CHILD_SESSION was not scrubbed (output: {stripped:?})"
    );
    assert!(
        stripped.contains("SCRUB_CC_OK"),
        "CLAUDECODE was not scrubbed (output: {stripped:?})"
    );
    assert!(
        stripped.contains("SCRUB_CUSTOM_OK"),
        "CLAUDE_CODE_* dynamic env was not scrubbed (output: {stripped:?})"
    );
    assert!(!stripped.contains("LEAK_CCS"));
    assert!(!stripped.contains("LEAK_CC"));
    assert!(!stripped.contains("LEAK_CUSTOM"));
    assert!(!stripped.contains("leaked_parent_"));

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

#[test]
fn pty_shell_integration_staging_security_opt_out_and_zsh_osc133_contract()
-> Result<(), Box<dyn Error>> {
    // 1. Opt-out value parser contract.
    for disabled in [
        "0",
        "off",
        "OFF",
        "false",
        "False",
        "disabled",
        " DISABLED ",
    ] {
        assert!(
            is_shell_integration_disabled_value(disabled),
            "expected '{disabled}' to disable shell integration"
        );
    }
    for enabled in ["", "1", "on", "true", "enabled"] {
        assert!(
            !is_shell_integration_disabled_value(enabled),
            "expected '{enabled}' NOT to disable shell integration"
        );
    }

    // 2. Owner-only staging permissions (0700 dirs, 0600 files on Unix) and idempotency.
    let sandbox = TempTestDir::new("stage")?;
    let stage_root = sandbox.path().join("shell-integration");
    let staged = stage_shell_integration_in(&stage_root)?;
    let staged_again = stage_shell_integration_in(&stage_root)?;
    assert_eq!(staged, staged_again);

    let expected_dirs = [
        staged.root.clone(),
        staged.zsh_dir.clone(),
        staged.root.join("bash"),
        staged.fish_data_dir.clone(),
        staged.fish_data_dir.join("vendor_conf.d"),
        staged.root.join("pwsh"),
    ];
    let expected_files = [
        staged.zsh_dir.join(".zshenv"),
        staged.zsh_dir.join(".zprofile"),
        staged.zsh_dir.join(".zshrc"),
        staged.bash_init.clone(),
        staged
            .fish_data_dir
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

    // 3. Symlink refusal at root, subdirectory, and script file boundaries (Unix).
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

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
        fs::create_dir(&sub_case)?;
        symlink(&decoy_dir, sub_case.join("zsh"))?;
        assert!(
            stage_shell_integration_in(&sub_case).is_err(),
            "staging must refuse symlinked shell subdirectory"
        );
        assert!(fs::read_dir(&decoy_dir)?.next().is_none());

        let file_case = sandbox.path().join("file-case");
        let file_case_zsh = file_case.join("zsh");
        fs::create_dir_all(&file_case_zsh)?;
        let decoy_file = sandbox.path().join("decoy-file");
        fs::write(&decoy_file, b"DO_NOT_OVERWRITE")?;
        symlink(&decoy_file, file_case_zsh.join(".zshrc"))?;
        assert!(
            stage_shell_integration_in(&file_case).is_err(),
            "staging must refuse symlinked script target"
        );
        assert_eq!(fs::read(&decoy_file)?, b"DO_NOT_OVERWRITE");
    }

    // 4. End-to-end interactive Zsh contract: preserves user ZDOTDIR + user rc files,
    //    emits OSC 133 A/B/C/D and OSC 7, and cleanly honors TERMOTH_SHELL_INTEGRATION=0.
    #[cfg(unix)]
    if let Some(zsh_info) = discover_shells()
        .into_iter()
        .find(|s| s.kind == ShellKind::Zsh)
    {
        let user_zdot = sandbox.path().join("user-zdot");
        fs::create_dir(&user_zdot)?;
        fs::write(
            user_zdot.join(".zshenv"),
            b"export TERMOTH_TEST_ZSHENV=env_ok\n",
        )?;
        fs::write(
            user_zdot.join(".zshrc"),
            b"export TERMOTH_TEST_ZSHRC=rc_ok\nPS1='TERMOTH_ZPROMPT> '\n",
        )?;
        let user_zdot_str = user_zdot.to_string_lossy().into_owned();
        let zsh_program = zsh_info.path.to_string_lossy().into_owned();

        // 4a. Enabled: ZDOTDIR restored, user rc ran, OSC 133 A/B/C/D & OSC 7 emitted.
        let enabled_cfg = PtyConfig {
            program: Some(zsh_program.clone()),
            cwd: Some(sandbox.path().to_path_buf()),
            size: PtySize::new(200, 24),
            env: vec![
                ("ZDOTDIR".to_owned(), user_zdot_str.clone()),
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
            "TERMOTH_ZPROMPT>",
            Duration::from_secs(10),
        )?;

        writer.write_all(
            b"printf 'ZSTATE=%s|%s|%s\\n' \"$ZDOTDIR\" \"$TERMOTH_TEST_ZSHENV\" \"$TERMOTH_TEST_ZSHRC\"\n",
        )?;
        let expected_state = format!("ZSTATE={user_zdot_str}|env_ok|rc_ok");
        let _ = read_until_contains(&session, &mut raw, &expected_state, Duration::from_secs(10))?;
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
            contains_subslice(&raw, b"\x1b]133;A;cl=line\x07"),
            "missing OSC 133;A;cl=line in Zsh PTY output"
        );
        assert!(
            contains_subslice(&raw, b"\x1b]133;B\x07"),
            "missing OSC 133;B in Zsh PTY output"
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

        // 4b. Opt-out via TERMOTH_SHELL_INTEGRATION=0: user rc runs, ZERO OSC 133 emitted.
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
        let _ = read_until_contains(
            &optout_session,
            &mut optout_raw,
            "TERMOTH_ZPROMPT>",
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

    Ok(())
}

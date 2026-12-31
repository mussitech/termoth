#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use termoth_git::{
    DiffOptions, HeadRef, MAX_DIFF_BYTES, MAX_DIFF_LINES, RepoInspector, WorktreeHealth,
    WorktreeKind, check_worktree_link_health, worktree_diff,
};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("termoth-git-{label}-{}-{id}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_git(repo_dir: &Path, global_cfg: &Path, args: &[&str]) -> Result<(), Box<dyn Error>> {
    let output = Command::new("git")
        .current_dir(repo_dir)
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "git {:?} failed (status {:?}): stdout={stdout:?} stderr={stderr:?}",
            args,
            output.status.code()
        )
        .into());
    }
    Ok(())
}

fn init_temp_repo(root: &Path, global_cfg: &Path) -> Result<(), Box<dyn Error>> {
    run_git(root, global_cfg, &["-c", "init.defaultBranch=main", "init"])?;
    run_git(root, global_cfg, &["config", "user.name", "Termoth Test"])?;
    run_git(
        root,
        global_cfg,
        &["config", "user.email", "test@termoth.invalid"],
    )?;
    run_git(root, global_cfg, &["config", "commit.gpgsign", "false"])?;
    run_git(root, global_cfg, &["config", "core.autocrlf", "false"])?;
    Ok(())
}

#[cfg(unix)]
fn create_dir_symlink(target: &Path, link: &Path) -> Result<(), Box<dyn Error>> {
    std::os::unix::fs::symlink(target, link)?;
    Ok(())
}

#[cfg(windows)]
fn create_dir_symlink(target: &Path, link: &Path) -> Result<(), Box<dyn Error>> {
    std::os::windows::fs::symlink_dir(target, link)?;
    Ok(())
}

#[test]
fn repo_inspection_counts_diff_caps_and_secret_redaction() -> Result<(), Box<dyn Error>> {
    let sandbox = TempDir::new("inspect")?;
    let global_cfg = sandbox.path().join("empty.gitconfig");
    fs::write(&global_cfg, "")?;

    let repo_dir = sandbox.path().join("repo");
    fs::create_dir_all(&repo_dir)?;
    init_temp_repo(&repo_dir, &global_cfg)?;

    fs::write(repo_dir.join("app.txt"), "alpha\nbeta\ngamma\n")?;
    fs::write(repo_dir.join("big_bytes.txt"), "seed\n")?;
    fs::write(repo_dir.join("big_lines.txt"), "seed\n")?;
    fs::write(repo_dir.join("extra.txt"), "extra-old\n")?;

    run_git(&repo_dir, &global_cfg, &["add", "."])?;
    run_git(&repo_dir, &global_cfg, &["commit", "-m", "initial commit"])?;

    let inspector = RepoInspector::new();
    let clean = inspector.inspect(&repo_dir)?;
    assert_eq!(clean.head_ref, HeadRef::Branch("main".to_owned()));
    assert_eq!(clean.worktree_kind, WorktreeKind::Main);
    assert_eq!(clean.worktree_health, WorktreeHealth::NotPresent);
    assert_eq!(clean.staged, 0);
    assert_eq!(clean.unstaged, 0);
    assert_eq!(clean.untracked, 0);
    assert!(!clean.is_dirty);

    // Build synthetic secrets dynamically so source hygiene scanners never see literal key prefixes.
    let aws_key = ["AKIA", "0123456789ABCDEF"].concat();
    let gh_token = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();
    let env_secret = "superSecretDiffValue42";

    // Create 1 untracked file, 1 staged file, and 1 unstaged modified tracked file.
    fs::write(repo_dir.join("untracked.txt"), "draft\n")?;
    fs::write(repo_dir.join("staged.txt"), "staged-content\n")?;
    run_git(&repo_dir, &global_cfg, &["add", "staged.txt"])?;
    fs::write(
        repo_dir.join("app.txt"),
        format!("alpha\nbeta-updated\naws={aws_key}\ngh={gh_token}\nAPI_KEY={env_secret}\ngamma\n"),
    )?;

    let dirty = inspector.inspect(&repo_dir)?;
    assert_eq!(dirty.head_ref, HeadRef::Branch("main".to_owned()));
    assert_eq!(dirty.staged, 1);
    assert_eq!(dirty.unstaged, 1);
    assert_eq!(dirty.untracked, 1);
    assert!(dirty.is_dirty);

    // Default worktree_diff redacts secrets while preserving non-secret diff hunks.
    let redacted = worktree_diff(&repo_dir, &DiffOptions::default())?;
    assert!(!redacted.truncated);
    assert_eq!(redacted.omitted_files, 0);
    assert_eq!(redacted.files.len(), 1);
    assert_eq!(redacted.files[0].path, "app.txt");
    assert!(!redacted.files[0].hunks.is_empty());
    assert!(redacted.unified_text.contains("+beta-updated"));
    assert!(!redacted.unified_text.contains(&aws_key));
    assert!(!redacted.unified_text.contains(&gh_token));
    assert!(!redacted.unified_text.contains(env_secret));
    assert!(redacted.unified_text.contains("[REDACTED:aws_key:"));
    assert!(redacted.unified_text.contains("[REDACTED:github_token:"));
    assert!(redacted.unified_text.contains("[REDACTED:env_secret:"));
    assert_eq!(redacted.unified_text.lines().count(), redacted.line_count);
    assert_eq!(redacted.unified_text.len(), redacted.byte_len);

    // Enforce hard MAX_DIFF_LINES ceiling even if caller requests a higher limit.
    let mut many_lines = String::with_capacity(2_500 * 16);
    for idx in 0..2_500usize {
        writeln!(&mut many_lines, "line-{idx:04}")?;
    }
    fs::write(repo_dir.join("big_lines.txt"), &many_lines)?;
    fs::write(repo_dir.join("extra.txt"), "extra-new\n")?;

    let line_capped = worktree_diff(
        &repo_dir,
        &DiffOptions {
            max_lines: MAX_DIFF_LINES + 5_000,
            ..DiffOptions::default()
        },
    )?;
    assert!(line_capped.truncated);
    assert!(line_capped.omitted_files >= 1);
    assert!(line_capped.line_count <= MAX_DIFF_LINES);
    assert_eq!(
        line_capped.unified_text.lines().count(),
        line_capped.line_count
    );
    assert!(line_capped.byte_len <= MAX_DIFF_BYTES);
    assert_eq!(line_capped.unified_text.len(), line_capped.byte_len);
    assert!(!line_capped.unified_text.contains(&aws_key));
    assert!(!line_capped.unified_text.contains(&gh_token));

    // Enforce hard MAX_DIFF_BYTES ceiling (< MAX_DIFF_LINES lines, > 512 KiB bytes).
    fs::write(repo_dir.join("big_lines.txt"), "seed\n")?;
    let wide_line = "x".repeat(1_000);
    let mut many_bytes = String::with_capacity(700 * 1_006);
    for idx in 0..700usize {
        writeln!(&mut many_bytes, "{idx:03}-{wide_line}")?;
    }
    fs::write(repo_dir.join("big_bytes.txt"), &many_bytes)?;

    let byte_capped = worktree_diff(
        &repo_dir,
        &DiffOptions {
            max_bytes: MAX_DIFF_BYTES + 1024 * 1024,
            ..DiffOptions::default()
        },
    )?;
    assert!(byte_capped.truncated);
    assert!(byte_capped.omitted_files >= 1);
    assert!(byte_capped.byte_len <= MAX_DIFF_BYTES);
    assert_eq!(byte_capped.unified_text.len(), byte_capped.byte_len);
    assert!(byte_capped.line_count < MAX_DIFF_LINES);
    assert!(!byte_capped.unified_text.contains(&aws_key));
    assert!(!byte_capped.unified_text.contains(&gh_token));

    // Sensitive files (e.g. `.env`) must be omitted cleanly without reading or emitting contents.
    fs::write(repo_dir.join("big_bytes.txt"), "seed\n")?;
    fs::write(repo_dir.join("extra.txt"), "extra-old\n")?;
    fs::write(repo_dir.join(".env"), "ENV_SEED=initialEnvValue99\n")?;
    run_git(&repo_dir, &global_cfg, &["add", "-f", ".env"])?;
    run_git(&repo_dir, &global_cfg, &["commit", "-m", "track env file"])?;
    fs::write(
        repo_dir.join(".env"),
        "ENV_SEED=modifiedEnvSecret99\nPLAIN_KEY=sensitiveDotEnvContent99\n",
    )?;

    let env_diff = worktree_diff(&repo_dir, &DiffOptions::default())?;
    assert!(env_diff.omitted_files >= 1);
    assert!(
        env_diff
            .unified_text
            .contains("[sensitive file diff omitted]")
    );
    assert!(!env_diff.unified_text.contains("initialEnvValue99"));
    assert!(!env_diff.unified_text.contains("modifiedEnvSecret99"));
    assert!(!env_diff.unified_text.contains("sensitiveDotEnvContent99"));
    assert!(env_diff.files.iter().all(|file| file.path != ".env"));
    assert_eq!(env_diff.unified_text.lines().count(), env_diff.line_count);
    assert_eq!(env_diff.unified_text.len(), env_diff.byte_len);

    // Filenames containing newlines must be escaped so they cannot inject fake diff headers.
    #[cfg(unix)]
    {
        let injected_name = "note\n+++ forged_header\n@@ -1 +1 @@";
        fs::write(repo_dir.join(injected_name), "before\n")?;
        run_git(&repo_dir, &global_cfg, &["add", "--", injected_name])?;
        run_git(
            &repo_dir,
            &global_cfg,
            &["commit", "-m", "track newline filename"],
        )?;
        fs::write(repo_dir.join(injected_name), "after\n")?;

        let injected_diff = worktree_diff(&repo_dir, &DiffOptions::default())?;
        assert!(
            injected_diff
                .files
                .iter()
                .any(|file| file.path.contains("forged_header"))
        );
        assert!(
            injected_diff
                .files
                .iter()
                .all(|file| !file.path.contains('\n') && !file.path.contains('\r'))
        );
        assert!(
            !injected_diff
                .unified_text
                .lines()
                .any(|line| line == "+++ forged_header")
        );
        assert_eq!(
            injected_diff.unified_text.lines().count(),
            injected_diff.line_count
        );
        assert_eq!(injected_diff.unified_text.len(), injected_diff.byte_len);
    }

    Ok(())
}

#[test]
fn dangling_worktrees_symlink_reports_unmounted_or_broken() -> Result<(), Box<dyn Error>> {
    let sandbox = TempDir::new("worktrees-health")?;
    let global_cfg = sandbox.path().join("empty.gitconfig");
    fs::write(&global_cfg, "")?;

    let repo_dir = sandbox.path().join("repo");
    fs::create_dir_all(&repo_dir)?;
    init_temp_repo(&repo_dir, &global_cfg)?;
    fs::write(repo_dir.join("README.md"), "hello\n")?;
    run_git(&repo_dir, &global_cfg, &["add", "."])?;
    run_git(&repo_dir, &global_cfg, &["commit", "-m", "initial commit"])?;

    assert_eq!(
        check_worktree_link_health(&repo_dir),
        WorktreeHealth::NotPresent
    );

    let missing_target = sandbox.path().join("unmounted-worktree-target");
    let link_path = repo_dir.join(".worktrees");
    create_dir_symlink(&missing_target, &link_path)?;

    let broken = check_worktree_link_health(&repo_dir);
    match broken {
        WorktreeHealth::UnmountedOrBroken {
            link_path: reported_link,
            target_path: reported_target,
        } => {
            assert_eq!(reported_link, link_path);
            assert_eq!(reported_target.file_name(), missing_target.file_name());
            #[cfg(unix)]
            assert_eq!(reported_target, missing_target);
        }
        other => {
            return Err(format!("expected UnmountedOrBroken, got {other:?}").into());
        }
    }

    // RepoInspector must also report UnmountedOrBroken cleanly without panicking.
    let snapshot = RepoInspector::new().inspect(&repo_dir)?;
    assert!(matches!(
        snapshot.worktree_health,
        WorktreeHealth::UnmountedOrBroken { .. }
    ));

    // Once the target volume/directory becomes available, health transitions to Healthy.
    fs::create_dir_all(&missing_target)?;
    assert_eq!(
        check_worktree_link_health(&repo_dir),
        WorktreeHealth::Healthy
    );

    // Bare single-file relative path (`parent() == Some("")`) must discover from `.` cleanly.
    let relative_snapshot = RepoInspector::new().inspect("Cargo.toml")?;
    assert!(relative_snapshot.worktree_root.join("Cargo.toml").is_file());

    Ok(())
}

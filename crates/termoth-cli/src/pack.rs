//! `termoth pack`: read-only inspection of external TOML workflow packs.
//!
//! A pack is data: nothing in it is executed, and every string it (or its file
//! name) contributes is redacted and sanitized before it is printed.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand};
use serde::Serialize;
use termoth_adapters::{
    AdapterError, WatchFileKind, WorkflowPack, default_packs_dir, load_packs_from_dir,
    load_workflow_pack_file,
};
use termoth_daemon::DaemonError;
use termoth_redact::{RedactError, Redactor};

use crate::print_json;

const HOOKS_NOTE: &str = "declared, not run by Termoth";

#[derive(Debug, Args)]
pub(crate) struct PackArgs {
    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: PackAction,
}

#[derive(Debug, Subcommand)]
enum PackAction {
    /// List the packs in the user packs directory, then any broken files.
    ///
    /// Exits non-zero, after printing everything, when any file is invalid.
    List,
    /// Validate one pack file; exits non-zero when it is invalid.
    ///
    /// The file is checked alone: an id reused by another file only shows in
    /// `pack list`. For a name that starts with a hyphen, use `check -- <FILE>`.
    Check {
        /// Path to the `.toml` pack file.
        file: PathBuf,
    },
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PackError {
    #[error(transparent)]
    Redactor(#[from] RedactError),
    #[error(transparent)]
    Packs(#[from] AdapterError),
    #[error(transparent)]
    Output(#[from] DaemonError),
    #[error("{0} invalid pack file(s)")]
    InvalidFiles(usize),
}

#[derive(Serialize)]
struct ListJson {
    packs: Vec<PackJson>,
    errors: Vec<ErrorJson>,
}

#[derive(Serialize)]
struct PackJson {
    file: String,
    id: String,
    name: String,
    version: String,
    hooks: usize,
    hooks_note: &'static str,
    watch_files: usize,
    caps: usize,
}

#[derive(Serialize)]
struct ErrorJson {
    file: String,
    reason: String,
}

#[derive(Serialize)]
struct CheckJson {
    ok: bool,
    #[serde(flatten)]
    pack: PackJson,
    description: String,
    declared_watch_files: Vec<WatchFileJson>,
    declared_hooks: Vec<HookJson>,
}

#[derive(Serialize)]
struct InvalidJson {
    ok: bool,
    file: String,
    reason: String,
}

#[derive(Serialize)]
struct WatchFileJson {
    kind: WatchFileKind,
    path: String,
}

#[derive(Serialize)]
struct HookJson {
    name: String,
    event: String,
    command: String,
    timeout_ms: u64,
}

pub(crate) fn run(args: PackArgs) -> Result<ExitCode, PackError> {
    let redactor = Redactor::new()?;
    match args.action {
        PackAction::List => list(&redactor, args.json),
        PackAction::Check { file } => check(&redactor, &file, args.json),
    }
}

fn clean(redactor: &Redactor, raw: &str) -> String {
    redactor.redact_and_sanitize(raw, true, usize::MAX)
}

fn summarize(redactor: &Redactor, file: &str, pack: &WorkflowPack) -> PackJson {
    let caps = pack.agent_caps.unwrap_or_default();
    PackJson {
        file: clean(redactor, file),
        id: clean(redactor, &pack.pack.id),
        name: clean(redactor, &pack.pack.name),
        version: clean(redactor, &pack.pack.version),
        hooks: pack.hooks.len(),
        hooks_note: HOOKS_NOTE,
        watch_files: pack.watch_files.len(),
        caps: [caps.day_limit, caps.night_limit].iter().flatten().count(),
    }
}

fn summary_line(pack: &PackJson) -> String {
    format!(
        "ok\t{}\t{}\t{}\t{}\thooks={} ({})\twatch_files={}\tcaps={}",
        pack.file,
        pack.id,
        pack.name,
        pack.version,
        pack.hooks,
        pack.hooks_note,
        pack.watch_files,
        pack.caps,
    )
}

fn invalid_line(file: &str, reason: &str) -> String {
    format!("invalid\t{file}\t{reason}")
}

const fn watch_kind(kind: WatchFileKind) -> &'static str {
    match kind {
        WatchFileKind::WorkState => "work_state",
        WatchFileKind::Decisions => "decisions",
    }
}

fn list(redactor: &Redactor, json: bool) -> Result<ExitCode, PackError> {
    let loaded = load_packs_from_dir(&default_packs_dir()?)?;
    let output = ListJson {
        packs: loaded
            .packs
            .iter()
            .map(|loaded| summarize(redactor, &loaded.file_name, &loaded.pack))
            .collect(),
        errors: loaded
            .errors
            .iter()
            .map(|error| ErrorJson {
                file: clean(redactor, &error.file_name),
                reason: clean(redactor, &error.reason),
            })
            .collect(),
    };

    if json {
        print_json(&output)?;
    } else if output.packs.is_empty() && output.errors.is_empty() {
        println!("no workflow packs");
    } else {
        for pack in &output.packs {
            println!("{}", summary_line(pack));
        }
        for error in &output.errors {
            println!("{}", invalid_line(&error.file, &error.reason));
        }
    }
    if output.errors.is_empty() {
        Ok(ExitCode::SUCCESS)
    } else {
        Err(PackError::InvalidFiles(output.errors.len()))
    }
}

fn check(redactor: &Redactor, path: &Path, json: bool) -> Result<ExitCode, PackError> {
    let file = path.to_string_lossy();
    let pack = match load_workflow_pack_file(path) {
        Ok(pack) => pack,
        Err(err) => {
            let file = clean(redactor, &file);
            let reason = clean(redactor, &err.to_string());
            if json {
                print_json(&InvalidJson {
                    ok: false,
                    file,
                    reason,
                })?;
            } else {
                println!("{}", invalid_line(&file, &reason));
            }
            return Ok(ExitCode::FAILURE);
        }
    };
    let output = CheckJson {
        ok: true,
        pack: summarize(redactor, &file, &pack),
        description: clean(redactor, &pack.pack.description),
        declared_watch_files: pack
            .watch_files
            .iter()
            .map(|watch| WatchFileJson {
                kind: watch.kind,
                path: clean(redactor, &watch.path),
            })
            .collect(),
        declared_hooks: pack
            .hooks
            .iter()
            .map(|hook| HookJson {
                name: clean(redactor, &hook.name),
                event: clean(redactor, &hook.event),
                command: clean(redactor, &hook.command),
                timeout_ms: hook.timeout_ms,
            })
            .collect(),
    };

    if json {
        print_json(&output)?;
    } else {
        println!("{}", summary_line(&output.pack));
        if !output.description.is_empty() {
            println!("ok\tdescription\t{}", output.description);
        }
        for watch in &output.declared_watch_files {
            println!("ok\twatch_file\t{}\t{}", watch_kind(watch.kind), watch.path);
        }
        for hook in &output.declared_hooks {
            println!(
                "ok\thook\t{}\t{}\ttimeout_ms={}\t{HOOKS_NOTE}: {}",
                hook.name, hook.event, hook.timeout_ms, hook.command,
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

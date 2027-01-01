//! `termoth pack`: read-only inspection of external TOML workflow packs.
//!
//! A pack is data: nothing in it is executed, and every string it (or its file
//! name) contributes is redacted and sanitized before it is printed.

use std::error::Error;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use serde::Serialize;
use termoth_adapters::{WorkflowPack, default_packs_dir, load_packs_from_dir};
use termoth_redact::Redactor;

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
    List,
    /// Validate one pack file; exits non-zero when it is invalid.
    Check {
        /// Path to the `.toml` pack file.
        file: PathBuf,
    },
}

#[derive(Serialize)]
struct ListJson {
    packs: Vec<PackJson>,
    errors: Vec<ErrorJson>,
}

#[derive(Serialize)]
struct PackJson {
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
    declared_hooks: Vec<HookJson>,
}

#[derive(Serialize)]
struct HookJson {
    name: String,
    event: String,
    command: String,
    timeout_ms: u64,
}

pub(crate) fn run(args: PackArgs) -> Result<(), Box<dyn Error>> {
    let redactor = Redactor::new()?;
    match args.action {
        PackAction::List => list(&redactor, args.json),
        PackAction::Check { file } => check(&redactor, &file, args.json),
    }
}

fn clean(redactor: &Redactor, raw: &str) -> String {
    redactor.redact_and_sanitize(raw, true, usize::MAX)
}

fn summarize(redactor: &Redactor, pack: &WorkflowPack) -> PackJson {
    let caps = pack.agent_caps.unwrap_or_default();
    PackJson {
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
        "{}\t{}\t{}\thooks={} ({})\twatch_files={}\tcaps={}",
        pack.id, pack.name, pack.version, pack.hooks, pack.hooks_note, pack.watch_files, pack.caps,
    )
}

fn list(redactor: &Redactor, json: bool) -> Result<(), Box<dyn Error>> {
    let loaded = load_packs_from_dir(&default_packs_dir()?)?;
    let output = ListJson {
        packs: loaded
            .packs
            .iter()
            .map(|pack| summarize(redactor, pack))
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
            println!("invalid\t{}\t{}", error.file, error.reason);
        }
    }
    Ok(())
}

fn check(redactor: &Redactor, file: &Path, json: bool) -> Result<(), Box<dyn Error>> {
    let pack = termoth_adapters::load_workflow_pack_file(file).map_err(|err| {
        format!(
            "{}: {}",
            clean(redactor, &file.to_string_lossy()),
            clean(redactor, &err.to_string())
        )
    })?;
    let output = CheckJson {
        ok: true,
        pack: summarize(redactor, &pack),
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
        println!("ok\t{}", summary_line(&output.pack));
        for hook in &output.declared_hooks {
            println!(
                "hook\t{}\t{}\ttimeout_ms={}\t{HOOKS_NOTE}: {}",
                hook.name, hook.event, hook.timeout_ms, hook.command,
            );
        }
    }
    Ok(())
}

# Termoth Engineering Guide (`AGENTS.md`)

This document defines the architectural invariants, safety rules, testing discipline, and workflow standards for all contributors and coding agents working in this repository.

## 1. Crate Boundaries

Keep dependencies acyclic and responsibilities sharp:

- `crates/termoth-theme`: Pure-Rust UI tokens (colors, cursor states, elevation, spacing, radii, motion, chrome geometry, typography). No I/O, no runtime side effects, `#![forbid(unsafe_code)]`.
- `crates/termoth-redact`: Linear-time secret redaction and destructive command/path risk classification. Must remain ReDoS-immune (`regex-automata` + `aho-corasick`) and `#![forbid(unsafe_code)]`. Never store or log raw matched secrets in findings or errors.
- `crates/termoth-protocol`: Binary IPC frame headers, lane routing, versioned `Envelope<T>`, and message schemas (`ClientMessage`, `DaemonMessage`, `CtlRequest`, `CtlResponse`). `#![forbid(unsafe_code)]`. Enforce `MAGIC`, `PROTOCOL_MAJOR`, and `MAX_FRAME_BYTES` (16 MiB) before allocating payload buffers. It also holds the agent and shell process names that `termoth-monitor` and `termoth-ui` share.
- `crates/termoth-vt-sys`: Low-level FFI bindings to `libghostty-vt` with SHA-256 verified artifacts.
- `crates/termoth-vt`: Safe Rust facade over `termoth-vt-sys`. All `unsafe` interactions are encapsulated here with explicit `// SAFETY:` comments.
- `crates/termoth-store`: SQLite persistence with schema migrations that stores no text from an agent or a shell: the write types in `closed.rs` carry only closed values, and a new column or writer goes through them. Database files are `0600` in a `0700` directory on Unix; on Windows, at the default path, they inherit the user profile's ACLs. `#![forbid(unsafe_code)]`.
- `crates/termoth-pty`: Cross-platform PTY session lifecycle, bounded output backpressure, Drain-on-Close FSM, and non-blocking shell discovery. `process_exists`, `process_lineage_reader` (one process's parent and start time), `process_start_ticks` and `process_label` (Linux), `process_cwd` (the folder a process is in, macOS and Linux), `process_groups`, `process_name` and `may_read_terminal` (who is in front of a terminal, macOS and Linux), `shell_jobs` (what a person started in each terminal, macOS and Linux) and the resource monitor's macOS readers (ids, executable path, kernel name, parent, start time, CPU time, memory) are the process checks other crates use; none reads arguments or environment. On Linux it uses `termoth-protocol` only for `linux_process_name` and `is_shell_or_wrapper`. Minimal OS process-control `unsafe` is strictly isolated to `crates/termoth-pty/src/sys.rs` with explicit `// SAFETY:` comments.
- `crates/termoth-git`: Pure-Rust git status, worktree health, bounded redacted unified diff, and coalesced filesystem watcher. `#![forbid(unsafe_code)]`.
- `crates/termoth-monitor`: Cross-platform real-time host CPU/RAM, Termoth core (`app` + `daemon`), and per-pane process-tree telemetry that never causes a process's `argv` or `environ` to be read; it uses `termoth-pty` only for those process readers. On macOS `sysinfo` reads host totals only, never processes: its process refresh reads both (`KERN_PROCARGS2`) whatever is asked. `#![forbid(unsafe_code)]`.
- `crates/termoth-timeline`: Redacted per-pane and workspace activity timeline aggregation with exact tool-diff and worktree-delta attribution. `#![forbid(unsafe_code)]`.
- `crates/termoth-adapters`: External agent, `mthop` peer discovery, and decision-file adapters producing bounded, redacted control-plane summaries; it uses `termoth-pty` only for `process_exists`. `#![forbid(unsafe_code)]`.
- `crates/termoth-daemon`: Persistent headless terminal daemon (`termothd`) with owner-only local IPC, authoritative VT/PTY pane actors, and serialized SQLite persistence; it places an `mthop` session in a pane by walking process ancestry up to the pane's shell, and answers "outside" on any doubt. It reads process names, never arguments or environment, to say which program is in front of a pane when asked (on Windows through `sysinfo`, names and parents only). It changes the bus only by running `mthop`'s own commands, from a fixed list (`forget` and `close`, run by the daemon, and `resume`, started by it in a new pane), with names it read from the bus itself and question ids it checked there right before. It also runs `usage --json`, only when asked (an account for `resume` must be one that reported), and `--version`; `close` is never run on an `mthop` older than 0.2.1. The session's pid and last use are declared by the bus and only the ancestry is verified, so a location may focus a pane and is never proof of who the session is. Minimal OS security-primitive `unsafe` is strictly isolated to `crates/termoth-daemon/src/sys.rs` with explicit `// SAFETY:` comments; its `volumes` reads the mount table, by which `termoth-app` refuses paths that are not on a local disk.
- `crates/termoth-cli`: Control CLI and daemon launcher (`termoth`) over the versioned daemon IPC protocol; `termoth pack` also reads workflow packs locally through `termoth-adapters`, without the daemon. `#![forbid(unsafe_code)]`.
- `crates/termoth-hook`: External agent hook bridge (`termoth-hook`) that redacts payloads, computes canonical SHA-256 digests, and submits CAS-verified approval requests to `termothd` over owner-only local IPC. `#![forbid(unsafe_code)]`.
- `crates/termoth-ui`: GPUI theme conversion, bundled static desktop fonts (`Figtree` + `JetBrains Mono`), binary split-tree workspace layout, and thin terminal viewport mirror with bounded Kitty image cache and 0-RTT local key encoding. `#![forbid(unsafe_code)]`.
- `crates/termoth-app`: Cross-platform native GPUI desktop terminal shell (`termoth-app`) wiring the Tokio `termoth-daemon` bridge, background `termoth-git` watcher bridge, and canonical Termoth window chrome (titlebar, sidebar, footer, interactive split view, opaque command palette, and find bar). `#![forbid(unsafe_code)]`.
- `crates/termoth-macos`: The macOS hooks GPUI does not offer, empty on other platforms: a person's or a script's quit event is handed to `termoth-app` to ask first, while the app's own quit and a logout, restart or shutdown terminate at once; and the window drag by the title bar the app draws, which asks the system first and moves the window itself when it does not follow. Minimal Objective-C runtime and CoreGraphics `unsafe` is strictly isolated to `crates/termoth-macos/src/sys.rs` with explicit `// SAFETY:` comments.
- `xtask`: Workspace build/check automation.

Public contracts are additive: add optional fields or new variants rather than breaking wire compatibility within the same `PROTOCOL_MAJOR`.

## 2. Open-Source Hygiene

- This is a public Apache-2.0 repository. Never commit private URLs, organization-internal references, personal names, local machine paths, or credentials.
- Never add telemetry, analytics, or silent outbound network requests. The only exception is the check for a newer release: on by default, disclosed in the README and in Settings, with a switch to turn it off.
- Follow the canonical visual system in [docs/design-spec.md](./docs/design-spec.md) for all UI work.

## 3. Rust & Safety Standards

- **Toolchain:** Pinned via `rust-toolchain.toml` (`1.101.0`, `rustfmt`, `clippy`), Rust Edition `2024`, MSRV `1.95`.
- **Workspace lints (mandatory in every crate via `[lints] workspace = true`):**
  - `rust.unsafe_op_in_unsafe_fn = "deny"`
  - `rust.missing_debug_implementations = "warn"`
  - `clippy.unwrap_used = "deny"`
  - `clippy.expect_used = "deny"`
  - `clippy.dbg_macro = "deny"`
  - `clippy.todo = "deny"`
  - `clippy.unimplemented = "deny"`
- **No `unsafe` outside FFI and isolated OS security/process control:** Pure-Rust crates must declare `#![forbid(unsafe_code)]`. Only `termoth-vt-sys`, `termoth-vt`, `crates/termoth-pty/src/sys.rs`, `crates/termoth-daemon/src/sys.rs`, and `crates/termoth-macos/src/sys.rs` may contain `unsafe`, and every `unsafe` block must document its soundness invariants with a `// SAFETY:` comment.
- **No panic paths in production code:** Parse and return typed `thiserror` errors instead of calling `unwrap`, `expect`, or unchecked indexing.

## 4. Essential Testing Discipline

Every test must earn its maintenance cost:

- **Write tests ONLY for:**
  - Security boundaries (secret redaction, risk classification, OSC 52 defaults, IPC permissions, frame size/version/magic rejection).
  - Data integrity, serialization contracts, and compare-and-swap invariants (`ResolveApproval` SHA-256 verification).
  - Core business logic and real regressions that affected users.
  - Adversarial performance guarantees (e.g., linear-time redaction under pathological inputs).
- **Do NOT write tests for:**
  - Constant values (e.g., asserting palette hex literals or pixel constants).
  - Wording, cosmetic layout, or guarantees already enforced by the Rust type checker or Clippy.
- **Determinism:** No wall-clock sleeps in tests; inputs must be self-contained and deterministic.
- **Never weaken gates:** Never bypass hooks (`--no-verify`), disable workspace lints on production code, skip failing tests, or delete essential tests to turn CI green.

## 5. Security Invariants

- **No command text on disk:** The daemon never writes text an agent or a shell sends (commands, paths, titles, reasons, tool input) to the database; it holds it in bounded memory only. Logs may hold a redacted folder path and Termoth's own socket and binary paths, never command text.
- **Redaction first:** Any command, terminal excerpt, or diagnostic crossing an approval prompt, log, or export boundary passes through `termoth-redact`.
  - One narrow exception: an approval's exact command may be held unredacted in daemon memory only, while the approval is open, and given only on an explicit request bound to its payload digest. It is never written to disk or logs and never broadcast. Any process of the same user can request it. The app holds it only in the memory of the open approval card, or of the selected Pending Asks card whose redacted text hides part of it, to draw it.
- **CAS approvals:** Approval resolution must carry `expected_payload_sha256` so an approved action cannot be silently substituted before execution.
- **OSC 52 read denied by default:** Untrusted terminal output must never read the host clipboard unless explicitly enabled by the user.
- **Owner-only IPC:** Local sockets (`0600` in `0700` runtime dir) and Windows named pipes (current user SID DACL) are never world-readable or world-writable.

## 6. Git & Worktree Conventions

- Use English for code, comments, commit messages, branches, and PR descriptions.
- Keep isolated git worktrees strictly at `<repo-root>/.worktrees/<name>` (single level) or `<repo-root>/.claude/worktrees/<name>`. Both `.worktrees` (without trailing slash) and `.claude/worktrees/` must stay in `.gitignore`.
- Never move live worktrees and never run manual destructive cleanup across unmounted volumes.

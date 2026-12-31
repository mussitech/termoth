# Contributing to Termoth

Thank you for your interest in contributing to Termoth. All contributions are licensed under the [Apache License 2.0](./LICENSE) (Section 5).

## Prerequisites

- **Rust toolchain:** Installed via [rustup](https://rustup.rs/). The exact toolchain version (`1.101.0`) and components (`rustfmt`, `clippy`) are pinned in `rust-toolchain.toml` and picked up automatically.
- **Git hooks:** Enable the repository hooks before committing:
  ```sh
  git config core.hooksPath .githooks
  ```

## Directory Map

```text
termoth/
├── crates/
│   ├── termoth-theme/      # Dark palette, cursor states, geometry, motion, typography
│   ├── termoth-redact/     # Linear-time secret redactor and destructive command/path classifier
│   ├── termoth-protocol/   # Binary IPC framing, lanes, envelopes, and message schemas
│   ├── termoth-vt-sys/     # Raw FFI bindings to libghostty-vt
│   └── termoth-vt/         # Safe Rust VT wrapper
├── docs/
│   └── design-spec.md      # Canonical UI design specification
├── xtask/                  # Workspace automation tasks
├── AGENTS.md               # Engineering rules and architectural invariants
├── SECURITY.md             # Vulnerability reporting and security boundaries
└── THIRD_PARTY_NOTICES.md  # Upstream attributions
```

## Verification Commands

Before opening a pull request, ensure formatting, lints, and tests pass cleanly:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

If `cargo-deny` is installed, license and advisory checks can also be run via:

```sh
cargo deny check
```

## Engineering & Quality Standards

- **No gate weakening:** Do not bypass git hooks (`--no-verify`), add `#[allow(...)]` to silence workspace deny lints in production code, skip tests, or delete essential tests to pass CI.
- **Zero panics in production code:** `unwrap()`, `expect()`, `dbg!()`, `todo!()`, and `unimplemented!()` are denied workspace-wide via Clippy. Return typed errors instead.
- **Isolated `unsafe`:** Keep `unsafe` strictly inside `termoth-vt-sys` and the narrow FFI facade of `termoth-vt`, with explicit `// SAFETY:` comments. Pure-Rust crates must keep `#![forbid(unsafe_code)]`.
- **Essential tests only:** Write tests for security boundaries, wire/service contracts, data integrity, core logic, and real bugs. Do not add trivial tests asserting constants or duplicating type-checker guarantees.
- **Open-source hygiene:** Keep commits, PRs, code, and docs in clear English with zero telemetry, zero credentials, and zero private or personal references.

## Pull Requests

1. Open pull requests ready for review (avoid long-lived drafts).
2. Keep each PR focused on a single logical change.
3. Describe what changed, why, and how to reproduce or verify the behavior.
4. Wait for all CI checks and review feedback to resolve before merge.

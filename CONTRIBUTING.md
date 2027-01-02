# Contributing to Termoth

Thank you for your interest in contributing to Termoth. All contributions are licensed under the [Apache License 2.0](./LICENSE) (Section 5).

## Prerequisites

- **Rust toolchain:** Installed via [rustup](https://rustup.rs/). The exact toolchain version (`1.101.0`) and components (`rustfmt`, `clippy`) are pinned in `rust-toolchain.toml` and picked up automatically.
- **Git hooks:** Enable the repository hooks before committing:
  ```sh
  git config core.hooksPath .githooks
  ```
- **System packages:** See [Build from source](./README.md#build-from-source) for the C toolchain, and for the Linux packages, Zig and `TERMOTH_VT_FROM_SOURCE`.

## Repository Layout

- `crates/` and `xtask/`: the members are listed in [Cargo.toml](./Cargo.toml). [AGENTS.md](./AGENTS.md#1-crate-boundaries) describes what crates are responsible for and the limits between them.
- [docs/design-spec.md](./docs/design-spec.md): the UI design specification.
- [SECURITY.md](./SECURITY.md): vulnerability reporting and security boundaries.

## Verification Commands

The pre-commit hook blocks `.env` files, private paths and common secret patterns, and checks the format of staged Rust files. The pre-push hook runs `cargo check --workspace --locked`. Before opening a pull request, make sure these pass too; CI runs them all:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo xtask check-oss-hygiene
cargo test --workspace --locked
```

If `cargo-deny` is installed, you can also run the dependency policy check (advisories, licenses, bans and sources):

```sh
cargo deny --locked check
```

## Engineering & Quality Standards

- **No gate weakening:** Do not bypass git hooks (`--no-verify`), add `#[allow(...)]` to silence workspace deny lints in production code, skip tests, or delete essential tests to pass CI.
- **Zero panics in production code:** `unwrap()`, `expect()`, `dbg!()`, `todo!()`, and `unimplemented!()` are denied workspace-wide via Clippy. Return typed errors instead.
- **Isolated `unsafe`:** `unsafe` is allowed only in `termoth-vt-sys`, `termoth-vt`, `crates/termoth-pty/src/sys.rs`, `crates/termoth-daemon/src/sys.rs` and `crates/termoth-macos/src/sys.rs`, with a `// SAFETY:` comment on every block. All other crates must keep `#![forbid(unsafe_code)]`. See [AGENTS.md](./AGENTS.md#3-rust--safety-standards).
- **Essential tests only:** Write tests for security boundaries, wire/service contracts, data integrity, core logic, and real bugs. Do not add trivial tests asserting constants or duplicating type-checker guarantees.
- **Open-source hygiene:** Keep commits, PRs, code, and docs in clear English with zero telemetry, zero credentials, and zero private or personal references.

## Pull Requests

1. Open pull requests ready for review (avoid long-lived drafts).
2. Keep each PR focused on a single logical change.
3. Describe what changed, why, and how to reproduce or verify the behavior.
4. Wait for all CI checks and review feedback to resolve before merge.

# Termoth

Cross-platform GPU-accelerated terminal for Windows, macOS, and Linux, powered by `libghostty-vt`, Rust, and GPUI.

- **License:** Apache-2.0
- **Telemetry:** None. Zero background analytics, crash uploads, or phone-home checks.
- **Paywall:** None. Every feature is open source.

## Why Termoth

Termoth combines a standards-compliant VT emulator core (`libghostty-vt`), a resilient local daemon protocol for persistent multi-pane sessions, and a keyboard-first GPU interface designed for high-density shell and AI-assisted workflows.

## Architecture

Termoth is organized as a modular Rust workspace with strict crate boundaries:

| Crate | Purpose |
| --- | --- |
| `crates/termoth-theme` | Pure-Rust visual tokens: dark palette, 4 cursor attention states, elevation, spacing, radii, motion curves, chrome geometry, and typography scale (`Figtree` + `JetBrains Mono`). |
| `crates/termoth-redact` | Linear-time, ReDoS-immune secret redactor (`regex-automata` + `aho-corasick`) with 4-hex SHA-256 correlation tags, plus destructive command and sensitive path risk classification. |
| `crates/termoth-protocol` | Versioned binary IPC framing (`TMTH` magic, 4 priority lanes, 16 MiB frame ceiling, `postcard` serialization) and compare-and-swap approval protocol schemas. |
| `crates/termoth-vt-sys` | Raw FFI bindings and SHA-256 verified artifact integration for `libghostty-vt`. |
| `crates/termoth-vt` | Safe Rust wrapper isolating all `unsafe` VT calls behind a sound terminal grid and state API. |
| `xtask` | Workspace maintenance and verification automation. |

## Security Posture

- **Secret redaction boundary:** API keys, tokens, PEM private keys, bearer headers, database URLs, and `.env` assignments are redacted in linear time before leaving local boundaries.
- **Clipboard isolation:** OSC 52 clipboard reads are denied by default.
- **Owner-only local IPC:** Daemon sockets and named pipes are restricted to the local owning user, with strict framing limits and CAS SHA-256 verification on interactive approvals.
- **Verified native artifacts:** Native VT dependencies are validated against pinned SHA-256 checksums.

See [SECURITY.md](./SECURITY.md) for reporting guidelines and full details.

## Status

Termoth is in early active development (**Milestone M0 — Workspace Scaffold & Core Crates**). Core theme, redaction, protocol, and VT binding crates are being built first ahead of the daemon, PTY host, and GPUI desktop frontend.

## Documentation

- [UI Design Specification](./docs/design-spec.md)
- [Contributing Guide](./CONTRIBUTING.md)
- [Engineering Standards](./AGENTS.md)
- [Security Policy](./SECURITY.md)
- [Third-Party Notices](./THIRD_PARTY_NOTICES.md)
- [License](./LICENSE)

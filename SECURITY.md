# Security Policy

## Supported Versions

Termoth is currently in pre-1.0 development. Security fixes are applied to `main` and the latest `0.1.x` releases.

| Version | Supported |
| --- | --- |
| `main` / `0.1.x` | Yes |

## Reporting a Vulnerability

Please report security vulnerabilities privately using GitHub Private Vulnerability Reporting:

- **Report here:** <https://github.com/mussitech/termoth/security/advisories/new>

Do **not** open public GitHub issues, pull requests, or discussions for suspected security bugs.

When submitting a report, please include:

- The affected crate or component (for example, `termoth-redact`, `termoth-protocol`, or `termoth-vt`).
- Minimal steps to reproduce or a proof-of-concept input.
- Expected impact and any suggested remediation.

We aim to acknowledge reports promptly, confirm reproducibility, and coordinate disclosure once a fix is ready.

## Security Boundaries

Termoth is designed around the following defensive boundaries:

1. **Secret Redaction (`termoth-redact`):** Detects and redacts credentials (cloud keys, LLM/API tokens, GitHub/Slack/Stripe tokens, JWTs, PEM private keys, Bearer headers, database URL passwords, `.env` assignments, and custom rules) using linear-time finite automata (`regex-automata` + `aho-corasick`) so adversarial terminal output cannot trigger catastrophic backtracking (ReDoS). Replacements emit `[REDACTED:<kind>:<sha256-4>]` for correlation without leaking raw bytes.
2. **Clipboard Isolation (OSC 52):** Terminal escape sequences requesting clipboard reads (`OSC 52` query) are denied by default to prevent untrusted remote output from reading local clipboard contents.
3. **Owner-Only Local IPC & Framed Protocol (`termoth-protocol`):** Local daemon communication is restricted to owner-only Unix domain sockets (`0600` inside a `0700` directory) and owner-SID Windows named pipes. Frames enforce the `TMTH` magic bytes, `PROTOCOL_MAJOR` compatibility, and a strict 16 MiB payload cap (`MAX_FRAME_BYTES`) before allocation. Interactive approval resolutions require compare-and-swap verification against `expected_payload_sha256`.
4. **Verified Native Artifacts (`termoth-vt-sys`):** Native `libghostty-vt` artifacts are verified against pinned SHA-256 digests prior to linking.
5. **Zero Telemetry:** Termoth does not collect analytics, usage metrics, or automatic crash uploads.

## Audit Status

Termoth has **not yet undergone an independent third-party security audit**. It is under active early development and should be evaluated accordingly before deployment in high-assurance environments.

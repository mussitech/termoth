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
5. **Approval levels are a guardrail, not a boundary:** The daemon applies the approval level and records who decided. It tells the app from a program in a terminal by walking the parents of the connected process: one that leads to a terminal's shell may not change the level or approve as you, and an agent may approve only from inside a Termoth terminal other than the one the request came from, so one outside every terminal, as through another terminal program's `tmux` server, may only deny. `termoth asks approve` also says which terminal its environment names. This stops a mistaken agent. It does not stop a hostile program running as your user: such a program can detach from its terminal and speak the protocol as the app does, edit the saved level, type into another terminal with `termoth ctl send`, or start one with `termoth ctl spawn` that approves. What **Ask me only when risky** approves at once is judged by its text: a command's words, without the repository's git configuration; the paths that exist are resolved inside the project (the git repository, else the folder the call runs in; never the home folder, what is above it, the root of a disk or, without a repository, of a volume mounted on macOS or Linux, and under a hidden folder only a repository where agents keep worktrees) when checked, branch names are looked up in the repository's ref files (a remote branch is taken to be a commit, as git writes it), secrets files and their backup copies are told by name only, and a program may change them before the agent acts; a reading tool's paths, with links resolved at the moment of the check, which a program may change before the agent reads. A search over a folder that returns only names can still say which hidden files match.
6. **Zero Telemetry:** Termoth does not collect analytics, usage metrics, or automatic crash uploads.

## Audit Status

Termoth has **not yet undergone an independent third-party security audit**. It is under active early development and should be evaluated accordingly before deployment in high-assurance environments.

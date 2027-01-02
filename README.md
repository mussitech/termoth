# Termoth

Termoth is a terminal app written in Rust, with a GPUI desktop window and `libghostty-vt` for terminal emulation. A background daemon (`termothd`) owns the shells, apart from the window. It is pre-1.0, Apache-2.0 and has no telemetry. The app asks GitHub for the latest release, without any identifier, shortly after launch and every 6 hours; GitHub sees your IP address, as with any request; `Check for updates` in Settings turns that off.

There are **no published downloads yet**: you build it from source.

## What works today

No step here puts `termoth` or `termoth-hook` on your `PATH`: where this README names them, run them by their full path, such as `target/release/termoth` (`target\release\termoth.exe` on Windows).

On Windows, Termoth cannot resume or forget [mthop](https://www.npmjs.com/package/mthop) sessions yet.

- **Terminal, splits, tabs and workspaces.** Workspaces and tabs live in the sidebar, and a tab can be split right or down. Drag the edge of the sidebar, of the Agents menu or of the Settings menu to set its width.
- **Scroll history.** The wheel, the trackpad and `Shift+PageUp`, `PageDown`, `Home` or `End` move through a terminal's past output. The daemon holds the history in memory, up to 32 MiB per terminal. In a full-screen program the wheel sends arrow keys instead.
- **Links.** Hold `⌘` (macOS) or `Ctrl` (Linux, Windows) and click an `http`, `https` or `mailto` link to open it. Hovering shows where it leads.
- **Mouse in programs.** A program that asks for the mouse gets clicks, drags, motion and the wheel. Hold `Shift` to select text instead; outside a full-screen program, `Shift` and the wheel scroll the history.
- **One app.** Opening Termoth again brings the running window to the front and ends the new start, which starts and changes nothing. If the running one does not answer within 10 seconds, the new start says so and ends. A copy with its own state or runtime folder runs beside it, as does a version from before this rule. Where the lock cannot be used (a read-only folder, a filesystem without locks, on Windows a pipe of that name that is not yours), the app starts all the same. On Linux under Wayland the compositor may only mark the window.
- **Closing ends it.** Quitting the app or closing its window ends every terminal, what runs in it (background jobs and prompt helpers of its shell too; on macOS and Linux a process that left the session, as a `tmux` server does, stays) and `termothd`. Closing a pane, a tab or a workspace, restarting a shell and quitting first ask when something is running or an approval is waiting (a shell at its prompt with only its own helpers asks nothing; on macOS and Linux every background job is asked about, also one detached from the terminal, as with `nohup` or output sent to `/dev/null`, and only a worker that answers the shell through a pipe, as a prompt's or autosuggestion's does, is not; another user's, such as under `sudo`, is named as one that may stay); no held approval is approved: it is denied, except a Claude Code `PermissionRequest`, which Termoth leaves undecided, as Claude Code asks it itself. On macOS the Dock's **Quit** and a scripted quit ask the same way. Your workspaces, tabs and agent sessions come back at the next start, with new shells. **Ask before closing** in Settings → Windows & tabs can ask always or never; with **Never**, what runs ends without a question. Command line, hook and daemon requests are never asked.
  - Terminals outlive the app only when nobody quit it: after a crash or a kill, while it restarts itself for an update, or when the system ends your session (a logout, restart or shutdown is not held up). The next start reconnects to them. This needs `termothd` next to the app binary (or already running).
  - Another app connected to the same daemon keeps its terminals, and a daemon from an older version is left running; quitting says so first. A terminal opened with `termoth ctl spawn` while no app is open stays until something ends it.
  - A daemon that is already running does not pick up a rebuild. To load the new build, run `termoth ctl shutdown`, which closes every terminal, and start the app again. On Windows, close the app and shut the daemon down before you rebuild, because running programs cannot be replaced.
  - On macOS and Linux the app starts the daemon in its own session, so `Ctrl+C` in, or closing, the shell that launched the app does not stop it, also when that shell is a Termoth terminal. On Windows it starts the daemon without a console window; no automated test there covers the daemon surviving the shell that launched the app. A daemon you run yourself in a terminal stops with that terminal.
  - If no daemon is running and the app cannot start one, it runs one inside its own process, and those terminals end with the app. If connecting fails for another reason, such as unsafe permissions on the socket, the app reports an error instead.
  - Running programs and scroll history do not survive a reboot or the end of the daemon. `termoth ctl shutdown` stops the daemon and closes every terminal.
- **Tabs after a restart.** After a reboot or the end of the daemon, the app reopens your workspaces, tabs and splits with fresh shells, in their saved folders where it can. A terminal that was running an [mthop](https://www.npmjs.com/package/mthop) session offers to resume it; nothing resumes without a click.
- **Agent View.** What waits for you and your terminals on one page, an activity timeline on another, and a box to send text to the focused terminal. With [mthop](https://www.npmjs.com/package/mthop) installed it also lists its agent sessions: go to the terminal that runs one, resume a closed one or forget closed ones.
- **Agent approvals and hooks.** `termoth-hook` reads a hook payload as JSON on stdin and sends it to the daemon. `PermissionRequest` and `PreToolUse` events are approval requests; the approval level, below, says which of them wait. A waiting one is approved or denied in the app or with `termoth asks`: `asks approve` and `asks deny` need the ID and the `--sha256` value shown by `termoth asks list`. A denial is answered in each agent's own format, and an approval covers that one tool call. Approving a Codex `PreToolUse` prints `{}`, as Codex has no such answer there: its own permission rules still apply. `{}` is no decision, not a denial, and those rules may allow the action. The hook also prints it when the daemon is not running, for events that are not asks, when you answered in the agent's own question, and for a wrong command line (which it reports on stderr). If nobody answers within the timeout, Claude Code and `agy` are told to ask you themselves on `PreToolUse`; Codex and `generic` get `{}`. If a request cannot be shown (unreadable JSON, over 1 MiB) or Termoth fails while the daemon is running (a daemon that never shows the request, a request not prepared within the hook's time, and, for waits over 4 seconds, one sent with almost none of that time left included), Claude Code and `agy` are told to ask you, and Codex and `generic` are blocked with the reason. A Claude Code `PermissionRequest` gets `{}` in these cases, as its own dialog is already asking. A hook run without `--timeout-ms` waits as long as set in Settings (2 minutes when nothing is set), and at most 25 seconds for `agy`, which stops a hook after 30 seconds by default and then runs the tool. To wait longer with `agy`, raise both in its hook entry: `"command": "/path/to/termoth-hook --agent agy --event PreToolUse --timeout-ms 120000", "timeout": 150`. Typing in the pane withdraws only a Claude Code `PermissionRequest`, which Claude Code also asks there; every other ask stays until you answer it or it times out. When its pane closes or exits, or the daemon shuts down, such an ask is denied, because the agent can outlive both. You add the hook to your agent's settings yourself, for example:

  ```sh
  /path/to/termoth/target/release/termoth-hook --agent claude --event PermissionRequest
  ```

  Replace `/path/to/termoth` with your clone (on Windows the file is `termoth-hook.exe`). `--agent` accepts `claude`, `codex`, `agy` and `generic`.
- **Approval levels.** The daemon applies one of three levels to each new request:
  - **Ask me**: every request waits for you, in the app. `asks approve` is refused; `asks deny` always works.
  - **Only when risky** (the app's default): reading goes through, another agent may approve other normal requests, and anything risky or unclear waits for you. In detail:
    - Approved at once: single read-only commands such as `ls`, `cat src/main.rs`, `pwd`, `git status`, `git log --oneline` and `git diff --stat`, run inside the project, without redirection, substitution, chaining, absolute paths, `..`, hidden files or files that usually hold secrets (`credentials.json`, `secrets.yaml`, `*.tfstate`, `kubeconfig` and the like, and backup copies of them such as `.bak`, `-old`, `_copy` or `~`). A `git` command passes only inside a git repository of the project: outside one, `git diff` compares any two files and prints them. In a submodule it waits, and so does a path after `--` that starts with `:`, which git reads as a pattern. `git log -p`, `git diff` and `git show` print file contents, so they pass only with the files named after `--`. A revision given to `git show`, or to a `git diff` that prints contents, must be one Termoth knows is not a single file: `HEAD`, an ancestor such as `main~2`, or a local or remote branch found in the repository's refs, as `main` or `origin/main`. A tag, a commit hash or a name Termoth cannot find there waits. A range such as `main...HEAD` passes there when each end is `HEAD` or such a branch, with or without `~n` (in `git diff`, with files after `--`). `git log` and a summary such as `git diff --stat` print no contents, so their revisions and ranges are not checked this way. And the reading tools of Claude Code (`Read`, `Grep`, `Glob`, `LS`) and `agy` (`read_file`, `view_file`, `list_dir`, `grep_search`, `find_by_name`) when every path is inside the project, with `..` and links resolved, and names nothing hidden or secret. A search that returns matching lines passes on one file only.
    - Another agent, with `asks approve` from a Termoth terminal other than the one that asked: a request rated normal of which Termoth has the whole command, such as `rm notes.txt` or `python3 x.py`; a file edit (`Write`, `Edit`, `MultiEdit`, `NotebookEdit`, and `agy`'s `write_file`, `edit_file`, `write_to_file`, `replace_file_content` and `multi_replace_file_content`) or a Codex `apply_patch`, when every file it writes is inside the project, reached by no link, not hidden and not a secrets file; and Claude Code's `WebSearch`, `WebFetch` and subagents (`Task`, `Agent`), which the request shows. A file edit is titled by the tool and the file, from the project folder when it is in the checkout the agent works in (the whole request keeps the full path); Termoth does not see what it writes, and the request says `content not seen` with its size. A path with whitespace other than plain spaces, or with two spaces in a row, is yours alone. A subagent or web request too long to show whole is yours alone. An approver outside every Termoth terminal, such as another terminal program or an agent inside `tmux`, cannot prove it is another agent: it can only deny.
    - Only you, in the app: a request rated elevated or critical, one Termoth does not see whole, MCP and other tools it does not know, and anything that runs outside the project.

    The project is the git repository that holds the folder the agent runs in, else that folder; for `agy` with several workspaces, each one. The main checkout and the git worktrees of that repository are part of it, when git's two records of a worktree name each other. The home folder, the folders above it, `~/Library` on macOS, `AppData\Roaming` on Windows and the root of a disk or drive are never one. Outside a git repository, neither is a folder with a hidden part, nor (on macOS and Linux) the root of a mounted volume. A repository is never hidden itself, and under a hidden folder it counts only where agents keep worktrees: `.worktrees/`, `.claude/worktrees/`, `.codex/worktrees/`, `.cursor/worktrees/`, `.gemini/worktrees/`, `.gemini/antigravity/worktrees/` and `.gemini/antigravity-cli/worktrees/`. Of the hidden files only `.gitignore`, `.gitkeep`, `.dockerignore`, `.editorconfig` and `.prettierrc`, `.prettierrc.json` and `.prettierignore` count as ordinary; the two `.prettierrc` files can load plugins, so only you approve a change to them.
  - **Full automation**: every request is approved at once, except a question an agent asks you (such as a plan to accept) and a request that does not say which tool it is for. Those are yours alone at every level.

  Only the app changes the level, in Settings → Agents & approvals, and requests already waiting keep waiting. A daemon that no app has told the level is at **Ask me**. `termoth hooks` and the Hook Inspector say who decided each request. A repository's own git configuration can run programs during `git diff` or `git status`. This guards against a mistaken agent, not against a hostile program: see [SECURITY.md](SECURITY.md).
- **Workflow pack checks.** `termoth pack check <FILE>` validates a TOML pack, and `termoth pack list` reads the packs directory. Neither needs the daemon. Hooks declared in a pack are listed, never run. While the daemon runs, it also reads the Markdown files a pack watches (`[[watch_files]]`) and lists the decisions pending in them in Pending Asks.

**Check every request in the agent's own terminal before you approve it.** An expanded approval (**Inspect**) shows the exact command above a redacted summary of the request:

- The exact command is not redacted, so it may show secrets. It covers command and argument fields only, not the environment, shell or working folder; for a reading tool it is the folder and the paths or patterns it names. A command too long to keep is marked incomplete.
- There is no exact command when Termoth cannot tell that it has the whole one, such as for a file edit with no command. The screen then says it is not available.
- A selected card in Pending Asks whose redacted text hides part of the command previews the exact one instead, so a password in it is on screen.
- `termoth asks` and a collapsed card show only the redacted summary.

In the summary:

- The title can be the description the agent wrote, not the command.
- A request with a recognised file path and no command shows the tool name and the path, not the file content.
- Secrets that match known patterns (common API keys and tokens, private keys, passwords in database URLs, `NAME=value` settings whose name ends in a known word, such as `..._TOKEN` or `..._PASSWORD`) are redacted; others, such as a password passed as `--password hunter2`, are shown. Some characters are removed and long text is cut. If Termoth finds no command or file path in the request, it shows the tool's input, which can include file content and secrets; otherwise other fields can be left out.

The risk level is only a hint. If anything is unclear, deny the request.

| Action | macOS | Linux and Windows |
| --- | --- | --- |
| New tab | `⌘T` | `Ctrl+Shift+T` |
| Next / previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Tab 1 to 8, last tab | `⌘1`..`⌘8`, `⌘9` | `Ctrl+Shift+1`..`8`, `Ctrl+Shift+9` |
| Split right | `⌘D` | `Ctrl+Shift+D` |
| Split down | `⌘⇧D` | `Ctrl+Alt+Shift+D` |
| Agent View | `⌘⇧V` | `Ctrl+Alt+Shift+V` |
| Command palette | `⌘⇧P` | `Ctrl+Shift+P` |
| Clear screen and history | `⌘K` | `Ctrl+Shift+K` |
| Select all, history included | `⌘A` | `Ctrl+Shift+A` |
| Pending approvals | `⌘J` | `Ctrl+Shift+J` |
| Next tab waiting for you | `⌘⇧U` | `Ctrl+Alt+Shift+U` |
| Hook Inspector | `⌘⇧H` | `Ctrl+Alt+Shift+H` |

`termoth --help` lists the command-line commands.

## Platforms

CI runs `cargo test --workspace` and Clippy on macOS, Windows and Linux. For Linux, CI builds `libghostty-vt` from the pinned sources in its own step and links that copy; it does not go through `TERMOTH_VT_FROM_SOURCE`. A separate workflow, started by hand, runs `cargo xtask package` on all three systems (on Linux with `TERMOTH_VT_FROM_SOURCE=1`) and starts the packaged daemon and command line. It publishes nothing. There is **no automated check of the window itself** on any platform.

| Platform | State |
| --- | --- |
| macOS, Apple silicon | Tested in CI. The app bundle declares macOS 13 or later. Local install command available. |
| Windows, x86_64 | Tested in CI. No installer. |
| Linux, x86_64 | Tested in CI. `libghostty-vt` has to be built from source. No installer. |
| Intel Mac, Windows ARM64, Linux ARM64 | Targets are listed in the build manifest, but CI does not test them. |

## Build from source

You need:

- [rustup](https://rustup.rs/). The toolchain (1.101.0) is pinned in `rust-toolchain.toml`.
- `git`, `curl` and network access. The build downloads `libghostty-vt` and checks its SHA-256.
- A C toolchain: Xcode Command Line Tools on macOS, the MSVC build tools on Windows.
- On Linux, [Zig](https://ziglang.org/download/) 0.17.1 and these packages (Debian and Ubuntu names). The build accepts Zig 0.17.0 or later, but the source build is tested only with 0.17.1. Put `zig` on your `PATH`, or set `TERMOTH_VT_ZIG` to its full path (`ZIG` also works).

  ```sh
  sudo apt-get install build-essential pkg-config libfontconfig-dev libwayland-dev libx11-xcb-dev libxcb-randr0-dev libxcb-xfixes0-dev libxkbcommon-dev libxkbcommon-x11-dev
  ```

  Running the window also needs a Vulkan driver.

Clone, then build the four binaries. Linux only: first run `export TERMOTH_VT_FROM_SOURCE=1`, in the same shell as the build.

```sh
git clone https://github.com/mussitech/termoth.git
cd termoth
cargo build --release -p termoth-app -p termoth-daemon -p termoth-cli -p termoth-hook
```

Run the app:

```sh
./target/release/termoth-app
```

On Windows, run `target\release\termoth-app.exe`. To use the same ConPTY files that `package` ships, also run `cargo xtask stage-conpty --profile release`.

On macOS and Linux, the app will not start a `termothd` that is group- or world-writable, or that sits in such a folder (a umask of `002` causes this); the daemon then runs inside the app. To fix it, run `chmod go-w target/release target/release/termothd`.

**Do not share binaries built this way.** They contain local paths from your machine.

### Install on macOS

After the release build:

```sh
cargo xtask bundle-macos --release --install
```

This writes `target/release/Termoth.app` and installs a copy in `~/Applications`. It refuses to install if `~/Applications` is a symlink or is group- or world-writable. The command-line tools are inside the bundle, in `Termoth.app/Contents/Resources/bin/` (`termoth` and `termoth-hook`). The bundle has an ad-hoc signature only: it is not certificate-signed or notarized. It is for your own machine, because it contains the local paths mentioned above.

### Package

`cargo xtask package` makes a clean release build for the host and archives it. It has run on Apple silicon macOS, x86_64 Windows and x86_64 Linux. Cargo runs offline in it, so fetch the inputs first.

It stops if a cargo config file (in the checkout, a parent folder or the cargo home) sets something it cannot override, such as `[env]`, `[source]` or `[profile.release]`. Remove that setting for the run.

macOS:

```sh
cargo fetch --locked
cargo xtask fetch-vt
cargo xtask package
```

Windows:

```sh
cargo fetch --locked
cargo xtask fetch-vt
cargo xtask stage-conpty
cargo xtask package
```

Linux:

```sh
cargo fetch --locked
cargo xtask package
```

On Linux, keep `TERMOTH_VT_FROM_SOURCE=1` exported in that shell and have `readelf` (binutils) installed. The build there downloads the `libghostty-vt` sources on every run, so it still needs network access, `curl` and Zig.

The result is a folder, `target/package/termoth-<version>-<os>-<arch>/` (change the parent with `--out <dir>`), holding a `.tar.gz` (`.zip` on Windows) and `SHA256SUMS`. The archive contains:

- macOS: `Termoth.app`
- Windows: the four executables, the terminal libraries, Microsoft's `OpenConsole.exe` and the icon
- Linux: `bin/`, a desktop entry and icons under `share/`, and `RUNTIME_LIBRARIES.txt`
- all platforms: license files and `SOURCE.txt` (commit and whether the tree was clean)

The command remaps local build paths and refuses to produce an archive if it still finds them. The result is not certificate-signed or notarized.

## Data and settings

| What | macOS and Linux | Windows |
| --- | --- | --- |
| Daemon database (`state.db`) and window layout (`workspace-ui.json`) and UI preferences (`choice-*`) | `$XDG_STATE_HOME/termoth/`, else `~/.termoth/` | `%LOCALAPPDATA%\termoth\` |
| Workflow packs | `$XDG_CONFIG_HOME/termoth/packs/`, else `~/.config/termoth/packs/` | `%APPDATA%\termoth\packs\` |
| Daemon endpoint | `$XDG_RUNTIME_DIR/termoth/termothd.sock`, else `~/.termoth/run/termothd.sock` | a named pipe specific to your user |
| Downloaded `libghostty-vt` | `$XDG_CACHE_HOME/termoth/`, else `~/.cache/termoth/` | `%LOCALAPPDATA%\termoth\cache\` |

`workspace-ui.json` keeps what is needed to reopen tabs (titles, layout, local folders, and each mthop session's name, tool, last use and whether it is still to be offered or was resumed) with no commands or screen text. A layout file that cannot be used is never saved over: a damaged one is renamed to `workspace-ui.damaged-N.json` beside it, and one refused for its size or permissions to `workspace-ui.refused-N.json`, four of each at most. Termoth's folder, if its permissions were loosened, is made yours only again before the file is read. One written by a newer Termoth, one that cannot be renamed, or one in a folder whose permissions cannot be fixed stays where it is, the layout is not saved, and the window says so. Every save tries again: once the cause is gone, a file that was never read is renamed to `workspace-ui.kept-N.json`, the layout is saved, and the window says under what name the earlier one is. Each UI preference, such as a panel width or the terminal font, has a `choice-*` file of its own, written only when you change it.

`state.db` keeps no command text. Nothing an agent or a shell sends as text is written to it: no command, arguments, paths, folders, tool input, pane or notification titles, or reasons. What it keeps:

- Agent requests, up to 5,000 resolved: agent, hook event, tool name when Termoth knows it (else `other`), risk level, decision, times, and a SHA-256 of the request. Someone with the file could confirm a guess of a whole request, including a short password in it, by hashing it.
- An activity timeline of up to 10,000 events and up to 5,000 hook events, with the same fields.
- Terminal activity, which has no limit: pane status, command start and end times and exit codes, and when notifications arrived.

The text of requests, the timeline and hook events stays in the daemon's memory while it runs (the newest 2,000 timeline events, and 5,000 events and 12 MiB of text each for requests and for other hooks). After the daemon restarts, the history shows `command not kept` in its place. Earlier versions did write that text, with only known secret patterns redacted. At its first start, a newer daemon removes it from the existing rows, compacts the database and empties its write-ahead log, before it accepts clients. This cannot be undone, and it does not reach copies you or your system made of the file. If it fails (full disk, database in use or damaged), the daemon runs anyway, logs a warning and tries again at its next start. A database it has created or finished clearing has a newer schema version, which earlier versions refuse to open.

## More

- [Security policy](./SECURITY.md): how to report a vulnerability, and the security boundaries
- [Engineering rules](./AGENTS.md): crate layout and invariants
- [Contributing](./CONTRIBUTING.md)
- [UI design specification](./docs/design-spec.md)
- [Third-party notices](./THIRD_PARTY_NOTICES.md)
- License: [Apache-2.0](./LICENSE)

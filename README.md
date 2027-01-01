# Termoth

Termoth is a terminal app written in Rust, with a GPUI desktop window and `libghostty-vt` for terminal emulation. A background daemon (`termothd`) owns the shells, so they can outlive the window. It is pre-1.0, Apache-2.0 and has no telemetry.

There are **no published downloads yet**: you build it from source.

## What works today

No step here puts `termoth` or `termoth-hook` on your `PATH`: where this README names them, run them by their full path, such as `target/release/termoth` (`target\release\termoth.exe` on Windows).

- **Terminal, splits, tabs and workspaces.** Workspaces and tabs live in the sidebar, and a tab can be split right or down.
- **Persistent terminals.** Quitting the window leaves `termothd` and its shells running, and the app reconnects to it on the next start. This needs `termothd` next to the app binary (or already running). If the app cannot start it, it runs a daemon inside its own process and the terminals end with the app. `termoth ctl shutdown` stops the daemon and closes every terminal.
- **Agent approvals and hooks.** `termoth-hook` reads a hook payload as JSON on stdin and sends it to the daemon. `PermissionRequest` and `PreToolUse` events wait for you to approve or deny, in the app or with `termoth asks`. If the hook gets no decision (an error, or the timeout, 2 minutes by default), it prints `{}`. That is not a denial: the agent falls back to its own permission rules, which may allow the action. You add the hook to your agent's settings yourself, for example:

  ```sh
  /path/to/termoth/target/release/termoth-hook --agent claude --event PermissionRequest
  ```

  Replace `/path/to/termoth` with your clone (on Windows the file is `termoth-hook.exe`). `--agent` accepts `claude`, `codex`, `agy` and `generic`.
- **Workflow pack checks.** `termoth pack check <FILE>` validates a TOML pack, and `termoth pack list` reads the packs directory. Neither needs the daemon. Hooks declared in a pack are listed, never run.

**Read every command before you approve it.** The risk level shown next to it is only a hint. The approval screen can hide part of a request: secrets are redacted, some characters are removed, long text is cut and some fields are not shown. If anything is unclear, deny it and check in the agent's own terminal.

| Action | macOS | Linux and Windows |
| --- | --- | --- |
| New tab | `⌘T` | `Ctrl+Shift+T` |
| Split right | `⌘D` | `Ctrl+Shift+D` |
| Split down | `⌘⇧D` | `Ctrl+Alt+Shift+D` |
| Command palette | `⌘K` | `Ctrl+Shift+K` |
| Pending approvals | `⌘J` | `Ctrl+Shift+J` |

`termoth --help` lists the other commands.

## Platforms

CI runs `cargo test --workspace` on macOS, Windows and Linux, and runs Clippy on Linux. It does not build release packages, and there is **no automated check of the window itself** on any platform.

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
- On Linux, [Zig](https://ziglang.org/download/) 0.17.0 or later (0.17.1 recommended) and these packages (Debian and Ubuntu names):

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

This writes `target/release/Termoth.app` and installs a copy in `~/Applications`. The command-line tools are inside the bundle, in `Termoth.app/Contents/Resources/bin/` (`termoth` and `termoth-hook`). The bundle has an ad-hoc signature only: it is not certificate-signed or notarized. It is for your own machine, because it contains the local paths mentioned above.

### Package

`cargo xtask package` makes a clean release build for the host and archives it. So far it has only been run on Apple silicon macOS. Cargo runs offline in it, so fetch the inputs first.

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
| Daemon database (`state.db`) and window layout (`workspace-ui.json`) | `$XDG_STATE_HOME/termoth/`, else `~/.termoth/` | `%LOCALAPPDATA%\termoth\` |
| Workflow packs | `$XDG_CONFIG_HOME/termoth/packs/`, else `~/.config/termoth/packs/` | `%APPDATA%\termoth\packs\` |
| Daemon endpoint | `$XDG_RUNTIME_DIR/termoth/termothd.sock`, else `~/.termoth/run/termothd.sock` | a named pipe specific to your user |
| Downloaded `libghostty-vt` | `$XDG_CACHE_HOME/termoth/`, else `~/.cache/termoth/` | `%LOCALAPPDATA%\termoth\cache\` |

## More

- [Security policy](./SECURITY.md): how to report a vulnerability, and the security boundaries
- [Engineering rules](./AGENTS.md): crate layout and invariants
- [Contributing](./CONTRIBUTING.md)
- [UI design specification](./docs/design-spec.md)
- [Third-party notices](./THIRD_PARTY_NOTICES.md)
- License: [Apache-2.0](./LICENSE)

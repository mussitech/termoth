//! Clean-room Apache-2.0 OSC 133 / OSC 7 shell integration staging and command injection.
//!
//! Materializes static shell hook scripts into an owner-only (`0700` dirs, `0600` files) runtime
//! directory with symlink refusal, then configures interactive shell spawns (`zsh`, `bash`,
//! `fish`, `pwsh` / `powershell`) so `libghostty-vt` receives semantic prompt markers
//! (`OSC 133;A`, `P;k=s`, `B`, `C`, `D`) and working directory updates (`OSC 7`).
//!
//! Opt-out: set `TERMOTH_SHELL_INTEGRATION` to `0`, `off`, `false`, or `disabled` (ASCII
//! case-insensitive) in either the inherited environment or [`PtyConfig::env`].
//!
//! Fail-open guarantee: if staging fails for any reason (read-only filesystem, symlink refusal,
//! permission mismatch), shell injection is skipped and the shell spawns normally.

use crate::types::PtyConfig;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Environment variable that disables automatic shell integration when set to `0`, `off`,
/// `false`, or `disabled` (ASCII case-insensitive).
pub const SHELL_INTEGRATION_ENV_KEY: &str = "TERMOTH_SHELL_INTEGRATION";

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

const ZSH_ZSHENV: &str = r#"# Termoth clean-room shell integration (Apache-2.0) — Zsh .zshenv
if [[ -n "${ZDOTDIR:-}" ]]; then
  _termoth_zsh_stage_dir="$ZDOTDIR"
else
  _termoth_zsh_stage_dir=""
fi
if [[ -n "${TERMOTH_ORIG_ZDOTDIR_SET:-}" ]]; then
  export ZDOTDIR="${TERMOTH_ORIG_ZDOTDIR:-}"
else
  builtin unset ZDOTDIR
fi
_termoth_user_zdotdir="${ZDOTDIR:-${HOME:-}}"
if [[ -n "$_termoth_user_zdotdir" && -f "${_termoth_user_zdotdir}/.zshenv" && -r "${_termoth_user_zdotdir}/.zshenv" ]]; then
  builtin source "${_termoth_user_zdotdir}/.zshenv"
fi
if (( ${+ZDOTDIR} )); then
  export TERMOTH_ORIG_ZDOTDIR="$ZDOTDIR"
  export TERMOTH_ORIG_ZDOTDIR_SET=1
else
  builtin unset TERMOTH_ORIG_ZDOTDIR TERMOTH_ORIG_ZDOTDIR_SET
fi
if [[ -o interactive && -n "$_termoth_zsh_stage_dir" ]]; then
  export ZDOTDIR="$_termoth_zsh_stage_dir"
fi
builtin unset _termoth_user_zdotdir _termoth_zsh_stage_dir
"#;

const ZSH_ZPROFILE: &str = r#"# Termoth clean-room shell integration (Apache-2.0) — Zsh .zprofile
if [[ -n "${ZDOTDIR:-}" ]]; then
  _termoth_zsh_stage_dir="$ZDOTDIR"
else
  _termoth_zsh_stage_dir=""
fi
if [[ -n "${TERMOTH_ORIG_ZDOTDIR_SET:-}" ]]; then
  export ZDOTDIR="${TERMOTH_ORIG_ZDOTDIR:-}"
else
  builtin unset ZDOTDIR
fi
_termoth_user_zdotdir="${ZDOTDIR:-${HOME:-}}"
if [[ -n "$_termoth_user_zdotdir" && -f "${_termoth_user_zdotdir}/.zprofile" && -r "${_termoth_user_zdotdir}/.zprofile" ]]; then
  builtin source "${_termoth_user_zdotdir}/.zprofile"
fi
if (( ${+ZDOTDIR} )); then
  export TERMOTH_ORIG_ZDOTDIR="$ZDOTDIR"
  export TERMOTH_ORIG_ZDOTDIR_SET=1
else
  builtin unset TERMOTH_ORIG_ZDOTDIR TERMOTH_ORIG_ZDOTDIR_SET
fi
if [[ -o interactive && -n "$_termoth_zsh_stage_dir" ]]; then
  export ZDOTDIR="$_termoth_zsh_stage_dir"
fi
builtin unset _termoth_user_zdotdir _termoth_zsh_stage_dir
"#;

const ZSH_ZSHRC: &str = r#"# Termoth clean-room shell integration (Apache-2.0) — Zsh .zshrc
if [[ -n "${TERMOTH_ORIG_ZDOTDIR_SET:-}" ]]; then
  export ZDOTDIR="${TERMOTH_ORIG_ZDOTDIR:-}"
else
  builtin unset ZDOTDIR
fi
builtin unset TERMOTH_ORIG_ZDOTDIR TERMOTH_ORIG_ZDOTDIR_SET
_termoth_user_zdotdir="${ZDOTDIR:-${HOME:-}}"
if [[ -n "$_termoth_user_zdotdir" && -f "${_termoth_user_zdotdir}/.zshrc" && -r "${_termoth_user_zdotdir}/.zshrc" ]]; then
  builtin source "${_termoth_user_zdotdir}/.zshrc"
fi
builtin unset _termoth_user_zdotdir

_termoth_setup_zsh_integration() {
  builtin emulate -L zsh
  [[ -o interactive ]] || return 0
  (( ${+_termoth_zsh_loaded} )) && return 0
  builtin typeset -gi _termoth_zsh_loaded=1
  builtin typeset -gi _termoth_in_cmd=0

  builtin typeset -g _termoth_ps1_open=$'%{\e]133;A;cl=line\a%}'
  builtin typeset -g _termoth_ps1_close=$'%{\e]133;B\a%}'
  builtin typeset -g _termoth_ps2_open=$'%{\e]133;P;k=s\a%}'
  builtin typeset -g _termoth_ps2_close=$'%{\e]133;B\a%}'

  _termoth_emit_osc7() {
    builtin emulate -L zsh
    builtin setopt NO_MULTIBYTE EXTENDED_GLOB
    local pwd_str="$PWD"
    local encoded=""
    if [[ "$pwd_str" == [A-Za-z0-9._~/-]# ]]; then
      encoded="$pwd_str"
    else
      local LC_ALL=C
      local i ch hex
      local len=${#pwd_str}
      for (( i = 1; i <= len; i++ )); do
        ch="${pwd_str[i]}"
        case "$ch" in
          [A-Za-z0-9._~/-])
            encoded+="$ch"
            ;;
          *)
            builtin printf -v hex '%%%02X' "'$ch"
            encoded+="$hex"
            ;;
        esac
      done
    fi
    builtin printf '\e]7;file://localhost%s\a' "$encoded"
  }

  _termoth_unwrap_prompts() {
    builtin emulate -L zsh
    PS1="${PS1//$_termoth_ps1_open/}"
    PS1="${PS1//$_termoth_ps1_close/}"
    PS2="${PS2//$_termoth_ps2_open/}"
    PS2="${PS2//$_termoth_ps2_close/}"
  }

  _termoth_precmd() {
    local _termoth_exit=$?
    local _termoth_has_pp=0
    [[ -o promptpercent ]] && _termoth_has_pp=1
    builtin emulate -L zsh

    if (( _termoth_in_cmd )); then
      builtin printf '\e]133;D;%d\a' "$_termoth_exit"
      _termoth_in_cmd=0
    fi

    _termoth_emit_osc7

    if [[ "${precmd_functions[-1]:-}" != "_termoth_precmd" ]]; then
      precmd_functions=(${precmd_functions:#_termoth_precmd} _termoth_precmd)
    fi

    _termoth_unwrap_prompts
    if (( _termoth_has_pp )); then
      PS1="${_termoth_ps1_open}${PS1}${_termoth_ps1_close}"
      PS2="${_termoth_ps2_open}${PS2}${_termoth_ps2_close}"
    else
      builtin printf '\e]133;A;cl=line\a'
    fi
  }

  _termoth_preexec() {
    builtin emulate -L zsh
    _termoth_unwrap_prompts
    _termoth_in_cmd=1
    builtin printf '\e]133;C\a'
  }

  builtin typeset -ga precmd_functions preexec_functions
  precmd_functions=(${precmd_functions:#_termoth_precmd} _termoth_precmd)
  preexec_functions=(${preexec_functions:#_termoth_preexec} _termoth_preexec)
}
_termoth_setup_zsh_integration
builtin unfunction _termoth_setup_zsh_integration 2>/dev/null || true
"#;

const BASH_INIT_SCRIPT: &str = r#"# Termoth clean-room shell integration (Apache-2.0) — Bash (>= 4.4)
if [[ -n "${TERMOTH_BASH_LOGIN:-}" ]]; then
  unset TERMOTH_BASH_LOGIN
  if [[ -r /etc/profile ]]; then
    builtin source /etc/profile
  fi
  if [[ -n "${HOME:-}" ]]; then
    if [[ -r "${HOME}/.bash_profile" ]]; then
      builtin source "${HOME}/.bash_profile"
    elif [[ -r "${HOME}/.bash_login" ]]; then
      builtin source "${HOME}/.bash_login"
    elif [[ -r "${HOME}/.profile" ]]; then
      builtin source "${HOME}/.profile"
    fi
  fi
else
  if [[ -r /etc/bash.bashrc ]]; then
    builtin source /etc/bash.bashrc
  fi
  if [[ -n "${HOME:-}" && -r "${HOME}/.bashrc" ]]; then
    builtin source "${HOME}/.bashrc"
  fi
fi

if [[ $- != *i* ]]; then
  return 0 2>/dev/null || exit 0
fi

if (( ${BASH_VERSINFO[0]:-0} < 4 || (${BASH_VERSINFO[0]:-0} == 4 && ${BASH_VERSINFO[1]:-0} < 4) )); then
  return 0 2>/dev/null || exit 0
fi

if [[ -n "${_termoth_bash_loaded:-}" ]]; then
  return 0 2>/dev/null || exit 0
fi
_termoth_bash_loaded=1
_termoth_in_cmd=0
_termoth_at_prompt=0
_termoth_last_exit=0
_termoth_ps1_open=$'\[\033]133;A;redraw=last;cl=line;aid='"${BASHPID}"$'\007\]'
_termoth_ps1_close=$'\[\033]133;B\007\]'
_termoth_ps2_open=$'\[\033]133;P;k=s\007\]'
_termoth_ps2_close=$'\[\033]133;B\007\]'

_termoth_emit_osc7() {
  local pwd_str="$PWD"
  local encoded=""
  if [[ "$pwd_str" =~ ^[A-Za-z0-9._~/-]+$ ]]; then
    encoded="$pwd_str"
  else
    local LC_ALL=C
    local i ch hex
    local len=${#pwd_str}
    for (( i = 0; i < len; i++ )); do
      ch="${pwd_str:i:1}"
      case "$ch" in
        [A-Za-z0-9._~/-])
          encoded+="$ch"
          ;;
        *)
          printf -v hex '%%%02X' "'$ch"
          encoded+="$hex"
          ;;
      esac
    done
  fi
  printf '\033]7;file://localhost%s\007' "$encoded"
}

_termoth_unwrap_prompts() {
  PS1="${PS1:-}"
  PS2="${PS2:-}"
  PS1="${PS1//"$_termoth_ps1_open"/}"
  PS1="${PS1//"$_termoth_ps1_close"/}"
  PS2="${PS2//"$_termoth_ps2_open"/}"
  PS2="${PS2//"$_termoth_ps2_close"/}"
}

_termoth_pre_prompt() {
  _termoth_last_exit=$?
  return "$_termoth_last_exit"
}

_termoth_post_prompt() {
  if (( _termoth_in_cmd )); then
    printf '\033]133;D;%d\007' "$_termoth_last_exit"
    _termoth_in_cmd=0
  fi
  _termoth_emit_osc7
  _termoth_unwrap_prompts
  PS1="${_termoth_ps1_open}${PS1}${_termoth_ps1_close}"
  PS2="${_termoth_ps2_open}${PS2}${_termoth_ps2_close}"
  _termoth_at_prompt=1
}

_termoth_orig_debug_trap=""
_termoth_prev_debug="$(trap -p DEBUG 2>/dev/null || true)"
if [[ -n "$_termoth_prev_debug" ]]; then
  _termoth_prev_debug="${_termoth_prev_debug#trap -- \'}"
  _termoth_prev_debug="${_termoth_prev_debug%\' DEBUG}"
  _termoth_orig_debug_trap="$_termoth_prev_debug"
fi
unset _termoth_prev_debug

_termoth_debug_trap() {
  local _termoth_dbg_exit=$?
  if [[ -z "${COMP_LINE:-}" && "${_termoth_at_prompt:-0}" == "1" ]]; then
    case "${BASH_COMMAND:-}" in
      _termoth_pre_prompt*|_termoth_post_prompt*)
        _termoth_at_prompt=0
        ;;
      *)
        _termoth_at_prompt=0
        _termoth_in_cmd=1
        _termoth_unwrap_prompts
        printf '\033]133;C\007'
        ;;
    esac
  fi
  if [[ -n "${_termoth_orig_debug_trap:-}" ]]; then
    eval "$_termoth_orig_debug_trap"
  fi
  return "$_termoth_dbg_exit"
}

if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null || true)" == "declare -a "* ]]; then
  if (( ${#PROMPT_COMMAND[@]} > 0 )); then
    PROMPT_COMMAND=("_termoth_pre_prompt" "${PROMPT_COMMAND[@]}" "_termoth_post_prompt")
  else
    PROMPT_COMMAND=("_termoth_pre_prompt" "_termoth_post_prompt")
  fi
elif [[ -n "${PROMPT_COMMAND:-}" ]]; then
  _termoth_pc="${PROMPT_COMMAND%"${PROMPT_COMMAND##*[![:space:]]}"}"
  _termoth_pc="${_termoth_pc%;}"
  PROMPT_COMMAND="_termoth_pre_prompt; ${_termoth_pc}; _termoth_post_prompt"
  unset _termoth_pc
else
  PROMPT_COMMAND="_termoth_pre_prompt; _termoth_post_prompt"
fi

trap '_termoth_debug_trap' DEBUG
"#;

const FISH_INTEGRATION_SCRIPT: &str = r#"# Termoth clean-room shell integration (Apache-2.0) — Fish
if set -q TERMOTH_ORIG_XDG_DATA_DIRS
    set -gx XDG_DATA_DIRS $TERMOTH_ORIG_XDG_DATA_DIRS
    set -e TERMOTH_ORIG_XDG_DATA_DIRS
else if set -q TERMOTH_XDG_DATA_DIRS_UNSET
    set -e XDG_DATA_DIRS
    set -e TERMOTH_XDG_DATA_DIRS_UNSET
end

status is-interactive; or exit
if set -q _termoth_fish_loaded
    exit
end
set -g _termoth_fish_loaded 1

function _termoth_restore_status --argument-names code
    return $code
end

function _termoth_emit_osc7
    set -l encoded (string escape --style=url -- "$PWD" 2>/dev/null)
    if test -z "$encoded"
        set encoded "$PWD"
    end
    set encoded (string replace -a '%2F' '/' -- "$encoded")
    printf '\e]7;file://localhost%s\a' "$encoded"
end

function _termoth_ensure_prompt_wrapped
    if functions -q fish_prompt
        set -l body (functions fish_prompt | string collect)
        if not string match -q '*_termoth_orig_fish_prompt*' -- "$body"
            functions --copy fish_prompt _termoth_orig_fish_prompt
            function fish_prompt
                set -l _termoth_status $status
                printf '\e]133;A;cl=line\a'
                _termoth_restore_status $_termoth_status
                _termoth_orig_fish_prompt
                printf '\e]133;B\a'
            end
        end
    end
end

function _termoth_on_prompt --on-event fish_prompt
    _termoth_ensure_prompt_wrapped
    _termoth_emit_osc7
end

function _termoth_on_preexec --on-event fish_preexec
    set -g _termoth_in_cmd 1
    printf '\e]133;C\a'
end

function _termoth_on_postexec --on-event fish_postexec
    set -l exit_code $status
    if set -q _termoth_in_cmd
        set -e _termoth_in_cmd
        printf '\e]133;D;%d\a' $exit_code
    end
end
"#;

const PWSH_INTEGRATION_SCRIPT: &str = r#"# Termoth clean-room shell integration (Apache-2.0) — PowerShell
Remove-Item Env:TERMOTH_PWSH_INTEGRATION -ErrorAction SilentlyContinue
if ($global:__TermothPwshLoaded) { return }
$global:__TermothPwshLoaded = $true
$global:__TermothInCmd = $false

$global:__TermothEsc = [string][char]0x1b
$global:__TermothBel = [string][char]0x07

if (Test-Path Function:\PSConsoleHostReadLine) {
    $global:__TermothOrigReadLine = $function:PSConsoleHostReadLine
    function global:PSConsoleHostReadLine {
        $line = & $global:__TermothOrigReadLine
        if (-not [string]::IsNullOrWhiteSpace($line)) {
            $global:__TermothInCmd = $true
            [Console]::Write("$($global:__TermothEsc)]133;C$($global:__TermothBel)")
        }
        return $line
    }
}

$global:__TermothOrigPrompt = $function:prompt
function global:prompt {
    $ok = $?
    $lastExit = $global:LASTEXITCODE
    if ($global:__TermothInCmd) {
        $global:__TermothInCmd = $false
        $code = if ($ok) { 0 } elseif ($null -ne $lastExit -and $lastExit -ne 0) { [int]$lastExit } else { 1 }
        [Console]::Write("$($global:__TermothEsc)]133;D;$code$($global:__TermothBel)")
    }

    $loc = $executionContext.SessionState.Path.CurrentLocation
    if ($loc.Provider.Name -eq 'FileSystem') {
        $rawPath = $loc.ProviderPath -replace '\\', '/'
        $segments = $rawPath -split '/'
        $encodedParts = for ($i = 0; $i -lt $segments.Length; $i++) {
            $seg = $segments[$i]
            if ($i -eq 0 -and $seg -match '^[A-Za-z]:$') {
                $seg
            } else {
                [System.Uri]::EscapeDataString($seg)
            }
        }
        $uriPath = ($encodedParts -join '/')
        if (-not $uriPath.StartsWith('/')) {
            $uriPath = '/' + $uriPath
        }
        [Console]::Write("$($global:__TermothEsc)]7;file://localhost$uriPath$($global:__TermothBel)")
    }

    $global:LASTEXITCODE = $lastExit
    $body = if ($null -ne $global:__TermothOrigPrompt) {
        & $global:__TermothOrigPrompt
    } else {
        "PS $($executionContext.SessionState.Path.CurrentLocation)> "
    }
    return "$($global:__TermothEsc)]133;A;cl=line$($global:__TermothBel)$body$($global:__TermothEsc)]133;B$($global:__TermothBel)"
}
"#;

/// Materialized owner-only paths for Termoth's embedded shell integration scripts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedShellIntegration {
    pub root: PathBuf,
    pub zsh_dir: PathBuf,
    pub bash_init: PathBuf,
    pub fish_data_dir: PathBuf,
    pub pwsh_script: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IntegrationShell {
    Zsh,
    Bash,
    Fish,
    PowerShell,
}

#[derive(Debug, Clone)]
pub(crate) struct ShellLaunchPlan {
    pub(crate) args: Vec<String>,
    pub(crate) env_set: Vec<(OsString, OsString)>,
    pub(crate) env_remove: Vec<OsString>,
}

/// Returns `true` when `value` explicitly disables shell integration (`0`, `off`, `false`, or
/// `disabled`, ASCII case-insensitive after trimming).
#[must_use]
pub fn is_shell_integration_disabled_value(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.eq_ignore_ascii_case("0")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("disabled")
}

/// Materializes Termoth's static shell integration scripts inside `root` with strict owner-only
/// permissions (`0700` directories, `0600` files on Unix) and symlink refusal.
///
/// `root`'s parent directory must already exist. Every managed directory and file under `root`
/// (including `root` itself) is verified not to be a symlink.
pub fn stage_shell_integration_in(root: &Path) -> io::Result<StagedShellIntegration> {
    #[cfg(unix)]
    let uid = current_uid()?;

    #[cfg(unix)]
    ensure_owner_only_dir(root, uid)?;
    #[cfg(not(unix))]
    ensure_non_symlink_dir(root)?;

    let zsh_dir = root.join("zsh");
    let bash_dir = root.join("bash");
    let fish_dir = root.join("fish");
    let fish_vendor_dir = fish_dir.join("vendor_conf.d");
    let pwsh_dir = root.join("pwsh");

    for dir in [&zsh_dir, &bash_dir, &fish_dir, &fish_vendor_dir, &pwsh_dir] {
        #[cfg(unix)]
        ensure_owner_only_dir(dir, uid)?;
        #[cfg(not(unix))]
        ensure_non_symlink_dir(dir)?;
    }

    #[cfg(unix)]
    let write_file =
        |dir: &Path, name: &str, bytes: &[u8]| write_owner_only_file(dir, name, bytes, uid);
    #[cfg(not(unix))]
    let write_file =
        |dir: &Path, name: &str, bytes: &[u8]| write_non_symlink_file(dir, name, bytes);

    let _ = write_file(&zsh_dir, ".zshenv", ZSH_ZSHENV.as_bytes())?;
    let _ = write_file(&zsh_dir, ".zprofile", ZSH_ZPROFILE.as_bytes())?;
    let _ = write_file(&zsh_dir, ".zshrc", ZSH_ZSHRC.as_bytes())?;
    let bash_init = write_file(
        &bash_dir,
        "termoth-bashrc.bash",
        BASH_INIT_SCRIPT.as_bytes(),
    )?;
    let _ = write_file(
        &fish_vendor_dir,
        "termoth-integration.fish",
        FISH_INTEGRATION_SCRIPT.as_bytes(),
    )?;
    let pwsh_script = write_file(
        &pwsh_dir,
        "termoth-integration.ps1",
        PWSH_INTEGRATION_SCRIPT.as_bytes(),
    )?;

    Ok(StagedShellIntegration {
        root: root.to_path_buf(),
        zsh_dir,
        bash_init,
        fish_data_dir: fish_dir,
        pwsh_script,
    })
}

/// Prepares shell integration argument and environment adjustments for `program` + `config`.
///
/// Returns `None` when opted out, when `program` is not a supported interactive shell invocation,
/// or when staging fails (fail-open).
pub(crate) fn prepare_shell_launch(program: &str, config: &PtyConfig) -> Option<ShellLaunchPlan> {
    if is_integration_opted_out(config) {
        return None;
    }

    let shell = classify_shell(program)?;
    if !is_interactive_shell_invocation(shell, &config.args) {
        return None;
    }

    let staged = stage_default_shell_integration().ok()?;
    match shell {
        IntegrationShell::Zsh => Some(build_zsh_plan(config, &staged)),
        IntegrationShell::Bash => Some(build_bash_plan(config, &staged)),
        IntegrationShell::Fish => Some(build_fish_plan(config, &staged)),
        IntegrationShell::PowerShell => Some(build_pwsh_plan(config, &staged)),
    }
}

fn is_integration_opted_out(config: &PtyConfig) -> bool {
    if let Some(val) = effective_env_value(config, SHELL_INTEGRATION_ENV_KEY) {
        return is_shell_integration_disabled_value(&val.to_string_lossy());
    }
    false
}

fn effective_env_value(config: &PtyConfig, key: &str) -> Option<OsString> {
    // Explicit `PtyConfig::env` overrides take precedence over inherited environment.
    // Check in reverse order so the last duplicate key matches `CommandBuilder::env` semantics.
    for (k, v) in config.env.iter().rev() {
        let matches = if cfg!(windows) {
            k.eq_ignore_ascii_case(key)
        } else {
            k == key
        };
        if matches {
            return Some(OsString::from(v));
        }
    }
    std::env::var_os(key)
}

fn classify_shell(program: &str) -> Option<IntegrationShell> {
    let raw_name = Path::new(program).file_name()?.to_str()?;
    let lower = raw_name.to_ascii_lowercase();
    let trimmed = lower.strip_prefix('-').unwrap_or(&lower);
    let base = trimmed.strip_suffix(".exe").unwrap_or(trimmed);
    match base {
        "zsh" => Some(IntegrationShell::Zsh),
        "bash" => Some(IntegrationShell::Bash),
        "fish" => Some(IntegrationShell::Fish),
        "pwsh" | "powershell" => Some(IntegrationShell::PowerShell),
        _ => None,
    }
}

fn is_interactive_shell_invocation(shell: IntegrationShell, args: &[String]) -> bool {
    match shell {
        IntegrationShell::Zsh => is_interactive_zsh_args(args),
        IntegrationShell::Bash => is_interactive_bash_args(args),
        IntegrationShell::Fish => is_interactive_fish_args(args),
        IntegrationShell::PowerShell => is_interactive_pwsh_args(args),
    }
}

fn is_interactive_zsh_args(args: &[String]) -> bool {
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            let opt = arg.to_ascii_lowercase();
            if opt == "norcs" || opt == "no_rcs" {
                return false;
            }
            skip_next = false;
            continue;
        }
        if arg == "--" {
            return false;
        }
        if arg == "-o" || arg == "+o" {
            skip_next = true;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let lower = long.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "command" | "no-rcs" | "norcs" | "no-globalrcs" | "version" | "help"
            ) {
                return false;
            }
            continue;
        }
        if let Some(short) = arg.strip_prefix('-') {
            if short.is_empty() {
                return false;
            }
            if short
                .bytes()
                .any(|b| matches!(b, b'c' | b'f' | b's' | b'v'))
            {
                return false;
            }
            continue;
        }
        if arg.starts_with('+') {
            continue;
        }
        // Positional script path: non-interactive execution.
        return false;
    }
    true
}

fn is_interactive_bash_args(args: &[String]) -> bool {
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--" {
            return false;
        }
        if matches!(arg.as_str(), "-o" | "+o" | "-O" | "+O") {
            skip_next = true;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let lower = long.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "norc"
                    | "noprofile"
                    | "posix"
                    | "rcfile"
                    | "init-file"
                    | "version"
                    | "help"
                    | "dump-strings"
                    | "dump-po-strings"
            ) {
                return false;
            }
            continue;
        }
        if let Some(short) = arg.strip_prefix('-') {
            if short.is_empty() {
                return false;
            }
            if short.bytes().any(|b| matches!(b, b'c' | b's')) {
                return false;
            }
            continue;
        }
        if arg.starts_with('+') {
            continue;
        }
        // Positional script path: non-interactive execution.
        return false;
    }
    true
}

fn is_interactive_fish_args(args: &[String]) -> bool {
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--" {
            return false;
        }
        if matches!(
            arg.as_str(),
            "-C" | "--init-command"
                | "-p"
                | "--profile"
                | "--profile-startup"
                | "-f"
                | "--features"
        ) {
            skip_next = true;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let lower = long.to_ascii_lowercase();
            if matches!(lower.as_str(), "command" | "no-config" | "version" | "help")
                || lower.starts_with("command=")
            {
                return false;
            }
            continue;
        }
        if let Some(short) = arg.strip_prefix('-') {
            if short.is_empty() {
                return false;
            }
            if short
                .bytes()
                .any(|b| matches!(b, b'c' | b'N' | b'v' | b'h'))
            {
                return false;
            }
            continue;
        }
        // Positional script path: non-interactive execution.
        return false;
    }
    true
}

fn is_interactive_pwsh_args(args: &[String]) -> bool {
    for arg in args {
        let trimmed = arg
            .strip_prefix('-')
            .or_else(|| arg.strip_prefix('/'))
            .unwrap_or("");
        if trimmed.is_empty() {
            // Positional script path or bare flag.
            return false;
        }
        let lower = trimmed.to_ascii_lowercase();
        let allowed = matches!(
            lower.as_str(),
            "nologo" | "nol" | "login" | "l" | "interactive" | "i" | "noexit" | "noe"
        );
        if !allowed {
            return false;
        }
    }
    true
}

fn build_zsh_plan(config: &PtyConfig, staged: &StagedShellIntegration) -> ShellLaunchPlan {
    let mut env_set = Vec::new();
    let mut env_remove = Vec::new();

    if let Some(orig_zdotdir) = effective_env_value(config, "ZDOTDIR") {
        env_set.push((OsString::from("TERMOTH_ORIG_ZDOTDIR"), orig_zdotdir));
        env_set.push((
            OsString::from("TERMOTH_ORIG_ZDOTDIR_SET"),
            OsString::from("1"),
        ));
    } else {
        env_remove.push(OsString::from("TERMOTH_ORIG_ZDOTDIR"));
        env_remove.push(OsString::from("TERMOTH_ORIG_ZDOTDIR_SET"));
    }

    env_set.push((
        OsString::from("ZDOTDIR"),
        staged.zsh_dir.as_os_str().to_os_string(),
    ));

    ShellLaunchPlan {
        args: config.args.clone(),
        env_set,
        env_remove,
    }
}

fn build_bash_plan(config: &PtyConfig, staged: &StagedShellIntegration) -> ShellLaunchPlan {
    let mut is_login = false;
    let mut remaining_args = Vec::with_capacity(config.args.len());

    for arg in &config.args {
        if arg == "-l" || arg == "--login" {
            is_login = true;
            continue;
        }
        if let Some(short) = arg.strip_prefix('-')
            && !short.starts_with('-')
            && short.contains('l')
        {
            is_login = true;
            let without_l: String = short.chars().filter(|&ch| ch != 'l').collect();
            if !without_l.is_empty() {
                remaining_args.push(format!("-{without_l}"));
            }
            continue;
        }
        remaining_args.push(arg.clone());
    }

    let mut args = Vec::with_capacity(remaining_args.len() + 2);
    args.push("--init-file".to_owned());
    args.push(staged.bash_init.to_string_lossy().into_owned());
    args.extend(remaining_args);

    let mut env_set = Vec::new();
    let mut env_remove = Vec::new();
    if is_login {
        env_set.push((OsString::from("TERMOTH_BASH_LOGIN"), OsString::from("1")));
    } else {
        env_remove.push(OsString::from("TERMOTH_BASH_LOGIN"));
    }

    ShellLaunchPlan {
        args,
        env_set,
        env_remove,
    }
}

fn build_fish_plan(config: &PtyConfig, staged: &StagedShellIntegration) -> ShellLaunchPlan {
    let mut env_set = Vec::new();
    let mut env_remove = Vec::new();

    let existing = effective_env_value(config, "XDG_DATA_DIRS").filter(|v| !v.is_empty());
    let mut merged = OsString::from(staged.fish_data_dir.as_os_str());
    merged.push(OsStr::new(":"));

    if let Some(orig) = existing {
        merged.push(&orig);
        env_set.push((OsString::from("TERMOTH_ORIG_XDG_DATA_DIRS"), orig));
        env_remove.push(OsString::from("TERMOTH_XDG_DATA_DIRS_UNSET"));
    } else {
        merged.push(OsStr::new("/usr/local/share:/usr/share"));
        env_set.push((
            OsString::from("TERMOTH_XDG_DATA_DIRS_UNSET"),
            OsString::from("1"),
        ));
        env_remove.push(OsString::from("TERMOTH_ORIG_XDG_DATA_DIRS"));
    }

    env_set.push((OsString::from("XDG_DATA_DIRS"), merged));

    ShellLaunchPlan {
        args: config.args.clone(),
        env_set,
        env_remove,
    }
}

fn build_pwsh_plan(config: &PtyConfig, staged: &StagedShellIntegration) -> ShellLaunchPlan {
    let mut args = Vec::with_capacity(config.args.len() + 3);
    let mut has_no_exit = false;
    for arg in &config.args {
        let lower = arg.to_ascii_lowercase();
        if matches!(lower.as_str(), "-noexit" | "/noexit" | "-noe" | "/noe") {
            has_no_exit = true;
        }
        args.push(arg.clone());
    }
    if !has_no_exit {
        args.push("-NoExit".to_owned());
    }
    args.push("-Command".to_owned());
    args.push(
        "if ($env:TERMOTH_PWSH_INTEGRATION) { Invoke-Expression ([System.IO.File]::ReadAllText($env:TERMOTH_PWSH_INTEGRATION)) }"
            .to_owned(),
    );

    let env_set = vec![(
        OsString::from("TERMOTH_PWSH_INTEGRATION"),
        staged.pwsh_script.as_os_str().to_os_string(),
    )];

    ShellLaunchPlan {
        args,
        env_set,
        env_remove: Vec::new(),
    }
}

fn stage_default_shell_integration() -> io::Result<StagedShellIntegration> {
    #[cfg(unix)]
    {
        let uid = current_uid()?;

        // Prefer `$XDG_RUNTIME_DIR/termoth/shell-integration` when available and owned by us.
        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            let xdg_path = PathBuf::from(xdg);
            if xdg_path.is_absolute()
                && fs::symlink_metadata(&xdg_path).is_ok_and(|meta| {
                    use std::os::unix::fs::MetadataExt;
                    !meta.file_type().is_symlink() && meta.is_dir() && meta.uid() == uid
                })
            {
                let parent = xdg_path.join("termoth");
                if ensure_owner_only_dir(&parent, uid).is_ok() {
                    let root = parent.join("shell-integration");
                    if let Ok(staged) = stage_shell_integration_in(&root) {
                        return Ok(staged);
                    }
                }
            }
        }

        // Fallback: `$TMPDIR/termoth-<uid>/shell-integration` (owner-only `0700` container dir).
        let parent = std::env::temp_dir().join(format!("termoth-{uid}"));
        ensure_owner_only_dir(&parent, uid)?;
        stage_shell_integration_in(&parent.join("shell-integration"))
    }

    #[cfg(not(unix))]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let parent = base.join("termoth");
        ensure_non_symlink_dir(&parent)?;
        stage_shell_integration_in(&parent.join("shell-integration"))
    }
}

#[cfg(unix)]
fn current_uid() -> io::Result<u32> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::sync::OnceLock;

    static CACHED_UID: OnceLock<u32> = OnceLock::new();
    if let Some(&uid) = CACHED_UID.get() {
        return Ok(uid);
    }

    #[cfg(target_os = "linux")]
    if let Ok(meta) = fs::metadata("/proc/self") {
        let uid = meta.uid();
        let _ = CACHED_UID.set(uid);
        return Ok(uid);
    }

    let mut probe_dirs = Vec::with_capacity(2);
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(xdg);
        if p.is_absolute() && p.is_dir() {
            probe_dirs.push(p);
        }
    }
    probe_dirs.push(std::env::temp_dir());

    let pid = std::process::id();
    let mut last_err: Option<io::Error> = None;

    for dir in probe_dirs {
        for attempt in 0u32..32 {
            let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
            let probe_path = dir.join(format!(".termoth-uid-probe-{pid}-{seq}-{attempt}"));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&probe_path)
            {
                Ok(file) => {
                    let uid_res = file.metadata().map(|m| m.uid());
                    drop(file);
                    let _ = fs::remove_file(&probe_path);
                    let uid = uid_res?;
                    let _ = CACHED_UID.set(uid);
                    return Ok(uid);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    last_err = Some(err);
                    break;
                }
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unable to determine current user UID for shell integration staging",
        )
    }))
}

#[cfg(unix)]
fn ensure_owner_only_dir(path: &Path, expected_uid: u32) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing symlinked shell integration directory",
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "shell integration directory path is not a directory",
                ));
            }
            if meta.uid() != expected_uid {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "shell integration directory is not owned by current user",
                ));
            }
            if (meta.permissions().mode() & 0o7777) != 0o700 {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(path) {
                Ok(()) => {}
                Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(create_err) => return Err(create_err),
            }
            let meta = fs::symlink_metadata(path)?;
            if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != expected_uid {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "shell integration directory failed ownership or symlink verification",
                ));
            }
            if (meta.permissions().mode() & 0o7777) != 0o700 {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
        }
        Err(err) => return Err(err),
    }

    let final_meta = fs::symlink_metadata(path)?;
    if final_meta.file_type().is_symlink()
        || !final_meta.is_dir()
        || final_meta.uid() != expected_uid
        || (final_meta.permissions().mode() & 0o7777) != 0o700
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "shell integration directory failed final 0700 verification",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn write_owner_only_file(
    dir: &Path,
    file_name: &str,
    content: &[u8],
    expected_uid: u32,
) -> io::Result<PathBuf> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let target = dir.join(file_name);

    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing symlinked shell integration file",
                ));
            }
            if !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "shell integration file path is not a regular file",
                ));
            }
            if meta.uid() != expected_uid {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "shell integration file is not owned by current user",
                ));
            }
            if let Ok(mut existing) = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&target)
                && let Ok(fd_meta) = existing.metadata()
                && fd_meta.is_file()
                && fd_meta.uid() == expected_uid
                && fd_meta.len() == content.len() as u64
            {
                let mut current = Vec::with_capacity(content.len());
                if existing.read_to_end(&mut current).is_ok() && current == content {
                    if (fd_meta.permissions().mode() & 0o7777) != 0o600 {
                        existing.set_permissions(fs::Permissions::from_mode(0o600))?;
                    }
                    return Ok(target);
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let pid = std::process::id();
    let mut created: Option<(PathBuf, fs::File)> = None;
    for attempt in 0u32..32 {
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!(".tmp-{file_name}-{pid}-{seq}-{attempt}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp_path)
        {
            Ok(file) => {
                created = Some((tmp_path, file));
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }

    let (tmp_path, mut file) = created.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "unable to allocate unique temporary shell integration file",
        )
    })?;

    let write_res = (|| -> io::Result<()> {
        file.write_all(content)?;
        file.flush()?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    // Refuse symlink swap right before atomic rename.
    if let Ok(meta) = fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing symlinked shell integration file",
        ));
    }

    if let Err(err) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let final_meta = fs::symlink_metadata(&target)?;
    if final_meta.file_type().is_symlink()
        || !final_meta.is_file()
        || final_meta.uid() != expected_uid
        || (final_meta.permissions().mode() & 0o7777) != 0o600
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "shell integration file failed final 0600 verification",
        ));
    }

    Ok(target)
}

#[cfg(not(unix))]
fn ensure_non_symlink_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing symlinked shell integration directory",
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "shell integration directory path is not a directory",
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(create_err) => return Err(create_err),
            }
            let meta = fs::symlink_metadata(path)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "shell integration directory failed symlink verification",
                ));
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

#[cfg(not(unix))]
fn write_non_symlink_file(dir: &Path, file_name: &str, content: &[u8]) -> io::Result<PathBuf> {
    let target = dir.join(file_name);

    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing symlinked shell integration file",
                ));
            }
            if !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "shell integration file path is not a regular file",
                ));
            }
            if meta.len() == content.len() as u64
                && let Ok(mut existing) = fs::File::open(&target)
            {
                let mut current = Vec::with_capacity(content.len());
                if existing.read_to_end(&mut current).is_ok() && current == content {
                    return Ok(target);
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let pid = std::process::id();
    let mut created: Option<(PathBuf, fs::File)> = None;
    for attempt in 0u32..32 {
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!(".tmp-{file_name}-{pid}-{seq}-{attempt}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => {
                created = Some((tmp_path, file));
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }

    let (tmp_path, mut file) = created.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "unable to allocate unique temporary shell integration file",
        )
    })?;

    let write_res = (|| -> io::Result<()> {
        file.write_all(content)?;
        file.flush()?;
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Ok(meta) = fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing symlinked shell integration file",
        ));
    }

    if let Err(err) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        // On Windows, a concurrent shell reading the already-updated target may reject rename;
        // accept if the target is a non-symlink file already holding exact bytes.
        if let Ok(meta) = fs::symlink_metadata(&target)
            && !meta.file_type().is_symlink()
            && meta.is_file()
            && let Ok(existing) = fs::read(&target)
            && existing == content
        {
            return Ok(target);
        }
        return Err(err);
    }

    Ok(target)
}

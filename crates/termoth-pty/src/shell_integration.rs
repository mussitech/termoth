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

use crate::queue::lock_unpoisoned;
use crate::types::PtyConfig;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Environment variable that disables automatic shell integration when set to `0`, `off`,
/// `false`, or `disabled` (ASCII case-insensitive).
pub const SHELL_INTEGRATION_ENV_KEY: &str = "TERMOTH_SHELL_INTEGRATION";

const FISH_VENDOR_SCRIPT_NAME: &str = "termoth-integration.fish";
const STRAY_ZSH_HISTORY_FILES: &[&str] = &[".zsh_history", ".zsh_history.LOCK", ".zsh_history.new"];

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);
static STAGE_LOCK: Mutex<()> = Mutex::new(());

const ZSH_ZSHENV: &str = r#"# Termoth clean-room shell integration (Apache-2.0) — Zsh .zshenv
if [[ -n "${ZDOTDIR:-}" ]]; then
  _termoth_zsh_stage_dir="${ZDOTDIR%/}"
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
  if (( ${+HISTFILE} )) && [[ "${HISTFILE:-}" != "${_termoth_zsh_stage_dir}/"* ]]; then
    _termoth_orig_histfile="$HISTFILE"
    _termoth_orig_histfile_set=1
  else
    builtin unset _termoth_orig_histfile
    _termoth_orig_histfile_set=0
  fi
  export ZDOTDIR="$_termoth_zsh_stage_dir"
fi
builtin unset _termoth_user_zdotdir _termoth_zsh_stage_dir
"#;

const ZSH_ZPROFILE: &str = r#"# Termoth clean-room shell integration (Apache-2.0) — Zsh .zprofile
if [[ -n "${ZDOTDIR:-}" ]]; then
  _termoth_zsh_stage_dir="${ZDOTDIR%/}"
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
  if (( ${+HISTFILE} )); then
    if [[ "${HISTFILE:-}" != "${_termoth_zsh_stage_dir}/"* ]]; then
      _termoth_orig_histfile="$HISTFILE"
      _termoth_orig_histfile_set=1
    fi
  else
    builtin unset _termoth_orig_histfile
    _termoth_orig_histfile_set=0
  fi
  export ZDOTDIR="$_termoth_zsh_stage_dir"
fi
builtin unset _termoth_user_zdotdir _termoth_zsh_stage_dir
"#;

const ZSH_ZSHRC: &str = r#"# Termoth clean-room shell integration (Apache-2.0) — Zsh .zshrc
if [[ -n "${ZDOTDIR:-}" ]]; then
  _termoth_zsh_stage_dir="${ZDOTDIR%/}"
else
  _termoth_zsh_stage_dir=""
fi
if [[ -n "${TERMOTH_ORIG_ZDOTDIR_SET:-}" ]]; then
  export ZDOTDIR="${TERMOTH_ORIG_ZDOTDIR:-}"
else
  builtin unset ZDOTDIR
fi
builtin unset TERMOTH_ORIG_ZDOTDIR TERMOTH_ORIG_ZDOTDIR_SET
if [[ -n "$_termoth_zsh_stage_dir" && "${HISTFILE:-}" == "${_termoth_zsh_stage_dir}/"* ]]; then
  if [[ "${_termoth_orig_histfile_set:-0}" == "1" && "${_termoth_orig_histfile:-}" != "${_termoth_zsh_stage_dir}/"* ]]; then
    HISTFILE="${_termoth_orig_histfile:-}"
  elif [[ -n "${ZDOTDIR:-${HOME:-}}" ]]; then
    HISTFILE="${ZDOTDIR:-${HOME:-}}/.zsh_history"
  else
    builtin unset HISTFILE
  fi
fi
builtin unset _termoth_zsh_stage_dir _termoth_orig_histfile _termoth_orig_histfile_set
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
  builtin typeset -gi _termoth_ps1_pct_pad=0
  builtin typeset -gi _termoth_ps2_pct_pad=0

  builtin typeset -g _termoth_ps1_open=$'%{\e]133;A;redraw=1;cl=line\a%}'
  builtin typeset -g _termoth_ps1_close=$'%{\e]133;B\a%}'
  builtin typeset -g _termoth_ps2_open=$'%{\e]133;P;k=s\a%}'
  builtin typeset -g _termoth_ps2_close=$'%{\e]133;B\a%}'

  _termoth_emit_osc7() {
    builtin emulate -L zsh
    builtin setopt NO_MULTIBYTE EXTENDED_GLOB
    local LC_ALL=C
    local pwd_str="$PWD"
    local encoded=""
    if [[ "$pwd_str" == [A-Za-z0-9._~/-]# ]]; then
      encoded="$pwd_str"
    else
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

  _termoth_has_odd_trailing_pct() {
    builtin emulate -L zsh
    builtin setopt EXTENDED_GLOB
    local _s="$1"
    local _trimmed="${_s%%(%#)}"
    (( (${#_s} - ${#_trimmed}) % 2 == 1 ))
  }

  _termoth_unwrap_prompts() {
    builtin emulate -L zsh
    local _termoth_s1="%${_termoth_ps1_close}"
    local _termoth_s2="%${_termoth_ps2_close}"
    if (( _termoth_ps1_pct_pad )) && [[ "$PS1" == *"$_termoth_s1" ]]; then
      PS1="${PS1%$_termoth_s1}"
    fi
    _termoth_ps1_pct_pad=0
    if (( _termoth_ps2_pct_pad )) && [[ "$PS2" == *"$_termoth_s2" ]]; then
      PS2="${PS2%$_termoth_s2}"
    fi
    _termoth_ps2_pct_pad=0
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
      local _termoth_p1_pad=""
      local _termoth_p2_pad=""
      if _termoth_has_odd_trailing_pct "$PS1"; then
        _termoth_p1_pad="%"
        _termoth_ps1_pct_pad=1
      fi
      if _termoth_has_odd_trailing_pct "$PS2"; then
        _termoth_p2_pad="%"
        _termoth_ps2_pct_pad=1
      fi
      PS1="${_termoth_ps1_open}${PS1}${_termoth_p1_pad}${_termoth_ps1_close}"
      PS2="${_termoth_ps2_open}${PS2}${_termoth_p2_pad}${_termoth_ps2_close}"
    else
      builtin printf '\e]133;A;redraw=1;cl=line\a'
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
  elif [[ -r /etc/bashrc ]]; then
    builtin source /etc/bashrc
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
_termoth_empty=("")
_termoth_ps0_pv='${_termoth_empty[$((_termoth_in_cmd=1, 0))]}'$'\033]133;C\007'
_termoth_ps0_plain=$'\033]133;C\007'
_termoth_ps1_open=$'\[\033]133;A;redraw=last;cl=line;aid='"${BASHPID}"$'\007\]'
_termoth_ps1_close=$'\[\033]133;B\007\]'
_termoth_ps2_open=$'\[\033]133;P;k=s\007\]'
_termoth_ps2_close=$'\[\033]133;B\007\]'

_termoth_emit_osc7() {
  local LC_ALL=C
  local pwd_str="$PWD"
  local encoded=""
  if [[ "$pwd_str" =~ ^[A-Za-z0-9._~/-]+$ ]]; then
    encoded="$pwd_str"
  else
    local i ch hex
    local len=${#pwd_str}
    for (( i = 0; i < len; i++ )); do
      ch="${pwd_str:i:1}"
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
  builtin printf '\033]7;file://localhost%s\007' "$encoded"
}

_termoth_unwrap_prompts() {
  PS0="${PS0:-}"
  PS1="${PS1:-}"
  PS2="${PS2:-}"
  PS0="${PS0//"$_termoth_ps0_pv"/}"
  PS0="${PS0//"$_termoth_ps0_plain"/}"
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
    builtin printf '\033]133;D;%d\007' "$_termoth_last_exit"
    _termoth_in_cmd=0
  fi
  _termoth_emit_osc7
  _termoth_unwrap_prompts
  PS1="${_termoth_ps1_open}${PS1}${_termoth_ps1_close}"
  PS2="${_termoth_ps2_open}${PS2}${_termoth_ps2_close}"
  if builtin shopt -q promptvars; then
    PS0="${_termoth_ps0_pv}${PS0}"
  else
    PS0="${_termoth_ps0_plain}${PS0}"
  fi
  _termoth_at_prompt=1
}

_termoth_set_rc() {
  return "$1"
}

_termoth_orig_debug_trap=""
_termoth_prev_debug="$(trap -p DEBUG 2>/dev/null || true)"
_termoth_trap_prefix="trap -- '"
_termoth_trap_suffix="' DEBUG"
if [[ "$_termoth_prev_debug" == "${_termoth_trap_prefix}"*"${_termoth_trap_suffix}" ]]; then
  _termoth_prev_debug="${_termoth_prev_debug#"$_termoth_trap_prefix"}"
  _termoth_prev_debug="${_termoth_prev_debug%"$_termoth_trap_suffix"}"
  _termoth_sq_esc="'\\''"
  _termoth_sq="'"
  _termoth_orig_debug_trap="${_termoth_prev_debug//"$_termoth_sq_esc"/$_termoth_sq}"
  unset _termoth_sq_esc _termoth_sq
  if [[ "$_termoth_orig_debug_trap" == "_termoth_debug_trap" ]]; then
    _termoth_orig_debug_trap=""
  fi
fi
unset _termoth_prev_debug _termoth_trap_prefix _termoth_trap_suffix

_termoth_debug_trap() {
  local _termoth_rc=$?
  if [[ -z "${COMP_LINE:-}" && "${_termoth_at_prompt:-0}" == "1" ]]; then
    case "${BASH_COMMAND:-}" in
      _termoth_pre_prompt*|_termoth_post_prompt*)
        _termoth_at_prompt=0
        ;;
      *)
        _termoth_at_prompt=0
        if (( ! _termoth_in_cmd )); then
          _termoth_in_cmd=1
        fi
        _termoth_unwrap_prompts
        ;;
    esac
  fi
  if [[ -n "${_termoth_orig_debug_trap:-}" ]]; then
    _termoth_set_rc "$_termoth_rc"
    eval "$_termoth_orig_debug_trap"
    return $?
  fi
  return 0
}

if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null || true)" == "declare -a "* ]]; then
  if (( ${#PROMPT_COMMAND[@]} > 0 )); then
    PROMPT_COMMAND=("_termoth_pre_prompt" "${PROMPT_COMMAND[@]}" "_termoth_post_prompt")
  else
    PROMPT_COMMAND=("_termoth_pre_prompt" "_termoth_post_prompt")
  fi
elif [[ -n "${PROMPT_COMMAND:-}" ]]; then
  _termoth_pc="${PROMPT_COMMAND#"${PROMPT_COMMAND%%[![:space:]]*}"}"
  _termoth_pc="${_termoth_pc%"${_termoth_pc##*[![:space:]]}"}"
  if [[ -z "${_termoth_pc//[[:space:];]/}" ]]; then
    PROMPT_COMMAND=$'_termoth_pre_prompt\n_termoth_post_prompt'
  else
    PROMPT_COMMAND=$'_termoth_pre_prompt\n'"${_termoth_pc}"$'\n_termoth_post_prompt'
  fi
  unset _termoth_pc
else
  PROMPT_COMMAND=$'_termoth_pre_prompt\n_termoth_post_prompt'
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
set -g _termoth_collect_flags
if printf x | string collect -N >/dev/null 2>&1
    set -g _termoth_collect_flags -N
end

function _termoth_emit_osc7
    set -l encoded (string escape --style=url -- "$PWD" 2>/dev/null)
    or return
    if test -z "$encoded"
        return
    end
    set encoded (string replace -a '%2F' '/' -- "$encoded")
    printf '\e]7;file://localhost%s\a' "$encoded"
end

function _termoth_ensure_prompt_wrapped
    if functions -q fish_prompt
        set -l body (functions fish_prompt | string collect)
        if not string match -q '*_termoth_orig_fish_prompt*' -- "$body"
            functions --erase _termoth_orig_fish_prompt 2>/dev/null
            functions --copy fish_prompt _termoth_orig_fish_prompt
            function fish_prompt
                set -l _termoth_out (_termoth_orig_fish_prompt | string collect $_termoth_collect_flags)
                printf '\e]133;A;redraw=1;cl=line\a%s\e]133;B\a' "$_termoth_out"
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
if ((Test-Path Variable:global:__TermothPwshLoaded) -and $global:__TermothPwshLoaded) { return }
$global:__TermothPwshLoaded = $true
$global:__TermothInCmd = $false
$global:__TermothPrevError = $null

$global:__TermothEsc = [string][char]0x1b
$global:__TermothBel = [string][char]0x07

if (Test-Path Function:\PSConsoleHostReadLine) {
    $global:__TermothOrigReadLine = $function:PSConsoleHostReadLine
    function global:PSConsoleHostReadLine {
        $line = & $global:__TermothOrigReadLine
        if (-not [string]::IsNullOrWhiteSpace($line)) {
            $global:__TermothInCmd = $true
            $global:__TermothPrevError = if ((Test-Path Variable:global:Error) -and $global:Error.Count -gt 0) { $global:Error[0] } else { $null }
            [Console]::Write("$($global:__TermothEsc)]133;C$($global:__TermothBel)")
        }
        return $line
    }
}

$global:__TermothOrigPrompt = if (Test-Path Function:\prompt) { $function:prompt } else { $null }
function global:prompt {
    $ok = $?
    $hasLastExit = Test-Path Variable:global:LASTEXITCODE
    $lastExit = if ($hasLastExit) { $global:LASTEXITCODE } else { $null }
    if ($global:__TermothInCmd) {
        $global:__TermothInCmd = $false
        $curError = if ((Test-Path Variable:global:Error) -and $global:Error.Count -gt 0) { $global:Error[0] } else { $null }
        $isNativeErr = ($curError -is [System.Management.Automation.ErrorRecord]) -and ($curError.FullyQualifiedErrorId -eq 'NativeCommandExitError')
        $hadNewCmdletError = ($null -ne $curError) -and (-not [object]::ReferenceEquals($curError, $global:__TermothPrevError)) -and (-not $isNativeErr)
        $code = if ($ok) {
            0
        } elseif ((-not $hadNewCmdletError) -and $hasLastExit -and ($null -ne $lastExit) -and ($lastExit -ne 0)) {
            [int]$lastExit
        } else {
            1
        }
        [Console]::Write("$($global:__TermothEsc)]133;D;$code$($global:__TermothBel)")
    }

    $loc = $executionContext.SessionState.Path.CurrentLocation
    if ($loc.Provider.Name -eq 'FileSystem') {
        $rawPath = $loc.ProviderPath -replace '\\', '/'
        $segments = @($rawPath -split '/')
        $encodedParts = for ($i = 0; $i -lt $segments.Length; $i++) {
            $seg = $segments[$i]
            if ($i -eq 0 -and $seg -match '\A[A-Za-z]:\z') {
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

    if ($hasLastExit) {
        $global:LASTEXITCODE = $lastExit
    }
    $body = if ($null -ne $global:__TermothOrigPrompt) {
        & $global:__TermothOrigPrompt
    } else {
        "PS $($executionContext.SessionState.Path.CurrentLocation)> "
    }
    return "$($global:__TermothEsc)]133;A;redraw=1;cl=line$($global:__TermothBel)$body$($global:__TermothEsc)]133;B$($global:__TermothBel)"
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
    let _stage_guard = lock_unpoisoned(&STAGE_LOCK);

    #[cfg(unix)]
    let uid = crate::sys::effective_uid();

    #[cfg(unix)]
    ensure_owner_only_dir(root, uid)?;
    #[cfg(not(unix))]
    ensure_non_symlink_dir(root)?;

    let zsh_dir = root.join("zsh");
    let bash_dir = root.join("bash");
    let fish_data_dir = root.join("fish-xdg");
    let fish_dir = fish_data_dir.join("fish");
    let fish_vendor_dir = fish_dir.join("vendor_conf.d");
    let pwsh_dir = root.join("pwsh");

    for dir in [
        &zsh_dir,
        &bash_dir,
        &fish_data_dir,
        &fish_dir,
        &fish_vendor_dir,
        &pwsh_dir,
    ] {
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
        FISH_VENDOR_SCRIPT_NAME,
        FISH_INTEGRATION_SCRIPT.as_bytes(),
    )?;
    let pwsh_script = write_file(
        &pwsh_dir,
        "termoth-integration.ps1",
        PWSH_INTEGRATION_SCRIPT.as_bytes(),
    )?;

    // Self-heal benign stray Zsh history files (e.g. from macOS `/etc/zshrc` runs prior to
    // HISTFILE restoration) before enforcing strict exact-entries validation.
    cleanup_stray_zsh_history_files(
        &zsh_dir,
        #[cfg(unix)]
        uid,
    )?;

    // Defense-in-depth: ensure no unexpected startup files exist in auto-loaded shell directories.
    verify_exact_dir_entries(&zsh_dir, &[".zshenv", ".zprofile", ".zshrc"])?;
    verify_exact_dir_entries(&fish_data_dir, &["fish"])?;
    verify_exact_dir_entries(&fish_dir, &["vendor_conf.d"])?;
    verify_exact_dir_entries(&fish_vendor_dir, &[FISH_VENDOR_SCRIPT_NAME])?;

    Ok(StagedShellIntegration {
        root: root.to_path_buf(),
        zsh_dir,
        bash_init,
        fish_data_dir,
        pwsh_script,
    })
}

fn cleanup_stray_zsh_history_files(
    zsh_dir: &Path,
    #[cfg(unix)] expected_uid: u32,
) -> io::Result<()> {
    for name in STRAY_ZSH_HISTORY_FILES {
        let candidate = zsh_dir.join(name);
        let meta = match fs::symlink_metadata(&candidate) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        let is_benign = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                !meta.file_type().is_symlink() && meta.is_file() && meta.uid() == expected_uid
            }
            #[cfg(not(unix))]
            {
                !meta.file_type().is_symlink() && !is_reparse_point(&meta) && meta.is_file()
            }
        };
        if is_benign {
            match fs::remove_file(&candidate) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
    }
    Ok(())
}

fn verify_exact_dir_entries(dir: &Path, expected: &[&str]) -> io::Result<()> {
    let mut matched = 0usize;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unexpected non-UTF-8 entry in shell integration directory",
            ));
        };
        if !expected.contains(&name_str) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unexpected entry in shell integration directory",
            ));
        }
        matched += 1;
    }
    if matched != expected.len() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "missing expected file in shell integration directory",
        ));
    }
    Ok(())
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

    let staged = match stage_default_shell_integration() {
        Ok(staged) => staged,
        Err(err) => {
            tracing::warn!(
                error_kind = ?err.kind(),
                error = %err,
                "shell integration staging failed; spawning shell without OSC 133/7"
            );
            return None;
        }
    };
    match shell {
        IntegrationShell::Zsh => Some(build_zsh_plan(config, &staged)),
        IntegrationShell::Bash => Some(build_bash_plan(config, &staged)),
        IntegrationShell::Fish => build_fish_plan(config, &staged),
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
            ) || lower.starts_with("rcfile=")
                || lower.starts_with("init-file=")
            {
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

fn build_fish_plan(config: &PtyConfig, staged: &StagedShellIntegration) -> Option<ShellLaunchPlan> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if staged.fish_data_dir.as_os_str().as_bytes().contains(&b':') {
            return None;
        }
    }
    #[cfg(not(unix))]
    {
        if staged.fish_data_dir.to_string_lossy().contains(':') {
            return None;
        }
    }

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

    Some(ShellLaunchPlan {
        args: config.args.clone(),
        env_set,
        env_remove,
    })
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
        "if ((Test-Path Env:TERMOTH_PWSH_INTEGRATION) -and $env:TERMOTH_PWSH_INTEGRATION) { Invoke-Expression ([System.IO.File]::ReadAllText($env:TERMOTH_PWSH_INTEGRATION)) }"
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
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let uid = crate::sys::effective_uid();

        // Prefer `$XDG_RUNTIME_DIR/termoth/shell-integration` when owner-only (`0700`) and owned by us.
        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            let xdg_path = PathBuf::from(xdg);
            if xdg_path.is_absolute()
                && fs::symlink_metadata(&xdg_path).is_ok_and(|meta| {
                    !meta.file_type().is_symlink()
                        && meta.is_dir()
                        && meta.uid() == uid
                        && (meta.permissions().mode() & 0o077) == 0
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

        // Fallback: `$TMPDIR/termoth-<uid>/shell-integration` after validating the parent temp dir.
        let tmp_base = std::env::temp_dir();
        if !tmp_base.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "temporary directory path is not absolute",
            ));
        }
        let tmp_meta = fs::metadata(&tmp_base)?;
        let tmp_mode = tmp_meta.permissions().mode();
        if !tmp_meta.is_dir()
            || (tmp_meta.uid() != 0 && tmp_meta.uid() != uid)
            || ((tmp_mode & 0o022) != 0 && (tmp_mode & 0o1000) == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "temporary directory failed ownership or sticky-bit validation",
            ));
        }

        let parent = tmp_base.join(format!("termoth-{uid}"));
        ensure_owner_only_dir(&parent, uid)?;
        stage_shell_integration_in(&parent.join("shell-integration"))
    }

    #[cfg(not(unix))]
    {
        let Some(base) = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "LOCALAPPDATA is unset or relative; skipping shell integration staging",
            ));
        };
        let base_meta = fs::metadata(&base)?;
        if !base_meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "LOCALAPPDATA path is not an existing directory",
            ));
        }
        let parent = base.join("termoth");
        ensure_non_symlink_dir(&parent)?;
        stage_shell_integration_in(&parent.join("shell-integration"))
    }
}

#[cfg(unix)]
fn ensure_owner_only_dir(path: &Path, expected_uid: u32) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    match crate::sys::verify_owner_only_dir(path, expected_uid) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(path) {
                Ok(()) => {}
                Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(create_err) => return Err(create_err),
            }
            crate::sys::verify_owner_only_dir(path, expected_uid)
        }
        Err(err) => Err(err),
    }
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
    let max_read = (content.len() as u64).saturating_add(1);

    match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&target)
    {
        Ok(existing) => {
            let fd_meta = existing.metadata()?;
            if !fd_meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "shell integration file path is not a regular file",
                ));
            }
            if fd_meta.uid() != expected_uid {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "shell integration file is not owned by current user",
                ));
            }
            if fd_meta.nlink() != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing hardlinked shell integration file",
                ));
            }
            if (fd_meta.permissions().mode() & 0o7777) != 0o600 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing shell integration file with non-0600 permissions",
                ));
            }
            if fd_meta.len() == content.len() as u64 {
                let mut current = Vec::with_capacity(content.len());
                existing.take(max_read).read_to_end(&mut current)?;
                if current == content {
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
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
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

    // Refuse symlink, hardlink, ownership, or mode swap right before atomic rename.
    if let Ok(meta) = fs::symlink_metadata(&target)
        && (meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.uid() != expected_uid
            || meta.nlink() != 1
            || (meta.permissions().mode() & 0o7777) != 0o600)
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing unsafe shell integration target before atomic rename",
        ));
    }

    if let Err(err) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let final_file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&target)?;
    let final_meta = final_file.metadata()?;
    if !final_meta.is_file()
        || final_meta.uid() != expected_uid
        || final_meta.nlink() != 1
        || (final_meta.permissions().mode() & 0o7777) != 0o600
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "shell integration file failed final 0600/nlink verification",
        ));
    }

    Ok(target)
}

#[cfg(not(unix))]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

#[cfg(not(unix))]
fn ensure_non_symlink_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing symlinked or reparse-point shell integration directory",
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
            if meta.file_type().is_symlink() || is_reparse_point(&meta) || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "shell integration directory failed symlink/reparse verification",
                ));
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

#[cfg(not(unix))]
fn open_non_reparse_readonly(path: &Path) -> io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

#[cfg(not(unix))]
fn write_non_symlink_file(dir: &Path, file_name: &str, content: &[u8]) -> io::Result<PathBuf> {
    let target = dir.join(file_name);
    let max_read = (content.len() as u64).saturating_add(1);

    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing symlinked or reparse-point shell integration file",
                ));
            }
            if !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "shell integration file path is not a regular file",
                ));
            }
            let existing = open_non_reparse_readonly(&target)?;
            let fd_meta = existing.metadata()?;
            if !fd_meta.is_file() || is_reparse_point(&fd_meta) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing reparse-point or non-regular shell integration file",
                ));
            }
            if fd_meta.len() == content.len() as u64 {
                let mut current = Vec::with_capacity(content.len());
                existing.take(max_read).read_to_end(&mut current)?;
                if current == content {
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
        && (meta.file_type().is_symlink() || is_reparse_point(&meta) || !meta.is_file())
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing symlinked or reparse-point shell integration file",
        ));
    }

    if let Err(err) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        // On Windows, a concurrent shell reading the already-updated target may reject rename;
        // accept if the target handle is a non-reparse regular file already holding exact bytes.
        if let Ok(meta) = fs::symlink_metadata(&target)
            && !meta.file_type().is_symlink()
            && !is_reparse_point(&meta)
            && meta.is_file()
            && let Ok(existing) = open_non_reparse_readonly(&target)
            && let Ok(fd_meta) = existing.metadata()
            && fd_meta.is_file()
            && !is_reparse_point(&fd_meta)
            && fd_meta.len() == content.len() as u64
        {
            let mut current = Vec::with_capacity(content.len());
            if existing.take(max_read).read_to_end(&mut current).is_ok() && current == content {
                return Ok(target);
            }
        }
        return Err(err);
    }

    let final_file = open_non_reparse_readonly(&target)?;
    let final_meta = final_file.metadata()?;
    if !final_meta.is_file() || is_reparse_point(&final_meta) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "shell integration file failed final handle verification",
        ));
    }

    Ok(target)
}

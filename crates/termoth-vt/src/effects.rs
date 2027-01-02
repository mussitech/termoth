use crate::error::{VtError, check_result};
use crate::prompt_marks::PromptMarks;
use crate::types::{
    ClipboardEntry, ClipboardLocation, GridSizePx, ProgramStatusKind, ProgramStatusState,
    ProgressState, SemanticEventKind, SemanticKind, SemanticPromptKind, SemanticZone, VtEffect,
};
use core::ffi::c_void;
use core::fmt;
use core::mem::size_of;
use core::slice;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use termoth_vt_sys::{
    GHOSTTY_CLIPBOARD_LOCATION_PRIMARY, GHOSTTY_CLIPBOARD_LOCATION_SELECTION,
    GHOSTTY_CLIPBOARD_LOCATION_STANDARD, GHOSTTY_CLIPBOARD_WRITE_RESULT_DENIED,
    GHOSTTY_PROGRAM_STATUS_KIND_AUTH, GHOSTTY_PROGRAM_STATUS_KIND_NONE,
    GHOSTTY_PROGRAM_STATUS_KIND_PERMISSION, GHOSTTY_PROGRAM_STATUS_KIND_QUESTION,
    GHOSTTY_PROGRAM_STATUS_STATE_BLOCKED, GHOSTTY_PROGRAM_STATUS_STATE_CLEAR,
    GHOSTTY_PROGRAM_STATUS_STATE_DONE, GHOSTTY_PROGRAM_STATUS_STATE_ERROR,
    GHOSTTY_PROGRAM_STATUS_STATE_IDLE, GHOSTTY_PROGRAM_STATUS_STATE_WORKING,
    GHOSTTY_SEMANTIC_PROMPT_COMMAND_END, GHOSTTY_SEMANTIC_PROMPT_INPUT_START,
    GHOSTTY_SEMANTIC_PROMPT_OUTPUT_START, GHOSTTY_SEMANTIC_PROMPT_PROMPT_CONTINUATION,
    GHOSTTY_SEMANTIC_PROMPT_PROMPT_PRIMARY, GHOSTTY_SEMANTIC_PROMPT_PROMPT_RIGHT,
    GHOSTTY_SEMANTIC_PROMPT_PROMPT_SECONDARY, GHOSTTY_SEMANTIC_PROMPT_PROMPT_START,
    GHOSTTY_SUCCESS, GHOSTTY_TERMINAL_DATA_CURSOR_Y, GHOSTTY_TERMINAL_DATA_PWD,
    GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS, GHOSTTY_TERMINAL_DATA_TITLE, GHOSTTY_TERMINAL_OPT_BELL,
    GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE, GHOSTTY_TERMINAL_OPT_DESKTOP_NOTIFICATION,
    GHOSTTY_TERMINAL_OPT_PROGRAM_STATUS, GHOSTTY_TERMINAL_OPT_PROGRESS_REPORT,
    GHOSTTY_TERMINAL_OPT_PWD_CHANGED, GHOSTTY_TERMINAL_OPT_RENDER_HOLD, GHOSTTY_TERMINAL_OPT_RESET,
    GHOSTTY_TERMINAL_OPT_RESIZE_WINDOW, GHOSTTY_TERMINAL_OPT_SEMANTIC_PROMPT,
    GHOSTTY_TERMINAL_OPT_SIZE, GHOSTTY_TERMINAL_OPT_TITLE_CHANGED, GHOSTTY_TERMINAL_OPT_USERDATA,
    GHOSTTY_TERMINAL_OPT_WRITE_PTY, GHOSTTY_TERMINAL_PROGRESS_STATE_ERROR,
    GHOSTTY_TERMINAL_PROGRESS_STATE_INDETERMINATE, GHOSTTY_TERMINAL_PROGRESS_STATE_PAUSE,
    GHOSTTY_TERMINAL_PROGRESS_STATE_REMOVE, GHOSTTY_TERMINAL_PROGRESS_STATE_SET,
    GHOSTTY_TERMINAL_RESIZE_WINDOW_GRID, GhosttyClipboardWrite, GhosttyClipboardWriteReply,
    GhosttySizeReportSize, GhosttySizedStruct, GhosttyString, GhosttyTerminal,
    GhosttyTerminalBellFn, GhosttyTerminalClipboardWriteFn, GhosttyTerminalDesktopNotification,
    GhosttyTerminalDesktopNotificationFn, GhosttyTerminalProgramStatus,
    GhosttyTerminalProgramStatusFn, GhosttyTerminalProgressReport, GhosttyTerminalProgressReportFn,
    GhosttyTerminalPwdChangedFn, GhosttyTerminalRenderHoldFn, GhosttyTerminalResetFn,
    GhosttyTerminalResizeWindow, GhosttyTerminalResizeWindowFn, GhosttyTerminalSemanticPrompt,
    GhosttyTerminalSemanticPromptFn, GhosttyTerminalSizeFn, GhosttyTerminalTitleChangedFn,
    GhosttyTerminalWritePtyFn, ghostty_terminal_get, ghostty_terminal_set,
};

pub(crate) const MAX_QUEUED_EFFECTS: usize = 4096;
pub(crate) const MAX_QUEUE_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_SEMANTIC_ZONES: usize = 10_000;
pub(crate) const MAX_SEMANTIC_ZONES_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_EFFECT_STRING_BYTES: usize = 8 * 1024;
const MAX_WRITE_PTY_BYTES: usize = 64 * 1024;
const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;
const MAX_CLIPBOARD_ENTRIES: usize = 32;

static CALLBACK_PANIC_COUNT: AtomicU64 = AtomicU64::new(0);

/// Returns the cumulative count of panics caught across `libghostty-vt` FFI callbacks.
#[must_use]
pub fn callback_panic_count() -> u64 {
    CALLBACK_PANIC_COUNT.load(Ordering::Relaxed)
}

pub(crate) struct EffectSink {
    queue: VecDeque<VtEffect>,
    queue_bytes: usize,
    dropped_effects: u64,
    semantic_zones: Vec<SemanticZone>,
    semantic_zones_bytes: usize,
    prompt_marks: PromptMarks,
    /// The last mark is the end of a command.
    command_ended: bool,
    prompt_returned: bool,
    grid_size: GridSizePx,
    render_hold: bool,
    kitty_reset_pending: bool,
    allow_clipboard_write: bool,
    /// The clipboard write last queued may still be refused by the terminal's own answer.
    write_unanswered: bool,
}

/// How OSC 5522 starts telling a program that its write was refused. OSC 52 answers nothing.
const KITTY_WRITE_REFUSED: &[u8] = b"\x1b]5522;type=write:status=EPERM";

impl EffectSink {
    fn new(grid_size: GridSizePx) -> Self {
        Self {
            queue: VecDeque::with_capacity(16),
            queue_bytes: 0,
            dropped_effects: 0,
            semantic_zones: Vec::new(),
            semantic_zones_bytes: 0,
            prompt_marks: PromptMarks::default(),
            command_ended: false,
            prompt_returned: false,
            grid_size,
            render_hold: false,
            kitty_reset_pending: false,
            allow_clipboard_write: false,
            write_unanswered: false,
        }
    }

    /// Queues what the program asked to copy. OSC 5522 answers right after the write callback
    /// returns, before anything else is queued, and that answer takes the write back.
    fn push_clipboard_write(&mut self, effect: Option<VtEffect>) {
        self.write_unanswered = false;
        if let Some(effect) = effect
            && effect_approx_bytes(&effect) <= MAX_QUEUE_BYTES
        {
            self.push_effect(effect);
            self.write_unanswered = true;
        }
    }

    fn push_effect(&mut self, effect: VtEffect) {
        if core::mem::take(&mut self.write_unanswered)
            && matches!(&effect, VtEffect::WritePty(bytes) if bytes.starts_with(KITTY_WRITE_REFUSED))
            && let Some(refused) = self.queue.pop_back()
        {
            self.queue_bytes = self
                .queue_bytes
                .saturating_sub(effect_approx_bytes(&refused));
        }
        let item_bytes = effect_approx_bytes(&effect);
        if item_bytes > MAX_QUEUE_BYTES {
            self.dropped_effects = self.dropped_effects.saturating_add(1);
            return;
        }
        while self.queue.len() >= MAX_QUEUED_EFFECTS
            || self.queue_bytes.saturating_add(item_bytes) > MAX_QUEUE_BYTES
        {
            let Some(evicted) = self.queue.pop_front() else {
                break;
            };
            self.queue_bytes = self
                .queue_bytes
                .saturating_sub(effect_approx_bytes(&evicted));
            self.dropped_effects = self.dropped_effects.saturating_add(1);
        }
        self.queue_bytes = self.queue_bytes.saturating_add(item_bytes);
        self.queue.push_back(effect);
    }

    fn record_semantic_zone(
        &mut self,
        row: u32,
        kind: SemanticEventKind,
        prompt_kind: SemanticPromptKind,
        command: Option<String>,
        exit_code: Option<i32>,
        error: Option<String>,
    ) {
        match kind {
            SemanticEventKind::PromptStart => {
                if let Some(last) = self.semantic_zones.last_mut() {
                    last.end_row = last.end_row.max(row);
                }
                self.push_zone(SemanticZone {
                    kind: SemanticKind::Prompt,
                    start_row: row,
                    end_row: row,
                    prompt_kind: Some(prompt_kind),
                    command: None,
                    exit_code: None,
                    error: None,
                });
            }
            SemanticEventKind::InputStart => {
                if let Some(last) = self.semantic_zones.last_mut() {
                    last.end_row = last.end_row.max(row);
                }
                self.push_zone(SemanticZone {
                    kind: SemanticKind::Input,
                    start_row: row,
                    end_row: row,
                    prompt_kind: None,
                    command: None,
                    exit_code: None,
                    error: None,
                });
            }
            SemanticEventKind::OutputStart => {
                if let Some(last) = self.semantic_zones.last_mut() {
                    last.end_row = last.end_row.max(row);
                }
                self.push_zone(SemanticZone {
                    kind: SemanticKind::Output,
                    start_row: row,
                    end_row: row,
                    prompt_kind: None,
                    command,
                    exit_code: None,
                    error: None,
                });
            }
            SemanticEventKind::CommandEnd => {
                if let Some(last) = self
                    .semantic_zones
                    .iter_mut()
                    .rev()
                    .find(|z| z.kind == SemanticKind::Output)
                {
                    let old_err_len = last.error.as_ref().map_or(0, String::len);
                    let new_err_len = error.as_ref().map_or(0, String::len);
                    last.end_row = last.end_row.max(row);
                    last.exit_code = exit_code;
                    last.error = error;
                    self.semantic_zones_bytes = self
                        .semantic_zones_bytes
                        .saturating_sub(old_err_len)
                        .saturating_add(new_err_len);
                    self.enforce_semantic_zone_budget();
                } else {
                    self.push_zone(SemanticZone {
                        kind: SemanticKind::Output,
                        start_row: row,
                        end_row: row,
                        prompt_kind: None,
                        command: None,
                        exit_code,
                        error,
                    });
                }
            }
        }
    }

    fn push_zone(&mut self, zone: SemanticZone) {
        let zone_bytes = zone_approx_bytes(&zone);
        if zone_bytes > MAX_SEMANTIC_ZONES_BYTES {
            return;
        }
        self.semantic_zones.push(zone);
        self.semantic_zones_bytes = self.semantic_zones_bytes.saturating_add(zone_bytes);
        self.enforce_semantic_zone_budget();
    }

    fn enforce_semantic_zone_budget(&mut self) {
        if self.semantic_zones.len() <= MAX_SEMANTIC_ZONES
            && self.semantic_zones_bytes <= MAX_SEMANTIC_ZONES_BYTES
        {
            return;
        }
        let mut drain_count = if self.semantic_zones.len() > MAX_SEMANTIC_ZONES {
            (MAX_SEMANTIC_ZONES / 4).max(self.semantic_zones.len() - MAX_SEMANTIC_ZONES)
        } else {
            0
        };
        let mut reclaimed: usize = 0;
        for zone in self.semantic_zones.iter().take(drain_count) {
            reclaimed = reclaimed.saturating_add(zone_approx_bytes(zone));
        }
        while let Some(zone) = self.semantic_zones.get(drain_count) {
            if self.semantic_zones_bytes.saturating_sub(reclaimed) <= MAX_SEMANTIC_ZONES_BYTES {
                break;
            }
            reclaimed = reclaimed.saturating_add(zone_approx_bytes(zone));
            drain_count += 1;
        }
        if drain_count > 0 {
            self.semantic_zones.drain(0..drain_count);
            self.semantic_zones_bytes = self.semantic_zones_bytes.saturating_sub(reclaimed);
        }
    }
}

fn effect_approx_bytes(effect: &VtEffect) -> usize {
    let payload = match effect {
        VtEffect::WritePty(bytes) => bytes.len(),
        VtEffect::Bell | VtEffect::Reset => 0,
        VtEffect::TitleChanged(s) | VtEffect::PwdChanged(s) => s.len(),
        VtEffect::DesktopNotification { title, body } => title.len().saturating_add(body.len()),
        VtEffect::ProgressReport { .. }
        | VtEffect::RenderHold { .. }
        | VtEffect::ResizeWindowRequest { .. } => 0,
        VtEffect::SemanticPrompt { command, error, .. } => command
            .as_ref()
            .map_or(0, String::len)
            .saturating_add(error.as_ref().map_or(0, String::len)),
        VtEffect::ProgramStatus {
            id,
            app,
            title,
            message,
            ..
        } => id
            .len()
            .saturating_add(app.len())
            .saturating_add(title.len())
            .saturating_add(message.len()),
        VtEffect::ClipboardWrite { entries, name, .. } => {
            let entries_bytes: usize = entries.iter().fold(0usize, |acc, e| {
                acc.saturating_add(size_of::<ClipboardEntry>())
                    .saturating_add(e.mime.len())
                    .saturating_add(e.data.len())
            });
            name.len().saturating_add(entries_bytes)
        }
    };
    size_of::<VtEffect>().saturating_add(payload)
}

fn zone_approx_bytes(zone: &SemanticZone) -> usize {
    size_of::<SemanticZone>()
        .saturating_add(zone.command.as_ref().map_or(0, String::len))
        .saturating_add(zone.error.as_ref().map_or(0, String::len))
}

/// Heap-pinned `EffectSink` passed as `GHOSTTY_TERMINAL_OPT_USERDATA`.
///
/// Must be dropped strictly AFTER the `GhosttyTerminal` handle that references it.
pub(crate) struct OwnedEffectSink {
    raw: *mut EffectSink,
}

// SAFETY: `OwnedEffectSink` exclusively owns `EffectSink` and is only accessed
// via `&mut` on the single owning thread (either directly or synchronously inside
// `libghostty-vt` callbacks during `vt_write`).
unsafe impl Send for OwnedEffectSink {}

impl OwnedEffectSink {
    pub(crate) fn new(grid_size: GridSizePx) -> Self {
        let raw = Box::into_raw(Box::new(EffectSink::new(grid_size)));
        Self { raw }
    }

    #[inline]
    pub(crate) fn as_userdata(&self) -> *mut c_void {
        self.raw.cast::<c_void>()
    }

    pub(crate) fn allow_clipboard_write(&mut self) {
        // SAFETY: Exclusive `&mut self` guarantees no terminal callback is executing.
        unsafe {
            (*self.raw).allow_clipboard_write = true;
        }
    }

    pub(crate) fn set_grid_size(&mut self, grid_size: GridSizePx) {
        // SAFETY: Exclusive `&mut self` guarantees no terminal callback is executing.
        unsafe {
            (*self.raw).grid_size = grid_size;
        }
    }

    pub(crate) fn drain_effects(&mut self) -> Vec<VtEffect> {
        // SAFETY: Exclusive `&mut self` guarantees no terminal callback is executing.
        unsafe {
            let sink = &mut *self.raw;
            if sink.dropped_effects > 0 {
                tracing::warn!(
                    dropped = sink.dropped_effects,
                    "effect queue reached capacity and dropped oldest entries"
                );
                sink.dropped_effects = 0;
            }
            sink.queue_bytes = 0;
            sink.queue.drain(..).collect()
        }
    }

    pub(crate) fn take_kitty_reset_pending(&mut self) -> bool {
        // SAFETY: Exclusive `&mut self` guarantees no terminal callback is executing.
        unsafe {
            let sink = &mut *self.raw;
            let pending = sink.kitty_reset_pending;
            sink.kitty_reset_pending = false;
            pending
        }
    }

    /// Whether the shell drew its prompt after a command ended, since [`Self::forget_prompt`].
    pub(crate) fn prompt_returned(&self) -> bool {
        // SAFETY: Shared `&self` guarantees no terminal mutation or callback is executing.
        unsafe { (*self.raw).prompt_returned }
    }

    pub(crate) fn forget_prompt(&mut self) {
        // SAFETY: Exclusive `&mut self` guarantees no terminal callback is executing.
        unsafe { (*self.raw).prompt_returned = false };
    }

    pub(crate) fn semantic_zones(&self) -> &[SemanticZone] {
        // SAFETY: Shared `&self` guarantees no terminal mutation or callback is executing.
        unsafe { &(*self.raw).semantic_zones }
    }

    pub(crate) fn prompt_marks(&self) -> &PromptMarks {
        // SAFETY: Shared `&self` guarantees no terminal mutation or callback is executing.
        unsafe { &(*self.raw).prompt_marks }
    }

    pub(crate) fn clear_state_for_reset(&mut self) {
        // SAFETY: Exclusive `&mut self` guarantees no terminal callback is executing.
        unsafe {
            let sink = &mut *self.raw;
            sink.semantic_zones.clear();
            sink.semantic_zones_bytes = 0;
            sink.command_ended = false;
            sink.prompt_returned = false;
            sink.render_hold = false;
            sink.kitty_reset_pending = false;
        }
    }
}

impl fmt::Debug for OwnedEffectSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // SAFETY: Shared `&self` guarantees no terminal mutation is in flight.
        let (queued, queued_bytes, zones, zones_bytes, held) = unsafe {
            let sink = &*self.raw;
            (
                sink.queue.len(),
                sink.queue_bytes,
                sink.semantic_zones.len(),
                sink.semantic_zones_bytes,
                sink.render_hold,
            )
        };
        f.debug_struct("OwnedEffectSink")
            .field("queued_effects", &queued)
            .field("queued_bytes", &queued_bytes)
            .field("semantic_zones", &zones)
            .field("semantic_zones_bytes", &zones_bytes)
            .field("render_hold", &held)
            .finish()
    }
}

impl Drop for OwnedEffectSink {
    fn drop(&mut self) {
        // SAFETY: Terminal handle is dropped before `OwnedEffectSink`, so no
        // callback can reference `self.raw`.
        unsafe {
            drop(Box::from_raw(self.raw));
        }
    }
}

/// Registers all panic-safe `extern "C"` effect callbacks on `terminal`.
pub(crate) unsafe fn install_callbacks(
    terminal: GhosttyTerminal,
    sink: &OwnedEffectSink,
) -> Result<(), VtError> {
    // SAFETY: Caller guarantees `terminal` is valid and `sink` outlives `terminal`.
    unsafe {
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_USERDATA,
                sink.as_userdata().cast_const(),
            ),
            "terminal_set(USERDATA)",
        )?;

        let write_pty: GhosttyTerminalWritePtyFn = on_write_pty;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                write_pty as *const c_void,
            ),
            "terminal_set(WRITE_PTY)",
        )?;

        let bell: GhosttyTerminalBellFn = on_bell;
        check_result(
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_BELL, bell as *const c_void),
            "terminal_set(BELL)",
        )?;

        let title_changed: GhosttyTerminalTitleChangedFn = on_title_changed;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_TITLE_CHANGED,
                title_changed as *const c_void,
            ),
            "terminal_set(TITLE_CHANGED)",
        )?;

        let pwd_changed: GhosttyTerminalPwdChangedFn = on_pwd_changed;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_PWD_CHANGED,
                pwd_changed as *const c_void,
            ),
            "terminal_set(PWD_CHANGED)",
        )?;

        let notification: GhosttyTerminalDesktopNotificationFn = on_desktop_notification;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_DESKTOP_NOTIFICATION,
                notification as *const c_void,
            ),
            "terminal_set(DESKTOP_NOTIFICATION)",
        )?;

        let progress: GhosttyTerminalProgressReportFn = on_progress_report;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_PROGRESS_REPORT,
                progress as *const c_void,
            ),
            "terminal_set(PROGRESS_REPORT)",
        )?;

        let render_hold: GhosttyTerminalRenderHoldFn = on_render_hold;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_RENDER_HOLD,
                render_hold as *const c_void,
            ),
            "terminal_set(RENDER_HOLD)",
        )?;

        let semantic_prompt: GhosttyTerminalSemanticPromptFn = on_semantic_prompt;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_SEMANTIC_PROMPT,
                semantic_prompt as *const c_void,
            ),
            "terminal_set(SEMANTIC_PROMPT)",
        )?;

        let program_status: GhosttyTerminalProgramStatusFn = on_program_status;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_PROGRAM_STATUS,
                program_status as *const c_void,
            ),
            "terminal_set(PROGRAM_STATUS)",
        )?;

        let clipboard_write: GhosttyTerminalClipboardWriteFn = on_clipboard_write;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE,
                clipboard_write as *const c_void,
            ),
            "terminal_set(CLIPBOARD_WRITE)",
        )?;

        let resize_window: GhosttyTerminalResizeWindowFn = on_resize_window;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_RESIZE_WINDOW,
                resize_window as *const c_void,
            ),
            "terminal_set(RESIZE_WINDOW)",
        )?;

        let reset: GhosttyTerminalResetFn = on_reset;
        check_result(
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_RESET, reset as *const c_void),
            "terminal_set(RESET)",
        )?;

        let size_fn: GhosttyTerminalSizeFn = on_size;
        check_result(
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_SIZE,
                size_fn as *const c_void,
            ),
            "terminal_set(SIZE)",
        )?;
    }

    Ok(())
}

/// Converts a borrowed `GhosttyString` into an owned UTF-8 `String` bounded to at most
/// `max_bytes` bytes without splitting a valid multi-byte UTF-8 codepoint.
fn ghostty_string_to_bounded(s: GhosttyString, max_bytes: usize) -> String {
    if s.len == 0 || s.ptr.is_null() || max_bytes == 0 {
        return String::new();
    }
    let truncated = s.len > max_bytes;
    let take = s.len.min(max_bytes);
    // SAFETY: Caller passes a borrowed `GhosttyString` valid for `s.len >= take` bytes.
    let raw = unsafe { slice::from_raw_parts(s.ptr, take) };
    let safe_slice = if truncated {
        trim_incomplete_utf8_tail(raw)
    } else {
        raw
    };
    let mut out = String::from_utf8_lossy(safe_slice).into_owned();
    if out.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    if len == 0 {
        return bytes;
    }
    // Walk back past at most 3 trailing UTF-8 continuation bytes (`10xxxxxx`).
    let mut start = len;
    let floor = len.saturating_sub(4);
    while start > floor && (bytes[start - 1] & 0xC0) == 0x80 {
        start -= 1;
    }
    if start == 0 {
        return bytes;
    }
    let lead_idx = start - 1;
    let lead = bytes[lead_idx];
    let expected_width = if lead < 0x80 {
        1
    } else if (lead & 0xE0) == 0xC0 {
        2
    } else if (lead & 0xF0) == 0xE0 {
        3
    } else if (lead & 0xF8) == 0xF0 {
        4
    } else {
        // Invalid leading byte; let `from_utf8_lossy` handle it as-is.
        return bytes;
    };
    let actual_width = len - lead_idx;
    if actual_width < expected_width {
        &bytes[..lead_idx]
    } else {
        bytes
    }
}

fn ghostty_string_to_bounded_vec(s: GhosttyString, max_bytes: usize) -> Option<Vec<u8>> {
    if s.len == 0 || s.ptr.is_null() {
        return Some(Vec::new());
    }
    if s.len > max_bytes {
        return None;
    }
    // SAFETY: Caller passes a borrowed `GhosttyString` valid for `s.len` bytes.
    let bytes = unsafe { slice::from_raw_parts(s.ptr, s.len) };
    Some(bytes.to_vec())
}

fn run_callback_guarded(callback: &'static str, f: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        let count = CALLBACK_PANIC_COUNT
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        tracing::error!(
            callback,
            panic_count = count,
            "panic caught across libghostty-vt FFI callback boundary"
        );
    }
}

fn run_callback_guarded_ret<T>(callback: &'static str, default: T, f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(val) => val,
        Err(_) => {
            let count = CALLBACK_PANIC_COUNT
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1);
            tracing::error!(
                callback,
                panic_count = count,
                "panic caught across libghostty-vt FFI callback boundary"
            );
            default
        }
    }
}

/// Borrows `EffectSink` exclusively for pure Rust state mutation.
///
/// Callers MUST NOT invoke any `libghostty-vt` FFI function (including
/// `ghostty_terminal_get` or clipboard reply functions) inside `f`, so no
/// re-entrant callback can ever alias `&mut EffectSink`.
unsafe fn with_sink_mut(userdata: *mut c_void, f: impl FnOnce(&mut EffectSink)) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: `userdata` is a valid `*mut EffectSink` owned by `GhosttyPane`,
    // callbacks run synchronously on the owning thread, and `f` performs no FFI
    // calls that could re-enter and alias `EffectSink`.
    let sink = unsafe { &mut *userdata.cast::<EffectSink>() };
    f(sink);
}

unsafe extern "C" fn on_write_pty(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
) {
    run_callback_guarded("on_write_pty", || {
        if len == 0 || data.is_null() {
            return;
        }
        if len > MAX_WRITE_PTY_BYTES {
            tracing::warn!(
                len,
                limit = MAX_WRITE_PTY_BYTES,
                "dropping oversized write_pty reply exceeding byte budget"
            );
            return;
        }
        // SAFETY: `data` has `len` readable bytes for the duration of this callback.
        let bytes = unsafe { slice::from_raw_parts(data, len) }.to_vec();
        // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
        unsafe {
            with_sink_mut(userdata, |sink| {
                sink.push_effect(VtEffect::WritePty(bytes));
            });
        }
    });
}

unsafe extern "C" fn on_bell(_terminal: GhosttyTerminal, userdata: *mut c_void) {
    run_callback_guarded("on_bell", || {
        // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
        unsafe {
            with_sink_mut(userdata, |sink| {
                sink.push_effect(VtEffect::Bell);
            });
        }
    });
}

unsafe extern "C" fn on_title_changed(terminal: GhosttyTerminal, userdata: *mut c_void) {
    run_callback_guarded("on_title_changed", || {
        let mut raw = GhosttyString::default();
        // SAFETY: `ghostty_terminal_get(TITLE)` is permitted inside `title_changed`
        // and runs strictly BEFORE borrowing `EffectSink`.
        let res = unsafe {
            ghostty_terminal_get(
                terminal,
                GHOSTTY_TERMINAL_DATA_TITLE,
                (&raw mut raw).cast::<c_void>(),
            )
        };
        if res == GHOSTTY_SUCCESS {
            let title = ghostty_string_to_bounded(raw, MAX_EFFECT_STRING_BYTES);
            // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
            unsafe {
                with_sink_mut(userdata, |sink| {
                    sink.push_effect(VtEffect::TitleChanged(title));
                });
            }
        }
    });
}

unsafe extern "C" fn on_pwd_changed(terminal: GhosttyTerminal, userdata: *mut c_void) {
    run_callback_guarded("on_pwd_changed", || {
        let mut raw = GhosttyString::default();
        // SAFETY: `ghostty_terminal_get(PWD)` is permitted inside `pwd_changed`
        // and runs strictly BEFORE borrowing `EffectSink`.
        let res = unsafe {
            ghostty_terminal_get(
                terminal,
                GHOSTTY_TERMINAL_DATA_PWD,
                (&raw mut raw).cast::<c_void>(),
            )
        };
        if res == GHOSTTY_SUCCESS {
            let pwd = ghostty_string_to_bounded(raw, MAX_EFFECT_STRING_BYTES);
            // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
            unsafe {
                with_sink_mut(userdata, |sink| {
                    sink.push_effect(VtEffect::PwdChanged(pwd));
                });
            }
        }
    });
}

unsafe extern "C" fn on_desktop_notification(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    notification: *const GhosttyTerminalDesktopNotification,
) {
    run_callback_guarded("on_desktop_notification", || {
        if notification.is_null() {
            return;
        }
        // SAFETY: `notification` is borrowed for the callback duration.
        let n = unsafe { *notification };
        let title = ghostty_string_to_bounded(n.title, MAX_EFFECT_STRING_BYTES);
        let body = ghostty_string_to_bounded(n.body, MAX_EFFECT_STRING_BYTES);
        // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
        unsafe {
            with_sink_mut(userdata, |sink| {
                sink.push_effect(VtEffect::DesktopNotification { title, body });
            });
        }
    });
}

unsafe extern "C" fn on_progress_report(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    report: *const GhosttyTerminalProgressReport,
) {
    run_callback_guarded("on_progress_report", || {
        if report.is_null() {
            return;
        }
        // SAFETY: `report` is borrowed for the callback duration.
        let r = unsafe { *report };
        let state = match r.state {
            GHOSTTY_TERMINAL_PROGRESS_STATE_REMOVE => ProgressState::Remove,
            GHOSTTY_TERMINAL_PROGRESS_STATE_SET => ProgressState::Set,
            GHOSTTY_TERMINAL_PROGRESS_STATE_ERROR => ProgressState::Error,
            GHOSTTY_TERMINAL_PROGRESS_STATE_INDETERMINATE => ProgressState::Indeterminate,
            GHOSTTY_TERMINAL_PROGRESS_STATE_PAUSE => ProgressState::Pause,
            _ => return,
        };
        let progress = u8::try_from(r.progress).ok();
        // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
        unsafe {
            with_sink_mut(userdata, |sink| {
                sink.push_effect(VtEffect::ProgressReport { state, progress });
            });
        }
    });
}

unsafe extern "C" fn on_render_hold(_terminal: GhosttyTerminal, userdata: *mut c_void, held: bool) {
    run_callback_guarded("on_render_hold", || {
        // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
        unsafe {
            with_sink_mut(userdata, |sink| {
                sink.render_hold = held;
                sink.push_effect(VtEffect::RenderHold { held });
            });
        }
    });
}

unsafe extern "C" fn on_semantic_prompt(
    terminal: GhosttyTerminal,
    userdata: *mut c_void,
    event: *const GhosttyTerminalSemanticPrompt,
) {
    run_callback_guarded("on_semantic_prompt", || {
        if event.is_null() {
            return;
        }
        // SAFETY: `event` is borrowed for the callback duration.
        let ev = unsafe { *event };
        let kind = match ev.kind {
            GHOSTTY_SEMANTIC_PROMPT_PROMPT_START => SemanticEventKind::PromptStart,
            GHOSTTY_SEMANTIC_PROMPT_INPUT_START => SemanticEventKind::InputStart,
            GHOSTTY_SEMANTIC_PROMPT_OUTPUT_START => SemanticEventKind::OutputStart,
            GHOSTTY_SEMANTIC_PROMPT_COMMAND_END => SemanticEventKind::CommandEnd,
            _ => return,
        };
        let prompt_kind = match ev.prompt_kind {
            GHOSTTY_SEMANTIC_PROMPT_PROMPT_PRIMARY => SemanticPromptKind::Primary,
            GHOSTTY_SEMANTIC_PROMPT_PROMPT_RIGHT => SemanticPromptKind::Right,
            GHOSTTY_SEMANTIC_PROMPT_PROMPT_CONTINUATION => SemanticPromptKind::Continuation,
            GHOSTTY_SEMANTIC_PROMPT_PROMPT_SECONDARY => SemanticPromptKind::Secondary,
            _ => SemanticPromptKind::Primary,
        };
        let exit_code = ev.has_exit_code.then_some(ev.exit_code);
        let command = (ev.command.len > 0)
            .then(|| ghostty_string_to_bounded(ev.command, MAX_EFFECT_STRING_BYTES));
        let error = (ev.error.len > 0)
            .then(|| ghostty_string_to_bounded(ev.error, MAX_EFFECT_STRING_BYTES));

        let mut scrollback_rows: usize = 0;
        let mut cursor_y: u16 = 0;
        // SAFETY: Read-only terminal queries run strictly BEFORE borrowing `EffectSink`.
        unsafe {
            let _ = ghostty_terminal_get(
                terminal,
                GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS,
                (&raw mut scrollback_rows).cast::<c_void>(),
            );
            let _ = ghostty_terminal_get(
                terminal,
                GHOSTTY_TERMINAL_DATA_CURSOR_Y,
                (&raw mut cursor_y).cast::<c_void>(),
            );
        }
        let row = u32::try_from(scrollback_rows.saturating_add(usize::from(cursor_y)))
            .unwrap_or(u32::MAX);

        let mut marks = PromptMarks::default();
        // SAFETY: `userdata` points to `EffectSink`; the marks are taken out of it, so that the
        // tracking calls run without borrowing it. `terminal` is live during its own callback.
        unsafe {
            with_sink_mut(userdata, |sink| {
                marks = core::mem::take(&mut sink.prompt_marks)
            });
            marks.record(terminal, cursor_y, kind, prompt_kind, exit_code);
        }

        // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
        unsafe {
            with_sink_mut(userdata, |sink| {
                sink.prompt_marks = marks;
                // A program may mark prompts of its own, which end no command of the shell.
                sink.prompt_returned |= sink.command_ended
                    && kind == SemanticEventKind::PromptStart
                    && prompt_kind == SemanticPromptKind::Primary;
                sink.command_ended = kind == SemanticEventKind::CommandEnd;
                sink.record_semantic_zone(
                    row,
                    kind,
                    prompt_kind,
                    command.clone(),
                    exit_code,
                    error.clone(),
                );
                sink.push_effect(VtEffect::SemanticPrompt {
                    kind,
                    prompt_kind,
                    exit_code,
                    command,
                    error,
                });
            });
        }
    });
}

unsafe extern "C" fn on_program_status(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    report: *const GhosttyTerminalProgramStatus,
) {
    run_callback_guarded("on_program_status", || {
        if report.is_null() {
            return;
        }
        // SAFETY: `report` is borrowed for the callback duration.
        let r = unsafe { *report };
        let state = match r.state {
            GHOSTTY_PROGRAM_STATUS_STATE_IDLE => ProgramStatusState::Idle,
            GHOSTTY_PROGRAM_STATUS_STATE_WORKING => ProgramStatusState::Working,
            GHOSTTY_PROGRAM_STATUS_STATE_DONE => ProgramStatusState::Done,
            GHOSTTY_PROGRAM_STATUS_STATE_BLOCKED => ProgramStatusState::Blocked,
            GHOSTTY_PROGRAM_STATUS_STATE_ERROR => ProgramStatusState::Error,
            GHOSTTY_PROGRAM_STATUS_STATE_CLEAR => ProgramStatusState::Clear,
            _ => return,
        };
        let kind = match r.kind {
            GHOSTTY_PROGRAM_STATUS_KIND_NONE => ProgramStatusKind::None,
            GHOSTTY_PROGRAM_STATUS_KIND_PERMISSION => ProgramStatusKind::Permission,
            GHOSTTY_PROGRAM_STATUS_KIND_QUESTION => ProgramStatusKind::Question,
            GHOSTTY_PROGRAM_STATUS_KIND_AUTH => ProgramStatusKind::Auth,
            _ => ProgramStatusKind::None,
        };
        let progress = u8::try_from(r.progress).ok();
        let id = ghostty_string_to_bounded(r.id, MAX_EFFECT_STRING_BYTES);
        let app = ghostty_string_to_bounded(r.app, MAX_EFFECT_STRING_BYTES);
        let title = ghostty_string_to_bounded(r.title, MAX_EFFECT_STRING_BYTES);
        let message = ghostty_string_to_bounded(r.message, MAX_EFFECT_STRING_BYTES);
        // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
        unsafe {
            with_sink_mut(userdata, |sink| {
                sink.push_effect(VtEffect::ProgramStatus {
                    state,
                    kind,
                    progress,
                    id,
                    app,
                    title,
                    message,
                });
            });
        }
    });
}

unsafe extern "C" fn on_clipboard_write(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    write: *const GhosttyClipboardWrite,
) {
    run_callback_guarded("on_clipboard_write", || {
        if write.is_null() {
            return;
        }
        // SAFETY: `write` is borrowed for the callback duration.
        let req = unsafe { *write };

        let allow_write = if userdata.is_null() {
            false
        } else {
            // SAFETY: Short-lived read of policy flag; reference drops before any FFI reply.
            unsafe { (*userdata.cast::<EffectSink>()).allow_clipboard_write }
        };

        let write_effect = if allow_write {
            let location = match req.location {
                GHOSTTY_CLIPBOARD_LOCATION_STANDARD => ClipboardLocation::Standard,
                GHOSTTY_CLIPBOARD_LOCATION_SELECTION => ClipboardLocation::Selection,
                GHOSTTY_CLIPBOARD_LOCATION_PRIMARY => ClipboardLocation::Primary,
                _ => ClipboardLocation::Standard,
            };

            let mut entries = Vec::new();
            let mut within_budget = true;
            if !req.contents.is_null() && req.contents_len > 0 {
                let capped_count = req.contents_len.min(MAX_CLIPBOARD_ENTRIES);
                if req.contents_len > MAX_CLIPBOARD_ENTRIES {
                    within_budget = false;
                } else {
                    entries.reserve(capped_count);
                    // SAFETY: `!req.contents.is_null()` was verified above and
                    // `capped_count <= req.contents_len` entries are readable for this callback.
                    let raw_entries = unsafe { slice::from_raw_parts(req.contents, capped_count) };
                    let mut remaining = MAX_CLIPBOARD_BYTES;
                    for entry in raw_entries {
                        let mime = ghostty_string_to_bounded(entry.mime, MAX_EFFECT_STRING_BYTES);
                        if mime.len() > remaining {
                            within_budget = false;
                            break;
                        }
                        remaining -= mime.len();
                        let Some(data) = ghostty_string_to_bounded_vec(entry.data, remaining)
                        else {
                            within_budget = false;
                            break;
                        };
                        remaining -= data.len();
                        entries.push(ClipboardEntry { mime, data });
                    }
                }
            }

            within_budget.then(|| VtEffect::ClipboardWrite {
                location,
                entries,
                name: ghostty_string_to_bounded(req.name, MAX_EFFECT_STRING_BYTES),
                granted: req.granted,
            })
        } else {
            None
        };

        // Reply strictly AFTER any `EffectSink` borrow has ended, because `reply_fn`
        // may synchronously re-enter a callback.
        if let Some(reply_fn) = req.reply {
            let mut reply = GhosttyClipboardWriteReply::init_sized();
            reply.result = GHOSTTY_CLIPBOARD_WRITE_RESULT_DENIED;
            reply.remember = false;
            // SAFETY: `write` is valid during this callback, `reply` is properly sized,
            // and no Rust reference to `EffectSink` is active.
            unsafe { reply_fn(write, &raw const reply) };
        }

        // SAFETY: the reply has returned, so no other reference to the sink exists.
        unsafe { with_sink_mut(userdata, |sink| sink.push_clipboard_write(write_effect)) };
    });
}

unsafe extern "C" fn on_resize_window(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    request: *const GhosttyTerminalResizeWindow,
) {
    run_callback_guarded("on_resize_window", || {
        if request.is_null() {
            return;
        }
        // SAFETY: `request` is borrowed for the callback duration.
        let req = unsafe { *request };
        if req.tag == GHOSTTY_TERMINAL_RESIZE_WINDOW_GRID {
            // SAFETY: `tag == GRID` guarantees `req.value.grid` is active.
            let grid = unsafe { req.value.grid };
            // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
            unsafe {
                with_sink_mut(userdata, |sink| {
                    sink.push_effect(VtEffect::ResizeWindowRequest {
                        rows: grid.rows,
                        columns: grid.columns,
                    });
                });
            }
        }
    });
}

unsafe extern "C" fn on_reset(_terminal: GhosttyTerminal, userdata: *mut c_void) {
    run_callback_guarded("on_reset", || {
        // SAFETY: `userdata` points to `EffectSink`; no FFI calls occur inside closure.
        unsafe {
            with_sink_mut(userdata, |sink| {
                sink.semantic_zones.clear();
                sink.semantic_zones_bytes = 0;
                sink.render_hold = false;
                sink.kitty_reset_pending = true;
                sink.push_effect(VtEffect::Reset);
            });
        }
    });
}

unsafe extern "C" fn on_size(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    out_size: *mut GhosttySizeReportSize,
) -> bool {
    if userdata.is_null() || out_size.is_null() {
        return false;
    }
    run_callback_guarded_ret("on_size", false, || {
        // SAFETY: `userdata` points to `EffectSink`; `out_size` is valid for writes.
        unsafe {
            let grid = (*userdata.cast::<EffectSink>()).grid_size;
            (*out_size).rows = grid.rows;
            (*out_size).columns = grid.cols;
            (*out_size).cell_width = grid.cell_width_px;
            (*out_size).cell_height = grid.cell_height_px;
        }
        true
    })
}

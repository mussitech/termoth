//! The one question before a paste that would run, or press keys, by itself.
//!
//! The canvas asks for it only when the program did not ask for bracketed paste. Nothing else
//! meets it: text sent by automation goes to the daemon, never through here.

use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyElement, Context, Entity, ScrollHandle, WeakEntity, Window};
use termoth_protocol::PaneId;
use termoth_redact::{TextPiece, display_pieces};
use termoth_ui::{TerminalCanvas, TermothTheme, paste_has_controls};

use super::{DaemonConnectionState, DaemonNotice, SurfaceMode, WorkspaceView};
use crate::chrome::daemon_restart::{
    ConfirmationText, DaemonRestartActions, PressGuard, render_confirmation,
};
use crate::exact_view::line_breaks;
use crate::state_persist::{Choice, SavedSwitch};

/// "Warn before pasting several lines" until the person says otherwise.
pub const PASTE_WARNING_DEFAULT: bool = true;

/// Lines and characters of a line the question shows; it says what it leaves out.
const SHOWN_LINES: usize = 20;
const SHOWN_CHARS: usize = 160;

pub(super) struct Pastes {
    pub(super) warning: SavedSwitch,
    pub(super) dialog: Option<PasteWarning>,
}

impl Pastes {
    pub(super) fn new(choice: Option<bool>) -> Self {
        Self {
            warning: SavedSwitch::new(choice),
            dialog: None,
        }
    }
}

/// A paste waiting for its answer. Its text is never logged nor saved.
pub(super) struct PasteWarning {
    canvas: WeakEntity<TerminalCanvas>,
    text: String,
    /// As the program was when the question was asked.
    bracketed: bool,
    pub(super) confirm_focused: bool,
    presses: PressGuard,
}

impl WorkspaceView {
    /// Whether text pasted or dropped now reaches a terminal, said in the footer when not. A
    /// field that holds the keys, such as the find bar, does not stop it.
    pub(super) fn takes_paste(&mut self, cx: &mut Context<Self>) -> bool {
        let why = if !matches!(
            self.shared.read(cx).daemon_state,
            DaemonConnectionState::Connected
        ) {
            "Not pasted: the daemon is not connected."
        } else if self.has_overlay()
            || self.win.inline_rename.is_some()
            || matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
        {
            "Not pasted: close what covers the terminal."
        } else {
            return true;
        };
        self.win.notices.daemon_failed(DaemonNotice {
            text: why.to_owned(),
            important: false,
        });
        cx.notify();
        false
    }

    pub(super) fn send_pasted(&mut self, pane_id: PaneId, bytes: &[u8], cx: &mut Context<Self>) {
        if self.takes_paste(cx) {
            self.shared.update(cx, |shared, _| {
                shared.resume.memory.note_input(pane_id);
                shared.daemon.send_input_async(pane_id, bytes.to_vec());
            });
        }
    }

    /// Whether a paste of several lines, or with control characters, is asked about.
    pub fn paste_warning(&self) -> bool {
        self.win
            .pastes
            .warning
            .choice
            .unwrap_or(PASTE_WARNING_DEFAULT)
    }

    pub fn set_paste_warning(&mut self, on: bool, cx: &mut Context<Self>) {
        let unsaved = self.save_choice(Choice::PasteWarning, &on);
        self.win.pastes.warning.choose(on, unsaved);
        cx.notify();
    }

    pub(super) fn ask_paste(
        &mut self,
        canvas: &Entity<TerminalCanvas>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.paste_warning() {
            canvas.update(cx, |canvas, cx| canvas.send_paste(text, cx));
            return;
        }
        self.close_transient_overlays(cx);
        self.win.confirmation_scroll = ScrollHandle::new();
        self.win.pastes.dialog = Some(PasteWarning {
            canvas: canvas.downgrade(),
            text: text.to_owned(),
            bracketed: canvas.read(cx).viewport().key_mode_state().bracketed_paste,
            confirm_focused: false,
            presses: PressGuard::new(Instant::now()),
        });
        self.sync_focus(window, cx);
        cx.notify();
    }

    pub(super) fn cancel_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.pastes.dialog = None;
        self.sync_focus(window, cx);
    }

    pub(super) fn confirm_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.win.pastes.dialog.take() else {
            return;
        };
        self.sync_focus(window, cx);
        // A terminal that was closed or rebuilt since gets nothing.
        let Some(canvas) = dialog.canvas.upgrade() else {
            return;
        };
        // The program stopped taking bracketed paste: line breaks would now work as Enter, which
        // the question on screen did not say. Without one the question stays the same.
        if dialog.bracketed
            && line_breaks(&dialog.text) > 0
            && !canvas.read(cx).viewport().key_mode_state().bracketed_paste
        {
            self.ask_paste(&canvas, &dialog.text, window, cx);
            return;
        }
        canvas.update(cx, |canvas, cx| canvas.send_paste(&dialog.text, cx));
    }

    pub(super) fn render_paste_warning(
        &self,
        theme: &TermothTheme,
        view: WeakEntity<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.win.pastes.dialog.as_ref()?;
        let actions = DaemonRestartActions {
            on_confirm: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.confirm_paste(window, cx);
                        cx.notify();
                    });
                })
            },
            on_cancel: Rc::new(move |window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.cancel_paste(window, cx);
                    cx.notify();
                });
            }),
        };
        Some(render_confirmation(
            theme,
            question(&dialog.text, dialog.bracketed),
            dialog.confirm_focused,
            &dialog.presses,
            &self.win.confirmation_scroll,
            &actions,
            None,
        ))
    }
}

fn question(text: &str, bracketed: bool) -> ConfirmationText {
    let breaks = line_breaks(text);
    let ends_broken = text.ends_with(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']);
    let lines = breaks + usize::from(!ends_broken);
    let controls = paste_has_controls(text);
    let (title, body) = if breaks == 0 || (bracketed && controls) {
        (
            "Paste text with control characters?".to_owned(),
            "They are left out of what is sent.",
        )
    } else if controls {
        (
            format!("Paste {lines} lines with control characters?"),
            "Each line break works as Enter. The other control characters are left out.",
        )
    } else if lines == 1 {
        (
            "Paste a line that runs?".to_owned(),
            "It ends with a line break, which works as Enter.",
        )
    } else {
        (
            format!("Paste {lines} lines?"),
            "Each line break works as Enter and can run a command.",
        )
    };
    ConfirmationText {
        id: "paste-warning",
        title: title.into(),
        body: body.into(),
        names: Vec::new(),
        after: Some(shown(text).into()),
        confirm: "Paste".into(),
        confirm_enabled: true,
        destructive: false,
        roomy: false,
    }
}

/// The start of `text` with every hidden character written out, and how much is left out.
fn shown(text: &str) -> String {
    // `\r\n` is one break; a blank line is still a line.
    let text = text.replace("\r\n", "\n");
    let mut lines = text.split_inclusive(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']);
    let mut shown: Vec<String> = lines.by_ref().take(SHOWN_LINES).map(shown_line).collect();
    let left = lines.count();
    if left > 0 {
        shown.push(format!("… {left} more lines not shown"));
    }
    shown.join("\n")
}

fn shown_line(line: &str) -> String {
    let line = line.trim_end_matches(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']);
    let cut = line.char_indices().nth(SHOWN_CHARS).map(|(index, _)| index);
    let head = cut.and_then(|end| line.get(..end)).unwrap_or(line);
    let mut out = String::new();
    for piece in display_pieces(head) {
        match piece {
            TextPiece::Text(plain) => out.push_str(plain),
            TextPiece::Marked { ch: '\t', .. } => out.push_str("    "),
            TextPiece::Marked { ch, .. } => {
                out.push_str(&format!("[U+{:04X}]", u32::from(ch)));
            }
            TextPiece::LineBreak => {}
        }
    }
    if cut.is_some() {
        out.push_str(" … (line cut)");
    }
    out
}

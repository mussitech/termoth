use core::fmt;
use core::ops::Range;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Anchor, App, BorderStyle, Bounds, ClipboardItem, ContentMask, Context, Corners,
    CursorStyle as GpuiCursorStyle, Edges, Element, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, Font, FontStyle, FontWeight, Global,
    GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, InteractiveElement,
    IntoElement, KeyDownEvent, LayoutId, Modifiers, MouseButton, MouseDownEvent, MouseExitEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, RenderImage, ScrollDelta,
    ScrollEvent, ShapedLine, SharedString, Size, StrikethroughStyle, Style, Styled, Subscription,
    Task, TextAlign, TextRun, TouchPhase, UTF16Selection, UnderlineStyle as GpuiUnderlineStyle,
    Window, WindowId, anchored, deferred, div, fill, point, prelude::FluentBuilder as _, px, quad,
    relative, size, transparent_black,
};
use smallvec::smallvec;
use termoth_protocol::{MouseInput, PaneId, PaneStatus, ScrollTo, TerminalSize};
use termoth_theme::{CursorState, Typography};
use termoth_vt::{
    CellRun, CellStyle, CursorStyle as VtCursorStyle, ImageLayer, KeyAction, KeyCode,
    KeyEventInput, KeyModeState, KeyMods, KittyDelta, KittyPlacement, RenderFrameDelta,
    UnderlineStyle as VtUnderlineStyle,
};

mod columns;
mod mouse;
mod scrolling;

use self::mouse::ProgramMouse;
use self::scrolling::Scrolling;
use crate::cells::walk_cells;
use crate::fonts::{MONO_FONT_FAMILY, mono_font, terminal_font, ui_font};
use crate::held_selection::{HeldSelection, HistoryPoint, Screen};
use crate::links::{
    CARD_WIDTH, CONTINUED_INDENT, FileAction, FileLink, LinkTarget, MAX_ADDRESS_LINES, PathText,
    ViewportLink, file_line, link_at, link_card_within, path_at,
};
use crate::scroll::WheelRows;
use crate::selection::{
    GridPoint, MAX_COMBINING_MARKS_PER_CELL, SearchMatch, SelectionMode, TerminalSelection,
    ViewportSearch, encode_paste_bytes, paste_needs_warning,
};
use crate::theme::{TermothTheme, rgb_to_hsla};
use crate::viewport::{
    CachedKittyImage, CommandBlockMarker, MAX_VIEWPORT_COLS, MAX_VIEWPORT_ROWS, TerminalViewport,
    ViewportError, ViewportRow,
};

/// Default monospace terminal font size in logical pixels (`14.0px` per design spec).
pub const DEFAULT_TERMINAL_FONT_SIZE: f32 = Typography::DEFAULT.terminal_default.size_px;

/// Maximum UTF-8 byte length retained for active IME preedit composition text.
pub const MAX_IME_MARKED_BYTES: usize = 4096;

const DEFAULT_TERMINAL_LINE_HEIGHT: f32 = Typography::DEFAULT.terminal_default.line_height_px;
const MIN_TERMINAL_FONT_SIZE: f32 = 8.0;
const MAX_TERMINAL_FONT_SIZE: f32 = 48.0;

/// Horizontal inner padding in logical pixels on each side of the terminal grid
/// (`8px` left gutter + `2px` OSC 133 rail + `8px` gap to column 0).
pub const CANVAS_PADDING_X: f32 = 18.0;

/// Vertical inner padding in logical pixels on the top and bottom of the terminal grid.
pub const CANVAS_PADDING_Y: f32 = 12.0;

const RAIL_LEFT_INSET: f32 = 8.0;

/// How long the pointer rests on a link before its tooltip shows.
const LINK_TOOLTIP_DELAY: Duration = Duration::from_millis(350);
/// How long a card brought by new output must be on screen before a press opens its link.
const LINK_CARD_SETTLE: Duration = Duration::from_millis(300);
/// How long the pointer rests on what may be a path before the disk is asked about it.
const PATH_CHECK_DELAY: Duration = Duration::from_millis(60);
/// Between a link and its card, and between the card and the window's edge.
const LINK_CARD_GAP: f32 = 4.0;
/// Padding and border of the card, top and bottom.
const LINK_CARD_FRAME: f32 = 12.0;

#[cfg(target_os = "macos")]
const OPEN_LINK_HINT: &str = "⌘ click to open";
#[cfg(not(target_os = "macos"))]
const OPEN_LINK_HINT: &str = "Ctrl click to open";
#[cfg(target_os = "macos")]
const REVEAL_LINK_HINT: &str = "⌘ click to show";
#[cfg(not(target_os = "macos"))]
const REVEAL_LINK_HINT: &str = "Ctrl click to show";
const REFUSED_LINK_HINT: &str = "Termoth does not open this kind of link";

/// Whether the modifier that opens links is held. On macOS Ctrl+click is a right click.
const fn opens_links(modifiers: Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    }
}

/// Whether the pointer left the window. macOS says so once and keeps the last position.
struct PointerOutside(bool);

impl Global for PointerOutside {}

fn set_pointer_outside(outside: bool, cx: &mut App) {
    if cx
        .try_global::<PointerOutside>()
        .is_none_or(|p| p.0 != outside)
    {
        cx.set_global(PointerOutside(outside));
    }
}

/// Windows sends no exit event when the pointer leaves the window. On macOS "window hovered" only
/// means the window is active.
fn pointer_in_window(window: &Window, cx: &App) -> bool {
    !cx.try_global::<PointerOutside>().is_some_and(|p| p.0)
        && (cfg!(target_os = "macos") || window.is_window_hovered())
}

/// Follows the pointer out of and into the window, and a button held for a program to its release,
/// also while no terminal is drawn. The root view holds one.
pub fn pointer_tracker() -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        |_, (), window, cx| {
            mouse::follow_held_button(window, cx);
            window.on_mouse_event(|_: &MouseExitEvent, phase, _, cx| {
                if phase.capture() {
                    set_pointer_outside(true, cx);
                }
            });
            window.on_mouse_event(|event: &MouseMoveEvent, phase, window, cx| {
                if phase.capture() {
                    let inside = Bounds::new(Point::default(), window.viewport_size())
                        .contains(&event.position);
                    set_pointer_outside(!inside, cx);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// The link under a resting or moving pointer.
struct LinkHover {
    /// The cell where the pointer entered the link.
    at: GridPoint,
    link: ViewportLink,
    tooltip: bool,
    _delay: Task<()>,
}

/// Text under the pointer that may be a path, and what the disk said.
struct PathCheck {
    at: GridPoint,
    path: PathText,
    /// `None` until the answer comes; then the file, if there is one to link to.
    answer: Option<Option<FileLink>>,
    _ask: Task<()>,
}

fn grid_origin(bounds: Bounds<Pixels>) -> Point<Pixels> {
    point(
        bounds.origin.x + px(CANVAS_PADDING_X),
        bounds.origin.y + px(CANVAS_PADDING_Y),
    )
}

fn grid_size(bounds: Bounds<Pixels>) -> Size<Pixels> {
    let avail_w = (bounds.size.width.as_f32() - CANVAS_PADDING_X * 2.0).max(0.0);
    let avail_h = (bounds.size.height.as_f32() - CANVAS_PADDING_Y * 2.0).max(0.0);
    size(px(avail_w), px(avail_h))
}

fn grid_bounds(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(grid_origin(bounds), grid_size(bounds))
}

/// The height of a terminal line at `font_size`.
#[must_use]
pub fn terminal_line_height(font_size: f32) -> f32 {
    (font_size * DEFAULT_TERMINAL_LINE_HEIGHT / DEFAULT_TERMINAL_FONT_SIZE)
        .round()
        .max(1.0)
}

/// Events emitted by [`TerminalCanvas`] for the desktop shell and daemon bridge.
#[derive(Clone, PartialEq, Eq)]
pub enum TerminalCanvasEvent {
    /// Encoded VT/Kitty input bytes ready to forward to the pane PTY.
    Input(Vec<u8>),
    /// Pasted or dropped text, encoded. Apart from [`Self::Input`] so that it reaches the pane
    /// while a field of the shell, such as the find bar, holds the keys.
    Paste(Vec<u8>),
    /// Copy everything the pane holds: its history is the daemon's.
    CopyAll,
    /// A paste that waits for the person's answer.
    ConfirmPaste(String),
    /// Measured terminal grid and pixel dimensions changed after layout.
    Resize(TerminalSize),
    /// User activated a sanitized link (OSC 8 or printed address) with the link modifier held.
    OpenHyperlink(String),
    /// The pointer rests on what may be a path. [`TerminalCanvas::path_answered`] or
    /// [`TerminalCanvas::path_unanswered`] takes the answer.
    FindPath(PathText),
    /// User activated a path with the link modifier held, whose card showed `shown`.
    OpenPath { path: PathText, shown: FileLink },
    /// Terminal canvas gained keyboard focus.
    Focused(PaneId),
    /// Signed scroll delta in terminal lines (positive = up into scrollback, negative = down).
    ScrollLines(i32),
    /// Move this pane's view over its history.
    Scroll(ScrollTo),
    /// The mouse, while the program owns it. A release always follows its press.
    Mouse(MouseInput),
    /// A right click the program does not take, at this window position.
    ContextMenu(Point<Pixels>),
}

impl fmt::Debug for TerminalCanvasEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfirmPaste(text) => f
                .debug_struct("ConfirmPaste")
                .field("len", &text.len())
                .finish(),
            Self::Paste(bytes) => f
                .debug_struct("Paste")
                .field("bytes_len", &bytes.len())
                .finish(),
            Self::CopyAll => f.write_str("CopyAll"),
            Self::Input(bytes) => f
                .debug_struct("Input")
                .field("bytes_len", &bytes.len())
                .finish(),
            Self::Resize(size) => f.debug_tuple("Resize").field(size).finish(),
            Self::OpenHyperlink(uri) => f
                .debug_struct("OpenHyperlink")
                .field("uri_len", &uri.len())
                .finish(),
            Self::FindPath(path) => f.debug_tuple("FindPath").field(path).finish(),
            Self::OpenPath { path, shown } => f
                .debug_struct("OpenPath")
                .field("path", path)
                .field("shown", shown)
                .finish(),
            Self::Focused(pane_id) => f.debug_tuple("Focused").field(pane_id).finish(),
            Self::ScrollLines(lines) => f.debug_tuple("ScrollLines").field(lines).finish(),
            Self::Scroll(to) => f.debug_tuple("Scroll").field(to).finish(),
            Self::ContextMenu(position) => f.debug_tuple("ContextMenu").field(position).finish(),
            Self::Mouse(input) => f.debug_tuple("Mouse").field(input).finish(),
        }
    }
}

struct CachedGpuImage {
    generation: u64,
    image: Arc<RenderImage>,
    uploaded: bool,
}

/// Interactive 120Hz GPUI terminal canvas backed by a thin [`TerminalViewport`] mirror.
pub struct TerminalCanvas {
    pane_id: PaneId,
    viewport: TerminalViewport,
    pane_status: PaneStatus,
    focus_handle: FocusHandle,
    selection: Option<HeldSelection>,
    selection_dragging: bool,
    /// Everything the pane holds is selected, also what is not on screen. Never with a
    /// `selection`.
    all: bool,
    /// Whether letting go of a selection copies it.
    copy_on_select: bool,
    scrolling: Scrolling,
    program_mouse: ProgramMouse,
    /// The window this canvas reports to and is drawn in, and its activation watch there.
    window: Option<(WindowId, Subscription)>,
    search: ViewportSearch,
    link_hover: Option<LinkHover>,
    /// Only for the text last pointed at.
    path_check: Option<PathCheck>,
    /// The link a modified press landed on; it opens if the release lands on it too.
    link_press: Option<ViewportLink>,
    /// The link of the card last drawn, and since when; only it can be pressed open.
    link_card: Option<(ViewportLink, Instant)>,
    /// The row a link was last looked for on.
    pointer_row: Option<u16>,
    /// Output rewrote that row, or moved the hovered link, since the pointer came to it.
    rewritten_under_pointer: bool,
    /// The area of the terminal as last drawn. One no longer on screen is never hovered.
    hitbox: Option<Hitbox>,
    /// Any key takes the card away, also one that never reaches this terminal.
    _keystrokes: Subscription,
    /// The link the last press opened, so that a double click does not open it twice.
    link_opened: Option<ViewportLink>,
    ime_marked_text: Option<String>,
    ime_selected_utf16: Option<Range<usize>>,
    font_size: f32,
    font_family: SharedString,
    kitty_gpu_cache: BTreeMap<u32, CachedGpuImage>,
    pending_drop_images: Vec<Arc<RenderImage>>,
    last_reported_size: Option<TerminalSize>,
    last_bounds: Option<Bounds<Pixels>>,
    last_cell_size: Size<Pixels>,
    was_focused: bool,
}

impl fmt::Debug for TerminalCanvas {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalCanvas")
            .field("pane_id", &self.pane_id)
            .field("cols", &self.viewport.cols())
            .field("rows", &self.viewport.rows())
            .field("pane_status", &self.pane_status)
            .field(
                "has_selection",
                &self.selection.as_ref().is_some_and(|held| held.active),
            )
            .field("search_matches", &self.search.matches().len())
            .field("has_hovered_link", &self.link_hover.is_some())
            .field(
                "ime_marked_len",
                &self.ime_marked_text.as_ref().map(String::len),
            )
            .field("font_size", &self.font_size)
            .field("font_family", &self.font_family)
            .field("kitty_gpu_cached", &self.kitty_gpu_cache.len())
            .field("last_reported_size", &self.last_reported_size)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<TerminalCanvasEvent> for TerminalCanvas {}

impl Focusable for TerminalCanvas {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TerminalCanvas {
    /// Creates a new [`TerminalCanvas`] entity bound to `pane_id` with initial grid dimensions.
    pub fn new(
        pane_id: PaneId,
        cols: u16,
        rows: u16,
        cx: &mut Context<Self>,
    ) -> Result<Self, ViewportError> {
        let viewport = TerminalViewport::new(cols, rows)?;
        Ok(Self::from_viewport(pane_id, viewport, cx))
    }

    /// Creates a new [`TerminalCanvas`] entity from a pre-validated [`TerminalViewport`].
    ///
    /// Allows callers to perform fallible viewport allocation before entering GPUI's infallible
    /// [`gpui::AppContext::new`] closure without introducing panic paths.
    #[must_use]
    pub fn from_viewport(
        pane_id: PaneId,
        viewport: TerminalViewport,
        cx: &mut Context<Self>,
    ) -> Self {
        let default_line_h = terminal_line_height(DEFAULT_TERMINAL_FONT_SIZE);
        let default_cell_w = (DEFAULT_TERMINAL_FONT_SIZE * 0.6).max(1.0);
        let this = cx.weak_entity();
        let keystrokes = cx.intercept_keystrokes(move |event, _, cx| {
            if !is_bare_modifier_key(&event.keystroke.key.to_ascii_lowercase()) {
                // A dropped canvas has no card left to take away.
                let _ = this.update(cx, |canvas, cx| {
                    // A command may change the files, or the machine.
                    canvas.path_check = None;
                    canvas.dismiss_link_hover(cx);
                });
            }
        });
        Self {
            pane_id,
            viewport,
            pane_status: PaneStatus::Idle,
            focus_handle: cx.focus_handle(),
            selection: None,
            selection_dragging: false,
            all: false,
            copy_on_select: false,
            scrolling: Scrolling::default(),
            program_mouse: ProgramMouse::default(),
            window: None,
            search: ViewportSearch::new(),
            link_hover: None,
            path_check: None,
            link_press: None,
            link_card: None,
            pointer_row: None,
            rewritten_under_pointer: false,
            hitbox: None,
            _keystrokes: keystrokes,
            link_opened: None,
            ime_marked_text: None,
            ime_selected_utf16: None,
            font_size: DEFAULT_TERMINAL_FONT_SIZE,
            font_family: SharedString::new_static(MONO_FONT_FAMILY),
            kitty_gpu_cache: BTreeMap::new(),
            pending_drop_images: Vec::new(),
            last_reported_size: None,
            last_bounds: None,
            last_cell_size: size(px(default_cell_w), px(default_line_h)),
            was_focused: false,
        }
    }

    /// The window this terminal is drawn in, once it has one.
    #[must_use]
    pub fn bound_window(&self) -> Option<WindowId> {
        self.window.as_ref().map(|(bound, _)| *bound)
    }

    /// Makes `window` the one this terminal is drawn in. Leaving another one drops what was of
    /// it: the textures, the hit area, the pointer and input method state, and the size and focus
    /// last told, so that the new window says both again.
    pub fn bind_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = window.window_handle().window_id();
        if self.bound_window() == Some(id) {
            return;
        }
        let activation = cx.observe_window_activation(window, Self::window_activated);
        if self.window.replace((id, activation)).is_none() {
            return;
        }
        let cached = core::mem::take(&mut self.kitty_gpu_cache).into_values();
        let uploaded = cached.filter(|entry| entry.uploaded);
        for image in core::mem::take(&mut self.pending_drop_images)
            .into_iter()
            .chain(uploaded.map(|entry| entry.image))
        {
            cx.drop_image(image, Some(window));
        }
        self.viewport.evict_all_images();
        self.hitbox = None;
        self.link_hover = None;
        self.link_press = None;
        self.link_card = None;
        self.path_check = None;
        self.selection_dragging = false;
        // No program stays in a drag. Without bounds, the release goes where the pointer was
        // last seen.
        self.last_bounds = None;
        self.release_buttons(Point::default(), Modifiers::default(), cx);
        self.program_mouse = ProgramMouse::default();
        self.ime_marked_text = None;
        self.ime_selected_utf16 = None;
        self.was_focused = false;
        self.last_reported_size = None;
        cx.notify();
    }

    /// The modifier went down or up: the card and the hand follow without the pointer moving.
    pub fn modifiers_changed(
        &mut self,
        modifiers: Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        // Every pane hears this: only the one on screen with the pointer on it may react.
        let pointer = window.mouse_position();
        let under_pointer = pointer_in_window(window, cx)
            && self
                .hitbox
                .as_ref()
                .is_some_and(|hitbox| hitbox.is_hovered_at(pointer, window));
        if !under_pointer {
            return;
        }
        if opens_links(modifiers) && self.link_hover.is_none() {
            let pointed = self.point_in_grid(pointer);
            self.hover_link(pointed, cx);
        }
        // Shift takes the mouse from the program and gives it back: the pointer's shape says so.
        if self.link_hover.is_some() || self.tracks_mouse() {
            cx.notify();
        }
    }

    fn dismiss_link_hover(&mut self, cx: &mut Context<Self>) {
        if self.link_hover.take().is_some() {
            cx.notify();
        }
    }

    /// The link on a cell: an address, or a path that was found.
    fn link_under(&self, at: GridPoint) -> Option<ViewportLink> {
        let link = link_at(&self.viewport, at.row, at.col);
        if link.as_ref().is_some_and(|link| link.target.opens()) {
            return link;
        }
        let Some(path) = path_at(&self.viewport, at.row, at.col) else {
            return link;
        };
        let check = self
            .path_check
            .as_ref()
            .filter(|check| check.path == path)?;
        match check.answer.as_ref()? {
            Some(file) => Some(ViewportLink {
                target: LinkTarget::File(file.clone()),
                spans: path.spans,
            }),
            None => link,
        }
    }

    /// Asks about the path at the pointer, once it rests there. Only the last one counts.
    fn check_path(&mut self, at: Option<GridPoint>, cx: &mut Context<Self>) {
        let Some(at) = at else {
            // A button went down, or the pointer left. A pressed link still needs its answer.
            if self.link_press.is_none() {
                self.path_check = None;
            }
            return;
        };
        let Some(path) = path_at(&self.viewport, at.row, at.col) else {
            self.path_check = None;
            return;
        };
        if let Some(check) = self.path_check.as_mut().filter(|check| check.path == path) {
            check.at = at;
            return;
        }
        let asked = path.clone();
        let ask = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PATH_CHECK_DELAY).await;
            // A dropped canvas needs no answer.
            let _ = this.update(cx, |_, cx| cx.emit(TerminalCanvasEvent::FindPath(asked)));
        });
        self.path_check = Some(PathCheck {
            at,
            path,
            answer: None,
            _ask: ask,
        });
    }

    /// Takes what [`TerminalCanvasEvent::FindPath`] asked for: `file` when `path` is a link.
    pub fn path_answered(
        &mut self,
        path: &PathText,
        file: Option<FileLink>,
        cx: &mut Context<Self>,
    ) {
        let Some(check) = self.path_check.as_mut().filter(|check| check.path == *path) else {
            return;
        };
        check.answer = Some(file.filter(|file| file_line(file).is_some()));
        let at = check.at;
        // Painting takes the link away again if the pointer is no longer on it.
        if path_at(&self.viewport, at.row, at.col).as_ref() == Some(path)
            && self.hover_link(Some(at), cx)
        {
            cx.notify();
        }
    }

    /// Forgets the question about `path`, which cannot be answered now: the next move of the
    /// pointer asks again.
    pub fn path_unanswered(&mut self, path: &PathText, cx: &mut Context<Self>) {
        if self
            .path_check
            .take_if(|check| check.path == *path)
            .is_some()
            && self
                .link_hover
                .as_ref()
                .is_some_and(|hover| matches!(hover.link.target, LinkTarget::File(_)))
        {
            self.dismiss_link_hover(cx);
        }
    }

    /// Follows the pointer onto or off a link. Returns `true` when what is shown changed.
    fn hover_link(&mut self, at: Option<GridPoint>, cx: &mut Context<Self>) -> bool {
        self.check_path(at, cx);
        let found = at.and_then(|at| Some((at, self.link_under(at)?)));
        if let Some(at) = at
            && self.pointer_row != Some(at.row)
        {
            // Another row of the same wrapped link is still the place output rewrote.
            self.rewritten_under_pointer &= found.as_ref().is_some_and(|(_, link)| {
                link.spans
                    .iter()
                    .any(|span| Some(span.row) == self.pointer_row)
            });
            self.pointer_row = Some(at.row);
        }
        let Some((at, link)) = found else {
            return self.link_hover.take().is_some();
        };
        if self
            .link_hover
            .as_ref()
            .is_some_and(|hover| hover.link == link)
        {
            return false;
        }
        let delay = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LINK_TOOLTIP_DELAY).await;
            // A dropped canvas has no tooltip left to show.
            let _ = this.update(cx, |canvas, cx| {
                if let Some(hover) = canvas.link_hover.as_mut() {
                    hover.tooltip = true;
                    cx.notify();
                }
            });
        });
        self.link_hover = Some(LinkHover {
            at,
            link,
            tooltip: false,
            _delay: delay,
        });
        true
    }

    fn link_tooltip(&self, window: &Window, cx: &App) -> Option<impl IntoElement + use<>> {
        let hover = self.link_hover.as_ref().filter(|hover| hover.tooltip)?;
        let bounds = self.last_bounds?;
        let theme = cx
            .try_global::<TermothTheme>()
            .cloned()
            .unwrap_or_else(TermothTheme::dark);
        let first_row = hover.link.spans.iter().map(|span| span.row).min()?;
        let last_row = hover.link.spans.iter().map(|span| span.row).max()?;
        let origin = grid_origin(bounds);
        let line_h = self.last_cell_size.height.as_f32();
        let x = origin.x + px(f32::from(hover.at.col) * self.last_cell_size.width.as_f32());
        let top = origin.y.as_f32() + f32::from(first_row) * line_h;
        let bottom = origin.y.as_f32() + (f32::from(last_row) + 1.0) * line_h;
        let below = window.viewport_size().height.as_f32() - bottom;

        let hint = match &hover.link.target {
            LinkTarget::File(file) if file.action == FileAction::Reveal => REVEAL_LINK_HINT,
            LinkTarget::Open(_) | LinkTarget::File(_) => OPEN_LINK_HINT,
            LinkTarget::Refused(_) => REFUSED_LINK_HINT,
        };
        let typography = &theme.source.typography;
        let (mono, body, caption) = (
            typography.mono_metric,
            typography.ui_body,
            typography.caption,
        );
        let (mono_size, mono_line) = TermothTheme::type_style_metrics(mono);
        let (open_size, open_line) = TermothTheme::type_style_metrics(body);
        let (hint_size, hint_line) = TermothTheme::type_style_metrics(caption);
        // The card never covers its link: it goes where it fits whole, else where there is more
        // room with less of the address. Without room for the rest there is no card, and so
        // nothing to open.
        let (above, below) = (top - 2.0 * LINK_CARD_GAP, below - 2.0 * LINK_CARD_GAP);
        let card_within = |address_lines: usize| {
            let text = link_card_within(&hover.link.target, address_lines);
            let mono_lines =
                text.written.len() + usize::from(text.sets.is_some()) + text.address.len();
            let height = LINK_CARD_FRAME
                + open_line.as_f32() * text.opens.len() as f32
                + mono_line.as_f32() * mono_lines as f32
                + hint_line.as_f32();
            (text, height)
        };
        let (text, height) = (1..=MAX_ADDRESS_LINES)
            .rev()
            .map(card_within)
            .find(|(_, height)| *height <= above.max(below))?;
        let (anchor, y) = if height <= above {
            (Anchor::BottomLeft, top - LINK_CARD_GAP)
        } else {
            (Anchor::TopLeft, bottom + LINK_CARD_GAP)
        };
        // One line of text at a set height: a tall or wide glyph is clipped, never pushes.
        let line = |text: String, height: Pixels| {
            div()
                .h(height)
                .line_height(height)
                .overflow_hidden()
                .whitespace_nowrap()
                .child(SharedString::from(text))
        };
        let mono_block = |lines: Vec<String>, size: Pixels, height: Pixels, color: Hsla| {
            div()
                .font(mono_font(TermothTheme::resolve_font_weight(mono.weight)))
                .text_size(size)
                .text_color(color)
                .children(lines.into_iter().enumerate().map(|(index, text)| {
                    let indent = if index == 0 { 0 } else { CONTINUED_INDENT };
                    line(text, height).pl(size * (0.6 * indent as f32))
                }))
        };
        let card = div()
            .w(px(CARD_WIDTH))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .bg(theme.colors.grafite)
            .border_1()
            .border_color(theme.colors.papel.alpha(0.10))
            .child(mono_block(
                text.opens,
                open_size,
                open_line,
                theme.colors.papel,
            ))
            .child(mono_block(
                text.written,
                mono_size,
                mono_line,
                theme.colors.apagado,
            ))
            .child(mono_block(
                text.sets.into_iter().collect(),
                mono_size,
                mono_line,
                theme.colors.texto,
            ))
            .child(mono_block(
                text.address,
                mono_size,
                mono_line,
                theme.colors.apagado,
            ))
            .child(
                line(hint.to_owned(), hint_line)
                    .font(ui_font(
                        TermothTheme::resolve_font_weight(caption.weight),
                        caption.tabular_nums,
                    ))
                    .text_size(hint_size)
                    .text_color(theme.colors.apagado),
            );
        Some(deferred(
            anchored()
                .position(point(x, px(y)))
                .anchor(anchor)
                .snap_to_window_with_margin(px(4.0))
                .child(card),
        ))
    }

    /// Daemon pane identifier bound to this canvas.
    #[must_use]
    pub const fn pane_id(&self) -> PaneId {
        self.pane_id
    }

    /// Active semantic pane attention state driving Termoth's 4-state identity cursor.
    #[must_use]
    pub const fn pane_status(&self) -> PaneStatus {
        self.pane_status
    }

    /// Current terminal monospace font size in logical pixels.
    #[must_use]
    pub const fn font_size(&self) -> f32 {
        self.font_size
    }

    /// Updates the terminal monospace font size (clamped to `8.0..=48.0`) and invalidates layout.
    pub fn set_font_size(&mut self, font_size: f32, cx: &mut Context<Self>) {
        if !font_size.is_finite() {
            return;
        }
        let clamped = font_size.clamp(MIN_TERMINAL_FONT_SIZE, MAX_TERMINAL_FONT_SIZE);
        if (clamped - self.font_size).abs() > f32::EPSILON {
            self.font_size = clamped;
            cx.notify();
        }
    }

    /// Draws the terminal's text in `family`, which the caller has checked is installed.
    pub fn set_font_family(&mut self, family: SharedString, cx: &mut Context<Self>) {
        if family != self.font_family {
            self.font_family = family;
            cx.notify();
        }
    }

    /// Applies an incremental [`RenderFrameDelta`] to the viewport mirror and repaints.
    pub fn apply_delta(
        &mut self,
        delta: &RenderFrameDelta,
        cx: &mut Context<Self>,
    ) -> Result<(), ViewportError> {
        let prev_cols = self.viewport.cols();
        let prev_rows = self.viewport.rows();
        let prev_alt = self.viewport.alt_screen();
        let prev_row = self.pointed_row().cloned();
        let prev_scroll = self.viewport.scroll();
        self.viewport.apply_delta(delta)?;
        self.rewritten_under_pointer |= self.pointed_row() != prev_row.as_ref();
        self.after_viewport_update(prev_cols, prev_rows, prev_alt);
        self.after_scroll_update(prev_scroll, prev_cols, prev_rows, cx);
        cx.notify();
        Ok(())
    }

    /// Applies a [`RenderFrameDelta`] together with an updated [`KeyModeState`] snapshot.
    pub fn apply_delta_with_modes(
        &mut self,
        delta: &RenderFrameDelta,
        modes: KeyModeState,
        cx: &mut Context<Self>,
    ) -> Result<(), ViewportError> {
        let prev_cols = self.viewport.cols();
        let prev_rows = self.viewport.rows();
        let prev_alt = self.viewport.alt_screen();
        let prev_row = self.pointed_row().cloned();
        let prev_scroll = self.viewport.scroll();
        self.viewport.apply_delta_with_modes(delta, modes)?;
        self.rewritten_under_pointer |= self.pointed_row() != prev_row.as_ref();
        self.after_viewport_update(prev_cols, prev_rows, prev_alt);
        self.after_scroll_update(prev_scroll, prev_cols, prev_rows, cx);
        cx.notify();
        Ok(())
    }

    /// Synchronizes keyboard and input mode flags into the local 0-RTT key encoder.
    pub fn sync_key_modes(
        &mut self,
        modes: KeyModeState,
        cx: &mut Context<Self>,
    ) -> Result<(), ViewportError> {
        self.viewport.sync_key_modes(modes)?;
        cx.notify();
        Ok(())
    }

    /// Updates the semantic pane status driving the 4-state identity cursor.
    pub fn set_pane_status(&mut self, status: PaneStatus, cx: &mut Context<Self>) {
        if self.pane_status != status {
            self.pane_status = status;
            cx.notify();
        }
    }

    /// Sets the in-viewport search query and recomputes bounded match highlights.
    pub fn set_search_query(
        &mut self,
        query: impl Into<String>,
        case_sensitive: bool,
        cx: &mut Context<Self>,
    ) {
        self.search.set_query(query, case_sensitive);
        self.search.recompute(&self.viewport);
        cx.notify();
    }

    /// Advances to the next in-viewport search match and repaints.
    pub fn search_next(&mut self, cx: &mut Context<Self>) -> Option<SearchMatch> {
        let next = self.search.next_match();
        cx.notify();
        next
    }

    /// Moves to the previous in-viewport search match and repaints.
    pub fn search_prev(&mut self, cx: &mut Context<Self>) -> Option<SearchMatch> {
        let prev = self.search.prev_match();
        cx.notify();
        prev
    }

    /// Returns `(active_1_based, total_matches)` for the active in-viewport search (`(0, 0)` if empty).
    #[must_use]
    pub fn search_match_summary(&self) -> (usize, usize) {
        self.search.match_summary()
    }

    /// Marks the match the daemon selected in the whole history, where its frames have it; none
    /// while `selected` is `false`.
    pub fn follow_history_match(&mut self, selected: bool, cx: &mut Context<Self>) {
        self.search.follow_history(selected);
        cx.notify();
    }

    /// Where the selected match is drawn, from the canvas's corner, and the canvas's height.
    #[must_use]
    pub fn chosen_match_area(&self) -> (Option<Bounds<Pixels>>, Pixels) {
        let cell = self.last_cell_size;
        let area = self
            .search
            .highlights(&self.viewport)
            .into_iter()
            .filter(|&(_, chosen)| chosen)
            .map(|(span, _)| {
                let x = CANVAS_PADDING_X + f32::from(span.col_start) * cell.width.as_f32();
                let y = CANVAS_PADDING_Y + f32::from(span.row) * cell.height.as_f32();
                let width = f32::from(span.col_end.saturating_sub(span.col_start));
                Bounds::new(
                    point(px(x), px(y)),
                    size(px(width * cell.width.as_f32()), cell.height),
                )
            })
            .reduce(|all, next| all.union(&next));
        let height = self
            .last_bounds
            .map_or(px(0.0), |bounds| bounds.size.height);
        (area, height)
    }

    /// Marks one of the visible matches, moved by [`Self::search_next`].
    pub fn follow_visible_match(&mut self, cx: &mut Context<Self>) {
        self.search.follow_visible();
        cx.notify();
    }

    /// Clears any active text selection.
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.clear_selection_state() {
            cx.notify();
        }
    }

    fn clear_selection_state(&mut self) -> bool {
        let had_selection =
            std::mem::take(&mut self.all) | self.selection.take().is_some_and(|held| held.active);
        self.selection_dragging = false;
        had_selection
    }

    /// Selects the whole history and the screen. It shows on whatever is scrolled into view,
    /// until a key, a press, Clear, a paste or another selection: new output does not end it.
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.clear_selection_state();
        self.all = true;
        cx.notify();
    }

    pub fn set_copy_on_select(&mut self, on: bool) {
        self.copy_on_select = on;
    }

    /// Whether some text is selected.
    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.all || self.selection.as_ref().is_some_and(|held| held.active)
    }

    /// Copies the currently selected terminal text to the system clipboard.
    ///
    /// Returns `true` when non-empty selected text was written to the clipboard.
    pub fn copy_selection(&self, cx: &mut Context<Self>) -> bool {
        if self.all {
            cx.emit(TerminalCanvasEvent::CopyAll);
            return true;
        }
        let Some(text) = self
            .selection
            .as_ref()
            .and_then(|held| held.text(self.viewport.cols()))
        else {
            return false;
        };
        if text.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    /// Pastes what a person asked to paste. Text that would act by itself is handed to the shell
    /// as [`TerminalCanvasEvent::ConfirmPaste`], which answers with [`Self::send_paste`].
    pub fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.all) {
            cx.notify();
        }
        if paste_needs_warning(text, self.viewport.key_mode_state().bracketed_paste) {
            cx.emit(TerminalCanvasEvent::ConfirmPaste(text.to_owned()));
        } else {
            self.send_paste(text, cx);
        }
    }

    /// Sends pasted text to the pane PTY, wrapping in bracketed paste
    /// (`\x1b[200~...\x1b[201~`) when bracketed paste mode is enabled, without control
    /// characters but tab and line breaks. A dragged selection stays.
    pub fn send_paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let bytes = encode_paste_bytes(text, self.viewport.key_mode_state().bracketed_paste);
        if !bytes.is_empty() {
            self.begin_paste(cx);
            cx.emit(TerminalCanvasEvent::Paste(bytes));
        }
    }

    /// Readies the view for a paste that the caller sends, and says whether the program asked
    /// for bracketed paste.
    pub fn begin_paste(&mut self, cx: &mut Context<Self>) -> bool {
        self.all = false;
        self.link_hover = None;
        self.forget_pending_scrolls();
        cx.notify();
        self.viewport.key_mode_state().bracketed_paste
    }

    /// Reads plain text from the host clipboard and pastes it via [`Self::paste_text`].
    ///
    /// Note: only invoked by explicit user paste action (OSC 52 clipboard read remains denied).
    pub fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return false;
        };
        if text.is_empty() {
            return false;
        }
        self.paste_text(&text, cx);
        true
    }

    /// Read-only access to the underlying [`TerminalViewport`] mirror.
    #[must_use]
    pub const fn viewport(&self) -> &TerminalViewport {
        &self.viewport
    }

    /// Evicts all cached Kitty RGBA and GPU [`RenderImage`] textures for hidden panes.
    ///
    /// Only previously uploaded GPU images are queued for [`Window::drop_image`] on the next
    /// paint; un-uploaded entries are dropped immediately. Prefer
    /// [`Self::evict_images_with_window`] when a [`Window`] handle is available so GPU textures
    /// are released immediately without waiting for another paint pass.
    pub fn evict_images(&mut self, cx: &mut Context<Self>) {
        self.link_hover = None;
        self.link_press = None;
        self.link_card = None;
        self.viewport.evict_all_images();
        for entry in core::mem::take(&mut self.kitty_gpu_cache).into_values() {
            if entry.uploaded {
                self.pending_drop_images.push(entry.image);
            }
        }
        cx.notify();
    }

    /// Evicts all cached Kitty RGBA and GPU [`RenderImage`] textures and immediately drops
    /// uploaded GPU textures from `window` so hidden panes retain zero VRAM.
    pub fn evict_images_with_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.link_hover = None;
        self.link_press = None;
        self.link_card = None;
        self.viewport.evict_all_images();
        for pending in core::mem::take(&mut self.pending_drop_images) {
            let _ = window.drop_image(pending);
        }
        for entry in core::mem::take(&mut self.kitty_gpu_cache).into_values() {
            if entry.uploaded {
                let _ = window.drop_image(entry.image);
            }
        }
        cx.notify();
    }

    /// Applies a full Kitty graphics resync snapshot (e.g. after [`Self::evict_images`] /
    /// [`Self::evict_images_with_window`] when returning to a previously hidden tab), restoring
    /// cached images and clearing `viewport().needs_kitty_resync()`.
    pub fn apply_kitty_resync(&mut self, kitty: &KittyDelta, cx: &mut Context<Self>) {
        self.viewport.apply_kitty_resync(kitty);
        cx.notify();
    }

    /// Returns a cloned GPUI [`FocusHandle`] for this terminal canvas.
    #[must_use]
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    /// Clears the last reported terminal size so the next paint re-emits
    /// [`TerminalCanvasEvent::Resize`] even when canvas bounds have not changed.
    ///
    /// Used after daemon reconnects to re-synchronize live pane geometry with `termothd`.
    pub fn reset_reported_size(&mut self) {
        self.last_reported_size = None;
    }

    /// The size this terminal was last painted at.
    #[must_use]
    pub fn painted_size(&self) -> Option<TerminalSize> {
        compute_terminal_size(self.last_bounds?, self.last_cell_size)
    }

    fn pointed_row(&self) -> Option<&ViewportRow> {
        self.viewport.row(self.pointer_row?)
    }

    fn after_viewport_update(&mut self, prev_cols: u16, prev_rows: u16, prev_alt: bool) {
        if self.viewport.cols() != prev_cols
            || self.viewport.rows() != prev_rows
            || self.viewport.alt_screen() != prev_alt
        {
            // Held cells no longer mean the same text. Select all holds none and stays.
            self.selection = None;
            self.selection_dragging = false;
        }
        // Output that moves or rewrites the hovered link takes its tooltip away.
        if self
            .link_hover
            .as_ref()
            .is_some_and(|hover| self.link_under(hover.at).as_ref() != Some(&hover.link))
        {
            self.link_hover = None;
            self.rewritten_under_pointer = true;
        }
        if !self.search.query().is_empty() {
            self.search.recompute(&self.viewport);
        }
    }

    fn sync_kitty_gpu_cache(&mut self) {
        let stale_ids: Vec<u32> = self
            .kitty_gpu_cache
            .iter()
            .filter_map(|(&image_id, entry)| {
                let live = self.viewport.cached_kitty_image(image_id);
                let stale = live.is_none_or(|img| img.generation != entry.generation);
                stale.then_some(image_id)
            })
            .collect();

        for id in stale_ids {
            if let Some(old) = self.kitty_gpu_cache.remove(&id)
                && old.uploaded
            {
                self.pending_drop_images.push(old.image);
            }
        }

        for placement in self.viewport.kitty_placements() {
            let Some(cached) = self.viewport.cached_kitty_image(placement.image_id) else {
                continue;
            };
            let already_current = self
                .kitty_gpu_cache
                .get(&cached.image_id)
                .is_some_and(|entry| entry.generation == cached.generation);
            if already_current {
                continue;
            }
            if let Some(render_image) = cached_kitty_to_render_image(cached)
                && let Some(old) = self.kitty_gpu_cache.insert(
                    cached.image_id,
                    CachedGpuImage {
                        generation: cached.generation,
                        image: render_image,
                        uploaded: false,
                    },
                )
                && old.uploaded
            {
                self.pending_drop_images.push(old.image);
            }
        }
    }

    fn mark_kitty_images_uploaded(&mut self, image_ids: &[u32]) {
        for image_id in image_ids {
            if let Some(entry) = self.kitty_gpu_cache.get_mut(image_id) {
                entry.uploaded = true;
            }
        }
    }

    fn prepare_paint(
        &mut self,
        bounds: Bounds<Pixels>,
        cell_size: Size<Pixels>,
        is_focused: bool,
        cx: &mut Context<Self>,
    ) -> PaintPreparation {
        self.last_bounds = Some(bounds);
        self.last_cell_size = cell_size;

        if is_focused && !self.was_focused {
            self.was_focused = true;
            cx.emit(TerminalCanvasEvent::Focused(self.pane_id));
        } else if !is_focused && self.was_focused {
            self.was_focused = false;
        }

        if let Some(measured) = compute_terminal_size(bounds, cell_size)
            && self.last_reported_size != Some(measured)
        {
            self.last_reported_size = Some(measured);
            cx.emit(TerminalCanvasEvent::Resize(measured));
        }

        self.sync_kitty_gpu_cache();
        let images_to_drop = core::mem::take(&mut self.pending_drop_images);

        PaintPreparation {
            focus_handle: self.focus_handle.clone(),
            images_to_drop,
        }
    }

    /// Where the canvas was last painted, in window coordinates; `None` before the first paint.
    #[must_use]
    pub fn painted_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_bounds
    }

    /// The row the cursor is on, across the canvas, in window coordinates; `None` before the
    /// first paint.
    #[must_use]
    pub fn cursor_line(&self) -> Option<Bounds<Pixels>> {
        let bounds = self.last_bounds?;
        let height = self.last_cell_size.height;
        let row = f32::from(self.viewport.cursor().row);
        let y = grid_origin(bounds).y + px(row * height.as_f32());
        Some(Bounds::new(
            point(bounds.origin.x, y),
            size(bounds.size.width, height),
        ))
    }

    fn point_to_grid(&self, position: Point<Pixels>) -> Option<GridPoint> {
        let bounds = self.last_bounds?;
        let cell_w = self.last_cell_size.width.as_f32();
        let cell_h = self.last_cell_size.height.as_f32();
        let pos_x = position.x.as_f32();
        let pos_y = position.y.as_f32();
        if !cell_w.is_finite()
            || !cell_h.is_finite()
            || !pos_x.is_finite()
            || !pos_y.is_finite()
            || cell_w < 1.0
            || cell_h < 1.0
        {
            return None;
        }

        let origin = grid_origin(bounds);
        let rel_x = (pos_x - origin.x.as_f32()).max(0.0);
        let rel_y = (pos_y - origin.y.as_f32()).max(0.0);
        if !rel_x.is_finite() || !rel_y.is_finite() {
            return None;
        }

        let max_col = self.viewport.cols().saturating_sub(1);
        let max_row = self.viewport.rows().saturating_sub(1);
        let col = ((rel_x / cell_w).floor() as u32).min(u32::from(max_col)) as u16;
        let row = ((rel_y / cell_h).floor() as u32).min(u32::from(max_row)) as u16;
        Some(GridPoint::new(row, col))
    }

    /// Maps `position` to an exact grid cell only when strictly inside the padded inner cell grid
    /// (returns `None` inside the canvas padding gutter or beyond rendered rows/columns).
    fn point_in_grid(&self, position: Point<Pixels>) -> Option<GridPoint> {
        let bounds = self.last_bounds?;
        let cell_w = self.last_cell_size.width.as_f32();
        let cell_h = self.last_cell_size.height.as_f32();
        let pos_x = position.x.as_f32();
        let pos_y = position.y.as_f32();
        if !cell_w.is_finite()
            || !cell_h.is_finite()
            || !pos_x.is_finite()
            || !pos_y.is_finite()
            || cell_w < 1.0
            || cell_h < 1.0
        {
            return None;
        }

        let inner = grid_bounds(bounds);
        let rel_x = pos_x - inner.origin.x.as_f32();
        let rel_y = pos_y - inner.origin.y.as_f32();
        if !rel_x.is_finite()
            || !rel_y.is_finite()
            || rel_x < 0.0
            || rel_y < 0.0
            || rel_x >= inner.size.width.as_f32()
            || rel_y >= inner.size.height.as_f32()
        {
            return None;
        }

        let col = (rel_x / cell_w).floor() as u32;
        let row = (rel_y / cell_h).floor() as u32;
        if col >= u32::from(self.viewport.cols()) || row >= u32::from(self.viewport.rows()) {
            return None;
        }
        Some(GridPoint::new(row as u16, col as u16))
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Defer to the OS input method during active IME composition or dead-key sequences
        // without encoding premature keystrokes or blocking propagation.
        if self.ime_marked_text.is_some() {
            return;
        }

        let key_lower = event.keystroke.key.to_ascii_lowercase();
        if is_bare_modifier_key(&key_lower) {
            return;
        }

        // Never swallow app-level Cmd/Super shortcuts (e.g. Cmd+T/W/D/K/F/B/C/V on macOS).
        if event.keystroke.modifiers.platform {
            return;
        }

        let input = map_key_down_to_vt(event, &key_lower);
        let encoded = match self.viewport.encode_key(&input) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::debug!(error = %err, "failed to encode terminal key event");
                Vec::new()
            }
        };

        let bytes = if !encoded.is_empty() {
            encoded
        } else if let Some(ch_str) = event.keystroke.key_char.as_deref()
            && !ch_str.is_empty()
            && !event.keystroke.modifiers.control
            && (!event.keystroke.modifiers.alt || event.prefer_character_input)
        {
            ch_str.as_bytes().to_vec()
        } else {
            Vec::new()
        };

        if !bytes.is_empty() {
            self.clear_selection_state();
            self.emit_input(bytes, cx);
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// Returns whether a press now is for the program: this pane was in use already, and the
    /// press did not bring the window to the front.
    fn take_focus(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let in_use = self.in_use(window);
        let activates = self.activated_by(event, window);
        let had_focus = self.focus_handle.is_focused(window);
        if !had_focus {
            window.focus(&self.focus_handle, cx);
            self.was_focused = true;
            cx.emit(TerminalCanvasEvent::Focused(self.pane_id));
        }
        in_use && !activates
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let for_program = self.take_focus(event, window, cx);

        self.dismiss_link_hover(cx);
        self.link_press = None;
        let opened = self.link_opened.take();

        if self.press_scroll_bar(event.position, cx) {
            cx.stop_propagation();
            return;
        }

        if std::mem::take(&mut self.all) {
            cx.notify();
        }

        // A modified click on a link that may be opened (never from the padding gutter) does not
        // start a selection. It opens on release, and only the link whose card is on screen, so
        // output that swaps the text just before the click opens nothing.
        if opens_links(event.modifiers)
            && let Some(link_pt) = self.point_in_grid(event.position)
            && let Some(link) = self.link_under(link_pt)
            && link.target.opens()
        {
            self.selection_dragging = false;
            if event.click_count > 1 && opened.as_ref() == Some(&link) {
                self.link_opened = opened;
            } else if self.link_card.as_ref().is_some_and(|(card, since)| {
                *card == link
                    && (!self.rewritten_under_pointer || since.elapsed() >= LINK_CARD_SETTLE)
            }) {
                self.link_press = Some(link);
            } else if self.hover_link(Some(link_pt), cx) {
                // Not opened: the card shows, or stays, for the next press.
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        if self.program_owns_mouse(event.modifiers) {
            self.press_program(event, for_program, cx);
            return;
        }

        let Some(grid_pt) = self.point_to_grid(event.position) else {
            return;
        };

        self.press_selection(grid_pt, event.click_count, event.modifiers);
        self.scrolling.pointer = event.position;
        cx.notify();
    }

    fn screen(&self) -> Screen<'_> {
        let rows = self.viewport.rows();
        Screen {
            first: self.viewport.scroll().map_or(0, |scroll| {
                i64::from(crate::scroll::first_row(scroll, rows))
            }),
            rows: self.viewport.grid_rows(),
        }
    }

    /// `Shift` extends what is selected; `Alt` (`Option`) starts a rectangle.
    fn press_selection(&mut self, at: GridPoint, clicks: usize, mods: Modifiers) {
        let screen = self.screen();
        let next = match clicks {
            0 | 1 => {
                let at = screen.point(at);
                if mods.shift
                    && let Some(mut held) = self.selection.clone().filter(|held| held.active)
                    && held.set(held.anchor, at, screen)
                {
                    Some(held)
                } else {
                    let mode = if mods.alt {
                        SelectionMode::Block
                    } else {
                        SelectionMode::Normal
                    };
                    HeldSelection::new(at, at, mode, screen)
                }
            }
            clicks => {
                let taken = if clicks == 2 {
                    TerminalSelection::word_at(&self.viewport, at)
                } else {
                    TerminalSelection::line_at(&self.viewport, at.row)
                };
                let span = taken.normalized();
                let mut held = HeldSelection::new(
                    screen.point(taken.anchor),
                    screen.point(taken.head),
                    taken.mode,
                    screen,
                );
                if let Some(held) = held.as_mut() {
                    held.active = true;
                    held.word = (clicks == 2).then(|| (screen.point(span.0), screen.point(span.1)));
                }
                held
            }
        };
        self.selection_dragging = next.is_some();
        self.selection = next;
    }

    /// Takes the selection being dragged to the cell nearest `position`. It stays as it is when
    /// rows between were never on screen, since their text is unknown.
    fn drag_selection(&mut self, position: Point<Pixels>) -> bool {
        let Some(grid_pt) = self.point_to_grid(position) else {
            return false;
        };
        let Some(mut held) = self.selection.take() else {
            return false;
        };
        let screen = self.screen();
        let at = screen.point(grid_pt);
        let (anchor, head) = match held.mode {
            SelectionMode::Normal | SelectionMode::Block => (held.anchor, at),
            SelectionMode::Word => {
                let (start, end) = TerminalSelection::word_at(&self.viewport, grid_pt).normalized();
                let word = held.word.unwrap_or((held.anchor, held.head));
                if screen.point(start) >= word.0 {
                    (word.0, screen.point(end))
                } else {
                    (word.1, screen.point(start))
                }
            }
            SelectionMode::Line => {
                let max_col = self.viewport.cols().saturating_sub(1);
                let down = at.row >= held.anchor.row;
                let cols = if down { (0, max_col) } else { (max_col, 0) };
                (
                    HistoryPoint {
                        row: held.anchor.row,
                        col: cols.0,
                    },
                    HistoryPoint {
                        row: at.row,
                        col: cols.1,
                    },
                )
            }
        };
        let before = (held.anchor, held.head, held.active);
        if held.set(anchor, head, screen) {
            held.active |= anchor != head;
        }
        let changed = before != (held.anchor, held.head, held.active);
        self.selection = Some(held);
        changed
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut dirty = false;
        self.hover_program(event, window, cx);

        let pointed = self
            .point_in_grid(event.position)
            .filter(|_| event.pressed_button.is_none());
        if self.hover_link(pointed, cx) {
            dirty = true;
        }

        dirty |= self.hover_scroll_bar(event.position);
        dirty |= self.drag_to(event.position, event.pressed_button, cx);

        if dirty {
            cx.notify();
        }
    }

    fn handle_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_drag(cx);
        if let Some(pressed) = self.link_press.take()
            && let Some(pt) = self.point_in_grid(event.position)
            && self.link_under(pt).as_ref() == Some(&pressed)
        {
            match &pressed.target {
                LinkTarget::Open(uri) => cx.emit(TerminalCanvasEvent::OpenHyperlink(uri.clone())),
                LinkTarget::File(shown) => {
                    if let Some(path) = path_at(&self.viewport, pt.row, pt.col) {
                        cx.emit(TerminalCanvasEvent::OpenPath {
                            path,
                            shown: shown.clone(),
                        });
                    }
                }
                LinkTarget::Refused(_) => {}
            }
            self.link_opened = Some(pressed);
            // The card comes back, so the next press needs no pointer move.
            if self.hover_link(Some(pt), cx) {
                cx.notify();
            }
        }
    }

    fn handle_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // macOS turns a wheel sideways while Shift is held. There it still means the history.
        let sideways = event.modifiers.shift && self.tracks_mouse();
        let rows = match event.delta {
            ScrollDelta::Lines(delta) if sideways && delta.y == 0.0 => delta.x,
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(mut delta) => {
                if sideways && delta.y == px(0.0) {
                    delta.y = delta.x;
                }
                let line_h = self.last_cell_size.height.as_f32();
                if !line_h.is_finite() || line_h < 1.0 {
                    return;
                }
                delta.y.as_f32() / line_h
            }
        };

        if event.touch_phase == TouchPhase::Started {
            self.scrolling.wheel = WheelRows::default();
        }
        let lines = self.scrolling.wheel.add(rows);
        if lines != 0 {
            self.dismiss_link_hover(cx);
            if self.program_owns_mouse(event.modifiers) {
                self.report_wheel(lines, event.position, event.modifiers, cx);
            } else {
                cx.emit(TerminalCanvasEvent::ScrollLines(lines));
            }
            cx.stop_propagation();
        }
    }

    fn ime_utf16_slice(marked: &str, range_utf16: Range<usize>) -> (Range<usize>, &str) {
        let total_utf16 = marked.encode_utf16().count();
        let clamped_start = range_utf16.start.min(total_utf16);
        let clamped_end = range_utf16.end.min(total_utf16).max(clamped_start);

        let (aligned_start, start_byte) = utf16_floor_boundary(marked, clamped_start);
        if clamped_start == clamped_end {
            return (aligned_start..aligned_start, "");
        }
        let (aligned_end, end_byte) = utf16_ceil_boundary(marked, clamped_end);
        match marked.get(start_byte..end_byte) {
            Some(slice) => (aligned_start..aligned_end, slice),
            None => (aligned_start..aligned_start, ""),
        }
    }
}

impl EntityInputHandler for TerminalCanvas {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let marked = self.ime_marked_text.as_deref()?;
        let (clamped, slice) = Self::ime_utf16_slice(marked, range_utf16);
        adjusted_range.replace(clamped);
        Some(slice.to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if let Some(marked) = self.ime_marked_text.as_deref() {
            let total = marked.encode_utf16().count();
            let range = self.ime_selected_utf16.clone().unwrap_or(total..total);
            let start = range.start.min(total);
            let end = range.end.min(total).max(start);
            return Some(UTF16Selection {
                range: start..end,
                reversed: false,
            });
        }
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.ime_marked_text
            .as_deref()
            .filter(|text| !text.is_empty())
            .map(|text| 0..text.encode_utf16().count())
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ime_marked_text = None;
        self.ime_selected_utf16 = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.paste_text(&text, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_marked_text = None;
        self.ime_selected_utf16 = None;
        if !text.is_empty() {
            self.link_hover = None;
            self.clear_selection_state();
            self.emit_input(text.as_bytes().to_vec(), cx);
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bounded = if new_text.len() > MAX_IME_MARKED_BYTES {
            let cut = new_text.floor_char_boundary(MAX_IME_MARKED_BYTES);
            new_text.get(..cut).unwrap_or("")
        } else {
            new_text
        };
        if bounded.is_empty() {
            self.ime_marked_text = None;
            self.ime_selected_utf16 = None;
        } else {
            // Accents are composed at the cursor, which is at the bottom.
            if self.viewport.scrolled_back() {
                self.request_scroll(ScrollTo::Bottom, cx);
            }
            let len_utf16 = bounded.encode_utf16().count();
            self.ime_marked_text = Some(bounded.to_owned());
            self.ime_selected_utf16 = Some(new_selected_range.map_or(len_utf16..len_utf16, |r| {
                let start = r.start.min(len_utf16);
                let end = r.end.min(len_utf16).max(start);
                start..end
            }));
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cell_w = self.last_cell_size.width;
        let cell_h = self.last_cell_size.height;
        let cursor = self.viewport.cursor();
        let cursor_col = if cursor.wide_tail {
            cursor.col.saturating_sub(1)
        } else {
            cursor.col
        };
        let origin = grid_origin(element_bounds);
        let x = origin.x + px(f32::from(cursor_col) * cell_w.as_f32());
        let y = origin.y + px(f32::from(cursor.row) * cell_h.as_f32());
        let width_cells = self
            .ime_marked_text
            .as_deref()
            .map_or(1usize, |s| s.chars().count().max(1));
        Some(Bounds::new(
            point(x, y),
            size(cell_w * (width_cells as f32), cell_h),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        true
    }
}

impl Render for TerminalCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        // A host that never bound it draws it where it is first shown.
        if self.window.is_none() {
            self.bind_window(window, cx);
        }
        if opens_links(window.modifiers())
            && let Some(hover) = self.link_hover.as_mut()
        {
            // With the modifier held the card does not wait: a press needs it on screen.
            hover.tooltip = true;
        }
        let tooltip = self.link_tooltip(window, cx);
        let jump = self.jump_to_bottom(cx);
        let previous = self.link_card.take();
        self.link_card = tooltip.as_ref().and(self.link_hover.as_ref()).map(|hover| {
            let since = previous
                .filter(|(link, _)| *link == hover.link)
                .map_or_else(Instant::now, |(_, since)| since);
            (hover.link.clone(), since)
        });
        div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(Self::handle_other_button_down),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(Self::handle_other_button_down),
            )
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|canvas, _, _, cx| {
                    canvas.link_press = None;
                    canvas.end_drag(cx);
                }),
            )
            .on_scroll(cx.listener(Self::handle_scroll))
            .child(TerminalGridElement::new(entity))
            .when_some(jump, |root, jump| root.child(jump))
            .when_some(tooltip, |root, tooltip| root.child(tooltip))
    }
}

/// Custom GPUI [`Element`] that renders a [`TerminalCanvas`] at 120Hz.
pub struct TerminalGridElement {
    canvas: Entity<TerminalCanvas>,
}

impl fmt::Debug for TerminalGridElement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalGridElement")
            .field("entity_id", &self.canvas.entity_id())
            .finish()
    }
}

impl TerminalGridElement {
    /// Creates a new grid renderer element for `canvas`.
    #[must_use]
    pub const fn new(canvas: Entity<TerminalCanvas>) -> Self {
        Self { canvas }
    }
}

/// Prepaint state carried between [`Element::prepaint`] and [`Element::paint`].
#[derive(Debug)]
pub struct TerminalGridPrepaintState {
    hitbox: Hitbox,
    /// The scroll bar's strip, when there is history to scroll.
    bar_hitbox: Option<Hitbox>,
    cell_size: Size<Pixels>,
    font_size: Pixels,
    font: Font,
    theme: TermothTheme,
}

#[derive(Clone, Copy)]
struct GridPaintMetrics {
    canvas_bounds: Bounds<Pixels>,
    grid_origin: Point<Pixels>,
    cell_w: Pixels,
    line_h: Pixels,
    font_size: Pixels,
}

struct PaintPreparation {
    focus_handle: FocusHandle,
    images_to_drop: Vec<Arc<RenderImage>>,
}

struct PaintedImageCall {
    image_id: u32,
    bounds: Bounds<Pixels>,
    image_bounds: Bounds<Pixels>,
    image: Arc<RenderImage>,
}

struct CursorPaintPlan {
    rect: Bounds<Pixels>,
    color: Hsla,
    hollow: bool,
    shape: VtCursorStyle,
    under_glyph: Option<(Point<Pixels>, ShapedLine)>,
}

struct ImePreeditPlan {
    backing_rect: Bounds<Pixels>,
    origin: Point<Pixels>,
    shaped: ShapedLine,
}

impl Element for TerminalGridElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalGridPrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let theme = cx
            .try_global::<TermothTheme>()
            .cloned()
            .unwrap_or_else(TermothTheme::dark);
        let bar_hitbox = scrolling::bar_hitbox(&self.canvas, bounds, window, cx);

        let font_size_f32 = self.canvas.read(cx).font_size;
        let font_size = px(font_size_f32);
        let base_mono = terminal_font(self.canvas.read(cx).font_family.clone(), FontWeight::NORMAL);
        let font_id = window.text_system().resolve_font(&base_mono);
        let cell_width = window
            .text_system()
            .advance(font_id, font_size, 'M')
            .map(|adv| adv.width)
            .ok()
            .filter(|w| w.as_f32().is_finite() && w.as_f32() >= 1.0)
            .unwrap_or_else(|| px((font_size_f32 * 0.6).max(1.0)));
        let line_height = px(terminal_line_height(font_size_f32));

        TerminalGridPrepaintState {
            hitbox,
            bar_hitbox,
            cell_size: size(cell_width, line_height),
            font_size,
            font: base_mono,
            theme,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let is_focused = self.canvas.read(cx).focus_handle.is_focused(window);
        let prep = self.canvas.update(cx, |canvas, cx| {
            canvas.prepare_paint(bounds, prepaint.cell_size, is_focused, cx)
        });

        for dropped in prep.images_to_drop {
            let _ = window.drop_image(dropped);
        }

        window.handle_input(
            &prep.focus_handle,
            ElementInputHandler::new(bounds, self.canvas.clone()),
            cx,
        );

        // A link stays hovered only while the pointer is on it with nothing in front. Unlike
        // `is_hovered`, this holds after typing, so that the modifier brings the card then too.
        let pointer = window.mouse_position();
        let over_canvas =
            prepaint.hitbox.should_handle_scroll(window) && pointer_in_window(window, cx);
        let hitbox = prepaint.hitbox.clone();
        let modifiers = window.modifiers();
        let (hovering, openable, program_owns) = self.canvas.update(cx, |canvas, cx| {
            canvas.hitbox = Some(hitbox);
            let stays = over_canvas
                && canvas.link_hover.as_ref().is_some_and(|hover| {
                    canvas
                        .point_in_grid(pointer)
                        .is_some_and(|pt| hover.link.contains(pt.row, pt.col))
                });
            if !stays && canvas.link_hover.take().is_some() {
                // A notify during paint is dropped; the tooltip leaves on the next frame.
                let id = cx.entity_id();
                window.defer(cx, move |_, cx| cx.notify(id));
            }
            let openable = canvas
                .link_hover
                .as_ref()
                .is_some_and(|hover| hover.link.target.opens());
            let program_owns = canvas.holds_button() || canvas.program_owns_mouse(modifiers);
            (canvas.link_hover.is_some(), openable, program_owns)
        });
        let pointer_style = if openable && opens_links(modifiers) {
            GpuiCursorStyle::PointingHand
        } else if program_owns {
            GpuiCursorStyle::Arrow
        } else {
            GpuiCursorStyle::IBeam
        };
        window.set_cursor_style(pointer_style, &prepaint.hitbox);
        if hovering {
            // The canvas hears no move once the pointer is elsewhere.
            let canvas = self.canvas.clone();
            let hitbox = prepaint.hitbox.clone();
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                if phase.bubble() && !hitbox.is_hovered(window) {
                    canvas.update(cx, TerminalCanvas::dismiss_link_hover);
                }
            });
            let canvas = self.canvas.clone();
            window.on_mouse_event(move |_: &MouseExitEvent, _, _, cx| {
                canvas.update(cx, TerminalCanvas::dismiss_link_hover);
            });
        }

        let metrics = GridPaintMetrics {
            canvas_bounds: bounds,
            grid_origin: grid_origin(bounds),
            cell_w: prepaint.cell_size.width,
            line_h: prepaint.cell_size.height,
            font_size: prepaint.font_size,
        };
        let theme = &prepaint.theme;
        let base_font = &prepaint.font;

        let mut painted_image_ids: Vec<u32> = Vec::new();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            // Pass 1: Background, rails, coalesced cell BGs, highlights, BelowBackground/BelowText
            // Kitty images, and line shaping under a single zero-copy read borrow of `TerminalCanvas`.
            let (shaped_lines, above_text_images, cursor_plan, ime_plan) = {
                let canvas = self.canvas.read(cx);
                let viewport = &canvas.viewport;
                let mut shaped_lines: Vec<(Point<Pixels>, ShapedLine)> = Vec::new();
                let mut above_text_images: Vec<PaintedImageCall> = Vec::new();

                // 1. Canvas root background (#121315 noite).
                window.paint_quad(fill(bounds, theme.colors.noite));

                // 2. Kitty images below cell backgrounds.
                paint_kitty_layer(
                    viewport.kitty_placements(),
                    &canvas.kitty_gpu_cache,
                    ImageLayer::BelowBackground,
                    metrics,
                    window,
                    &mut painted_image_ids,
                );

                // 3. Subtle 2px left-rail OSC 133 command block indicators (main screen only).
                if !viewport.alt_screen() {
                    paint_command_block_rails(viewport.command_blocks(), metrics, theme, window);
                }

                // 4. Coalesced cell backgrounds.
                paint_cell_backgrounds(viewport, metrics, theme, window);

                // 5. Search match highlights.
                paint_search_highlights(&canvas.search, viewport, metrics, theme, window);

                // 6. Active selection highlight (#4a7a40 soft tint).
                if canvas.all {
                    let last_col = viewport.cols().saturating_sub(1);
                    paint_selection_highlight(
                        (0..viewport.rows()).map(|row| (row, 0, last_col)),
                        metrics,
                        theme,
                        window,
                    );
                }
                if let Some(held) = &canvas.selection {
                    paint_selection_highlight(
                        held.highlight(canvas.screen(), viewport.cols()),
                        metrics,
                        theme,
                        window,
                    );
                }

                // Underline of the hovered link, on every row it covers.
                if let Some(hover) = &canvas.link_hover {
                    paint_link_underline(&hover.link, metrics, theme, window);
                }

                // 7. Kitty images below text.
                paint_kitty_layer(
                    viewport.kitty_placements(),
                    &canvas.kitty_gpu_cache,
                    ImageLayer::BelowText,
                    metrics,
                    window,
                    &mut painted_image_ids,
                );

                // 8. Shape visible monospace text runs (stripping any `\n` before GPUI shape_line).
                shape_visible_rows(
                    viewport,
                    base_font,
                    metrics,
                    theme,
                    window,
                    &mut shaped_lines,
                );

                // Collect AboveText Kitty images to paint right after shaped text lines.
                collect_kitty_layer(
                    viewport.kitty_placements(),
                    &canvas.kitty_gpu_cache,
                    ImageLayer::AboveText,
                    metrics,
                    &mut above_text_images,
                );

                // Prepare 4-state identity cursor plan (and shape underlying glyph for crisp block contrast).
                let cursor_plan = build_cursor_plan(
                    viewport,
                    canvas.pane_status,
                    is_focused,
                    base_font,
                    metrics,
                    theme,
                    window,
                );

                // Prepare IME preedit composition overlay plan.
                let ime_plan = canvas
                    .ime_marked_text
                    .as_deref()
                    .filter(|text| !text.is_empty() && viewport.cursor().in_viewport)
                    .and_then(|marked| {
                        build_ime_preedit_plan(
                            marked,
                            viewport.cursor(),
                            base_font,
                            metrics,
                            theme,
                            window,
                        )
                    });

                (shaped_lines, above_text_images, cursor_plan, ime_plan)
            };

            // Pass 2: Paint shaped text lines (`cx` is now released from entity read borrow).
            for (origin, shaped) in &shaped_lines {
                let _ = shaped.paint(*origin, metrics.line_h, TextAlign::Left, None, window, cx);
            }

            // 9. Paint Kitty images above text.
            for call in above_text_images {
                if window
                    .paint_image(
                        call.bounds,
                        call.image_bounds,
                        Corners::default(),
                        call.image,
                        0,
                        false,
                    )
                    .is_ok()
                {
                    painted_image_ids.push(call.image_id);
                }
            }

            // 10. Paint 4-state Termoth identity cursor.
            if let Some(plan) = cursor_plan {
                paint_cursor_plan(&plan, metrics.line_h, window, cx);
            }

            // 11. Paint opaque IME preedit overlay with warm-gold composition underline.
            if let Some(ime) = ime_plan {
                window.paint_quad(quad(
                    ime.backing_rect,
                    Corners::all(px(2.0)),
                    theme.colors.grafite,
                    Edges::all(px(1.0)),
                    theme.colors.linha,
                    BorderStyle::Solid,
                ));
                let _ = ime.shaped.paint(
                    ime.origin,
                    metrics.line_h,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        });

        scrolling::paint_scroll_bar(&self.canvas, bounds, prepaint, over_canvas, window, cx);

        if !painted_image_ids.is_empty() {
            self.canvas.update(cx, |canvas, _cx| {
                canvas.mark_kitty_images_uploaded(&painted_image_ids);
            });
        }
    }
}

fn compute_terminal_size(bounds: Bounds<Pixels>, cell_size: Size<Pixels>) -> Option<TerminalSize> {
    let cell_w = cell_size.width.as_f32();
    let cell_h = cell_size.height.as_f32();
    let raw_w = bounds.size.width.as_f32();
    let raw_h = bounds.size.height.as_f32();
    if !cell_w.is_finite()
        || !cell_h.is_finite()
        || !raw_w.is_finite()
        || !raw_h.is_finite()
        || cell_w < 1.0
        || cell_h < 1.0
    {
        return None;
    }

    let available = grid_size(bounds);
    let grid_w = available.width.as_f32();
    let grid_h = available.height.as_f32();
    if !grid_w.is_finite() || !grid_h.is_finite() || grid_w < cell_w || grid_h < cell_h {
        return None;
    }

    let cols = ((grid_w / cell_w).floor() as u32).clamp(1, u32::from(MAX_VIEWPORT_COLS)) as u16;
    let rows = ((grid_h / cell_h).floor() as u32).clamp(1, u32::from(MAX_VIEWPORT_ROWS)) as u16;
    let pixel_width = (f32::from(cols) * cell_w)
        .round()
        .clamp(f32::from(cols), f32::from(u16::MAX)) as u16;
    let pixel_height = (f32::from(rows) * cell_h)
        .round()
        .clamp(f32::from(rows), f32::from(u16::MAX)) as u16;

    Some(TerminalSize {
        cols,
        rows,
        pixel_width,
        pixel_height,
    })
}

fn cached_kitty_to_render_image(cached: &CachedKittyImage) -> Option<Arc<RenderImage>> {
    let expected = usize::try_from(cached.width)
        .ok()?
        .checked_mul(usize::try_from(cached.height).ok()?)?
        .checked_mul(4)?;
    if expected == 0 || cached.rgba_pixels.len() != expected {
        return None;
    }

    // GPUI RenderImage expects BGRA pixel layout rather than RGBA.
    let mut bgra = cached.rgba_pixels.clone();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }

    let buffer = image::RgbaImage::from_raw(cached.width, cached.height, bgra)?;
    let frame = image::Frame::new(buffer);
    Some(Arc::new(RenderImage::new(smallvec![frame])))
}

fn compute_kitty_call(
    placement: &KittyPlacement,
    cache: &BTreeMap<u32, CachedGpuImage>,
    metrics: GridPaintMetrics,
) -> Option<PaintedImageCall> {
    let entry = cache.get(&placement.image_id)?;
    let image = &entry.image;
    let dest_x = metrics.grid_origin.x
        + px(placement.viewport_col as f32 * metrics.cell_w.as_f32()
            + placement.cell_offset_x as f32);
    let dest_y = metrics.grid_origin.y
        + px(placement.viewport_row as f32 * metrics.line_h.as_f32()
            + placement.cell_offset_y as f32);

    let img_size = image.size(0);
    let img_w = img_size.width.0.max(0) as u32;
    let img_h = img_size.height.0.max(0) as u32;

    let (dest_w, dest_h) = if placement.grid_cols > 0 && placement.grid_rows > 0 {
        (
            px(placement.grid_cols as f32 * metrics.cell_w.as_f32()),
            px(placement.grid_rows as f32 * metrics.line_h.as_f32()),
        )
    } else if placement.pixel_width > 0 && placement.pixel_height > 0 {
        (
            px(placement.pixel_width as f32),
            px(placement.pixel_height as f32),
        )
    } else {
        (px(img_w as f32), px(img_h as f32))
    };

    let dest_x_f = dest_x.as_f32();
    let dest_y_f = dest_y.as_f32();
    let dest_w_f = dest_w.as_f32();
    let dest_h_f = dest_h.as_f32();
    if !dest_x_f.is_finite()
        || !dest_y_f.is_finite()
        || !dest_w_f.is_finite()
        || !dest_h_f.is_finite()
        || dest_w_f <= 0.0
        || dest_h_f <= 0.0
    {
        return None;
    }

    let dest_bounds = Bounds::new(point(dest_x, dest_y), size(dest_w, dest_h));
    let clip_bounds = dest_bounds.intersect(&grid_bounds(metrics.canvas_bounds));
    if clip_bounds.size.width <= Pixels::ZERO || clip_bounds.size.height <= Pixels::ZERO {
        return None;
    }

    let image_bounds = if placement.source_width > 0
        && placement.source_height > 0
        && img_w > 0
        && img_h > 0
        && (placement.source_x > 0
            || placement.source_y > 0
            || placement.source_width < img_w
            || placement.source_height < img_h)
    {
        let scale_x = dest_w_f / placement.source_width as f32;
        let scale_y = dest_h_f / placement.source_height as f32;
        if !scale_x.is_finite() || !scale_y.is_finite() {
            return None;
        }
        Bounds::new(
            point(
                dest_x - px(placement.source_x as f32 * scale_x),
                dest_y - px(placement.source_y as f32 * scale_y),
            ),
            size(px(img_w as f32 * scale_x), px(img_h as f32 * scale_y)),
        )
    } else {
        dest_bounds
    };

    Some(PaintedImageCall {
        image_id: placement.image_id,
        bounds: clip_bounds,
        image_bounds,
        image: Arc::clone(image),
    })
}

fn paint_kitty_layer(
    placements: &[KittyPlacement],
    cache: &BTreeMap<u32, CachedGpuImage>,
    layer: ImageLayer,
    metrics: GridPaintMetrics,
    window: &mut Window,
    painted_image_ids: &mut Vec<u32>,
) {
    for placement in placements {
        if placement.layer != layer {
            continue;
        }
        if let Some(call) = compute_kitty_call(placement, cache, metrics)
            && window
                .paint_image(
                    call.bounds,
                    call.image_bounds,
                    Corners::default(),
                    call.image,
                    0,
                    false,
                )
                .is_ok()
        {
            painted_image_ids.push(call.image_id);
        }
    }
}

fn collect_kitty_layer(
    placements: &[KittyPlacement],
    cache: &BTreeMap<u32, CachedGpuImage>,
    layer: ImageLayer,
    metrics: GridPaintMetrics,
    out: &mut Vec<PaintedImageCall>,
) {
    for placement in placements {
        if placement.layer != layer {
            continue;
        }
        if let Some(call) = compute_kitty_call(placement, cache, metrics) {
            out.push(call);
        }
    }
}

fn paint_command_block_rails(
    blocks: &[CommandBlockMarker],
    metrics: GridPaintMetrics,
    theme: &TermothTheme,
    window: &mut Window,
) {
    let rail_w = theme.geometry.command_block_rail;
    let rail_x = metrics.canvas_bounds.origin.x + px(RAIL_LEFT_INSET);

    for block in blocks {
        // Without a known result, as while it runs, a command has no colour of its own.
        let color = match block.exit_code {
            Some(0) => theme.colors.asa,
            Some(_) => theme.colors.erro,
            None => theme.colors.linha,
        };

        let span_rows = block
            .end_row
            .saturating_sub(block.start_row)
            .saturating_add(1);
        let y = metrics.grid_origin.y
            + px(f32::from(block.start_row) * metrics.line_h.as_f32())
            + px(2.0);
        let h = px((f32::from(span_rows) * metrics.line_h.as_f32() - 4.0).max(2.0));
        let rail_bounds = Bounds::new(point(rail_x, y), size(rail_w, h));
        window.paint_quad(fill(rail_bounds, color));
    }
}

fn resolve_cell_colors(style: CellStyle, theme: &TermothTheme) -> (Hsla, Option<Hsla>) {
    let base_fg = style.fg.map(rgb_to_hsla).unwrap_or(theme.colors.texto);
    let base_bg = style.bg.map(rgb_to_hsla);

    let (mut fg, bg) = if style.inverse {
        (base_bg.unwrap_or(theme.colors.noite), Some(base_fg))
    } else {
        (base_fg, base_bg)
    };

    if style.faint {
        fg = fg.alpha(fg.a * 0.55);
    }
    if style.invisible {
        fg = fg.alpha(0.0);
    }
    (fg, bg)
}

fn paint_cell_backgrounds(
    viewport: &TerminalViewport,
    metrics: GridPaintMetrics,
    theme: &TermothTheme,
    window: &mut Window,
) {
    let cell_w_f = metrics.cell_w.as_f32();
    let line_h_f = metrics.line_h.as_f32();

    for (row_idx, row) in viewport.grid_rows().iter().enumerate() {
        let Ok(row_u16) = u16::try_from(row_idx) else {
            break;
        };
        let row_y = metrics.grid_origin.y + px(f32::from(row_u16) * line_h_f);
        let mut active_bg: Option<(u16, u16, Hsla)> = None;

        for run in &row.runs {
            let span = run.cell_span;
            if span == 0 {
                continue;
            }
            let (_, bg) = resolve_cell_colors(run.style, theme);
            let run_start = run.start_col;
            let run_end = run_start.saturating_add(span);

            match (active_bg, bg) {
                (Some((s, e, color)), Some(next_color))
                    if e == run_start && color == next_color =>
                {
                    active_bg = Some((s, run_end, color));
                }
                (Some((s, e, color)), next_bg) => {
                    let rect = Bounds::new(
                        point(metrics.grid_origin.x + px(f32::from(s) * cell_w_f), row_y),
                        size(
                            px(f32::from(e.saturating_sub(s)) * cell_w_f),
                            metrics.line_h,
                        ),
                    );
                    window.paint_quad(fill(rect, color));
                    active_bg = next_bg.map(|c| (run_start, run_end, c));
                }
                (None, Some(next_color)) => {
                    active_bg = Some((run_start, run_end, next_color));
                }
                (None, None) => {}
            }
        }

        if let Some((s, e, color)) = active_bg {
            let rect = Bounds::new(
                point(metrics.grid_origin.x + px(f32::from(s) * cell_w_f), row_y),
                size(
                    px(f32::from(e.saturating_sub(s)) * cell_w_f),
                    metrics.line_h,
                ),
            );
            window.paint_quad(fill(rect, color));
        }
    }
}

fn paint_search_highlights(
    search: &ViewportSearch,
    viewport: &TerminalViewport,
    metrics: GridPaintMetrics,
    theme: &TermothTheme,
    window: &mut Window,
) {
    if search.query().is_empty() {
        return;
    }
    let cell_w_f = metrics.cell_w.as_f32();
    let line_h_f = metrics.line_h.as_f32();

    for (m, chosen) in search.highlights(viewport) {
        if m.row >= viewport.rows() || m.col_end <= m.col_start {
            continue;
        }
        let rect = Bounds::new(
            point(
                metrics.grid_origin.x + px(f32::from(m.col_start) * cell_w_f),
                metrics.grid_origin.y + px(f32::from(m.row) * line_h_f),
            ),
            size(
                px(f32::from(m.col_end.saturating_sub(m.col_start)) * cell_w_f),
                metrics.line_h,
            ),
        );
        if chosen {
            window.paint_quad(quad(
                rect,
                Corners::all(px(2.0)),
                theme.colors.cursor.alpha(0.30),
                Edges::all(px(1.0)),
                theme.colors.cursor.alpha(0.75),
                BorderStyle::Solid,
            ));
        } else {
            window.paint_quad(fill(rect, theme.colors.cursor.alpha(0.14)));
        }
    }
}

fn paint_selection_highlight(
    spans: impl Iterator<Item = (u16, u16, u16)>,
    metrics: GridPaintMetrics,
    theme: &TermothTheme,
    window: &mut Window,
) {
    let tint = theme.colors.dobra.alpha(0.38);
    let cell_w_f = metrics.cell_w.as_f32();
    let line_h_f = metrics.line_h.as_f32();

    for (row, col_lo, col_hi) in spans {
        let span_cols = col_hi.saturating_sub(col_lo).saturating_add(1);
        let rect = Bounds::new(
            point(
                metrics.grid_origin.x + px(f32::from(col_lo) * cell_w_f),
                metrics.grid_origin.y + px(f32::from(row) * line_h_f),
            ),
            size(px(f32::from(span_cols) * cell_w_f), metrics.line_h),
        );
        window.paint_quad(fill(rect, tint));
    }
}

fn paint_link_underline(
    link: &ViewportLink,
    metrics: GridPaintMetrics,
    theme: &TermothTheme,
    window: &mut Window,
) {
    let color = match link.target {
        LinkTarget::Open(_) | LinkTarget::File(_) => theme.colors.asa,
        LinkTarget::Refused(_) => theme.colors.apagado,
    };
    let cell_w = metrics.cell_w.as_f32();
    let line_h = metrics.line_h.as_f32();
    for span in &link.spans {
        let rect = Bounds::new(
            point(
                metrics.grid_origin.x + px(f32::from(span.col_start) * cell_w),
                metrics.grid_origin.y + px((f32::from(span.row) + 1.0) * line_h - 2.0),
            ),
            size(
                px(f32::from(span.col_end.saturating_sub(span.col_start)) * cell_w),
                px(1.0),
            ),
        );
        window.paint_quad(fill(rect, color));
    }
}

fn shape_visible_rows(
    viewport: &TerminalViewport,
    base_font: &Font,
    metrics: GridPaintMetrics,
    theme: &TermothTheme,
    window: &mut Window,
    out: &mut Vec<(Point<Pixels>, ShapedLine)>,
) {
    let cell_w_f = metrics.cell_w.as_f32();
    let line_h_f = metrics.line_h.as_f32();

    for (row_idx, row) in viewport.grid_rows().iter().enumerate() {
        let Ok(row_u16) = u16::try_from(row_idx) else {
            break;
        };
        if row.runs.is_empty() {
            continue;
        }
        let has_drawable = row.runs.iter().any(|run| {
            run.text.bytes().any(|b| b != b' ')
                || run.style.underline != VtUnderlineStyle::None
                || run.style.strikethrough
                || run.style.overline
        });
        if !has_drawable {
            continue;
        }

        let row_y = metrics.grid_origin.y + px(f32::from(row_u16) * line_h_f);
        let mut seg_start_col: Option<u16> = None;
        let mut seg_end_col: u16 = 0;
        let mut seg_text = String::new();
        let mut seg_runs: Vec<TextRun> = Vec::new();
        let mut seg_cells: Vec<columns::Cell> = Vec::new();

        for run in &row.runs {
            if run.text.is_empty() {
                continue;
            }
            let (fg, _) = resolve_cell_colors(run.style, theme);

            if run.style.overline && run.cell_span > 0 {
                let overline_rect = Bounds::new(
                    point(
                        metrics.grid_origin.x + px(f32::from(run.start_col) * cell_w_f),
                        row_y,
                    ),
                    size(px(f32::from(run.cell_span) * cell_w_f), px(1.0)),
                );
                window.paint_quad(fill(overline_rect, fg));
            }

            if seg_start_col.is_some() && run.start_col != seg_end_col {
                flush_shaped_segment(
                    &mut seg_text,
                    &mut seg_runs,
                    &mut seg_cells,
                    row_y,
                    metrics,
                    window,
                    out,
                );
                seg_start_col = None;
            }

            if seg_start_col.is_none() {
                seg_start_col = Some(run.start_col);
                seg_end_col = run.start_col;
            }

            let sanitized_text = strip_newlines_for_gpui(&run.text);
            if sanitized_text.is_empty() {
                continue;
            }

            let mut font = base_font.clone();
            if run.style.bold {
                font.weight = FontWeight::BOLD;
            }
            if run.style.italic {
                font.style = FontStyle::Italic;
            }

            let underline =
                (run.style.underline != VtUnderlineStyle::None).then(|| GpuiUnderlineStyle {
                    thickness: px(1.0),
                    color: Some(run.style.underline_color.map(rgb_to_hsla).unwrap_or(fg)),
                    wavy: matches!(run.style.underline, VtUnderlineStyle::Curly),
                });

            let strikethrough = run.style.strikethrough.then(|| StrikethroughStyle {
                thickness: px(1.0),
                color: Some(fg),
            });

            columns::push_cells(run, seg_text.len(), &mut seg_cells);
            seg_text.push_str(&sanitized_text);
            seg_runs.push(TextRun {
                len: sanitized_text.len(),
                font,
                color: fg,
                background_color: None,
                underline,
                strikethrough,
            });
            seg_end_col = run.start_col.saturating_add(run.cell_span);
        }

        flush_shaped_segment(
            &mut seg_text,
            &mut seg_runs,
            &mut seg_cells,
            row_y,
            metrics,
            window,
            out,
        );
    }
}

fn flush_shaped_segment(
    seg_text: &mut String,
    seg_runs: &mut Vec<TextRun>,
    seg_cells: &mut Vec<columns::Cell>,
    row_y: Pixels,
    metrics: GridPaintMetrics,
    window: &Window,
    out: &mut Vec<(Point<Pixels>, ShapedLine)>,
) {
    if !seg_text.is_empty()
        && !seg_runs.is_empty()
        && let Some((col, shaped)) = columns::shape_on_grid(
            SharedString::from(core::mem::take(seg_text)),
            seg_runs,
            seg_cells,
            metrics.font_size,
            metrics.cell_w,
            window,
        )
    {
        let x = metrics.grid_origin.x + px(f32::from(col) * metrics.cell_w.as_f32());
        out.push((point(x, row_y), shaped));
    }
    seg_text.clear();
    seg_runs.clear();
    seg_cells.clear();
}

fn build_cursor_plan(
    viewport: &TerminalViewport,
    pane_status: PaneStatus,
    is_focused: bool,
    base_font: &Font,
    metrics: GridPaintMetrics,
    theme: &TermothTheme,
    window: &Window,
) -> Option<CursorPaintPlan> {
    let cursor = viewport.cursor();
    if !cursor.visible || !cursor.in_viewport {
        return None;
    }

    let cursor_state = pane_status_to_cursor_state(pane_status);
    let presentation = theme.cursor_presentation(cursor_state);
    let anchor_col = if cursor.wide_tail {
        cursor.col.saturating_sub(1)
    } else {
        cursor.col
    };
    let cell_glyph = cell_char_at(viewport, cursor.row, anchor_col);
    let is_wide_cursor = cursor.wide_tail
        || cell_glyph
            .as_ref()
            .is_some_and(|(_, cell_width, _)| *cell_width >= 2);
    let x = metrics.grid_origin.x + px(f32::from(anchor_col) * metrics.cell_w.as_f32());
    let y = metrics.grid_origin.y + px(f32::from(cursor.row) * metrics.line_h.as_f32());
    let width = if is_wide_cursor {
        metrics.cell_w * 2.0
    } else {
        metrics.cell_w
    };
    let rect = Bounds::new(point(x, y), size(width, metrics.line_h));
    let hollow = !is_focused || cursor.shape == VtCursorStyle::BlockHollow;

    let under_glyph = if !hollow && cursor.shape == VtCursorStyle::Block {
        cell_glyph.map(|(glyph_str, _, run)| {
            let mut font = base_font.clone();
            if run.style.bold {
                font.weight = FontWeight::BOLD;
            }
            if run.style.italic {
                font.style = FontStyle::Italic;
            }
            let text_run = TextRun {
                len: glyph_str.len(),
                font,
                color: theme.colors.noite,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                SharedString::from(glyph_str),
                metrics.font_size,
                &[text_run],
                None,
            );
            (point(x, y), shaped)
        })
    } else {
        None
    };

    Some(CursorPaintPlan {
        rect,
        color: presentation.color,
        hollow,
        shape: cursor.shape,
        under_glyph,
    })
}

fn paint_cursor_plan(plan: &CursorPaintPlan, line_h: Pixels, window: &mut Window, cx: &mut App) {
    if plan.hollow {
        window.paint_quad(quad(
            plan.rect,
            Corners::all(px(1.0)),
            transparent_black(),
            Edges::all(px(1.5)),
            plan.color,
            BorderStyle::Solid,
        ));
        return;
    }

    match plan.shape {
        VtCursorStyle::Block => {
            window.paint_quad(quad(
                plan.rect,
                Corners::all(px(1.0)),
                plan.color,
                Edges::default(),
                transparent_black(),
                BorderStyle::Solid,
            ));
            if let Some((origin, shaped)) = &plan.under_glyph {
                let _ = shaped.paint(*origin, line_h, TextAlign::Left, None, window, cx);
            }
        }
        VtCursorStyle::Bar => {
            let bar = Bounds::new(plan.rect.origin, size(px(2.0), plan.rect.size.height));
            window.paint_quad(fill(bar, plan.color));
        }
        VtCursorStyle::Underline => {
            let under = Bounds::new(
                point(
                    plan.rect.origin.x,
                    plan.rect.origin.y + plan.rect.size.height - px(2.0),
                ),
                size(plan.rect.size.width, px(2.0)),
            );
            window.paint_quad(fill(under, plan.color));
        }
        VtCursorStyle::BlockHollow => {
            window.paint_quad(quad(
                plan.rect,
                Corners::all(px(1.0)),
                transparent_black(),
                Edges::all(px(1.5)),
                plan.color,
                BorderStyle::Solid,
            ));
        }
    }
}

fn build_ime_preedit_plan(
    marked: &str,
    cursor: crate::viewport::ViewportCursor,
    base_font: &Font,
    metrics: GridPaintMetrics,
    theme: &TermothTheme,
    window: &Window,
) -> Option<ImePreeditPlan> {
    let clean = strip_newlines_for_gpui(marked);
    if clean.is_empty() {
        return None;
    }
    let cursor_col = if cursor.wide_tail {
        cursor.col.saturating_sub(1)
    } else {
        cursor.col
    };
    let x = metrics.grid_origin.x + px(f32::from(cursor_col) * metrics.cell_w.as_f32());
    let y = metrics.grid_origin.y + px(f32::from(cursor.row) * metrics.line_h.as_f32());

    let run = TextRun {
        len: clean.len(),
        font: base_font.clone(),
        color: theme.colors.papel,
        background_color: None,
        underline: Some(GpuiUnderlineStyle {
            thickness: px(1.5),
            color: Some(theme.colors.cursor),
            wavy: false,
        }),
        strikethrough: None,
    };
    let shaped =
        window
            .text_system()
            .shape_line(SharedString::from(clean), metrics.font_size, &[run], None);
    let width = shaped.width.max(metrics.cell_w) + px(4.0);
    let backing_rect = Bounds::new(point(x - px(2.0), y), size(width, metrics.line_h));

    Some(ImePreeditPlan {
        backing_rect,
        origin: point(x, y),
        shaped,
    })
}

fn cell_char_at(
    viewport: &TerminalViewport,
    row: u16,
    col: u16,
) -> Option<(String, u16, &CellRun)> {
    let vp_row = viewport.row(row)?;
    for run in &vp_row.runs {
        let run_end = run.start_col.saturating_add(run.cell_span);
        if col < run.start_col || col >= run_end {
            continue;
        }

        let mut found = None;
        walk_cells(run, |cell| {
            if col >= cell.col && col < cell.col.saturating_add(cell.width) {
                found = Some(cell);
            }
        });
        if let Some(cell) = found
            && !cell.text.starts_with([' ', '\n', '\r'])
        {
            let text = cell
                .text
                .chars()
                .filter(|ch| !matches!(ch, '\n' | '\r'))
                .take(1 + MAX_COMBINING_MARKS_PER_CELL)
                .collect();
            let room = viewport.cols().saturating_sub(cell.col);
            return Some((text, cell.width.min(room).max(1), run));
        }
    }
    None
}

fn pane_status_to_cursor_state(status: PaneStatus) -> CursorState {
    match status {
        PaneStatus::Working => CursorState::Working,
        PaneStatus::NeedsYou => CursorState::NeedsYou,
        // -1: no exit code, so there is no failure to show.
        PaneStatus::Idle | PaneStatus::Exited { code: 0 | -1 } => CursorState::Idle,
        PaneStatus::Stuck | PaneStatus::Exited { .. } => CursorState::Stuck,
    }
}

fn strip_newlines_for_gpui(text: &str) -> String {
    if !text.contains('\n') && !text.contains('\r') {
        return text.to_owned();
    }
    text.chars()
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .collect()
}

fn utf16_floor_boundary(text: &str, target_utf16: usize) -> (usize, usize) {
    let mut utf16_count = 0usize;
    let mut utf8_offset = 0usize;
    for ch in text.chars() {
        let next_utf16 = utf16_count.saturating_add(ch.len_utf16());
        if next_utf16 > target_utf16 {
            break;
        }
        utf16_count = next_utf16;
        utf8_offset = utf8_offset.saturating_add(ch.len_utf8());
    }
    (utf16_count, utf8_offset)
}

fn utf16_ceil_boundary(text: &str, target_utf16: usize) -> (usize, usize) {
    let mut utf16_count = 0usize;
    let mut utf8_offset = 0usize;
    for ch in text.chars() {
        if utf16_count >= target_utf16 {
            break;
        }
        utf16_count = utf16_count.saturating_add(ch.len_utf16());
        utf8_offset = utf8_offset.saturating_add(ch.len_utf8());
    }
    (utf16_count, utf8_offset)
}

fn is_bare_modifier_key(key_lower: &str) -> bool {
    matches!(
        key_lower,
        "shift" | "control" | "alt" | "platform" | "function" | "capslock" | "numlock"
    )
}

fn map_key_down_to_vt<'a>(event: &'a KeyDownEvent, key_lower: &str) -> KeyEventInput<'a> {
    let action = if event.is_held {
        KeyAction::Repeat
    } else {
        KeyAction::Press
    };

    let m = &event.keystroke.modifiers;
    let mut mods = KeyMods::NONE;
    if m.shift || key_lower == "backtab" {
        mods = mods.union(KeyMods::SHIFT);
    }
    if m.control {
        mods = mods.union(KeyMods::CTRL);
    }
    if m.alt {
        mods = mods.union(KeyMods::ALT);
    }
    if m.platform {
        mods = mods.union(KeyMods::SUPER);
    }

    let key = map_key_code(key_lower);
    let unshifted_codepoint = match key_lower {
        "space" => Some(' '),
        _ => {
            let mut chars = key_lower.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => Some(ch),
                _ => None,
            }
        }
    };

    let is_named_non_text = matches!(
        key,
        KeyCode::ENTER
            | KeyCode::ESCAPE
            | KeyCode::BACKSPACE
            | KeyCode::TAB
            | KeyCode::ARROW_UP
            | KeyCode::ARROW_DOWN
            | KeyCode::ARROW_LEFT
            | KeyCode::ARROW_RIGHT
            | KeyCode::HOME
            | KeyCode::END
            | KeyCode::PAGE_UP
            | KeyCode::PAGE_DOWN
            | KeyCode::INSERT
            | KeyCode::DELETE
            | KeyCode::F1
            | KeyCode::F2
            | KeyCode::F3
            | KeyCode::F4
            | KeyCode::F5
            | KeyCode::F6
            | KeyCode::F7
            | KeyCode::F8
            | KeyCode::F9
            | KeyCode::F10
            | KeyCode::F11
            | KeyCode::F12
    );

    let (utf8, consumed_mods) = if is_named_non_text || m.control {
        (None, KeyMods::NONE)
    } else if event.prefer_character_input {
        let text = event
            .keystroke
            .key_char
            .as_deref()
            .filter(|s| !s.is_empty());
        (text, if text.is_some() { mods } else { KeyMods::NONE })
    } else if m.alt {
        (None, KeyMods::NONE)
    } else {
        let text = event
            .keystroke
            .key_char
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| (key == KeyCode::SPACE).then_some(" "));
        let consumed = if m.shift && text.is_some() {
            KeyMods::SHIFT
        } else {
            KeyMods::NONE
        };
        (text, consumed)
    };

    KeyEventInput {
        action,
        key,
        mods,
        consumed_mods,
        composing: false,
        utf8,
        unshifted_codepoint,
    }
}

fn map_key_code(key_lower: &str) -> KeyCode {
    match key_lower {
        "a" => KeyCode::A,
        "b" => KeyCode::B,
        "c" => KeyCode::C,
        "d" => KeyCode::D,
        "e" => KeyCode::E,
        "f" => KeyCode::F,
        "g" => KeyCode::G,
        "h" => KeyCode::H,
        "i" => KeyCode::I,
        "j" => KeyCode::J,
        "k" => KeyCode::K,
        "l" => KeyCode::L,
        "m" => KeyCode::M,
        "n" => KeyCode::N,
        "o" => KeyCode::O,
        "p" => KeyCode::P,
        "q" => KeyCode::Q,
        "r" => KeyCode::R,
        "s" => KeyCode::S,
        "t" => KeyCode::T,
        "u" => KeyCode::U,
        "v" => KeyCode::V,
        "w" => KeyCode::W,
        "x" => KeyCode::X,
        "y" => KeyCode::Y,
        "z" => KeyCode::Z,
        "enter" | "return" => KeyCode::ENTER,
        "escape" | "esc" => KeyCode::ESCAPE,
        "backspace" => KeyCode::BACKSPACE,
        "tab" | "backtab" => KeyCode::TAB,
        "space" | " " => KeyCode::SPACE,
        "up" | "arrowup" => KeyCode::ARROW_UP,
        "down" | "arrowdown" => KeyCode::ARROW_DOWN,
        "left" | "arrowleft" => KeyCode::ARROW_LEFT,
        "right" | "arrowright" => KeyCode::ARROW_RIGHT,
        "home" => KeyCode::HOME,
        "end" => KeyCode::END,
        "pageup" => KeyCode::PAGE_UP,
        "pagedown" => KeyCode::PAGE_DOWN,
        "insert" => KeyCode::INSERT,
        "delete" => KeyCode::DELETE,
        "f1" => KeyCode::F1,
        "f2" => KeyCode::F2,
        "f3" => KeyCode::F3,
        "f4" => KeyCode::F4,
        "f5" => KeyCode::F5,
        "f6" => KeyCode::F6,
        "f7" => KeyCode::F7,
        "f8" => KeyCode::F8,
        "f9" => KeyCode::F9,
        "f10" => KeyCode::F10,
        "f11" => KeyCode::F11,
        "f12" => KeyCode::F12,
        _ => KeyCode::UNIDENTIFIED,
    }
}

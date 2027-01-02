pub mod accordion;
pub mod agent_header;
pub mod agent_view;
pub mod ask_decision;
pub mod ask_dismiss;
pub mod asks_hub;
pub mod card_preview;
pub mod click_sequence;
pub mod context_menu;
pub mod daemon_restart;
pub mod drag_preview;
pub mod exact_command;
pub mod find_bar;
pub mod footer;
pub mod hook_inspector;
pub mod monitor_modal;
pub mod mthop_notice;
pub mod notice_panel;
pub mod palette;
pub mod panel_resize;
pub mod peer_actions;
pub mod quota;
pub mod resume_header;
pub mod scroll_hint;
pub mod segmented;
pub mod settings;
pub(crate) mod side_menu;
pub mod sidebar;
pub mod split_view;
pub mod steady_press;
pub(crate) mod tab_row;
pub mod titlebar;
pub(crate) mod tool_input;
pub mod update_pill;
pub mod window_drag;

use std::cmp::Reverse;
use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyView, App, AppContext as _, BoxShadow, Context, Div, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, Render, Rgba, SharedString, Stateful, Styled,
    Window, div, prelude::FluentBuilder as _, px,
};
use termoth_protocol::{PaneId, PaneStatus};
use termoth_redact::{Redactor, sha256_prefix4};
use termoth_theme::{CursorState, WorkspaceColor};
use termoth_ui::layout::{MAX_WORKSPACE_NAME_CHARS, ProjectId, TabId};
use termoth_ui::{MAX_PASTE_BYTES, SessionBadgeKind, TermothTheme, icon_svg, mono_font, ui_font};

use crate::monitor_bridge::TelemetrySeverity;

/// One entry of a tooltip.
#[derive(Clone)]
pub struct TooltipLine {
    text: SharedString,
    one_line: bool,
}

impl TooltipLine {
    /// An entry cut with "…" instead of wrapping to a second line.
    #[must_use]
    pub fn one_line(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            one_line: true,
        }
    }
}

/// Prints no text: an entry may carry a peer name.
impl fmt::Debug for TooltipLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TooltipLine")
            .field("one_line", &self.one_line)
            .finish_non_exhaustive()
    }
}

impl From<SharedString> for TooltipLine {
    fn from(text: SharedString) -> Self {
        Self {
            text,
            one_line: false,
        }
    }
}

/// Hover text for what a narrow row has no room for, at most two lines per entry. A lone entry
/// is a cut text, shown whole.
struct TextTooltip {
    theme: TermothTheme,
    lines: Vec<TooltipLine>,
    /// Clear room above the box.
    drop: Pixels,
    /// Clear room below the box.
    lift: Pixels,
}

/// Prints the line count only: the lines carry peer names.
impl fmt::Debug for TextTooltip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextTooltip")
            .field("lines_len", &self.lines.len())
            .finish_non_exhaustive()
    }
}

impl Render for TextTooltip {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let (cap_font, cap_size, cap_lh) = caption_font(&self.theme);
        // A block, never a flex column: GPUI lays a tooltip out at min-content, where a column
        // takes each child's height before its width is known and a wrapped line then prints
        // over the next. A block lays its children out at the final width first.
        let text = div()
            .max_w(px(320.0))
            .max_h(window.viewport_size().height)
            .overflow_hidden()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .bg(self.theme.colors.grafite)
            .border_1()
            .border_color(overlay_hairline(&self.theme))
            .font(cap_font)
            .text_size(cap_size)
            .line_height(cap_lh)
            .text_color(self.theme.colors.texto)
            // Two lines an entry at most. A row's longest list fits the smallest window only
            // with its question headers on one line; what is beyond the window is cut.
            .children(self.lines.iter().map(|line| {
                div()
                    .when(line.one_line, |entry| entry.truncate())
                    .when(!line.one_line && self.lines.len() > 1, |entry| {
                        entry.line_clamp(2).text_ellipsis()
                    })
                    .child(line.text.clone())
            }));
        div().pt(self.drop).pb(self.lift).child(text)
    }
}

/// Builder for `.tooltip(..)` showing `lines`.
pub fn text_tooltip(
    theme: &TermothTheme,
    lines: Vec<impl Into<TooltipLine>>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    tooltip_builder(theme, lines, None, None)
}

/// [`text_tooltip`] ending above the bar of `height` at the bottom of the window, so that it does
/// not cover the bar.
pub fn text_tooltip_above(
    theme: &TermothTheme,
    lines: Vec<impl Into<TooltipLine>>,
    height: Pixels,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    tooltip_builder(theme, lines, None, Some(height))
}

/// [`text_tooltip`] starting under `edge`, a height in the window, so that it does not cover what
/// is above it.
pub fn text_tooltip_below(
    theme: &TermothTheme,
    lines: Vec<impl Into<TooltipLine>>,
    edge: Pixels,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    tooltip_builder(theme, lines, Some(edge), None)
}

fn tooltip_builder(
    theme: &TermothTheme,
    lines: Vec<impl Into<TooltipLine>>,
    edge: Option<Pixels>,
    bar: Option<Pixels>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let theme = theme.clone();
    let lines: Vec<TooltipLine> = lines.into_iter().map(Into::into).collect();
    move |window, cx| {
        let (theme, lines) = (theme.clone(), lines.clone());
        // GPUI puts a tooltip at the pointer.
        let drop = edge.map_or(px(0.0), |edge| {
            (edge - window.mouse_position().y).max(px(0.0))
        });
        // With no room below, GPUI puts it above the pointer: the room below the box lifts it.
        let lift = bar.map_or(px(0.0), |bar| {
            (window.mouse_position().y - (window.viewport_size().height - bar)).max(px(0.0))
        });
        cx.new(|_| TextTooltip {
            theme,
            lines,
            drop,
            lift,
        })
        .into()
    }
}

/// The button beside a command the person runs by hand; the caller adds the click handler.
pub fn copy_command_button(theme: &TermothTheme, id: &'static str, copied: bool) -> Stateful<Div> {
    copy_button(theme, id, copied, "Copy command")
}

/// A fixed-width copy button that says `Copied` for a moment after use.
pub(crate) fn copy_button(
    theme: &TermothTheme,
    id: &'static str,
    copied: bool,
    label: &'static str,
) -> Stateful<Div> {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let hover_bg = theme.colors.papel.alpha(0.10);
    let hover_fg = theme.colors.papel;
    div()
        .id(id)
        .w(px(108.0))
        .h(px(28.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(if copied {
            theme.colors.dobra.alpha(0.80)
        } else {
            theme.colors.grafite
        })
        .border_1()
        .border_color(if copied {
            theme.colors.asa.alpha(0.60)
        } else {
            overlay_hairline(theme)
        })
        .font(cap_font)
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(if copied {
            theme.colors.papel
        } else {
            theme.colors.texto
        })
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(if copied { "Copied" } else { label })
}

/// Shared single-threaded UI callback invoked with no payload from chrome UI elements.
pub type UiAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// Shared single-threaded UI callback invoked with a single payload argument from chrome UI elements.
pub type UiCallback<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

/// Shared single-threaded UI callback invoked with two payload arguments from chrome UI elements.
pub type UiCallback2<A, B> = Rc<dyn Fn(A, B, &mut Window, &mut App)>;

/// Shared single-threaded UI callback invoked with three payload arguments from chrome UI elements.
pub type UiCallback3<A, B, C> = Rc<dyn Fn(A, B, C, &mut Window, &mut App)>;

/// Maximum length in Unicode scalar values for sanitized display labels and interactive queries.
pub const DEFAULT_MAX_DISPLAY_CHARS: usize = 256;

/// Fail-closed replacement emitted if the secret redactor is unavailable.
pub const REDACTOR_UNAVAILABLE_PLACEHOLDER: &str = "[redactor unavailable]";

/// Viewport width threshold (in logical pixels) below which chrome switches to compact density
/// so the `640×420` minimum window remains completely unclipped and collision-free.
pub const COMPACT_CHROME_WIDTH_PX: f32 = 760.0;

/// Returns `true` when `window_width` is finite and at or below [`COMPACT_CHROME_WIDTH_PX`].
#[must_use]
pub fn is_compact_chrome(window_width: f32) -> bool {
    window_width.is_finite() && window_width <= COMPACT_CHROME_WIDTH_PX
}

/// Constructs an opaque GPUI [`Hsla`] color from 8-bit sRGB channels.
#[must_use]
pub fn srgb(r: u8, g: u8, b: u8) -> Hsla {
    Hsla::from(Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: 1.0,
    })
}

/// Identity color of a workspace: its color dot, tab rail and surface tints.
#[must_use]
pub fn workspace_accent(theme: &TermothTheme, color: WorkspaceColor) -> Hsla {
    theme.workspace_card_colors(color).swatch
}

// Share of the accent mixed into `carvao` for each surface of a colored workspace.
const SECTION_TINT: f32 = 0.12;
const HOVER_TINT: f32 = 0.17;
const ACTIVE_TINT: f32 = 0.23;

// Share of `texto` mixed into `apagado` so secondary text stays readable (4.5:1) on a surface.
const TINTED_MUTED_LIFT: f32 = 0.55;
const ACTIVE_MUTED_LIFT: f32 = 0.75;

// A quiet badge disc closer than this to its row gets a second lift toward `papel`.
const BADGE_DISC_MIN_CONTRAST: f32 = 1.2;
const BADGE_DISC_LIFT: f32 = 0.10;
// Floor for the badge glyph against its disc.
const BADGE_GLYPH_MIN_CONTRAST: f32 = 3.0;

/// Background of a whole workspace section, header and tabs; the neutral color keeps the
/// sidebar surface.
#[must_use]
pub fn workspace_section_surface(theme: &TermothTheme, color: WorkspaceColor) -> Hsla {
    workspace_tint(theme, color, SECTION_TINT, 0.0)
}

/// Tint of the active tab row, the strongest surface of a section.
#[must_use]
pub fn workspace_active_surface(theme: &TermothTheme, color: WorkspaceColor) -> Hsla {
    workspace_tint(theme, color, ACTIVE_TINT, 0.08)
}

/// Tint of hovered sidebar rows, between the section and the active row.
#[must_use]
pub fn workspace_hover_surface(theme: &TermothTheme, color: WorkspaceColor) -> Hsla {
    workspace_tint(theme, color, HOVER_TINT, 0.04)
}

/// Secondary text and icons on a section or on its hovered rows.
#[must_use]
pub fn workspace_muted(theme: &TermothTheme, color: WorkspaceColor) -> Hsla {
    if color == WorkspaceColor::Default {
        theme.colors.apagado
    } else {
        blend_hsla(theme.colors.apagado, theme.colors.texto, TINTED_MUTED_LIFT)
    }
}

/// Secondary text and icons on the active tab row.
#[must_use]
pub fn workspace_active_muted(theme: &TermothTheme) -> Hsla {
    blend_hsla(theme.colors.apagado, theme.colors.texto, ACTIVE_MUTED_LIFT)
}

/// Branch glyph, lifted on tinted and active surfaces.
#[must_use]
pub fn workspace_branch_ink(theme: &TermothTheme, color: WorkspaceColor, active: bool) -> Hsla {
    if color == WorkspaceColor::Default && !active {
        theme.colors.asa
    } else {
        blend_hsla(theme.colors.asa, theme.colors.papel, 0.3)
    }
}

/// Error text and glyphs, lifted on tinted surfaces.
#[must_use]
pub fn workspace_error_ink(theme: &TermothTheme, color: WorkspaceColor) -> Hsla {
    if color == WorkspaceColor::Default {
        theme.colors.erro
    } else {
        blend_hsla(theme.colors.erro, theme.colors.papel, 0.35)
    }
}

/// Inks of an inline session glyph that is not emphasized.
#[derive(Debug, Clone, Copy)]
pub struct GlyphInk {
    idle_dot: Hsla,
    muted: Hsla,
    alpha: f32,
}

/// Glyph inks on the neutral chrome bars.
#[must_use]
pub fn chrome_glyph_ink(theme: &TermothTheme) -> GlyphInk {
    GlyphInk {
        idle_dot: theme.colors.linha,
        muted: theme.colors.apagado,
        alpha: 0.76,
    }
}

/// Glyph inks on a sidebar section; a tinted one fades less to stay at 3:1.
#[must_use]
pub fn workspace_glyph_ink(theme: &TermothTheme, color: WorkspaceColor) -> GlyphInk {
    GlyphInk {
        idle_dot: idle_mark(theme, workspace_section_surface(theme, color)),
        muted: workspace_muted(theme, color),
        alpha: if color == WorkspaceColor::Default {
            0.76
        } else {
            0.9
        },
    }
}

/// Tab rail: a chosen color at full strength, the neutral one dimmed.
#[must_use]
pub fn workspace_rail(theme: &TermothTheme, color: WorkspaceColor) -> Hsla {
    let accent = workspace_accent(theme, color);
    if color == WorkspaceColor::Default {
        accent.alpha(0.55)
    } else {
        accent
    }
}

/// Quiet idle mark that keeps the same step above any sidebar surface.
#[must_use]
pub fn idle_mark(theme: &TermothTheme, surface: Hsla) -> Hsla {
    blend_hsla(surface, theme.colors.papel, 0.14)
}

/// The neutral default color tints with `papel` so it does not pick up its muted swatch.
fn workspace_tint(
    theme: &TermothTheme,
    color: WorkspaceColor,
    accent_alpha: f32,
    neutral_alpha: f32,
) -> Hsla {
    if color == WorkspaceColor::Default {
        blend_hsla(theme.colors.carvao, theme.colors.papel, neutral_alpha)
    } else {
        blend_hsla(
            theme.colors.carvao,
            workspace_accent(theme, color),
            accent_alpha,
        )
    }
}

/// Subtle single-side structural hairline (`#f2f5ef` @ 8%) used on chrome region seams.
#[must_use]
pub fn chrome_hairline(theme: &TermothTheme) -> Hsla {
    theme.colors.papel.alpha(0.08)
}

/// Crisp translucent hairline (`#f2f5ef` @ 10%) framing opaque elevated overlay surfaces.
#[must_use]
pub fn overlay_hairline(theme: &TermothTheme) -> Hsla {
    theme.colors.papel.alpha(0.10)
}

/// Composites `overlay` at `alpha` over an opaque `base` color in linear-ish sRGB channel space
/// so circular status-dot cutout rings match hovered tinted surfaces with zero halo.
#[must_use]
pub fn blend_hsla(base: Hsla, overlay: Hsla, alpha: f32) -> Hsla {
    let t = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let b = Rgba::from(base);
    let o = Rgba::from(overlay);
    let inv = 1.0 - t;
    Hsla::from(Rgba {
        r: b.r * inv + o.r * t,
        g: b.g * inv + o.g * t,
        b: b.b * inv + o.b * t,
        a: 1.0,
    })
}

/// WCAG contrast ratio between two opaque colors.
fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let linear = |v: f32| {
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let c = Rgba::from(color);
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Sanitized git summary safe for direct rendering inside sidebar and footer chrome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedGitSummary {
    pub head_label: SharedString,
    pub worktree_tag: Option<SharedString>,
    pub is_dirty: bool,
    pub staged: u32,
    pub unstaged: u32,
    pub untracked: u32,
    pub broken_worktree: bool,
}

/// Converts a daemon [`PaneStatus`] into the canonical 4-state Termoth [`CursorState`].
#[must_use]
pub const fn pane_status_to_cursor_state(status: PaneStatus) -> CursorState {
    match status {
        PaneStatus::Working => CursorState::Working,
        PaneStatus::NeedsYou => CursorState::NeedsYou,
        PaneStatus::Idle => CursorState::Idle,
        PaneStatus::Stuck => CursorState::Stuck,
        // With no exit code there is no failure to show.
        PaneStatus::Exited {
            code: 0 | UNKNOWN_EXIT,
        } => CursorState::Idle,
        PaneStatus::Exited { .. } => CursorState::Stuck,
    }
}

/// Aggregates the highest-priority attention state across a set of panes in a tab.
///
/// Priority order: `Stuck` > `NeedsYou` > `Working` > `Idle`.
#[must_use]
pub fn aggregate_cursor_state(states: impl IntoIterator<Item = CursorState>) -> CursorState {
    let mut best = CursorState::Idle;
    for state in states {
        match state {
            CursorState::Stuck => return CursorState::Stuck,
            CursorState::NeedsYou => best = CursorState::NeedsYou,
            CursorState::Working if best == CursorState::Idle => best = CursorState::Working,
            CursorState::Working | CursorState::Idle => {}
        }
    }
    best
}

/// Stands for no exit code: the terminal ended without anyone being told how, or a signal
/// ended its program.
pub const UNKNOWN_EXIT: i32 = -1;

/// Human-readable attention label rendered in the status footer.
#[must_use]
pub fn format_pane_status_label(status: PaneStatus) -> SharedString {
    match status {
        PaneStatus::Working => SharedString::from("Working"),
        PaneStatus::NeedsYou => SharedString::from("Needs you"),
        PaneStatus::Idle => SharedString::from("Idle"),
        PaneStatus::Stuck => SharedString::from("Stuck"),
        PaneStatus::Exited { code: 0 } => SharedString::from("Idle"),
        PaneStatus::Exited { code: UNKNOWN_EXIT } => SharedString::from("Ended"),
        PaneStatus::Exited { code } => SharedString::from(format!("Stuck (exit {code})")),
    }
}

/// Platform-appropriate primary chrome modifier display prefix (`⌘` on macOS, `Ctrl+Shift+`
/// on Linux/Windows so raw `Ctrl+W/D/B/F/K/T` always pass through to shell/tmux/vim).
#[must_use]
pub const fn primary_modifier_prefix() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+Shift+"
    }
}

/// Compact shortcut badge text for primary chrome shortcuts (`⌘<key>` on macOS,
/// `Ctrl+Shift+<key>` on Linux/Windows).
#[must_use]
pub fn format_primary_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘{key}"))
    } else {
        SharedString::from(format!("Ctrl+Shift+{key}"))
    }
}

/// Compact shortcut badge text for shifted chrome actions (`⌘⇧<key>` on macOS,
/// `Ctrl+Shift+<key>` on Linux/Windows).
#[must_use]
pub fn format_primary_shift_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘⇧{key}"))
    } else {
        SharedString::from(format!("Ctrl+Shift+{key}"))
    }
}

/// Compact shortcut badge text for splitting downward (`⌘⇧D` on macOS, `Ctrl+Alt+Shift+D` on
/// Linux/Windows so `Ctrl+Shift+D` splits right and raw `Ctrl+D` reaches the shell).
#[must_use]
pub fn format_split_down_shortcut() -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from("⌘⇧D")
    } else {
        SharedString::from("Ctrl+Alt+Shift+D")
    }
}

/// Compact shortcut badge text for directional pane focus (`⌘⌥<key>` on macOS,
/// `Ctrl+Alt+<key>` on Linux/Windows).
#[must_use]
pub fn format_primary_alt_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘⌥{key}"))
    } else {
        SharedString::from(format!("Ctrl+Alt+{key}"))
    }
}

/// Badge text for the terminal text size keys (`⌘<key>` on macOS, `Ctrl+<key>` on
/// Linux/Windows).
#[must_use]
pub fn format_text_size_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘{key}"))
    } else {
        SharedString::from(format!("Ctrl+{key}"))
    }
}

/// Renders one of the 4 canonical Termoth attention status dots (`Working`, `NeedsYou`, `Idle`,
/// `Stuck`) using exact `TermothTheme` palette tokens.
#[must_use]
pub fn status_dot(theme: &TermothTheme, state: CursorState) -> Div {
    let color = theme.cursor_color(state);
    div()
        .w(px(7.0))
        .h(px(7.0))
        .flex_shrink_0()
        .rounded(theme.geometry.radius_pill)
        .bg(color)
}

/// Renders a compact `JetBrains Mono` (`tabular-nums`) shortcut keycap badge.
#[must_use]
pub fn keycap_badge(theme: &TermothTheme, label: impl Into<SharedString>) -> Div {
    let (size, line_height) =
        TermothTheme::type_style_metrics(theme.source.typography.mono_shortcut);
    let weight = TermothTheme::resolve_font_weight(theme.source.typography.mono_shortcut.weight);
    div()
        .flex_shrink_0()
        .px(px(5.0))
        .py(px(2.0))
        .rounded(theme.geometry.radius_compact)
        .bg(theme.colors.noite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .font(mono_font(weight))
        .text_size(size)
        .line_height(line_height)
        .text_color(theme.colors.apagado)
        .child(label.into())
}

/// Builds a canonical `Figtree` UI label font style helper.
#[must_use]
pub fn ui_label_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.ui_label;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (ui_font(weight, style.tabular_nums), size, line_height)
}

/// Builds a canonical `Figtree` UI body font style helper.
#[must_use]
pub fn ui_body_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.ui_body;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (ui_font(weight, style.tabular_nums), size, line_height)
}

/// Builds a canonical `Figtree` caption font style helper.
#[must_use]
pub fn caption_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.caption;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (ui_font(weight, style.tabular_nums), size, line_height)
}

/// Builds a canonical `JetBrains Mono` (`tabular-nums`) metric font style helper.
#[must_use]
pub fn mono_metric_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.mono_metric;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (mono_font(weight), size, line_height)
}

/// `font` drawing each character as itself, for text a person judges before approving it.
#[must_use]
pub(crate) fn without_ligatures(mut font: gpui::Font) -> gpui::Font {
    let mut features = font.features.tag_value_list().to_vec();
    features.retain(|(tag, _)| tag != "calt" && tag != "liga");
    features.extend([("calt".to_owned(), 0), ("liga".to_owned(), 0)]);
    font.features = gpui::FontFeatures(std::sync::Arc::new(features));
    font
}

/// Builds a canonical `Figtree` (`tabular-nums`) footer font style helper.
#[must_use]
pub fn footer_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.footer;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (ui_font(weight, style.tabular_nums), size, line_height)
}

/// Returns `true` for Unicode Bidi overrides/isolates/marks, invisible/format spoofing
/// characters, letters that draw as a blank, tag characters, and Unicode line/paragraph
/// separators. Variation selectors stay: an emoji in a name needs them.
#[must_use]
pub const fn is_unsafe_unicode_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Returns `true` for characters disallowed in single-line chrome labels and query inputs.
#[must_use]
pub fn is_disallowed_ui_char(ch: char) -> bool {
    ch.is_control() || is_unsafe_unicode_format_char(ch)
}

/// Strips Bidi/zero-width/control spoofing characters, redacts secrets via [`Redactor`] over
/// both `pre_cleaned` (retaining `\n`/`\r`/`\t`) and control-collapsed text (mapping collapsed
/// spans back to `pre_cleaned` so embedded `\t`/`\r`/`\n` inside secrets are swallowed and
/// word-glued/back-to-back secrets never evade detection), normalizes non-secret `\n`/`\r`/`\t`
/// to `' '`, and caps output length on a UTF-8 char boundary at `max_chars`.
#[must_use]
pub fn sanitize_display_text(redactor: &Redactor, raw: &str, max_chars: usize) -> String {
    // 1. Strip Bidi/zero-width/line-separator and non-whitespace C0/C1 controls BEFORE redaction
    // so attackers cannot split secret tokens with invisible characters, while retaining
    // `\n`/`\r`/`\t` for multiline PEM and pre-collapsed matching.
    let pre_cleaned: String = raw
        .chars()
        .filter(|&ch| {
            !is_unsafe_unicode_format_char(ch)
                && (!ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
        })
        .collect();

    // 2. Build `collapsed` directly from `pre_cleaned` stripping `\n`/`\r`/`\t` while recording
    // exact byte start/end offsets back into `pre_cleaned` for every byte in `collapsed`.
    let mut collapsed = String::with_capacity(pre_cleaned.len());
    let mut collapsed_to_pre_start: Vec<usize> = Vec::with_capacity(pre_cleaned.len());
    let mut collapsed_to_pre_end: Vec<usize> = Vec::with_capacity(pre_cleaned.len());
    for (pre_start, ch) in pre_cleaned.char_indices() {
        if is_disallowed_ui_char(ch) {
            continue;
        }
        let ch_len = ch.len_utf8();
        let pre_end = pre_start + ch_len;
        collapsed.push(ch);
        for _ in 0..ch_len {
            collapsed_to_pre_start.push(pre_start);
            collapsed_to_pre_end.push(pre_end);
        }
    }

    // 3. Run BOTH normal redaction on `pre_cleaned` (catches multiline PEM and standard tokens)
    // and collapsed-display redaction on `collapsed` (catches tokens split anywhere by
    // `\t`/`\r`/`\n` even when preceded by `<word>\n` or adjacent to another secret).
    let report_pre = redactor.redact_with_report(&pre_cleaned);
    let report_collapsed = redactor.redact_collapsed_with_report(&collapsed);

    let max_pre = pre_cleaned.len();
    let mut intervals: Vec<(usize, usize, String)> =
        Vec::with_capacity(report_pre.findings.len() + report_collapsed.findings.len());
    for finding in report_pre.findings {
        let start = finding.byte_range.start.min(max_pre);
        let end = finding.byte_range.end.min(max_pre);
        if start < end {
            intervals.push((start, end, finding.kind));
        }
    }
    for finding in report_collapsed.findings {
        let Some(last_byte) = finding.byte_range.end.checked_sub(1) else {
            continue;
        };
        let Some(&pre_start) = collapsed_to_pre_start.get(finding.byte_range.start) else {
            continue;
        };
        let Some(&pre_end) = collapsed_to_pre_end.get(last_byte) else {
            continue;
        };
        let start = pre_start.min(max_pre);
        let end = pre_end.min(max_pre);
        if start < end {
            intervals.push((start, end, finding.kind));
        }
    }

    if intervals.is_empty() {
        return pre_cleaned
            .chars()
            .filter_map(|ch| {
                if matches!(ch, '\n' | '\r' | '\t') {
                    Some(' ')
                } else if is_disallowed_ui_char(ch) {
                    None
                } else {
                    Some(ch)
                }
            })
            .take(max_chars)
            .collect();
    }

    // 4. Sort and merge overlapping or adjacent intervals on `pre_cleaned`, emitting
    // `[REDACTED:<kind>:<4hex>]` for secret spans and replacing `\n`/`\r`/`\t` with `' '`
    // outside secret spans so adjacent words stay cleanly separated.
    intervals.sort_by_key(|&(start, end, _)| (start, Reverse(end)));
    let mut merged: Vec<(usize, usize, String)> = Vec::with_capacity(intervals.len());
    for (start, end, kind) in intervals {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end, kind));
        }
    }

    let mut redacted = String::with_capacity(pre_cleaned.len());
    let mut cursor = 0usize;
    for (start, end, kind) in merged {
        if start < cursor || end > pre_cleaned.len() || start >= end {
            continue;
        }
        if let Some(prefix) = pre_cleaned.get(cursor..start) {
            push_single_line_text(&mut redacted, prefix);
        }
        if let Some(secret_slice) = pre_cleaned.get(start..end) {
            let hash_prefix = sha256_prefix4(secret_slice.as_bytes());
            redacted.push_str("[REDACTED:");
            redacted.push_str(&kind);
            redacted.push(':');
            redacted.push_str(&hash_prefix);
            redacted.push(']');
        }
        cursor = end;
    }
    if let Some(tail) = pre_cleaned.get(cursor..) {
        push_single_line_text(&mut redacted, tail);
    }

    // 5. Cap output length cleanly on a UTF-8 char boundary.
    redacted.chars().take(max_chars).collect()
}

fn push_single_line_text(out: &mut String, slice: &str) {
    for ch in slice.chars() {
        if matches!(ch, '\n' | '\r' | '\t') {
            out.push(' ');
        } else if !is_disallowed_ui_char(ch) {
            out.push(ch);
        }
    }
}

/// Resolves the current user's home directory from environment variables (`HOME` on Unix,
/// `USERPROFILE` on Windows).
#[must_use]
pub fn current_home_dir() -> Option<String> {
    #[cfg(windows)]
    let key = "USERPROFILE";
    #[cfg(not(windows))]
    let key = "HOME";
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    matches!(
        (bytes.first(), bytes.get(1)),
        (Some(drive), Some(b':')) if drive.is_ascii_alphabetic()
    )
}

fn strip_windows_path_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let mut path_chars = path.char_indices();
    for p_ch in prefix.chars() {
        let (_, c_ch) = path_chars.next()?;
        let same = if matches!(p_ch, '/' | '\\') {
            matches!(c_ch, '/' | '\\')
        } else {
            p_ch.eq_ignore_ascii_case(&c_ch)
        };
        if !same {
            return None;
        }
    }
    match path_chars.next() {
        Some((byte_idx, _)) => path.get(byte_idx..),
        None => Some(""),
    }
}

/// Replaces a leading `home` directory prefix in `path` with `~` when matched at an exact path
/// boundary or exact equality.
///
/// Rejects empty, POSIX root (`/`), and Windows drive-root (`C:`, `C:\`, `C:/`) home values.
/// Matches case-insensitively with interchangeable `/` and `\` separators for Windows paths, and
/// strictly on `/` boundaries for POSIX paths.
#[must_use]
pub fn collapse_home_prefix(path: &str, home: Option<&str>) -> String {
    let Some(home) = home else {
        return path.to_owned();
    };
    let is_windows_path = cfg!(windows) || is_windows_drive_path(home);
    if is_windows_path {
        let trimmed_home = home.trim_end_matches(['/', '\\']);
        if trimmed_home.is_empty()
            || (is_windows_drive_path(trimmed_home) && trimmed_home.len() == 2)
        {
            return path.to_owned();
        }
        let Some(rest) = strip_windows_path_prefix(path, trimmed_home) else {
            return path.to_owned();
        };
        if rest.trim_end_matches(['/', '\\']).is_empty() {
            "~".to_owned()
        } else if rest.starts_with('/') || rest.starts_with('\\') {
            format!("~{rest}")
        } else {
            path.to_owned()
        }
    } else {
        let trimmed_home = home.trim_end_matches('/');
        if trimmed_home.is_empty() {
            return path.to_owned();
        }
        let Some(rest) = path.strip_prefix(trimmed_home) else {
            return path.to_owned();
        };
        if rest.trim_end_matches('/').is_empty() {
            "~".to_owned()
        } else if rest.starts_with('/') {
            format!("~{rest}")
        } else {
            path.to_owned()
        }
    }
}

/// Folds any leading `home` directory prefix into `~` and then applies fail-closed display
/// sanitization via [`sanitize_display_text_opt`].
#[must_use]
pub fn format_display_path(
    redactor: Option<&Redactor>,
    path: &str,
    home: Option<&str>,
    max_chars: usize,
) -> String {
    let folded = collapse_home_prefix(path, home);
    sanitize_display_text_opt(redactor, &folded, max_chars)
}

/// Fail-closed wrapper around [`sanitize_display_text`]: if `redactor` is `None`, returns
/// [`REDACTOR_UNAVAILABLE_PLACEHOLDER`] rather than passing raw unredacted text through.
#[must_use]
pub fn sanitize_display_text_opt(
    redactor: Option<&Redactor>,
    raw: &str,
    max_chars: usize,
) -> String {
    match redactor {
        Some(redactor) => sanitize_display_text(redactor, raw, max_chars),
        None => REDACTOR_UNAVAILABLE_PLACEHOLDER.to_owned(),
    }
}

/// Convenience shortcut for medium weight `JetBrains Mono`.
#[must_use]
pub fn mono_medium_font() -> gpui::Font {
    mono_font(FontWeight::MEDIUM)
}

/// Builds a canonical `Figtree` Semibold heading font helper for workspace section headers.
#[must_use]
pub fn ui_semibold_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.ui_label;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    (ui_font(FontWeight::SEMIBOLD, false), size, line_height)
}

/// Entity currently targeted by inline rename in chrome headers and rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameTarget {
    Workspace(ProjectId),
    Tab(TabId),
    Pane(PaneId),
}

/// Chrome surface where an active inline rename input is mounted so renaming never renders
/// simultaneously in two places (e.g. both sidebar and split pane header).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameSurface {
    Sidebar,
    PaneHeader,
}

/// Computes `(initial_draft, placeholder)` when starting inline rename on a tab or pane:
/// - Existing custom name (`Some` non-empty) pre-fills `initial_draft` so the user edits it.
/// - Automatic path/OSC title (`None`) opens `initial_draft` **empty** with `fallback_placeholder`
///   as muted placeholder so the user can type a new name immediately without backspacing a path.
#[must_use]
pub fn resolve_inline_rename_seed(
    custom_title: Option<&str>,
    fallback_placeholder: &str,
) -> (String, String) {
    let placeholder = fallback_placeholder.trim().to_owned();
    let initial = custom_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_default();
    (initial, placeholder)
}

pub(crate) fn bounded_utf8_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let cut = text.floor_char_boundary(max_bytes);
    text.get(..cut).unwrap_or("")
}

/// Active inline rename editing state captured away from terminal canvases.
#[derive(Clone, PartialEq, Eq)]
pub struct InlineRenameState {
    pub target: RenameTarget,
    pub surface: RenameSurface,
    pub draft: String,
    pub placeholder: String,
    pub select_all: bool,
}

impl fmt::Debug for InlineRenameState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InlineRenameState")
            .field("target", &self.target)
            .field("surface", &self.surface)
            .field("draft_chars", &self.draft.chars().count())
            .field("placeholder_chars", &self.placeholder.chars().count())
            .field("select_all", &self.select_all)
            .finish_non_exhaustive()
    }
}

impl InlineRenameState {
    /// Starts an inline rename session anchored to `surface`, seeded with sanitized `initial` text
    /// and a muted `placeholder` displayed while `draft` is empty.
    #[must_use]
    pub fn start(
        target: RenameTarget,
        surface: RenameSurface,
        initial: &str,
        placeholder: &str,
    ) -> Self {
        let bounded_placeholder = bounded_utf8_prefix(placeholder, MAX_PASTE_BYTES);
        let mut state = Self {
            target,
            surface,
            draft: String::new(),
            placeholder: bounded_placeholder
                .chars()
                .filter(|&ch| !is_disallowed_ui_char(ch))
                .take(MAX_WORKSPACE_NAME_CHARS)
                .collect(),
            select_all: false,
        };
        state.push_str(initial);
        state
    }

    /// Returns `true` only when both the target entity and initiating chrome surface match.
    #[must_use]
    pub fn matches(&self, target: RenameTarget, surface: RenameSurface) -> bool {
        self.target == target && self.surface == surface
    }

    /// Selects the entire current draft so the next keystroke or backspace replaces/clears it.
    pub fn select_all(&mut self) -> bool {
        if self.draft.is_empty() || self.select_all {
            return false;
        }
        self.select_all = true;
        true
    }

    /// Clears the select-all highlight without altering the draft text.
    pub fn clear_selection(&mut self) -> bool {
        if self.select_all {
            self.select_all = false;
            true
        } else {
            false
        }
    }

    /// Returns `true` when the entire draft is currently selected (`⌘A` / `Ctrl+A`).
    #[must_use]
    pub const fn is_all_selected(&self) -> bool {
        self.select_all
    }

    /// Appends filtered text up to [`MAX_WORKSPACE_NAME_CHARS`], replacing the existing draft
    /// first when `select_all` is active.
    pub fn push_str(&mut self, text: &str) -> bool {
        let bounded = bounded_utf8_prefix(text, MAX_PASTE_BYTES);
        let has_valid = bounded.chars().any(|ch| !is_disallowed_ui_char(ch));
        if !has_valid {
            return false;
        }
        if self.select_all {
            self.draft.clear();
            self.select_all = false;
        }
        let mut current = self.draft.chars().count();
        let mut appended = false;
        for ch in bounded.chars() {
            if current >= MAX_WORKSPACE_NAME_CHARS {
                break;
            }
            if is_disallowed_ui_char(ch) {
                continue;
            }
            self.draft.push(ch);
            current += 1;
            appended = true;
        }
        appended
    }

    /// Deletes the trailing Unicode scalar from the draft buffer, or clears the entire buffer when
    /// `select_all` is active.
    pub fn pop_char(&mut self) -> bool {
        if self.select_all {
            self.draft.clear();
            self.select_all = false;
            return true;
        }
        self.draft.pop().is_some()
    }

    /// Clears the entire draft buffer and resets selection state.
    pub fn clear(&mut self) {
        self.draft.clear();
        self.select_all = false;
    }

    /// Returns the trimmed non-empty draft, or `None` when blank.
    #[must_use]
    pub fn trimmed_draft(&self) -> Option<String> {
        let trimmed = self.draft.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    }
}

const RENAME_BORDER: f32 = 1.0;
const RENAME_PAD: f32 = 3.0;

/// Renders a zero-CLS, fixed-footprint single-line inline rename input box with `1px` `luz`
/// focus outline, solid `noite` interior, subtle `1.5px` moss caret bar, muted placeholder when
/// empty, and tail-visible clipping on long names.
#[must_use]
pub fn render_inline_rename_input(
    theme: &TermothTheme,
    rename: &InlineRenameState,
    font: gpui::Font,
    text_size: gpui::Pixels,
    line_height: gpui::Pixels,
) -> Div {
    let caret = div()
        .w(px(1.5))
        .h(px(12.0))
        .flex_shrink_0()
        .rounded(px(1.0))
        .bg(theme.colors.luz);

    // The box hangs left by its own border and padding, so the text keeps the x it had as a
    // label.
    let mut box_el = div()
        .w_full()
        .min_w(px(0.0))
        .h(px(20.0))
        .flex_shrink_0()
        .ml(px(-(RENAME_BORDER + RENAME_PAD)))
        .px(px(RENAME_PAD))
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .rounded(px(5.0))
        .bg(theme.colors.noite)
        .border(px(RENAME_BORDER))
        .border_color(theme.colors.luz)
        .shadow(vec![
            BoxShadow::new(px(0.0), px(0.0), theme.colors.luz.alpha(0.22))
                .blur_radius(px(4.0))
                .spread_radius(px(1.0)),
        ])
        .font(font)
        .text_size(text_size)
        .line_height(line_height)
        .text_color(theme.colors.papel)
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        });

    if rename.draft.is_empty() {
        box_el = box_el.child(caret);
        if !rename.placeholder.is_empty() {
            box_el = box_el.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .ml(px(2.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(theme.colors.apagado.alpha(0.6))
                    .child(SharedString::from(rename.placeholder.clone())),
            );
        }
        return box_el;
    }

    let mut text_el = div()
        .flex_shrink_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_start()
        .child(SharedString::from(rename.draft.clone()));

    if rename.select_all {
        text_el = text_el
            .px(px(2.0))
            .mx(px(-2.0))
            .rounded(px(2.0))
            .bg(theme.colors.dobra.alpha(0.65));
    }

    box_el.child(text_el).child(caret.ml(px(1.0)))
}

/// Renders a crisp inline [`SessionBadgeKind`] icon glyph paired with a cleanly aligned `6px`
/// [`CursorState`] status dot (zero circular border clipping) for narrow horizontal chrome bars
/// (titlebar tabs, `26px` split pane headers, and sidebar sub-pane rows).
#[must_use]
pub fn session_glyph_with_status(
    theme: &TermothTheme,
    kind: SessionBadgeKind,
    cursor_state: CursorState,
    glyph_box_px: f32,
    emphasized: bool,
    ink: GlyphInk,
) -> Div {
    let colors = kind.colors();
    let glyph_size = if matches!(kind, SessionBadgeKind::Shell) {
        (glyph_box_px * 0.68).max(9.0)
    } else {
        (glyph_box_px * 0.88).max(11.0)
    };
    let glyph_color = if matches!(kind, SessionBadgeKind::Antigravity) {
        if emphasized {
            theme.colors.papel
        } else {
            ink.muted
        }
    } else if emphasized {
        colors.fg
    } else {
        colors.fg.alpha(ink.alpha)
    };

    let dot_color = match cursor_state {
        CursorState::Idle => ink.idle_dot.alpha(if emphasized { 0.9 } else { 0.65 }),
        state => theme.cursor_color(state),
    };

    div()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(
            div()
                .w(px(glyph_box_px))
                .h(px(glyph_box_px))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .font(mono_font(FontWeight::SEMIBOLD))
                .text_size(px(glyph_size))
                .line_height(px(glyph_box_px))
                .text_color(glyph_color)
                .child(kind.glyph()),
        )
        .child(
            div()
                .w(px(6.0))
                .h(px(6.0))
                .flex_shrink_0()
                .rounded(theme.geometry.radius_pill)
                .bg(dot_color),
        )
}

/// Renders a circular [`SessionBadgeKind`] icon paired with a crisp bottom-right [`CursorState`]
/// attention dot framed by an exact `2px` cutout ring matching `ring_bg` so the status dot
/// separates razor-sharply from the circular badge at 2× Retina zoom without colliding with the glyph.
#[must_use]
pub fn session_badge_with_status(
    theme: &TermothTheme,
    kind: SessionBadgeKind,
    cursor_state: CursorState,
    ring_bg: Hsla,
    size_px: f32,
) -> Div {
    let colors = kind.colors();
    let border = colors.accent.alpha(0.35);
    session_badge(
        theme,
        kind,
        ring_bg,
        size_px,
        (
            colors.circle_bg,
            border,
            theme.cursor_color(cursor_state),
            colors.fg,
        ),
    )
}

/// Lighter [`session_badge_with_status`] for the sidebar: soft fill and no visible outline.
#[must_use]
pub fn quiet_session_badge_with_status(
    theme: &TermothTheme,
    kind: SessionBadgeKind,
    cursor_state: CursorState,
    ring_bg: Hsla,
    size_px: f32,
) -> Div {
    // Composited on the row and lifted toward `papel`. On the brighter rows that lands on the
    // row's own tone, so the disc takes a second step and a dim glyph is lifted with it.
    let colors = kind.colors();
    let lift = |base| blend_hsla(base, theme.colors.papel, BADGE_DISC_LIFT);
    let mut fill = lift(blend_hsla(ring_bg, colors.circle_bg, 0.6));
    if contrast_ratio(fill, ring_bg) < BADGE_DISC_MIN_CONTRAST {
        fill = lift(fill);
    }
    let mut fg = colors.fg;
    if contrast_ratio(fg, fill) < BADGE_GLYPH_MIN_CONTRAST {
        fg = blend_hsla(fg, theme.colors.papel, 0.35);
    }
    let dot = match cursor_state {
        CursorState::Idle => idle_mark(theme, ring_bg),
        state => theme.cursor_color(state),
    };
    session_badge(
        theme,
        kind,
        ring_bg,
        size_px,
        (fill, gpui::transparent_black(), dot, fg),
    )
}

fn session_badge(
    theme: &TermothTheme,
    kind: SessionBadgeKind,
    ring_bg: Hsla,
    size_px: f32,
    (fill, border, dot, fg): (Hsla, Hsla, Hsla, Hsla),
) -> Div {
    let glyph_size = if matches!(kind, SessionBadgeKind::Shell) {
        (size_px * 0.38).max(7.5)
    } else {
        (size_px * 0.52).max(9.0)
    };
    let (dot_outer, dot_inner, dot_offset) = if size_px >= 22.0 {
        // 10px outer cutout ring (`2px` on each side) around a crisp `6px` status dot, rendered
        // via nested circles to prevent SDF anti-alias color bleed at 2× Retina scale.
        (10.0, 6.0, -2.0)
    } else {
        (8.0, 4.5, -1.5)
    };

    div()
        .relative()
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .child(badge_disc(
            theme,
            kind.glyph(),
            glyph_size,
            fill,
            border,
            fg,
        ))
        .child(
            div()
                .absolute()
                .bottom(px(dot_offset))
                .right(px(dot_offset))
                .w(px(dot_outer))
                .h(px(dot_outer))
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme.geometry.radius_pill)
                .bg(ring_bg)
                .child(
                    div()
                        .w(px(dot_inner))
                        .h(px(dot_inner))
                        .rounded(theme.geometry.radius_pill)
                        .bg(dot),
                ),
        )
}

/// The round ground of a badge with its glyph.
fn badge_disc(
    theme: &TermothTheme,
    glyph: &'static str,
    glyph_size: f32,
    fill: Hsla,
    border: Hsla,
    fg: Hsla,
) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.geometry.radius_pill)
        .bg(fill)
        .border_1()
        .border_color(border)
        .font(mono_font(FontWeight::SEMIBOLD))
        .text_size(px(glyph_size))
        .line_height(px(glyph_size + 1.0))
        .text_color(fg)
        .child(glyph)
}

/// The quiet disc of a row that is not a session: an icon and no status dot.
pub(crate) fn quiet_icon_badge(
    theme: &TermothTheme,
    icon: &'static str,
    ring_bg: Hsla,
    size_px: f32,
    fg: Hsla,
) -> Div {
    div()
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.geometry.radius_pill)
        .bg(blend_hsla(ring_bg, theme.colors.papel, BADGE_DISC_LIFT))
        .child(icon_svg(icon, size_px * 0.6, fg))
}

/// Formats a compact 1..=9 tab shortcut hint (`⌘1`..`⌘9` on macOS, `Ctrl+1`..`Ctrl+9` elsewhere).
#[must_use]
pub fn tab_shortcut_hint(one_based_index: usize) -> Option<SharedString> {
    if !(1..=9).contains(&one_based_index) {
        return None;
    }
    if cfg!(target_os = "macos") {
        Some(SharedString::from(format!("⌘{one_based_index}")))
    } else {
        Some(SharedString::from(format!("Ctrl+{one_based_index}")))
    }
}

/// Compact shortcut badge text for shifted actions that would otherwise collide with primary
/// `Ctrl+Shift+` shortcuts on Linux/Windows (`⌘⇧<key>` on macOS, `Ctrl+Alt+Shift+<key>` elsewhere).
#[must_use]
pub fn format_secondary_shift_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘⇧{key}"))
    } else {
        SharedString::from(format!("Ctrl+Alt+Shift+{key}"))
    }
}

/// The command palette's badge.
#[must_use]
pub fn format_palette_shortcut() -> SharedString {
    if cfg!(target_os = "macos") {
        format_secondary_shift_shortcut("P")
    } else {
        format_primary_shortcut("P")
    }
}

/// Resolves text color for CPU/RAM telemetry readouts (`#8b918a` neutral, `#d9b36a` >75%, `#e0736b` >90%).
#[must_use]
pub const fn telemetry_text_color(theme: &TermothTheme, severity: TelemetrySeverity) -> Hsla {
    match severity {
        TelemetrySeverity::Normal => theme.colors.apagado,
        TelemetrySeverity::Warning => theme.colors.cursor,
        TelemetrySeverity::Critical => theme.colors.erro,
    }
}

/// Resolves progress bar fill color for CPU/RAM telemetry meters.
#[must_use]
pub const fn telemetry_bar_color(theme: &TermothTheme, severity: TelemetrySeverity) -> Hsla {
    match severity {
        TelemetrySeverity::Normal => theme.colors.luz,
        TelemetrySeverity::Warning => theme.colors.cursor,
        TelemetrySeverity::Critical => theme.colors.erro,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_display_text_strips_bidi_redacts_secrets_and_fails_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let token = concat!("ghp", "_", "0123456789abcdefghij", "0123456789abcdef");
        let aws_key = concat!("AKIA", "0123456789ABCDEF");
        let split_token = concat!(
            "ghp",
            "\u{200B}",
            "_",
            "\u{202E}",
            "0123456789abcdefghij",
            "\u{2066}",
            "0123456789abcdef",
            "\u{2069}"
        );
        let tab_split_token = concat!("ghp", "_", "\t", "0123456789abcdefghij", "0123456789abcdef");
        let cr_split_aws = concat!("AKIA", "\r", "0123456789ABCDEF");
        let nl_split_env = concat!("API_KEY=su", "\n", "perSecretValue42");

        let hostile = format!(
            "\x1b]0;build\x07\u{202E}\u{061C}\u{FEFF}\u{2028} API_KEY=superSecretValue42 {split_token}\n\r\t"
        );
        let sanitized = sanitize_display_text(&redactor, &hostile, DEFAULT_MAX_DISPLAY_CHARS);

        assert!(!sanitized.contains("superSecretValue42"));
        assert!(!sanitized.contains(token));
        assert!(!sanitized.chars().any(is_disallowed_ui_char));
        assert!(sanitized.contains("[REDACTED:"));

        // Secrets split by `\t`, `\r`, or `\n` must never reassemble after control stripping.
        let tab_sanitized =
            sanitize_display_text(&redactor, tab_split_token, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!tab_sanitized.contains(token));
        assert!(tab_sanitized.contains("[REDACTED:"));
        assert!(!tab_sanitized.chars().any(is_disallowed_ui_char));

        let cr_sanitized =
            sanitize_display_text(&redactor, cr_split_aws, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!cr_sanitized.contains(aws_key));
        assert!(cr_sanitized.contains("[REDACTED:"));
        assert!(!cr_sanitized.chars().any(is_disallowed_ui_char));

        let nl_sanitized =
            sanitize_display_text(&redactor, nl_split_env, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!nl_sanitized.contains("superSecretValue42"));
        assert!(nl_sanitized.contains("[REDACTED:"));
        assert!(!nl_sanitized.chars().any(is_disallowed_ui_char));

        // Variable-length secrets split AFTER minimum match length must leave zero unredacted tail.
        let gh_tail_split = concat!("ghp", "_", "0123456789abcdefghij", "\t", "0123456789abcdef");
        let gh_tail_sanitized =
            sanitize_display_text(&redactor, gh_tail_split, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!gh_tail_sanitized.contains("0123456789abcdef"));
        assert!(gh_tail_sanitized.contains("[REDACTED:"));

        let bearer_tail_split =
            concat!("Authorization: Bearer ", "01234567", "\n", "SUPERSECRET999");
        let bearer_sanitized =
            sanitize_display_text(&redactor, bearer_tail_split, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!bearer_sanitized.contains("SUPERSECRET999"));
        assert!(!bearer_sanitized.contains("01234567"));
        assert!(bearer_sanitized.contains("[REDACTED:"));

        let anthropic_tail_split = concat!(
            "sk-",
            "ant-",
            "api03-",
            "01234567890123",
            "\r",
            "LEAKEDTAIL"
        );
        let anthropic_sanitized =
            sanitize_display_text(&redactor, anthropic_tail_split, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!anthropic_sanitized.contains("LEAKEDTAIL"));
        assert!(!anthropic_sanitized.contains("01234567890123"));
        assert!(anthropic_sanitized.contains("[REDACTED:"));

        // `\b`-delimited secret after a newline still redacts cleanly while keeping preceding text
        // separated by a single space.
        let newline_delimited = concat!(
            "foo\n",
            "ghp",
            "_",
            "0123456789abcdefghij",
            "0123456789abcdef"
        );
        let newline_sanitized =
            sanitize_display_text(&redactor, newline_delimited, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(newline_sanitized.starts_with("foo [REDACTED:"));
        assert!(!newline_sanitized.contains(token));

        // Preceding `<word>\n` combined with internal control splits (post-min-len & pre-min-len),
        // tab-separated Bearer, DB DSN passwords, back-to-back AWS keys, and multiline PEM must
        // all redact with zero leaked fragments.
        let word_nl_post_split = concat!(
            "foo\n",
            "ghp",
            "_",
            "0123456789abcdefghij",
            "\t",
            "0123456789abcdef"
        );
        let word_nl_post_out =
            sanitize_display_text(&redactor, word_nl_post_split, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(word_nl_post_out.starts_with("foo [REDACTED:"));
        assert!(!word_nl_post_out.contains("0123456789abcdef"));
        assert!(!word_nl_post_out.contains("0123456789abcdefghij"));

        let word_nl_pre_split = concat!(
            "foo\n",
            "ghp",
            "_",
            "0123456789",
            "\t",
            "abcdefghij0123456789abcdef"
        );
        let word_nl_pre_out =
            sanitize_display_text(&redactor, word_nl_pre_split, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(word_nl_pre_out.starts_with("foo [REDACTED:"));
        assert!(!word_nl_pre_out.contains("0123456789"));
        assert!(!word_nl_pre_out.contains("abcdefghij"));

        let bearer_tab_post = concat!(
            "Authorization: Bearer\t",
            "01234567",
            "\n",
            "SUPERSECRET999"
        );
        let bearer_tab_post_out =
            sanitize_display_text(&redactor, bearer_tab_post, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!bearer_tab_post_out.contains("01234567"));
        assert!(!bearer_tab_post_out.contains("SUPERSECRET999"));
        assert!(bearer_tab_post_out.contains("[REDACTED:bearer_token:"));

        let bearer_tab_pre = concat!(
            "Authorization: Bearer\t",
            "0123",
            "\n",
            "4567SUPERSECRET999"
        );
        let bearer_tab_pre_out =
            sanitize_display_text(&redactor, bearer_tab_pre, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!bearer_tab_pre_out.contains("0123"));
        assert!(!bearer_tab_pre_out.contains("4567"));
        assert!(!bearer_tab_pre_out.contains("SUPERSECRET999"));
        assert!(bearer_tab_pre_out.contains("[REDACTED:bearer_token:"));

        let msg_nl_anthropic = concat!(
            "msg\n",
            "sk-",
            "ant-",
            "api03-",
            "01234567890123",
            "\r",
            "LEAKEDTAIL"
        );
        let msg_nl_anthropic_out =
            sanitize_display_text(&redactor, msg_nl_anthropic, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(msg_nl_anthropic_out.starts_with("msg [REDACTED:anthropic_key:"));
        assert!(!msg_nl_anthropic_out.contains("01234567890123"));
        assert!(!msg_nl_anthropic_out.contains("LEAKEDTAIL"));

        let dsn_tab_pw = concat!("dsn\n", "postgres://admin:p@ss", "\t", "word@db/app");
        let dsn_out = sanitize_display_text(&redactor, dsn_tab_pw, DEFAULT_MAX_DISPLAY_CHARS);
        let expected_dsn_out = format!(
            "dsn postgres://admin:[REDACTED:db_password:{}]@db/app",
            sha256_prefix4(b"p@ss\tword")
        );
        assert_eq!(dsn_out, expected_dsn_out);

        let aws_second = concat!("AKIA", "9876543210FEDCBA");
        let back_to_back_aws = concat!(
            "AKIA",
            "0123456789ABCDEF",
            "\n",
            "AKIA",
            "\r",
            "9876543210FEDCBA"
        );
        let back_to_back_aws_out =
            sanitize_display_text(&redactor, back_to_back_aws, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!back_to_back_aws_out.contains(aws_key));
        assert!(!back_to_back_aws_out.contains(aws_second));
        assert!(!back_to_back_aws_out.contains("9876543210FEDCBA"));
        assert_eq!(
            back_to_back_aws_out.matches("[REDACTED:aws_key:").count(),
            2
        );

        let aws_then_bearer = concat!(
            "AKIA",
            "0123456789ABCDEF",
            "\nAuthorization: Bearer ",
            "0123",
            "\n",
            "456789"
        );
        let aws_then_bearer_out =
            sanitize_display_text(&redactor, aws_then_bearer, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!aws_then_bearer_out.contains(aws_key));
        assert!(!aws_then_bearer_out.contains("0123"));
        assert!(!aws_then_bearer_out.contains("456789"));
        assert!(aws_then_bearer_out.contains("[REDACTED:aws_key:"));
        assert!(aws_then_bearer_out.contains("[REDACTED:bearer_token:"));

        let multiline_pem = concat!(
            "-----BEGIN RSA PRIVATE ",
            "KEY-----\nMIIEpAIBAAKCAQEA0123456789abcdef\n-----END RSA PRIVATE ",
            "KEY-----"
        );
        let pem_out = sanitize_display_text(&redactor, multiline_pem, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(pem_out.starts_with("[REDACTED:pem_private_key:"));
        assert!(!pem_out.contains("MIIEpAIBAAKCAQEA0123456789abcdef"));

        // Chained greedy secrets across stripped `\n` must never swallow a following secret's
        // keyword prefix and leave the second secret unredacted.
        let chained_bearers = concat!(
            "Authorization: Bearer ",
            "0123",
            "\n",
            "4567",
            "\nAuthorization: Bearer ",
            "9876",
            "\n",
            "5432"
        );
        let chained_bearers_out =
            sanitize_display_text(&redactor, chained_bearers, DEFAULT_MAX_DISPLAY_CHARS);
        let expected_chained_bearers = format!(
            "Authorization: Bearer [REDACTED:bearer_token:{}]: Bearer [REDACTED:bearer_token:{}]",
            sha256_prefix4(b"0123\n4567\nAuthorization"),
            sha256_prefix4(b"9876\n5432")
        );
        assert_eq!(chained_bearers_out, expected_chained_bearers);

        let gh_then_bearer = concat!(
            "ghp",
            "_",
            "0123456789abcdefghij",
            "\nAuthorization: Bearer ",
            "0123",
            "\n",
            "456789"
        );
        let gh_then_bearer_out =
            sanitize_display_text(&redactor, gh_then_bearer, DEFAULT_MAX_DISPLAY_CHARS);
        let expected_gh_then_bearer = format!(
            "[REDACTED:github_token:{}]: Bearer [REDACTED:bearer_token:{}]",
            sha256_prefix4(concat!("ghp", "_", "0123456789abcdefghij\nAuthorization").as_bytes()),
            sha256_prefix4(b"0123\n456789")
        );
        assert_eq!(gh_then_bearer_out, expected_gh_then_bearer);

        let env_then_quoted_pw = concat!(
            "API_KEY=",
            "superSecret",
            "\nPASSWORD=\"my",
            "\n",
            "Secret99\""
        );
        let env_then_quoted_pw_out =
            sanitize_display_text(&redactor, env_then_quoted_pw, DEFAULT_MAX_DISPLAY_CHARS);
        let expected_env_then_quoted_pw = format!(
            "API_KEY=[REDACTED:env_secret:{}]\"[REDACTED:env_secret:{}]\"",
            sha256_prefix4(b"superSecret\nPASSWORD="),
            sha256_prefix4(b"my\nSecret99")
        );
        assert_eq!(env_then_quoted_pw_out, expected_env_then_quoted_pw);

        let env_then_trunc_pem = concat!(
            "API_KEY=",
            "superSecret",
            "\n-----BEGIN RSA \tPRIVATE ",
            "KEY-----\n",
            "MIIEtruncatedbase64secret",
            "0123456789=="
        );
        let env_then_trunc_pem_out =
            sanitize_display_text(&redactor, env_then_trunc_pem, DEFAULT_MAX_DISPLAY_CHARS);
        let expected_env_then_trunc_pem = format!(
            "API_KEY=[REDACTED:pem_private_key:{}]",
            sha256_prefix4(
                concat!(
                    "superSecret\n-----BEGIN RSA \tPRIVATE ",
                    "KEY-----\nMIIEtruncatedbase64secret0123456789=="
                )
                .as_bytes()
            )
        );
        assert_eq!(env_then_trunc_pem_out, expected_env_then_trunc_pem);

        let gh_then_dsn = concat!(
            "ghp",
            "_",
            "0123456789abcdefghij",
            "\npostgres://admin:",
            "pass",
            "\t",
            "word@db/app"
        );
        let gh_then_dsn_out =
            sanitize_display_text(&redactor, gh_then_dsn, DEFAULT_MAX_DISPLAY_CHARS);
        let expected_gh_then_dsn = format!(
            "[REDACTED:github_token:{}]://admin:[REDACTED:db_password:{}]@db/app",
            sha256_prefix4(concat!("ghp", "_", "0123456789abcdefghij\npostgres").as_bytes()),
            sha256_prefix4(b"pass\tword")
        );
        assert_eq!(gh_then_dsn_out, expected_gh_then_dsn);

        // Same-rule overlapping reprobes across stripped controls must leave zero leaked bytes.
        let gh_then_ghpat = concat!(
            "ghp",
            "_",
            "0123456789abcdefghij",
            "\n",
            "github_pat_",
            "0123456789",
            "\t",
            "012345678901"
        );
        assert_eq!(
            sanitize_display_text(&redactor, gh_then_ghpat, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "[REDACTED:github_token:{}]",
                sha256_prefix4(gh_then_ghpat.as_bytes())
            )
        );

        let gh_then_gh = concat!(
            "ghp",
            "_",
            "0123456789abcdefghij",
            "\n",
            "ghp",
            "_",
            "0123456789",
            "\t",
            "0123456789"
        );
        assert_eq!(
            sanitize_display_text(&redactor, gh_then_gh, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "[REDACTED:github_token:{}]",
                sha256_prefix4(gh_then_gh.as_bytes())
            )
        );

        let stripe_then_stripe = concat!(
            "sk_live_",
            "0123456789abcdef",
            "\n",
            "sk_live_",
            "98765432",
            "\t",
            "10fedcba"
        );
        assert_eq!(
            sanitize_display_text(&redactor, stripe_then_stripe, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "[REDACTED:stripe_key:{}]",
                sha256_prefix4(stripe_then_stripe.as_bytes())
            )
        );

        let jwt_then_jwt = concat!(
            "eyJaaaaaa.bbbbbb.cccccc",
            "\n",
            "eyJddd",
            "\t",
            "ddd.eeeeee.ffffff"
        );
        assert_eq!(
            sanitize_display_text(&redactor, jwt_then_jwt, DEFAULT_MAX_DISPLAY_CHARS),
            format!("[REDACTED:jwt:{}]", sha256_prefix4(jwt_then_jwt.as_bytes()))
        );

        let bearer_then_bearer = concat!(
            "Authorization: Bearer ",
            "01234567",
            "\nBearer ",
            "9876",
            "\t",
            "5432"
        );
        assert_eq!(
            sanitize_display_text(&redactor, bearer_then_bearer, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "Authorization: Bearer [REDACTED:bearer_token:{}] [REDACTED:bearer_token:{}]",
                sha256_prefix4(b"01234567\nBearer"),
                sha256_prefix4(b"9876\t5432")
            )
        );

        let bearer_with_eq = concat!(
            "Authorization: Bearer ",
            "0123=4567",
            "\n",
            "SUPERSECRET999"
        );
        assert_eq!(
            sanitize_display_text(&redactor, bearer_with_eq, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "Authorization: Bearer [REDACTED:bearer_token:{}]",
                sha256_prefix4(b"0123=4567\nSUPERSECRET999")
            )
        );

        let short_akia_then_akia = concat!(
            "AKIA",
            "0123456789AB",
            "\n",
            "AKIA",
            "\t",
            "9876543210FEDCBA"
        );
        assert_eq!(
            sanitize_display_text(&redactor, short_akia_then_akia, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "[REDACTED:aws_key:{}]",
                sha256_prefix4(short_akia_then_akia.as_bytes())
            )
        );

        let unclosed_quote_then_pw = concat!(
            "API_KEY=\"unclosed",
            "\n",
            "PASSWORD=\"SUPER",
            "\n",
            "SECRET99\""
        );
        assert_eq!(
            sanitize_display_text(&redactor, unclosed_quote_then_pw, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "API_KEY=\"[REDACTED:env_secret:{}]\"[REDACTED:env_secret:{}]\"",
                sha256_prefix4(b"unclosed\nPASSWORD="),
                sha256_prefix4(b"SUPER\nSECRET99")
            )
        );

        let env_then_spaced_pw = concat!("API_KEY=", "val1", "\nPASSWORD= ", "se", "\n", "cret99");
        assert_eq!(
            sanitize_display_text(&redactor, env_then_spaced_pw, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "API_KEY=[REDACTED:env_secret:{}] [REDACTED:env_secret:{}]",
                sha256_prefix4(b"val1\nPASSWORD="),
                sha256_prefix4(b"se\ncret99")
            )
        );

        // Exact overlapping `aws_key` and multi-segment `jwt` scanners must catch every overlap.
        let akia_asia_overlap = concat!(
            "AKIA",
            "0123456789AB",
            "\n",
            "AKIA",
            "\t",
            "SIA1234567890123"
        );
        assert_eq!(
            sanitize_display_text(&redactor, akia_asia_overlap, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "[REDACTED:aws_key:{}]",
                sha256_prefix4(akia_asia_overlap.as_bytes())
            )
        );

        let triple_akia_overlap = concat!(
            "AKIA",
            "01234567",
            "AKIA",
            "\n",
            "AKIA",
            "\t",
            "9876543210FE"
        );
        assert_eq!(
            sanitize_display_text(&redactor, triple_akia_overlap, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "[REDACTED:aws_key:{}]",
                sha256_prefix4(triple_akia_overlap.as_bytes())
            )
        );

        let multi_eyj_jwt_sig = concat!(
            "eyJaaaaaa.eyJbbbbbb.aaeyJ",
            "\t",
            "cccccc.SUPERSECRET_SIGNATURE"
        );
        assert_eq!(
            sanitize_display_text(&redactor, multi_eyj_jwt_sig, DEFAULT_MAX_DISPLAY_CHARS),
            format!(
                "[REDACTED:jwt:{}]",
                sha256_prefix4(multi_eyj_jwt_sig.as_bytes())
            )
        );

        let four_seg_jwt = concat!("eyJaaaaaa.eyJbbbbbb.eyJcccccc", "\n", ".dddddd");
        assert_eq!(
            sanitize_display_text(&redactor, four_seg_jwt, DEFAULT_MAX_DISPLAY_CHARS),
            format!("[REDACTED:jwt:{}]", sha256_prefix4(four_seg_jwt.as_bytes()))
        );

        let capped = sanitize_display_text(&redactor, &"é".repeat(500), 32);
        assert_eq!(capped.chars().count(), 32);

        let fail_closed = sanitize_display_text_opt(None, token, DEFAULT_MAX_DISPLAY_CHARS);
        assert_eq!(fail_closed, REDACTOR_UNAVAILABLE_PLACEHOLDER);
        assert!(!fail_closed.contains(token));
        Ok(())
    }
}

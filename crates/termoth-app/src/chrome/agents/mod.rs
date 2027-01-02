//! Agents: a menu of pages beside the page, with the message box docked under it.

mod activity;
mod agent_page;
mod approvals;
mod composer;
mod composer_bar;
mod forget;
mod model;
mod nav;
mod overview;
mod peer_model;
mod peer_row;
mod peer_view;
mod peers;
#[cfg(test)]
mod tests;
mod widgets;

use std::fmt;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, ScrollHandle,
    Size, StatefulInteractiveElement, Styled, WindowTextSystem, div, px,
};
use termoth_protocol::PaneId;
use termoth_ui::TermothTheme;

pub use composer::{
    ComposerInputOutcome, ComposerPasteError, MAX_COMPOSER_DRAFT_BYTES, append_composer_input,
    append_composer_paste, sanitize_composer_input, sanitize_composer_paste,
    validate_composer_send_target,
};
pub use model::{
    AgentPageCounts, AgentSessionItem, AgentTimelineItem, AgentViewActions, AgentViewModel,
    filter_inline_approvals,
};
pub use peer_model::{
    AgentPeerItem, AskedQuestion, PeerAction, PeerGroups, PeerLink, clickable_peer_keys,
    effective_peer_filter, forgettable_shown_keys, group_peers, offers_account_resume,
    offline_group_shown, peer_action, resume_refusal_text, step_peer_cursor,
};
pub use peer_view::{PeerCursorView, PeerListArea};

use crate::chrome::asks_hub::render_feedback_banner;
use crate::chrome::chrome_hairline;
use crate::chrome::panel_resize::PanelBorder;
use crate::chrome::scroll_hint::scroll_fade;

/// Shown for the person to run: Termoth installs and runs nothing.
pub const MTHOP_INSTALL_COMMAND: &str = "npm install -g mthop";

/// The widest a page and the message box grow.
const PAGE_MAX_PX: f32 = 720.0;
/// Under this width the menu is a rail of icons: its narrowest and the page's narrowest.
const RAIL_BELOW_PX: f32 = 700.0;
/// Under this page width labels are shortened.
const NARROW_PX: f32 = 520.0;
/// Under this page width the words that the icons already say are dropped.
const TINY_PX: f32 = 420.0;

/// Under this view height the page takes less room, so that the first card and its buttons show
/// whole.
const SHORT_PX: f32 = 460.0;

/// Whether a page `width` wide in a view `height` high is drawn compact: smaller heading, less
/// space and one line of risk reason.
fn is_compact(width: f32, height: f32) -> bool {
    width < NARROW_PX || height < SHORT_PX
}

/// A page of Agents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AgentsPage {
    #[default]
    Overview,
    Activity,
    Peers,
    /// One terminal's page, under Overview in the menu.
    Agent(PaneId),
}

impl AgentsPage {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Overview | Self::Agent(_) => "Overview",
            Self::Activity => "Activity",
            Self::Peers => "Peers",
        }
    }

    /// The entry of the menu that stays selected on this page.
    #[must_use]
    pub const fn entry(self) -> Self {
        match self {
            Self::Agent(_) => Self::Overview,
            page => page,
        }
    }

    /// The page `back` or forward from this one in the menu, going round at the ends.
    #[must_use]
    pub const fn step(self, back: bool) -> Self {
        match (self.entry(), back) {
            (Self::Overview, false) | (Self::Peers, true) => Self::Activity,
            (Self::Activity, false) | (Self::Overview, true) => Self::Peers,
            (Self::Peers, false) | (Self::Activity, true) | (Self::Agent(_), _) => Self::Overview,
        }
    }
}

const fn plural_noun(count: usize, singular: &'static str, plural: &'static str) -> &'static str {
    if count == 1 { singular } else { plural }
}

/// Where Agents draws: the region it fills and the window's text system, which measures the
/// peer rows.
pub struct AgentViewFrame<'a> {
    pub size: Size<Pixels>,
    pub text_system: &'a WindowTextSystem,
}

impl fmt::Debug for AgentViewFrame<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentViewFrame")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Whether neither the menu nor the Peers page has a filter to draw, `region` wide.
#[must_use]
pub fn hides_peer_filter(region: f32, peers: usize) -> bool {
    region < RAIL_BELOW_PX && peers == 0
}

/// Whether the page fades its edges. Not over an open exact command: its last line may be the
/// dangerous one, and the block says how much of it is shown.
fn fades_page(page: AgentsPage, mut cards_open: impl Iterator<Item = bool>) -> bool {
    matches!(page, AgentsPage::Activity | AgentsPage::Peers) || !cards_open.any(|open| open)
}

/// Renders Agents inside the main workspace region, between the command header and the status
/// footer.
#[must_use]
pub fn render_agent_view(
    theme: &TermothTheme,
    model: &AgentViewModel,
    frame: AgentViewFrame<'_>,
    nav_scroll: &ScrollHandle,
    page_scroll: &ScrollHandle,
    nav_border: &PanelBorder,
    actions: &AgentViewActions,
) -> AnyElement {
    let region = f32::from(frame.size.width);
    let rail = region < RAIL_BELOW_PX;
    let nav_width = if rail {
        crate::chrome::side_menu::COMPACT_WIDTH_PX
    } else {
        nav_border.width
    };
    let column = (region - nav_width).max(0.0);
    let pad = if column < NARROW_PX + 64.0 {
        14.0
    } else {
        32.0
    };
    let width = (column - pad * 2.0).clamp(0.0, PAGE_MAX_PX);

    // From the size of the view alone, so that nothing drawn can change it back.
    let compact = is_compact(width, f32::from(frame.size.height));
    let (parts, decision_bar) = match model.page {
        AgentsPage::Overview => {
            overview::overview(theme, model, (width, compact), page_scroll, actions)
        }
        AgentsPage::Agent(pane) => {
            agent_page::agent_page(theme, model, pane, (width, compact), page_scroll, actions)
        }
        AgentsPage::Activity => (
            activity::activity(theme, model, (width, compact), actions),
            None,
        ),
        AgentsPage::Peers => {
            let list = peers::PeerListFrame {
                width,
                compact,
                text_system: frame.text_system,
                scroll: page_scroll,
            };
            (peers::peers(theme, model, &list, rail, actions), None)
        }
    };
    let feedback = model.feedback.as_ref().map(|feedback| {
        render_feedback_banner(
            theme,
            feedback,
            "agent-view",
            false,
            Rc::clone(&actions.on_dismiss_feedback),
        )
        .px(px(10.0))
        .rounded(px(6.0))
        .border_1()
    });
    let (top, gap) = if compact { (10.0, 8.0) } else { (18.0, 11.0) };
    let page = div()
        .w(px(width))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(gap))
        .children(parts);
    let scroll = div()
        .id("agent-view-stream-scroll")
        .size_full()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .track_scroll(page_scroll)
        .pt(px(top))
        .pb(px(24.0))
        .flex()
        .flex_col()
        .items_center()
        .child(page);

    let content = div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            div()
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .child(scroll)
                .children(
                    fades_page(
                        model.page,
                        model.inline_approvals.iter().map(|ask| ask.expanded),
                    )
                    .then(|| scroll_fade(page_scroll, theme.colors.noite, px(0.0))),
                )
                // Over the foot of the page, so that a decision moves nothing.
                .children(feedback.map(|band| {
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(8.0))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .w(px(width))
                                .rounded(px(6.0))
                                .bg(theme.colors.noite)
                                .occlude()
                                .child(band),
                        )
                })),
        )
        // The bar's buttons stand on the same edges as the cards.
        .children(decision_bar.map(|bar| {
            div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .justify_center()
                .bg(theme.colors.carvao)
                .border_t_1()
                .border_color(chrome_hairline(theme))
                // A narrow bar keeps the whole column, so that its buttons stay on one row.
                .child(
                    bar.border_t_0()
                        .when(width >= NARROW_PX, |bar| bar.w(px(width))),
                )
        }))
        .child(composer_bar::composer_bar(theme, model, column, actions));

    let mut columns = div()
        .relative()
        .size_full()
        .flex()
        .flex_row()
        .overflow_hidden()
        .child(nav::nav(theme, model, nav_width, rail, nav_scroll, actions))
        .child(content);
    if !rail {
        columns = nav_border.track(columns.child(nav_border.handle(theme)));
    }
    let on_blur = Rc::clone(&actions.on_blur_composer);
    div()
        .id("termoth-agent-view")
        .size_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .bg(theme.colors.noite)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            on_blur(window, cx);
        })
        .child(columns)
        .into_any_element()
}

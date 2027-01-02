//! The pane header of a terminal that runs an agent: who is there and what it is doing.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, Entity, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, ease_out_quint, px,
};
use termoth_protocol::PaneId;
use termoth_theme::CursorState;
use termoth_ui::{SessionBadgeKind, TermothTheme};

use crate::agent_panes::AgentState;
use crate::chrome::resume_header::{CLOSE_WIDTH, PaneControls};
use crate::chrome::sidebar::waiting_chip;
use crate::chrome::{UiCallback, mono_metric_font, text_tooltip, ui_label_font};
use crate::workspace_view::unix_now_ms;

/// What the header of one terminal says about its agent.
#[derive(Debug, Clone)]
pub struct AgentHeader {
    /// Already cleaned and cut.
    pub name: SharedString,
    pub kind: SessionBadgeKind,
    pub state: Option<AgentState>,
    /// The time worked, while [`AgentState::Working`].
    pub clock: Option<Entity<ElapsedClock>>,
}

/// The one tick of every [`ElapsedClock`], at each whole second of the wall clock, so that many
/// clocks draw the window once. It is armed by a clock being drawn, and stops when none is.
#[derive(Debug, Default)]
pub struct ClockTick {
    task: Option<Task<()>>,
}

impl ClockTick {
    fn arm(&mut self, cx: &mut Context<Self>) {
        if self.task.is_some() {
            return;
        }
        let rest = Duration::from_millis(1_000 - unix_now_ms() % 1_000);
        self.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(rest).await;
            let _ = this.update(cx, |tick, cx| {
                tick.task = None;
                cx.notify();
            });
        }));
    }
}

/// How long the agent has worked, by the wall clock, so that sleep counts.
#[derive(Debug)]
pub struct ElapsedClock {
    since_ms: u64,
    tick: Entity<ClockTick>,
    _on_tick: Subscription,
}

impl ElapsedClock {
    #[must_use]
    pub fn new(since_ms: u64, tick: Entity<ClockTick>, cx: &mut Context<Self>) -> Self {
        let on_tick = cx.observe(&tick, |_, _, cx| cx.notify());
        Self {
            since_ms,
            tick,
            _on_tick: on_tick,
        }
    }
}

impl Render for ElapsedClock {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tick.update(cx, ClockTick::arm);
        // Counted in whole seconds of the wall clock, so that every clock changes on the tick.
        // Zero, never less, while a clock set back is behind the start.
        let secs = (unix_now_ms() / 1_000).saturating_sub(self.since_ms / 1_000);
        SharedString::from(match secs {
            0..60 => format!("{secs}s"),
            60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
            _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
        })
    }
}

/// How much of the state's wording fits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wording {
    Full,
    Short,
    /// `!`, for a wait in the narrowest panes.
    Mark,
}

const fn label(state: AgentState, wording: Wording) -> &'static str {
    match (state, wording) {
        (AgentState::NeedsApproval, Wording::Full) => "Needs approval",
        (AgentState::NeedsApproval, Wording::Short) => "Approval",
        (AgentState::WaitingForYou, Wording::Full) => "Waiting for you",
        (AgentState::WaitingForYou, Wording::Short) => "Waiting",
        (AgentState::NeedsApproval | AgentState::WaitingForYou, Wording::Mark) => "!",
        (AgentState::Working, _) => "Working",
        (AgentState::Idle, _) => "Idle",
    }
}

/// Padding, the round icon and its gap.
const ALWAYS_SHOWN_WIDTH: f32 = 16.0 + 18.0 + 6.0;
const NAME_CHAR_WIDTH: f32 = 6.6;
const SMALL_CHAR_WIDTH: f32 = 6.3;
/// Room for `59m 59s`.
const CLOCK_WIDTH: f32 = 46.0;
const GAP: f32 = 6.0;
/// The start of a name.
pub(crate) const START_OF_NAME_WIDTH: f32 = 24.0;
/// A longer name is cut before the tool or the time gives way for it.
const KEPT_NAME_WIDTH: f32 = 96.0;
/// The widest short state, which the grip and the split controls leave room for whatever the
/// state is, so that no state change moves the icon and the name.
const WIDEST_SHORT_STATE: f32 = 8.0 * SMALL_CHAR_WIDTH + 12.0 + GAP;

/// What an [`AgentHeader`] shows in the width it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentFit {
    pub controls: PaneControls,
    tool: bool,
    clock: bool,
    wording: Wording,
    /// `false` leaves a state that asks for nothing to the icon's dot.
    state: bool,
}

impl AgentHeader {
    fn state_width(&self, wording: Wording) -> f32 {
        self.state.map_or(0.0, |state| {
            let chip = if state == AgentState::NeedsApproval {
                12.0
            } else {
                0.0
            };
            label(state, wording).len() as f32 * SMALL_CHAR_WIDTH + chip + GAP
        })
    }

    /// What gives way, in order: the tool's name, the time, then the end of the name. The split
    /// controls and the state's wording follow in the narrowest panes; the state itself stays.
    #[must_use]
    pub fn fit(&self, width: f32, lone: bool) -> AgentFit {
        let room = width - ALWAYS_SHOWN_WIDTH;
        let (controls, taken) = if lone {
            (PaneControls::default(), 0.0)
        } else {
            let spare = room - START_OF_NAME_WIDTH - WIDEST_SHORT_STATE - CLOSE_WIDTH;
            let controls = PaneControls::fit(spare);
            (controls, CLOSE_WIDTH + controls.width())
        };
        let room = room - taken;
        let wording = [Wording::Full, Wording::Short]
            .into_iter()
            .find(|&wording| room >= START_OF_NAME_WIDTH + self.state_width(wording))
            .unwrap_or(Wording::Mark);
        let name = (self.name.chars().count() as f32 * NAME_CHAR_WIDTH).min(KEPT_NAME_WIDTH);
        let mut used = name + self.state_width(wording);
        if self.clock.is_some() {
            used += CLOCK_WIDTH + GAP;
        }
        let clock = self.clock.is_some() && room >= used;
        let tool = room >= used + self.kind.label().len() as f32 * SMALL_CHAR_WIDTH + GAP;
        AgentFit {
            controls,
            tool,
            clock,
            wording,
            // The focus border takes 2 of the room.
            state: matches!(
                self.state,
                Some(AgentState::NeedsApproval | AgentState::WaitingForYou)
            ) || room - 2.0 >= self.state_width(wording),
        }
    }

    /// The colour of the icon's dot; an unknown state claims none.
    #[must_use]
    pub const fn cursor_state(&self) -> CursorState {
        match self.state {
            Some(AgentState::NeedsApproval | AgentState::WaitingForYou) => CursorState::NeedsYou,
            Some(AgentState::Working) => CursorState::Working,
            Some(AgentState::Idle) | None => CursorState::Idle,
        }
    }
}

/// The text and state that take the title's place in the header.
#[must_use]
pub fn render_agent_items(
    theme: &TermothTheme,
    pane_id: PaneId,
    header: &AgentHeader,
    fit: AgentFit,
    on_open_ask: &UiCallback<PaneId>,
    is_focused: bool,
) -> AnyElement {
    let (label_font, _, _) = ui_label_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let id = pane_id.0;
    let tool = header.kind.label();
    let whole = match header.state {
        Some(state) => format!("{} · {tool} · {}", header.name, label(state, Wording::Full)),
        None => format!("{} · {tool}", header.name),
    };
    let quiet = theme.colors.apagado;
    let row = div()
        .flex_1()
        .min_w(px(0.0))
        .h(px(20.0))
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GAP))
        .font(label_font)
        .text_size(px(12.0))
        .line_height(px(16.0))
        .child(
            div()
                .id(SharedString::from(format!("agent-text-{id}")))
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(GAP))
                .tooltip(text_tooltip(theme, vec![SharedString::from(whole)]))
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(if is_focused {
                            theme.colors.papel
                        } else {
                            quiet
                        })
                        .child(header.name.clone()),
                )
                .children(fit.tool.then(|| {
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.0))
                        .text_color(quiet)
                        .child(tool)
                })),
        );
    let Some(state) = header.state.filter(|_| fit.state) else {
        return row.into_any_element();
    };
    let text = label(state, fit.wording);
    let shown: AnyElement = if state == AgentState::NeedsApproval {
        let on_open_ask = Rc::clone(on_open_ask);
        waiting_chip(
            theme,
            SharedString::from(format!("agent-ask-{id}")),
            text.to_owned(),
            "Needs approval. Click to see the ask".to_owned(),
        )
        // Pressing it must neither start a header drag nor move the focus.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_open_ask(pane_id, window, cx);
        })
        .into_any_element()
    } else {
        div()
            .flex_shrink_0()
            .text_size(px(11.0))
            .text_color(if state == AgentState::WaitingForYou {
                theme.colors.cursor
            } else {
                quiet
            })
            .child(text)
            .into_any_element()
    };
    let state_el = div()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GAP))
        .child(shown)
        .children(header.clock.clone().filter(|_| fit.clock).map(|clock| {
            div()
                .w(px(CLOCK_WIDTH))
                .flex_shrink_0()
                // Ends where every other state ends, and grows to the left as it counts.
                .flex()
                .justify_end()
                .font(metric_font)
                .text_size(px(11.0))
                .text_color(quiet)
                .child(clock)
        }));
    let state_el = if theme.source.reduced_motion {
        state_el.into_any_element()
    } else {
        state_el
            .with_animation(
                SharedString::from(format!("agent-state-{id}-{state:?}")),
                Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                |el, delta| el.opacity(delta),
            )
            .into_any_element()
    };
    row.child(state_el).into_any_element()
}

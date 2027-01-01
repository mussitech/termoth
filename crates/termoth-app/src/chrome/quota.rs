//! What is left of each account's plan, and the choice of an account to resume a session on.

use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, ScrollHandle, SharedString, Size, Stateful, StatefulInteractiveElement,
    Styled, div, ease_out_quint, px, relative,
};
use termoth_protocol::{CodingAgent, MthopQuotaEntry, MthopQuotaWindow, MthopResumeRequest};
use termoth_ui::TermothTheme;

use crate::chrome::agent_view::PeerCursorView;
use crate::chrome::asks_hub::format_age;
use crate::chrome::steady_press::steady_press;
use crate::chrome::{
    UiAction, UiCallback, caption_font, mono_metric_font, overlay_hairline, text_tooltip,
    ui_body_font, ui_label_font, ui_semibold_font,
};

/// A limit with this percent left or less is labelled.
const LOW_PERCENT: u8 = 10;
const SHEET_WIDTH_PX: f32 = 520.0;
/// One height for every state, so that nothing moves when a reading arrives.
const SHEET_HEIGHT_PX: f32 = 460.0;
const SHEET_MARGIN_PX: f32 = 16.0;

/// One limit of an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaLimit {
    pub group: String,
    pub window: MthopQuotaWindow,
    pub percent_left: Option<u8>,
    pub resets_at_ms: Option<u64>,
    pub resets: String,
}

impl QuotaLimit {
    /// `None` also once the window has reset: what is left now waits for the next reading.
    #[must_use]
    pub fn percent_left_at(&self, now_ms: u64) -> Option<u8> {
        self.percent_left
            .filter(|_| self.resets_at_ms.is_none_or(|at| at > now_ms))
    }
}

/// One account of one tool, with all its limits.
#[derive(Clone, PartialEq, Eq)]
pub struct QuotaAccount {
    pub name: String,
    pub tool: String,
    pub selectable: bool,
    pub limits: Vec<QuotaLimit>,
    pub error: Option<String>,
}

/// Neither the account nor what is left of it.
impl fmt::Debug for QuotaAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuotaAccount").finish_non_exhaustive()
    }
}

impl QuotaAccount {
    /// What is left of the limit that stops the account first. `None` when no percent is known.
    #[must_use]
    pub fn percent_left(&self, now_ms: u64) -> Option<u8> {
        self.limits
            .iter()
            .filter_map(|limit| limit.percent_left_at(now_ms))
            .min()
    }

    #[must_use]
    pub fn is_low(&self, now_ms: u64) -> bool {
        self.percent_left(now_ms).is_some_and(is_low)
    }
}

const fn is_low(percent: u8) -> bool {
    percent <= LOW_PERCENT
}

/// The entries as accounts, by tool and then name.
#[must_use]
pub fn group_accounts(entries: &[MthopQuotaEntry]) -> Vec<QuotaAccount> {
    let mut accounts: Vec<QuotaAccount> = Vec::new();
    for entry in entries {
        let found = accounts
            .iter()
            .position(|account| account.tool == entry.tool && account.name == entry.account);
        let at = found.unwrap_or_else(|| {
            accounts.push(QuotaAccount {
                name: entry.account.clone(),
                tool: entry.tool.clone(),
                selectable: entry.selectable,
                limits: Vec::new(),
                error: None,
            });
            accounts.len() - 1
        });
        let Some(account) = accounts.get_mut(at) else {
            continue;
        };
        account.selectable &= entry.selectable;
        if account.error.is_none() {
            account.error.clone_from(&entry.error);
        }
        if let Some(window) = entry.window {
            account.limits.push(QuotaLimit {
                group: entry.group.clone(),
                window,
                percent_left: entry.percent_left,
                resets_at_ms: entry.resets_at_ms,
                resets: entry.resets.clone(),
            });
        }
    }
    accounts.sort_by(|a, b| (&a.tool, &a.name).cmp(&(&b.tool, &b.name)));
    accounts
}

/// The accounts a session of `tool` can be resumed on: the one with most left first, then those
/// of which nothing is known, then those that reported an error. The order is the one the reading
/// gave, never the clock's: a limit that resets later must not move an account under the keys.
#[must_use]
pub fn accounts_to_resume_on(answer: &QuotaAnswer, tool: CodingAgent) -> Vec<&QuotaAccount> {
    let QuotaAnswer::Read {
        read_at_ms,
        accounts,
        ..
    } = answer
    else {
        return Vec::new();
    };
    let mut usable: Vec<&QuotaAccount> = accounts
        .iter()
        .filter(|account| {
            account.selectable && CodingAgent::from_process_name(&account.tool) == Some(tool)
        })
        .collect();
    usable.sort_by(|a, b| {
        b.percent_left(*read_at_ms)
            .cmp(&a.percent_left(*read_at_ms))
            .then_with(|| a.error.is_some().cmp(&b.error.is_some()))
            .then_with(|| a.name.cmp(&b.name))
    });
    usable
}

/// How many accounts of `tool` are left out of that choice: their names cannot be given back
/// to the daemon.
fn accounts_left_out(answer: &QuotaAnswer, tool: CodingAgent) -> usize {
    answer
        .accounts()
        .iter()
        .filter(|account| {
            !account.selectable && CodingAgent::from_process_name(&account.tool) == Some(tool)
        })
        .count()
}

/// The latest answer about the quota.
#[derive(Debug, Default)]
pub enum QuotaAnswer {
    #[default]
    Unread,
    Read {
        read_at_ms: u64,
        accounts: Vec<QuotaAccount>,
        /// Why the latest refresh brought no newer reading.
        failure: Option<SharedString>,
    },
    NotInstalled,
    TooOld,
    Failed(SharedString),
    /// The daemon is too old to say.
    Unsupported,
}

impl QuotaAnswer {
    #[must_use]
    pub fn accounts(&self) -> &[QuotaAccount] {
        match self {
            Self::Read { accounts, .. } => accounts,
            _ => &[],
        }
    }

    /// What is known once `next` is in: a refresh that fails keeps the reading there is.
    #[must_use]
    pub fn followed_by(self, next: Self) -> Self {
        match (self, next) {
            (
                Self::Read {
                    read_at_ms,
                    accounts,
                    ..
                },
                Self::Failed(reason),
            ) => Self::Read {
                read_at_ms,
                accounts,
                failure: Some(reason),
            },
            (_, next) => next,
        }
    }
}

/// The session an account is being chosen for.
pub struct ResumeChoice {
    pub session: MthopResumeRequest,
    pub name: SharedString,
    pub tool: CodingAgent,
    /// The account the session is on, when the daemon says.
    pub current: Option<String>,
    /// Asked of the daemon, not yet answered.
    pub sent: bool,
    /// Why it was not resumed, or that it is taking long.
    pub notice: Option<SharedString>,
}

impl fmt::Debug for ResumeChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResumeChoice")
            .field("sent", &self.sent)
            .finish_non_exhaustive()
    }
}

/// What the keys are on in the sheet.
#[derive(Clone, PartialEq, Eq)]
pub enum QuotaFocus {
    Account(String),
    Refresh,
    Close,
}

impl fmt::Debug for QuotaFocus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Account(_) => "Account",
            Self::Refresh => "Refresh",
            Self::Close => "Close",
        })
    }
}

#[derive(Debug)]
pub struct QuotaSheetView<'a> {
    pub answer: &'a QuotaAnswer,
    pub reading: bool,
    pub now_ms: u64,
    pub focus: QuotaFocus,
    /// `None` for the overview of all accounts.
    pub choice: Option<&'a ResumeChoice>,
    /// Notes where the focused account's row lands, and scrolls to it when asked.
    pub row: &'a PeerCursorView,
    pub other_resume_pending: bool,
}

pub struct QuotaSheetActions {
    pub on_close: UiAction,
    pub on_refresh: UiAction,
    pub on_pick: UiCallback<String>,
}

impl fmt::Debug for QuotaSheetActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuotaSheetActions").finish_non_exhaustive()
    }
}

fn tool_label(tool: &str) -> SharedString {
    match CodingAgent::from_process_name(tool) {
        Some(tool) => agent_label(tool).into(),
        None if tool.is_empty() => "Other".into(),
        None => tool.to_owned().into(),
    }
}

const fn agent_label(tool: CodingAgent) -> &'static str {
    match tool {
        CodingAgent::Claude => "Claude",
        CodingAgent::Antigravity => "Antigravity",
        CodingAgent::Codex => "Codex",
    }
}

const fn window_label(window: MthopQuotaWindow) -> &'static str {
    match window {
        MthopQuotaWindow::FiveHours => "5 hours",
        MthopQuotaWindow::Week => "Week",
        MthopQuotaWindow::Other => "Other limit",
    }
}

/// The group, cut when it is long, and the window, which always shows. A label with a group
/// says both whole in its tooltip.
fn limit_name(theme: &TermothTheme, id: SharedString, limit: &QuotaLimit) -> Stateful<Div> {
    let window = window_label(limit.window);
    let name = div()
        .id(id)
        .w(px(108.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .gap(px(3.0));
    if limit.group.is_empty() {
        return name.child(window);
    }
    name.child(
        div()
            .min_w(px(0.0))
            .truncate()
            .child(SharedString::from(limit.group.clone())),
    )
    .child(div().flex_shrink_0().child(format!("· {window}")))
    .tooltip(text_tooltip(
        theme,
        vec![SharedString::from(format!("{} · {window}", limit.group))],
    ))
}

/// When the limit is full again, in plain words; empty when nothing says.
fn reset_words(limit: &QuotaLimit, now_ms: u64) -> String {
    let Some(at) = limit.resets_at_ms else {
        return if limit.resets.is_empty() {
            String::new()
        } else {
            format!("resets {}", limit.resets)
        };
    };
    let minutes = Duration::from_millis(at.saturating_sub(now_ms))
        .as_secs()
        .div_ceil(60);
    let (days, hours, rest) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    match (days, hours) {
        _ if minutes == 0 => "reset since this reading".to_owned(),
        (0, 0) => format!("resets in {rest} min"),
        (0, _) => format!("resets in {hours} h {rest} min"),
        (1, _) => format!("resets in 1 day {hours} h"),
        _ => format!("resets in {days} days {hours} h"),
    }
}

/// Why the refresh of the reading on screen failed, once no other one is running.
fn refresh_failure<'a>(view: &QuotaSheetView<'a>) -> Option<&'a SharedString> {
    match view.answer {
        QuotaAnswer::Read { failure, .. } if !view.reading => failure.as_ref(),
        _ => None,
    }
}

fn reading_age(view: &QuotaSheetView<'_>) -> SharedString {
    if view.reading {
        return "Reading…".into();
    }
    let QuotaAnswer::Read { read_at_ms, .. } = view.answer else {
        return SharedString::default();
    };
    match format_age(view.now_ms, *read_at_ms).as_deref() {
        Some("now") => "Read just now".into(),
        Some(age) => format!("Read {age} ago").into(),
        None => SharedString::default(),
    }
}

/// What stands in the list's place when there is no account to show.
fn empty_text(view: &QuotaSheetView<'_>, shown: usize) -> Option<SharedString> {
    let text: SharedString = match view.answer {
        QuotaAnswer::Unread if view.reading => {
            "Reading the quota… this can take up to a minute.".into()
        }
        QuotaAnswer::Unread => "Not connected to the daemon.".into(),
        QuotaAnswer::NotInstalled => "mthop is not installed, or not on your PATH.".into(),
        QuotaAnswer::TooOld => {
            "This mthop is too old to report quota. Update it with: mthop update".into()
        }
        QuotaAnswer::Failed(reason) => format!("Could not read the quota: {reason}").into(),
        QuotaAnswer::Unsupported => {
            "This daemon is too old to read quota. Restart it to update.".into()
        }
        QuotaAnswer::Read { .. } if shown > 0 => return None,
        QuotaAnswer::Read { .. } => match view.choice {
            Some(choice) => format!(
                "mthop reports no {} account a session can be resumed on.",
                agent_label(choice.tool)
            )
            .into(),
            None => "mthop reported no account.".into(),
        },
    };
    Some(text)
}

fn low_label(theme: &TermothTheme) -> Div {
    let (cap_font, _, _) = caption_font(theme);
    div()
        .flex_shrink_0()
        .px(px(4.0))
        .rounded(theme.geometry.radius_compact)
        .bg(theme.colors.cursor.alpha(0.16))
        .border_1()
        .border_color(theme.colors.cursor.alpha(0.42))
        .font(cap_font)
        .text_size(px(10.0))
        .line_height(px(13.0))
        .text_color(theme.colors.cursor)
        .child("Low")
}

/// One window: its name, a thin bar, the number, a place for the label and the reset.
fn limit_line(theme: &TermothTheme, id: SharedString, limit: &QuotaLimit, now_ms: u64) -> Div {
    let (cap_font, _, _) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let percent = limit.percent_left_at(now_ms);
    let low = percent.is_some_and(is_low);
    let fill = f32::from(percent.unwrap_or_default().min(100)) / 100.0;
    let reset = reset_words(limit, now_ms);
    let reset =
        (!reset.is_empty()).then(|| cut_name(theme, format!("{id}-reset").into(), reset.into()));
    div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .font(cap_font)
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(theme.colors.apagado)
        .child(limit_name(theme, id, limit))
        .child(
            div()
                .flex_1()
                .min_w(px(32.0))
                .h(px(4.0))
                .rounded(theme.geometry.radius_pill)
                .bg(theme.colors.linha)
                .overflow_hidden()
                .child(div().h_full().w(relative(fill)).bg(if low {
                    theme.colors.cursor
                } else {
                    theme.colors.asa
                })),
        )
        .child(
            div()
                .w(px(58.0))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .font(metric_font)
                .text_color(theme.colors.texto)
                .child(SharedString::from(percent.map_or_else(
                    || "unknown".to_owned(),
                    |percent| format!("{percent}%"),
                ))),
        )
        .child(
            div()
                .w(px(30.0))
                .flex_shrink_0()
                .children(low.then(|| low_label(theme))),
        )
        .child(div().w(px(148.0)).flex_shrink_0().children(reset))
}

/// One line of text, cut when it is long, with all of it in its tooltip.
fn cut_name(theme: &TermothTheme, id: SharedString, name: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .truncate()
        .child(name.clone())
        .tooltip(text_tooltip(theme, vec![name]))
}

/// An account's name and its windows. `current` marks the one the session is on.
fn account_block(theme: &TermothTheme, account: &QuotaAccount, current: bool, now_ms: u64) -> Div {
    let (label_font, _, _) = ui_label_font(theme);
    let (cap_font, _, _) = caption_font(theme);
    let note = |text: String, color| {
        div()
            .w_full()
            .font(cap_font.clone())
            .text_size(px(11.0))
            .line_height(px(15.0))
            .text_color(color)
            .child(SharedString::from(text))
    };
    let id = format!("quota-account-{}\u{1f}{}", account.tool, account.name);
    let name = cut_name(theme, id.into(), account.name.clone().into())
        .font(label_font)
        .text_size(px(12.5))
        .line_height(px(16.0))
        .text_color(theme.colors.papel);
    // On the name's line, so that the mark changes no height.
    let mark = current.then(|| {
        div()
            .flex_shrink_0()
            .font(cap_font.clone())
            .text_size(px(11.0))
            .line_height(px(16.0))
            .text_color(theme.colors.texto)
            .child("this session's account")
    });
    let title = div()
        .w_full()
        .flex()
        .flex_row()
        .gap(px(8.0))
        .child(div().flex_1().min_w(px(0.0)).child(name))
        .children(mark);
    let mut block = div().w_full().flex().flex_col().gap(px(3.0)).child(title);
    for (index, limit) in account.limits.iter().enumerate() {
        let id = format!(
            "quota-limit-{}\u{1f}{}\u{1f}{index}",
            account.tool, account.name
        );
        block = block.child(limit_line(theme, id.into(), limit, now_ms));
    }
    if let Some(error) = &account.error {
        block = block.child(note(
            format!("Could not read this account: {error}"),
            theme.colors.erro,
        ));
    } else if account.limits.is_empty() {
        block = block.child(note("No limit reported".to_owned(), theme.colors.apagado));
    }
    block
}

fn header_button(
    theme: &TermothTheme,
    id: &'static str,
    label: &'static str,
    focused: bool,
    action: Option<&UiAction>,
) -> Stateful<Div> {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let button = div()
        .id(id)
        .h(px(24.0))
        .px(px(8.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .rounded(px(5.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(if focused {
            theme.colors.asa
        } else {
            theme.colors.linha
        })
        .font(cap_font)
        .text_size(cap_size)
        .line_height(cap_lh)
        .child(label);
    let Some(action) = action else {
        return button.text_color(theme.colors.apagado);
    };
    let action = Rc::clone(action);
    let hover_bg = theme.colors.linha.alpha(0.45);
    button
        .text_color(theme.colors.texto)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            action(window, cx);
        })
}

/// An opaque sheet over the view, one height in every state.
#[must_use]
pub fn render_quota_sheet(
    theme: &TermothTheme,
    viewport: Size<Pixels>,
    view: &QuotaSheetView<'_>,
    scroll: &ScrollHandle,
    actions: &QuotaSheetActions,
) -> AnyElement {
    let (title_font, _, _) = ui_semibold_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);

    let accounts: Vec<&QuotaAccount> = match view.choice {
        Some(choice) => accounts_to_resume_on(view.answer, choice.tool),
        None => view.answer.accounts().iter().collect(),
    };
    // The rows are the list's own children, so that the keys can scroll to one.
    let mut list = div()
        .id("quota-sheet-list")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .flex()
        .flex_col()
        .gap(px(6.0));
    if let Some(text) = empty_text(view, accounts.len()) {
        list = list.child(
            div()
                .w_full()
                .font(body_font.clone())
                .text_size(body_size)
                .line_height(body_lh)
                .text_color(theme.colors.texto)
                .child(text),
        );
    }
    let pickable = view
        .choice
        .is_some_and(|choice| !choice.sent && !view.other_resume_pending);
    let mut last_tool: Option<&str> = None;
    for account in accounts {
        let current = view
            .choice
            .is_some_and(|choice| choice.current.as_ref() == Some(&account.name));
        let block = account_block(theme, account, current, view.now_ms);
        let Some(choice) = view.choice else {
            let heading = (last_tool != Some(account.tool.as_str())).then(|| {
                div()
                    .font(cap_font.clone())
                    .text_size(px(10.5))
                    .line_height(px(14.0))
                    .text_color(theme.colors.apagado)
                    .child(tool_label(&account.tool))
            });
            last_tool = Some(account.tool.as_str());
            list = list.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .pb(px(6.0))
                    .children(heading)
                    .child(block),
            );
            continue;
        };
        let focused = view.focus == QuotaFocus::Account(account.name.clone());
        // Names the session and the account, so that the click guard starts again when
        // another account takes this place.
        let id = format!(
            "quota-sheet-account-{}\u{1f}{}\u{1f}{}",
            account.tool, choice.session.key, account.name
        );
        let mut row = div()
            .id(SharedString::from(id))
            .w_full()
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(theme.colors.noite)
            .border_1()
            .border_color(if focused {
                theme.colors.asa
            } else {
                theme.colors.linha
            })
            .child(block)
            .children(focused.then(|| view.row.probe(scroll)));
        if pickable {
            let on_pick = Rc::clone(&actions.on_pick);
            let name = account.name.clone();
            // No lighter: the muted and error labels stay at 4.5:1 or more on it.
            let hover_bg = theme.colors.grafite;
            row = row
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_pick(name.clone(), window, cx);
                })
                .child(steady_press());
        }
        list = list.child(row);
    }

    let title = match view.choice {
        Some(_) => "Resume on another account",
        None => "Account quota",
    };
    let age = div()
        .id("quota-sheet-age")
        .flex_shrink_0()
        .font(cap_font.clone())
        .text_size(cap_size)
        .line_height(cap_lh);
    let age = match refresh_failure(view) {
        Some(reason) => age
            .text_color(theme.colors.erro)
            .child(SharedString::from(format!(
                "{} · refresh failed",
                reading_age(view)
            )))
            .tooltip(text_tooltip(
                theme,
                vec![SharedString::from(format!(
                    "Could not refresh the quota: {reason}"
                ))],
            )),
        None => age
            .text_color(theme.colors.apagado)
            .child(reading_age(view)),
    };

    let header = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .font(title_font)
                .text_size(px(14.0))
                .line_height(px(20.0))
                .text_color(theme.colors.papel)
                .child(title),
        )
        .child(age)
        .child(header_button(
            theme,
            "quota-sheet-refresh",
            "Refresh",
            view.focus == QuotaFocus::Refresh,
            (!view.reading).then_some(&actions.on_refresh),
        ))
        .child(header_button(
            theme,
            "quota-sheet-close",
            "Close",
            view.focus == QuotaFocus::Close,
            Some(&actions.on_close),
        ));

    // Which session, and what came of choosing an account for it.
    let session = view.choice.map(|choice| {
        let (said, color) = match &choice.notice {
            // Still asked: the notice only says that it is taking long.
            Some(notice) if choice.sent => (notice.clone(), theme.colors.texto),
            Some(notice) => (notice.clone(), theme.colors.erro),
            None if choice.sent => ("Opening…".into(), theme.colors.texto),
            None if view.other_resume_pending => {
                ("Another session is opening".into(), theme.colors.apagado)
            }
            None => (
                format!(
                    "{} accounts, most left at the last reading first",
                    agent_label(choice.tool)
                )
                .into(),
                theme.colors.apagado,
            ),
        };
        div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .font(cap_font.clone())
            .text_size(cap_size)
            .line_height(cap_lh)
            .child(
                cut_name(theme, "quota-sheet-session".into(), choice.name.clone())
                    .text_color(theme.colors.texto),
            )
            .child(div().w_full().line_clamp(2).text_color(color).child(said))
    });

    // Under the list and outside its scroll, so that it is seen and no row moves.
    let left_out = view.choice.and_then(|choice| {
        let tool = agent_label(choice.tool);
        let said = match accounts_left_out(view.answer, choice.tool) {
            0 => return None,
            1 => format!("1 {tool} account cannot be used from here, because of its name"),
            n => format!("{n} {tool} accounts cannot be used from here, because of their names"),
        };
        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .font(cap_font.clone())
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .child(SharedString::from(said)),
        )
    });

    let width = (f32::from(viewport.width) - 2.0 * SHEET_MARGIN_PX).min(SHEET_WIDTH_PX);
    let height = (f32::from(viewport.height) - 88.0).min(SHEET_HEIGHT_PX);
    let card = div()
        .w(px(width.max(0.0)))
        .h(px(height.max(0.0)))
        .p(theme.geometry.spacing_lg)
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_sm)
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .rounded(theme.geometry.radius_overlay)
        .shadow(theme.overlay_shadows())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(header)
        .children(session)
        .child(list)
        .children(left_out);
    let card = if theme.source.reduced_motion {
        card.into_any_element()
    } else {
        card.with_animation(
            "quota-sheet-in",
            Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
            |el, t| el.opacity(t),
        )
        .into_any_element()
    };

    let on_dismiss = Rc::clone(&actions.on_close);
    div()
        .id("quota-sheet-scrim")
        .absolute()
        .occlude()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            // The second click of a double click that opened the sheet leaves it open.
            if event.click_count <= 1 {
                on_dismiss(window, cx);
            }
        })
        .child(card)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(account: &str, tool: &str, selectable: bool, left: Option<u8>) -> MthopQuotaEntry {
        MthopQuotaEntry {
            account: account.to_owned(),
            selectable,
            tool: tool.to_owned(),
            group: String::new(),
            window: left.map(|_| MthopQuotaWindow::Week),
            percent_left: left,
            resets_at_ms: None,
            resets: String::new(),
            error: None,
        }
    }

    #[test]
    fn the_choice_has_the_tools_accounts_with_the_tightest_limit_deciding() {
        const RESET_MS: u64 = 1_000;
        let mut accounts = group_accounts(&[
            entry("unknown", "claude", true, None),
            entry("roomy-then-tight", "claude", true, Some(90)),
            entry("steady", "claude", true, Some(40)),
            entry("roomy-then-tight", "claude", true, Some(5)),
            entry("other-tool", "agy", true, Some(100)),
            entry("not-usable", "claude", false, Some(100)),
        ]);
        // The tight limit of one account resets at `RESET_MS`.
        for limit in accounts.iter_mut().flat_map(|account| &mut account.limits) {
            if limit.percent_left == Some(5) {
                limit.resets_at_ms = Some(RESET_MS);
            }
        }
        let order = |read_at_ms| -> Vec<String> {
            let answer = QuotaAnswer::Read {
                read_at_ms,
                accounts: accounts.clone(),
                failure: None,
            };
            accounts_to_resume_on(&answer, CodingAgent::Claude)
                .into_iter()
                .map(|account| account.name.clone())
                .collect()
        };
        // Read before the reset, the order stays this one however late it is asked.
        assert_eq!(order(0), ["steady", "roomy-then-tight", "unknown"]);
        // Only a reading made after it moves the account.
        assert_eq!(order(RESET_MS), ["roomy-then-tight", "steady", "unknown"]);
    }
}

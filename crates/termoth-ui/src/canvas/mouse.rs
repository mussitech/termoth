//! The mouse while the program owns it: what the canvas tells the daemon, which decides what the
//! program gets and in which format.

use std::time::{Duration, Instant};

use gpui::{
    App, Context, Entity, Global, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, WeakEntity, Window,
};
use termoth_protocol::{KeyModifiers, MouseButton as ProgramButton, MouseInput, MousePosition};

use super::{TerminalCanvas, TerminalCanvasEvent, grid_origin};

/// How long after the window came to the front a press still belongs to that. X11 activates the
/// window just before the press that did it.
const ACTIVATION_SETTLE: Duration = Duration::from_millis(150);

/// Tells the press that brings the window to the front from the others. Platforms disagree on
/// which comes first, the activation or its press, so one of each is paired in either order.
#[derive(Debug, Default)]
struct WindowActivation {
    /// The window became active, and the press that may have done it has not come.
    activated: Option<Instant>,
    /// The press came while the window was still inactive.
    pressed: Option<Instant>,
}

impl WindowActivation {
    fn recent(at: Option<Instant>, now: Instant) -> bool {
        at.is_some_and(|at| now.saturating_duration_since(at) < ACTIVATION_SETTLE)
    }

    fn changed(&mut self, active: bool, now: Instant) {
        let paired = Self::recent(self.pressed.take(), now);
        self.activated = (active && !paired).then_some(now);
    }

    /// Whether a press now, of any button, belongs to the activation. Only one does.
    fn takes_press(&mut self, active: bool, now: Instant) -> bool {
        if !active {
            self.pressed = Some(now);
            return true;
        }
        Self::recent(self.activated.take(), now)
    }
}

#[derive(Default)]
pub(super) struct ProgramMouse {
    /// Buttons pressed for the program and not released yet.
    held: Vec<ProgramButton>,
    last_move: Option<MousePosition>,
    activation: WindowActivation,
    /// The active pane, which gets the mouse though the find bar has the focus.
    active_under_find: bool,
}

/// The buttons that are down by the name of their press, wherever that was.
#[derive(Default)]
struct ButtonsDown(Vec<ProgramButton>);

impl Global for ButtonsDown {}

/// The canvas with a button held for its program. It hears the rest of that press wherever the
/// pointer goes, also over another pane or while it is not drawn.
struct HeldOn(WeakEntity<TerminalCanvas>);

impl Global for HeldOn {}

fn holder(cx: &App) -> Option<Entity<TerminalCanvas>> {
    cx.try_global::<HeldOn>()?
        .0
        .upgrade()
        .filter(|canvas| canvas.read(cx).holds_button())
}

/// Listens from the root view, in front of everything else. Called while painting it.
pub(super) fn follow_held_button(window: &mut Window, cx: &mut App) {
    window.on_mouse_event(|event: &MouseDownEvent, phase, _, cx| {
        if phase.capture()
            && let Some(button) = program_button(event.button)
        {
            let down = &mut cx.default_global::<ButtonsDown>().0;
            if !down.contains(&button) {
                down.push(button);
            }
        }
    });
    window.on_mouse_event(|event: &MouseMoveEvent, phase, _, cx| {
        if phase.capture() && event.pressed_button.is_none() && cx.has_global::<ButtonsDown>() {
            cx.global_mut::<ButtonsDown>().0.clear();
        }
        if phase.capture()
            && let Some(canvas) = holder(cx)
        {
            canvas.update(cx, |canvas, cx| {
                if event.pressed_button.is_none() {
                    // The release went to another window.
                    canvas.release_buttons(event.position, event.modifiers, cx);
                } else {
                    canvas.report_move(event.position, event.modifiers, cx);
                }
            });
        }
    });
    window.on_mouse_event(|event: &MouseUpEvent, phase, _, cx| {
        if phase.capture()
            && let Some(released) = program_button(event.button)
        {
            let down = &mut cx.default_global::<ButtonsDown>().0;
            let pressed = down.iter().position(|button| *button == released);
            if let Some(index) = pressed {
                down.swap_remove(index);
            }
            if let Some(canvas) = holder(cx) {
                canvas.update(cx, |canvas, cx| {
                    canvas.release_button(released, pressed.is_some(), event, cx);
                });
            }
        }
    });
    if !window.is_window_active()
        && let Some(canvas) = holder(cx)
    {
        window.defer(cx, move |window, cx| {
            let position = window.mouse_position();
            canvas.update(cx, |canvas, cx| {
                canvas.release_buttons(position, Modifiers::default(), cx);
            });
        });
    }
}

const fn program_button(button: MouseButton) -> Option<ProgramButton> {
    match button {
        MouseButton::Left => Some(ProgramButton::Left),
        MouseButton::Middle => Some(ProgramButton::Middle),
        MouseButton::Right => Some(ProgramButton::Right),
        MouseButton::Navigate(_) => None,
    }
}

const fn key_modifiers(modifiers: Modifiers) -> KeyModifiers {
    KeyModifiers {
        shift: modifiers.shift,
        ctrl: modifiers.control,
        alt: modifiers.alt,
        super_key: modifiers.platform,
    }
}

impl TerminalCanvas {
    pub(super) fn tracks_mouse(&self) -> bool {
        self.viewport.key_mode_state().mouse_tracking
    }

    /// Whether the program has the mouse now. With Shift held, or over the history, the person
    /// does.
    pub(super) fn program_owns_mouse(&self, modifiers: Modifiers) -> bool {
        self.tracks_mouse() && !modifiers.shift && !self.viewport.scrolled_back()
    }

    pub(super) fn holds_button(&self) -> bool {
        !self.program_mouse.held.is_empty()
    }

    /// The place on the grid nearest to `position`.
    fn program_position(&self, position: Point<Pixels>) -> Option<MousePosition> {
        let origin = grid_origin(self.last_bounds?);
        let place = |from_origin: Pixels, cell: Pixels, cells: u16| {
            let along = from_origin.as_f32() / cell.as_f32();
            if !along.is_finite() {
                return None;
            }
            let along = along.max(0.0);
            if along >= f32::from(cells) {
                return Some((cells.saturating_sub(1), u8::MAX));
            }
            Some((along as u16, (along.fract() * 256.0) as u8))
        };
        let cell = self.last_cell_size;
        let (col, x) = place(position.x - origin.x, cell.width, self.viewport.cols())?;
        let (row, y) = place(position.y - origin.y, cell.height, self.viewport.rows())?;
        Some(MousePosition { col, row, x, y })
    }

    /// Says that this is the active pane while the find bar has the focus.
    pub fn set_active_under_find(&mut self, active: bool) {
        self.program_mouse.active_under_find = active;
    }

    /// Whether the person works in this pane.
    pub(super) fn in_use(&self, window: &Window) -> bool {
        self.program_mouse.active_under_find || self.focus_handle.is_focused(window)
    }

    pub(super) fn window_activated(&mut self, window: &mut Window, _: &mut Context<Self>) {
        let active = window.is_window_active();
        self.program_mouse
            .activation
            .changed(active, Instant::now());
    }

    /// Whether `event` is the press that brings the window to the front. Ask once per press.
    pub(super) fn activated_by(&mut self, event: &MouseDownEvent, window: &Window) -> bool {
        let active = window.is_window_active();
        let activation = &mut self.program_mouse.activation;
        activation.takes_press(active, Instant::now()) || event.first_mouse
    }

    /// Takes a press for the program. `for_program` is `false` for a click that brings the pane or
    /// the window to the front, which does only that: no drag and no release follow it. Call when
    /// [`Self::program_owns_mouse`].
    pub(super) fn press_program(
        &mut self,
        event: &MouseDownEvent,
        for_program: bool,
        cx: &mut Context<Self>,
    ) {
        if !for_program || self.point_in_grid(event.position).is_none() {
            return;
        }
        let (Some(button), Some(at)) = (
            program_button(event.button),
            self.program_position(event.position),
        ) else {
            return;
        };
        if !self.holds_button() {
            // A release that never came must not leave another pane dragging. This canvas holds
            // nothing, but it is being updated and cannot be read through its entity.
            let this = cx.entity_id();
            let other = cx
                .try_global::<HeldOn>()
                .and_then(|held| held.0.upgrade())
                .filter(|canvas| canvas.entity_id() != this);
            if let Some(other) = other {
                other.update(cx, |canvas, cx| {
                    canvas.release_buttons(event.position, Modifiers::default(), cx);
                });
            }
            let holder = HeldOn(cx.weak_entity());
            cx.set_global(holder);
        }
        if !self.program_mouse.held.contains(&button) {
            self.program_mouse.held.push(button);
        }
        self.program_mouse.last_move = Some(at);
        if self.selection.is_some() {
            self.clear_selection_state();
        }
        cx.emit(TerminalCanvasEvent::Mouse(MouseInput::Press {
            button,
            at,
            mods: key_modifiers(event.modifiers),
        }));
        cx.notify();
    }

    /// The middle and the right button. With the mouse not the program's, the right one asks
    /// for the terminal's menu.
    pub(super) fn handle_other_button_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.program_owns_mouse(event.modifiers) {
            let for_program = self.take_focus(event, window, cx);
            self.dismiss_link_hover(cx);
            if !self.on_scroll_bar(event.position) {
                if std::mem::take(&mut self.all) {
                    cx.notify();
                }
                self.press_program(event, for_program, cx);
            }
        } else if event.button == MouseButton::Right {
            cx.stop_propagation();
            cx.emit(TerminalCanvasEvent::ContextMenu(event.position));
        }
    }

    /// Motion with no button held, which only the pane in use reports.
    pub(super) fn hover_program(
        &mut self,
        event: &MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button.is_none()
            && !self.holds_button()
            && self.program_owns_mouse(event.modifiers)
            && window.is_window_active()
            && self.in_use(window)
            && self.point_in_grid(event.position).is_some()
        {
            self.report_move(event.position, event.modifiers, cx);
        }
    }

    fn report_move(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.program_position(position) else {
            return;
        };
        if self.program_mouse.last_move.replace(at) != Some(at) {
            cx.emit(TerminalCanvasEvent::Mouse(MouseInput::Move {
                at,
                mods: key_modifiers(modifiers),
            }));
        }
    }

    pub(super) fn report_wheel(
        &self,
        rows: i32,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        if let Some(at) = self.program_position(position) {
            cx.emit(TerminalCanvasEvent::Mouse(MouseInput::Wheel {
                rows,
                at,
                mods: key_modifiers(modifiers),
            }));
        }
    }

    /// `pressed` tells whether a press of that name came before.
    fn release_button(
        &mut self,
        released: ProgramButton,
        pressed: bool,
        event: &MouseUpEvent,
        cx: &mut Context<Self>,
    ) {
        // On macOS, Control pressed or let go midway turns the left button into the right one or
        // back, so that the release has a name that no press had.
        let button = match released {
            ProgramButton::Left if cfg!(target_os = "macos") && !pressed => ProgramButton::Right,
            ProgramButton::Right if cfg!(target_os = "macos") && !pressed => ProgramButton::Left,
            same => same,
        };
        if !self.program_mouse.held.contains(&button) {
            return;
        }
        self.program_mouse.held.retain(|held| *held != button);
        self.emit_release(button, event.position, event.modifiers, cx);
    }

    pub(super) fn release_buttons(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        for button in std::mem::take(&mut self.program_mouse.held) {
            self.emit_release(button, position, modifiers, cx);
        }
    }

    fn emit_release(
        &self,
        button: ProgramButton,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        let at = self
            .program_position(position)
            .or(self.program_mouse.last_move)
            .unwrap_or_default();
        cx.emit(TerminalCanvasEvent::Mouse(MouseInput::Release {
            button,
            at,
            mods: key_modifiers(modifiers),
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_press_that_activates_the_window_is_refused() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);

        // The press before its activation, as on macOS and Windows.
        let mut window = WindowActivation::default();
        assert!(window.takes_press(false, at(0)));
        window.changed(true, at(5));
        assert!(!window.takes_press(true, at(100)));

        // The activation before its press, as on X11.
        window.changed(false, at(1000));
        window.changed(true, at(2000));
        assert!(window.takes_press(true, at(2005)));
        assert!(!window.takes_press(true, at(2100)));

        // Activated by the keyboard, long before the click.
        window.changed(false, at(3000));
        window.changed(true, at(4000));
        assert!(!window.takes_press(true, at(5000)));
    }
}

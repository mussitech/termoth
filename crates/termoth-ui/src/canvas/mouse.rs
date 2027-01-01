//! The mouse while the program owns it: what the canvas tells the daemon, which decides what the
//! program gets and in which format.

use gpui::{
    App, Context, Entity, Global, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, WeakEntity, Window,
};
use termoth_protocol::{KeyModifiers, MouseButton as ProgramButton, MouseInput, MousePosition};

use super::{TerminalCanvas, TerminalCanvasEvent, grid_origin};

#[derive(Default)]
pub(super) struct ProgramMouse {
    /// Buttons pressed for the program and not released yet.
    held: Vec<ProgramButton>,
    last_move: Option<MousePosition>,
}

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
    window.on_mouse_event(|event: &MouseMoveEvent, phase, _, cx| {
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
            && let Some(canvas) = holder(cx)
        {
            canvas.update(cx, |canvas, cx| canvas.release_button(event, cx));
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

    /// Takes a press for the program. `had_focus` is `false` for a click that brings the pane or
    /// the window to the front, which does only that. Call when [`Self::program_owns_mouse`].
    pub(super) fn press_program(
        &mut self,
        event: &MouseDownEvent,
        had_focus: bool,
        cx: &mut Context<Self>,
    ) {
        if !had_focus || event.first_mouse || self.point_in_grid(event.position).is_none() {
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

    /// The middle and the right button, which do nothing here unless the program has the mouse.
    pub(super) fn handle_other_button_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.program_owns_mouse(event.modifiers) {
            let had_focus = self.take_focus(window, cx);
            self.dismiss_link_hover(cx);
            if !self.on_scroll_bar(event.position) {
                self.press_program(event, had_focus, cx);
            }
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
            && self.focus_handle.is_focused(window)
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

    fn release_button(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        let Some(released) = program_button(event.button) else {
            return;
        };
        // On macOS, Control pressed or let go midway turns the left button into the right one.
        let other = match released {
            ProgramButton::Left => ProgramButton::Right,
            ProgramButton::Right => ProgramButton::Left,
            ProgramButton::Middle => ProgramButton::Middle,
        };
        let held = &self.program_mouse.held;
        let Some(button) = [released, other].into_iter().find(|b| held.contains(b)) else {
            return;
        };
        self.program_mouse.held.retain(|held| *held != button);
        self.emit_release(button, event.position, event.modifiers, cx);
    }

    fn release_buttons(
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

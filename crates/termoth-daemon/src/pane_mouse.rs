//! The mouse over a pane, from a client's event to the bytes its program asked for.
//!
//! Motion and wheel steps wait in one slot per client and are merged there. Only one packet of them
//! is unwritten at a time, so however fast they come they never stand before what is typed.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use termoth_protocol::{KeyModifiers, MouseButton, MouseInput, MousePosition};
use termoth_vt::{
    GhosttyPane, GridSizePx, KeyMods, MouseAction, MouseButton as VtButton, MouseEncoder,
    MouseEvent, VtEngine, VtError,
};
use tokio::sync::Notify;

use crate::pane_actor::ClientId;
use crate::pane_input::{PaneInput, ReservedInput};

/// Most wheel steps that wait, or are written at once.
const MAX_WHEEL_STEPS: i32 = 256;
/// Budget of a release, longer than any format writes one.
const RELEASE_BYTES: usize = 64;

/// What a client did since its last motion or wheel was written.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Gesture {
    moved: Option<(MousePosition, KeyModifiers)>,
    wheel: Option<(i32, MousePosition, KeyModifiers)>,
}

#[derive(Debug, Default)]
struct Inbox {
    gestures: BTreeMap<ClientId, Gesture>,
    /// A packet of motion or wheel is not written yet.
    busy: bool,
}

/// Shared by a pane's handles, its actor and the packet on its way.
#[derive(Debug, Default)]
pub(crate) struct PendingMouse {
    inbox: Mutex<Inbox>,
    wake: Notify,
}

impl PendingMouse {
    fn lock(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a motion or a wheel step. Buttons do not wait here.
    pub(crate) fn push(&self, client_id: ClientId, input: MouseInput) {
        let mut inbox = self.lock();
        let gesture = inbox.gestures.entry(client_id).or_default();
        match input {
            MouseInput::Move { at, mods } => gesture.moved = Some((at, mods)),
            MouseInput::Wheel { rows, at, mods } => {
                let before = gesture.wheel.map_or(0, |(rows, _, _)| rows);
                let rows = before
                    .saturating_add(rows)
                    .clamp(-MAX_WHEEL_STEPS, MAX_WHEEL_STEPS);
                gesture.wheel = Some((rows, at, mods));
            }
            MouseInput::Press { .. } | MouseInput::Release { .. } => {}
        }
        drop(inbox);
        self.wake.notify_one();
    }

    /// Resolves when there may be work.
    pub(crate) async fn changed(&self) {
        self.wake.notified().await;
    }

    /// Everything that waits; nothing while a packet is unwritten, whose end wakes the pane again.
    pub(crate) fn take(&self) -> BTreeMap<ClientId, Gesture> {
        let mut inbox = self.lock();
        if inbox.busy {
            return BTreeMap::new();
        }
        std::mem::take(&mut inbox.gestures)
    }

    /// What waits from one client, also while a packet is unwritten: a button goes after it.
    pub(crate) fn take_from(&self, client_id: ClientId) -> Gesture {
        self.lock().gestures.remove(&client_id).unwrap_or_default()
    }

    pub(crate) fn begin_turn(self: &Arc<Self>) -> MouseTurn {
        self.lock().busy = true;
        MouseTurn(Arc::clone(self))
    }
}

/// Held by the one packet of motion or wheel on its way to the program.
#[derive(Debug)]
pub(crate) struct MouseTurn(Arc<PendingMouse>);

impl Drop for MouseTurn {
    fn drop(&mut self) {
        self.0.lock().busy = false;
        self.0.wake.notify_one();
    }
}

/// The pane an event is for, as it is now.
pub(crate) struct MouseTarget<'a> {
    pub(crate) pane: &'a GhosttyPane,
    pub(crate) size: GridSizePx,
    pub(crate) input: &'a PaneInput,
    /// Called right before bytes are queued that can answer the program as a typed key does.
    pub(crate) answering: &'a dyn Fn(),
}

impl MouseTarget<'_> {
    /// Queues the bytes of a gesture. To a program that did not ask for the mouse they are arrow
    /// keys, which answer it as typed ones do. With a full queue the program reads nothing, and
    /// what it missed is not kept.
    pub(crate) fn send_gesture(&self, bytes: Vec<u8>, turn: Option<MouseTurn>) {
        if bytes.is_empty() {
            return;
        }
        let Some(place) = self.input.reserve(bytes.len()) else {
            return;
        };
        if !self.tracks() {
            (self.answering)();
        }
        place.send(bytes, turn);
    }

    fn tracks(&self) -> bool {
        self.pane.mouse_tracking().unwrap_or(false)
    }

    /// Whether the program gets what happens now: it asked for the mouse, and its screen, not the
    /// history, is what the person sees.
    fn listens(&self) -> bool {
        self.tracks()
            && self
                .pane
                .scroll_position()
                .is_ok_and(|position| position.offset_from_bottom == 0)
    }

    fn clamp(&self, at: MousePosition) -> MousePosition {
        MousePosition {
            col: at.col.min(self.size.cols.saturating_sub(1)),
            row: at.row.min(self.size.rows.saturating_sub(1)),
            ..at
        }
    }
}

/// A press the program got. Its release has a place in the queue already.
struct HeldButton {
    client_id: ClientId,
    button: MouseButton,
    pressed_at: MousePosition,
    last_at: MousePosition,
    release: ReservedInput,
}

/// Decides what the program gets, and remembers the buttons it believes are down.
pub(crate) struct MouseReporter {
    encoder: MouseEncoder,
    held: Vec<HeldButton>,
}

impl MouseReporter {
    pub(crate) fn new() -> Result<Self, VtError> {
        Ok(Self {
            encoder: MouseEncoder::new()?,
            held: Vec::new(),
        })
    }

    /// Reports a press, unless it is the person's or the queue is full.
    pub(crate) fn press(
        &mut self,
        target: &MouseTarget<'_>,
        client_id: ClientId,
        button: MouseButton,
        at: MousePosition,
        mods: KeyModifiers,
    ) {
        // A second press means the release of the first was lost.
        if let Some(held) = self.take_held(client_id, button) {
            let last_at = held.last_at;
            self.write_release(target, held, last_at, KeyModifiers::default());
        }
        if mods.shift || !target.listens() {
            return;
        }
        let at = target.clamp(at);
        let bytes = self.encode(
            target,
            MouseAction::Press,
            Some(vt_button(button)),
            true,
            at,
            mods,
        );
        if bytes.is_empty() {
            return;
        }
        // No press without room for its release.
        let (Some(place), Some(release)) = (
            target.input.reserve(bytes.len()),
            target.input.reserve(RELEASE_BYTES),
        ) else {
            return;
        };
        (target.answering)();
        place.send(bytes, None);
        self.held.push(HeldButton {
            client_id,
            button,
            pressed_at: at,
            last_at: at,
            release,
        });
    }

    /// Reports the release of a press the program got, and nothing for any other.
    pub(crate) fn release(
        &mut self,
        target: &MouseTarget<'_>,
        client_id: ClientId,
        button: MouseButton,
        at: MousePosition,
        mods: KeyModifiers,
    ) {
        if let Some(held) = self.take_held(client_id, button) {
            self.write_release(target, held, target.clamp(at), mods);
        }
    }

    /// Lets go of every button of a client that can no longer do it.
    pub(crate) fn release_all(&mut self, target: &MouseTarget<'_>, client_id: ClientId) {
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            if let Some(held) = self.take_held(client_id, button) {
                let last_at = held.last_at;
                self.write_release(target, held, last_at, KeyModifiers::default());
            }
        }
    }

    /// For a pane that closes: its places in the queue keep the writer waiting.
    pub(crate) fn forget_held(&mut self) {
        self.held.clear();
    }

    /// The bytes for what a client did with the pointer and the wheel; empty when the program did
    /// not ask for any of it.
    pub(crate) fn gesture(
        &mut self,
        target: &MouseTarget<'_>,
        client_id: ClientId,
        gesture: Gesture,
    ) -> Vec<u8> {
        let mut bytes = Vec::new();
        if let Some((at, mods)) = gesture.moved {
            bytes.extend(self.motion(target, client_id, target.clamp(at), mods));
        }
        if let Some((rows, at, mods)) = gesture.wheel {
            bytes.extend(self.wheel(target, client_id, rows, target.clamp(at), mods));
        }
        bytes
    }

    fn motion(
        &mut self,
        target: &MouseTarget<'_>,
        client_id: ClientId,
        at: MousePosition,
        mods: KeyModifiers,
    ) -> Vec<u8> {
        let mut dragging = None;
        for held in self.held.iter_mut().filter(|h| h.client_id == client_id) {
            held.last_at = at;
            dragging = Some(vt_button(held.button));
        }
        if (mods.shift && dragging.is_none()) || !target.listens() {
            return Vec::new();
        }
        self.encode(
            target,
            MouseAction::Motion,
            dragging,
            dragging.is_some(),
            at,
            mods,
        )
    }

    fn wheel(
        &mut self,
        target: &MouseTarget<'_>,
        client_id: ClientId,
        rows: i32,
        at: MousePosition,
        mods: KeyModifiers,
    ) -> Vec<u8> {
        if rows == 0 {
            return Vec::new();
        }
        let steps = usize::try_from(rows.unsigned_abs().min(MAX_WHEEL_STEPS.unsigned_abs()));
        let steps = steps.unwrap_or_default();
        if target.tracks() {
            if mods.shift || !target.listens() {
                return Vec::new();
            }
            let button = if rows > 0 {
                VtButton::WheelUp
            } else {
                VtButton::WheelDown
            };
            let any_held = self.held.iter().any(|held| held.client_id == client_id);
            return self
                .encode(target, MouseAction::Press, Some(button), any_held, at, mods)
                .repeat(steps);
        }
        let arrows = target.pane.alt_screen_active().unwrap_or(false)
            && target.pane.alternate_scroll().unwrap_or(false);
        if !arrows {
            return Vec::new();
        }
        let application = target
            .pane
            .key_mode_state()
            .is_ok_and(|modes| modes.cursor_key_application);
        let arrow: &[u8] = match (rows > 0, application) {
            (true, true) => b"\x1bOA",
            (true, false) => b"\x1b[A",
            (false, true) => b"\x1bOB",
            (false, false) => b"\x1b[B",
        };
        arrow.repeat(steps)
    }

    fn take_held(&mut self, client_id: ClientId, button: MouseButton) -> Option<HeldButton> {
        let index = self
            .held
            .iter()
            .position(|held| held.client_id == client_id && held.button == button)?;
        Some(self.held.remove(index))
    }

    fn write_release(
        &mut self,
        target: &MouseTarget<'_>,
        held: HeldButton,
        at: MousePosition,
        mods: KeyModifiers,
    ) {
        // A program that gave the mouse back, or the shell it returned to, would read it as text.
        if !target.tracks() {
            return;
        }
        let any_held = self.held.iter().any(|h| h.client_id == held.client_id);
        let button = Some(vt_button(held.button));
        let mut bytes = self.encode(target, MouseAction::Release, button, any_held, at, mods);
        if bytes.is_empty() {
            // The oldest format cannot name a cell past 223; the press was in one it can.
            let at = target.clamp(held.pressed_at);
            bytes = self.encode(target, MouseAction::Release, button, any_held, at, mods);
        }
        if !bytes.is_empty() {
            // A program may act when the button goes up, not down.
            (target.answering)();
            held.release.send(bytes, None);
        }
    }

    fn encode(
        &mut self,
        target: &MouseTarget<'_>,
        action: MouseAction,
        button: Option<VtButton>,
        any_button_held: bool,
        at: MousePosition,
        mods: KeyModifiers,
    ) -> Vec<u8> {
        let pixels = |cell: u16, part: u8, length: u32| {
            (f64::from(cell) + f64::from(part) / 256.0) * f64::from(length)
        };
        let event = MouseEvent {
            action,
            button,
            x: pixels(at.col, at.x, target.size.cell_width_px) as f32,
            y: pixels(at.row, at.y, target.size.cell_height_px) as f32,
            mods: vt_mods(mods),
        };
        self.encoder
            .encode(target.pane, target.size, any_button_held, &event)
            .unwrap_or_else(|err| {
                tracing::debug!(error = %err, "failed to encode a mouse event");
                Vec::new()
            })
    }
}

const fn vt_button(button: MouseButton) -> VtButton {
    match button {
        MouseButton::Left => VtButton::Left,
        MouseButton::Middle => VtButton::Middle,
        MouseButton::Right => VtButton::Right,
    }
}

fn vt_mods(mods: KeyModifiers) -> KeyMods {
    [
        (mods.shift, KeyMods::SHIFT),
        (mods.ctrl, KeyMods::CTRL),
        (mods.alt, KeyMods::ALT),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(KeyMods::NONE, |all, (_, one)| all.union(one))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pane_input::InputPacket;
    use tokio::sync::mpsc::Receiver;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const CLIENT: ClientId = 7;
    const NONE: KeyModifiers = KeyModifiers {
        shift: false,
        ctrl: false,
        alt: false,
        super_key: false,
    };

    const fn cell(col: u16, row: u16) -> MousePosition {
        MousePosition {
            col,
            row,
            x: 128,
            y: 128,
        }
    }

    fn written(rx: &mut Receiver<InputPacket>) -> String {
        let mut all = Vec::new();
        while let Ok(packet) = rx.try_recv() {
            all.extend(packet.bytes);
        }
        String::from_utf8_lossy(&all).into_owned()
    }

    const MOVE_AND_WHEEL: Gesture = Gesture {
        moved: Some((cell(5, 5), NONE)),
        wheel: Some((2, cell(5, 5), NONE)),
    };

    #[test]
    fn no_event_reaches_a_program_that_did_not_ask() -> TestResult {
        let size = GridSizePx::new(80, 24, 10, 20);
        let mut pane = GhosttyPane::new(size)?;
        let (input, mut rx) = PaneInput::new();
        let mut mouse = MouseReporter::new()?;
        let mut everything = |pane: &GhosttyPane, mods: KeyModifiers| {
            let target = MouseTarget {
                pane,
                size,
                input: &input,
                answering: &|| {},
            };
            mouse.press(&target, CLIENT, MouseButton::Left, cell(1, 1), mods);
            let pressed = !mouse.held.is_empty();
            let mut moved = mouse.gesture(
                &target,
                CLIENT,
                Gesture {
                    moved: Some((cell(5, 5), mods)),
                    wheel: Some((2, cell(5, 5), mods)),
                },
            );
            mouse.release(&target, CLIENT, MouseButton::Left, cell(5, 5), mods);
            moved.extend(written(&mut rx).into_bytes());
            (pressed, String::from_utf8_lossy(&moved).into_owned())
        };
        let nothing = (false, String::new());

        // A shell, also when only a format was chosen.
        pane.feed(b"\x1b[?1006h")?;
        assert_eq!(everything(&pane, NONE), nothing);

        // Asked for, but Shift keeps the mouse for the person, and so does the history.
        pane.feed(b"\x1b[?1003h")?;
        assert!(everything(&pane, NONE).0);
        let shift = KeyModifiers {
            shift: true,
            ..NONE
        };
        assert_eq!(everything(&pane, shift), nothing);
        pane.feed("line\r\n".repeat(60).as_bytes())?;
        pane.scroll_viewport(-3)?;
        assert_eq!(everything(&pane, NONE), nothing);
        pane.scroll_to_bottom()?;

        // Given back. On the alternate screen the wheel alone sends arrows, unless turned off.
        pane.feed(b"\x1b[?1003l")?;
        assert_eq!(everything(&pane, NONE), nothing);
        pane.feed(b"\x1b[?1049h")?;
        assert_eq!(everything(&pane, NONE), (false, "\x1b[A\x1b[A".to_owned()));
        pane.feed(b"\x1b[?1007l")?;
        assert_eq!(everything(&pane, NONE), nothing);
        Ok(())
    }

    #[test]
    fn every_press_gets_its_release() -> TestResult {
        let size = GridSizePx::new(300, 24, 10, 20);
        let mut pane = GhosttyPane::new(size)?;
        let (input, mut rx) = PaneInput::new();
        let mut mouse = MouseReporter::new()?;
        let left = MouseButton::Left;
        pane.feed(b"\x1b[?1002h\x1b[?1006h")?;
        {
            let target = MouseTarget {
                pane: &pane,
                size,
                input: &input,
                answering: &|| {},
            };

            // Let go far outside the grid, where the position is clamped.
            mouse.press(&target, CLIENT, left, cell(1, 1), NONE);
            assert_eq!(
                mouse.gesture(&target, CLIENT, MOVE_AND_WHEEL),
                b"\x1b[<32;6;6M\x1b[<64;6;6M\x1b[<64;6;6M"
            );
            mouse.release(&target, CLIENT, left, cell(u16::MAX, u16::MAX), NONE);
            assert_eq!(written(&mut rx), "\x1b[<0;2;2M\x1b[<0;300;24m");

            // The client goes away with the button down, and the queue is full by then.
            mouse.press(&target, CLIENT, left, cell(1, 1), NONE);
            while input.try_send(b"x".to_vec(), None).is_ok() {}
            mouse.press(&target, CLIENT, MouseButton::Right, cell(1, 1), NONE);
            mouse.release_all(&target, CLIENT);
            let all = written(&mut rx);
            assert!(all.starts_with("\x1b[<0;2;2Mx"));
            assert!(all.ends_with("x\x1b[<0;2;2m"));
        }

        // The oldest format cannot name the cell of the release.
        pane.feed(b"\x1b[?1006l")?;
        {
            let target = MouseTarget {
                pane: &pane,
                size,
                input: &input,
                answering: &|| {},
            };
            mouse.press(&target, CLIENT, left, cell(1, 1), NONE);
            mouse.release(&target, CLIENT, left, cell(290, 1), NONE);
            assert_eq!(written(&mut rx), "\x1b[M \"\"\x1b[M#\"\"");

            mouse.press(&target, CLIENT, left, cell(1, 1), NONE);
            assert_eq!(written(&mut rx), "\x1b[M \"\"");
        }

        // The program gave the mouse back meanwhile: the shell would read the release as text.
        pane.feed(b"\x1b[?1002l")?;
        let target = MouseTarget {
            pane: &pane,
            size,
            input: &input,
            answering: &|| {},
        };
        mouse.release(&target, CLIENT, left, cell(1, 1), NONE);
        assert_eq!(written(&mut rx), "");
        assert!(mouse.held.is_empty());
        Ok(())
    }
}

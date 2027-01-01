use crate::error::{VtError, check_result};
use crate::key_encoder::KeyMods;
use crate::pane::GhosttyPane;
use crate::types::GridSizePx;
use core::cell::Cell;
use core::ffi::c_void;
use core::marker::PhantomData;
use core::{fmt, ptr};
use termoth_vt_sys::{
    GHOSTTY_MOUSE_ACTION_MOTION, GHOSTTY_MOUSE_ACTION_PRESS, GHOSTTY_MOUSE_ACTION_RELEASE,
    GHOSTTY_MOUSE_BUTTON_FIVE, GHOSTTY_MOUSE_BUTTON_FOUR, GHOSTTY_MOUSE_BUTTON_LEFT,
    GHOSTTY_MOUSE_BUTTON_MIDDLE, GHOSTTY_MOUSE_BUTTON_RIGHT,
    GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, GHOSTTY_MOUSE_ENCODER_OPT_SIZE,
    GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL, GhosttyMouseAction, GhosttyMouseButton,
    GhosttyMouseEncoder, GhosttyMouseEncoderOption, GhosttyMouseEncoderSize, GhosttyMouseEvent,
    GhosttyMousePosition, GhosttySizedStruct, ghostty_mouse_encoder_encode,
    ghostty_mouse_encoder_free, ghostty_mouse_encoder_new, ghostty_mouse_encoder_set,
    ghostty_mouse_encoder_set_from_terminal, ghostty_mouse_event_clear_button,
    ghostty_mouse_event_free, ghostty_mouse_event_new, ghostty_mouse_event_set_action,
    ghostty_mouse_event_set_button, ghostty_mouse_event_set_mods, ghostty_mouse_event_set_position,
};

/// Longer than the longest report of any format.
const MAX_REPORT_BYTES: usize = 128;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

impl MouseAction {
    const fn to_raw(self) -> GhosttyMouseAction {
        match self {
            Self::Press => GHOSTTY_MOUSE_ACTION_PRESS,
            Self::Release => GHOSTTY_MOUSE_ACTION_RELEASE,
            Self::Motion => GHOSTTY_MOUSE_ACTION_MOTION,
        }
    }
}

/// A mouse button. A wheel step is a press of one of the wheel's, with no release.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

impl MouseButton {
    const fn to_raw(self) -> GhosttyMouseButton {
        match self {
            Self::Left => GHOSTTY_MOUSE_BUTTON_LEFT,
            Self::Middle => GHOSTTY_MOUSE_BUTTON_MIDDLE,
            Self::Right => GHOSTTY_MOUSE_BUTTON_RIGHT,
            Self::WheelUp => GHOSTTY_MOUSE_BUTTON_FOUR,
            Self::WheelDown => GHOSTTY_MOUSE_BUTTON_FIVE,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct MouseEvent {
    pub action: MouseAction,
    /// The button pressed or released, or the one held during a motion.
    pub button: Option<MouseButton>,
    /// Pixels from the top left corner of the grid.
    pub x: f32,
    pub y: f32,
    pub mods: KeyMods,
}

/// Writes mouse events in the format the program of a [`GhosttyPane`] asked for, wrapping
/// `GhosttyMouseEncoder`.
pub struct MouseEncoder {
    encoder: GhosttyMouseEncoder,
    event: GhosttyMouseEvent,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `MouseEncoder` exclusively owns both handles with no shared references.
unsafe impl Send for MouseEncoder {}

impl fmt::Debug for MouseEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MouseEncoder").finish_non_exhaustive()
    }
}

impl MouseEncoder {
    /// A new encoder drops motion that stays in the cell of the last report, except in the pixel
    /// format.
    pub fn new() -> Result<Self, VtError> {
        let mut encoder: GhosttyMouseEncoder = ptr::null_mut();
        // SAFETY: A NULL allocator selects the library's default one.
        check_result(
            unsafe { ghostty_mouse_encoder_new(ptr::null(), &raw mut encoder) },
            "mouse_encoder_new",
        )?;
        let mut event: GhosttyMouseEvent = ptr::null_mut();
        // SAFETY: A NULL allocator selects the library's default one.
        let created = unsafe { ghostty_mouse_event_new(ptr::null(), &raw mut event) };
        if let Err(err) = check_result(created, "mouse_event_new") {
            // SAFETY: `encoder` was created above and nothing else holds it.
            unsafe { ghostty_mouse_encoder_free(encoder) };
            return Err(err);
        }
        let mut this = Self {
            encoder,
            event,
            _not_sync: PhantomData,
        };
        this.set(
            GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL,
            &true,
            "mouse_encoder_set(TRACK_LAST_CELL)",
        )?;
        Ok(this)
    }

    /// Writes `value`, whose type must be the one `option` documents.
    fn set<T>(
        &mut self,
        option: GhosttyMouseEncoderOption,
        value: &T,
        context: &'static str,
    ) -> Result<(), VtError> {
        // SAFETY: `self.encoder` is live, and the callers, all in this module, pass the type the
        // header gives for the option: `bool` or `GhosttyMouseEncoderSize`. It is only read here.
        let res = unsafe {
            ghostty_mouse_encoder_set(self.encoder, option, ptr::from_ref(value).cast::<c_void>())
        };
        check_result(res, context)
    }

    /// Writes `event` for the modes `pane` has now. Empty when its program did not ask for it.
    pub fn encode(
        &mut self,
        pane: &GhosttyPane,
        size: GridSizePx,
        any_button_held: bool,
        event: &MouseEvent,
    ) -> Result<Vec<u8>, VtError> {
        // SAFETY: Both handles are live.
        check_result(
            unsafe { ghostty_mouse_encoder_set_from_terminal(self.encoder, pane.raw_terminal()) },
            "mouse_encoder_set_from_terminal",
        )?;
        let mut surface = GhosttyMouseEncoderSize::init_sized();
        surface.screen_width = u32::from(size.cols).saturating_mul(size.cell_width_px);
        surface.screen_height = u32::from(size.rows).saturating_mul(size.cell_height_px);
        surface.cell_width = size.cell_width_px;
        surface.cell_height = size.cell_height_px;
        self.set(
            GHOSTTY_MOUSE_ENCODER_OPT_SIZE,
            &surface,
            "mouse_encoder_set(SIZE)",
        )?;
        self.set(
            GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED,
            &any_button_held,
            "mouse_encoder_set(ANY_BUTTON_PRESSED)",
        )?;

        let position = GhosttyMousePosition {
            x: event.x,
            y: event.y,
        };
        // SAFETY: `self.event` is live and exclusively borrowed.
        unsafe {
            check_result(
                ghostty_mouse_event_set_action(self.event, event.action.to_raw()),
                "mouse_event_set_action",
            )?;
            check_result(
                match event.button {
                    Some(button) => ghostty_mouse_event_set_button(self.event, button.to_raw()),
                    None => ghostty_mouse_event_clear_button(self.event),
                },
                "mouse_event_set_button",
            )?;
            check_result(
                ghostty_mouse_event_set_mods(self.event, event.mods.bits()),
                "mouse_event_set_mods",
            )?;
            check_result(
                ghostty_mouse_event_set_position(self.event, position),
                "mouse_event_set_position",
            )?;
        }

        let mut report = [0u8; MAX_REPORT_BYTES];
        let mut written = 0usize;
        // SAFETY: `report` is writable for its whole length, and both handles are live.
        let res = unsafe {
            ghostty_mouse_encoder_encode(
                self.encoder,
                self.event,
                report.as_mut_ptr(),
                report.len(),
                &raw mut written,
            )
        };
        check_result(res, "mouse_encoder_encode")?;
        Ok(report.iter().copied().take(written).collect())
    }
}

impl Drop for MouseEncoder {
    fn drop(&mut self) {
        // SAFETY: Both handles are exclusively owned and freed once.
        unsafe {
            ghostty_mouse_event_free(self.event);
            ghostty_mouse_encoder_free(self.encoder);
        }
    }
}

use crate::error::{VtError, check_result};
use crate::pane::GhosttyPane;
use crate::types::KeyModeState;
use core::cell::Cell;
use core::ffi::c_void;
use core::fmt;
use core::marker::PhantomData;
use core::ptr;
use serde::{Deserialize, Serialize};
use termoth_vt_sys::{
    GHOSTTY_KEY_ACTION_PRESS, GHOSTTY_KEY_ACTION_RELEASE, GHOSTTY_KEY_ACTION_REPEAT,
    GHOSTTY_KEY_ENCODER_OPT_ALT_ESC_PREFIX, GHOSTTY_KEY_ENCODER_OPT_BACKARROW_KEY_MODE,
    GHOSTTY_KEY_ENCODER_OPT_CURSOR_KEY_APPLICATION,
    GHOSTTY_KEY_ENCODER_OPT_IGNORE_KEYPAD_WITH_NUMLOCK,
    GHOSTTY_KEY_ENCODER_OPT_KEYPAD_KEY_APPLICATION, GHOSTTY_KEY_ENCODER_OPT_KITTY_FLAGS,
    GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT, GHOSTTY_KEY_ENCODER_OPT_MODIFY_OTHER_KEYS_STATE_2,
    GHOSTTY_KEY_ENCODER_OPT_WIN32_INPUT, GHOSTTY_KITTY_KEY_ALL, GHOSTTY_KITTY_KEY_DISABLED,
    GHOSTTY_KITTY_KEY_DISAMBIGUATE, GHOSTTY_KITTY_KEY_REPORT_ALL,
    GHOSTTY_KITTY_KEY_REPORT_ALTERNATES, GHOSTTY_KITTY_KEY_REPORT_ASSOCIATED,
    GHOSTTY_KITTY_KEY_REPORT_EVENTS, GHOSTTY_MODS_ALT, GHOSTTY_MODS_ALT_SIDE,
    GHOSTTY_MODS_CAPS_LOCK, GHOSTTY_MODS_CTRL, GHOSTTY_MODS_CTRL_SIDE, GHOSTTY_MODS_NUM_LOCK,
    GHOSTTY_MODS_SHIFT, GHOSTTY_MODS_SHIFT_SIDE, GHOSTTY_MODS_SUPER, GHOSTTY_MODS_SUPER_SIDE,
    GHOSTTY_OPTION_AS_ALT_FALSE, GHOSTTY_OPTION_AS_ALT_LEFT, GHOSTTY_OPTION_AS_ALT_RIGHT,
    GHOSTTY_OPTION_AS_ALT_TRUE, GHOSTTY_OUT_OF_SPACE, GHOSTTY_SUCCESS, GhosttyKey,
    GhosttyKeyAction, GhosttyKeyEncoder, GhosttyKeyEvent, GhosttyKittyKeyFlags, GhosttyMods,
    GhosttyOptionAsAlt, GhosttyString, ghostty_key_encoder_encode, ghostty_key_encoder_free,
    ghostty_key_encoder_new, ghostty_key_encoder_set, ghostty_key_encoder_set_from_terminal,
    ghostty_key_event_free, ghostty_key_event_new, ghostty_key_event_set_action,
    ghostty_key_event_set_composing, ghostty_key_event_set_consumed_mods,
    ghostty_key_event_set_key, ghostty_key_event_set_mods,
    ghostty_key_event_set_unshifted_codepoint, ghostty_key_event_set_utf8,
};

/// Kitty keyboard protocol flag constants matching `ghostty/vt/key/encoder.h`.
pub mod kitty_key_flags {
    pub const DISABLED: u8 = super::GHOSTTY_KITTY_KEY_DISABLED;
    pub const DISAMBIGUATE: u8 = super::GHOSTTY_KITTY_KEY_DISAMBIGUATE;
    pub const REPORT_EVENTS: u8 = super::GHOSTTY_KITTY_KEY_REPORT_EVENTS;
    pub const REPORT_ALTERNATES: u8 = super::GHOSTTY_KITTY_KEY_REPORT_ALTERNATES;
    pub const REPORT_ALL: u8 = super::GHOSTTY_KITTY_KEY_REPORT_ALL;
    pub const REPORT_ASSOCIATED: u8 = super::GHOSTTY_KITTY_KEY_REPORT_ASSOCIATED;
    pub const ALL: u8 = super::GHOSTTY_KITTY_KEY_ALL;
}

/// Key press/release/repeat action.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyAction {
    Release,
    Press,
    Repeat,
}

impl KeyAction {
    fn to_raw(self) -> GhosttyKeyAction {
        match self {
            Self::Release => GHOSTTY_KEY_ACTION_RELEASE,
            Self::Press => GHOSTTY_KEY_ACTION_PRESS,
            Self::Repeat => GHOSTTY_KEY_ACTION_REPEAT,
        }
    }
}

/// macOS Option-as-Alt encoding policy.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OptionAsAlt {
    #[default]
    False,
    True,
    Left,
    Right,
}

impl OptionAsAlt {
    fn to_raw(self) -> GhosttyOptionAsAlt {
        match self {
            Self::False => GHOSTTY_OPTION_AS_ALT_FALSE,
            Self::True => GHOSTTY_OPTION_AS_ALT_TRUE,
            Self::Left => GHOSTTY_OPTION_AS_ALT_LEFT,
            Self::Right => GHOSTTY_OPTION_AS_ALT_RIGHT,
        }
    }
}

/// Modifier key bitmask matching `GHOSTTY_MODS_*`.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct KeyMods(pub u16);

impl KeyMods {
    pub const NONE: Self = Self(0);
    pub const SHIFT: Self = Self(GHOSTTY_MODS_SHIFT);
    pub const CTRL: Self = Self(GHOSTTY_MODS_CTRL);
    pub const ALT: Self = Self(GHOSTTY_MODS_ALT);
    pub const SUPER: Self = Self(GHOSTTY_MODS_SUPER);
    pub const CAPS_LOCK: Self = Self(GHOSTTY_MODS_CAPS_LOCK);
    pub const NUM_LOCK: Self = Self(GHOSTTY_MODS_NUM_LOCK);
    pub const SHIFT_RIGHT: Self = Self(GHOSTTY_MODS_SHIFT_SIDE);
    pub const CTRL_RIGHT: Self = Self(GHOSTTY_MODS_CTRL_SIDE);
    pub const ALT_RIGHT: Self = Self(GHOSTTY_MODS_ALT_SIDE);
    pub const SUPER_RIGHT: Self = Self(GHOSTTY_MODS_SUPER_SIDE);

    /// Combines two modifier sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the raw `GhosttyMods` bitmask.
    #[must_use]
    pub const fn bits(self) -> GhosttyMods {
        self.0
    }
}

/// Physical key code (W3C UI Events KeyboardEvent code backed by `GhosttyKey`).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyCode(pub GhosttyKey);

impl KeyCode {
    pub const UNIDENTIFIED: Self = Self(termoth_vt_sys::GHOSTTY_KEY_UNIDENTIFIED);
    pub const A: Self = Self(termoth_vt_sys::GHOSTTY_KEY_A);
    pub const B: Self = Self(termoth_vt_sys::GHOSTTY_KEY_B);
    pub const C: Self = Self(termoth_vt_sys::GHOSTTY_KEY_C);
    pub const D: Self = Self(termoth_vt_sys::GHOSTTY_KEY_D);
    pub const E: Self = Self(termoth_vt_sys::GHOSTTY_KEY_E);
    pub const F: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F);
    pub const G: Self = Self(termoth_vt_sys::GHOSTTY_KEY_G);
    pub const H: Self = Self(termoth_vt_sys::GHOSTTY_KEY_H);
    pub const I: Self = Self(termoth_vt_sys::GHOSTTY_KEY_I);
    pub const J: Self = Self(termoth_vt_sys::GHOSTTY_KEY_J);
    pub const K: Self = Self(termoth_vt_sys::GHOSTTY_KEY_K);
    pub const L: Self = Self(termoth_vt_sys::GHOSTTY_KEY_L);
    pub const M: Self = Self(termoth_vt_sys::GHOSTTY_KEY_M);
    pub const N: Self = Self(termoth_vt_sys::GHOSTTY_KEY_N);
    pub const O: Self = Self(termoth_vt_sys::GHOSTTY_KEY_O);
    pub const P: Self = Self(termoth_vt_sys::GHOSTTY_KEY_P);
    pub const Q: Self = Self(termoth_vt_sys::GHOSTTY_KEY_Q);
    pub const R: Self = Self(termoth_vt_sys::GHOSTTY_KEY_R);
    pub const S: Self = Self(termoth_vt_sys::GHOSTTY_KEY_S);
    pub const T: Self = Self(termoth_vt_sys::GHOSTTY_KEY_T);
    pub const U: Self = Self(termoth_vt_sys::GHOSTTY_KEY_U);
    pub const V: Self = Self(termoth_vt_sys::GHOSTTY_KEY_V);
    pub const W: Self = Self(termoth_vt_sys::GHOSTTY_KEY_W);
    pub const X: Self = Self(termoth_vt_sys::GHOSTTY_KEY_X);
    pub const Y: Self = Self(termoth_vt_sys::GHOSTTY_KEY_Y);
    pub const Z: Self = Self(termoth_vt_sys::GHOSTTY_KEY_Z);
    pub const ENTER: Self = Self(termoth_vt_sys::GHOSTTY_KEY_ENTER);
    pub const ESCAPE: Self = Self(termoth_vt_sys::GHOSTTY_KEY_ESCAPE);
    pub const BACKSPACE: Self = Self(termoth_vt_sys::GHOSTTY_KEY_BACKSPACE);
    pub const TAB: Self = Self(termoth_vt_sys::GHOSTTY_KEY_TAB);
    pub const SPACE: Self = Self(termoth_vt_sys::GHOSTTY_KEY_SPACE);
    pub const ARROW_UP: Self = Self(termoth_vt_sys::GHOSTTY_KEY_ARROW_UP);
    pub const ARROW_DOWN: Self = Self(termoth_vt_sys::GHOSTTY_KEY_ARROW_DOWN);
    pub const ARROW_LEFT: Self = Self(termoth_vt_sys::GHOSTTY_KEY_ARROW_LEFT);
    pub const ARROW_RIGHT: Self = Self(termoth_vt_sys::GHOSTTY_KEY_ARROW_RIGHT);
    pub const HOME: Self = Self(termoth_vt_sys::GHOSTTY_KEY_HOME);
    pub const END: Self = Self(termoth_vt_sys::GHOSTTY_KEY_END);
    pub const PAGE_UP: Self = Self(termoth_vt_sys::GHOSTTY_KEY_PAGE_UP);
    pub const PAGE_DOWN: Self = Self(termoth_vt_sys::GHOSTTY_KEY_PAGE_DOWN);
    pub const INSERT: Self = Self(termoth_vt_sys::GHOSTTY_KEY_INSERT);
    pub const DELETE: Self = Self(termoth_vt_sys::GHOSTTY_KEY_DELETE);
    pub const F1: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F1);
    pub const F2: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F2);
    pub const F3: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F3);
    pub const F4: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F4);
    pub const F5: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F5);
    pub const F6: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F6);
    pub const F7: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F7);
    pub const F8: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F8);
    pub const F9: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F9);
    pub const F10: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F10);
    pub const F11: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F11);
    pub const F12: Self = Self(termoth_vt_sys::GHOSTTY_KEY_F12);
}

/// Platform key event input for [`KeyEncoder::encode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEventInput<'a> {
    pub action: KeyAction,
    pub key: KeyCode,
    pub mods: KeyMods,
    pub consumed_mods: KeyMods,
    pub composing: bool,
    pub utf8: Option<&'a str>,
    pub unshifted_codepoint: Option<char>,
}

impl<'a> KeyEventInput<'a> {
    /// Constructs a simple key press event.
    #[must_use]
    pub const fn press(key: KeyCode, mods: KeyMods) -> Self {
        Self {
            action: KeyAction::Press,
            key,
            mods,
            consumed_mods: KeyMods::NONE,
            composing: false,
            utf8: None,
            unshifted_codepoint: None,
        }
    }
}

/// Lightweight, standalone keyboard encoder wrapping `GhosttyKeyEncoder`.
///
/// Designed to run locally in UI processes at 0-RTT by syncing [`KeyModeState`]
/// without requiring ownership of a [`GhosttyPane`].
pub struct KeyEncoder {
    encoder: GhosttyKeyEncoder,
    event: GhosttyKeyEvent,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `KeyEncoder` exclusively owns its `GhosttyKeyEncoder` and `GhosttyKeyEvent`
// handles with no shared references.
unsafe impl Send for KeyEncoder {}

impl KeyEncoder {
    /// Allocates a new key encoder initialized to legacy defaults.
    pub fn new() -> Result<Self, VtError> {
        let mut encoder: GhosttyKeyEncoder = ptr::null_mut();
        // SAFETY: Passing NULL allocator selects libghostty-vt's default allocator.
        check_result(
            unsafe { ghostty_key_encoder_new(ptr::null(), &raw mut encoder) },
            "key_encoder_new",
        )?;

        let mut event: GhosttyKeyEvent = ptr::null_mut();
        // SAFETY: Passing NULL allocator selects libghostty-vt's default allocator.
        let ev_res = unsafe { ghostty_key_event_new(ptr::null(), &raw mut event) };
        if let Err(err) = check_result(ev_res, "key_event_new") {
            // SAFETY: `encoder` was successfully initialized above.
            unsafe { ghostty_key_encoder_free(encoder) };
            return Err(err);
        }

        Ok(Self {
            encoder,
            event,
            _not_sync: PhantomData,
        })
    }

    /// Applies a [`KeyModeState`] snapshot directly (0-RTT local encoding without a terminal).
    pub fn apply_mode_state(&mut self, state: &KeyModeState) -> Result<(), VtError> {
        self.set_kitty_flags(state.kitty_flags)?;
        self.set_bool_opt(
            GHOSTTY_KEY_ENCODER_OPT_CURSOR_KEY_APPLICATION,
            state.cursor_key_application,
            "key_encoder_set(CURSOR_KEY_APPLICATION)",
        )?;
        self.set_bool_opt(
            GHOSTTY_KEY_ENCODER_OPT_KEYPAD_KEY_APPLICATION,
            state.keypad_key_application,
            "key_encoder_set(KEYPAD_KEY_APPLICATION)",
        )?;
        self.set_bool_opt(
            GHOSTTY_KEY_ENCODER_OPT_IGNORE_KEYPAD_WITH_NUMLOCK,
            state.ignore_keypad_with_numlock,
            "key_encoder_set(IGNORE_KEYPAD_WITH_NUMLOCK)",
        )?;
        self.set_bool_opt(
            GHOSTTY_KEY_ENCODER_OPT_ALT_ESC_PREFIX,
            state.alt_esc_prefix,
            "key_encoder_set(ALT_ESC_PREFIX)",
        )?;
        self.set_bool_opt(
            GHOSTTY_KEY_ENCODER_OPT_BACKARROW_KEY_MODE,
            state.backarrow_key_mode,
            "key_encoder_set(BACKARROW_KEY_MODE)",
        )?;
        self.set_bool_opt(
            GHOSTTY_KEY_ENCODER_OPT_MODIFY_OTHER_KEYS_STATE_2,
            state.modify_other_keys_state_2,
            "key_encoder_set(MODIFY_OTHER_KEYS_STATE_2)",
        )?;
        Ok(())
    }

    /// Sets the Kitty keyboard protocol flag bitmask (`kitty_key_flags::*`).
    pub fn set_kitty_flags(&mut self, flags: u8) -> Result<(), VtError> {
        let raw: GhosttyKittyKeyFlags = flags;
        // SAFETY: `self.encoder` is valid; `KITTY_FLAGS` expects `*const u8`.
        let res = unsafe {
            ghostty_key_encoder_set(
                self.encoder,
                GHOSTTY_KEY_ENCODER_OPT_KITTY_FLAGS,
                (&raw const raw).cast::<c_void>(),
            )
        };
        check_result(res, "key_encoder_set(KITTY_FLAGS)")
    }

    /// Configures macOS Option-as-Alt behavior.
    pub fn set_macos_option_as_alt(&mut self, mode: OptionAsAlt) -> Result<(), VtError> {
        let raw = mode.to_raw();
        // SAFETY: `self.encoder` is valid; `MACOS_OPTION_AS_ALT` expects `*const GhosttyOptionAsAlt`.
        let res = unsafe {
            ghostty_key_encoder_set(
                self.encoder,
                GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT,
                (&raw const raw).cast::<c_void>(),
            )
        };
        check_result(res, "key_encoder_set(MACOS_OPTION_AS_ALT)")
    }

    /// Enables or disables `win32-input-mode` encoding.
    pub fn set_win32_input(&mut self, enabled: bool) -> Result<(), VtError> {
        self.set_bool_opt(
            GHOSTTY_KEY_ENCODER_OPT_WIN32_INPUT,
            enabled,
            "key_encoder_set(WIN32_INPUT)",
        )
    }

    /// Synchronizes all terminal-derived modes directly from a live [`GhosttyPane`].
    pub fn sync_from_pane(&mut self, pane: &GhosttyPane) -> Result<(), VtError> {
        // SAFETY: Both `self.encoder` and `pane.raw_terminal()` are live handles.
        let res =
            unsafe { ghostty_key_encoder_set_from_terminal(self.encoder, pane.raw_terminal()) };
        check_result(res, "key_encoder_set_from_terminal")
    }

    /// Encodes a key event into terminal escape bytes (empty `Vec` if key produces no output).
    pub fn encode(&mut self, input: &KeyEventInput<'_>) -> Result<Vec<u8>, VtError> {
        // SAFETY: `self.event` and `self.encoder` are valid and exclusively borrowed.
        unsafe {
            check_result(
                ghostty_key_event_set_action(self.event, input.action.to_raw()),
                "key_event_set_action",
            )?;
            check_result(
                ghostty_key_event_set_key(self.event, input.key.0),
                "key_event_set_key",
            )?;
            check_result(
                ghostty_key_event_set_mods(self.event, input.mods.bits()),
                "key_event_set_mods",
            )?;
            check_result(
                ghostty_key_event_set_consumed_mods(self.event, input.consumed_mods.bits()),
                "key_event_set_consumed_mods",
            )?;
            check_result(
                ghostty_key_event_set_composing(self.event, input.composing),
                "key_event_set_composing",
            )?;
            check_result(
                ghostty_key_event_set_unshifted_codepoint(
                    self.event,
                    input.unshifted_codepoint.map_or(0, u32::from),
                ),
                "key_event_set_unshifted_codepoint",
            )?;

            let utf8_str = match input.utf8 {
                Some(s) if !s.is_empty() => GhosttyString {
                    ptr: s.as_ptr(),
                    len: s.len(),
                },
                _ => GhosttyString::default(),
            };
            check_result(
                ghostty_key_event_set_utf8(self.event, utf8_str),
                "key_event_set_utf8",
            )?;
        }

        let encode_result = self.encode_into_vec();

        // CRITICAL: Clear borrowed `utf8` pointer before `input` drops so `self.event`
        // never retains a dangling pointer across calls (per key/event.h).
        // SAFETY: `self.event` is valid; empty `GhosttyString` clears text.
        let _ = unsafe { ghostty_key_event_set_utf8(self.event, GhosttyString::default()) };

        encode_result
    }

    fn encode_into_vec(&mut self) -> Result<Vec<u8>, VtError> {
        let mut stack_buf = [0u8; 128];
        let mut written: usize = 0;
        // SAFETY: `stack_buf` is writable for `stack_buf.len()` bytes.
        let res = unsafe {
            ghostty_key_encoder_encode(
                self.encoder,
                self.event,
                stack_buf.as_mut_ptr(),
                stack_buf.len(),
                &raw mut written,
            )
        };
        if res == GHOSTTY_SUCCESS {
            let n = written.min(stack_buf.len());
            return Ok(stack_buf[..n].to_vec());
        }
        if res == GHOSTTY_OUT_OF_SPACE {
            const MAX_KEY_ENCODE_BYTES: usize = 4096;
            if written > MAX_KEY_ENCODE_BYTES {
                return Err(VtError::LimitExceeded {
                    context: "key_encoder_encode",
                });
            }
            let mut heap_buf = vec![0u8; written];
            let mut final_written: usize = 0;
            // SAFETY: `heap_buf` has exact capacity `written`.
            let retry = unsafe {
                ghostty_key_encoder_encode(
                    self.encoder,
                    self.event,
                    heap_buf.as_mut_ptr(),
                    heap_buf.len(),
                    &raw mut final_written,
                )
            };
            check_result(retry, "key_encoder_encode(retry)")?;
            heap_buf.truncate(final_written.min(heap_buf.len()));
            return Ok(heap_buf);
        }
        check_result(res, "key_encoder_encode")?;
        Ok(Vec::new())
    }

    fn set_bool_opt(
        &mut self,
        opt: termoth_vt_sys::GhosttyKeyEncoderOption,
        value: bool,
        context: &'static str,
    ) -> Result<(), VtError> {
        // SAFETY: `self.encoder` is valid and `opt` expects `*const bool`.
        let res = unsafe {
            ghostty_key_encoder_set(self.encoder, opt, (&raw const value).cast::<c_void>())
        };
        check_result(res, context)
    }
}

impl fmt::Debug for KeyEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyEncoder").finish_non_exhaustive()
    }
}

impl Drop for KeyEncoder {
    fn drop(&mut self) {
        // SAFETY: Both handles were created with the default allocator and are owned exclusively.
        unsafe {
            ghostty_key_event_free(self.event);
            ghostty_key_encoder_free(self.encoder);
        }
    }
}

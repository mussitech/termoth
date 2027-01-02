//! The macOS hooks that GPUI does not offer. Empty on other platforms.
//!
//! GPUI has no `applicationShouldTerminate:`, so the Dock's Quit and a scripted quit would end
//! the app without asking. Its window move is only the system's, which can be refused, so a title
//! bar the app draws is dragged through [`WindowDrag`]. All `unsafe` is confined to `sys.rs`.
#![cfg(target_os = "macos")]
#![deny(unsafe_code)]

mod gesture;
mod window_drag;

// Minimal Objective-C runtime `unsafe` is strictly confined to `sys.rs`.
#[allow(unsafe_code)]
mod sys;

pub use gesture::DRAG_THRESHOLD;
pub use sys::intercept_quit;
pub use window_drag::WindowDrag;

/// Why a hook was not installed. The app then quits as it did without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HookError {
    #[error("not on the main thread")]
    NotMainThread,
    #[error("the app delegate class is not registered")]
    NoDelegateClass,
    #[error("the app delegate already answers a request to terminate, or refuses the method")]
    Refused,
    #[error("the hook is already installed")]
    AlreadyInstalled,
}

const fn code(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

const CORE_EVENT_CLASS: u32 = code(b"aevt");
const QUIT_EVENT_ID: u32 = code(b"quit");
const QUIT_REASON: u32 = code(b"why?");

/// The Apple event being handled when the app is asked to terminate.
#[derive(Debug, Clone, Copy)]
struct AppleEvent {
    class: u32,
    id: u32,
    /// The reason it gives for quitting, zero when that cannot be read. `None` without one.
    reason: Option<u32>,
}

/// Whether a person, or a script, asked to quit: the Dock's Quit or a quit event, which give no
/// reason. The app's own quit comes with no event. With any reason, known or not, the system is
/// asking and is never held up.
fn is_persons_quit(event: Option<AppleEvent>) -> bool {
    event.is_some_and(|event| {
        event.class == CORE_EVENT_CLASS && event.id == QUIT_EVENT_ID && event.reason.is_none()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_persons_quit_is_held() {
        let quit = |reason| {
            Some(AppleEvent {
                class: CORE_EVENT_CLASS,
                id: QUIT_EVENT_ID,
                reason,
            })
        };
        assert!(is_persons_quit(quit(None)));
        // Quit all, shut down, restart and log out, then one nobody has named.
        for reason in [
            b"quia", b"shut", b"rest", b"rsdn", b"rrst", b"logo", b"rlgo", b"what",
        ] {
            assert!(!is_persons_quit(quit(Some(code(reason)))));
        }
        // The app's own quit, and any other event being handled.
        assert!(!is_persons_quit(None));
        assert!(!is_persons_quit(Some(AppleEvent {
            class: CORE_EVENT_CLASS,
            id: code(b"odoc"),
            reason: None,
        })));
    }
}

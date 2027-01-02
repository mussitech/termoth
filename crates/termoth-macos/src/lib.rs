//! The macOS app-delegate hooks that GPUI does not offer. Empty on other platforms.
//!
//! GPUI has no `applicationShouldTerminate:`, so the Dock's Quit and a scripted quit would end
//! the app without asking. All `unsafe` is confined to `sys.rs`.
#![cfg(target_os = "macos")]

mod sys;

pub use sys::{bring_to_front, intercept_quit};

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
/// The reasons that say the session is ending: log out, restart and shut down, each as asked
/// with and without the system's own question.
const SESSION_END: [u32; 6] = [
    code(b"logo"),
    code(b"rlgo"),
    code(b"rrst"),
    code(b"rest"),
    code(b"rsdn"),
    code(b"shut"),
];

/// The Apple event being handled when the app is asked to terminate.
#[derive(Debug, Clone, Copy)]
struct AppleEvent {
    class: u32,
    id: u32,
    /// `None` when it gives none that can be read.
    reason: Option<u32>,
}

/// Whether a person, or a script, asked to quit: the Dock's Quit or a quit event. The app's own
/// quit comes with no event, and a session that ends must not be held.
fn is_persons_quit(event: Option<AppleEvent>) -> bool {
    event.is_some_and(|event| {
        event.class == CORE_EVENT_CLASS
            && event.id == QUIT_EVENT_ID
            && event
                .reason
                .is_none_or(|reason| !SESSION_END.contains(&reason))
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
        assert!(is_persons_quit(quit(Some(code(b"what")))));
        for reason in SESSION_END {
            assert!(!is_persons_quit(quit(Some(reason))));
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

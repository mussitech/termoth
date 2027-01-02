//! What Termoth asks of the operating system that gpui does not answer.

/// Whether the system lets Termoth show notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Allowed,
    Refused,
    /// This copy cannot show any: on macOS it is not an app bundle.
    Unavailable,
}

/// Asks to show notifications and sends the answer. macOS shows its dialog only the first time
/// ever, so this is called only after the person turned the setting on.
#[cfg(target_os = "macos")]
pub fn ask_notification_permission(answer: async_channel::Sender<Permission>) {
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_foundation::{NSBundle, NSError};
    use objc2_user_notifications::{UNAuthorizationOptions, UNUserNotificationCenter};

    // The notification center aborts a process that is not a bundle.
    if NSBundle::mainBundle().bundleIdentifier().is_none() {
        let _ = answer.try_send(Permission::Unavailable);
        return;
    }
    let reply = RcBlock::new(move |granted: Bool, _: *mut NSError| {
        let permission = if granted.as_bool() {
            Permission::Allowed
        } else {
            Permission::Refused
        };
        let _ = answer.try_send(permission);
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert, &reply);
}

/// Neither Windows nor Linux asks before a program shows notifications.
#[cfg(not(target_os = "macos"))]
pub fn ask_notification_permission(answer: async_channel::Sender<Permission>) {
    let _ = answer.try_send(Permission::Allowed);
}

/// The system's Reduced Motion, where Termoth reads it.
// shortcut: read again on window activation, so a change made while Termoth stays in front waits
// for the next one. Observing the system's event needs unsafe, which this crate forbids.
#[cfg(target_os = "macos")]
#[must_use]
pub fn reduced_motion() -> Option<bool> {
    use objc2_app_kit::NSWorkspace;

    Some(NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion())
}

#[cfg(not(target_os = "macos"))]
#[must_use]
pub const fn reduced_motion() -> Option<bool> {
    None
}

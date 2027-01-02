//! Minimal Objective-C runtime and AppKit calls for the app delegate.
//!
//! All `unsafe` interactions in `termoth-macos` are strictly confined to this module and
//! documented with explicit `// SAFETY:` invariants.

use std::cell::OnceCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{class, msg_send, sel};

use super::{AppleEvent, HookError, QUIT_REASON, is_persons_quit};

/// The delegate class `gpui_platform_macos` registers when the binary loads.
const DELEGATE_CLASS: &std::ffi::CStr = c"GPUIApplicationDelegate";
const TERMINATE_CANCEL: usize = 0;
const TERMINATE_NOW: usize = 1;

type TakeQuit = Box<dyn Fn() -> bool>;

thread_local! {
    /// Set and read on the main thread only.
    static TAKE_QUIT: OnceCell<TakeQuit> = const { OnceCell::new() };
}

/// Hands a person's quit from the Dock or a script to `take`. When it returns `true` the app
/// stays, and quitting is then the caller's to do; `false` lets the app terminate at once.
/// `take` runs inside AppKit's event handling: it must not block, panic or enter the UI.
///
/// # Errors
///
/// When the hook cannot be installed; the app then quits as it did without one.
pub fn intercept_quit(take: impl Fn() -> bool + 'static) -> Result<(), HookError> {
    if !on_main_thread() {
        return Err(HookError::NotMainThread);
    }
    let class = AnyClass::get(DELEGATE_CLASS).ok_or(HookError::NoDelegateClass)?;
    TAKE_QUIT.with(|cell| {
        cell.set(Box::new(take))
            .map_err(|_| HookError::AlreadyInstalled)
    })?;
    let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize =
        should_terminate;
    // SAFETY: `Imp` is the untyped form of a method's function pointer; the runtime calls it with
    // the receiver, the selector and the arguments that the type string below declares, which are
    // those of `method`.
    let imp: Imp = unsafe { std::mem::transmute(method) };
    // SAFETY: `class` is a registered class, which lives as long as the process, and adding a
    // method to one is allowed. "Q@:@" is an `NSUInteger` returned for an object, a selector and
    // an object. An existing method is left as it is and the call says so.
    let added = unsafe {
        objc2::ffi::class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            sel!(applicationShouldTerminate:),
            imp,
            c"Q@:@".as_ptr(),
        )
    };
    if added.as_bool() {
        Ok(())
    } else {
        Err(HookError::Refused)
    }
}

extern "C-unwind" fn should_terminate(
    _delegate: *mut AnyObject,
    _selector: Sel,
    _application: *mut AnyObject,
) -> usize {
    let held =
        is_persons_quit(current_event()) && TAKE_QUIT.with(|take| take.get().is_some_and(|f| f()));
    if held {
        TERMINATE_CANCEL
    } else {
        TERMINATE_NOW
    }
}

/// The Apple event being handled, if any.
fn current_event() -> Option<AppleEvent> {
    // SAFETY: a class method of Foundation that takes nothing and returns an object.
    let manager: Option<Retained<AnyObject>> =
        unsafe { msg_send![class!(NSAppleEventManager), sharedAppleEventManager] };
    // SAFETY: `currentAppleEvent` returns an `NSAppleEventDescriptor` or nil.
    let event: Option<Retained<AnyObject>> = unsafe { msg_send![&*manager?, currentAppleEvent] };
    let event = event?;
    // SAFETY: `eventClass` of an `NSAppleEventDescriptor` returns a four-character code.
    let class: u32 = unsafe { msg_send![&*event, eventClass] };
    // SAFETY: `eventID` of an `NSAppleEventDescriptor` returns a four-character code.
    let id: u32 = unsafe { msg_send![&*event, eventID] };
    // SAFETY: `attributeDescriptorForKeyword:` takes a keyword and returns a descriptor or nil.
    let why: Option<Retained<AnyObject>> =
        unsafe { msg_send![&*event, attributeDescriptorForKeyword: QUIT_REASON] };
    let reason = why.and_then(|why| {
        // SAFETY: `enumCodeValue` of a descriptor returns a code, zero when it holds none.
        let as_enum: u32 = unsafe { msg_send![&*why, enumCodeValue] };
        // SAFETY: `typeCodeValue` of a descriptor returns a code, zero when it holds none.
        let as_type: u32 = unsafe { msg_send![&*why, typeCodeValue] };
        [as_enum, as_type].into_iter().find(|&code| code != 0)
    });
    Some(AppleEvent { class, id, reason })
}

/// Shows the app and its windows again, hidden or minimised, in front of other apps. Does
/// nothing off the main thread.
pub fn bring_to_front() {
    if !on_main_thread() {
        return;
    }
    // SAFETY: a class method of AppKit that returns the application object, on the main thread.
    // It is only called once GPUI has created that object with its own subclass.
    let app: Option<Retained<AnyObject>> =
        unsafe { msg_send![class!(NSApplication), sharedApplication] };
    let Some(app) = app else {
        return;
    };
    // SAFETY: `unhide:` takes a sender, which may be nil.
    let () = unsafe { msg_send![&*app, unhide: None::<&AnyObject>] };
    // SAFETY: `windows` returns an array of the app's windows.
    let windows: Option<Retained<AnyObject>> = unsafe { msg_send![&*app, windows] };
    if let Some(windows) = windows {
        // SAFETY: `count` of an array returns an `NSUInteger`.
        let count: usize = unsafe { msg_send![&*windows, count] };
        for index in 0..count {
            // SAFETY: `index` is below the count, and nothing changes this array meanwhile.
            let window: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*windows, objectAtIndex: index] };
            let Some(window) = window else { continue };
            // SAFETY: `isMiniaturized` of a window returns a `BOOL`.
            let minimised: Bool = unsafe { msg_send![&*window, isMiniaturized] };
            if minimised.as_bool() {
                // SAFETY: `deminiaturize:` takes a sender, which may be nil.
                let () = unsafe { msg_send![&*window, deminiaturize: None::<&AnyObject>] };
            }
        }
    }
    // SAFETY: `activateIgnoringOtherApps:` takes a `BOOL`.
    let () = unsafe { msg_send![&*app, activateIgnoringOtherApps: Bool::YES] };
}

fn on_main_thread() -> bool {
    // SAFETY: a class method of Foundation that returns a `BOOL`, callable from any thread.
    let main: Bool = unsafe { msg_send![class!(NSThread), isMainThread] };
    main.as_bool()
}

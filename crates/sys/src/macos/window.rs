use crate::Error;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSNormalWindowLevel, NSPopUpMenuWindowLevel, NSView, NSWindow,
    NSWindowCollectionBehavior,
};
use raw_window_handle::{RawWindowHandle, WindowHandle};

/// Lets the window open on the space in use, next to an app in full screen
/// too, and keeps it out of Mission Control and the round of Cmd+`.
pub fn prepare(window: WindowHandle<'_>) -> Result<(), Error> {
    let (window, _) = native(window)?;
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::MoveToActiveSpace
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Transient
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    Ok(())
}

/// Puts the window above all others, or without `on_top` above the ordinary
/// ones. With `activate` it also gets the keyboard. Otherwise the app in front
/// stays there.
pub fn raise(window: WindowHandle<'_>, on_top: bool, activate: bool) -> Result<(), Error> {
    let (window, mtm) = native(window)?;
    let app = NSApplication::sharedApplication(mtm);
    // `give_way` hides the whole app, and no window of a hidden app shows.
    app.unhideWithoutActivation();
    // An app that covers the whole screen can be above the menu bar, and the
    // toolkits only go up to the level of floating panels, which is below that.
    window.setLevel(if on_top {
        NSPopUpMenuWindowLevel
    } else {
        NSNormalWindowLevel
    });
    window.orderFrontRegardless();
    if activate {
        // The newer `activate` only asks, and the app in front may keep its place.
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        window.makeKeyWindow();
    }
    Ok(())
}

fn native(window: WindowHandle<'_>) -> Result<(Retained<NSWindow>, MainThreadMarker), Error> {
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| Error::Os("a window can only be changed on the main thread".into()))?;
    let RawWindowHandle::AppKit(handle) = window.as_raw() else {
        return Err(Error::Os("this is not a window of macOS".into()));
    };
    // SAFETY: the handle is borrowed, so its view is alive, and this is the main thread.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    let window = view
        .window()
        .ok_or_else(|| Error::Os("the view is not in a window".into()))?;
    Ok((window, mtm))
}

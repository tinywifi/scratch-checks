use crate::Error;
use crate::notice::{QUIET_FOR, SHOWN_FOR, layout};
use crate::shell::contained;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibilityAnnouncementKey, NSAccessibilityAnnouncementRequestedNotification,
    NSAccessibilityPostNotificationWithUserInfo, NSApplication, NSBackingStoreType, NSBeep,
    NSLineBreakMode, NSPanel, NSScreen, NSStatusWindowLevel, NSTextField,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString, NSTimer};
use std::cell::RefCell;
use std::ptr::NonNull;
use std::time::Duration;

thread_local! {
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

struct Shown {
    panel: Retained<NSPanel>,
    label: Retained<NSTextField>,
    timer: Retained<NSTimer>,
    /// Speaks the last text once the texts pause.
    speaks: Option<Retained<NSTimer>>,
}

impl Shown {
    fn stop_timers(&self) {
        self.timer.invalidate();
        if let Some(speaks) = &self.speaks {
            speaks.invalidate();
        }
    }
}

/// A notice that is still on the screen gets the new text and two more seconds.
/// A screen reader hears the first text, and the last one once the texts pause.
/// Main thread only.
pub fn show(text: &str) -> Result<(), Error> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err(Error::Os(
            "a notice can only be shown from the main thread".into(),
        ));
    };
    let text = NSString::from_str(text);
    let (panel, label, speaks) = match SHOWN.take() {
        Some(shown) => {
            shown.stop_timers();
            fill(&shown.panel, &shown.label, &text, mtm);
            let speaks = after(QUIET_FOR, move || announce(&text, mtm));
            (shown.panel, shown.label, Some(speaks))
        }
        None => {
            let (panel, label) = make_panel(mtm);
            fill(&panel, &label, &text, mtm);
            // Shows it without making our app the active one.
            panel.orderFrontRegardless();
            announce(&text, mtm);
            (panel, label, None)
        }
    };
    SHOWN.replace(Some(Shown {
        panel,
        label,
        timer: after(SHOWN_FOR, hide),
        speaks,
    }));
    Ok(())
}

fn after(time: Duration, run: impl Fn() + 'static) -> Retained<NSTimer> {
    let block = RcBlock::new(move |_: NonNull<NSTimer>| contained(&run));
    // SAFETY: the block runs on the run loop of this thread, which made it.
    unsafe {
        NSTimer::scheduledTimerWithTimeInterval_repeats_block(time.as_secs_f64(), false, &block)
    }
}

/// The alert sound from the user's settings.
pub fn sound() {
    NSBeep();
}

fn hide() {
    if let Some(shown) = SHOWN.take() {
        shown.stop_timers();
        shown.panel.close();
    }
}

/// Gives the panel its text, and the size and place that go with it.
fn fill(panel: &NSPanel, label: &NSTextField, text: &NSString, mtm: MainThreadMarker) {
    label.setStringValue(text);
    label.sizeToFit();
    let natural = label.frame().size;
    let line = NSSize::new(
        natural.width.min(f64::from(layout::WIDEST_TEXT)),
        natural.height,
    );
    let (beside, above) = (
        f64::from(layout::BESIDE_TEXT),
        f64::from(layout::ABOVE_TEXT),
    );
    label.setFrame(NSRect::new(NSPoint::new(beside, above), line));
    let size = NSSize::new(line.width + 2.0 * beside, line.height + 2.0 * above);
    panel.setFrame_display(NSRect::new(corner(size, mtm), size), true);
}

fn make_panel(mtm: MainThreadMarker) -> (Retained<NSPanel>, Retained<NSTextField>) {
    let label = NSTextField::labelWithString(&NSString::new(), mtm);
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        NSRect::ZERO,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: we hold a reference of our own, so closing must not take one.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(NSStatusWindowLevel);
    panel.setIgnoresMouseEvents(true);
    // Our app is hidden or in the background nearly always.
    panel.setHidesOnDeactivate(false);
    panel.setCanHide(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    if let Some(content) = panel.contentView() {
        content.addSubview(&label);
    }
    (panel, label)
}

/// Below the menu bar on the right, on the screen that has the keyboard.
fn corner(size: NSSize, mtm: MainThreadMarker) -> NSPoint {
    let Some(screen) = NSScreen::mainScreen(mtm) else {
        return NSPoint::ZERO;
    };
    let area = screen.visibleFrame();
    let gap = f64::from(layout::FROM_EDGE);
    NSPoint::new(
        area.origin.x + area.size.width - size.width - gap,
        area.origin.y + area.size.height - size.height - gap,
    )
}

fn announce(text: &NSString, mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    let text: &AnyObject = text.as_ref();
    // SAFETY: the constants are always there, and this key takes a string.
    unsafe {
        NSAccessibilityPostNotificationWithUserInfo(
            app.as_ref(),
            NSAccessibilityAnnouncementRequestedNotification,
            Some(&NSDictionary::from_slices(
                &[NSAccessibilityAnnouncementKey],
                &[text],
            )),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_from_another_thread_is_an_error() {
        // Tests never run on the main thread.
        assert!(matches!(show("1 clip saved"), Err(Error::Os(_))));
    }
}

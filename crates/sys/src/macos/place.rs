use crate::place::{Asking, Logical, Monitor, PATIENCE, Point, Rect, believable, from_bottom_left};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSScreen, NSWorkspace};
use objc2_application_services::{AXError, AXIsProcessTrusted, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFRetained, CFString, CFType, CFUUID, CGRect};
use objc2_core_graphics::CGEvent;
use objc2_foundation::{NSNumber, NSRect, ns_string};
use std::ptr::NonNull;
use std::time::Instant;

static APP: Asking = Asking::new();

/// Main thread only, elsewhere the list is empty.
pub fn monitors() -> Vec<Monitor<Logical>> {
    MainThreadMarker::new().map(screens).unwrap_or_default()
}

pub fn pointer() -> Option<Point<Logical>> {
    let event = CGEvent::new(None)?;
    // Unlike the window system, events already count y from the top.
    let point = CGEvent::location(Some(&event));
    Some(Point::new(point.x, point.y))
}

/// The text caret of the app in front, so call it before our window opens.
/// `None` without the Accessibility permission, which is never asked for
/// here, and when the app does not report a caret or answer in time. With
/// text selected it is the area of the selection.
pub fn caret(monitors: &[Monitor<Logical>]) -> Option<Rect<Logical>> {
    let deadline = Instant::now() + PATIENCE;
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let pid = app.processIdentifier();
    // Asking ourselves would wait for the very thread that is waiting here.
    if pid == std::process::id() as i32 {
        return None;
    }
    let caret = APP.ask(deadline, move || ask_for_caret(pid))?;
    believable(monitors, caret)
}

fn screens(mtm: MainThreadMarker) -> Vec<Monitor<Logical>> {
    let screens = NSScreen::screens(mtm);
    // The first one has the menu bar, and all coordinates start from it.
    let Some(main_height) = screens.firstObject().map(|main| main.frame().size.height) else {
        return Vec::new();
    };
    let turned = |rect: NSRect| {
        let (origin, size) = (rect.origin, rect.size);
        from_bottom_left(origin.x, origin.y, size.width, size.height, main_height)
    };
    screens
        .iter()
        .map(|screen| Monitor {
            name: stable_name(&screen),
            area: turned(screen.frame()),
            work: turned(screen.visibleFrame()),
            scale: screen.backingScaleFactor(),
        })
        .collect()
}

// Display numbers can change when a screen comes back, its UUID does not.
fn stable_name(screen: &NSScreen) -> String {
    display_id(screen)
        .and_then(display_uuid)
        .unwrap_or_else(|| screen.localizedName().to_string())
}

fn display_id(screen: &NSScreen) -> Option<u32> {
    let number = screen
        .deviceDescription()
        .objectForKey(ns_string!("NSScreenNumber"))?;
    Some(number.downcast::<NSNumber>().ok()?.unsignedIntValue())
}

fn display_uuid(display: u32) -> Option<String> {
    // SAFETY: takes any number and gives null for an unknown one.
    let uuid = NonNull::new(unsafe { CGDisplayCreateUUIDFromDisplayID(display) })?;
    // SAFETY: a create call hands over one reference.
    let uuid: CFRetained<CFUUID> = unsafe { CFRetained::from_raw(uuid) };
    Some(CFUUID::new_string(None, Some(&uuid))?.to_string())
}

fn ask_for_caret(pid: i32) -> Option<Rect<Logical>> {
    // SAFETY: plain query, which does not show the system's prompt.
    if !unsafe { AXIsProcessTrusted() } {
        return None;
    }
    // SAFETY: any process number is accepted.
    let app = unsafe { AXUIElement::new_application(pid) };
    let focused = attribute(&app, "AXFocusedUIElement")?
        .downcast::<AXUIElement>()
        .ok()?;
    let selection = attribute(&focused, "AXSelectedTextRange")?;
    let mut bounds: *const CFType = std::ptr::null();
    limit_wait(&focused);
    // SAFETY: the parameter is the range this element gave us, and `bounds` outlives the call.
    let error = unsafe {
        focused.copy_parameterized_attribute_value(
            &CFString::from_static_str("AXBoundsForRange"),
            &selection,
            NonNull::from(&mut bounds),
        )
    };
    let bounds = copied(error, bounds)?.downcast::<AXValue>().ok()?;
    let mut rect = CGRect::default();
    // SAFETY: the type asked for is the type of `rect`; any other value gives false.
    let is_rect = unsafe { bounds.value(AXValueType::CGRect, NonNull::from(&mut rect).cast()) };
    // Accessibility counts y from the top, unlike the window system.
    is_rect.then(|| {
        Rect::new(
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        )
    })
}

fn attribute(element: &AXUIElement, name: &'static str) -> Option<CFRetained<CFType>> {
    limit_wait(element);
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `value` outlives the call.
    let error = unsafe {
        element.copy_attribute_value(&CFString::from_static_str(name), NonNull::from(&mut value))
    };
    copied(error, value)
}

// Without this the system waits six seconds for a hung app.
fn limit_wait(element: &AXUIElement) {
    // SAFETY: affects only this element.
    unsafe { element.set_messaging_timeout(PATIENCE.as_secs_f32()) };
}

fn copied(error: AXError, value: *const CFType) -> Option<CFRetained<CFType>> {
    if error != AXError::Success {
        return None;
    }
    // SAFETY: a copy call that succeeds hands over one reference.
    Some(unsafe { CFRetained::from_raw(NonNull::new(value.cast_mut())?) })
}

// Public, but not in the bindings.
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *mut CFUUID;
}

#[cfg(test)]
mod tests {
    use super::*;

    // What needs the main thread is in tests/macos_place.rs.

    #[test]
    fn the_list_is_empty_away_from_the_main_thread() {
        let elsewhere = std::thread::spawn(monitors).join().expect("no panic");
        assert!(elsewhere.is_empty());
    }

    #[test]
    fn a_process_that_is_gone_has_no_caret() {
        assert_eq!(ask_for_caret(i32::MAX), None);
    }
}

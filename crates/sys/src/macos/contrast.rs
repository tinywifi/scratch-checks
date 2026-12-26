use crate::Error;
use crate::contrast::{Contrast, on_difference};
use crate::shell::contained;
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSColor, NSColorSpace, NSSystemColorsDidChangeNotification, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSOperationQueue};
use std::ptr::NonNull;
use std::rc::Rc;

/// Any thread.
pub fn read() -> Contrast {
    Contrast {
        high: NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast(),
        accent: NSColor::controlAccentColor()
            .colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())
            .map(|c| {
                [c.redComponent(), c.greenComponent(), c.blueComponent()]
                    .map(|v| (v * 255.).round() as u8)
            }),
        ..Contrast::default()
    }
}

/// Dropping it ends the watch.
pub struct Watch {
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    colours: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

/// Main thread only: that is where the system tells about it, and where the
/// callback runs.
pub fn watch(on_change: Box<dyn Fn(Contrast)>) -> Result<Watch, Error> {
    if MainThreadMarker::new().is_none() {
        return Err(Error::Os(
            "contrast can only be watched from the main thread".into(),
        ));
    }
    let check = Rc::new(on_difference(read, on_change));
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        // Ending the watch in the callback frees this block while it runs.
        let check = Rc::clone(&check);
        contained(&*check)
    });
    // SAFETY: without a queue the block runs on the thread that posts, which is
    // the main thread. We are on it too, so the block never has to be Send.
    let observer = unsafe {
        center().addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
            None,
            None,
            &block,
        )
    };
    // SAFETY: dispatch to the main queue where the block and its Rc live.
    let colours = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSSystemColorsDidChangeNotification),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &block,
        )
    };
    Ok(Watch { observer, colours })
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: this is the object that adding the observer returned.
        unsafe {
            center().removeObserver((*self.observer).as_ref());
            NSNotificationCenter::defaultCenter().removeObserver((*self.colours).as_ref());
        }
    }
}

fn center() -> Retained<NSNotificationCenter> {
    NSWorkspace::sharedWorkspace().notificationCenter()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watch_from_another_thread_is_an_error() {
        // Tests never run on the main thread.
        assert!(matches!(watch(Box::new(|_| {})), Err(Error::Os(_))));
    }

    #[test]
    fn there_is_no_text_scale() {
        let state = read();
        assert_eq!(state.text_scale, 1.0);
        assert_eq!(state.colours, None);
    }
}

use crate::Error;
use crate::shell::contained;
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{NSWorkspace, NSWorkspaceDidWakeNotification};
use objc2_foundation::{NSNotification, NSNotificationCenter};
use std::ptr::NonNull;
use std::rc::Rc;

/// Dropping it ends the watch.
pub struct Watch {
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

/// Main thread only: that is where the system tells about it, and where the
/// callback runs.
pub fn watch(on_wake: Box<dyn Fn()>) -> Result<Watch, Error> {
    if MainThreadMarker::new().is_none() {
        return Err(Error::Os(
            "waking can only be watched from the main thread".into(),
        ));
    }
    let on_wake: Rc<dyn Fn()> = Rc::from(on_wake);
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        // Ending the watch in the callback frees this block while it runs.
        let on_wake = Rc::clone(&on_wake);
        contained(&*on_wake)
    });
    // SAFETY: without a queue the block runs on the thread that posts, which is
    // the main thread. We are on it too, so the block never has to be Send.
    let observer = unsafe {
        center().addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidWakeNotification),
            None,
            None,
            &block,
        )
    };
    Ok(Watch { observer })
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: this is the object that adding the observer returned.
        unsafe { center().removeObserver((*self.observer).as_ref()) };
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
        assert!(matches!(watch(Box::new(|| {})), Err(Error::Os(_))));
    }
}

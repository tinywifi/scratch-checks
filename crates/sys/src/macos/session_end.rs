use crate::session_end::End;
use crate::shell::contained;
use crate::{Error, wake};
use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::NSApplicationWillTerminateNotification;
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSNotification, NSNotificationCenter,
};
use std::ptr::NonNull;
use std::rc::Rc;

/// `kAEQuitReason`. The system gives it when the session ends.
const WHY: u32 = u32::from_be_bytes(*b"why?");

/// Dropping it ends the watch.
pub struct Watch {
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

/// AppKit posts `NSApplicationWillTerminateNotification` from `terminate:`,
/// which is where Cmd+Q, "Quit" in the menu of the Dock and signing out,
/// restarting or shutting down all lead. A process that is killed, as with
/// "Force Quit", hears nothing.
///
/// The wake watch stands for the main thread: it can only be made there and
/// cannot leave it.
pub fn watch(_wake: &wake::Watch, on_end: Box<dyn Fn(End)>) -> Result<Watch, Error> {
    let on_end: Rc<dyn Fn(End)> = Rc::from(on_end);
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        // Ending the watch in the callback frees this block while it runs.
        let on_end = Rc::clone(&on_end);
        contained(|| on_end(end()))
    });
    // SAFETY: without a queue the block runs on the thread that posts, which is
    // the main thread. We are on it too, so the block never has to be Send.
    let observer = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationWillTerminateNotification),
            None,
            None,
            &block,
        )
    };
    Ok(Watch { observer })
}

/// Cmd+Q comes without an event from outside. One without a reason is from another program, such as
/// Homebrew before an update.
fn end() -> End {
    let Some(event) = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent() else {
        return End::ForGood;
    };
    // SAFETY: the method takes a four-letter code and gives a descriptor or nil.
    let why: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![&*event, attributeDescriptorForKeyword: WHY] };
    if why.is_some() {
        End::ForGood
    } else {
        End::ForAnotherProgram
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: this is the object that adding the observer returned.
        unsafe { center.removeObserver((*self.observer).as_ref()) };
    }
}

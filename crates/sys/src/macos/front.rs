use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use hoardling_core::App;
use objc2::MainThreadMarker;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter};

use crate::Error;
use crate::front::OnChange;

pub struct Watch {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

pub fn watch(on_change: Box<OnChange>) -> Result<Watch, Error> {
    // The notifications come on the main thread, and the callback must not run
    // on another one than it was made for.
    if MainThreadMarker::new().is_none() {
        return Err(Error::Os(
            "only the main thread can watch which app is in front".into(),
        ));
    }
    Ok(autoreleasepool(|_| {
        let workspace = NSWorkspace::sharedWorkspace();
        let front = workspace.frontmostApplication();
        on_change(front.map(|app| names_of(&app)).unwrap_or_default());
        observe(workspace.notificationCenter(), on_change)
    }))
}

fn observe(center: Retained<NSNotificationCenter>, on_change: Box<OnChange>) -> Watch {
    let on_change: Rc<OnChange> = Rc::from(on_change);
    let block = RcBlock::new(move |note: NonNull<NSNotification>| {
        // Ending the watch in the callback frees this block while it runs.
        let on_change = Rc::clone(&on_change);
        autoreleasepool(|_| {
            // SAFETY: the notification is valid while the block runs.
            let app = activated_app(unsafe { note.as_ref() });
            on_change(app.map(|app| names_of(&app)).unwrap_or_default());
        });
    });
    // SAFETY: without a queue the block runs on the thread that posts, which is
    // this one, so it does not have to be sendable.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidActivateApplicationNotification),
            None,
            None,
            &block,
        )
    };
    Watch { center, observer }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the observer came from this centre.
        unsafe { self.center.removeObserver(self.observer.as_ref()) };
    }
}

fn activated_app(note: &NSNotification) -> Option<Retained<NSRunningApplication>> {
    // SAFETY: a constant of the framework.
    let key = unsafe { NSWorkspaceApplicationKey };
    note.userInfo()?.objectForKey(key)?.downcast().ok()
}

pub(super) fn names_of(app: &NSRunningApplication) -> App {
    App {
        program: app.localizedName().map(|name| name.to_string()),
        path: app
            .bundleIdentifier()
            .map(|identifier| identifier.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoardling_core::AppList;
    use objc2_foundation::{NSDictionary, NSString};
    use std::cell::RefCell;

    const FINDER: &str = "com.apple.finder";

    fn activate(center: &NSNotificationCenter, app: &NSRunningApplication) {
        // SAFETY: constants of the framework, and the user info that it documents.
        unsafe {
            let info = NSDictionary::from_slices(&[NSWorkspaceApplicationKey], &[app]);
            center.postNotificationName_object_userInfo(
                NSWorkspaceDidActivateApplicationNotification,
                None,
                Some(info.cast_unchecked()),
            );
        }
    }

    #[test]
    fn front_change_is_reported_until_the_watch_is_dropped() {
        let finder = NSRunningApplication::runningApplicationsWithBundleIdentifier(
            &NSString::from_str(FINDER),
        );
        let finder = finder.firstObject().expect("Finder is always running");
        let center = NSNotificationCenter::new();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        let watch = observe(
            center.clone(),
            Box::new(move |app| sink.borrow_mut().push(app)),
        );
        activate(&center, &finder);
        assert_eq!(*seen.borrow(), [names_of(&finder)]);
        let name = finder.localizedName().unwrap().to_string();
        for entry in [FINDER.to_string(), name] {
            let (list, _) = AppList::new(&[entry]);
            assert!(list.has(&seen.borrow()[0]));
        }
        drop(watch);
        activate(&center, &finder);
        assert_eq!(seen.borrow().len(), 1);
    }

    #[test]
    fn other_threads_are_refused() {
        let refused = std::thread::spawn(|| watch(Box::new(|_| {})).is_err());
        assert!(refused.join().unwrap());
    }
}

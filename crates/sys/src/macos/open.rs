use crate::Error;
use crate::open::cannot_open;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSArray, NSURL};
use std::path::Path;

/// The Finder does not say whether it did it.
pub(crate) fn mark(path: &Path) -> Result<(), Error> {
    autoreleasepool(|_| {
        let file = NSURL::from_file_path(path)
            .ok_or_else(|| cannot_open("the system does not take the path"))?;
        let files = NSArray::from_retained_slice(&[file]);
        NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&files);
        Ok(())
    })
}

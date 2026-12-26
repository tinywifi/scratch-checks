use crate::shell::contained;
use crate::{Chosen, Error};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSModalResponse, NSModalResponseOK, NSOpenPanel, NSPopUpMenuWindowLevel, NSSavePanel,
};
use objc2_foundation::NSString;
use std::cell::Cell;
use std::path::PathBuf;

pub(super) fn file(new_name: Option<&str>, then: Chosen) -> Result<(), Error> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err(Error::Os("a file is asked for on the main thread".into()));
    };
    ask(
        match new_name {
            Some(name) => {
                let panel = NSSavePanel::savePanel(mtm);
                panel.setNameFieldStringValue(&NSString::from_str(name));
                panel
            }
            None => Retained::into_super(NSOpenPanel::openPanel(mtm)),
        },
        then,
    );
    Ok(())
}

pub(super) fn folder(then: Chosen) -> Result<(), Error> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err(Error::Os("a folder is asked for on the main thread".into()));
    };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setCanCreateDirectories(true);
    ask(Retained::into_super(panel), then);
    Ok(())
}

fn ask(panel: Retained<NSSavePanel>, then: Chosen) {
    // Our own window can be on this level, and would cover it.
    panel.setLevel(NSPopUpMenuWindowLevel);
    let (asked, then) = (panel.clone(), Cell::new(Some(then)));
    let block = RcBlock::new(move |answer: NSModalResponse| {
        let Some(then) = then.take() else {
            return;
        };
        let path = (answer == NSModalResponseOK).then(|| asked.URL()).flatten();
        let path = path.and_then(|url| url.path());
        contained(|| then(Ok(path.map(|path| PathBuf::from(path.to_string())))));
    });
    panel.beginWithCompletionHandler(&block);
}

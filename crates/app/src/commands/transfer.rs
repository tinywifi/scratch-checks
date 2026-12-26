use super::{Command, Here, always};
use crate::screens::Page;
use crate::screens::transfer::Transfer;
use crate::view::View;
use crate::{Screen, TransferAction};
use std::rc::Rc;

pub(super) const COMMANDS: &[Command] = &[
    Command {
        id: "import-ditto",
        applies: always,
        run: |view, here| go(view, here, TransferAction::ImportDitto),
    },
    Command {
        id: "import-file",
        applies: always,
        run: |view, here| go(view, here, TransferAction::ImportFile),
    },
    Command {
        id: "export-file",
        applies: always,
        run: |view, here| go(view, here, TransferAction::ExportFile),
    },
    Command {
        id: "export-text",
        applies: always,
        run: |view, here| go(view, here, TransferAction::ExportText),
    },
    Command {
        id: "backup-now",
        applies: always,
        run: |view, here| go(view, here, TransferAction::BackupNow),
    },
    Command {
        id: "restore-backup",
        applies: always,
        run: |view, here| go(view, here, TransferAction::Restore),
    },
];

/// To the page that still has work, or to a new one that begins with this.
fn go(view: &Rc<View>, here: &Here, action: TransferAction) {
    match view.find_page::<Transfer>(Page::stays) {
        Some(at_work) => view.go_with(Screen::Transfer, at_work),
        None => {
            let marked = here.clips.iter().map(|row| row.id).collect();
            view.go_with(Screen::Transfer, Rc::new(Transfer::at(action, marked)));
        }
    }
}

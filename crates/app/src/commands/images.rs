use super::{Command, Here};
use crate::palette::Applies;
use crate::reader;
use crate::view::View;
use hoardling_core::Kind;

pub(super) const COMMANDS: &[Command] = &[
    Command {
        id: "read-image",
        applies: |view, here| {
            if view.settings().ocr {
                one_picture(view, here)
            } else {
                Applies::No
            }
        },
        run: |view, here| view.read_picture(here, reader::read_text),
    },
    Command {
        id: "save-image",
        applies: one_picture,
        run: |view, here| view.save_picture(here, View::choose_file),
    },
];

fn one_picture(_: &View, here: &Here) -> Applies {
    match &here.clips[..] {
        [row] if row.kind == Kind::Image => Applies::Yes,
        _ => Applies::No,
    }
}

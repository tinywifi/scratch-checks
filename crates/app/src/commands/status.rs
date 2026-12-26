use super::{Command, always};
use crate::Screen;

pub(super) const COMMANDS: &[Command] = &[Command {
    id: "status",
    applies: always,
    run: |view, _| view.go(Screen::Status, ""),
}];

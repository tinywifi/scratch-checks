use super::{Command, Here, always};
use crate::Screen;
use crate::groups_view::Command as Group;
use crate::palette::Applies;
use crate::screens::groups::{self, Groups};
use crate::view::View;
use std::rc::Rc;

pub(super) const COMMANDS: &[Command] = &[
    Command {
        id: "open-group",
        applies: always,
        run: |view, here| open(view, Group::Open, here),
    },
    Command {
        id: "new-group",
        applies: always,
        run: |view, here| open(view, Group::New, here),
    },
    Command {
        id: "rename-group",
        applies: always,
        run: |view, here| open(view, Group::Rename, here),
    },
    Command {
        id: "move-group",
        applies: always,
        run: |view, here| open(view, Group::Move, here),
    },
    Command {
        id: "delete-group",
        applies: always,
        run: |view, here| open(view, Group::Delete, here),
    },
    Command {
        id: "move-to-group",
        applies: some_clip,
        run: |view, here| open(view, Group::MoveTo, here),
    },
    Command {
        id: "leave-group",
        applies: grouped_clip,
        run: |view, here| groups::leave_group(view, here.clips.clone()),
    },
    Command {
        id: "active-group",
        applies: always,
        run: |view, here| open(view, Group::Active, here),
    },
];

fn open(view: &Rc<View>, command: Group, here: &Here) {
    let page = Groups::on(command, here.clips.clone());
    view.go_with(Screen::Groups, Rc::new(page));
}

fn some_clip(_: &View, here: &Here) -> Applies {
    if here.clips.is_empty() {
        Applies::No
    } else {
        Applies::Yes
    }
}

fn grouped_clip(view: &View, here: &Here) -> Applies {
    match some_clip(view, here) {
        Applies::Yes if here.clips.iter().all(|clip| clip.group.is_none()) => {
            Applies::Because("group-not-grouped")
        }
        applies => applies,
    }
}

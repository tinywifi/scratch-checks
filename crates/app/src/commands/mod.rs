//! The commands that work, whoever asks for them: a key, the command list, a click, a hotkey or the
//! command line.

mod edit;
mod groups;
pub(crate) mod history;
mod images;
mod keys;
pub(crate) mod paste;
mod privacy;
mod settings;
mod status;
pub(crate) mod text;
mod transfer;
mod window;

use crate::keymap::split;
use crate::palette::Applies;
use crate::view::View;
use hoardling_core::Row;
use std::rc::Rc;

/// What a command works on. Taken when it is asked for, so that a new copy does not change it.
#[derive(Clone, Default)]
pub struct Here {
    /// The marked clips from the top, without their text. None outside the list of clips.
    pub clips: Vec<Row>,
    /// What follows the colon in the id, such as the number of a buffer in `buffer-copy:2`. Else empty.
    pub which: String,
}

impl Here {
    /// The same clips for the command with this id.
    pub(crate) fn of(&self, id: &str) -> Here {
        let (_, which) = split(id);
        Here {
            clips: self.clips.clone(),
            which: which.trim_start_matches(':').into(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Command {
    /// An id of help.rs, without what follows a colon.
    pub id: &'static str,
    /// The sentence of `Because` can be a key of the language files.
    pub applies: fn(&View, &Here) -> Applies,
    pub run: fn(&Rc<View>, &Here),
}

/// One line for each area.
pub const LISTS: &[&[Command]] = &[
    paste::COMMANDS,
    window::COMMANDS,
    history::COMMANDS,
    settings::COMMANDS,
    status::COMMANDS,
    text::COMMANDS,
    edit::COMMANDS,
    images::COMMANDS,
    keys::COMMANDS,
    groups::COMMANDS,
    privacy::COMMANDS,
    transfer::COMMANDS,
];

pub fn find(id: &str) -> Option<&'static Command> {
    let (id, _) = split(id);
    LISTS.iter().copied().flatten().find(|c| c.id == id)
}

fn always(_: &View, _: &Here) -> Applies {
    Applies::Yes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_gets_what_follows_the_colon_in_its_id() {
        assert!(find("paste:2").is_some_and(|command| command.id == "paste"));
        assert!(find("paste-nothing").is_none());
        let here = Here::default();
        assert_eq!(here.of("buffer-copy:2").which, "2");
        assert_eq!(here.of("script:a:b").which, "a:b");
        assert_eq!(here.of("buffer-copy:2").of("paste").which, "");
    }
}

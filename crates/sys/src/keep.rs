//! The whole clipboard as bytes, to put it back later, and what else the copy
//! buffers need of the system. All of it is for a worker thread: it can wait for
//! other programs for some seconds.

use crate::Copied;

#[cfg(target_os = "macos")]
pub use crate::macos::keep::{Kept, copy_from, keep, put_back, same, take, write, write_private};
#[cfg(windows)]
pub use crate::windows::keep::{Kept, copy_from, keep, put_back, same, take, write, write_private};

/// What is larger than this in all is not kept.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) const MAX_BYTES: usize = 128 << 20;

/// What a program has just copied.
#[derive(Debug)]
pub struct Taken {
    pub content: Content,
    /// The program it came from, spelled as `paste::app_of` spells it. It is also
    /// named when the content is not given, and `None` if the system cannot tell.
    ///
    /// It can be a guess: the program in front. On Windows that is so if the window
    /// that copied has closed by now, and on macOS always, unless the copy names its
    /// app.
    pub program: Option<String>,
}

#[derive(Debug)]
pub enum Content {
    /// Still to be judged by the rules, as after `Clipboard::read`.
    Copied(Box<Copied>),
    /// Marked private, written by us, or refused by `want`.
    Private,
    /// Empty, or without anything that is worth saving.
    Nothing,
    /// Something that was wanted is over `Fields::max_bytes`.
    TooLarge,
}

/// What to do with one format of the clipboard to be able to put it back.
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Keep,
    /// The system can make it again out of an earlier one, so it may be missing. It
    /// is kept if it can be, since a program can also have put its own there.
    KeepIfPossible,
    /// Of no use as bytes.
    #[cfg(any(windows, test))]
    LeaveOut,
}

/// The formats of Windows go by their numbers.
#[cfg(any(windows, test))]
pub(crate) mod numbered {
    use super::Step;

    const TEXTS: [u32; 3] = [1, 7, 13]; // CF_TEXT, CF_OEMTEXT, CF_UNICODETEXT
    const LOCALE: u32 = 16;
    const DIBS: [u32; 2] = [8, 17]; // CF_DIB, CF_DIBV5
    // CF_SYLK, CF_DIF, CF_TIFF, CF_PENDATA, CF_RIFF, CF_WAVE, CF_HDROP, CF_DSPTEXT
    const OTHER_MEMORY: [u32; 8] = [4, 5, 6, 10, 11, 12, 15, 0x81];
    // CF_BITMAP, CF_METAFILEPICT, CF_PALETTE, CF_ENHMETAFILE
    const PICTURES: [u32; 4] = [2, 3, 9, 14];
    // CF_DSPBITMAP, CF_DSPMETAFILEPICT, CF_DSPENHMETAFILE
    const SHOWN_PICTURES: [u32; 3] = [0x82, 0x83, 0x8E];
    const REGISTERED: std::ops::RangeInclusive<u32> = 0xC000..=0xFFFF;

    const FILE_LIST: u32 = 15; // CF_HDROP
    // Files that only the program that copied them can write.
    const VIRTUAL_FILES: [&str; 3] = [
        "FileGroupDescriptorW",
        "FileGroupDescriptor",
        "FileContents",
    ];
    // Where OLE notes which object the clipboard stands for.
    const OLE_NOTES: [&str; 2] = ["DataObject", "Ole Private Data"];

    /// One step for each of the formats, which are given in the order of the
    /// clipboard. `None` if it could not be put back. Marks are for the caller.
    pub(crate) fn plan(formats: &[(u32, &str)]) -> Option<Vec<Step>> {
        let is_named = |names: &[&str], name: &str| {
            let mut names = names.iter();
            names.any(|known| known.eq_ignore_ascii_case(name))
        };
        let is_virtual = |name: &str| is_named(&VIRTUAL_FILES, name);
        let is_picture = |id: &u32| PICTURES.contains(id) || SHOWN_PICTURES.contains(id);
        let has = |is: &dyn Fn(&u32) -> bool| formats.iter().any(|(id, _)| is(id));
        if has(&is_picture) && !has(&|id| TEXTS.contains(id) || DIBS.contains(id)) {
            return None;
        }
        // The file manager offers the files it copies in both ways.
        let has_files = has(&|id| *id == FILE_LIST);
        // The system adds what it can make at the end.
        let is_made = |id: &u32| {
            let id = *id;
            TEXTS.contains(&id) || id == LOCALE || DIBS.contains(&id) || PICTURES.contains(&id)
        };
        let last_set = formats.iter().rposition(|(id, _)| !is_made(id));
        let steps = formats.iter().enumerate().map(|(at, (id, name))| {
            if is_picture(id) || is_named(&OLE_NOTES, name) || has_files && is_virtual(name) {
                return Some(Step::LeaveOut);
            }
            let is_memory = is_made(id) || OTHER_MEMORY.contains(id) || REGISTERED.contains(id);
            if !is_memory || is_virtual(name) {
                return None;
            }
            let family: &[u32] = if DIBS.contains(id) { &DIBS } else { &TEXTS };
            let has_origin = formats[..at].iter().any(|(id, _)| family.contains(id));
            if has_origin && last_set.is_none_or(|last| at > last) {
                Some(Step::KeepIfPossible)
            } else {
                Some(Step::Keep)
            }
        });
        steps.collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use Step::{Keep, KeepIfPossible as Maybe, LeaveOut};

        const HTML: (u32, &str) = (0xC100, "HTML Format");

        fn plan_of(ids: &[u32]) -> Option<Vec<Step>> {
            plan(&ids.iter().map(|id| (*id, "")).collect::<Vec<_>>())
        }

        #[test]
        fn what_the_system_adds_may_be_missing() {
            // A text, and the locale and the older texts that come with it.
            assert_eq!(
                plan_of(&[13, 16, 1, 7]),
                Some(vec![Keep, Maybe, Maybe, Maybe])
            );
            // Print Screen: both of the others are made of the bitmap.
            assert_eq!(plan_of(&[2, 8, 17]), Some(vec![LeaveOut, Keep, Maybe]));
            assert_eq!(plan_of(&[17, 2, 8]), Some(vec![Keep, LeaveOut, Maybe]));
            assert_eq!(plan_of(&[]), Some(vec![]));
        }

        #[test]
        fn what_a_program_has_put_there_has_to_be_kept() {
            // The system adds its own at the end, so these are none of them.
            let formats = [
                (13, ""),
                (1, ""),
                (17, ""),
                (8, ""),
                HTML,
                (16, ""),
                (7, ""),
            ];
            let steps = plan(&formats);
            assert_eq!(
                steps,
                Some(vec![Keep, Keep, Keep, Keep, Keep, Maybe, Maybe])
            );
            // A locale is nothing to make a text of.
            assert_eq!(plan_of(&[16, 1, 13]), Some(vec![Keep, Keep, Maybe]));
            assert_eq!(plan_of(&[15, 4, 0x81]), Some(vec![Keep; 3]));
            let effect = (0xC200, "Preferred DropEffect");
            assert_eq!(plan(&[(15, ""), effect]), Some(vec![Keep; 2]));
        }

        #[test]
        fn pictures_need_a_text_or_a_dib_beside_them() {
            assert_eq!(
                plan_of(&[14, 3, 0x82, 0x83, 0x8E, 13]),
                Some(vec![LeaveOut, LeaveOut, LeaveOut, LeaveOut, LeaveOut, Keep])
            );
            assert_eq!(plan_of(&[14, 3]), None);
            assert_eq!(plan(&[HTML, (14, ""), (3, "")]), None);
            assert_eq!(plan_of(&[2]), None);
        }

        #[test]
        fn the_notes_of_ole_are_left_out() {
            let formats = [(0xC009, "DataObject"), HTML, (0xC013, "Ole Private Data")];
            assert_eq!(plan(&formats), Some(vec![LeaveOut, Keep, LeaveOut]));
            assert_eq!(plan(&[(0xC009, "dataobject")]), Some(vec![LeaveOut]));
        }

        #[test]
        fn files_that_are_only_promised_are_refused() {
            for name in VIRTUAL_FILES {
                assert_eq!(plan(&[(13, ""), (0xC300, name)]), None, "{name}");
                let name = name.to_uppercase();
                assert_eq!(plan(&[(0xC300, &name)]), None, "{name}");
            }
        }

        #[test]
        fn a_real_file_list_is_enough_beside_virtual_files() {
            let descriptor = (0xC300, "FileGroupDescriptorW");
            let contents = (0xC301, "filecontents");
            let formats = [descriptor, (15, ""), contents, HTML];
            assert_eq!(plan(&formats), Some(vec![LeaveOut, Keep, LeaveOut, Keep]));
        }

        #[test]
        fn handles_that_nobody_else_can_read_are_refused() {
            // CF_OWNERDISPLAY, private ones, GDI objects and one that is not known.
            for id in [0x80, 0x200, 0x2FF, 0x300, 0x3FF, 18, 0x7FFF] {
                assert_eq!(plan_of(&[13, id]), None, "{id:#x}");
            }
        }
    }
}

/// The types of macOS go by their names.
#[cfg(any(target_os = "macos", test))]
pub(crate) mod named {
    use super::Step;

    const TEXT: &str = "public.utf8-plain-text";
    // What the system makes of a text.
    const MORE_TEXTS: [&str; 3] = [
        "public.utf16-external-plain-text",
        "public.utf16-plain-text",
        "com.apple.traditional-mac-plain-text",
    ];

    /// `None` if one of the types stands for a file that only the app that copied it
    /// can write. `types` are those of one item.
    pub(crate) fn plan(types: &[String]) -> Option<Vec<(&str, Step)>> {
        let has_text = types.iter().any(|ty| ty == TEXT);
        let steps = types.iter().map(|ty| {
            let ty = ty.as_str();
            if is_promised_file(ty) {
                return None;
            }
            let is_made = has_text && MORE_TEXTS.contains(&ty) || is_old_name(ty);
            Some((
                ty,
                if is_made {
                    Step::KeepIfPossible
                } else {
                    Step::Keep
                },
            ))
        });
        steps.collect()
    }

    /// Whether it stands for a file that is still to be written.
    pub(crate) fn is_promised_file(ty: &str) -> bool {
        const OTHERS: [&str; 3] = [
            "com.apple.NSFilePromiseItemMetaData",
            "NSFilesPromisePboardType",
            "Apple files promise pasteboard type",
        ];
        ty.starts_with("com.apple.pasteboard.promised-") || OTHERS.contains(&ty)
    }

    /// Whether it is what another type was called before types had their present
    /// names. The system goes on offering these.
    pub(crate) fn is_old_name(ty: &str) -> bool {
        ty.starts_with("NeXT")
            || ty.starts_with("Apple ")
            || ty.starts_with("CorePasteboardFlavorType")
            || (ty.starts_with("NS") && ty.ends_with("PboardType"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use Step::{Keep, KeepIfPossible as Maybe};

        fn steps(types: &[&str]) -> Option<Vec<Step>> {
            let types: Vec<String> = types.iter().map(|ty| ty.to_string()).collect();
            let plan = plan(&types)?;
            assert!(plan.iter().map(|(ty, _)| *ty).eq(&types));
            Some(plan.into_iter().map(|(_, step)| step).collect())
        }

        #[test]
        fn every_type_of_an_item_is_kept() {
            let types = [
                TEXT,
                "public.html",
                "dyn.ah62d4rv4gu8",
                "com.example.x",
                "public.tiff",
            ];
            assert_eq!(steps(&types), Some(vec![Keep; 5]));
            assert_eq!(steps(&[]), Some(vec![]));
        }

        #[test]
        fn what_the_system_makes_of_a_text_may_be_missing() {
            let [first, ..] = MORE_TEXTS;
            assert_eq!(steps(&[TEXT, first]), Some(vec![Keep, Maybe]));
            assert_eq!(steps(&[first, TEXT]), Some(vec![Maybe, Keep]));
            // Without the text there is nothing to make it of.
            assert_eq!(steps(&[first]), Some(vec![Keep]));
        }

        #[test]
        fn old_names_of_other_types_may_be_missing() {
            for name in [
                "NSStringPboardType",
                "NeXT Rich Text Format v1.0 pasteboard type",
                "Apple URL pasteboard type",
                "CorePasteboardFlavorType 0x75743136",
            ] {
                assert_eq!(steps(&[TEXT, name]), Some(vec![Keep, Maybe]), "{name}");
            }
        }

        #[test]
        fn files_that_are_only_promised_are_refused() {
            for name in [
                "com.apple.pasteboard.promised-file-url",
                "com.apple.pasteboard.promised-file-content-type",
                "com.apple.NSFilePromiseItemMetaData",
                "NSFilesPromisePboardType",
                "Apple files promise pasteboard type",
            ] {
                assert_eq!(steps(&[TEXT, name]), None, "{name}");
                assert!(is_promised_file(name));
            }
            assert!(!is_promised_file("public.file-url"));
        }
    }
}

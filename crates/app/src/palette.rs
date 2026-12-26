//! The command list without its window: which commands it shows, in which order, and which letters
//! of a label matched what was typed. It is made when the list opens and dropped when it closes.

use std::ops::Range;

use crate::help::{self, Area, Control};
use crate::hotkeys;
use crate::keymap::Keymap;
use crate::lang::Lang;
use hoardling_core::transform::Transform;

/// Whether a command can run now. One that is not `Yes` is not listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applies {
    Yes,
    No,
    /// Why not, such as "Sync is off."
    Because(&'static str),
}

/// What the list shows of one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub entry: &'static help::Entry,
    /// An entry of the settings screen: Enter opens the screen there instead of running it.
    pub setting: bool,
    pub label: String,
    pub text: String,
    pub area: String,
    /// Empty when the command has no key.
    pub key: String,
    /// Running it opens a further step, such as picking a group or a number.
    pub asks_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit<'a> {
    pub row: &'a Row,
    /// The parts of the label that matched, counted in characters.
    pub marks: Vec<Range<usize>>,
}

// Commands that need more than their id: a number, a name, a time, a group, a machine and so on.
const ASKS_MORE: &[&str] = &[
    "set-title",
    "clip-hotkey",
    "set-expiry",
    "filter-kind",
    "filter-app",
    "filter-group",
    "filter-date",
    "filter-window",
    "filter-page",
    "open-group",
    "new-group",
    "rename-group",
    "move-group",
    "delete-group",
    "move-to-group",
    "group-hotkey",
    "buffer-copy",
    "buffer-paste",
    "text-split-pattern",
    "run-script",
    "unpair",
    "send-to",
];

pub(crate) const MOST_RECENT: usize = 5;

pub(crate) fn asks_more(id: &str) -> bool {
    ASKS_MORE.contains(&id)
}

// The rank of a word that is in the description and not in the label.
const ABOUT: u8 = 2;

pub struct Palette {
    listed: Vec<Listed>,
}

// The label and the rest are folded once, so that a key press only compares.
struct Listed {
    row: Row,
    label: Folded,
    /// The description, the area and the id.
    about: String,
}

/// Text without accents and capitals, and for each of its bytes the character it came from.
struct Folded {
    text: String,
    from: Vec<u16>,
}

impl Palette {
    /// `printed` is asked as by `hotkeys::name`. Make a new one when the language, a key or what
    /// applies changes.
    pub fn new(
        lang: &Lang,
        keymap: &Keymap,
        printed: impl Fn(&str) -> Option<char>,
        applies: impl Fn(&str) -> Applies,
    ) -> Palette {
        // The command line entries are what one types in a terminal. A setting is listed also
        // while its feature is off, so that it can be found and switched on.
        let listed = help::offered()
            .filter(|e| e.area != Area::CommandLine)
            .filter(|e| e.control != Control::None || applies(e.id) == Applies::Yes)
            .map(|entry| {
                let setting = entry.control != Control::None;
                let chord = keymap.chord(entry.id);
                // A key that someone gave to another command runs that one.
                let key = if !setting && keymap.command(chord) == Some(entry.id) {
                    hotkeys::name(chord, &printed)
                } else {
                    String::new()
                };
                let row = Row {
                    entry,
                    setting,
                    label: lang.label(entry).to_string(),
                    text: lang.text(entry).to_string(),
                    area: lang.area(entry.area).to_string(),
                    key,
                    asks_more: asks_more(entry.id),
                };
                Listed {
                    label: fold(&row.label),
                    // The line breaks keep a word from matching across two of them.
                    about: fold(&format!("{}\n{}\n{}", row.text, row.area, entry.id)).text,
                    row,
                }
            });
        Palette {
            listed: listed.collect(),
        }
    }

    /// `typed` is what follows the `>`, `recent` the ids of the commands used last, newest first.
    /// Settings are listed only when something is typed. What matches in its label stands before
    /// what matches only in its description, and in both parts the commands before the settings.
    pub fn list(&self, typed: &str, recent: &[&str]) -> Vec<Hit<'_>> {
        let words: Vec<String> = typed
            .split_whitespace()
            .map(|word| fold(word).text)
            .collect();
        if words.is_empty() {
            return self.all(recent);
        }
        // Such as "€". It would match everything, and Enter would run what stands on top.
        if words.iter().any(String::is_empty) {
            return Vec::new();
        }
        let mut found: Vec<(u8, Hit)> = self
            .listed
            .iter()
            .filter_map(|listed| listed.matched(&words))
            .collect();
        // Stable, so that equal ranks keep the order of help.rs.
        found.sort_by_key(|(rank, hit)| (*rank == ABOUT, hit.row.setting, *rank));
        found.into_iter().map(|(_, hit)| hit).collect()
    }

    fn commands(&self) -> impl Iterator<Item = &Listed> {
        self.listed.iter().filter(|l| !l.row.setting)
    }

    fn all(&self, recent: &[&str]) -> Vec<Hit<'_>> {
        let mut top: Vec<&str> = Vec::new();
        let mut hits = Vec::with_capacity(self.listed.len());
        for id in recent {
            if top.len() < MOST_RECENT
                && !top.contains(id)
                && let Some(listed) = self.commands().find(|l| l.row.entry.id == *id)
            {
                top.push(id);
                hits.push(listed.hit(Vec::new()));
            }
        }
        let rest = self.commands();
        let rest = rest.filter(|l| !top.contains(&l.row.entry.id));
        hits.extend(rest.map(|l| l.hit(Vec::new())));
        hits
    }
}

impl Listed {
    fn hit(&self, marks: Vec<Range<usize>>) -> Hit<'_> {
        Hit {
            row: &self.row,
            marks,
        }
    }

    /// The rank of the worst placed word, 0 being the best, unless a word is nowhere.
    fn matched(&self, words: &[String]) -> Option<(u8, Hit<'_>)> {
        let label = &self.label.text;
        let mut worst = 0;
        let mut marks = Vec::new();
        for word in words {
            let start = label.match_indices(word.as_str()).find(|(at, _)| {
                let before = label[..*at].chars().next_back();
                !before.is_some_and(char::is_alphanumeric)
            });
            let (rank, at) = match start {
                Some((at, _)) => (0, Some(at)),
                None => match label.find(word.as_str()) {
                    Some(at) => (1, Some(at)),
                    None if self.about.contains(word.as_str()) => (ABOUT, None),
                    None => return None,
                },
            };
            worst = worst.max(rank);
            if let Some(at) = at {
                let from = &self.label.from;
                let first = usize::from(from[at]);
                let last = usize::from(from[at + word.len() - 1]);
                marks.push(first..last + 1);
            }
        }
        Some((worst, self.hit(joined(marks))))
    }
}

fn joined(mut marks: Vec<Range<usize>>) -> Vec<Range<usize>> {
    marks.sort_by_key(|mark| mark.start);
    marks.dedup_by(|next, kept| {
        let touches = next.start <= kept.end;
        if touches {
            kept.end = kept.end.max(next.end);
        }
        touches
    });
    marks
}

// As settings_view.rs folds, but one character at a time, to know where each byte came from.
fn fold(text: &str) -> Folded {
    let mut folded = Folded {
        text: String::with_capacity(text.len()),
        from: Vec::with_capacity(text.len()),
    };
    for (at, c) in text.chars().enumerate() {
        if c.is_ascii() {
            folded.text.push(c.to_ascii_lowercase());
        } else {
            let mut utf8 = [0; 4];
            let plain = Transform::Ascii.apply(c.encode_utf8(&mut utf8));
            match plain {
                Ok(plain) if !plain.is_empty() => {
                    folded.text.push_str(&plain.to_ascii_lowercase());
                }
                // A letter with no plain form, as in Hebrew, must not vanish.
                _ if c.is_alphabetic() => folded.text.extend(c.to_lowercase()),
                _ => {}
            }
        }
        // Labels are far shorter than what a u16 counts.
        folded.from.resize(folded.text.len(), at as u16);
    }
    folded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_in(language: &str, applies: impl Fn(&str) -> Applies) -> Palette {
        let lang = Lang::new(language, &[]);
        Palette::new(&lang, &Keymap::default(), |_| None, applies)
    }

    fn open() -> Palette {
        open_in("en", |_| Applies::Yes)
    }

    fn only<const N: usize>(ids: [&'static str; N]) -> Palette {
        open_in("en", move |id| {
            if ids.contains(&id) {
                Applies::Yes
            } else {
                Applies::No
            }
        })
    }

    fn ids(hits: &[Hit]) -> Vec<&'static str> {
        hits.iter().map(|h| h.row.entry.id).collect()
    }

    fn ids_of(hits: &[&Hit]) -> Vec<&'static str> {
        hits.iter().map(|h| h.row.entry.id).collect()
    }

    fn commands(hits: Vec<Hit>) -> Vec<&'static str> {
        let hits: Vec<Hit> = hits.into_iter().filter(|h| !h.row.setting).collect();
        ids(&hits)
    }

    #[test]
    fn nothing_typed_lists_the_commands_by_area_without_settings_or_the_command_line() {
        let palette = open();
        let wanted: Vec<&str> = help::offered()
            .filter(|e| e.control == Control::None && e.area != Area::CommandLine)
            .map(|e| e.id)
            .collect();
        assert_eq!(ids(&palette.list("", &[])), wanted);
        assert_eq!(ids(&palette.list("  ", &[])), wanted);
        assert!(palette.list("", &[]).iter().all(|h| h.marks.is_empty()));
        assert!(
            palette
                .list("hoardling list", &[])
                .iter()
                .all(|h| h.row.entry.area != Area::CommandLine)
        );
    }

    #[test]
    fn typing_also_finds_the_settings_the_settings_screen_shows() {
        let settings = crate::settings::Settings::default();
        let lang = Lang::new("en", &[]);
        let sections = crate::settings_view::sections(&settings, Default::default(), &lang);
        let groups = sections.iter().flat_map(|s| &s.groups);
        let mut shown: Vec<&str> = groups
            .flat_map(|g| &g.items)
            .filter(|i| i.entry.control != Control::None)
            .map(|i| i.entry.id)
            .collect();
        shown.sort_unstable();
        let palette = open();
        let mut listed: Vec<&str> = palette
            .listed
            .iter()
            .filter(|l| l.row.setting)
            .map(|l| l.row.entry.id)
            .collect();
        listed.sort_unstable();
        assert_eq!(listed, shown);
        let mut every: Vec<&str> = palette.listed.iter().map(|l| l.row.entry.id).collect();
        let count = every.len();
        every.sort_unstable();
        every.dedup();
        assert_eq!(every.len(), count);
        assert!(palette.list("", &["accent"]).iter().all(|h| !h.row.setting));
    }

    #[test]
    fn a_feature_that_is_off_is_still_found_by_its_setting() {
        let palette = open_in("en", |_| Applies::Because("This is off."));
        let hits = palette.list("accent", &[]);
        assert_eq!(hits[0].row.entry.id, "accent");
        assert!(hits.iter().all(|h| h.row.setting));
        assert!(!hits[0].marks.is_empty());
    }

    #[test]
    fn matching_settings_stand_after_the_matching_commands_and_have_no_key() {
        let palette = open();
        let hits = palette.list("paste", &[]);
        // First what has the word in its label, then the rest, both with the settings last.
        let (about, label): (Vec<_>, Vec<_>) = hits.iter().partition(|h| h.marks.is_empty());
        assert_eq!(ids(&hits)[..label.len()], ids_of(&label));
        for part in [label, about] {
            let split = part.iter().position(|h| h.row.setting).unwrap();
            assert!(split > 0);
            assert!(
                part[split..]
                    .iter()
                    .all(|h| h.row.setting && !h.row.asks_more)
            );
        }
        // "text-slug" only names accents in its description.
        assert_eq!(ids(&palette.list("accent", &[]))[0], "accent");
        // Within the settings: a label word before the inside of one, whatever help.rs says.
        let palette = only([]);
        let key = ids(&palette.list("key", &[]));
        let place = |list: &[&str], id| list.iter().position(|found| *found == id).unwrap();
        let written: Vec<&str> = help::ALL.iter().map(|e| e.id).collect();
        assert!(place(&written, "hotkey") < place(&written, "keys"));
        assert!(place(&key, "keys") < place(&key, "hotkey"), "{key:?}");
        let mut keymap = Keymap::default();
        keymap.bind("accent", Some("Ctrl+J")).unwrap();
        let lang = Lang::new("en", &[]);
        let palette = Palette::new(&lang, &keymap, |_| None, |_| Applies::Yes);
        assert_eq!(palette.list("accent", &[])[0].row.key, "");
    }

    #[test]
    fn a_key_that_runs_another_command_is_not_shown() {
        let mut keymap = Keymap::default();
        let taken = keymap.chord("keep").to_string();
        keymap.bind("delete", Some(&taken)).unwrap();
        let lang = Lang::new("en", &[]);
        let palette = Palette::new(&lang, &keymap, |_| None, |_| Applies::Yes);
        let hits = palette.list("", &[]);
        let key = |id| &hits.iter().find(|h| h.row.entry.id == id).unwrap().row.key;
        assert_eq!(key("keep"), "");
        assert_ne!(key("delete"), "");
    }

    #[test]
    fn what_was_used_last_stands_on_top_at_most_five_and_only_once() {
        let palette = open();
        let recent = [
            "quit",
            "nowhere",
            "edit",
            "quit",
            "max-clips",
            "pause",
            "keep",
            "paste",
            "delete",
        ];
        let listed = ids(&palette.list("", &recent));
        assert_eq!(
            listed[..6],
            ["quit", "edit", "pause", "keep", "paste", "paste-plain"]
        );
        assert_eq!(listed.len(), palette.list("", &[]).len());
        assert_eq!(listed.iter().filter(|id| **id == "quit").count(), 1);
    }

    #[test]
    fn a_command_that_does_not_apply_or_whose_feature_is_off_is_not_listed() {
        let palette = open_in("en", |id| match id {
            "undo-delete" => Applies::Because("Nothing was deleted."),
            "paste" => Applies::No,
            _ => Applies::Yes,
        });
        let listed = ids(&palette.list("", &["undo-delete", "paste"]));
        assert!(!listed.contains(&"undo-delete") && !listed.contains(&"paste"));
        assert!(listed.contains(&"quit"));
        assert!(!ids(&palette.list("undo", &[])).contains(&"undo-delete"));
    }

    #[test]
    fn a_word_start_in_the_label_comes_before_the_inside_of_a_word_and_the_description() {
        // Of "up": a word in "One page up", inside "duplicate", and only in the description of "up".
        let palette = only(["text-unique-lines", "page-up", "up"]);
        assert_eq!(
            commands(palette.list("up", &[])),
            ["page-up", "text-unique-lines", "up"]
        );
        let palette = only(["text-camel", "text-upper", "text-title"]);
        // Start of "CASE", inside "camelCase", then "Title Case" which starts a word too.
        assert_eq!(
            ids(&palette.list("case", &[])),
            ["text-upper", "text-title", "text-camel"]
        );
        let palette = only(["paste", "text-upper"]);
        assert_eq!(
            commands(palette.list("text tools", &["paste"])),
            ["text-upper"]
        );
    }

    #[test]
    fn every_typed_word_has_to_be_found() {
        let palette = open();
        assert_eq!(ids(&palette.list("plain paste", &[]))[0], "paste-plain");
        assert!(palette.list("paste zebra", &[]).is_empty());
        assert!(palette.list("pst", &[]).is_empty());
        // These fold to nothing, and Enter must not run the command used last.
        for symbols in ["€", "→", "paste €"] {
            assert!(palette.list(symbols, &["quit"]).is_empty(), "{symbols}");
        }
        assert_eq!(
            ids(&palette.list("ocr", &[])),
            ids(&palette.list("OCR", &[]))
        );
        assert!(!palette.list("ocr", &[]).is_empty());
    }

    #[test]
    fn commands_that_fit_equally_well_keep_their_order_whatever_was_used_last() {
        let palette = only(["pin-top", "pin-bottom", "unpin"]);
        assert_eq!(
            commands(palette.list("pin", &["pin-bottom"])),
            ["pin-top", "pin-bottom", "unpin"]
        );
    }

    #[test]
    fn accents_and_capitals_do_not_matter() {
        let german = open_in("de", |_| Applies::Yes);
        assert_eq!(ids(&german.list("EINFUGEN", &[]))[0], "paste");
        assert_eq!(ids(&german.list("einfu\u{308}gen", &[]))[0], "paste");
        assert_eq!(ids(&open().list("Pásté", &[]))[0], "paste");
    }

    #[test]
    #[expect(
        clippy::single_range_in_vec_init,
        reason = "the marks are lists of ranges"
    )]
    fn the_letters_that_matched_are_marked_in_the_label() {
        let palette = only(["paste-enter"]);
        let marks = |typed| palette.list(typed, &[])[0].marks.clone();
        // "Paste and press Enter"
        assert_eq!(marks("pas en"), [0..3, 16..18]);
        assert_eq!(marks("ress"), [11..15]);
        assert_eq!(marks("pa paste"), [0..5]);
        assert!(marks("message").is_empty());
        let german = open_in("de", |id| {
            if id == "paste" {
                Applies::Yes
            } else {
                Applies::No
            }
        });
        // "Einfügen": counted in characters, not bytes.
        assert_eq!(german.list("fugen", &[])[0].marks, [3..8]);
    }

    #[test]
    fn a_row_shows_label_description_key_and_area_in_the_chosen_language() {
        let palette = only(["paste-plain", "quit"]);
        let hits = palette.list("", &[]);
        let row = hits[0].row;
        assert_eq!(row.label, "Paste as plain text");
        assert_eq!(row.text, row.entry.text);
        assert_eq!(
            (row.key.as_str(), row.area.as_str()),
            ("Shift+Enter", "Clips")
        );
        assert_eq!(hits[1].row.key, "");
        let german = open_in("de", |_| Applies::Yes);
        let paste = german.list("", &[])[0].row;
        assert_eq!(
            (paste.label.as_str(), paste.area.as_str()),
            ("Einfügen", "Clips")
        );
        assert_ne!(paste.text, paste.entry.text);
    }

    #[test]
    fn a_command_that_needs_a_group_or_a_number_says_it_asks_for_more() {
        let palette = open();
        let hits = palette.list("", &[]);
        let asks = |id| {
            hits.iter()
                .find(|h| h.row.entry.id == id)
                .unwrap()
                .row
                .asks_more
        };
        assert!(asks("move-to-group") && asks("rename-group"));
        assert!(!asks("paste") && !asks("quit"));
        for id in ASKS_MORE {
            assert!(
                help::entry(id).is_some_and(|e| e.control == Control::None),
                "{id}"
            );
        }
    }
}

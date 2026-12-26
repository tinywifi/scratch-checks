//! The settings screen without its window: what it lists, and what a change does.

use crate::help::{self, Control, Cost};
use crate::hotkeys;
use crate::keymap::{Refused, Warning, global_hotkey};
use crate::lang::{self, Lang};
use crate::rules_view::RuleProblem;
use crate::settings::{self, Every, ScheduledBackup, Settings};
use hoardling_core::transform::Transform;
use std::path::Path;
use toml_edit::{Array, InlineTable, Value};

// No Debug on what holds values: rules can hold window titles and addresses.

type Layout = &'static [(
    &'static str,
    &'static [(&'static str, &'static [&'static str])],
)];

/// The sections in the words people look for, the quiet labels in each, and what stands under each
/// label, with related rows next to each other. The first two are keys of the language table.
const LAYOUT: Layout = &[
    (
        "history",
        &[
            (
                "limits",
                &[
                    "max-age-days",
                    "kind-limits",
                    "max-clips",
                    "max-history-mb",
                    "max-clip-mb",
                    "clear-on-quit",
                ],
            ),
            ("file", &["compact", "scheduled-backup"]),
            ("groups", &["active-group", "file-rules"]),
        ],
    ),
    (
        "privacy",
        &[
            (
                "saved",
                &[
                    "private-copies",
                    "skip-apps",
                    "only-apps",
                    "skip-windows",
                    "skip-pages",
                    "skip-patterns",
                    "app-formats",
                    "record-origin",
                ],
            ),
            (
                "protection",
                &["hide-text", "clear-clipboard-after", "encrypted-database"],
            ),
        ],
    ),
    (
        "pasting",
        &[
            (
                "pasting",
                &["plain-by-default", "paste-moves-up", "paste-separator"],
            ),
            (
                "trouble",
                &[
                    "paste-delay",
                    "type-delay",
                    "app-keystrokes",
                    "elevated-mode",
                ],
            ),
            (
                "editing",
                &["outside-editor", "ocr", "text-chain", "timestamp-format"],
            ),
            (
                "cleaning",
                &[
                    "clean-links",
                    "clean-empty-lines",
                    "clean-line-ends",
                    "clean-replace",
                    "clean-clipboard",
                ],
            ),
        ],
    ),
    (
        "look",
        &[
            (
                "colours",
                &[
                    "look",
                    "paper-slips",
                    "accent",
                    "theme",
                    "theme-file",
                    "language",
                ],
            ),
            (
                "clips",
                &["row-height", "preview-width", "fixed-width", "kept-first"],
            ),
        ],
    ),
    (
        "window",
        &[
            (
                "opening",
                &["hotkey", "win-v", "hotkey-again", "open-at", "open-on"],
            ),
            ("open", &["stay-open", "on-top"]),
            (
                "choosing",
                &["enter-does", "click-does", "double-click-does"],
            ),
            ("keys", &["keys", "command-hotkeys", "hotkeys-off-in"]),
        ],
    ),
    (
        "sync",
        &[
            ("here", &["sync", "never-send-apps"]),
            ("each", &["peer-send", "peer-receive", "sync-every-copy"]),
        ],
    ),
    (
        "system",
        &[
            ("start", &["autostart", "tray-icon", "update-check"]),
            ("copying", &["notice-on-copy", "sound-on-copy"]),
            (
                "programs",
                &["scripts", "outside-programs", "programs", "command-line"],
            ),
            ("settings", &["export-settings", "import-settings"]),
        ],
    ),
];

/// What the screen has to know besides the settings.
#[derive(Clone, Copy, Default)]
pub struct State<'a> {
    /// Hoardling runs as administrator.
    pub elevated: bool,
    /// What `volume::lends_rights()` says. An administrator on a Windows that never asks is always
    /// elevated and lends nothing, so what is only held back for this works there.
    pub lends_rights: bool,
    pub macos: bool,
    /// Where the history is, and how large, as a person reads it: "14.2 MB".
    pub history: Option<(&'a Path, &'a str)>,
    /// What `rules_view::compile` found wrong with the rules.
    pub problems: &'a [RuleProblem],
    /// `Loaded::problem` has something to say.
    pub unread: bool,
    /// `Loaded::pause_recording`.
    pub paused: bool,
    /// `Loaded::never_send_is_cut`.
    pub never_send_is_cut: bool,
    /// `View::unsaved()`.
    pub unsaved: Unsaved,
    pub faults: &'a [Fault],
    /// The limits that wait for an answer.
    pub questions: &'a [Question],
    /// The number for a new one is there in a moment. It can be 0, and then there is nothing to ask.
    pub counting: bool,
    /// The last text of the person's own between clips, from `own_separator`.
    pub separator: &'a str,
}

/// Something that is not as the settings say, for example because the system refused it.
#[derive(Clone)]
pub struct Fault {
    /// The setting.
    pub id: &'static str,
    /// How a switch really stands.
    pub on: Option<bool>,
    /// Empty if there is nothing to say about it.
    pub sentence: String,
}

/// A limit that would delete clips or backups. The settings keep the old one until the person says yes.
#[derive(Clone)]
pub struct Question {
    id: &'static str,
    part: String,
    /// What was in force when it was asked.
    old: u32,
    value: u32,
    count: Option<Count>,
    /// It comes from the settings file, so only an answer or a count ends it.
    stays: bool,
}

#[derive(Clone)]
struct Count {
    /// The limits that were handed out to be counted with.
    with: Limits,
    /// How many would go, as soon as somebody has said so.
    lost: Option<u64>,
    /// The history or the backups have changed since.
    is_old: bool,
}

/// The settings with a limit that waits for an answer, and what is to be counted with them.
pub enum ToCount {
    /// How many clips a clean-up would delete.
    Clips(Settings),
    /// What `BackupPlan::would_remove` says.
    Backups(Settings),
}

/// What became of settings that could not be saved.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Unsaved {
    /// The old limits stay in the place of stricter ones.
    pub clips: bool,
    /// The old number of backups stays.
    pub backups: bool,
    /// Something counts now and is lost when Hoardling quits.
    pub others: bool,
}

impl Unsaved {
    pub fn sentence(self, lang: &Lang) -> Option<String> {
        let stay = match self {
            Unsaved { clips: true, .. } => Some("settings.old-limits-stay"),
            Unsaved { backups: true, .. } => Some("settings.old-backups-stay"),
            _ => None,
        };
        let others = match stay {
            Some(_) => "settings.others-unsaved",
            None => "settings.unsaved",
        };
        let said = stay.into_iter().chain(self.others.then_some(others));
        joined(said.map(|key| lang.say(key, &[])))
    }
}

impl Question {
    fn is(&self, id: &str, part: &str) -> bool {
        self.id == id && self.part == part
    }

    /// The settings with the limit that was typed.
    fn taken(&self, settings: &Settings, lang: &Lang) -> Settings {
        let new = part_of(&self.part, New::Number(self.value.into()));
        // It was in range when it was typed.
        change(settings, self.id, new, lang).unwrap_or_else(|_| settings.clone())
    }

    /// Nothing if another limit has changed since it was counted.
    fn lost(&self, settings: &Settings, lang: &Lang) -> Option<u64> {
        let count = self.count.as_ref()?;
        (count.with == limits(&self.taken(settings, lang))).then_some(count.lost)?
    }
}

/// What stands above the rows.
#[derive(Clone, PartialEq)]
pub struct Notice {
    pub text: String,
    /// The word at its end if it leads somewhere.
    pub word: String,
    pub leads: Leads,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Leads {
    Nowhere,
    /// To this setting.
    Setting(&'static str),
    /// To the screen that says what works and what does not.
    Status,
}

#[derive(Clone, PartialEq)]
pub struct Section {
    pub id: &'static str,
    /// In the chosen language, like every label here.
    pub label: String,
    pub groups: Vec<Group>,
}

#[derive(Clone, PartialEq)]
pub struct Group {
    pub label: String,
    /// A sentence that holds for several items and is said once, above them.
    pub note: Option<String>,
    pub items: Vec<Item>,
}

/// A setting, or a command that belongs to one, with every word a person reads about it.
#[derive(Clone, PartialEq)]
pub struct Item {
    pub entry: &'static help::Entry,
    pub label: String,
    pub text: String,
    /// The text without what the note of the group says. A screen reader gets the whole text,
    /// because a person can come to an item without passing the note.
    pub shown: String,
    /// The last sentence of the description, about cost.
    pub cost: Option<String>,
    pub widget: Widget,
    /// Lines that stand set in beneath it.
    pub fields: Vec<Field>,
    /// Why the setting has no effect or cannot be changed right now, or where the history is.
    pub held: Option<String>,
    /// What is wrong and should be put right.
    pub problem: Option<String>,
    /// It is shown, but nobody can change it here.
    pub locked: bool,
    /// Its lines go on from the item above, so it has no heading of its own.
    pub joined: bool,
}

/// One of the values of a choice: `name` goes to `change`, `label` is shown.
#[derive(Clone, PartialEq)]
pub struct Named {
    pub name: String,
    pub label: String,
}

/// A line beneath an item. The name goes to `change` with `New::Part`, unless it is empty.
#[derive(Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub label: String,
    /// A description, where the label alone would mislead.
    pub text: String,
    pub part: Part,
}

#[derive(Clone, PartialEq)]
pub enum Widget {
    Switch(bool),
    Number(Number),
    Choice {
        choices: Vec<Named>,
        chosen: usize,
    },
    Text {
        text: String,
        /// What stands there while there is no text.
        hint: String,
    },
    List {
        entries: Vec<String>,
        /// "Add an app".
        add: String,
    },
    /// A table with a fixed set of names, which are its fields.
    Table,
    /// The recorder changes it.
    Key {
        /// As a person reads them, or empty.
        keys: String,
        /// What stands there without keys.
        none: String,
    },
    /// Another screen changes this setting.
    Screen {
        id: &'static str,
        /// "3 rules", or nothing if the settings do not hold it.
        state: String,
    },
    /// Runs the command of this id.
    Button {
        /// Stands beside it, for example the size of the history.
        state: String,
    },
}

#[derive(Clone, PartialEq)]
pub enum Part {
    Text { text: String, hint: String },
    Number(Number),
    Choice { choices: Vec<Named>, chosen: usize },
}

#[derive(Clone, PartialEq)]
pub struct Number {
    pub value: u32,
    pub min: u32,
    /// At most `MOST`.
    pub max: u32,
    /// What 0 reads as, if it is allowed: "no limit".
    pub none: Option<String>,
    /// In the plural form that goes with the value. Empty for a bare number.
    pub unit: String,
    /// What to say when a number is not taken.
    pub refusal: String,
    /// The value is not in force yet.
    pub asks: Option<Asks>,
}

/// A question and its two answers.
#[derive(Clone, PartialEq)]
pub struct Asks {
    pub question: String,
    pub delete: String,
    pub keep: String,
}

/// The setting whose number of backups asks like a limit.
const BACKUPS: &str = "scheduled-backup";

/// The number field reads what is typed as a 32-bit float.
const MOST: u32 = 10_000_000;

/// What the person put into a control.
#[derive(Clone)]
pub enum New {
    Switch(bool),
    Number(i64),
    /// Also the name of a choice, and a key.
    Text(String),
    List(Vec<String>),
    /// One more entry at the end of a list.
    Added(String),
    /// `was` is what the person saw at that place. The list may have changed since.
    Edited {
        at: usize,
        was: String,
        text: String,
    },
    Removed {
        at: usize,
        was: String,
    },
    Part(String, Box<New>),
}

impl New {
    /// The name of the part it is for, or nothing.
    pub fn part(&self) -> &str {
        match self {
            New::Part(name, _) => name,
            _ => "",
        }
    }
}

/// Everything the screen lists. Every setting stands there once.
pub fn sections(settings: &Settings, state: State, lang: &Lang) -> Vec<Section> {
    let mut sections = arranged(LAYOUT, settings, state, lang);
    for section in &mut sections {
        for group in &mut section.groups {
            group.items.retain(|item| !help::is_later(item.entry.id));
        }
        section.groups.retain(|group| !group.items.is_empty());
    }
    sections.retain(|section| !section.groups.is_empty());
    sections
}

fn arranged(layout: Layout, settings: &Settings, state: State, lang: &Lang) -> Vec<Section> {
    let made = |entry| item_of(settings, state, entry, lang);
    let mut sections: Vec<Section> = Vec::new();
    for &(id, groups) in layout {
        let groups = groups.iter().map(|&(label, ids)| {
            let entries = ids.iter().filter_map(|id| help::entry(id));
            let mut group = Group {
                label: lang.say(&format!("settings.group.{label}"), &[]),
                note: None,
                items: entries.map(made).collect(),
            };
            if label == "limits" {
                say_once(&mut group, lang.say("note.spared", &[]));
            }
            group
        });
        sections.push(Section {
            id,
            label: lang.say(&format!("settings.section.{id}"), &[]),
            groups: groups.collect(),
        });
    }
    // A new setting shows up before anybody has given it a place.
    let left: Vec<Item> = help::ALL
        .iter()
        .filter(|entry| entry.control != Control::None && item(&sections, entry.id).is_none())
        .map(made)
        .collect();
    if let Some(last) = sections.last_mut()
        && !left.is_empty()
    {
        last.groups.push(Group {
            label: lang.say("settings.group.more", &[]),
            note: None,
            items: left,
        });
    }
    sections
}

/// Takes a sentence off the end of the texts and puts it above them. A text that does not end with
/// it, for example in another translation, stays whole.
fn say_once(group: &mut Group, sentence: String) {
    for item in &mut group.items {
        if let Some(rest) = item.text.strip_suffix(sentence.as_str()) {
            item.shown = rest.trim_end().to_string();
        }
    }
    group.note = needs_note(group).then_some(sentence);
}

fn needs_note(group: &Group) -> bool {
    group.items.iter().any(|item| item.shown != item.text)
}

fn item_of(settings: &Settings, state: State, entry: &'static help::Entry, lang: &Lang) -> Item {
    Item {
        entry,
        label: lang.label(entry).to_string(),
        text: lang.text(entry).to_string(),
        shown: lang.text(entry).to_string(),
        cost: match entry.cost {
            Cost::None | Cost::NotMeasured => None,
            Cost::Measured(text) => Some(text.to_string()),
        },
        widget: widget(settings, state, entry, lang),
        fields: fields(settings, state, entry, lang),
        held: held(settings, state, entry.id, lang),
        problem: problem(settings, state, entry.id, lang),
        locked: match entry.id {
            "private-copies" => true,
            "win-v" | "elevated-mode" => state.macos,
            _ => false,
        },
        joined: entry.id == "kind-limits",
    }
}

fn screen(id: &str) -> Option<&'static str> {
    match id {
        "skip-patterns" | "app-formats" | "file-rules" | "clean-replace" => Some("rules"),
        "text-chain" => Some("chains"),
        // One path of group names, which a list would invite to read as several groups.
        "active-group" => Some("groups"),
        "keys" | "command-hotkeys" | "app-keystrokes" => Some("keys"),
        "programs" => Some("scripts"),
        // Needs a password first.
        "encrypted-database" => Some("encryption"),
        // What goes to a machine is kept with that machine, not in the settings.
        "peer-send" | "peer-receive" | "sync-every-copy" => Some("machines"),
        _ => None,
    }
}

fn widget(settings: &Settings, state: State, entry: &help::Entry, lang: &Lang) -> Widget {
    if let Some(id) = screen(entry.id) {
        let state = set_there(settings, state, entry.id, lang);
        return Widget::Screen { id, state };
    }
    let value = settings.get(entry.id);
    let text = || {
        let text = value.as_ref().and_then(Value::as_str);
        text.unwrap_or_default().to_string()
    };
    // Free text in the file, and a choice on screen.
    match entry.id {
        "language" => return language(&text(), lang),
        "paste-separator" => {
            let (choices, chosen) = separator(&text(), state.separator, lang);
            return Widget::Choice { choices, chosen };
        }
        _ => {}
    }
    match entry.control {
        Control::Switch => Widget::Switch(stands(settings, state, entry.id)),
        Control::Number {
            min,
            max,
            zero_means_none,
        } => {
            let value = value.as_ref().and_then(settings::number).unwrap_or(0);
            let range = (min, max, zero_means_none);
            let number = number(entry.id, lang.label(entry), value, range, lang);
            Widget::Number(asked(settings, number, state, entry.id, "", lang))
        }
        Control::Choice(names) => Widget::Choice {
            choices: named(entry.id, names, lang),
            chosen: position(names, &text()),
        },
        Control::Key => Widget::Key {
            keys: hotkeys::name(&text(), |_| None),
            none: lang.say("settings.no-key", &[]),
        },
        Control::List => match &value {
            Some(Value::InlineTable(_)) => Widget::Table,
            _ => Widget::List {
                entries: entries(settings, entry.id),
                add: add(entry.id, lang),
            },
        },
        Control::Text => Widget::Text {
            text: text(),
            hint: lang.say("settings.none", &[]),
        },
        Control::None => Widget::Button {
            state: match (entry.id, state.history) {
                ("compact", Some((_, size))) => size.to_string(),
                _ => String::new(),
            },
        },
    }
}

fn stands(settings: &Settings, state: State, id: &str) -> bool {
    let fault = state.faults.iter().find(|fault| fault.id == id);
    let wanted = || settings.get(id).as_ref().and_then(Value::as_bool);
    fault.and_then(|fault| fault.on).or_else(wanted) == Some(true)
}

fn entries(settings: &Settings, id: &str) -> Vec<String> {
    let list = settings.get(id);
    let list = list.as_ref().and_then(Value::as_array);
    let texts = list.into_iter().flatten().filter_map(Value::as_str);
    texts.map(str::to_string).collect()
}

fn add(id: &str, lang: &Lang) -> String {
    let key = match id {
        "skip-apps" | "only-apps" | "hotkeys-off-in" | "never-send-apps" => "settings.add-app",
        "skip-windows" => "settings.add-title",
        "skip-pages" => "settings.add-page",
        _ => "settings.add",
    };
    lang.say(key, &[])
}

/// A few words about a setting that has a screen of its own.
fn set_there(settings: &Settings, state: State, id: &str, lang: &Lang) -> String {
    let value = settings.get(id);
    let count = match (&value, Settings::default().get(id)) {
        (Some(Value::Boolean(_)), _) => {
            let on = stands(settings, state, id);
            return lang.say(if on { "settings.on" } else { "settings.off" }, &[]);
        }
        (Some(Value::Array(list)), _) => list.len(),
        // All keys are in there, also those that nobody changed.
        (Some(Value::InlineTable(keys)), Some(Value::InlineTable(usual))) => {
            let same = |(id, chord): &(&str, &Value)| {
                usual.get(id).and_then(Value::as_str) == chord.as_str()
            };
            keys.iter().filter(|key| !same(key)).count()
        }
        // It is kept with each computer.
        _ => return String::new(),
    };
    if count == 0 {
        let none = match id {
            "keys" => "settings.unchanged",
            _ => "settings.none",
        };
        return lang.say(none, &[]);
    }
    let key = match id {
        "active-group" => return entries(settings, id).join(" \u{203a} "),
        "keys" => "settings.changed",
        "command-hotkeys" => "settings.hotkeys",
        "app-keystrokes" => "settings.apps",
        "programs" => "settings.programs",
        "text-chain" => "settings.chains",
        _ => "settings.rules",
    };
    lang.count(key, count as u64, &[])
}

const SEPARATORS: [(&str, &str); 3] = [
    ("\n", "choice.paste-separator.line"),
    ("\t", "choice.paste-separator.tab"),
    (",", "choice.paste-separator.comma"),
];

/// The text between clips if it is one of the person's own. The screen remembers the last one before
/// every change, so that nothing is lost by a look at the other choices.
pub fn own_separator(settings: &Settings) -> Option<&str> {
    let text = settings.paste_separator.as_str();
    (!SEPARATORS.iter().any(|(name, _)| *name == text)).then_some(text)
}

// The last one is a text of the person's own, which stands in a field beneath.
fn separator(written: &str, own: &str, lang: &Lang) -> (Vec<Named>, usize) {
    let chosen = SEPARATORS.iter().position(|(name, _)| *name == written);
    let own = (own, "choice.paste-separator.own");
    let named = |(name, key): (&str, &str)| Named {
        name: name.to_string(),
        label: lang.say(key, &[]),
    };
    let choices = SEPARATORS.into_iter().chain([own]).map(named);
    (choices.collect(), chosen.unwrap_or(SEPARATORS.len()))
}

// A code that no file has shows what is in force. The settings keep it until the person picks.
fn language(written: &str, lang: &Lang) -> Widget {
    let system = Named {
        name: "system".to_string(),
        label: lang.say("choice.language.system", &[]),
    };
    let shipped = Lang::languages().map(|(name, own)| Named {
        name: name.to_string(),
        label: own.to_string(),
    });
    let choices: Vec<Named> = std::iter::once(system).chain(shipped).collect();
    let in_force = match written {
        "system" => written,
        _ => lang::find(written).unwrap_or("en"),
    };
    let chosen = choices.iter().position(|c| c.name == in_force);
    Widget::Choice {
        chosen: chosen.unwrap_or(0),
        choices,
    }
}

/// `of` is the setting, or the part of a table, whose values these are.
fn named(of: &str, names: &'static [&'static str], lang: &Lang) -> Vec<Named> {
    let named = |name: &&'static str| Named {
        name: name.to_string(),
        label: lang.say(&format!("choice.{of}.{name}"), &[]),
    };
    names.iter().map(named).collect()
}

fn fields(settings: &Settings, state: State, entry: &help::Entry, lang: &Lang) -> Vec<Field> {
    match settings.get(entry.id) {
        Some(Value::InlineTable(table)) if screen(entry.id).is_none() => {
            let mut fields = parts(&table, lang);
            for field in &mut fields {
                if let Part::Number(number) = &mut field.part {
                    *number = asked(settings, number.clone(), state, entry.id, &field.name, lang);
                }
            }
            fields
        }
        Some(Value::String(text)) if entry.id == "paste-separator" => {
            let text = text.into_value();
            if own_separator(settings).is_none() {
                return Vec::new();
            }
            vec![Field {
                name: String::new(),
                label: lang.say("choice.paste-separator.own", &[]),
                text: String::new(),
                part: Part::Text {
                    text,
                    hint: lang.say("settings.nothing", &[]),
                },
            }]
        }
        _ => Vec::new(),
    }
}

fn parts(table: &InlineTable, lang: &Lang) -> Vec<Field> {
    let part = |(name, value): (&str, &Value)| {
        let label = lang.say(&format!("part.{name}"), &[]);
        let part = match (value.as_str(), settings::part_choices(name)) {
            (Some(text), Some(names)) => Part::Choice {
                choices: named(name, names, lang),
                chosen: position(names, text),
            },
            (Some(text), None) => Part::Text {
                text: text.to_string(),
                hint: match name {
                    "folder" => lang.say("settings.none", &[]),
                    _ => lang.say("settings.usual-program", &[]),
                },
            },
            (None, _) => {
                let value = settings::number(value).unwrap_or(0).min(help::NO_LIMIT);
                Part::Number(number(name, &label, value, part_range(name), lang))
            }
        };
        Field {
            name: name.to_string(),
            label,
            text: match name {
                "other" => lang.say("settings.other-clips", &[]),
                _ => String::new(),
            },
            part,
        }
    };
    table.iter().map(part).collect()
}

/// `of` is the setting, or the part of a table.
fn number(of: &str, label: &str, value: u32, range: Range, lang: &Lang) -> Number {
    let (min, max, zero_means_none) = range;
    let max = max.min(MOST);
    let none = match of {
        "clear-clipboard-after" => "settings.never",
        "image" | "files" | "other" => "settings.like-all",
        _ => "settings.no-limit",
    };
    Number {
        value,
        min,
        max,
        none: zero_means_none.then(|| lang.say(none, &[])),
        unit: unit(of, value, lang),
        refusal: out_of_range(of, label, (min, max, zero_means_none), lang),
        asks: None,
    }
}

/// With the limit that waits for an answer in the place of the one in force.
fn asked(
    settings: &Settings,
    old: Number,
    state: State,
    id: &str,
    part: &str,
    lang: &Lang,
) -> Number {
    let Some(question) = state.questions.iter().find(|q| q.is(id, part)) else {
        return old;
    };
    let lost = question.lost(settings, lang);
    let (known, unknown) = match id {
        BACKUPS => ("settings.lost-backups", "settings.lost-backups-uncounted"),
        _ => ("settings.lost", "settings.lost-uncounted"),
    };
    let delete = lang.count("settings.delete", lost.unwrap_or(0), &[]);
    let keep = match (old.value, id) {
        (0, _) => lang.count("settings.keep-all", lost.unwrap_or(0), &[]),
        // The question names the clips or the backups.
        (value, "max-clips" | BACKUPS) => {
            let value = lang.number(value.into());
            lang.say("settings.keep", &[("value", &value)])
        }
        (value, _) => {
            let value = format!("{} {}", lang.number(value.into()), old.unit);
            lang.say("settings.keep", &[("value", &value)])
        }
    };
    let of = if part.is_empty() { id } else { part };
    Number {
        value: question.value,
        unit: unit(of, question.value, lang),
        asks: (lost.is_some() || !state.counting).then(|| Asks {
            question: match lost {
                Some(lost) => lang.count(known, lost, &[]),
                None => lang.say(unknown, &[]),
            },
            delete,
            keep,
        }),
        ..old
    }
}

fn unit(of: &str, value: u32, lang: &Lang) -> String {
    let unit = match of {
        "max-clips" => "unit.clips",
        "max-age-days" | "image" | "files" | "other" => "unit.days",
        "max-history-mb" | "max-clip-mb" => "unit.megabytes",
        "paste-delay" | "type-delay" => "unit.milliseconds",
        "clear-clipboard-after" => "unit.seconds",
        "preview-width" => "unit.percent",
        "row-height" => "unit.lines",
        _ => return String::new(),
    };
    lang.count(unit, value.into(), &[])
}

/// The least, the most, and whether 0 is allowed and means no limit.
type Range = (u32, u32, bool);

fn part_range(name: &str) -> Range {
    // The number of backups has its own range; every other number is an age.
    if name == "keep" {
        (1, settings::MOST_BACKUPS, false)
    } else {
        (1, help::NO_LIMIT, true)
    }
}

/// What a chosen key takes from other apps, to show before it is set.
pub fn hotkey_warning(warning: Warning, lang: &Lang) -> String {
    let key = match warning {
        Warning::Copies => "note.hotkey-copies",
        Warning::AltGr => "note.hotkey-altgr",
        Warning::Shortcut => "note.hotkey-shortcut",
        Warning::Field => "note.hotkey-field",
    };
    lang.say(key, &[])
}

// No full stop, like the English of `Refused`.
pub(crate) fn hotkey_refusal(why: &Refused, lang: &Lang) -> String {
    let mut shown = "";
    let key = match why {
        Refused::NotACombination => "note.hotkey-no-combination",
        Refused::NotAHotkeyKey => "note.hotkey-wrong-key",
        Refused::NumberPadEnter => "note.hotkey-number-pad",
        Refused::Needed { shown: name } => {
            shown = name;
            if cfg!(target_os = "macos") {
                "note.hotkey-needed-mac"
            } else {
                "note.hotkey-needed"
            }
        }
    };
    lang.say(key, &[("key", shown)])
}

// Checked here, because `settings.rs` can only say it in English.
fn check_range(control: Control, new: &New, label: &str, lang: &Lang) -> Result<(), String> {
    let (n, of, range) = match (control, new) {
        (
            Control::Number {
                min,
                max,
                zero_means_none,
            },
            New::Number(n),
        ) => (*n, "", (min, max, zero_means_none)),
        (_, New::Part(name, new)) => match **new {
            New::Number(n) => (n, name.as_str(), part_range(name)),
            _ => return Ok(()),
        },
        _ => return Ok(()),
    };
    let (min, max, zero_means_none) = range;
    if (i64::from(min)..=i64::from(max)).contains(&n) || (zero_means_none && n == 0) {
        return Ok(());
    }
    Err(out_of_range(of, label, range, lang))
}

fn out_of_range(of: &str, label: &str, range: Range, lang: &Lang) -> String {
    let (min, max, zero_means_none) = range;
    let key = if of == "keep" {
        "note.backups-range"
    } else if matches!(of, "image" | "files" | "other") {
        "note.out-of-range-or-like-all"
    } else if zero_means_none {
        "note.out-of-range-or-none"
    } else {
        "note.out-of-range"
    };
    let (min, max) = (min.to_string(), max.to_string());
    lang.say(key, &[("setting", label), ("min", &min), ("max", &max)])
}

fn position(names: &[&str], name: &str) -> usize {
    names.iter().position(|n| *n == name).unwrap_or(0)
}

fn held(settings: &Settings, state: State, id: &str, lang: &Lang) -> Option<String> {
    let note = note(settings, state, id).map(|key| lang.say(key, &[]));
    let place = state.history.filter(|_| id == "compact").map(|(path, _)| {
        let path = path.display().to_string();
        lang.say("note.history-at", &[("path", &path)])
    });
    joined(note.into_iter().chain(place))
}

fn joined(said: impl Iterator<Item = String>) -> Option<String> {
    let said: Vec<String> = said.collect();
    (!said.is_empty()).then(|| said.join(" "))
}

fn problem(settings: &Settings, state: State, id: &str, lang: &Lang) -> Option<String> {
    let entries = entries(settings, id);
    let faults = state.faults.iter().filter(|fault| fault.id == id);
    let faults = faults.map(|fault| fault.sentence.clone());
    let backup = &settings.scheduled_backup;
    let own = match id {
        // As `backup_plan` has it.
        "scheduled-backup"
            if backup.every != Every::Off && !Path::new(&backup.folder).is_absolute() =>
        {
            Some("settings.no-backup-folder")
        }
        "never-send-apps" if state.never_send_is_cut => Some("settings.never-send-cut"),
        _ => None,
    };
    let rules = state.problems.iter().filter(|p| p.list == id).map(|p| {
        let said = match p.at.and_then(|at| entries.get(at)) {
            Some(entry) => format!("{entry}: {}", p.sentence),
            None => p.sentence.clone(),
        };
        // The other sentences about recording say it themselves.
        match p.pauses && p.at.is_some() && id != "app-formats" {
            true => format!("{said} {}", lang.say("settings.paused-until", &[])),
            false => said,
        }
    });
    let own = own.map(|key| lang.say(key, &[]));
    joined(
        faults
            .chain(own)
            .chain(rules)
            .filter(|said| !said.is_empty()),
    )
}

/// What a person has to know before anything else on this screen.
pub fn notice(state: State, lang: &Lang) -> Option<Notice> {
    let say = |key| lang.say(key, &[]);
    let pausing = state.problems.iter().find(|p| p.pauses);
    let (text, word, leads) = if state.paused {
        let text = say("settings.all-paused");
        (Some(text), say("settings.details"), Leads::Status)
    } else if let Some(entry) = pausing.and_then(|p| help::entry(p.list)) {
        let text = lang.say("settings.paused", &[("setting", lang.label(entry))]);
        (Some(text), say("settings.change"), Leads::Setting(entry.id))
    } else if state.unread {
        let text = say("settings.unread");
        (Some(text), say("settings.details"), Leads::Status)
    } else if let Some((id, text)) = held_limit(state.questions, lang) {
        (Some(text), say("settings.answer"), Leads::Setting(id))
    } else {
        (None, String::new(), Leads::Nowhere)
    };
    let unsaved = state.unsaved.sentence(lang);
    joined(text.into_iter().chain(unsaved)).map(|text| Notice { text, word, leads })
}

/// The first limit out of the settings file that waits for an answer, and what to say about it.
pub(crate) fn held_limit(questions: &[Question], lang: &Lang) -> Option<(&'static str, String)> {
    let held = questions.iter().find(|question| question.stays)?;
    let label = lang.label(help::entry(held.id)?);
    let text = lang.say("settings.limit-held", &[("setting", label)]);
    Some((held.id, text))
}

// Keys of the language table. Each note names other settings by their labels.
fn note(settings: &Settings, state: State, id: &str) -> Option<&'static str> {
    let cleans = settings.clean_links
        || settings.clean_empty_lines
        || settings.clean_line_ends
        || !settings.clean_replace.is_empty();
    match id {
        "win-v" | "elevated-mode" if state.macos => Some("note.windows-only"),
        "command-line" if state.elevated => Some("note.admin-command-line"),
        "outside-programs" | "programs" | "outside-editor" if state.elevated => {
            Some("note.admin-programs")
        }
        "scheduled-backup" if state.lends_rights => Some("note.admin-backup"),
        "scripts" if state.elevated => Some("note.admin-scripts"),
        "app-keystrokes" if state.elevated => Some("note.admin-keys"),
        "sync" | "peer-send" | "peer-receive" | "sync-every-copy" | "never-send-apps"
            if state.lends_rights =>
        {
            Some("note.admin-sync")
        }
        "outside-programs" | "programs" if !settings.scripts => Some("note.scripts-off"),
        "programs" if !settings.outside_programs => Some("note.programs-off"),
        "peer-send" | "peer-receive" | "sync-every-copy" | "never-send-apps" if !settings.sync => {
            Some("note.sync-off")
        }
        "clean-clipboard" if !cleans => Some("note.nothing-cleans"),
        _ => None,
    }
}

pub fn item<'a>(sections: &'a [Section], id: &str) -> Option<&'a Item> {
    let mut items = sections
        .iter()
        .flat_map(|s| &s.groups)
        .flat_map(|g| &g.items);
    items.find(|i| i.entry.id == id)
}

/// The section to show before the screen can open at a setting.
pub fn section_of(sections: &[Section], id: &str) -> Option<&'static str> {
    let holds = |s: &&Section| {
        s.groups
            .iter()
            .any(|g| g.items.iter().any(|i| i.entry.id == id))
    };
    sections.iter().find(holds).map(|section| section.id)
}

/// The settings that hold every typed word in their id, label, description, section or group. Ask only
/// when something was typed: a change of a setting or of the language must not take a row away from
/// under the focus.
pub fn search(sections: &[Section], typed: &str) -> Vec<&'static str> {
    let words: Vec<String> = typed.split_whitespace().map(fold).collect();
    let mut hits = Vec::new();
    for section in sections {
        for group in &section.groups {
            for item in &group.items {
                let about = fold(&format!(
                    "{} {} {} {} {}",
                    item.entry.id, item.label, item.text, section.label, group.label
                ));
                if words.iter().all(|word| about.contains(word.as_str())) {
                    hits.push(item.entry.id);
                }
            }
        }
    }
    hits
}

/// What is left of the sections with only these settings. Groups and sections without one are left out.
pub fn only(sections: &[Section], ids: &[&str]) -> Vec<Section> {
    let mut found = sections.to_vec();
    for section in &mut found {
        for group in &mut section.groups {
            let mut above = false;
            group.items.retain_mut(|item| {
                let fits = ids.contains(&item.entry.id);
                // Without the item it goes on from, it needs its heading.
                item.joined &= above;
                above = fits;
                fits
            });
            if !needs_note(group) {
                group.note = None;
            }
        }
        section.groups.retain(|group| !group.items.is_empty());
    }
    found.retain(|section| !section.groups.is_empty());
    found
}

/// Where the hits of a group belong: "Privacy › what is saved".
pub fn place(section: &Section, group: &Group, lang: &Lang) -> String {
    let names = [("section", &*section.label), ("group", &*group.label)];
    lang.say("settings.place", &names)
}

fn fold(text: &str) -> String {
    let plain = |text: &str| Transform::Ascii.apply(text).unwrap_or_default();
    // It drops what has no plain form, and a word in Hebrew must not come out empty.
    let lost = text
        .chars()
        .any(|c| !c.is_ascii() && c.is_alphabetic() && plain(&c.to_string()).is_empty());
    if lost {
        text.to_lowercase()
    } else {
        plain(text).to_lowercase()
    }
}

/// What the person's own hand does to the settings: like `change`, except that no limit deletes clips
/// or backups before the person has said yes. Nothing comes back if it has become a question, which takes the
/// place of an older one about the same limit. A number that is taken ends that one too.
pub fn change_or_ask(
    settings: &Settings,
    questions: &mut Vec<Question>,
    id: &str,
    new: New,
    lang: &Lang,
) -> Result<Option<Settings>, String> {
    let part = new.part().to_string();
    let value = match &new {
        New::Part(_, new) => new.as_ref(),
        new => new,
    };
    let value = match value {
        New::Number(n) => u32::try_from(*n).ok(),
        _ => None,
    };
    let changed = change(settings, id, new, lang)?;
    questions.retain(|question| !question.is(id, &part));
    if let Some(value) = value
        && let Some(entry) = help::entry(id)
        && stricter(settings, &changed)
    {
        questions.push(Question {
            id: entry.id,
            old: in_force(settings, id, &part),
            part,
            value,
            count: None,
            stays: false,
        });
        return Ok(None);
    }
    Ok(Some(changed))
}

/// Ends a question. After a yes the changed settings come back, and after a no the old ones if the
/// settings file has another limit.
pub fn answer(
    settings: &Settings,
    questions: &mut Vec<Question>,
    id: &str,
    part: &str,
    delete: bool,
    lang: &Lang,
) -> Option<Settings> {
    let at = questions.iter().position(|q| q.is(id, part))?;
    let question = questions.remove(at);
    match delete {
        true => Some(question.taken(settings, lang)),
        false => question.stays.then(|| settings.clone()),
    }
}

/// The person has left the questions, and the old limits stay. If the numbers are on their way, one
/// without its number waits for it: it may delete nothing, and then it needs no yes.
pub(crate) fn leave_questions(questions: &mut Vec<Question>, are_counted: bool) {
    let has_number = |q: &Question| q.count.as_ref().is_some_and(|count| count.lost.is_some());
    questions.retain(|q| q.stays || are_counted && !has_number(q));
}

/// A yes could loosen a limit that was set elsewhere in the meantime.
pub(crate) fn drop_outdated(settings: &Settings, questions: &mut Vec<Question>) {
    questions.retain(|q| in_force(settings, q.id, &q.part) == q.old);
}

/// What has to be counted, for `counted`. To be asked after every new question and after every change
/// of the settings, because another limit can change the number. Each comes only once.
pub fn to_count(settings: &Settings, questions: &mut Vec<Question>, lang: &Lang) -> Vec<ToCount> {
    drop_outdated(settings, questions);
    let mut wanted = Vec::new();
    for question in questions {
        let taken = question.taken(settings, lang);
        let with = limits(&taken);
        let known = question.count.take().filter(|count| count.with == with);
        if known.as_ref().is_none_or(|count| count.is_old) {
            wanted.push(match question.id {
                BACKUPS => ToCount::Backups(taken),
                _ => ToCount::Clips(taken),
            });
        }
        question.count = Some(Count {
            with,
            lost: known.and_then(|count| count.lost),
            is_old: false,
        });
    }
    wanted
}

/// The history or the backups have changed, so `to_count` hands out every question once more. What was
/// counted stays on the screen until the new number is there.
pub fn forget_counts(questions: &mut [Question]) {
    for count in questions.iter_mut().filter_map(|q| q.count.as_mut()) {
        count.is_old = true;
    }
}

/// The number in the field of a limit. 0 stands for none.
fn in_force(settings: &Settings, id: &str, part: &str) -> u32 {
    let value = settings.get(id);
    let value = match &value {
        Some(Value::InlineTable(table)) => table.get(part),
        value => value.as_ref(),
    };
    value.and_then(settings::number).unwrap_or(0)
}

/// Gives the question about `wanted`, which came from `to_count`, its number, or `None` if nobody can
/// count. A number that comes too late, because the question is gone or a limit has changed, is dropped.
/// If nothing would be deleted, the question ends without a yes, and the changed settings come back.
pub fn counted(
    settings: &Settings,
    questions: &mut Vec<Question>,
    wanted: &Settings,
    lost: Option<u64>,
    lang: &Lang,
) -> Option<Settings> {
    let with = limits(wanted);
    let about = |q: &Question| limits(&q.taken(settings, lang)) == with;
    let at = questions.iter().position(about)?;
    if lost == Some(0) || !stricter(settings, wanted) {
        return Some(questions.remove(at).taken(settings, lang));
    }
    questions[at].count = Some(Count {
        with,
        lost,
        is_old: false,
    });
    None
}

/// The limits of the history, and the backups, whose folder decides how many there are.
type Limits = ([u32; 6], ScheduledBackup);

fn limits(settings: &Settings) -> Limits {
    let of_history = limits_of_history(settings);
    (of_history, settings.scheduled_backup.clone())
}

fn limits_of_history(settings: &Settings) -> [u32; 6] {
    let age = settings.max_age_days;
    let kinds = &settings.kind_limits;
    // A kind without a limit of its own goes with all clips.
    [
        settings.max_clips,
        settings.max_history_mb,
        age,
        kinds.image.or(age),
        kinds.files.or(age),
        kinds.other.or(age),
    ]
    .map(|limit| limit.unwrap_or(u32::MAX))
}

/// Whether the new settings can delete clips or backups that the old ones keep.
pub(crate) fn stricter(old: &Settings, new: &Settings) -> bool {
    fewer_clips(old, new) || fewer_backups(old, new)
}

fn fewer_clips(old: &Settings, new: &Settings) -> bool {
    let (old, new) = (limits_of_history(old), limits_of_history(new));
    old.iter().zip(new).any(|(old, new)| new < *old)
}

fn fewer_backups(old: &Settings, new: &Settings) -> bool {
    new.scheduled_backup.keep < old.scheduled_backup.keep
}

/// For settings that could not be saved. The old limits are back at the next start, and what a stricter
/// one has deleted is not, so the old ones stay.
pub(crate) fn keep_old_limits(old: &Settings, settings: &mut Settings) -> Unsaved {
    let unsaved = Unsaved {
        clips: fewer_clips(old, settings),
        backups: fewer_backups(old, settings),
        others: false,
    };
    if unsaved.clips {
        settings.max_clips = old.max_clips;
        settings.max_age_days = old.max_age_days;
        settings.max_history_mb = old.max_history_mb;
        settings.kind_limits = old.kind_limits.clone();
    }
    if unsaved.backups {
        settings.scheduled_backup.keep = old.scheduled_backup.keep;
    }
    unsaved
}

/// For settings out of a file that anybody can have changed or lost since the limits of `last` were in
/// force. Those that are stricter go back to them and ask.
pub(crate) fn hold_back(last: &Settings, settings: &mut Settings, lang: &Lang) -> Vec<Question> {
    let wanted = settings.clone();
    keep_old_limits(last, settings);
    let mut questions = Vec::new();
    for (id, part) in [
        ("kind-limits", "image"),
        ("kind-limits", "files"),
        ("kind-limits", "other"),
        ("max-age-days", ""),
        ("max-clips", ""),
        ("max-history-mb", ""),
        (BACKUPS, "keep"),
    ] {
        let value = in_force(&wanted, id, part);
        if value == in_force(settings, id, part) {
            continue;
        }
        let new = part_of(part, New::Number(value.into()));
        if let Ok(Some(looser)) = change_or_ask(settings, &mut questions, id, new, lang) {
            *settings = looser;
        }
    }
    for question in &mut questions {
        question.stays = true;
    }
    questions
}

/// Why an entry that was just added or changed cannot be used. `problems` are those of the changed
/// settings. Taken over, it would stop all recording.
pub fn entry_problem(
    problems: &[RuleProblem],
    id: &str,
    new: &New,
    changed: &Settings,
) -> Option<String> {
    let (at, text) = match new {
        New::Added(text) => (entries(changed, id).len().checked_sub(1)?, text),
        New::Edited { at, text, .. } => (*at, text),
        _ => return None,
    };
    // A blank one is dropped, so another stands there.
    if text.trim().is_empty() {
        return None;
    }
    let mut problems = problems.iter().filter(|p| p.list == id && p.at == Some(at));
    problems.find(|p| p.pauses).map(|p| p.sentence.clone())
}

/// The settings with one value changed, or a sentence that says why not.
pub fn change(settings: &Settings, id: &str, new: New, lang: &Lang) -> Result<Settings, String> {
    let unknown = || format!("there is no setting called {id}");
    let entry = help::entry(id)
        .filter(|e| e.control != Control::None)
        .ok_or_else(unknown)?;
    let label = lang.label(entry);
    let about_setting = |key| lang.say(key, &[("setting", label)]);
    if screen(id).is_some() {
        return Err(about_setting("note.own-screen"));
    }
    check_range(entry.control, &new, label, lang)?;
    if entry.control == Control::Key
        && let New::Text(text) = &new
        && !text.is_empty()
        && let Err(why) = global_hotkey(text)
    {
        return Err(format!("{label}: {}.", hotkey_refusal(&why, lang)));
    }
    let gone = || about_setting("note.list-changed");
    let mut list = entries(settings, id);
    let new = match new {
        New::Added(text) => {
            list.push(text);
            New::List(list)
        }
        New::Edited { at, was, text } => {
            let entry = list.get_mut(at).filter(|entry| **entry == was);
            *entry.ok_or_else(gone)? = text;
            New::List(list)
        }
        New::Removed { at, was } => {
            list.get(at)
                .filter(|entry| **entry == was)
                .ok_or_else(gone)?;
            list.remove(at);
            New::List(list)
        }
        new => new,
    };
    let value = match new {
        New::Part(name, new) => {
            let Some(Value::InlineTable(mut table)) = settings.get(id) else {
                return Err(about_setting("note.no-parts"));
            };
            table.insert(&name, plain_value(*new).ok_or_else(unknown)?);
            Value::InlineTable(table)
        }
        new => plain_value(new).ok_or_else(unknown)?,
    };
    let mut changed = settings.clone();
    changed
        .set(id, value)
        .map_err(|why| sentence(&why, &id.replace('-', "_"), label))?;
    Ok(changed)
}

/// What a control hands over for a setting, or for one of its parts if it has a name.
pub fn part_of(part: &str, new: New) -> New {
    match part {
        "" => new,
        part => New::Part(part.to_string(), Box::new(new)),
    }
}

// No part of a table is a table.
fn plain_value(new: New) -> Option<Value> {
    match new {
        New::Switch(on) => Some(Value::from(on)),
        New::Number(n) => Some(Value::from(n)),
        New::Text(text) => Some(Value::from(text)),
        // A blank row would count as an entry: in "Only these apps" it stops all recording.
        New::List(list) => {
            let filled = list.into_iter().filter(|line| !line.trim().is_empty());
            Some(Value::Array(filled.collect::<Array>()))
        }
        // The first three have become a list by now.
        New::Added(_) | New::Edited { .. } | New::Removed { .. } | New::Part(..) => None,
    }
}

// The settings file names a value by its key, and the screen by its label.
fn sentence(why: &str, key: &str, label: &str) -> String {
    let said = match why.strip_prefix(key) {
        Some(rest) => match rest.strip_prefix('.') {
            Some(part) => format!("{label}: {part}"),
            None => format!("{label}{rest}"),
        },
        None => why.to_string(),
    };
    format!("{}.", said.trim_end_matches('.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::CleanReplace;
    use crate::startup;

    /// With what this version does not offer yet, since it has to be right too.
    fn sections(settings: &Settings, state: State, lang: &Lang) -> Vec<Section> {
        arranged(LAYOUT, settings, state, lang)
    }

    // Naming every field: a new one does not compile until it stands here.
    macro_rules! ids {
        ($($field:ident),* $(,)?) => {{
            // `scripts_off` is set beside each script, so it has no place on this screen.
            let Settings { scripts_off: _, $($field: _),* } = Settings::default();
            [$(stringify!($field).replace('_', "-")),*]
        }};
    }

    fn every_id() -> Vec<String> {
        ids!(
            hotkey,
            hotkey_again,
            open_at,
            open_on,
            stay_open,
            on_top,
            enter_does,
            click_does,
            double_click_does,
            row_height,
            preview_width,
            fixed_width,
            look,
            paper_slips,
            accent,
            theme,
            theme_file,
            language,
            active_group,
            paste_separator,
            type_delay,
            plain_by_default,
            paste_moves_up,
            paste_delay,
            app_keystrokes,
            text_chain,
            timestamp_format,
            outside_editor,
            skip_apps,
            only_apps,
            skip_windows,
            skip_pages,
            skip_patterns,
            app_formats,
            record_origin,
            file_rules,
            clean_links,
            clean_empty_lines,
            clean_line_ends,
            clean_replace,
            clean_clipboard,
            max_clips,
            max_age_days,
            max_history_mb,
            kind_limits,
            max_clip_mb,
            clear_on_quit,
            kept_first,
            private_copies,
            hide_text,
            clear_clipboard_after,
            encrypted_database,
            keys,
            command_hotkeys,
            hotkeys_off_in,
            win_v,
            scripts,
            outside_programs,
            programs,
            scheduled_backup,
            sync,
            never_send_apps,
            autostart,
            tray_icon,
            ocr,
            notice_on_copy,
            sound_on_copy,
            command_line,
            update_check,
            elevated_mode,
        )
        .to_vec()
    }

    fn english() -> Lang {
        Lang::new("en", &[])
    }

    fn german() -> Lang {
        Lang::new("de", &[])
    }

    fn all(settings: &Settings) -> Vec<Section> {
        sections(settings, State::default(), &english())
    }

    fn changed_to(settings: &Settings, id: &str, new: New) -> Result<Settings, String> {
        change(settings, id, new, &english())
    }

    fn fields<'a>(list: &'a [Section], id: &str) -> &'a [Field] {
        &item(list, id).unwrap().fields
    }

    fn shown_list(list: &[Section], id: &str) -> Vec<String> {
        match &item(list, id).unwrap().widget {
            Widget::List { entries, .. } => entries.clone(),
            _ => panic!("{id} is no list"),
        }
    }

    fn shown_number<'a>(list: &'a [Section], id: &str) -> &'a Number {
        match &item(list, id).unwrap().widget {
            Widget::Number(number) => number,
            _ => panic!("{id} is no number"),
        }
    }

    fn names(choices: &[Named]) -> Vec<&str> {
        choices.iter().map(|c| c.name.as_str()).collect()
    }

    fn hits(list: &[Section], typed: &str) -> Vec<Section> {
        only(list, &search(list, typed))
    }

    fn items(sections: &[Section]) -> impl Iterator<Item = &Item> {
        let groups = sections.iter().flat_map(|s| &s.groups);
        groups.flat_map(|g| &g.items)
    }

    #[test]
    fn the_settings_offer_every_look() {
        use settings::Look;
        for look in Look::ALL {
            let list = all(&Settings {
                look,
                ..Settings::default()
            });
            let Widget::Choice { choices, chosen } = &item(&list, "look").unwrap().widget else {
                panic!("look must be a choice");
            };
            assert_eq!(names(choices), Look::NAMES);
            assert_eq!(choices[*chosen].name, look.name());
        }
    }

    #[test]
    fn every_setting_stands_in_one_place() {
        let list = all(&Settings::default());
        let shown: Vec<&str> = items(&list).map(|i| i.entry.id).collect();
        let settings = help::ALL.iter().filter(|e| e.control != Control::None);
        let settings = settings.map(|e| e.id.to_string());
        for id in every_id().into_iter().chain(settings) {
            assert_eq!(shown.iter().filter(|s| **s == id).count(), 1, "{id}");
        }
        // Nothing is left out because its id is misspelled, and nothing waits for a place.
        let placed = LAYOUT.iter().flat_map(|(_, groups)| *groups);
        let placed: Vec<&str> = placed.flat_map(|(_, ids)| *ids).copied().collect();
        assert_eq!(shown, placed);
        assert!(list.len() <= 7);
        for section in &list {
            assert!(section.groups.len() <= 4, "{}", section.id);
        }
    }

    #[test]
    fn a_setting_without_a_place_comes_last() {
        let layout: Layout = &[
            ("history", &[("limits", &["max-age-days", "compact"])]),
            ("system", &[("start", &["autostart"])]),
        ];
        let list = arranged(layout, &Settings::default(), State::default(), &english());
        assert_eq!(list.len(), 2);
        let last = list[1].groups.last().unwrap();
        assert_eq!(last.label, "more");
        let settings = help::ALL.iter().filter(|e| e.control != Control::None);
        assert_eq!(last.items.len() + 2, settings.count());
        assert!(item(&list, "hide-text").is_some());
        // A command does not come by itself.
        assert!(item(&list, "export-settings").is_none());
    }

    #[test]
    fn every_setting_has_a_control() {
        for found in items(&all(&Settings::default())) {
            let entry = found.entry;
            let fits = matches!(
                (&found.widget, entry.control),
                (Widget::Screen { .. }, _)
                    | (Widget::Switch(_), Control::Switch)
                    | (Widget::Number(_), Control::Number { .. })
                    | (Widget::Choice { .. }, Control::Choice(_) | Control::Text)
                    | (Widget::Text { .. }, Control::Text)
                    | (Widget::List { .. } | Widget::Table, Control::List)
                    | (Widget::Key { .. }, Control::Key)
                    | (Widget::Button { .. }, Control::None)
            );
            assert!(fits, "{}", entry.id);
            assert_eq!(
                found.widget == Widget::Table,
                found.fields.len() > 1,
                "{}",
                entry.id
            );
        }
    }

    #[test]
    fn the_limits_by_kind_go_on_from_the_age() {
        let list = all(&Settings::default());
        let limits = &list[0].groups[0].items;
        assert_eq!(limits[0].entry.id, "max-age-days");
        assert_eq!(limits[1].entry.id, "kind-limits");
        let joined = items(&list).filter(|i| i.joined).map(|i| i.entry.id);
        assert!(joined.eq(["kind-limits"]));
        // Found without the one above, they need their heading.
        let alone = hits(&list, "limits by kind");
        assert!(!item(&alone, "kind-limits").unwrap().joined);
        let both = hits(&list, "kept, pinned and grouped");
        assert!(item(&both, "max-age-days").is_some());
        assert!(item(&both, "kind-limits").unwrap().joined);
    }

    #[test]
    fn the_history_says_where_and_how_large_it_is() {
        let state = State {
            history: Some((Path::new("/home/mira/history.db"), "14.2 MB")),
            ..State::default()
        };
        let list = sections(&Settings::default(), state, &english());
        let compact = item(&list, "compact").unwrap();
        let size = "14.2 MB".to_string();
        assert!(compact.widget == Widget::Button { state: size });
        let place = "The history is in /home/mira/history.db.";
        assert_eq!(compact.held.as_deref(), Some(place));
        let other = item(&list, "export-settings").unwrap();
        let nothing = String::new();
        assert!(other.widget == Widget::Button { state: nothing });
        assert!(other.held.is_none());
    }

    #[test]
    fn a_number_has_its_unit_and_its_limits() {
        let mut settings = Settings {
            max_age_days: Some(1),
            ..Settings::default()
        };
        settings.kind_limits.image = Some(90);
        let list = all(&settings);
        let units = ["max-age-days", "row-height", "max-clips", "paste-delay"];
        let units = units.map(|id| shown_number(&list, id).unit.as_str());
        assert_eq!(units, ["day", "line", "clips", "ms"]);
        let Part::Number(images) = &fields(&list, "kind-limits")[0].part else {
            panic!("no number");
        };
        assert_eq!((images.value, images.unit.as_str()), (90, "days"));
        assert_eq!(images.none.as_deref(), Some("like all clips"));
        let texts = fields(&list, "kind-limits").iter().map(|f| f.text.as_str());
        let other = "Clips of other kinds, neither text, image nor files.";
        assert_eq!(texts.collect::<Vec<_>>(), ["", "", other]);
        assert_eq!(
            images.refusal,
            "Images must be a whole number from 1 to 10000000, or 0 to follow \"Keep history for\"."
        );
        assert_eq!(
            shown_number(&list, "row-height").refusal,
            "Row height must be a whole number from 1 to 10."
        );
        let none = |id| shown_number(&list, id).none.as_deref();
        assert_eq!(none("row-height"), None);
        assert_eq!(none("max-clips"), Some("no limit"));
        assert_eq!(none("clear-clipboard-after"), Some("never"));
        for found in items(&list) {
            if let Widget::Number(number) = &found.widget {
                assert!(!number.unit.is_empty(), "{}", found.entry.id);
                assert!(number.max <= MOST, "{}", found.entry.id);
            }
        }
    }

    #[test]
    fn a_text_of_their_own_stands_beneath_the_separator() {
        let set = |text: &str| Settings {
            paste_separator: text.to_string(),
            ..Settings::default()
        };
        for (text, want) in [
            ("\n", 0),
            ("\t", 1),
            (",", 2),
            ("", 3),
            (" / ", 3),
            (", ", 3),
        ] {
            let list = all(&set(text));
            let found = item(&list, "paste-separator").unwrap();
            let Widget::Choice { choices, chosen } = &found.widget else {
                panic!("no choice");
            };
            assert_eq!(*chosen, want, "{text:?}");
            assert_eq!(choices.len(), 4);
            assert_eq!(found.fields.len(), usize::from(want == 3), "{text:?}");
            // What is picked comes back as it is.
            if want < 3 {
                assert_eq!(choices[want].name, text);
            } else {
                let own = matches!(&found.fields[0].part, Part::Text { text: t, .. } if t == text);
                assert!(own, "{text:?}");
            }
        }
        let own = changed_to(&set(","), "paste-separator", New::Text(String::new())).unwrap();
        assert_eq!(fields(&all(&own), "paste-separator").len(), 1);

        // It comes back after a look at the other choices.
        assert_eq!(own_separator(&set(" / ")), Some(" / "));
        assert_eq!(own_separator(&set("\t")), None);
        let state = State {
            separator: " / ",
            ..State::default()
        };
        let list = sections(&set(","), state, &english());
        let Widget::Choice { choices, chosen } = &item(&list, "paste-separator").unwrap().widget
        else {
            panic!("no choice");
        };
        assert_eq!((names(choices)[3], *chosen), (" / ", 2));
    }

    #[test]
    fn a_screen_of_its_own_says_what_is_set_there() {
        let state = |settings: &Settings, id: &str| match &item(&all(settings), id).unwrap().widget
        {
            Widget::Screen { state, .. } => state.clone(),
            _ => panic!("{id} has no screen"),
        };
        let mut settings = Settings::default();
        for id in ["file-rules", "active-group", "programs"] {
            assert_eq!(state(&settings, id), "none", "{id}");
        }
        assert_eq!(state(&settings, "keys"), "unchanged");
        assert_eq!(state(&settings, "peer-send"), "");
        settings.clean_replace = vec![CleanReplace::default()];
        settings.active_group = vec!["Work".to_string(), "Invoices".to_string()];
        settings.keys.bind("delete", Some("Ctrl+D")).unwrap();
        settings.keys.bind("paste-plain", None).unwrap();
        assert_eq!(state(&settings, "clean-replace"), "1 rule");
        assert_eq!(state(&settings, "active-group"), "Work \u{203a} Invoices");
        assert_eq!(state(&settings, "keys"), "2 changed");
    }

    #[test]
    fn a_list_changes_only_where_the_person_saw_it() {
        let set = |ids: &[&str]| Settings {
            skip_apps: ids.iter().map(|id| id.to_string()).collect(),
            ..Settings::default()
        };
        let settings = set(&["a.exe", "b.exe"]);
        let was = |was: &str| was.to_string();
        let edited = |at, seen: &str| New::Edited {
            at,
            was: was(seen),
            text: was("c.exe"),
        };
        let removed = |at, seen: &str| New::Removed { at, was: was(seen) };
        for (new, want) in [
            (New::Added(was("c.exe")), &["a.exe", "b.exe", "c.exe"][..]),
            (edited(1, "b.exe"), &["a.exe", "c.exe"]),
            (removed(0, "a.exe"), &["b.exe"]),
        ] {
            let after = changed_to(&settings, "skip-apps", new).unwrap();
            assert_eq!(after.skip_apps, want);
        }
        for new in [
            edited(0, "b.exe"),
            removed(0, "b.exe"),
            edited(2, "b.exe"),
            removed(2, "b.exe"),
        ] {
            let said = changed_to(&settings, "skip-apps", new).unwrap_err();
            assert_eq!(
                said,
                "Apps to leave out has changed in the meantime. Try again."
            );
        }
    }

    fn rule_problem(list: &'static str, at: Option<usize>, pauses: bool) -> RuleProblem {
        RuleProblem {
            list,
            at,
            sentence: "Give the whole path.".to_string(),
            pauses,
        }
    }

    #[test]
    fn a_rule_that_cannot_be_used_is_said_beneath_it() {
        let settings = Settings {
            skip_apps: vec!["ok.exe".to_string(), "tools\\a.exe".to_string()],
            ..Settings::default()
        };
        let problems = [
            rule_problem("skip-apps", Some(1), true),
            rule_problem("skip-patterns", Some(0), true),
            rule_problem("only-apps", None, true),
            rule_problem("file-rules", Some(0), false),
            rule_problem("app-formats", Some(0), true),
        ];
        let state = State {
            problems: &problems,
            ..State::default()
        };
        let list = sections(&settings, state, &english());
        let said = |id| item(&list, id).unwrap().problem.as_deref();
        let paused = "Recording is paused until you correct it.";
        assert_eq!(
            said("skip-apps").unwrap(),
            format!("tools\\a.exe: Give the whole path. {paused}")
        );
        assert_eq!(
            said("skip-patterns").unwrap(),
            format!("Give the whole path. {paused}")
        );
        // Nothing is paused, or the sentence of the rule says so itself.
        for id in ["only-apps", "file-rules", "app-formats"] {
            assert_eq!(said(id), Some("Give the whole path."), "{id}");
        }
        assert_eq!(said("skip-pages"), None);
        // What is wrong is told apart from what is good to know.
        assert_eq!(item(&list, "skip-apps").unwrap().held, None);
    }

    #[test]
    fn what_stops_everything_is_said_above_the_rows() {
        let of = |state| {
            let said = notice(state, &english());
            said.map(|n| (n.text, n.word, n.leads))
        };
        let problems = [
            rule_problem("file-rules", Some(0), false),
            rule_problem("skip-apps", Some(1), true),
        ];
        let plain = State::default();
        let rule = State {
            problems: &problems,
            ..plain
        };
        let unread = State {
            unread: true,
            ..rule
        };
        let paused = State {
            paused: true,
            ..unread
        };
        let others = Unsaved {
            others: true,
            ..Unsaved::default()
        };
        let unsaved = State {
            unsaved: others,
            ..plain
        };
        assert!(of(plain).is_none());
        let kept = State {
            unsaved: Unsaved {
                clips: true,
                ..Unsaved::default()
            },
            ..plain
        };
        let (text, _, _) = of(kept).unwrap();
        assert_eq!(text, english().say("settings.old-limits-stay", &[]));
        let quiet = State {
            problems: &problems[..1],
            ..plain
        };
        assert!(of(quiet).is_none());
        let by_rule = "Recording is paused because of \u{201c}Apps to leave out\u{201d}.";
        let change = ("Change".to_string(), Leads::Setting("skip-apps"));
        let want = Some((by_rule.to_string(), change.0, change.1));
        assert_eq!(of(rule), want);
        assert_eq!(of(unread), want);
        let (text, word, leads) = of(paused).unwrap();
        assert!(text.contains("could not be read whole"), "{text}");
        assert_eq!((word.as_str(), leads), ("Details", Leads::Status));
        let (text, _, leads) = of(State {
            unread: true,
            ..plain
        })
        .unwrap();
        assert!(text.starts_with("Some settings"), "{text}");
        assert_eq!(leads, Leads::Status);
        let (text, word, leads) = of(unsaved).unwrap();
        assert!(text.contains("could not be saved"), "{text}");
        assert_eq!((word.as_str(), leads), ("", Leads::Nowhere));
        // It does not hide behind the other one.
        let both = State {
            unsaved: others,
            ..rule
        };
        let (text, _, leads) = of(both).unwrap();
        assert!(text.starts_with(by_rule) && text.contains("could not be saved"));
        assert_eq!(leads, Leads::Setting("skip-apps"));
    }

    #[test]
    fn a_switch_shows_what_is_so_and_why() {
        let settings = Settings {
            autostart: true,
            win_v: true,
            encrypted_database: true,
            ..Settings::default()
        };
        let fault = |id, on, sentence: &str| Fault {
            id,
            on,
            sentence: sentence.to_string(),
        };
        let faults = [
            fault("autostart", Some(false), "Windows has turned it off."),
            fault("encrypted-database", Some(false), ""),
            fault("hotkey", None, "Another program has this hotkey."),
        ];
        let state = State {
            faults: &faults,
            ..State::default()
        };
        let list = sections(&settings, state, &english());
        let found = |id| item(&list, id).unwrap();
        assert!(found("autostart").widget == Widget::Switch(false));
        assert!(found("win-v").widget == Widget::Switch(true));
        let said = |id| found(id).problem.as_deref();
        assert_eq!(said("autostart"), Some("Windows has turned it off."));
        assert_eq!(said("hotkey"), Some("Another program has this hotkey."));
        assert_eq!(said("encrypted-database"), None);
        // The password comes first, so it leads to a screen and never turns by itself.
        for (state, want) in [(state, "off"), (State::default(), "on")] {
            let list = sections(&settings, state, &english());
            let there = Widget::Screen {
                id: "encryption",
                state: want.to_string(),
            };
            assert!(item(&list, "encrypted-database").unwrap().widget == there);
        }
    }

    #[test]
    fn a_backup_without_a_folder_says_that_there_is_none() {
        let said = |every, folder: &str| {
            let mut settings = Settings::default();
            settings.scheduled_backup.every = every;
            settings.scheduled_backup.folder = folder.to_string();
            item(&all(&settings), "scheduled-backup")
                .unwrap()
                .problem
                .is_some()
        };
        let whole = std::env::temp_dir();
        assert!(said(Every::Week, "") && said(Every::Day, "Backup"));
        assert!(!said(Every::Off, "") && !said(Every::Week, whole.to_str().unwrap()));
    }

    fn kind(name: &str, days: i64) -> New {
        part_of(name, New::Number(days))
    }

    fn by_hand(
        settings: &Settings,
        questions: &mut Vec<Question>,
        id: &str,
        new: New,
    ) -> Option<Settings> {
        change_or_ask(settings, questions, id, new, &english()).unwrap()
    }

    /// What is to be counted, without what it is about.
    fn wanted(settings: &Settings, questions: &mut Vec<Question>) -> Vec<Settings> {
        let wanted = to_count(settings, questions, &english()).into_iter();
        let with = |(ToCount::Clips(with) | ToCount::Backups(with))| with;
        wanted.map(with).collect()
    }

    /// Counts whatever is wanted and takes what comes of it, as the app does.
    fn count_all(
        settings: &mut Settings,
        questions: &mut Vec<Question>,
        lost: impl Fn(&Settings) -> Option<u64>,
    ) {
        loop {
            let wanted = wanted(settings, questions);
            if wanted.is_empty() {
                return;
            }
            for wanted in wanted {
                let lost = lost(&wanted);
                if let Some(taken) = counted(settings, questions, &wanted, lost, &english()) {
                    *settings = taken;
                }
            }
        }
    }

    /// The number in the field of a limit, and the question, yes and no beneath it.
    fn asked_about(
        settings: &Settings,
        questions: &[Question],
        (id, part): (&str, &str),
        lang: &Lang,
    ) -> Option<(u32, [String; 3])> {
        let state = State {
            questions,
            ..State::default()
        };
        let list = sections(settings, state, lang);
        let found = item(&list, id).unwrap();
        let number = match &found.widget {
            Widget::Number(number) => number,
            _ => match &found.fields.iter().find(|f| f.name == part).unwrap().part {
                Part::Number(number) => number,
                _ => panic!("no number"),
            },
        };
        let asks = number.asks.clone()?;
        Some((number.value, [asks.question, asks.delete, asks.keep]))
    }

    #[test]
    fn a_limit_that_would_delete_clips_asks_first() {
        let mut set = Settings {
            max_clips: Some(5000),
            max_age_days: Some(50),
            max_history_mb: Some(500),
            ..Settings::default()
        };
        set.kind_limits.image = Some(90);
        let mut own = set.clone();
        own.kind_limits.files = Some(90);
        own.kind_limits.other = Some(90);
        for (set, id, new) in [
            (&set, "max-clips", New::Number(5)),
            (&set, "max-age-days", New::Number(49)),
            (&set, "max-history-mb", New::Number(499)),
            (&set, "kind-limits", kind("image", 89)),
            // They went with all clips until now, and now go sooner. The images did not.
            (&set, "kind-limits", kind("files", 7)),
            (&set, "kind-limits", kind("other", 49)),
            // And these go with all clips from now on, which is sooner too.
            (&own, "kind-limits", kind("image", 0)),
            (&own, "kind-limits", kind("files", 0)),
            (&own, "kind-limits", kind("other", 0)),
            (&set, "scheduled-backup", kind("keep", 4)),
        ] {
            let name = format!("{id} {}", new.part());
            let mut questions = Vec::new();
            assert!(by_hand(set, &mut questions, id, new).is_none(), "{name}");
            let wanted = wanted(set, &mut questions).remove(0);
            for lost in [None, Some(1)] {
                let taken = counted(set, &mut questions, &wanted, lost, &english());
                assert!(taken.is_none() && questions.len() == 1, "{name}");
            }
            // Nothing would go, so nobody has to say yes.
            let taken = counted(set, &mut questions, &wanted, Some(0), &english());
            assert!(taken.unwrap() == wanted && wanted != *set, "{name}");
            assert!(questions.is_empty(), "{name}");
        }
        for (id, new) in [
            ("max-clips", New::Number(5001)),
            ("max-clips", New::Number(0)),
            ("max-age-days", New::Number(0)),
            ("max-history-mb", New::Number(501)),
            ("kind-limits", kind("image", 91)),
            ("kind-limits", kind("files", 51)),
            ("scheduled-backup", kind("keep", 6)),
            ("max-clip-mb", New::Number(1)),
            ("sync", New::Switch(true)),
        ] {
            let mut questions = Vec::new();
            let taken = by_hand(&set, &mut questions, id, new);
            assert!(taken.is_some() && questions.is_empty(), "{id}");
        }
        let none = Settings {
            max_clips: None,
            ..Settings::default()
        };
        let first = New::Number(10_000_000);
        assert!(by_hand(&none, &mut Vec::new(), "max-clips", first).is_none());
        let wrong = New::Number(-5);
        assert!(change_or_ask(&set, &mut Vec::new(), "max-clips", wrong, &english()).is_err());
    }

    #[test]
    fn a_question_shows_the_new_limit_and_names_the_old_one() {
        let settings = Settings {
            max_clips: Some(5000),
            max_age_days: Some(50),
            max_history_mb: Some(500),
            ..Settings::default()
        };
        let clips = ("max-clips", "");
        for (lang, (id, part), new, lost, want) in [
            (
                english(),
                clips,
                5,
                Some(4995),
                [
                    "4,995 clips would be deleted for good.",
                    "Delete them",
                    "Keep 5,000",
                ],
            ),
            (
                english(),
                ("max-age-days", ""),
                1,
                Some(1),
                [
                    "1 clip would be deleted for good.",
                    "Delete it",
                    "Keep 50 days",
                ],
            ),
            (
                english(),
                ("max-history-mb", ""),
                20,
                None,
                [
                    "Clips could be deleted for good.",
                    "Delete them",
                    "Keep 500 MB",
                ],
            ),
            (
                english(),
                ("kind-limits", "files"),
                7,
                Some(12),
                [
                    "12 clips would be deleted for good.",
                    "Delete them",
                    "Keep them",
                ],
            ),
            (
                english(),
                ("kind-limits", "files"),
                7,
                Some(1),
                ["1 clip would be deleted for good.", "Delete it", "Keep it"],
            ),
            (
                english(),
                ("scheduled-backup", "keep"),
                2,
                Some(3),
                ["3 older backups would be deleted.", "Delete them", "Keep 5"],
            ),
            (
                english(),
                ("scheduled-backup", "keep"),
                2,
                Some(1),
                ["1 older backup would be deleted.", "Delete it", "Keep 5"],
            ),
            (
                german(),
                ("scheduled-backup", "keep"),
                2,
                None,
                [
                    "Ältere Sicherungen könnten gelöscht werden.",
                    "Löschen",
                    "5 behalten",
                ],
            ),
            (
                german(),
                clips,
                5,
                Some(4995),
                [
                    "4.995 Clips würden endgültig gelöscht.",
                    "Löschen",
                    "5.000 behalten",
                ],
            ),
        ] {
            let mut now = settings.clone();
            let mut questions = Vec::new();
            let number = part_of(part, New::Number(new.into()));
            assert!(by_hand(&now, &mut questions, id, number).is_none());
            count_all(&mut now, &mut questions, |_| lost);
            let asks = asked_about(&now, &questions, (id, part), &lang);
            assert_eq!(asks, Some((new, want.map(str::to_string))));
        }
    }

    #[test]
    fn an_answer_ends_its_own_question_and_no_other() {
        let mut settings = Settings {
            max_clips: Some(5000),
            ..Settings::default()
        };
        let mut questions = Vec::new();
        for (id, new) in [
            ("max-clips", New::Number(500)),
            ("max-age-days", New::Number(30)),
            // It takes the place of the first one.
            ("max-clips", New::Number(5)),
            ("kind-limits", kind("image", 7)),
        ] {
            assert!(by_hand(&settings, &mut questions, id, new).is_none());
        }
        assert_eq!(questions.len(), 3);
        // Yes changes this limit and nothing that has changed since.
        settings.sync = true;
        let mut say = |settings: &Settings, id, part, delete| {
            let after = answer(settings, &mut questions, id, part, delete, &english());
            (after, questions.len())
        };
        let (after, left) = say(&settings, "max-clips", "", true);
        let after = after.unwrap();
        assert_eq!((after.max_clips, after.max_age_days), (Some(5), None));
        assert!(after.sync && left == 2);
        // Without a question there is nothing to say yes to.
        assert!(say(&after, "max-clips", "", true) == (None, 2));
        assert!(say(&after, "kind-limits", "files", true) == (None, 2));
        assert!(say(&after, "kind-limits", "image", false) == (None, 1));
        // A number that is taken ends the question about the one before.
        let taken = by_hand(&after, &mut questions, "max-age-days", New::Number(0));
        assert!(taken == Some(after) && questions.is_empty());
    }

    #[test]
    fn a_number_that_comes_too_late_is_dropped() {
        let mut settings = Settings {
            max_clips: Some(5000),
            ..Settings::default()
        };
        let mut questions = Vec::new();
        let ask = |settings: &Settings, questions: &mut Vec<Question>, clips| {
            let new = New::Number(clips);
            assert!(by_hand(settings, questions, "max-clips", new).is_none());
            let first = wanted(settings, questions).remove(0);
            // It is on its way, so nobody has to count it twice.
            assert!(wanted(settings, questions).is_empty());
            first
        };
        let said = |settings: &Settings, questions: &[Question]| {
            let asks = asked_about(settings, questions, ("max-clips", ""), &english());
            asks.map(|(value, [question, ..])| (value, question))
        };
        let uncounted = "Clips could be deleted for good.".to_string();
        let first = ask(&settings, &mut questions, 500);
        let second = ask(&settings, &mut questions, 5);
        let come = |settings: &Settings, questions: &mut Vec<Question>, wanted, lost| {
            counted(settings, questions, wanted, lost, &english()).is_none()
        };
        // About another value.
        for lost in [Some(4500), Some(0)] {
            assert!(come(&settings, &mut questions, &first, lost));
            assert_eq!(said(&settings, &questions), Some((5, uncounted.clone())));
        }
        assert!(come(&settings, &mut questions, &second, Some(4995)));
        let known = Some((5, "4,995 clips would be deleted for good.".to_string()));
        assert_eq!(said(&settings, &questions), known);
        // What has nothing to do with limits changes no number.
        settings.sync = true;
        assert!(wanted(&settings, &mut questions).is_empty());
        assert_eq!(said(&settings, &questions), known);

        // Counted with another limit beside it. It is not even shown until somebody counts again.
        settings.max_age_days = Some(90);
        assert_eq!(said(&settings, &questions), Some((5, uncounted.clone())));
        let third = wanted(&settings, &mut questions).remove(0);
        assert!(come(&settings, &mut questions, &second, Some(0)));
        assert_eq!(said(&settings, &questions), Some((5, uncounted.clone())));
        // Nobody can count while the history is locked, and that is no reason to ask for ever.
        assert!(come(&settings, &mut questions, &third, None));
        assert!(wanted(&settings, &mut questions).is_empty());

        // The question is gone.
        assert!(
            answer(
                &settings,
                &mut questions,
                "max-clips",
                "",
                false,
                &english()
            )
            .is_none()
        );
        assert!(come(&settings, &mut questions, &third, Some(0)));
        assert!(come(&settings, &mut questions, &third, Some(7)));
        assert!(questions.is_empty());
    }

    #[test]
    fn a_changed_history_is_counted_again_and_the_old_number_stays_until_then() {
        let mut settings = Settings::default();
        let mut questions = Vec::new();
        for (id, new) in [
            ("max-age-days", New::Number(30)),
            ("scheduled-backup", kind("keep", 2)),
        ] {
            assert!(by_hand(&settings, &mut questions, id, new).is_none());
        }
        count_all(&mut settings, &mut questions, |_| Some(1));
        let said = |questions: &[Question]| {
            [("max-age-days", ""), ("scheduled-backup", "keep")].map(|field| {
                let asks = asked_about(&Settings::default(), questions, field, &english());
                asks.map(|(_, [question, ..])| question).unwrap_or_default()
            })
        };
        let one = [
            "1 clip would be deleted for good.",
            "1 older backup would be deleted.",
        ];
        forget_counts(&mut questions);
        assert_eq!(said(&questions), one);
        let again = to_count(&settings, &mut questions, &english());
        let [ToCount::Clips(clips), ToCount::Backups(backups)] = &again[..] else {
            panic!("not one of each");
        };
        assert!(wanted(&settings, &mut questions).is_empty());
        assert_eq!(said(&questions), one);
        for (wanted, lost) in [(clips, 70), (backups, 3)] {
            assert!(counted(&settings, &mut questions, wanted, Some(lost), &english()).is_none());
        }
        let more = [
            "70 clips would be deleted for good.",
            "3 older backups would be deleted.",
        ];
        assert_eq!(said(&questions), more);
    }

    #[test]
    fn a_limit_that_was_set_elsewhere_ends_its_question() {
        type Set = fn(&mut Settings, u32);
        let limits: [(&str, &str, Set); 3] = [
            ("max-clips", "", |s, n| s.max_clips = Some(n)),
            ("kind-limits", "image", |s, n| s.kind_limits.image = Some(n)),
            ("scheduled-backup", "keep", |s, n| {
                s.scheduled_backup.keep = n
            }),
        ];
        for (id, part, set) in limits {
            // Looser than what was typed, the same, and stricter.
            for elsewhere in [60, 20, 10] {
                let mut settings = Settings::default();
                set(&mut settings, 50);
                let mut questions = Vec::new();
                let typed = part_of(part, New::Number(20));
                assert!(by_hand(&settings, &mut questions, id, typed).is_none());
                let late = wanted(&settings, &mut questions).remove(0);
                set(&mut settings, elsewhere);
                assert!(wanted(&settings, &mut questions).is_empty());
                assert!(questions.is_empty(), "{id} {elsewhere}");
                let taken = counted(&settings, &mut questions, &late, Some(0), &english());
                assert!(taken.is_none());
            }
        }
    }

    #[test]
    fn what_could_not_be_saved_is_said_as_it_is() {
        let old = Settings {
            max_clips: Some(5000),
            max_age_days: Some(50),
            ..Settings::default()
        };
        let said = |new: &Settings, others, lang: &Lang| {
            let mut kept = new.clone();
            let unsaved = Unsaved {
                others,
                ..keep_old_limits(&old, &mut kept)
            };
            (kept, unsaved.sentence(lang).unwrap())
        };
        let mut clips = old.clone();
        clips.max_clips = Some(5);
        let mut backups = old.clone();
        backups.scheduled_backup.keep = 1;
        for (new, lang, want) in [
            (
                &clips,
                english(),
                "The settings could not be saved, so the old limits stay and no clips are deleted.",
            ),
            (
                &clips,
                german(),
                "Die Einstellungen konnten nicht gespeichert werden. Deshalb bleiben die alten Grenzen, und es werden keine Clips gelöscht.",
            ),
            (
                &backups,
                english(),
                "The settings could not be saved, so the old number of backups stays and none are deleted.",
            ),
        ] {
            let (kept, sentence) = said(new, false, &lang);
            assert!(kept == old);
            assert_eq!(sentence, want);
        }
        clips.sync = true;
        let (kept, sentence) = said(&clips, true, &english());
        assert!(kept.sync && kept.max_clips == old.max_clips);
        assert_eq!(
            sentence,
            "The settings could not be saved, so the old limits stay and no clips are deleted. The other changes are lost when Hoardling quits."
        );
    }

    #[test]
    fn a_change_counts_every_open_question_again() {
        let about = |settings: &Settings, questions: &[Question], id: &str| {
            let asks = asked_about(settings, questions, (id, "image"), &english());
            asks.map(|(_, [question, ..])| question)
        };
        // 100 texts older than 30 days, and 300 images between 31 and 330 days old.
        let old = |settings: &Settings| {
            let age = settings.max_age_days.unwrap_or(u32::MAX);
            let days = settings.kind_limits.image.unwrap_or(age);
            let texts = if age <= 30 { 100 } else { 0 };
            Some(texts + u64::from(330 - days.clamp(30, 330)))
        };
        let mut settings = Settings::default();
        settings.kind_limits.image = Some(365);
        let mut questions = Vec::new();
        assert!(by_hand(&settings, &mut questions, "max-age-days", New::Number(30)).is_none());
        count_all(&mut settings, &mut questions, old);
        let texts = "100 clips would be deleted for good.";
        let said = about(&settings, &questions, "max-age-days");
        assert_eq!(said.as_deref(), Some(texts));
        // Without a limit for all clips this one is no stricter. The images go with the others now.
        settings = by_hand(&settings, &mut questions, "kind-limits", kind("image", 0)).unwrap();
        count_all(&mut settings, &mut questions, old);
        let all = "400 clips would be deleted for good.";
        let said = about(&settings, &questions, "max-age-days");
        assert_eq!(said.as_deref(), Some(all));

        // Two questions. After the yes to one, five clips are left, and the other deletes none of them.
        let left = |settings: &Settings| {
            let kept = settings.max_clips.unwrap_or(5000).min(5000);
            let young = settings.max_age_days.unwrap_or(5000).min(5000);
            Some(u64::from(kept - kept.min(young)))
        };
        let mut settings = Settings {
            max_clips: Some(5000),
            ..Settings::default()
        };
        assert!(by_hand(&settings, &mut questions, "max-age-days", New::Number(30)).is_none());
        assert!(by_hand(&settings, &mut questions, "max-clips", New::Number(5)).is_none());
        count_all(&mut settings, &mut questions, |_| Some(4970));
        assert_eq!((settings.max_age_days, questions.len()), (None, 2));
        settings = answer(&settings, &mut questions, "max-clips", "", true, &english()).unwrap();
        count_all(&mut settings, &mut questions, left);
        assert_eq!((settings.max_age_days, questions.len()), (Some(30), 0));

        // The images would have gone after 365 instead of 400 days. Nothing goes after 500, even if
        // nobody can count.
        let mut settings = Settings {
            max_age_days: Some(365),
            ..Settings::default()
        };
        settings.kind_limits.image = Some(400);
        assert!(by_hand(&settings, &mut questions, "kind-limits", kind("image", 0)).is_none());
        count_all(&mut settings, &mut questions, |_| None);
        assert_eq!(questions.len(), 1);
        settings = by_hand(&settings, &mut questions, "max-age-days", New::Number(500)).unwrap();
        count_all(&mut settings, &mut questions, |_| None);
        assert_eq!((settings.kind_limits.image, questions.len()), (None, 0));
    }

    #[test]
    fn an_entry_that_would_stop_recording_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let mut loaded = Settings::load(dir.path());
        loaded.settings.skip_apps = vec!["old.exe -x".to_string(), "ok.exe".to_string()];
        let mut why = |new: New| {
            let changed = changed_to(&loaded.settings, "skip-apps", new.clone()).unwrap();
            let before = std::mem::replace(&mut loaded.settings, changed);
            let problems = crate::rules_view::compile(&loaded, &english()).problems;
            let why = entry_problem(&problems, "skip-apps", &new, &loaded.settings);
            loaded.settings = before;
            why
        };
        let edited = |at, was: &str, text: &str| New::Edited {
            at,
            was: was.to_string(),
            text: text.to_string(),
        };
        // On every system.
        let never = "This never matches. Name only the program, with nothing after it.";
        for new in [
            New::Added("a.exe -x".to_string()),
            edited(1, "ok.exe", "a.exe -x"),
        ] {
            assert_eq!(why(new).as_deref(), Some(never));
        }
        // The old one is wrong as well, but that is no reason to refuse others.
        for new in [
            New::Added("a.exe".to_string()),
            New::Added(" ".to_string()),
            edited(1, "ok.exe", "a.exe"),
            edited(0, "old.exe -x", "old.exe"),
        ] {
            assert_eq!(why(new), None);
        }
    }

    #[test]
    fn a_hotkey_reads_as_its_keys_or_as_none() {
        let shown = |hotkey: &str| {
            let settings = Settings {
                hotkey: hotkey.to_string(),
                ..Settings::default()
            };
            match &item(&all(&settings), "hotkey").unwrap().widget {
                Widget::Key { keys, none } => (keys.clone(), none.clone()),
                _ => panic!("no key"),
            }
        };
        assert_eq!(shown("F9"), ("F9".to_string(), "no key".to_string()));
        assert_eq!(shown("").0, "");
    }

    #[test]
    fn blank_lines_in_a_list_are_dropped() {
        let typed = ["", " ", "word", "\t"].map(str::to_string).to_vec();
        for id in ["only-apps", "skip-apps"] {
            let after = changed_to(&Settings::default(), id, New::List(typed.clone())).unwrap();
            assert_eq!(shown_list(&all(&after), id), ["word"], "{id}");
        }
        let blank = New::List(vec![String::new(), " ".to_string()]);
        let after = changed_to(&Settings::default(), "only-apps", blank).unwrap();
        assert!(after.only_apps.is_empty());
    }

    #[test]
    fn a_value_out_of_range_in_the_file_shows_what_is_in_force() {
        let dir = tempfile::tempdir().unwrap();
        let file = "row_height = 99\nmax_clips = -5\n\n[scheduled_backup]\nkeep = 0\n";
        std::fs::write(dir.path().join("settings.toml"), file).unwrap();
        let list = all(&Settings::load(dir.path()).settings);
        for (id, want) in [("row-height", 1), ("max-clips", 0)] {
            assert_eq!(shown_number(&list, id).value, want, "{id}");
        }
        let parts = fields(&list, "scheduled-backup");
        let Part::Number(keep) = &parts.iter().find(|f| f.name == "keep").unwrap().part else {
            panic!("no number");
        };
        assert_eq!((keep.value, keep.min, keep.max), (100, 1, 100));
        assert!(keep.none.is_none());
    }

    #[test]
    fn what_has_its_own_screen_names_it() {
        let list = all(&Settings::default());
        for (id, screen) in [
            ("skip-patterns", "rules"),
            ("app-formats", "rules"),
            ("file-rules", "rules"),
            ("clean-replace", "rules"),
            ("text-chain", "chains"),
            ("active-group", "groups"),
            ("keys", "keys"),
            ("command-hotkeys", "keys"),
            ("app-keystrokes", "keys"),
            ("programs", "scripts"),
            ("encrypted-database", "encryption"),
            ("peer-send", "machines"),
            ("peer-receive", "machines"),
            ("sync-every-copy", "machines"),
        ] {
            let found = item(&list, id).unwrap();
            let there = matches!(&found.widget, Widget::Screen { id, .. } if *id == screen);
            assert!(there, "{id}");
            let refused = changed_to(&Settings::default(), id, New::Switch(true)).unwrap_err();
            assert!(refused.contains(&found.label), "{refused}");
        }
    }

    #[test]
    fn only_a_measured_cost_is_said() {
        let of = |cost| {
            let entry = help::Entry {
                cost,
                ..*help::entry("ocr").unwrap()
            };
            let entry = Box::leak(Box::new(entry));
            item_of(&Settings::default(), State::default(), entry, &german()).cost
        };
        assert_eq!(of(Cost::None), None);
        assert_eq!(of(Cost::NotMeasured), None);
        let measured = "Memory: 3 MB.";
        assert_eq!(of(Cost::Measured(measured)).as_deref(), Some(measured));
    }

    #[test]
    fn what_all_limits_spare_is_said_once_above_them() {
        let five = [
            "max-age-days",
            "kind-limits",
            "max-clips",
            "max-history-mb",
            "clear-on-quit",
        ];
        for lang in [Lang::new("en", &[]), german()] {
            let list = sections(&Settings::default(), State::default(), &lang);
            let spared = lang.say("note.spared", &[]);
            let groups = || list.iter().flat_map(|s| &s.groups);
            let notes: Vec<_> = groups().filter_map(|g| g.note.as_ref()).collect();
            assert_eq!(notes, [&spared]);
            assert_eq!(list[0].groups[0].note.as_ref(), Some(&spared));
            for item in groups().flat_map(|g| &g.items) {
                if five.contains(&item.entry.id) {
                    assert_eq!(format!("{} {spared}", item.shown), item.text);
                } else {
                    assert_eq!(item.shown, item.text);
                }
            }

            // It stays as long as one of the five is there, and is found by its words too.
            for id in five {
                let found = hits(&list, id);
                assert_eq!(found[0].groups[0].note.as_ref(), Some(&spared), "{id}");
            }
            let found = hits(&list, "max-clip-mb");
            assert!(found[0].groups[0].note.is_none());
            let found = hits(&list, &spared);
            assert!(five.iter().all(|id| item(&found, id).is_some()));
        }
    }

    #[test]
    fn a_text_that_ends_otherwise_stays_whole() {
        let mut group = all(&Settings::default())[0].groups[0].clone();
        for item in &mut group.items {
            item.shown = item.text.clone();
        }
        let before = group.items.clone();
        say_once(&mut group, "Something else.".to_string());
        assert!(group.note.is_none());
        assert!(group.items == before);
    }

    fn another(item: &Item) -> Option<New> {
        let number = |n: &Number| {
            let other = if n.value == n.min {
                n.max.min(n.min + 1)
            } else {
                n.min
            };
            New::Number(other.into())
        };
        let choice = |choices: &[Named], chosen: usize| {
            New::Text(choices[(chosen + 1) % choices.len()].name.to_string())
        };
        Some(match &item.widget {
            Widget::Switch(on) => New::Switch(!on),
            Widget::Number(n) => number(n),
            Widget::Choice { choices, .. } if choices.len() < 2 => return None,
            Widget::Choice { choices, chosen } => choice(choices, *chosen),
            Widget::Text { .. } if item.entry.id == "accent" => New::Text("teal".into()),
            Widget::Text { text, .. } => New::Text(format!("{text}x")),
            Widget::List { .. } => New::Added("x".to_string()),
            Widget::Table => another_part(item.fields.last()?),
            Widget::Key { .. } => New::Text("Ctrl+Alt+H".to_string()),
            Widget::Screen { .. } | Widget::Button { .. } => return None,
        })
    }

    fn another_part(field: &Field) -> New {
        let new = match &field.part {
            Part::Text { text, .. } => New::Text(format!("{text}x")),
            Part::Number(n) => New::Number(i64::from(n.value + 1)),
            Part::Choice { choices, chosen } => {
                New::Text(choices[(chosen + 1) % choices.len()].name.to_string())
            }
        };
        New::Part(field.name.clone(), Box::new(new))
    }

    #[test]
    fn every_setting_survives_a_change_a_save_and_a_load() {
        let dir = tempfile::tempdir().unwrap();
        let before = all(&Settings::default());
        let mut changed = 0;
        for found in items(&before) {
            if found.entry.id == "private-copies" {
                continue;
            }
            let Some(new) = another(found) else {
                continue;
            };
            let id = found.entry.id;
            let mut file = Settings::load(dir.path());
            file.settings = changed_to(&file.settings, id, new).unwrap();
            let want = item(&all(&file.settings), id).unwrap().clone();
            assert!(want != *found, "{id} did not change");
            file.save(dir.path()).unwrap();
            let back = all(&Settings::load(dir.path()).settings);
            assert!(*item(&back, id).unwrap() == want, "{id}");
            changed += 1;
        }
        assert!(changed > 40, "{changed}");
    }

    #[test]
    fn each_part_of_a_table_can_be_changed() {
        let list = all(&Settings::default());
        for id in ["outside-editor", "kind-limits", "scheduled-backup"] {
            let parts = fields(&list, id);
            for (at, field) in parts.iter().enumerate() {
                let new = another_part(field);
                let settings = changed_to(&Settings::default(), id, new).unwrap();
                let after = all(&settings);
                assert!(fields(&after, id)[at] != *field, "{id}.{}", field.name);
            }
        }
    }

    #[test]
    fn a_wrong_value_is_explained_with_the_label() {
        let settings = Settings::default();
        let text = |t: &str| New::Text(t.to_string());
        let part = |name: &str, new| New::Part(name.to_string(), Box::new(new));
        for (id, new, want) in [
            (
                "row-height",
                New::Number(11),
                "Row height must be a whole number from 1 to 10.",
            ),
            (
                "theme",
                text("purple"),
                "Light or dark must be one of system, light, dark.",
            ),
            (
                "scheduled-backup",
                part("keep", New::Number(101)),
                "Back up regularly: the number of backups to keep must be a whole number from 1 to 100.",
            ),
            (
                "private-copies",
                New::Switch(false),
                "Leave out private copies is always on.",
            ),
            (
                "kind-limits",
                part("imgae", New::Number(1)),
                "Limits by kind: imgae is not known.",
            ),
            (
                "paste",
                New::Switch(true),
                "there is no setting called paste",
            ),
            (
                "skip-apps",
                part("x", New::Number(1)),
                "Apps to leave out has no parts.",
            ),
        ] {
            assert_eq!(changed_to(&settings, id, new).unwrap_err(), want, "{id}");
        }
        let reason = crate::keymap::global_hotkey("Space").unwrap_err();
        assert_eq!(
            changed_to(&settings, "hotkey", text("Space")).unwrap_err(),
            format!("Hotkey for the window: {reason}.")
        );
    }

    #[test]
    fn search_looks_at_label_description_and_place() {
        let list = all(&Settings::default());
        let ids = |typed: &str| -> Vec<&'static str> {
            let found = hits(&list, typed);
            let mut groups = found.iter().flat_map(|s| &s.groups);
            assert!(groups.all(|g| !g.items.is_empty()), "{typed}");
            assert!(found.iter().all(|s| !s.groups.is_empty()), "{typed}");
            items(&found).map(|i| i.entry.id).collect()
        };
        assert_eq!(ids("").len(), items(&list).count());
        assert_eq!(ids("  ROW   height "), ["row-height"]);
        assert_eq!(ids("caret pointer"), ["open-at"]);
        assert!(ids("privacy").contains(&"hide-text"));
        assert!(ids("clean up copies").contains(&"clean-links"));
        assert_eq!(ids("dárk"), ids("dark"));
        assert!(ids("dark").contains(&"theme"));
        assert!(ids("theme").contains(&"theme"));
        for nothing in ["qqqq", "жжж", "שלום", "row qqqq"] {
            assert!(ids(nothing).is_empty(), "{nothing}");
        }
    }

    #[test]
    fn a_hit_says_where_it_belongs() {
        let list = all(&Settings::default());
        let found = hits(&list, "row height");
        let (section, group) = (&found[0], &found[0].groups[0]);
        assert_eq!(
            place(section, group, &english()),
            "Appearance \u{203a} list and preview"
        );
    }

    fn label(id: &str) -> &'static str {
        help::entry(id).unwrap().label
    }

    #[test]
    fn a_held_back_setting_says_why() {
        let held = |settings: &Settings, state, id| {
            let list = sections(settings, state, &english());
            item(&list, id).unwrap().held.clone()
        };
        let plain = Settings::default();
        let on = Settings {
            scripts: true,
            outside_programs: true,
            ..Settings::default()
        };
        let normal = State::default();
        let never_asks = State {
            elevated: true,
            ..normal
        };
        let admin = State {
            lends_rights: true,
            ..never_asks
        };
        let mac = State {
            macos: true,
            ..normal
        };
        // Its description says why.
        assert_eq!(held(&plain, normal, "private-copies"), None);
        assert_eq!(held(&on, normal, "command-line"), None);
        assert!(
            held(&on, admin, "command-line")
                .unwrap()
                .contains("administrator")
        );
        for id in ["outside-programs", "programs", "outside-editor"] {
            assert_eq!(held(&on, normal, id), None, "{id}");
            let note = held(&on, admin, id).unwrap();
            assert!(note.contains(label("edit-outside")), "{note}");
        }
        for id in ["scheduled-backup", "scripts", "app-keystrokes"] {
            assert_eq!(held(&on, normal, id), None, "{id}");
            assert!(held(&on, admin, id).unwrap().contains("administrator"));
        }
        let sync = Settings {
            sync: true,
            ..Settings::default()
        };
        for id in ["sync", "peer-send", "peer-receive", "never-send-apps"] {
            assert_eq!(held(&sync, normal, id), None, "{id}");
            assert!(held(&sync, admin, id).unwrap().contains("administrator"));
            assert_eq!(held(&sync, never_asks, id), None, "{id}");
        }
        assert_eq!(held(&on, never_asks, "scheduled-backup"), None);
        assert!(held(&on, never_asks, "command-line").is_some());
        let scripts_only = Settings {
            scripts: true,
            ..Settings::default()
        };
        let programs_only = Settings {
            outside_programs: true,
            ..Settings::default()
        };
        for (settings, id, off) in [
            (&plain, "outside-programs", "scripts"),
            (&plain, "programs", "scripts"),
            (&programs_only, "programs", "scripts"),
            (&scripts_only, "programs", "outside-programs"),
            (&plain, "peer-send", "sync"),
            (&plain, "peer-receive", "sync"),
            (&plain, "sync-every-copy", "sync"),
            (&plain, "never-send-apps", "sync"),
        ] {
            let note = held(settings, normal, id).unwrap();
            assert!(note.contains(label(off)), "{id}: {note}");
        }
        let syncing = Settings {
            sync: true,
            ..Settings::default()
        };
        for id in [
            "peer-send",
            "peer-receive",
            "sync-every-copy",
            "never-send-apps",
        ] {
            assert_eq!(held(&syncing, normal, id), None, "{id}");
        }
        let note = held(&plain, normal, "clean-clipboard").unwrap();
        for off in [
            "clean-links",
            "clean-empty-lines",
            "clean-line-ends",
            "clean-replace",
        ] {
            assert!(note.contains(label(off)), "{note}");
        }
        for settings in [
            Settings {
                clean_links: true,
                ..Settings::default()
            },
            Settings {
                clean_empty_lines: true,
                ..Settings::default()
            },
            Settings {
                clean_line_ends: true,
                ..Settings::default()
            },
            Settings {
                clean_replace: vec![CleanReplace::default()],
                ..Settings::default()
            },
        ] {
            assert_eq!(held(&settings, normal, "clean-clipboard"), None);
        }
        for id in ["win-v", "elevated-mode"] {
            assert_eq!(held(&plain, normal, id), None);
            assert_eq!(held(&plain, mac, id).as_deref(), Some("Windows only."));
        }
        let locked = |state| -> Vec<&str> {
            let list = sections(&plain, state, &english());
            let locked = items(&list).filter(|i| i.locked);
            locked.map(|i| i.entry.id).collect()
        };
        assert_eq!(locked(normal), ["private-copies"]);
        assert_eq!(locked(mac), ["private-copies", "elevated-mode", "win-v"]);
        assert_eq!(held(&plain, admin, "ocr"), None);
    }

    #[test]
    fn everything_shown_is_in_the_chosen_language() {
        let lang = german();
        let list = sections(&Settings::default(), State::default(), &lang);
        let plain = all(&Settings::default());
        for (section, english) in list.iter().zip(&plain) {
            for (group, english) in section.groups.iter().zip(&english.groups) {
                assert!(group.label != english.label, "{}", group.label);
            }
        }
        assert_eq!(list[1].label, "Datenschutz");
        for found in items(&list) {
            assert_eq!(found.label, lang.label(found.entry));
            assert_eq!(found.text, lang.text(found.entry));
        }
        let open_at = &item(&list, "open-at").unwrap().widget;
        let Widget::Choice { choices, .. } = open_at else {
            panic!("no choice");
        };
        assert_eq!(names(choices), ["caret", "pointer", "centre", "last"]);
        assert_eq!(choices[0].label, "Neben der Einfügemarke");
        let backup = fields(&list, "scheduled-backup");
        let labels: Vec<_> = backup.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(labels, ["Wie oft", "Ordner", "Anzahl Sicherungen"]);
        let Part::Choice { choices, .. } = &backup[0].part else {
            panic!("no choice");
        };
        assert_eq!(choices[1].label, "Täglich");
    }

    #[test]
    fn every_choice_part_and_note_has_a_text() {
        let mut keys = Vec::new();
        let mut choices = |id: &str, names: &[&str]| {
            let found = names.iter().map(|name| format!("choice.{id}.{name}"));
            keys.extend(found);
        };
        for entry in help::ALL {
            if let Control::Choice(names) = entry.control {
                choices(entry.id, names);
            }
        }
        choices("language", &["system"]);
        let list = all(&Settings::default());
        for found in items(&list) {
            for field in &found.fields {
                keys.push(format!("part.{}", field.name));
                if let Some(names) = settings::part_choices(&field.name) {
                    keys.extend(names.iter().map(|n| format!("choice.{}.{n}", field.name)));
                }
            }
        }
        for (id, groups) in LAYOUT {
            keys.push(format!("settings.section.{id}"));
            keys.extend(groups.iter().map(|(id, _)| format!("settings.group.{id}")));
        }
        // German words that are the same as the English ones.
        let same = ["part.text", "settings.section.system", "settings.place"];
        // The others are written out in full above the tests, so none can be left out here.
        let code = include_str!("settings_view.rs");
        let code = code.split("#[cfg(test)]").next().unwrap();
        for of in ["note", "settings", "unit", "choice"] {
            let start = format!("\"{of}.");
            let found = code.split(&start).skip(1);
            let found = found.map(|rest| rest.split('"').next().unwrap());
            let whole = found.filter(|rest| !rest.contains('{'));
            keys.extend(whole.map(|rest| format!("{of}.{rest}")));
        }
        assert!(keys.iter().filter(|k| k.starts_with("note.")).count() > 10);
        for key in &keys {
            // The count is in the plural forms.
            if english().say(key, &[]) == *key {
                let count = |lang: &Lang| lang.count(key, 2, &[]);
                assert!(count(&english()) != *key, "no English for say.{key}");
                assert!(count(&german()) != *key, "no German for say.{key}");
                continue;
            }
            let translated = german().say(key, &[]) != english().say(key, &[]);
            assert!(
                translated || same.contains(&key.as_str()),
                "no German for say.{key}"
            );
        }
    }

    #[test]
    fn a_note_names_settings_as_the_screen_does() {
        // The status screen says the same as two of the notes.
        let said = |key| english().say(key, &[]);
        assert_eq!(said("note.admin-backup"), startup::NO_SCHEDULED_BACKUP);
        assert_eq!(said("note.admin-scripts"), startup::NO_PASTE_SCRIPTS);
        for lang in [english(), german()] {
            for (key, ids) in [
                ("note.admin-programs", &["edit-outside"][..]),
                ("note.scripts-off", &["scripts"]),
                ("note.programs-off", &["outside-programs"]),
                ("note.sync-off", &["sync"]),
                (
                    "note.nothing-cleans",
                    &[
                        "clean-links",
                        "clean-empty-lines",
                        "clean-line-ends",
                        "clean-replace",
                    ],
                ),
            ] {
                let note = lang.say(key, &[]);
                for id in ids {
                    let label = lang.label(help::entry(id).unwrap());
                    assert!(note.contains(label), "{key}: {note}");
                }
            }
        }
    }

    #[test]
    fn the_language_is_picked_by_its_own_name() {
        for (written, chosen) in [("system", 0), ("en", 1), ("de", 2), ("de-AT", 2), ("xx", 1)] {
            let settings = Settings {
                language: written.to_string(),
                ..Settings::default()
            };
            let list = all(&settings);
            let Widget::Choice {
                choices,
                chosen: at,
            } = &item(&list, "language").unwrap().widget
            else {
                panic!("no choice");
            };
            assert_eq!(*at, chosen, "{written}");
            assert_eq!(names(choices), ["system", "en", "de"]);
            let labels: Vec<_> = choices.iter().map(|c| c.label.as_str()).collect();
            assert_eq!(labels, ["System language", "English", "Deutsch"]);
        }
    }

    #[test]
    fn an_unknown_language_stays_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.toml"), "language = \"xx\"\n").unwrap();
        let mut file = Settings::load(dir.path());
        all(&file.settings);
        file.settings = changed_to(&file.settings, "stay-open", New::Switch(true)).unwrap();
        file.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()).settings.language, "xx");
    }

    #[test]
    fn hotkey_sentences_are_said_in_the_chosen_language() {
        let shown = "A".to_string();
        for why in [
            Refused::NotACombination,
            Refused::NotAHotkeyKey,
            Refused::NumberPadEnter,
            Refused::Needed { shown },
        ] {
            assert_eq!(hotkey_refusal(&why, &english()), why.to_string());
            assert!(hotkey_refusal(&why, &german()) != why.to_string());
        }
        for warning in [
            Warning::Copies,
            Warning::AltGr,
            Warning::Shortcut,
            Warning::Field,
        ] {
            assert_eq!(hotkey_warning(warning, &english()), warning.sentence());
            assert!(hotkey_warning(warning, &german()) != warning.sentence());
        }
        let space = New::Text("Space".to_string());
        let refused = change(&Settings::default(), "hotkey", space, &german()).unwrap_err();
        assert!(
            refused.starts_with("Tastenkürzel für das Fenster: "),
            "{refused}"
        );
        assert!(
            refused.contains("wird in anderen Apps gebraucht"),
            "{refused}"
        );
    }

    #[test]
    fn search_finds_translated_words_and_ids() {
        let list = sections(&Settings::default(), State::default(), &german());
        let ids = |typed: &str| -> Vec<&'static str> {
            let found = hits(&list, typed);
            items(&found).map(|i| i.entry.id).collect()
        };
        assert_eq!(ids("zeilenhöhe"), ["row-height"]);
        assert_eq!(ids("zeilenhohe"), ["row-height"]);
        assert_eq!(ids("row-height"), ["row-height"]);
        assert!(ids("einfügemarke").contains(&"open-at"));
        assert!(ids("datenschutz").contains(&"hide-text"));
        assert!(ids("caret").is_empty());
    }

    #[test]
    fn a_wrong_value_is_explained_with_the_translated_label() {
        let settings = Settings::default();
        let refused = |id, new| change(&settings, id, new, &german()).unwrap_err();
        let part = |name: &str, n| New::Part(name.to_string(), Box::new(New::Number(n)));
        for (id, new, want) in [
            (
                "row-height",
                New::Number(11),
                "Zeilenhöhe: Bitte eine ganze Zahl von 1 bis 10 eingeben.",
            ),
            (
                "max-clips",
                New::Number(-1),
                "Anzahl der Clips: Bitte eine ganze Zahl von 1 bis 2147483647 eingeben, oder 0 für keine Grenze.",
            ),
            (
                "kind-limits",
                part("image", -1),
                "Grenzen nach Art: Bitte eine ganze Zahl von 1 bis 2147483647 eingeben, oder 0, damit „Verlauf aufbewahren“ gilt.",
            ),
            (
                "scheduled-backup",
                part("keep", 101),
                "Regelmäßig sichern: Die Anzahl der Sicherungen muss zwischen 1 und 100 liegen.",
            ),
        ] {
            assert_eq!(refused(id, new), want, "{id}");
        }
        assert!(change(&settings, "max-clips", New::Number(0), &german()).is_ok());
        assert_eq!(
            refused("keys", New::Switch(true)),
            "Tasten im Fenster: Das wird in einer eigenen Ansicht geändert."
        );
        let part = New::Part("x".to_string(), Box::new(New::Number(1)));
        assert_eq!(
            refused("skip-apps", part),
            "Ausgeschlossene Apps hat keine Teile."
        );
    }
}

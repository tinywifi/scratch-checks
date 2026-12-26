use crate::help;
use crate::keymap::{self, Bar, GlobalHotkey, Keymap, Warning, global_hotkey};
use crate::lang::Lang;
use crate::settings::Settings;
use crate::settings_view;
use hoardling_core::ClipId;
use hoardling_sys::{Error, HotkeyProblem, keyboard};

/// What a hotkey does. Copy buffers are commands, as in `buffer-copy:2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Window,
    Command(String),
    Clip(ClipId),
    Group(i64),
}

/// The part of the system that holds hotkeys.
pub trait System {
    fn set_hotkey(&self, id: u32, keys: &str) -> Result<(), Error>;
    fn clear_hotkey(&self, id: u32) -> Result<(), Error>;
}

/// A row that can have a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    Hotkey(Target),
    /// A key of the window, by command id.
    Window(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub target: Target,
    pub why: Refusal,
}

/// Why a key was not taken or does not work. `keys` is what a person reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// It can be no hotkey at all.
    Key(keymap::Refused),
    Media,
    NumberPadEnter,
    Unsupported,
    Typing {
        keys: String,
    },
    /// A key that moves or removes in a text field.
    Editing {
        keys: String,
    },
    EnterOnly {
        keys: String,
    },
    /// Hoardling has it already.
    Used {
        keys: String,
        holder: Target,
    },
    Twice {
        target: Target,
    },
    OtherProgram {
        keys: String,
    },
    Reserved {
        keys: String,
    },
    NotAKey {
        keys: String,
    },
    System {
        keys: String,
    },
    StillHeld {
        keys: String,
    },
    Lost {
        new: String,
        old: String,
    },
    NotReleased {
        keys: String,
    },
}

impl Refusal {
    /// The sentence that offers to take the keys over, if Hoardling itself has them. `title`
    /// gives the title of a clip or the name of a group.
    pub fn offer(&self, lang: &Lang, title: &dyn Fn(&Target) -> Option<String>) -> Option<String> {
        let Refusal::Used { keys, holder: has } = self else {
            return None;
        };
        let holder = holder_name(has, lang, title);
        Some(lang.say(
            "keys.refused.used-replace",
            &[("keys", &localized(keys, lang)), ("holder", &holder)],
        ))
    }

    pub fn sentence(&self, lang: &Lang) -> String {
        self.sentence_with(lang, &|_| None)
    }

    pub fn sentence_with(&self, lang: &Lang, title: &dyn Fn(&Target) -> Option<String>) -> String {
        let say = |key: &str, keys: &str| lang.say(key, &[("keys", &localized(keys, lang))]);
        match self {
            // Those of `Refused` come without a full stop.
            Refusal::Key(why) => format!("{}.", settings_view::hotkey_refusal(why, lang)),
            Refusal::Media => lang.say("keys.refused.media", &[]),
            Refusal::NumberPadEnter => lang.say("keys.refused.number-pad-enter", &[]),
            Refusal::Unsupported => lang.say("keys.refused.unsupported", &[]),
            Refusal::Typing { keys } => say("keys.refused.typing", keys),
            Refusal::Editing { keys } => say("keys.refused.editing", keys),
            Refusal::EnterOnly { keys } => say("keys.refused.enter", keys),
            Refusal::Used { keys, holder: has } => lang.say(
                "keys.refused.used",
                &[
                    ("keys", &localized(keys, lang)),
                    ("holder", &holder_name(has, lang, title)),
                ],
            ),
            Refusal::Twice { target } => {
                let holder = holder_name(target, lang, title);
                lang.say("keys.refused.twice", &[("holder", &holder)])
            }
            Refusal::OtherProgram { keys } => say("keys.refused.program", keys),
            Refusal::Reserved { keys } => say("keys.refused.reserved", keys),
            Refusal::NotAKey { keys } => say("keys.refused.not-a-key", keys),
            Refusal::System { keys } => say("keys.refused.system", keys),
            Refusal::StillHeld { keys } => say("keys.refused.still-held", keys),
            Refusal::Lost { new, old } => {
                let (new, old) = (localized(new, lang), localized(old, lang));
                lang.say("keys.refused.lost", &[("new", &new), ("old", &old)])
            }
            Refusal::NotReleased { keys } => say("keys.refused.not-released", keys),
        }
    }
}

/// The name of a command as a person reads it, also of one such as `buffer-copy:2`.
pub fn command_name(id: &str, lang: &Lang) -> Option<String> {
    let (command, which) = id.split_once(':').unwrap_or((id, ""));
    let label = lang.label(help::entry(command)?);
    Some(if which.is_empty() {
        label.to_string()
    } else {
        label
            .replace("1, 2 or 3", which)
            .replace("1, 2 oder 3", which)
    })
}

struct Entry {
    target: Target,
    id: u32,
    keys: String,
    /// Why the system does not hold the key.
    problem: Option<Refusal>,
}

/// Every global hotkey of Hoardling. Use it on the thread that owns the shell.
#[derive(Default)]
pub struct Hotkeys {
    names: Names,
    entries: Vec<Entry>,
    last_id: u32,
    /// An app is in front that gets the keys itself.
    off: bool,
    /// What the last `fill` could not use.
    rejected: Vec<Problem>,
    /// Keys that the system still holds for us although neither side can release them now.
    stuck: Vec<String>,
}

type Printed = dyn Fn(&str) -> Option<char>;

#[derive(Default)]
struct Names(Option<Box<Printed>>);

impl Names {
    fn of(&self, keys: &str) -> String {
        name(keys, |key| self.0.as_ref().and_then(|printed| printed(key)))
    }
}

// The ids below this are left to hotkeys that are not in the table.
const FIRST_ID: u32 = 100;
const WINDOW_ID: u32 = 1;

impl Hotkeys {
    /// `printed` is asked as in [`name`], so that sentences call a key what is printed on it.
    pub fn new(printed: impl Fn(&str) -> Option<char> + 'static) -> Hotkeys {
        Hotkeys {
            names: Names(Some(Box::new(printed))),
            ..Hotkeys::default()
        }
    }

    /// Makes the table match `wanted`, which comes from [`wanted`]. An earlier entry wins a key.
    /// Call it again after any change, and after waking to try the refused keys once more.
    pub fn fill(&mut self, system: &dyn System, wanted: &[(Target, String)]) -> Vec<Problem> {
        let mut plan: Vec<(Target, String)> = Vec::new();
        let mut problems = Vec::new();
        for (target, text) in wanted {
            let why = if plan.iter().any(|(planned, _)| planned == target) {
                Refusal::Twice {
                    target: target.clone(),
                }
            } else {
                match global_hotkey(text) {
                    Err(why) => Refusal::Key(why),
                    Ok(hotkey) => match plan.iter().find(|(_, keys)| *keys == hotkey.chord) {
                        Some((holder, _)) => Refusal::Used {
                            keys: self.names.of(&hotkey.chord),
                            holder: holder.clone(),
                        },
                        None => {
                            plan.push((target.clone(), hotkey.chord));
                            continue;
                        }
                    },
                }
            };
            problems.push(Problem {
                target: target.clone(),
                why,
            });
        }

        // A target with a rejected text keeps the key it has.
        let gone: Vec<Target> = self
            .entries
            .iter()
            .filter(|entry| !plan.iter().any(|(target, _)| *target == entry.target))
            .filter(|entry| !problems.iter().any(|p| p.target == entry.target))
            .map(|entry| entry.target.clone())
            .collect();
        for target in gone {
            problems.extend(self.remove(system, &target));
        }
        self.rejected = problems.clone();
        // Keys that move from one entry to another have to be free first.
        for entry in &mut self.entries {
            let moves = plan
                .iter()
                .any(|(target, keys)| *target != entry.target && *keys == entry.keys);
            if moves {
                if !self.off {
                    problems.extend(release(system, &self.names, &mut self.stuck, entry));
                }
                entry.keys.clear();
            }
        }

        for (target, keys) in plan {
            let entry = self.entry(&target);
            if entry.is_some_and(|e| e.keys == keys && e.problem.is_none()) {
                continue;
            }
            let has_old = entry.is_some_and(|e| !e.keys.is_empty() && e.problem.is_none());
            if let Err(why) = self.change(system, &target, &keys) {
                if !has_old {
                    let id = self.id(&target);
                    // The shell would bring the replaced keys back with `register_again`.
                    if self.entry(&target).is_some_and(|e| e.keys != keys) {
                        let _ = system.clear_hotkey(id);
                    }
                    self.store(id, target.clone(), keys, Some(why.clone()));
                }
                problems.push(Problem { target, why });
            }
        }
        // One that gave its key away and got no other.
        self.entries.retain(|entry| !entry.keys.is_empty());
        problems
    }

    /// Sets one hotkey that a person chose. After a refusal the old one goes on working.
    pub fn set(
        &mut self,
        system: &dyn System,
        target: Target,
        text: &str,
    ) -> Result<GlobalHotkey, Refusal> {
        let hotkey = global_hotkey(text).map_err(Refusal::Key)?;
        let holder = self
            .entries
            .iter()
            .find(|entry| entry.keys == hotkey.chord && entry.target != target);
        if let Some(holder) = holder {
            return Err(Refusal::Used {
                keys: self.names.of(&hotkey.chord),
                holder: holder.target.clone(),
            });
        }
        self.change(system, &target, &hotkey.chord)?;
        self.rejected.retain(|p| p.target != target);
        Ok(hotkey)
    }

    /// Gives the keys to a row. If other rows of Hoardling have them, hotkeys or keys of the
    /// window, they are refused, or with `replace` taken from those rows. All rows change or none
    /// does. Returns the rows that lost the keys, so that the caller can save them too.
    pub fn assign(
        &mut self,
        system: &dyn System,
        keymap: &mut Keymap,
        slot: &Slot,
        text: &str,
        replace: bool,
    ) -> Result<Vec<Slot>, Refusal> {
        let chord = match slot {
            Slot::Hotkey(_) => global_hotkey(text).map_err(Refusal::Key)?.chord,
            Slot::Window(id) => {
                let keys = || text.to_string();
                let chord =
                    keymap::normalize(text).ok_or_else(|| Refusal::NotAKey { keys: keys() })?;
                match keymap::bar(id, &chord) {
                    Some(Bar::Typing) => return Err(Refusal::Typing { keys: keys() }),
                    Some(Bar::Editing) => return Err(Refusal::Editing { keys: keys() }),
                    Some(Bar::Enter) => return Err(Refusal::EnterOnly { keys: keys() }),
                    Some(Bar::Reserved) => return Err(Refusal::Reserved { keys: keys() }),
                    None => chord,
                }
            }
        };
        let hotkey = global_hotkey(&chord).ok().and_then(|hotkey| {
            let mut entries = self.entries.iter();
            let found =
                entries.find(|e| e.keys == hotkey.chord && *slot != Slot::Hotkey(e.target.clone()));
            found.map(|e| e.target.clone())
        });
        let mut next = keymap.clone();
        let mut lost: Vec<Slot> = hotkey.iter().cloned().map(Slot::Hotkey).collect();
        let window = match slot {
            Slot::Window(id) => next.take_over(id, &chord).map_err(|_| Refusal::NotAKey {
                keys: chord.clone(),
            })?,
            Slot::Hotkey(_) => {
                let mut taken = Vec::new();
                while let Some(id) = next.command(&chord).map(str::to_string) {
                    next.bind(&id, None).map_err(|_| Refusal::NotAKey {
                        keys: chord.clone(),
                    })?;
                    taken.push(id);
                }
                taken
            }
        };
        let holder = hotkey
            .clone()
            .or_else(|| window.first().cloned().map(Target::Command));
        if let Some(holder) = holder
            && !replace
        {
            let keys = match slot {
                // They go by the sign and not by the place there.
                Slot::Window(_) if cfg!(target_os = "macos") => name(&chord, |_| None),
                _ => self.names.of(&chord),
            };
            return Err(Refusal::Used { keys, holder });
        }
        lost.extend(window.into_iter().map(Slot::Window));

        // The holder gives the keys up first, or the system would not hand them out.
        let mut held = None;
        if let Some(target) = &hotkey
            && let Some(at) = self.entries.iter().position(|e| e.target == *target)
        {
            let entry = &mut self.entries[at];
            if !self.off
                && let Some(failed) = release(system, &self.names, &mut self.stuck, entry)
            {
                entry.problem = Some(failed.why.clone());
                return Err(failed.why);
            }
            held = Some((at, self.entries.remove(at)));
        }
        if let Slot::Hotkey(target) = slot {
            if let Err(why) = self.change(system, target, &chord) {
                if let Some((at, mut entry)) = held {
                    if !self.off && entry.problem.is_none() {
                        let back = system.set_hotkey(entry.id, &entry.keys);
                        entry.problem = back
                            .err()
                            .map(|e| refused_by_system(self.names.of(&entry.keys), &e));
                    }
                    self.entries.insert(at, entry);
                }
                return Err(why);
            }
            self.rejected.retain(|p| p.target != *target);
        }
        if let Some(target) = &hotkey {
            self.rejected.retain(|p| p.target != *target);
        }
        *keymap = next;
        Ok(lost)
    }

    pub fn remove(&mut self, system: &dyn System, target: &Target) -> Option<Problem> {
        self.rejected.retain(|p| p.target != *target);
        let at = self.entries.iter().position(|e| e.target == *target)?;
        let entry = self.entries.remove(at);
        // Also one with a problem: the shell may still keep it to try again.
        if self.off {
            return None;
        }
        release(system, &self.names, &mut self.stuck, &entry)
    }

    /// `on_list` says whether the app now in front is one of `hotkeys-off-in`. Returns the hotkeys
    /// that could not be released or taken back.
    pub fn app_in_front(&mut self, system: &dyn System, on_list: bool) -> Vec<Problem> {
        if on_list == self.off {
            return Vec::new();
        }
        self.off = on_list;
        let mut problems = Vec::new();
        for entry in &mut self.entries {
            if on_list {
                problems.extend(release(system, &self.names, &mut self.stuck, entry));
            } else {
                let taken = take(
                    system,
                    &self.names,
                    &mut self.stuck,
                    entry.id,
                    None,
                    &entry.keys,
                );
                entry.problem = taken.err().map(|(why, _)| why);
                problems.extend(entry.problem());
            }
        }
        problems
    }

    /// For each hotkey that `Shell::register_again` did not get back.
    pub fn refused(&mut self, id: u32, error: &Error) -> Option<Problem> {
        let entry = self.entries.iter_mut().find(|e| e.id == id)?;
        entry.problem = Some(refused_by_system(self.names.of(&entry.keys), error));
        entry.problem()
    }

    /// What an `Event::Hotkey` stands for.
    pub fn target(&self, id: u32) -> Option<&Target> {
        let entry = self.entries.iter().find(|e| e.id == id);
        entry.map(|e| &e.target)
    }

    /// Which hotkey has the keys of this chord.
    pub fn holder(&self, chord: &str) -> Option<&Target> {
        let chord = global_hotkey(chord).ok()?.chord;
        let found = self.entries.iter().find(|e| e.keys == chord);
        found.map(|e| &e.target)
    }

    pub fn keys(&self, target: &Target) -> Option<&str> {
        self.entry(target).map(|e| e.keys.as_str())
    }

    /// The hotkeys that do not work, for the status.
    pub fn problems(&self) -> Vec<Problem> {
        let refused = self.entries.iter().filter_map(Entry::problem);
        refused.chain(self.rejected.iter().cloned()).collect()
    }

    fn entry(&self, target: &Target) -> Option<&Entry> {
        self.entries.iter().find(|e| e.target == *target)
    }

    fn id(&mut self, target: &Target) -> u32 {
        if let Some(entry) = self.entry(target) {
            entry.id
        } else if *target == Target::Window {
            WINDOW_ID
        } else {
            self.last_id = self.last_id.max(FIRST_ID - 1) + 1;
            self.last_id
        }
    }

    fn change(&mut self, system: &dyn System, target: &Target, keys: &str) -> Result<(), Refusal> {
        let id = self.id(target);
        if !self.off {
            let old = self
                .entry(target)
                .filter(|e| e.problem.is_none() && !e.keys.is_empty());
            let old = old.map(|e| e.keys.clone());
            let taken = take(
                system,
                &self.names,
                &mut self.stuck,
                id,
                old.as_deref(),
                keys,
            );
            if let Err((why, lost)) = taken {
                if lost && let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
                    entry.problem = Some(why.clone());
                }
                return Err(why);
            }
        }
        self.store(id, target.clone(), keys.to_string(), None);
        Ok(())
    }

    fn store(&mut self, id: u32, target: Target, keys: String, problem: Option<Refusal>) {
        let entry = Entry {
            target,
            id,
            keys,
            problem,
        };
        match self.entries.iter_mut().find(|e| e.id == id) {
            Some(old) => *old = entry,
            None => self.entries.push(entry),
        }
    }
}

impl Entry {
    fn problem(&self) -> Option<Problem> {
        self.problem.clone().map(|why| Problem {
            target: self.target.clone(),
            why,
        })
    }
}

/// Why the system refused, and whether the old keys stopped working with it.
fn take(
    system: &dyn System,
    names: &Names,
    stuck: &mut Vec<String>,
    id: u32,
    old: Option<&str>,
    new: &str,
) -> Result<(), (Refusal, bool)> {
    let result = system.set_hotkey(id, new).map_err(|error| {
        let taken = matches!(error, Error::Hotkey(_, HotkeyProblem::Taken));
        if taken && stuck.iter().any(|keys| keys == new) {
            let keys = names.of(new);
            return (Refusal::StillHeld { keys }, old == Some(new));
        }
        // The shell gives the same keys up before it asks for them again.
        if old == Some(new) {
            return (refused_by_system(names.of(new), &error), true);
        }
        // After this error the new keys can be in place all the same, so go back for certain.
        if matches!(error, Error::Os(_)) {
            match old {
                Some(old) if system.set_hotkey(id, old).is_err() => {
                    // The system kept the old keys and no longer tells us about them.
                    stuck.push(old.to_string());
                    if system.clear_hotkey(id).is_err() {
                        stuck.push(new.to_string());
                    }
                    let lost = Refusal::Lost {
                        new: names.of(new),
                        old: names.of(old),
                    };
                    return (lost, true);
                }
                Some(_) => {}
                None => {
                    if system.clear_hotkey(id).is_err() {
                        stuck.push(new.to_string());
                    }
                }
            }
        }
        (refused_by_system(names.of(new), &error), false)
    });
    if result.is_ok() {
        stuck.retain(|keys| keys != new);
    }
    result
}

fn release(
    system: &dyn System,
    names: &Names,
    stuck: &mut Vec<String>,
    entry: &Entry,
) -> Option<Problem> {
    system.clear_hotkey(entry.id).err()?;
    stuck.push(entry.keys.clone());
    Some(Problem {
        target: entry.target.clone(),
        why: Refusal::NotReleased {
            keys: names.of(&entry.keys),
        },
    })
}

// The text of an `Error` can hold what the system said, so none of it is passed on.
fn refused_by_system(keys: String, error: &Error) -> Refusal {
    match error {
        Error::Hotkey(_, HotkeyProblem::Taken) => Refusal::OtherProgram { keys },
        Error::Hotkey(_, HotkeyProblem::Reserved) => Refusal::Reserved { keys },
        Error::Hotkey(_, HotkeyProblem::NotAKey) => Refusal::NotAKey { keys },
        Error::Busy | Error::Keys(_) | Error::Blocked(_) | Error::Os(_) => Refusal::System { keys },
    }
}

/// What has a key, as it stands in a sentence after "used for".
pub fn holder_name(
    target: &Target,
    lang: &Lang,
    title: &dyn Fn(&Target) -> Option<String>,
) -> String {
    let named = |plain: &str, with: &str| match title(target) {
        Some(name) => lang.say(with, &[("name", &name)]),
        None => lang.say(plain, &[]),
    };
    match target {
        Target::Window => lang.say("keys.holder.window", &[]),
        Target::Clip(_) => named("keys.holder.clip", "keys.holder.clip-named"),
        Target::Group(_) => named("keys.holder.group", "keys.holder.group-named"),
        Target::Command(id) => match command_name(id, lang) {
            Some(name) => lang.say("keys.holder.command", &[("name", &name)]),
            None => lang.say("keys.holder.unknown", &[]),
        },
    }
}

/// The hotkeys that should exist. `stored` holds those of clips and groups.
pub fn wanted(
    settings: &Settings,
    stored: impl IntoIterator<Item = (Target, String)>,
) -> Vec<(Target, String)> {
    // Empty means that the window has no hotkey.
    let window = (!settings.hotkey.is_empty()).then(|| (Target::Window, settings.hotkey.clone()));
    let commands = settings.command_hotkeys.iter();
    let commands = commands.filter(|h| !help::is_later(&h.command));
    let commands = commands.map(|h| (Target::Command(h.command.clone()), h.keys.clone()));
    window.into_iter().chain(commands).chain(stored).collect()
}

/// A key press in the recorder.
#[derive(Debug, Clone, Copy, Default)]
pub struct Press<'a> {
    /// The physical key by its W3C name, such as `KeyV`, `Digit1` or `Numpad5`.
    pub code: &'a str,
    /// The virtual key code. Only Windows has one.
    pub virtual_key: Option<u16>,
    /// What the key writes on this layout without any modifier, for a dead key the sign it
    /// carries, or nothing.
    pub typed: &'a str,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The Windows key, or Command on macOS.
    pub meta: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    /// What the settings hold.
    pub chord: String,
    /// What a person reads.
    pub name: String,
    pub warning: Option<Warning>,
}

/// A hotkey. `None` while only modifiers are down, so the recorder goes on waiting.
pub fn record(press: Press) -> Option<Result<Recorded, Refusal>> {
    if is_modifier(press.code) {
        return None;
    }
    Some(chord_of(press).and_then(|chord| {
        let hotkey = global_hotkey(&chord).map_err(Refusal::Key)?;
        Ok(Recorded {
            name: name_of(&hotkey.chord, press.typed),
            chord: hotkey.chord,
            warning: hotkey.warning,
        })
    }))
}

/// A key of the window for the command `id`, which needs no modifier. The chord is one that
/// `Keymap::bind` takes.
pub fn record_window(id: &str, press: Press) -> Option<Result<Recorded, Refusal>> {
    if is_modifier(press.code) {
        return None;
    }
    Some(window_chord_of(press).and_then(|chord| {
        let name = name_of(&chord, press.typed);
        match keymap::bar(id, &chord) {
            Some(Bar::Typing) => Err(Refusal::Typing { keys: name }),
            Some(Bar::Editing) => Err(Refusal::Editing { keys: name }),
            Some(Bar::Enter) => Err(Refusal::EnterOnly { keys: name }),
            Some(Bar::Reserved) => Err(Refusal::Reserved { keys: name }),
            None => Ok(Recorded {
                warning: keymap::window_warning(id, &chord),
                chord,
                name,
            }),
        }
    }))
}

fn window_chord_of(mut press: Press) -> Result<String, Refusal> {
    // In the window it does what Enter does, so it cannot be told apart there.
    if press.code == "NumpadEnter" {
        press.code = "Enter";
    }
    let chord = match printed_on(press) {
        Some(sign) => with_held(press, &sign.to_string()),
        None => chord_of(press)?,
    };
    keymap::normalize(&chord).ok_or(Refusal::Unsupported)
}

/// What stands on a letter or punctuation key, where the system does not name the key by it. The place
/// counts for a sign of another alphabet, since no command has one. Digits need Shift on some keyboards
/// and go by their place too.
fn printed_on(press: Press) -> Option<char> {
    let writes =
        press.code.starts_with("Key") || PUNCTUATION.iter().any(|(code, ..)| *code == press.code);
    let sign = single(press.typed)?;
    let is_latin = !sign.is_whitespace() && !sign.is_control() && sign < '\u{250}';
    let names_it = writes && is_latin && !sign.is_ascii_digit() && press.virtual_key.is_none();
    names_it.then_some(sign)
}

fn single(typed: &str) -> Option<char> {
    let mut signs = typed.chars();
    signs.next().filter(|_| signs.next().is_none())
}

/// The chord of a press, as a [`Keymap`] holds it. The window has to find its commands with this,
/// so that it knows every key that [`record_window`] takes.
pub fn window_chord(press: Press) -> Option<String> {
    window_chord_of(press).ok()
}

/// A name from [`name`], in the words of the language.
pub fn localized(name: &str, lang: &Lang) -> String {
    let word = |key: &str| lang.say(&format!("keys.name.{key}"), &[]);
    // "Number pad +" comes apart into two parts and is put together again as it was.
    let parts = name.split('+').map(|part| {
        if let Some(rest) = part.strip_prefix("Number pad ") {
            let rest = if rest == "Enter" {
                word("enter")
            } else {
                rest.to_string()
            };
            return format!("{} {rest}", word("number-pad"));
        }
        let key = match part {
            "Ctrl" => "ctrl",
            "Shift" => "shift",
            "Page Up" => "page-up",
            "Page Down" => "page-down",
            "Home" => "home",
            "End" => "end",
            "Delete" => "delete",
            "Insert" => "insert",
            "Enter" => "enter",
            "Space" => "space",
            "Up" => "up",
            "Down" => "down",
            "Left" => "left",
            "Right" => "right",
            "Backspace" => "backspace",
            "Print Screen" => "print-screen",
            "Scroll Lock" => "scroll-lock",
            "Num Lock" => "num-lock",
            "Caps Lock" => "caps-lock",
            other => return other.to_string(),
        };
        word(key)
    });
    parts.collect::<Vec<_>>().join("+")
}

fn is_modifier(code: &str) -> bool {
    let side = code.strip_suffix("Left");
    let side = side.or_else(|| code.strip_suffix("Right"));
    side.is_some_and(|m| ["Control", "Shift", "Alt", "Meta", "Super"].contains(&m))
}

fn name_of(chord: &str, typed: &str) -> String {
    name(chord, |_| single(typed))
}

fn chord_of(press: Press) -> Result<String, Refusal> {
    if press.code.starts_with("Media") || press.code.starts_with("AudioVolume") {
        return Err(Refusal::Media);
    }
    // global-hotkey registers this as the main Enter key, which would then fire too.
    if press.code == "NumpadEnter" && press.virtual_key.is_some() {
        return Err(Refusal::NumberPadEnter);
    }
    let key = key_name(press.code, press.virtual_key).ok_or(Refusal::Unsupported)?;
    Ok(with_held(press, &key))
}

fn with_held(press: Press, key: &str) -> String {
    let held = [
        (press.ctrl, "Ctrl+"),
        (press.alt, "Alt+"),
        (press.shift, "Shift+"),
        (press.meta, "Cmd+"),
    ];
    let mut chord: String = held.iter().filter(|(on, _)| *on).map(|(_, m)| *m).collect();
    chord.push_str(key);
    chord
}

// The punctuation keys: W3C name, the name in the settings and the Windows virtual key.
pub(crate) const PUNCTUATION: [(&str, &str, u16); 11] = [
    ("Semicolon", ";", 0xba),
    ("Equal", "=", 0xbb),
    ("Comma", ",", 0xbc),
    ("Minus", "-", 0xbd),
    ("Period", ".", 0xbe),
    ("Slash", "/", 0xbf),
    ("Backquote", "`", 0xc0),
    ("BracketLeft", "[", 0xdb),
    ("Backslash", "\\", 0xdc),
    ("BracketRight", "]", 0xdd),
    ("Quote", "'", 0xde),
];

// The name the settings use, which is what gets registered. Windows registers by virtual key,
// which moves with the layout for the keys that write. macOS registers by the place of the key.
fn key_name(code: &str, virtual_key: Option<u16>) -> Option<String> {
    let punctuation = PUNCTUATION.iter().find(|(known, ..)| *known == code);
    let letter_or_digit = code
        .strip_prefix("Key")
        .or_else(|| code.strip_prefix("Digit"));
    let writes = punctuation.is_some() || letter_or_digit.is_some() || code == "IntlBackslash";
    if let Some(vk) = virtual_key
        && writes
    {
        return match u8::try_from(vk) {
            Ok(c @ (b'0'..=b'9' | b'A'..=b'Z')) => Some(char::from(c).to_string()),
            _ => PUNCTUATION
                .iter()
                .find(|(.., known)| *known == vk)
                .map(|(_, name, _)| name.to_string()),
        };
    }
    if let Some((_, name, _)) = punctuation {
        return Some(name.to_string());
    }
    let name = if let Some(plain) = letter_or_digit {
        plain.to_string()
    } else if let Some(pad) = code.strip_prefix("Numpad") {
        format!("Num{}", pad.to_lowercase())
    } else if let Some(arrow) = code.strip_prefix("Arrow") {
        arrow.to_string()
    } else if ["", "Unidentified", "IntlBackslash"].contains(&code) {
        return None;
    } else {
        code.to_string()
    };
    Some(name)
}

/// What a person reads for keys as the settings hold them. `printed` is asked for the sign on a
/// letter or punctuation key, by the name it is stored by, such as `Y` or `;`.
pub fn name(chord: &str, printed: impl Fn(&str) -> Option<char>) -> String {
    let mac = cfg!(target_os = "macos");
    let parts = chord.split('+').map(|part| match part {
        "Ctrl" if mac => "Control".to_string(),
        "Alt" if mac => "Option".to_string(),
        "Cmd" if mac => "Command".to_string(),
        "Cmd" => "Win".to_string(),
        "Numadd" => "Number pad +".to_string(),
        "Numdecimal" => "Number pad .".to_string(),
        "Numdivide" => "Number pad /".to_string(),
        "Numenter" => "Number pad Enter".to_string(),
        "Nummultiply" => "Number pad *".to_string(),
        "Numsubtract" => "Number pad -".to_string(),
        "Pageup" | "PageUp" => "Page Up".to_string(),
        "Pagedown" | "PageDown" => "Page Down".to_string(),
        "Printscreen" => "Print Screen".to_string(),
        "Numlock" | "NumLock" => "Num Lock".to_string(),
        "Capslock" | "CapsLock" => "Caps Lock".to_string(),
        "Scrolllock" => "Scroll Lock".to_string(),
        other => match other.strip_prefix("Num") {
            Some(digit) => format!("Number pad {digit}"),
            None => other.to_string(),
        },
    });
    let mut name = parts.collect::<Vec<_>>().join("+");
    let key = chord.rsplit('+').next().unwrap_or("");
    // A digit key is known by its digit, also where it writes a sign without Shift.
    if key.len() == 1
        && !key.starts_with(|k: char| k.is_ascii_digit())
        && let Some(c) = printed(key)
        && !c.is_control()
        && !c.is_whitespace()
    {
        let mut upper = c.to_uppercase();
        let shown = match (upper.next(), upper.next()) {
            (Some(upper), None) => upper,
            _ => c,
        };
        name.pop();
        name.push(shown);
    }
    name
}

/// The sign on the key of a hotkey, for [`name`]. Only on the thread of the window.
pub fn printed(key: &str) -> Option<char> {
    let sign = key.chars().next()?;
    let mut punctuation = PUNCTUATION.iter();
    let code = punctuation.find(|(_, name, _)| *name == key);
    // The code of a letter is the letter.
    let code = code.map_or(sign as u16, |(.., code)| *code);
    keyboard::printed(sign.to_ascii_lowercase(), code)
}

/// The same for a key of the window, which has its sign as its name on macOS.
pub fn printed_in_window(key: &str) -> Option<char> {
    if cfg!(target_os = "macos") {
        None
    } else {
        printed(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::CommandHotkey;
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};

    // Keeps its books the way shell.rs does, on top of what the system holds.
    #[derive(Default)]
    struct Fake {
        /// Keys by id, and whether the shell believes it holds them.
        kept: RefCell<BTreeMap<u32, (String, bool)>>,
        /// What the system holds, which is what reaches us when pressed.
        system: RefCell<BTreeSet<String>>,
        /// Keys that somebody else has.
        others: RefCell<BTreeMap<String, HotkeyProblem>>,
        /// The next release by the system fails.
        stuck: Cell<bool>,
        /// The system refuses the next keys it is asked for, once.
        once: Cell<Option<HotkeyProblem>>,
    }

    impl Fake {
        fn holds(&self) -> Vec<String> {
            self.system.borrow().iter().cloned().collect()
        }

        fn id_of(&self, keys: &str) -> u32 {
            let kept = self.kept.borrow();
            *kept.iter().find(|(_, (k, _))| k == keys).unwrap().0
        }

        fn refuse(&self, keys: &str, why: HotkeyProblem) {
            self.others.borrow_mut().insert(keys.into(), why);
        }

        fn register(&self, keys: &str) -> Result<(), Error> {
            if let Some(why) = self.once.take() {
                return Err(Error::Hotkey(keys.into(), why));
            }
            if let Some(why) = self.others.borrow().get(keys) {
                return Err(Error::Hotkey(keys.into(), *why));
            }
            if !self.system.borrow_mut().insert(keys.into()) {
                return Err(Error::Hotkey(keys.into(), HotkeyProblem::Taken));
            }
            Ok(())
        }

        fn release(&self, (keys, held): (String, bool)) -> Result<(), Error> {
            if !held {
                return Ok(());
            }
            if self.stuck.replace(false) {
                return Err(Error::Os("secret system text".into()));
            }
            self.system.borrow_mut().remove(&keys);
            Ok(())
        }

        fn renew(&self, id: u32, keys: &str) -> Result<(), Error> {
            self.system.borrow_mut().remove(keys);
            let result = self.register(keys);
            let key = (keys.to_string(), result.is_ok());
            self.kept.borrow_mut().insert(id, key);
            result
        }

        fn register_again(&self) -> Vec<(u32, Error)> {
            let kept = self.kept.borrow().clone();
            let again = kept.into_iter();
            again
                .filter_map(|(id, (keys, _))| Some((id, self.renew(id, &keys).err()?)))
                .collect()
        }
    }

    impl System for Fake {
        fn set_hotkey(&self, id: u32, keys: &str) -> Result<(), Error> {
            let kept = self.kept.borrow();
            let owner = kept.iter().find(|(_, (k, _))| k == keys).map(|(id, _)| *id);
            drop(kept);
            match owner {
                Some(owner) if owner == id => return self.renew(id, keys),
                Some(_) => return Err(Error::Hotkey(keys.into(), HotkeyProblem::Taken)),
                None => {}
            }
            self.register(keys)?;
            let old = self.kept.borrow_mut().insert(id, (keys.into(), true));
            old.map_or(Ok(()), |old| self.release(old))
        }

        fn clear_hotkey(&self, id: u32) -> Result<(), Error> {
            let old = self.kept.borrow_mut().remove(&id);
            old.map_or(Ok(()), |old| self.release(old))
        }
    }

    fn en(why: &Refusal) -> String {
        why.sentence(&Lang::new("en", &[]))
    }

    fn command(id: &str) -> Target {
        Target::Command(id.into())
    }

    fn give(
        table: &mut Hotkeys,
        system: &Fake,
        keymap: &mut Keymap,
        slot: Slot,
        keys: &str,
        replace: bool,
    ) -> Result<Vec<Slot>, Refusal> {
        table.assign(system, keymap, &slot, keys, replace)
    }

    #[test]
    fn taken_keys_move_to_the_new_row_only_when_asked() {
        let (system, mut keymap) = (Fake::default(), Keymap::default());
        let mut table = Hotkeys::default();
        let (pause, skip) = (command("pause"), command("skip-next"));
        table.set(&system, pause.clone(), "Ctrl+Alt+J").unwrap();
        let slot = Slot::Hotkey(skip.clone());
        let refused = give(
            &mut table,
            &system,
            &mut keymap,
            slot.clone(),
            "Ctrl+Alt+J",
            false,
        );
        assert!(matches!(refused, Err(Refusal::Used { holder, .. }) if holder == pause));
        assert_eq!(
            (table.keys(&pause), table.keys(&skip)),
            (Some("Ctrl+Alt+J"), None)
        );

        let lost = give(&mut table, &system, &mut keymap, slot, "Ctrl+Alt+J", true);
        assert_eq!(lost, Ok(vec![Slot::Hotkey(pause.clone())]));
        assert_eq!(
            (table.keys(&pause), table.keys(&skip)),
            (None, Some("Ctrl+Alt+J"))
        );
        assert_eq!(system.holds(), ["Ctrl+Alt+J"]);
    }

    #[test]
    fn the_holder_keeps_its_keys_if_the_system_refuses_them_at_the_new_place() {
        let (system, mut keymap) = (Fake::default(), Keymap::default());
        let mut table = Hotkeys::default();
        let (pause, skip) = (command("pause"), command("skip-next"));
        table.set(&system, pause.clone(), "Ctrl+Alt+J").unwrap();
        table.set(&system, skip.clone(), "Ctrl+Alt+L").unwrap();
        system.once.set(Some(HotkeyProblem::Reserved));
        let slot = Slot::Hotkey(skip.clone());
        let refused = give(&mut table, &system, &mut keymap, slot, "Ctrl+Alt+J", true);
        assert!(
            matches!(refused, Err(Refusal::Reserved { .. })),
            "{refused:?}"
        );
        assert_eq!(table.keys(&pause), Some("Ctrl+Alt+J"));
        assert_eq!(table.keys(&skip), Some("Ctrl+Alt+L"));
        assert_eq!(system.holds(), ["Ctrl+Alt+J", "Ctrl+Alt+L"]);
        assert!(table.problems().is_empty());
        assert_eq!(table.target(system.id_of("Ctrl+Alt+J")), Some(&pause));
    }

    #[test]
    fn replacing_after_the_holder_was_removed_just_sets_the_keys() {
        let (system, mut keymap) = (Fake::default(), Keymap::default());
        let mut table = Hotkeys::default();
        let (pause, skip) = (command("pause"), command("skip-next"));
        table.set(&system, pause.clone(), "Ctrl+Alt+J").unwrap();
        table.remove(&system, &pause);
        let slot = Slot::Hotkey(skip.clone());
        let lost = give(&mut table, &system, &mut keymap, slot, "Ctrl+Alt+J", true);
        assert_eq!(lost, Ok(vec![]));
        assert_eq!(table.keys(&skip), Some("Ctrl+Alt+J"));
        assert_eq!(system.holds(), ["Ctrl+Alt+J"]);
    }

    #[test]
    fn keys_move_between_a_hotkey_and_a_key_of_the_window() {
        let (system, mut keymap) = (Fake::default(), Keymap::default());
        let mut table = Hotkeys::default();
        let pause = command("pause");
        let keep = keymap.chord("keep").to_string();
        let slot = Slot::Hotkey(pause.clone());

        let refused = give(&mut table, &system, &mut keymap, slot.clone(), &keep, false);
        assert!(matches!(refused, Err(Refusal::Used { holder, .. }) if holder == command("keep")));
        assert_eq!(
            (keymap.chord("keep"), table.keys(&pause)),
            (keep.as_str(), None)
        );

        // The system refuses: the window keeps its key.
        system.once.set(Some(HotkeyProblem::Taken));
        assert!(give(&mut table, &system, &mut keymap, slot.clone(), &keep, true).is_err());
        assert_eq!(
            (keymap.chord("keep"), table.keys(&pause)),
            (keep.as_str(), None)
        );

        let lost = give(&mut table, &system, &mut keymap, slot, &keep, true);
        assert_eq!(lost, Ok(vec![Slot::Window("keep".into())]));
        assert_eq!(
            (keymap.chord("keep"), table.keys(&pause)),
            ("", Some(keep.as_str()))
        );

        // And back again.
        let window = Slot::Window("keep".into());
        let refused = give(
            &mut table,
            &system,
            &mut keymap,
            window.clone(),
            &keep,
            false,
        );
        assert!(matches!(refused, Err(Refusal::Used { holder, .. }) if holder == pause));
        assert_eq!(table.keys(&pause), Some(keep.as_str()));
        let lost = give(&mut table, &system, &mut keymap, window, &keep, true);
        assert_eq!(lost, Ok(vec![Slot::Hotkey(pause.clone())]));
        assert_eq!(
            (keymap.chord("keep"), table.keys(&pause)),
            (keep.as_str(), None)
        );
        assert!(system.holds().is_empty());
    }

    #[test]
    fn a_key_that_cannot_be_released_is_not_shown_as_working() {
        let (system, mut keymap) = (Fake::default(), Keymap::default());
        let mut table = Hotkeys::default();
        let (pause, skip) = (command("pause"), command("skip-next"));
        table.set(&system, pause.clone(), "Ctrl+Alt+J").unwrap();
        system.stuck.set(true);
        let refused = table.assign(
            &system,
            &mut keymap,
            &Slot::Hotkey(skip.clone()),
            "Ctrl+Alt+J",
            true,
        );
        assert!(matches!(refused, Err(Refusal::NotReleased { .. })));
        assert_eq!(table.keys(&skip), None);
        let problems = table.problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].target, pause);
    }

    #[test]
    fn every_key_that_the_recorder_takes_is_found_by_the_window() {
        let held = |code, ctrl, shift| Press {
            code,
            ctrl,
            shift,
            ..Press::default()
        };
        let presses = [
            held("Enter", false, true),
            held("ArrowUp", false, false),
            held("NumpadEnter", false, false),
            held("Numpad5", true, false),
            held("Digit1", true, true),
            held("Period", true, true),
            held("CapsLock", true, false),
            held("NumLock", true, false),
            held("PrintScreen", true, false),
            held("ContextMenu", true, false),
            held("IntlRo", true, false),
            held("IntlYen", true, false),
            held("BrowserBack", true, false),
            Press {
                typed: "a",
                ..held("KeyQ", true, false)
            },
        ];
        let mut taken = 0;
        for press in presses {
            let Some(Ok(recorded)) = record_window("copy-only", press) else {
                continue;
            };
            let mut keymap = Keymap::default();
            keymap.take_over("copy-only", &recorded.chord).unwrap();
            assert_eq!(keymap.on_press(press), Some("copy-only"), "{}", press.code);
            taken += 1;
        }
        assert!(taken >= 8, "{taken}");
    }

    #[test]
    fn in_the_window_a_key_goes_by_what_is_printed_on_it() {
        let on = |code, typed| {
            let press = Press {
                typed,
                ..press(code)
            };
            let recorded = record_window("copy-only", press).unwrap().unwrap();
            assert_eq!(window_chord(press).as_ref(), Some(&recorded.chord));
            recorded.chord
        };
        // German, French, Dvorak.
        assert_eq!(on("KeyZ", "y"), "Ctrl+Y");
        assert_eq!(on("Semicolon", "m"), "Ctrl+M");
        assert_eq!(on("Comma", "w"), "Ctrl+W");
        assert_eq!(on("Slash", "-"), "Ctrl+-");
        assert_eq!(on("BracketRight", "+"), "Ctrl++");
        // A French digit, the number pad, a Russian letter, and nothing known.
        assert_eq!(on("Digit1", "&"), "Ctrl+1");
        assert_eq!(on("Numpad5", "5"), "Ctrl+Num5");
        assert_eq!(on("KeyB", "и"), "Ctrl+B");
        assert_eq!(on("KeyB", ""), "Ctrl+B");
    }

    #[test]
    fn keys_have_german_names_in_german() {
        let german = Lang::new("de", &[]);
        for (name_of, said) in [
            ("Ctrl+Shift+V", "Strg+Umschalt+V"),
            ("Alt+Page Up", "Alt+Bild auf"),
            ("Ctrl+Number pad +", "Strg+Ziffernblock +"),
            ("Ctrl+Number pad 5", "Strg+Ziffernblock 5"),
        ] {
            assert_eq!(localized(name_of, &german), said);
            assert_eq!(localized(name_of, &Lang::new("en", &[])), name_of);
        }
        let ctrl = if cfg!(target_os = "macos") {
            "Control"
        } else {
            "Ctrl"
        };
        assert_eq!(name("Ctrl+Numlock", |_| None), format!("{ctrl}+Num Lock"));
    }

    fn list(items: &[(Target, &str)]) -> Vec<(Target, String)> {
        let items = items.iter();
        items.map(|(t, k)| (t.clone(), k.to_string())).collect()
    }

    #[test]
    fn the_table_is_filled_from_the_settings_and_what_is_stored() {
        let settings = Settings {
            command_hotkeys: vec![
                CommandHotkey {
                    command: "pause".into(),
                    keys: "Ctrl+2".into(),
                },
                // Nothing of this version, so the key stays with the other apps.
                CommandHotkey {
                    command: "buffer-copy:2".into(),
                    keys: "Ctrl+3".into(),
                },
            ],
            ..Settings::default()
        };
        let stored = list(&[
            (Target::Clip(ClipId(4)), "Ctrl+F1"),
            (Target::Group(4), "Ctrl+F2"),
        ]);
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        assert_eq!(table.fill(&system, &wanted(&settings, stored)), []);
        assert_eq!(
            system.holds(),
            ["Alt+Shift+V", "Ctrl+2", "Ctrl+F1", "Ctrl+F2"]
        );
        for (id, (keys, _)) in system.kept.borrow().iter() {
            let target = table.target(*id).unwrap();
            assert_eq!(table.keys(target), Some(keys.as_str()));
        }
        assert_eq!(table.target(9999), None);
    }

    #[test]
    fn taken_hotkey_names_the_reason() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        for (why, words) in [
            (HotkeyProblem::Taken, "another program"),
            (HotkeyProblem::Reserved, "reserved by the system"),
            (HotkeyProblem::NotAKey, "cannot be used"),
        ] {
            system.refuse("Ctrl+F5", why);
            let refusal = table.set(&system, Target::Window, "Ctrl+F5").unwrap_err();
            assert!(en(&refusal).contains(words), "{refusal:?}");
            assert!(!matches!(refusal, Refusal::Used { .. }));
        }
        let not_a_key = table.set(&system, Target::Window, "Shift+A").unwrap_err();
        assert!(en(&not_a_key).ends_with('.'));
    }

    #[test]
    fn new_hotkey_works_without_a_restart() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        table.set(&system, command("pause"), "Ctrl+F5").unwrap();
        let id = system.id_of("Ctrl+F5");
        let set = table.set(&system, command("pause"), "ctrl+f6").unwrap();
        assert_eq!(set.chord, "Ctrl+F6");
        assert_eq!(system.holds(), ["Ctrl+F6"]);
        assert_eq!(table.target(id), Some(&command("pause")), "the id stays");
        assert_eq!(table.remove(&system, &command("pause")), None);
        assert!(system.holds().is_empty());
        assert_eq!(table.target(id), None);
    }

    #[test]
    fn failed_change_keeps_the_old_hotkey() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        table.set(&system, Target::Window, "Ctrl+F5").unwrap();
        system.refuse("Ctrl+F6", HotkeyProblem::Taken);
        table.set(&system, Target::Window, "Ctrl+F6").unwrap_err();
        assert_eq!(system.holds(), ["Ctrl+F5"]);
        assert_eq!(table.keys(&Target::Window), Some("Ctrl+F5"));

        let found = table.fill(&system, &list(&[(Target::Window, "Ctrl+F6")]));
        assert_eq!(found.len(), 1);
        assert_eq!(system.holds(), ["Ctrl+F5"]);
    }

    #[test]
    fn a_key_the_system_will_not_let_go_of_is_said_to_be_lost() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        table.set(&system, Target::Window, "Ctrl+F5").unwrap();
        // The new keys are taken, the old ones stay with the system and cannot be asked for again.
        system.stuck.set(true);
        let refusal = table.set(&system, Target::Window, "Ctrl+F7").unwrap_err();
        assert!(!en(&refusal).contains("secret"));
        assert!(en(&refusal).contains("Restart"), "{refusal:?}");
        assert_eq!(system.holds(), ["Ctrl+F5"], "the new keys are let go of");
        assert_eq!(table.keys(&Target::Window), Some("Ctrl+F5"));
        let lost = table.problems();
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].why, refusal);
        // Asking again is refused, and the reason is still that we have it ourselves.
        let all = list(&[(Target::Window, "Ctrl+F5")]);
        for _ in 0..2 {
            let found = table.fill(&system, &all);
            assert!(en(&found[0].why).contains("Restart"), "{found:?}");
        }
    }

    #[test]
    fn a_key_that_could_not_be_released_asks_for_a_restart() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        table.set(&system, Target::Window, "Ctrl+F5").unwrap();
        system.stuck.set(true);
        assert_eq!(table.app_in_front(&system, true).len(), 1);
        let back = table.app_in_front(&system, false);
        assert!(en(&back[0].why).contains("Restart"), "{back:?}");
        // Once the system gives it, it is like any other key again.
        system.system.borrow_mut().clear();
        let all = list(&[(Target::Window, "Ctrl+F5")]);
        assert_eq!(table.fill(&system, &all), []);
        system.system.borrow_mut().clear();
        system.refuse("Ctrl+F5", HotkeyProblem::Taken);
        let taken = table.set(&system, Target::Window, "Ctrl+F5").unwrap_err();
        assert!(!en(&taken).contains("Restart"), "{taken:?}");
    }

    #[test]
    fn a_stuck_key_does_not_cost_another_target_its_working_one() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        table.set(&system, Target::Window, "Ctrl+F5").unwrap();
        table.set(&system, command("pause"), "Ctrl+F6").unwrap();
        system.stuck.set(true);
        table.remove(&system, &Target::Window).unwrap();

        table.set(&system, command("pause"), "Ctrl+F5").unwrap_err();
        assert_eq!(table.problems(), []);
        let all = list(&[(command("pause"), "Ctrl+F5")]);
        for _ in 0..2 {
            assert_eq!(table.fill(&system, &all).len(), 1);
            assert!(system.kept.borrow().values().any(|(k, _)| k == "Ctrl+F6"));
        }
    }

    #[test]
    fn the_same_keys_refused_on_renewal_are_shown_and_tried_again() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        table.set(&system, Target::Window, "Ctrl+F5").unwrap();
        system.system.borrow_mut().clear();
        system.refuse("Ctrl+F5", HotkeyProblem::Taken);
        table.set(&system, Target::Window, "Ctrl+F5").unwrap_err();
        assert_eq!(table.problems().len(), 1);
        assert_eq!(system.register_again().len(), 1, "the shell keeps it");
        system.others.borrow_mut().clear();
        let all = list(&[(Target::Window, "Ctrl+F5")]);
        assert_eq!(table.fill(&system, &all), []);
        assert_eq!(table.problems(), []);
        assert_eq!(system.holds(), ["Ctrl+F5"]);
    }

    #[test]
    fn a_replaced_key_that_was_waiting_does_not_come_back() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        table.set(&system, Target::Window, "Ctrl+F5").unwrap();
        let id = system.id_of("Ctrl+F5");
        system.system.borrow_mut().clear();
        system.refuse("Ctrl+F5", HotkeyProblem::Taken);
        for (_, error) in system.register_again() {
            table.refused(id, &error);
        }
        system.refuse("Ctrl+F6", HotkeyProblem::Taken);
        table.fill(&system, &list(&[(Target::Window, "Ctrl+F6")]));
        system.others.borrow_mut().remove("Ctrl+F5");
        system.register_again();
        assert!(system.holds().is_empty(), "{:?}", system.holds());
    }

    #[test]
    fn a_hotkey_removed_while_off_stays_gone() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        table.set(&system, command("pause"), "Ctrl+F5").unwrap();
        table.app_in_front(&system, true);
        assert_eq!(table.remove(&system, &command("pause")), None);
        table.app_in_front(&system, false);
        assert!(system.holds().is_empty());
        assert!(system.kept.borrow().is_empty());
    }

    #[test]
    fn same_key_twice_is_refused() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        let holders = [
            (Target::Window, "opening the window"),
            (Target::Clip(ClipId(1)), "a clip"),
            (Target::Group(1), "a group"),
            (command("buffer-paste:3"), "Paste from buffer 3”"),
            (command("pause"), "the command"),
            (command("from-a-newer-version"), "a command"),
        ];
        for (n, (target, words)) in holders.into_iter().enumerate() {
            let keys = format!("Ctrl+F{}", n + 1);
            table.set(&system, target.clone(), &keys).unwrap();
            let other = Target::Clip(ClipId(99));
            let refusal = table.set(&system, other, &keys).unwrap_err();
            assert!(en(&refusal).contains(words), "{}", en(&refusal));
            assert!(en(&refusal).contains("Choose another key"));
            assert!(matches!(&refusal, Refusal::Used { holder, .. } if *holder == target));
            table.set(&system, target, &keys).unwrap();
        }
        let mut table = Hotkeys::default();
        let system = Fake::default();
        let found = table.fill(
            &system,
            &list(&[
                (Target::Window, "Ctrl+F1"),
                (command("pause"), "ctrl+f1"),
                (command("settings"), "Ctrl+F2"),
                (command("settings"), "Ctrl+F3"),
            ]),
        );
        let named: Vec<&Target> = found.iter().map(|p| &p.target).collect();
        assert_eq!(named, [&command("pause"), &command("settings")]);
        assert_eq!(system.holds(), ["Ctrl+F1", "Ctrl+F2"]);
    }

    #[test]
    fn filling_again_can_swap_and_drop_keys() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        let a = Target::Clip(ClipId(1));
        let b = Target::Clip(ClipId(2));
        table.fill(
            &system,
            &list(&[(a.clone(), "Ctrl+F1"), (b.clone(), "Ctrl+F2")]),
        );
        let swapped = list(&[(a.clone(), "Ctrl+F2"), (b.clone(), "Ctrl+F1")]);
        assert_eq!(table.fill(&system, &swapped), []);
        assert_eq!(table.keys(&a), Some("Ctrl+F2"));
        assert_eq!(table.keys(&b), Some("Ctrl+F1"));
        table.fill(&system, &list(&[(b, "Ctrl+F1")]));
        assert_eq!(system.holds(), ["Ctrl+F1"]);
    }

    #[test]
    fn a_hotkey_refused_at_the_start_is_shown_and_tried_again() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        system.refuse("Ctrl+F1", HotkeyProblem::Taken);
        let all = list(&[(Target::Window, "Ctrl+F1")]);
        let found = table.fill(&system, &all);
        assert_eq!(table.problems(), found);
        assert_eq!(found.len(), 1);
        // The key stays spoken for.
        let other = table.set(&system, command("pause"), "Ctrl+F1").unwrap_err();
        assert!(matches!(
            other,
            Refusal::Used {
                holder: Target::Window,
                ..
            }
        ));
        system.others.borrow_mut().clear();
        assert_eq!(table.fill(&system, &all), []);
        assert_eq!(table.problems(), []);

        let id = system.id_of("Ctrl+F1");
        let error = Error::Hotkey("Ctrl+F1".into(), HotkeyProblem::Taken);
        let lost = table.refused(id, &error).unwrap();
        assert_eq!(table.problems(), [lost]);
        assert_eq!(table.fill(&system, &all), []);
        assert_eq!(table.problems(), []);
        // The shell keeps a key it did not get back, so it has to be let go of too.
        table.refused(id, &error);
        table.remove(&system, &Target::Window);
        assert!(system.holds().is_empty());
    }

    #[test]
    fn a_rejected_entry_stays_in_the_status() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        let all = list(&[(Target::Window, "Ctrl+F1"), (command("pause"), "Ctrl+F1")]);
        let found = table.fill(&system, &all);
        assert_eq!(table.problems(), found);
        table.set(&system, command("settings"), "Ctrl+F2").unwrap();
        assert_eq!(table.problems(), found);
        table.set(&system, command("pause"), "Ctrl+F3").unwrap();
        assert_eq!(table.problems(), []);

        table.fill(&system, &all);
        table.remove(&system, &command("pause"));
        assert_eq!(table.problems(), []);

        table.fill(&system, &all);
        assert_eq!(table.fill(&system, &all[..1]), []);
        assert_eq!(table.problems(), []);
    }

    #[test]
    fn a_rejected_text_keeps_the_working_key() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        let pause = command("pause");
        table.fill(&system, &list(&[(pause.clone(), "Ctrl+F1")]));
        for rejected in [
            list(&[(pause.clone(), "Shift+A")]),
            list(&[(Target::Window, "Ctrl+F2"), (pause.clone(), "Ctrl+F2")]),
        ] {
            let found = table.fill(&system, &rejected);
            assert_eq!(table.problems(), found);
            assert_eq!(table.keys(&pause), Some("Ctrl+F1"));
            assert!(system.holds().contains(&"Ctrl+F1".to_string()));
        }
        // Unless an earlier entry now has that key.
        let taken = list(&[(Target::Window, "Ctrl+F1"), (pause.clone(), "Shift+A")]);
        table.fill(&system, &taken);
        assert_eq!(table.keys(&pause), None);
        assert_eq!(system.holds(), ["Ctrl+F1"]);
    }

    #[test]
    fn hotkeys_stop_and_return_with_the_app_in_front() {
        let (system, mut table) = (Fake::default(), Hotkeys::default());
        let all = list(&[(Target::Window, "Ctrl+F1"), (command("pause"), "Ctrl+F2")]);
        table.fill(&system, &all);
        assert_eq!(table.app_in_front(&system, false), []);
        assert_eq!(table.app_in_front(&system, true), []);
        assert!(system.holds().is_empty());
        // Changes made meanwhile wait.
        table.set(&system, command("pause"), "Ctrl+F3").unwrap();
        table.fill(
            &system,
            &list(&[(Target::Window, "Ctrl+F1"), (command("pause"), "Ctrl+F4")]),
        );
        assert!(system.holds().is_empty());
        system.refuse("Ctrl+F1", HotkeyProblem::Taken);
        let found = table.app_in_front(&system, false);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].target, Target::Window);
        assert_eq!(system.holds(), ["Ctrl+F4"]);
    }

    fn press(code: &str) -> Press<'_> {
        Press {
            code,
            ctrl: true,
            ..Press::default()
        }
    }

    fn recorded(press: Press) -> Recorded {
        record(press).unwrap().unwrap()
    }

    #[test]
    fn other_layout_keeps_the_key() {
        // German: the key where US has Y is labelled Z, and Windows calls it Z.
        let windows = recorded(Press {
            virtual_key: Some(0x5a),
            typed: "z",
            ..press("KeyY")
        });
        assert_eq!(windows.chord, "Ctrl+Z");
        // macOS goes by the place of the key and shows what is on it.
        let mac = recorded(Press {
            typed: "z",
            ..press("KeyY")
        });
        assert_eq!(mac.chord, "Ctrl+Y");
        assert!(mac.name.ends_with("+Z"), "{}", mac.name);
        let umlaut = recorded(Press {
            virtual_key: Some(0xc0),
            typed: "ö",
            ..press("Semicolon")
        });
        assert_eq!(umlaut.chord, "Ctrl+`");
        assert!(umlaut.name.ends_with("+Ö"), "{}", umlaut.name);
        // French: the digit keys write signs without Shift.
        let digit = recorded(Press {
            virtual_key: Some(0x31),
            typed: "&",
            ..press("Digit1")
        });
        assert_eq!(digit.chord, "Ctrl+1");
        assert!(digit.name.ends_with("+1"), "{}", digit.name);
        let odd = Press {
            virtual_key: Some(0xe2),
            ..press("IntlBackslash")
        };
        assert!(record(odd).unwrap().is_err());
    }

    #[test]
    fn f13_and_altgr_are_named() {
        for n in 13..=24 {
            let found = recorded(Press {
                ctrl: false,
                ..press(&format!("F{n}"))
            });
            assert_eq!(
                (found.chord, found.name),
                (format!("F{n}"), format!("F{n}"))
            );
        }
        let pad = recorded(press("Numpad5"));
        assert_eq!(pad.chord, "Ctrl+Num5");
        assert!(pad.name.ends_with("+Number pad 5"), "{}", pad.name);
        assert!(recorded(press("NumpadAdd")).name.ends_with("Number pad +"));
        assert!(recorded(press("PageDown")).name.ends_with("Page Down"));
        let altgr = recorded(Press {
            alt: true,
            typed: "q",
            ..press("KeyQ")
        });
        let warned = altgr.warning == Some(Warning::AltGr);
        assert_eq!(warned, !cfg!(target_os = "macos"));
    }

    #[test]
    fn a_stored_key_reads_as_it_is_printed() {
        // German on macOS: the key in the US place of Y says Z.
        let german = |key: &str| (key == "Y").then_some('z');
        assert!(name("Ctrl+Y", german).ends_with("+Z"));
        assert!(name("Ctrl+Y", |_| None).ends_with("+Y"));
        assert!(name("Ctrl+1", |_| Some('&')).ends_with("+1"));
        assert!(name("Ctrl+F5", |_| Some('x')).ends_with("+F5"));

        let (system, mut table) = (Fake::default(), Hotkeys::new(german));
        table.set(&system, Target::Window, "Ctrl+Y").unwrap();
        let used = table.set(&system, command("pause"), "Ctrl+Y").unwrap_err();
        assert!(en(&used).contains("+Z "), "{used:?}");
        system.refuse("Ctrl+Shift+Y", HotkeyProblem::Taken);
        let taken = table
            .set(&system, Target::Window, "Ctrl+Shift+Y")
            .unwrap_err();
        assert!(en(&taken).contains("+Z "), "{taken:?}");
    }

    #[test]
    fn a_key_of_the_window_needs_no_modifier_but_is_not_typed() {
        let bare = |code| Press {
            code,
            ..Press::default()
        };
        for (code, chord) in [
            ("Escape", "Escape"),
            ("Insert", "Insert"),
            ("ArrowUp", "Up"),
            ("PageDown", "PageDown"),
            ("F5", "F5"),
            ("Delete", "Delete"),
        ] {
            let found = record_window("preview", bare(code)).unwrap().unwrap();
            assert_eq!(found.chord, chord, "{code}");
            assert!(
                keymap::Keymap::default()
                    .bind("preview", Some(&found.chord))
                    .is_ok()
            );
        }
        assert_eq!(
            record_window("preview", bare("KeyJ")).unwrap(),
            Err(Refusal::Typing { keys: "J".into() })
        );
        assert_eq!(
            record_window("delete", bare("Enter")).unwrap(),
            Err(Refusal::EnterOnly {
                keys: "Enter".into()
            })
        );
        assert!(record_window("paste", bare("Enter")).unwrap().is_ok());
        assert_eq!(record_window("paste", bare("ShiftLeft")), None);
    }

    #[test]
    fn every_reason_has_a_sentence_in_both_languages() {
        let used = Refusal::Used {
            keys: "Ctrl+J".into(),
            holder: Target::Window,
        };
        let offer = |language| used.offer(&Lang::new(language, &[]), &|_| None).unwrap();
        assert_ne!(offer("en"), offer("de"));
        assert!(offer("de").ends_with('.'), "{}", offer("de"));
        let keys = || String::from("Ctrl+F5");
        let holder = |target| Refusal::Used {
            keys: keys(),
            holder: target,
        };
        let all = [
            Refusal::Key(keymap::Refused::NotACombination),
            Refusal::Key(keymap::Refused::NotAHotkeyKey),
            Refusal::Key(keymap::Refused::NumberPadEnter),
            Refusal::Key(keymap::Refused::Needed { shown: keys() }),
            Refusal::Media,
            Refusal::NumberPadEnter,
            Refusal::Unsupported,
            Refusal::Typing { keys: keys() },
            Refusal::EnterOnly { keys: keys() },
            holder(Target::Window),
            holder(Target::Clip(ClipId(1))),
            holder(Target::Group(1)),
            holder(command("pause")),
            holder(command("buffer-copy:2")),
            holder(command("from-a-newer-version")),
            Refusal::Twice {
                target: Target::Window,
            },
            Refusal::OtherProgram { keys: keys() },
            Refusal::Reserved { keys: keys() },
            Refusal::NotAKey { keys: keys() },
            Refusal::System { keys: keys() },
            Refusal::StillHeld { keys: keys() },
            Refusal::Lost {
                new: keys(),
                old: keys(),
            },
            Refusal::NotReleased { keys: keys() },
            Refusal::Editing { keys: keys() },
        ];
        // A new reason does not compile here until it is in the list above.
        for why in &all {
            match why {
                Refusal::Key(_)
                | Refusal::Media
                | Refusal::NumberPadEnter
                | Refusal::Unsupported
                | Refusal::Typing { .. }
                | Refusal::EnterOnly { .. }
                | Refusal::Used { .. }
                | Refusal::Twice { .. }
                | Refusal::OtherProgram { .. }
                | Refusal::Reserved { .. }
                | Refusal::NotAKey { .. }
                | Refusal::System { .. }
                | Refusal::StillHeld { .. }
                | Refusal::Lost { .. }
                | Refusal::NotReleased { .. }
                | Refusal::Editing { .. } => {}
            }
        }
        let german = Lang::new("de", &[]);
        for why in all {
            let (english, german) = (en(&why), why.sentence(&german));
            for sentence in [&english, &german] {
                assert!(sentence.ends_with('.'), "{why:?}: {sentence}");
                assert!(!sentence.contains(['{', '}']), "{why:?}: {sentence}");
                assert!(!sentence.contains("keys.") && !sentence.contains("note."));
            }
            // A German key that is missing gives the English sentence.
            assert_ne!(english, german, "{why:?}");
        }
    }

    #[test]
    fn a_dead_key_shows_its_sign() {
        let dead = recorded(Press {
            typed: "´",
            ..press("Equal")
        });
        assert!(dead.name.ends_with("+´"), "{}", dead.name);
    }

    #[test]
    fn windows_cannot_tell_the_two_enter_keys_apart() {
        let pad = Press {
            virtual_key: Some(0x0d),
            ..press("NumpadEnter")
        };
        assert!(record(pad).unwrap().is_err());
        // Without a virtual key it is a Mac, unless this test runs on Windows.
        let other = record(press("NumpadEnter")).unwrap();
        assert_eq!(other.is_err(), cfg!(windows));
    }

    #[test]
    fn keys_that_cannot_be_used_are_said_so() {
        for code in [
            "KeyA",
            "MediaPlayPause",
            "AudioVolumeUp",
            "NumLock",
            "ContextMenu",
            "Unidentified",
        ] {
            let mut press = press(code);
            press.ctrl = code != "KeyA";
            let sentence = en(&record(press).unwrap().unwrap_err());
            assert!(sentence.ends_with('.'), "{code}: {sentence}");
        }
        for code in [
            "ControlLeft",
            "ShiftRight",
            "AltRight",
            "MetaLeft",
            "SuperLeft",
        ] {
            assert_eq!(record(press(code)), None, "{code}");
        }
    }

    #[test]
    fn the_system_reads_every_recorded_key() {
        let mut codes: Vec<String> = [
            "Backquote",
            "Backslash",
            "BracketLeft",
            "BracketRight",
            "Comma",
            "Equal",
            "Minus",
            "Period",
            "Quote",
            "Semicolon",
            "Slash",
            "Backspace",
            "Delete",
            "ArrowDown",
            "ArrowLeft",
            "ArrowRight",
            "ArrowUp",
            "End",
            "Enter",
            "Escape",
            "Home",
            "Insert",
            "PageDown",
            "PageUp",
            "Pause",
            "PrintScreen",
            "ScrollLock",
            "Space",
            "Tab",
            "NumpadAdd",
            "NumpadDecimal",
            "NumpadDivide",
            "NumpadEnter",
            "NumpadMultiply",
            "NumpadSubtract",
        ]
        .map(String::from)
        .into();
        codes.extend(('A'..='Z').map(|c| format!("Key{c}")));
        codes.extend((0..10).flat_map(|n| [format!("Digit{n}"), format!("Numpad{n}")]));
        codes.extend((1..=24).map(|n| format!("F{n}")));
        if cfg!(windows) {
            codes.retain(|code| code != "NumpadEnter");
        }
        for code in codes {
            let found = recorded(Press {
                shift: true,
                meta: true,
                ..press(&code)
            });
            let read: Result<global_hotkey::hotkey::HotKey, _> = found.chord.parse();
            assert!(read.is_ok(), "{code} gave {}", found.chord);
        }
    }
}

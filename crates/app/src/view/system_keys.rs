//! The hotkeys that work in every app: what they should be, what does not work, and what they do. And the
//! keys of the window that a text field does not get.

use super::{Call, MOVES, View, WIN_V, sentence};
use crate::commands::Here;
use crate::health::{self, HotkeyFault, Unlogged, WhyNoHotkey};
use crate::help;
use crate::hotkeys::{self, Hotkeys, Press, Problem, Refusal, Slot, System, Target};
use crate::keymap::window_warning;
use crate::lang::Lang;
use crate::notice_queue::Cause;
use crate::preview::hidden_line;
use crate::screens::News;
use crate::screens::keys::Keys;
use crate::settings::{CommandHotkey, Settings};
use crate::startup::{WIN_V_GIVEN_BACK, win_v_failed};
use crate::worker::Job;
use hoardling_core::{App, AppList, GroupId, HotkeyTarget, Row, Store};
use hoardling_sys::{Error, Platform};
use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;
use std::slice;

/// A clip or a group that has a hotkey.
#[derive(Clone, PartialEq)]
pub struct Owner {
    pub target: Target,
    /// Empty when a person has nothing to call it by.
    pub title: String,
    pub keys: String,
}

impl Owner {
    /// For a clip that is to get one.
    pub(crate) fn of_clip(clip: &Row, hides: bool) -> Owner {
        Owner {
            target: Target::Clip(clip.id),
            title: title(clip, hides),
            keys: String::new(),
        }
    }
}

pub(super) struct SystemKeys {
    table: RefCell<Hotkeys>,
    /// As the history had them last. They stay while it is closed.
    owners: RefCell<Vec<Owner>>,
    /// How often they were changed here. What was read before the last change is old.
    changes: Cell<u32>,
    front: RefCell<App>,
    /// The app in front gets the keys itself.
    off: Cell<bool>,
    /// It has no place in the table, since Windows has to give it up first.
    win_v: RefCell<WinV>,
    /// What the person knows about those that do not work.
    told: RefCell<Vec<Missing>>,
}

impl Default for SystemKeys {
    fn default() -> SystemKeys {
        SystemKeys {
            table: RefCell::new(Hotkeys::new(hotkeys::printed)),
            owners: RefCell::default(),
            changes: Cell::default(),
            front: RefCell::default(),
            off: Cell::default(),
            win_v: RefCell::default(),
            told: RefCell::default(),
        }
    }
}

/// The entry of a hotkey that does not work, and what there is to say about it. All hotkeys of clips and
/// groups are one.
type Missing = (&'static str, String);

#[derive(Default)]
enum WinV {
    #[default]
    Off,
    /// It opens the window, or will once the person has signed in again.
    On,
    /// The app in front gets it.
    Lent,
    Failed(WhyNoHotkey),
}

pub(super) struct Registry<'a>(pub &'a dyn Platform);

impl System for Registry<'_> {
    fn set_hotkey(&self, id: u32, keys: &str) -> Result<(), Error> {
        self.0.set_hotkey(id, keys)
    }

    fn clear_hotkey(&self, id: u32) -> Result<(), Error> {
        self.0.clear_hotkey(id)
    }
}

impl View {
    pub(super) fn follow_keys(&self, old: &Settings, new: &Settings) {
        if old.win_v && !new.win_v {
            let cleared = self.platform.clear_hotkey(WIN_V);
            match self.platform.give_back_win_v().and(cleared) {
                Ok(()) => self.tell(Cause::WinV, WIN_V_GIVEN_BACK),
                Err(e) => self.tell(Cause::WinVNotChanged, &win_v_failed(&e)),
            }
            self.heard(health::Event::WinVWaits(false));
        }
        self.lend_keys();
        self.look_after_keys();
    }

    /// This app is in front now.
    pub fn on_app_in_front(self: &Rc<Self>, app: App) {
        self.system_keys.front.replace(app);
        if self.lend_keys() {
            self.follow(News::Hotkeys);
        }
        self.on_front();
    }

    /// Gives the hotkeys up while an app is in front that gets them itself, and takes them back after it.
    /// `false` when nothing changes.
    fn lend_keys(&self) -> bool {
        let list = AppList::new(&self.loaded.borrow().settings.hotkeys_off_in).0;
        let off = list.has(&self.system_keys.front.borrow());
        if self.system_keys.off.replace(off) == off {
            return false;
        }
        let registry = Registry(&*self.platform);
        let mut table = self.system_keys.table.borrow_mut();
        let problems = table.app_in_front(&registry, off);
        drop(table);
        self.look_after_win_v();
        self.tell_of_keys(self.report_keys(problems));
        true
    }

    /// The program that had a hotkey may have ended since.
    pub(super) fn look_after_keys(&self) {
        let problems = self.fill_keys();
        self.tell_of_keys(problems);
    }

    /// The system may have dropped them while the computer slept.
    pub(super) fn register_keys_again(self: &Rc<Self>) {
        for (id, why) in self.platform.register_again() {
            if id == WIN_V {
                self.system_keys.win_v.replace(WinV::Failed(why.into()));
            } else {
                self.system_keys.table.borrow_mut().refused(id, &why);
            }
        }
        let problems = self.fill_keys();
        self.end_mended_keys(&problems);
        self.follow(News::Hotkeys);
    }

    /// Registers what should be there and is not. Gives the sentences about those that do not work.
    pub(super) fn fill_keys(&self) -> Vec<Missing> {
        let wanted = self.wanted_keys();
        let registry = Registry(&*self.platform);
        let problems = self.system_keys.table.borrow_mut().fill(&registry, &wanted);
        self.look_after_win_v();
        self.report_keys(problems)
    }

    /// What a hotkey is recorded as, by its number.
    pub(super) fn keys_of_hotkey(&self, id: u32) -> Option<String> {
        if id == WIN_V {
            return Some("Win+V".into());
        }
        let table = self.system_keys.table.borrow();
        table.keys(table.target(id)?).map(str::to_string)
    }

    fn wanted_keys(&self) -> Vec<(Target, String)> {
        let owners = self.system_keys.owners.borrow();
        let stored = owners.iter().map(|o| (o.target.clone(), o.keys.clone()));
        hotkeys::wanted(&self.loaded.borrow().settings, stored)
    }

    /// After anything that can have changed the hotkeys of clips and groups.
    pub(super) fn look_up_owners(&self) {
        // The job would only say once more that the history is not open.
        if self.no_history.get() {
            return;
        }
        let changes = self.system_keys.changes.get();
        let hides = self.settings().hide_text;
        self.send(Job::Read(Box::new(move |store| {
            let found = store.map(|store| owners(store, hides));
            Box::new(move |view| {
                let is_new = changes == view.system_keys.changes.get();
                // A history that cannot be read is told of by the list.
                if let Some(Ok(found)) = found.filter(|_| is_new) {
                    view.take_owners(found);
                }
            })
        })));
    }

    fn take_owners(self: &Rc<Self>, found: Vec<Owner>) {
        if *self.system_keys.owners.borrow() != found {
            self.system_keys.owners.replace(found);
            self.look_after_keys();
            self.follow(News::Hotkeys);
        }
    }

    /// Another history can follow, or none for as long as it is locked.
    pub(super) fn forget_titles(&self) {
        for owner in self.system_keys.owners.borrow_mut().iter_mut() {
            owner.title.clear();
        }
        if let Some(page) = self.find_page::<Keys>(|_| true) {
            page.forget(self);
        }
    }

    /// The clips are to be hidden or shown from now on.
    pub(super) fn name_owners_again(&self) {
        // What is on its way still has the names from before.
        let changes = &self.system_keys.changes;
        changes.set(changes.get() + 1);
        self.forget_titles();
        self.look_up_owners();
    }

    /// The clips and groups that have a hotkey.
    pub(crate) fn owners(&self) -> Vec<Owner> {
        self.system_keys.owners.borrow().clone()
    }

    /// Nobody may hold on to it while something can change.
    pub(crate) fn hotkeys(&self) -> Ref<'_, Hotkeys> {
        self.system_keys.table.borrow()
    }

    /// Gives a row these keys, with `replace` also if others have them, and saves it. Those that lost
    /// them are returned. After a refusal the row still has its old ones.
    pub(crate) fn give_key(
        self: &Rc<Self>,
        slot: &Slot,
        keys: &str,
        replace: bool,
    ) -> Result<Vec<Slot>, Refusal> {
        let mut settings = self.settings();
        let registry = Registry(&*self.platform);
        let mut table = self.system_keys.table.borrow_mut();
        let given = table.assign(&registry, &mut settings.keys, slot, keys, replace);
        drop(table);
        match given {
            Ok(mut changed) => {
                changed.push(slot.clone());
                self.save_keys(settings, &changed);
                changed.pop();
                Ok(changed)
            }
            Err(why) => {
                // The one that has them can have lost them all the same.
                self.report_keys(Vec::new());
                Err(why)
            }
        }
    }

    /// Takes the keys from a row and saves it. The system may not give them back.
    pub(crate) fn take_key(self: &Rc<Self>, slot: &Slot) -> Option<Problem> {
        let mut settings = self.settings();
        let problem = match slot {
            Slot::Hotkey(target) => {
                let registry = Registry(&*self.platform);
                let mut table = self.system_keys.table.borrow_mut();
                table.remove(&registry, target)
            }
            Slot::Window(id) => {
                // Only a new key can be refused.
                let _ = settings.keys.bind(id, None);
                None
            }
        };
        self.save_keys(settings, slice::from_ref(slot));
        if let Some(problem) = &problem {
            self.report_keys(vec![problem.clone()]);
        }
        problem
    }

    /// Saves what the table has for these. The one that gets keys comes last, since the history gives none
    /// to two.
    fn save_keys(self: &Rc<Self>, mut settings: Settings, changed: &[Slot]) {
        let mut stored = Vec::new();
        for slot in changed {
            let Slot::Hotkey(target) = slot else { continue };
            let keys = self.hotkeys().keys(target).map(str::to_string);
            match target {
                Target::Window => settings.hotkey = keys.unwrap_or_default(),
                Target::Command(id) => set_command(&mut settings.command_hotkeys, id, keys),
                Target::Clip(id) => stored.push((HotkeyTarget::Clip(*id), keys)),
                Target::Group(id) => stored.push((HotkeyTarget::Group(GroupId(*id)), keys)),
            }
        }
        self.store_keys(stored);
        if settings == self.settings() {
            self.look_after_keys();
        } else {
            self.change_settings(settings);
        }
    }

    fn store_keys(&self, changed: Vec<(HotkeyTarget, Option<String>)>) {
        if changed.is_empty() {
            return;
        }
        let mut owners = self.system_keys.owners.borrow_mut();
        for (target, keys) in &changed {
            let target = target_of(*target);
            let at = owners.iter().position(|owner| owner.target == target);
            match (at, keys) {
                (Some(at), Some(keys)) => owners[at].keys = keys.clone(),
                (Some(at), None) => drop(owners.remove(at)),
                (None, Some(keys)) => owners.push(Owner {
                    target,
                    title: String::new(),
                    keys: keys.clone(),
                }),
                (None, None) => {}
            }
        }
        drop(owners);
        let changes = &self.system_keys.changes;
        changes.set(changes.get() + 1);
        let work = Job::With(Box::new(move |store| {
            let mut changed = changed.iter();
            let saved = changed.try_for_each(|(to, keys)| store.set_hotkey(*to, keys.as_deref()));
            Box::new(move |view| {
                if let Err(e) = saved {
                    let why = e.to_string();
                    let said = view.lang().say("keys.not-saved", &[("why", &why)]);
                    view.tell(Cause::NotDone, &said);
                }
                view.follow(News::Hotkeys);
            })
        }));
        // What the history says counts again.
        let refused: Call = Box::new(|view| view.follow(News::Hotkeys));
        self.send(Job::OrElse(Box::new(work), refused));
    }

    /// A hotkey of the table was pressed, in whatever app.
    pub(super) fn on_hotkey(self: &Rc<Self>, id: u32) {
        // What runs now can change the table.
        let target = self.system_keys.table.borrow().target(id).cloned();
        match target {
            Some(Target::Command(id)) => self.run_from_anywhere(&id),
            Some(Target::Clip(id)) => self.run_for("paste", move |store| store.row(id)),
            Some(group @ Target::Group(id)) => self.show_group(GroupId(id), &self.title_of(&group)),
            // The number of the window has been dealt with.
            Some(Target::Window) | None => {}
        }
    }

    fn title_of(&self, target: &Target) -> String {
        let owners = self.system_keys.owners.borrow();
        let owner = owners.iter().find(|owner| owner.target == *target);
        owner.map_or_else(String::new, |owner| owner.title.clone())
    }

    fn run_from_anywhere(self: &Rc<Self>, id: &str) {
        if self.run(id, false) {
            return;
        }
        if self.is_open() && !self.behind.get() {
            return self.tell_nothing_to_do(id);
        }
        // Nobody can have marked a clip, so it is for the last one, such as a text tool.
        self.run_for(id, |store| Ok(store.recent(1, None)?.pop()));
    }

    /// Runs a command for a clip that has to be looked up first.
    fn run_for(
        &self,
        id: &str,
        find: impl FnOnce(&Store) -> Result<Option<Row>, hoardling_core::Error> + Send + 'static,
    ) {
        let id = id.to_string();
        self.find_out(find, move |view, row| {
            let here = Here {
                clips: row.into_iter().collect(),
                ..Here::default()
            };
            if !view.run_on(&id, &here) {
                view.tell_nothing_to_do(&id);
            }
        });
    }

    /// Looks something up in the history. That it is not open or cannot be read is told.
    pub(crate) fn find_out<T: Send + 'static>(
        &self,
        find: impl FnOnce(&Store) -> Result<T, hoardling_core::Error> + Send + 'static,
        then: impl FnOnce(&Rc<View>, T) + Send + 'static,
    ) {
        self.send(Job::Read(Box::new(move |store| {
            let found = store.map(find);
            Box::new(move |view| match found {
                Some(Ok(found)) => then(view, found),
                Some(Err(e)) => view.tell(Cause::NotDone, &sentence(&e.to_string())),
                None => {}
            })
        })));
    }

    fn tell_nothing_to_do(&self, id: &str) {
        let lang = self.lang();
        let command = hotkeys::command_name(id, &lang).unwrap_or_else(|| id.into());
        self.tell(
            Cause::CommandRefused,
            &lang.say("keys.nothing-to-do", &[("command", &command)]),
        );
    }

    /// A key that text fields edit with goes to the command that a person gave it to, as its recorder has
    /// said. The field gets it where that command means nothing.
    pub(super) fn run_given_key(self: &Rc<Self>, press: Press, repeat: bool) -> bool {
        let given = hotkeys::window_chord(press).and_then(|chord| {
            let keys = &self.loaded.borrow().settings.keys;
            let id = keys.command(&chord)?;
            window_warning(id, &chord).map(|_| id.to_string())
        });
        given.is_some_and(|id| repeat && !MOVES.contains(&id.as_str()) || self.run(&id, repeat))
    }

    fn look_after_win_v(&self) {
        let wanted = self.loaded.borrow().settings.win_v;
        let off = self.system_keys.off.get();
        // Not borrowed while the system is asked.
        let now = self.system_keys.win_v.take();
        let (next, done) = match now {
            _ if !wanted => (WinV::Off, Ok(())),
            WinV::On if off => (WinV::Lent, self.platform.clear_hotkey(WIN_V)),
            now if off => (now, Ok(())),
            WinV::On => (WinV::On, Ok(())),
            WinV::Lent => (WinV::On, self.take_win_v_back()),
            WinV::Off | WinV::Failed(_) => (WinV::On, self.take_win_v()),
        };
        let next = done.map_or_else(|why| WinV::Failed(why.into()), |()| next);
        self.system_keys.win_v.replace(next);
    }

    /// Without a word about the next sign-in, which was told when it was taken first.
    fn take_win_v_back(&self) -> Result<(), Error> {
        if self.platform.take_win_v()? {
            self.platform.set_hotkey(WIN_V, "Win+V")?;
        }
        Ok(())
    }

    /// Tells the status about these and all others that do not work.
    fn report_keys(&self, mut problems: Vec<Problem>) -> Vec<Missing> {
        problems.extend(self.system_keys.table.borrow().problems());
        let (lang, wanted) = (self.lang(), self.wanted_keys());
        let problems = problems.into_iter();
        let mut faults: Vec<_> = problems.map(|p| fault(&p, &wanted, &lang)).collect();
        if let WinV::Failed(why) = &*self.system_keys.win_v.borrow() {
            faults.push(HotkeyFault {
                command: "win-v".into(),
                keys: Unlogged("Win+V".into()),
                why: why.clone(),
            });
        }
        self.heard(health::Event::Hotkeys(faults));
        let health = self.health.borrow();
        let mut missing: Vec<Missing> = Vec::new();
        for problem in &health.status().hotkeys {
            let entry = match problem {
                health::Problem::Hotkey(fault) => help::entry(&fault.command),
                _ => None,
            };
            let id = entry.map_or("hotkeys", |entry| entry.id);
            let said = format!("{} {}", problem.sentence(&lang), problem.todo(&lang));
            match missing.iter_mut().find(|one| one.0 == id) {
                Some((_, text)) => *text = format!("{text} {said}"),
                None => missing.push((id, said)),
            }
        }
        missing
    }

    /// Says nothing twice.
    fn tell_of_keys(&self, problems: Vec<Missing>) {
        self.end_mended_keys(&problems);
        let told = self.system_keys.told.replace(problems.clone());
        for problem in problems.iter().filter(|p| !told.contains(p)) {
            self.tell(Cause::Hotkey(problem.0), &problem.1);
        }
    }

    /// One that is lost again later is news.
    fn end_mended_keys(&self, problems: &[Missing]) {
        self.system_keys.told.borrow_mut().retain(|(id, _)| {
            let stays = problems.iter().any(|problem| problem.0 == *id);
            if !stays {
                self.end_notice(Cause::Hotkey(id));
            }
            stays
        });
    }
}

fn owners(store: &Store, hides: bool) -> Result<Vec<Owner>, hoardling_core::Error> {
    let hotkeys = store.hotkeys()?;
    if hotkeys.is_empty() {
        return Ok(Vec::new());
    }
    let groups = store.groups()?;
    let mut owners = Vec::new();
    for (keys, owner) in hotkeys {
        let title = match owner {
            HotkeyTarget::Clip(id) => store.row(id)?.map(|row| title(&row, hides)),
            HotkeyTarget::Group(id) => {
                let group = groups.iter().find(|group| group.id == id);
                group.map(|group| group.name.clone())
            }
        };
        owners.push(Owner {
            target: target_of(owner),
            title: title.unwrap_or_default(),
            keys,
        });
    }
    Ok(owners)
}

fn target_of(owner: HotkeyTarget) -> Target {
    match owner {
        HotkeyTarget::Clip(id) => Target::Clip(id),
        HotkeyTarget::Group(id) => Target::Group(id.0),
    }
}

/// It keeps its place, since of two with the same keys the first one gets them.
fn set_command(hotkeys: &mut Vec<CommandHotkey>, id: &str, keys: Option<String>) {
    let at = hotkeys.iter().position(|hotkey| hotkey.command == id);
    hotkeys.retain(|hotkey| hotkey.command != id);
    if let Some(keys) = keys {
        let command = id.to_string();
        hotkeys.insert(at.unwrap_or(hotkeys.len()), CommandHotkey { command, keys });
    }
}

/// What a sentence calls a clip.
fn title(row: &Row, hides: bool) -> String {
    const MOST: usize = 40;
    if hides {
        return hidden_line(row);
    }
    if let Some(title) = &row.title {
        return title.clone();
    }
    let mut start: String = row.preview.chars().take(MOST).collect();
    if row.preview.chars().nth(MOST).is_some() {
        start.push('…');
    }
    start
}

fn fault(problem: &Problem, wanted: &[(Target, String)], lang: &Lang) -> HotkeyFault {
    let command = match &problem.target {
        Target::Window => "hotkey".into(),
        Target::Command(id) => id.clone(),
        Target::Clip(id) => format!("clip {}", id.0),
        Target::Group(id) => format!("group {id}"),
    };
    let keys = match &problem.why {
        // Nobody wants them any more.
        Refusal::NotReleased { keys } => hotkeys::localized(keys, lang),
        // Of two for one command it is the second that does not work.
        _ => {
            let own = wanted.iter().rfind(|(target, _)| *target == problem.target);
            let name =
                |keys: &str| hotkeys::localized(&hotkeys::name(keys, hotkeys::printed), lang);
            own.map(|(_, keys)| name(keys)).unwrap_or_default()
        }
    };
    let why = match &problem.why {
        Refusal::OtherProgram { .. } | Refusal::Used { .. } | Refusal::Twice { .. } => {
            WhyNoHotkey::Taken
        }
        Refusal::Reserved { .. } => WhyNoHotkey::Reserved,
        why @ (Refusal::System { .. }
        | Refusal::StillHeld { .. }
        | Refusal::Lost { .. }
        | Refusal::NotReleased { .. }) => WhyNoHotkey::Other(Unlogged(why.sentence(lang))),
        _ => WhyNoHotkey::NotAKey,
    };
    HotkeyFault {
        command,
        keys: Unlogged(keys),
        why,
    }
}

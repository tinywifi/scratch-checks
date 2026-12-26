//! The groups: the screen, and what the rest of the window shows of them. The rules are in
//! `groups_view`. Every change is decided and made in one job, on groups read in that job.

use super::{Head, News, Page};
use crate::cues;
use crate::direction::is_rtl;
use crate::groups_view::{
    self as gv, Change, Choice, Chosen, Command, Label, MAX_NAME, Named, Pick, Say, Step, Target,
    Then,
};
use crate::help;
use crate::lang::Lang;
use crate::listing::Place;
use crate::notice_queue::Cause;
use crate::view::{Call, View};
use crate::worker::Job;
use crate::{
    Clips, Frame, GroupAction, GroupStep, Help, Hit, KeyHint, MainWindow, PickRow, Screen,
};
use hoardling_core::{GroupId, Row};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

/// What the window holds of the groups while no screen of them is open.
#[derive(Default)]
pub(crate) struct Shown {
    /// The name of the open group, to notice that the id has become another group, as after a restore.
    /// `Clips.place` says which one is open, and nobody has asked for its name yet while this is `None`.
    open_name: RefCell<Option<String>>,
    /// What the footer says as long as new clips go into a group.
    footer: RefCell<String>,
}

impl Shown {
    /// Lists the clips of this group from now on, or all clips.
    pub(crate) fn open(&self, window: &MainWindow, id: Option<GroupId>, name: String) {
        let place = id.map_or("all".into(), |id| id.0.to_string());
        window.global::<Clips>().set_place(place.into());
        // It is not known while the history is closed.
        self.open_name
            .replace(id.filter(|_| !name.is_empty()).map(|_| name));
    }

    pub(crate) fn close(&self, window: &MainWindow, lang: &Lang) {
        self.open(window, None, String::new());
        self.label(window, lang);
    }

    pub(crate) fn footer(&self) -> Option<String> {
        let footer = self.footer.borrow();
        (!footer.is_empty()).then(|| footer.clone())
    }

    /// Says in the search field and in an empty list that only one group is shown.
    pub(crate) fn label(&self, window: &MainWindow, lang: &Lang) {
        let clips = window.global::<Clips>();
        let place = clips.get_place();
        let (hint, empty) = if let Place::Group(_) = Place::of(&place) {
            let listed = clips.get_places().iter().find(|listed| listed.id == place);
            let name = listed.map_or_else(
                || self.open_name.borrow().clone().unwrap_or_default(),
                |listed| listed.label.into(),
            );
            let hint = lang.say("groups.search-in", &[("group", &name)]);
            (hint, lang.say("groups.no-clips", &[]))
        } else {
            Default::default()
        };
        window.global::<Frame>().set_hint(hint.into());
        window.set_empty_text(empty.into());
    }
}

/// What to do on groups that were read just now.
enum Ask {
    /// Nothing: only read them.
    Read,
    Start(Command, Vec<Row>),
    Picked(Pick, Target),
    Named(Named, String),
    Answered(GroupId, Vec<Say>, bool),
}

/// What came out of it.
struct Done {
    groups: gv::Groups,
    chosen: Chosen,
    /// The step to show, or why there is none. `None` after a change and after a plain read.
    step: Result<Option<Step>, Say>,
    change: Option<Change>,
    deleted: Option<Say>,
    lost: Option<Say>,
    /// The store did not take the change.
    failed: Option<String>,
}

fn read(store: &hoardling_core::Store, lang: &Lang) -> Result<gv::Groups, String> {
    let groups = store.groups().map_err(|e| e.to_string())?;
    Ok(gv::Groups::new(groups, &gv::no_name().text(lang)))
}

/// Sends the job. `then` runs on the UI thread, whether the screen is still open or not. When the
/// job was refused, that is told and `refused` runs in its place.
fn job(
    view: &View,
    ask: Ask,
    marked: Option<GroupId>,
    refused: Option<Call>,
    then: impl FnOnce(&Rc<View>, Done) + Send + 'static,
) {
    let (lang, open) = (view.lang(), view.open_group());
    let work = Job::Group(Box::new(move |store, collects| {
        let outcome = read(store, &lang).and_then(|before| {
            let chosen = Chosen {
                open,
                collects: *collects,
                group: marked,
                ..Chosen::default()
            };
            let step = match ask {
                Ask::Read => Ok(None),
                Ask::Start(command, clips) => before.start(command, &clips).map(Some),
                Ask::Picked(pick, target) => before.picked(&pick, &target).map(Some),
                Ask::Named(then, typed) => {
                    let change = before.named(&then, &typed);
                    change.map(|change| Some(Step::Do(change)))
                }
                Ask::Answered(id, shown, with_clips) => {
                    before.answered(id, &shown, with_clips).map(Some)
                }
            };
            let mut done = Done {
                chosen,
                step,
                change: None,
                deleted: None,
                lost: None,
                failed: None,
                groups: before,
            };
            if let Ok(Some(Step::Do(change))) = &done.step {
                let change = change.clone();
                done.step = Ok(None);
                match change.apply(store) {
                    Ok(added) => {
                        let now = read(store, &lang)?;
                        let next = gv::after(&change, added, &done.groups, &now, &[], &done.chosen);
                        done.deleted = done.groups.deleted(&change);
                        done.lost = gv::active_lost(&change, &done.chosen, &next);
                        *collects = next.collects;
                        (done.chosen, done.groups) = (next, now);
                        done.change = Some(change);
                    }
                    Err(hoardling_core::Error::Missing) => {
                        done.step = Err(Say::new("group-gone"));
                    }
                    Err(e) => done.failed = Some(e.to_string()),
                }
            }
            // Another program can have removed one.
            if collects.is_some_and(|id| done.groups.name(id).is_none()) {
                *collects = None;
                done.lost = Some(Say::new("group-active-deleted"));
            }
            done.chosen.collects = *collects;
            Ok(done)
        });
        let changed = matches!(&outcome, Ok(done) if done.change.is_some());
        let call: Call = Box::new(move |view| match outcome {
            Ok(done) => then(view, done),
            Err(why) => view.tell(
                Cause::NotDone,
                &format!("The groups could not be read: {why}."),
            ),
        });
        (call, changed)
    }));
    view.send(match refused {
        Some(refused) => Job::OrElse(Box::new(work), refused),
        None => work,
    });
}

/// Takes over what is so now, for the list, the footer and the settings. Says what a person has to
/// know, also when the screen was left.
fn take_over(view: &Rc<View>, done: &Done) {
    let lang = view.lang();
    let shown = &view.groups;
    let before = (view.open_group(), shown.open_name.borrow().clone());
    let window = view.window();
    // Only these say which group is open. Another change was asked for with the group that was open
    // then, and a window that was put away since shows all clips.
    let opens = matches!(
        done.change,
        Some(Change::Open(_) | Change::Delete { .. })
            | Some(Change::Add {
                then: Then::Open,
                ..
            })
    );
    if let Some(window) = &window {
        if opens && view.is_open() && done.chosen.open != before.0 {
            shown.open(window, done.chosen.open, String::new());
        }
        if let Some(id) = view.open_group() {
            // After a change of the person's own the id is the same group, maybe under a new name.
            let own = done.change.is_some() && done.chosen.open == Some(id);
            let same = |name: &str| before.1.as_deref().is_none_or(|before| before == name);
            match done.groups.name(id) {
                Some(name) if own || same(name) => {
                    shown.open_name.replace(Some(name.to_string()));
                }
                _ => shown.open(window, None, String::new()),
            }
        }
        if done.change.is_some() && view.page().is_some() {
            // The next list brings them as they are now, also with a search.
            window.global::<Clips>().set_places(ModelRc::default());
        }
    }
    let footer = done.groups.footer(done.chosen.collects);
    let footer = footer.map_or_else(String::new, |say| say.text(&lang));
    shown.footer.replace(footer);

    let mut settings = view.settings();
    let collects = done.chosen.collects;
    let path = collects.map_or_else(Vec::new, |id| done.groups.path(id));
    let mut missing = None;
    let turned_off = matches!(done.change, Some(Change::Collect(None)));
    if collects.is_none() && !turned_off && done.lost.is_none() {
        missing = done.groups.at_start(&settings.active_group).err();
    }
    // A path that still leads to a group is left to the worker: a job may be on its way.
    let forget = missing.is_some() || done.lost.is_some() || turned_off;
    if (collects.is_some() || forget) && settings.active_group != path {
        settings.active_group = path;
        view.change_settings(settings);
    }
    if let Some(say) = &done.deleted {
        view.tell(Cause::Done, &say.text(&lang));
    }
    if let Some(say) = done.lost.as_ref().or(missing.as_ref()) {
        view.tell(Cause::Groups, &say.text(&lang));
    }
    if let Some(e) = &done.failed {
        view.tell(
            Cause::NotDone,
            &format!("The groups could not be changed: {e}."),
        );
    }
    if matches!(done.change, Some(Change::Delete { .. })) {
        view.follow(News::Hotkeys);
    }
    if before.0 != view.open_group() {
        view.shows_other_group();
    } else if let Some(window) = window.filter(|_| view.shown() == Screen::Clips) {
        shown.label(&window, &lang);
    }
    view.keys_changed();
}

/// Looks whether the groups that the window holds on to are still there.
pub(crate) fn check(view: &View) {
    job(view, Ask::Read, None, None, |view, done| {
        take_over(view, &done)
    });
}

/// "Take out of the group", which has no screen.
pub(crate) fn leave_group(view: &View, clips: Vec<Row>) {
    job(
        view,
        Ask::Start(Command::Leave, clips),
        None,
        None,
        |view, done| {
            take_over(view, &done);
            match &done.step {
                Err(why) => view.tell(Cause::CommandRefused, &why.text(&view.lang())),
                // The clips on the screen say which group they are in.
                Ok(_) => view.follow(News::Clips),
            }
        },
    );
}

struct State {
    groups: Option<gv::Groups>,
    open: Option<GroupId>,
    collects: Option<GroupId>,
    pick: Pick,
    /// The group to start the list on.
    start: Option<GroupId>,
    /// What the name that is asked for is for.
    then: Named,
    /// The group and the question that was shown for it.
    asked: (GroupId, Vec<Say>),
    typed: String,
    /// What each row stands for, by its id.
    targets: HashMap<String, Target>,
}

/// One screen, started by one command.
pub struct Groups {
    command: Command,
    /// The clips that were marked when it was asked for.
    clips: Vec<Row>,
    state: RefCell<State>,
    rows: Rc<VecModel<PickRow>>,
    actions: Rc<VecModel<GroupAction>>,
    /// A job that acts is under way. Until it is done, nothing else is asked for.
    busy: Cell<bool>,
}

impl Default for Groups {
    fn default() -> Groups {
        Groups::on(Command::Open, Vec::new())
    }
}

impl Groups {
    pub fn on(command: Command, clips: Vec<Row>) -> Groups {
        Groups {
            command,
            clips,
            state: RefCell::new(State {
                groups: None,
                open: None,
                collects: None,
                pick: Pick::Open,
                start: None,
                then: Named::New(None),
                asked: (GroupId(0), Vec::new()),
                typed: String::new(),
                targets: HashMap::new(),
            }),
            rows: Rc::default(),
            actions: Rc::default(),
            busy: Cell::default(),
        }
    }

    /// Asks the store, unless something that acts is still under way.
    fn ask(self: &Rc<Self>, view: &Rc<View>, ask: Ask, marked: Option<GroupId>) {
        if self.busy.replace(true) {
            return;
        }
        let Some(serial) = view.serial(&**self) else {
            return;
        };
        let refused: Call = Box::new(move |view| {
            if let Some(page) = view.still_open::<Groups>(serial) {
                page.busy.set(false);
            }
        });
        job(view, ask, marked, Some(refused), move |view, done| {
            take_over(view, &done);
            let page = view.still_open::<Groups>(serial);
            match page.zip(view.window()) {
                Some((page, window)) => page.done(view, &window, done),
                None => {
                    if let Err(why) = &done.step {
                        view.tell(Cause::CommandRefused, &why.text(&view.lang()));
                    }
                }
            }
        });
    }

    /// After `take_over`, which knows whether the open group is still the one it was.
    fn hold(&self, view: &View, done: &Done) {
        let mut state = self.state.borrow_mut();
        state.open = view.open_group();
        state.collects = done.chosen.collects;
    }

    /// The answer to what this page asked for.
    fn done(self: &Rc<Self>, view: &Rc<View>, window: &MainWindow, mut done: Done) {
        self.busy.set(false);
        self.hold(view, &done);
        let (change, step) = (done.change.take(), done.step);
        let next = done.chosen.group;
        self.state.borrow_mut().groups = Some(done.groups);
        match (change, step) {
            (Some(change), _) => self.changed(view, window, &change, next),
            (None, Ok(Some(step))) => self.go_on(view, window, step),
            (None, Err(why)) => self.refused(view, window, why),
            (None, Ok(None)) => self.refresh(view, window),
        }
    }

    fn changed(
        &self,
        view: &Rc<View>,
        window: &MainWindow,
        change: &Change,
        next: Option<GroupId>,
    ) {
        let screen = window.global::<crate::Groups>();
        let leaves = match change {
            Change::Open(_) | Change::Collect(_) | Change::SetGroup { .. } => true,
            Change::Add { then, .. } => *then != Then::Nothing,
            _ => false,
        };
        if leaves {
            return view.go(Screen::Clips, "");
        }
        screen.set_step(GroupStep::Pick);
        let pick = self.state.borrow().pick.clone();
        if matches!(pick, Pick::NewParent | Pick::MoveInto(_)) {
            self.show_list(view, window, Pick::Open, next);
        } else {
            self.fill(view, window, next.map(|id| id.0.to_string()), false);
        }
    }

    fn refused(&self, view: &Rc<View>, window: &MainWindow, why: Say) {
        // These two are about the clips, and there is no list of groups for them.
        if matches!(why.key, "group-no-clip" | "group-not-grouped") {
            view.go(Screen::Clips, "");
            return view.tell(Cause::CommandRefused, &why.text(&view.lang()));
        }
        let screen = window.global::<crate::Groups>();
        if screen.get_step() != GroupStep::Pick {
            screen.set_step(GroupStep::Pick);
        }
        self.refresh(view, window);
        screen.set_notice(why.text(&view.lang()).into());
    }

    fn go_on(&self, view: &Rc<View>, window: &MainWindow, step: Step) {
        match step {
            Step::Pick(pick) => self.show_list(view, window, pick, None),
            Step::Name { then, start } => self.ask_name(view, window, then, &start),
            Step::Ask { question, id } => self.ask_delete(view, window, id, question),
            // The job has made it.
            Step::Do(_) => {}
        }
    }

    /// Another list of groups to pick from. The search starts anew.
    fn show_list(&self, view: &Rc<View>, window: &MainWindow, pick: Pick, start: Option<GroupId>) {
        let lang = view.lang();
        let screen = window.global::<crate::Groups>();
        let hint = {
            let mut state = self.state.borrow_mut();
            state.pick = pick.clone();
            state.start = start;
            state.typed.clear();
            pick.hint().text(&lang)
        };
        window.global::<Frame>().set_hint(hint.into());
        window.invoke_write_query("".into());
        screen.set_step(GroupStep::Pick);
        self.fill(view, window, Some(String::new()), false);
    }

    /// Fills the list. `wanted` is the row to mark, or the one that is marked now.
    fn fill(&self, view: &View, window: &MainWindow, wanted: Option<String>, typing: bool) {
        let lang = view.lang();
        let screen = window.global::<crate::Groups>();
        let (rows, targets, best, nothing, title) = {
            let state = self.state.borrow();
            let Some(groups) = &state.groups else { return };
            let chosen = Chosen {
                open: state.open,
                collects: state.collects,
                ..Chosen::default()
            };
            let choices = groups.choices(&state.pick, &state.typed, &chosen);
            let searching = !state.typed.trim().is_empty();
            let mut rows: Vec<PickRow> = choices
                .iter()
                .map(|choice| row(choice, searching, &lang))
                .collect();
            // The groups themselves, below what is only a way out or a new one.
            if let Some(at) = rows.iter().position(|row| !row.number.is_empty())
                && at > 0
            {
                rows[at].line_above = true;
            }
            let targets: HashMap<String, Target> = rows
                .iter()
                .zip(&choices)
                .map(|(row, choice)| (row.id.to_string(), choice.target.clone()))
                .collect();
            let is = |group: GroupId| {
                choices
                    .iter()
                    .position(|c| c.target == Target::Group(group))
            };
            let best = if searching {
                let group = |c: &Choice| matches!(c.target, Target::Group(_));
                choices.iter().position(group)
            } else {
                state.start.or(state.open).and_then(is)
            };
            let nothing = groups.nothing(&state.pick).text(&lang);
            let title = groups.title(&state.pick).text(&lang);
            (rows, targets, best.unwrap_or(0), nothing, title)
        };
        let marked = wanted.unwrap_or_else(|| screen.get_marked_id().into());
        let at = rows.iter().position(|row| row.id == marked.as_str());
        screen.set_deepest(rows.iter().map(|row| row.depth).max().unwrap_or(0));
        screen.set_nothing(nothing.into());
        if screen.get_step() == GroupStep::Pick {
            screen.set_title(title.into());
        }
        self.state.borrow_mut().targets = targets;
        self.rows.set_vec(rows);
        screen.invoke_settle(at.map_or(-1, |at| at as i32), best as i32, typing);
    }

    /// The groups can be others than on the screen.
    fn refresh(&self, view: &Rc<View>, window: &MainWindow) {
        let screen = window.global::<crate::Groups>();
        let (gone, pick) = {
            let state = self.state.borrow();
            let Some(groups) = &state.groups else { return };
            let about = match (screen.get_step(), &state.pick, state.then) {
                (GroupStep::Ask, ..) => Some(state.asked.0),
                (GroupStep::Name, _, Named::Rename(id)) => Some(id),
                (GroupStep::Name, _, Named::New(parent)) => parent,
                (GroupStep::Pick, Pick::MoveInto(id), _) => Some(*id),
                _ => None,
            };
            let gone = about.is_some_and(|id| groups.name(id).is_none());
            (gone, state.pick.clone())
        };
        if !gone {
            return self.fill(view, window, None, false);
        }
        if matches!(pick, Pick::MoveInto(_)) {
            self.show_list(view, window, Pick::Open, None);
        } else {
            screen.set_step(GroupStep::Pick);
            self.fill(view, window, None, false);
        }
        screen.set_notice(Say::new("group-gone").text(&view.lang()).into());
    }

    fn ask_name(&self, view: &Rc<View>, window: &MainWindow, then: Named, old: &str) {
        let lang = view.lang();
        let screen = window.global::<crate::Groups>();
        let title = {
            let mut state = self.state.borrow_mut();
            state.then = then;
            let title = state.groups.as_ref().map(|g| g.name_title(&then));
            title.map_or_else(String::new, |say| say.text(&lang))
        };
        let renames = matches!(then, Named::Rename(_));
        let done = if renames {
            "groups.rename"
        } else {
            "groups.make"
        };
        screen.set_done(Help {
            label: lang.say(done, &[]).into(),
            ..Help::default()
        });
        screen.set_refusal("".into());
        screen.set_title(title.into());
        screen.set_old_name(old.into());
        screen.set_step(GroupStep::Name);
        view.keys_changed();
    }

    fn ask_delete(&self, view: &Rc<View>, window: &MainWindow, id: GroupId, question: Vec<Say>) {
        let lang = view.lang();
        let screen = window.global::<crate::Groups>();
        let (title, clips) = {
            let mut state = self.state.borrow_mut();
            state.asked = (id, question.clone());
            let Some(groups) = &state.groups else { return };
            (groups.delete_title(id).text(&lang), groups.clips(id))
        };
        // The last two say what the two answers do.
        let Some((sentences, [keep, delete])) = question
            .len()
            .checked_sub(2)
            .map(|at| question.split_at(at))
        else {
            return;
        };
        let answer = |key: &str, text: &Say| Help {
            label: lang.count(key, clips, &[]).into(),
            description: text.text(&lang).into(),
            cost: SharedString::new(),
        };
        screen.set_keep_clips(answer("groups.keep-clips", keep));
        screen.set_delete_clips(answer("groups.delete-clips", delete));
        let sentences = sentences.iter().map(|say| say.text(&lang).into());
        screen.set_question(ModelRc::new(VecModel::from(
            sentences.collect::<Vec<SharedString>>(),
        )));
        screen.set_title(title.into());
        screen.set_asked_id(id.0.to_string().into());
        screen.set_asked(screen.get_asked() + 1);
        screen.set_step(GroupStep::Ask);
        view.keys_changed();
    }

    /// Out of a name or a question, back to the list.
    fn back_to_list(&self, view: &Rc<View>, window: &MainWindow) {
        window.global::<crate::Groups>().set_step(GroupStep::Pick);
        self.fill(view, window, None, false);
        view.keys_changed();
    }

    fn target(&self, id: &str) -> Option<Target> {
        self.state.borrow().targets.get(id).cloned()
    }

    /// What can be done with a row: what Enter does, and in the list of all groups the rest.
    fn actions_for(&self, view: &View, id: &str) -> Vec<GroupAction> {
        let lang = view.lang();
        let keys = view.settings().keys;
        let state = self.state.borrow();
        if id.is_empty() {
            return Vec::new();
        }
        let action = |of: &str, label: Option<String>, key: &str| {
            let entry = help::entry(of)?;
            Some(GroupAction {
                id: of.into(),
                help: Help {
                    label: label.unwrap_or_else(|| lang.label(entry).into()).into(),
                    description: lang.text(entry).into(),
                    cost: SharedString::new(),
                },
                key: cues::key_hint(key, "", &keys).key,
            })
        };
        let say = |key: &str| lang.say(&format!("groups.do.{key}"), &[]);
        let (of, label) = match &state.pick {
            Pick::Open => ("open-group", say("open")),
            Pick::NewParent => ("new-group", say("inside")),
            Pick::Rename => ("rename-group", say("rename")),
            Pick::MoveWhich => ("move-group", say("move")),
            Pick::MoveInto(_) => ("move-group", say("into")),
            Pick::Delete => ("delete-group", say("delete")),
            Pick::MoveClips(ids) => {
                let count = lang.count("groups.do.clips", ids.len() as u64, &[]);
                ("move-to-group", count)
            }
            Pick::Active if id == "nowhere" => ("active-group", say("collect-nowhere")),
            Pick::Active => ("active-group", say("collect")),
        };
        let mut actions: Vec<GroupAction> = action(of, Some(label), "paste").into_iter().collect();
        if state.pick == Pick::Open && matches!(state.targets.get(id), Some(Target::Group(_))) {
            let rest = [
                ("new-group", "new-group"),
                ("rename-group", "rename-group"),
                ("move-group", "move-group"),
                ("delete-group", "delete"),
            ];
            actions.extend(rest.iter().filter_map(|(of, key)| action(of, None, key)));
        }
        actions
    }

    fn connect(self: &Rc<Self>, view: &Rc<View>, window: &MainWindow) {
        let screen = window.global::<crate::Groups>();
        let held = || {
            let (view, page) = (Rc::downgrade(view), Rc::downgrade(self));
            let window = window.as_weak();
            move || Some((view.upgrade()?, page.upgrade()?, window.upgrade()?))
        };
        let hold = held();
        screen.on_moved(move |id| {
            let Some((view, page, _)) = hold() else {
                return;
            };
            let wanted = page.actions_for(&view, &id);
            // Only what is another one, or a line in focus would lose it.
            if page.actions.iter().ne(wanted.iter().cloned()) {
                page.actions.set_vec(wanted);
            }
            view.keys_changed();
        });
        let hold = held();
        screen.on_chosen(move |id| {
            let Some((view, page, _)) = hold() else {
                return;
            };
            if let Some(target) = page.target(&id) {
                let pick = page.state.borrow().pick.clone();
                page.ask(&view, Ask::Picked(pick, target), None);
            }
        });
        let hold = held();
        screen.on_act(move |action, id| {
            let Some((view, page, window)) = hold() else {
                return;
            };
            let offered = page.actions_for(&view, &id);
            let Some(at) = offered.iter().position(|offer| offer.id == action) else {
                return;
            };
            let Some(target) = page.target(&id) else {
                return;
            };
            let group = match target {
                Target::Group(id) => Some(id),
                _ => None,
            };
            let pick = match (at, action.as_str()) {
                (0, _) => page.state.borrow().pick.clone(),
                (_, "new-group") => {
                    return page.show_list(&view, &window, Pick::NewParent, group);
                }
                (_, "rename-group") => Pick::Rename,
                (_, "move-group") => Pick::MoveWhich,
                _ => Pick::Delete,
            };
            page.ask(&view, Ask::Picked(pick, target), group);
        });
        let hold = held();
        screen.on_named(move |name| {
            let Some((view, page, window)) = hold() else {
                return false;
            };
            let screen = window.global::<crate::Groups>();
            if page.busy.get() {
                return false;
            }
            // Answered at once by the groups on the screen, and again in the job.
            let (then, taken) = {
                let state = page.state.borrow();
                let Some(groups) = &state.groups else {
                    return false;
                };
                (state.then, groups.named(&state.then, &name))
            };
            match taken {
                Ok(_) => {
                    screen.set_step(GroupStep::Pick);
                    page.ask(&view, Ask::Named(then, name.into()), None);
                    true
                }
                Err(why) => {
                    screen.set_refusal(why.text(&view.lang()).into());
                    false
                }
            }
        });
        let hold = held();
        screen.on_name_kept(move || {
            if let Some((view, page, window)) = hold() {
                page.back_to_list(&view, &window);
            }
        });
        let hold = held();
        screen.on_answered(move |_, with_clips| {
            let Some((view, page, _)) = hold() else {
                return;
            };
            let (id, shown) = page.state.borrow().asked.clone();
            page.ask(&view, Ask::Answered(id, shown, with_clips), Some(id));
        });
        let hold = held();
        screen.on_left(move || {
            if let Some((view, page, window)) = hold() {
                page.back_to_list(&view, &window);
            }
        });
    }
}

impl Page for Groups {
    fn head(&self, lang: &Lang) -> Head {
        Head::Search(self.state.borrow().pick.hint().text(lang))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        let lang = view.lang();
        let screen = window.global::<crate::Groups>();
        let say = |key: &str| SharedString::from(lang.say(&format!("groups.{key}"), &[]));
        screen.set_step(GroupStep::Pick);
        screen.set_notice("".into());
        screen.set_title("".into());
        screen.set_nothing("".into());
        screen.set_rows(self.rows.clone().into());
        screen.set_actions(self.actions.clone().into());
        screen.set_name(say("name"));
        screen.set_hint(say("hint"));
        screen.set_field(Help {
            label: say("field"),
            description: lang
                .say("groups.field-text", &[("max", &MAX_NAME.to_string())])
                .into(),
            cost: SharedString::new(),
        });
        screen.set_back(Help {
            label: say("back"),
            description: say("back-text"),
            cost: SharedString::new(),
        });
        self.connect(view, window);
        self.ask(view, Ask::Start(self.command, self.clips.clone()), None);
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        self.rows.clear();
        self.actions.clear();
        let screen = window.global::<crate::Groups>();
        screen.set_step(GroupStep::Pick);
        screen.set_notice("".into());
        screen.set_rows(ModelRc::default());
        screen.set_actions(ModelRc::default());
        screen.set_question(ModelRc::default());
        screen.set_old_name("".into());
        screen.set_title("".into());
    }

    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint> {
        let screen = window.global::<crate::Groups>();
        let lang = view.lang();
        let keys = view.settings().keys;
        let state = self.state.borrow();
        let hint = |id: &str, does: &str| {
            let does = lang.say(&format!("groups.key.{does}"), &[]);
            cues::key_hint(id, &does, &keys)
        };
        let mut hints = Vec::new();
        match screen.get_step() {
            GroupStep::Pick if !screen.get_marked_id().is_empty() => {
                let enter = match state.pick {
                    Pick::Open => "open",
                    Pick::MoveInto(_) | Pick::MoveClips(_) => "move",
                    _ => "choose",
                };
                hints.push(hint("paste", enter));
                let marked = screen.get_marked_id();
                let is_group = matches!(state.targets.get(marked.as_str()), Some(Target::Group(_)));
                if state.pick == Pick::Open && is_group {
                    hints.push(hint("rename-group", "rename"));
                    hints.push(hint("delete", "delete"));
                }
            }
            GroupStep::Name => {
                let renames = matches!(state.then, Named::Rename(_));
                hints.push(hint("paste", if renames { "rename" } else { "make" }));
            }
            _ => {}
        }
        hints.retain(|hint| !hint.key.is_empty());
        hints
    }

    fn escape(&self, window: &MainWindow) -> bool {
        let screen = window.global::<crate::Groups>();
        let asks = screen.get_step() != GroupStep::Pick;
        if asks {
            screen.invoke_left();
        }
        asks
    }

    fn typed(&self, view: &Rc<View>, window: &MainWindow, text: &str) {
        self.state.borrow_mut().typed = text.into();
        self.fill(view, window, None, true);
    }

    fn run(&self, window: &MainWindow, id: &str, held: bool) -> bool {
        let screen = window.global::<crate::Groups>();
        screen.invoke_run(id.into(), held)
    }

    fn follow(&self, view: &Rc<View>, _: &MainWindow, news: News) {
        if news != News::Clips || self.busy.get() {
            return;
        }
        let Some(serial) = view.serial(self) else {
            return;
        };
        job(view, Ask::Read, None, None, move |view, done| {
            take_over(view, &done);
            let page = view.still_open::<Groups>(serial);
            if let Some((page, window)) = page.zip(view.window())
                && !page.busy.get()
            {
                page.hold(view, &done);
                page.state.borrow_mut().groups = Some(done.groups);
                page.refresh(view, &window);
            }
        });
    }
}

/// The letters of a name that were typed, as the screen takes them.
fn hits(label: &str, marks: &[Range<usize>]) -> ModelRc<Hit> {
    let part =
        |from: usize, to: usize| label.chars().skip(from).take(to - from).collect::<String>();
    let hits = marks.iter().map(|mark| Hit {
        upto: part(0, mark.end).into(),
        text: part(mark.start, mark.end).into(),
    });
    ModelRc::new(VecModel::from(hits.collect::<Vec<_>>()))
}

fn row(choice: &Choice, searching: bool, lang: &Lang) -> PickRow {
    let (label, id) = match (&choice.label, &choice.target) {
        (Label::Group(name), Target::Group(id)) => (name.clone(), id.0.to_string()),
        (label, target) => {
            let label = match label {
                Label::Say(say) => say.text(lang),
                Label::Group(name) => name.clone(),
            };
            let new = matches!(target, Target::New(_));
            let about = help::entry("new-group").filter(|_| new);
            return PickRow {
                id: if new { "new" } else { "nowhere" }.into(),
                label: label.as_str().into(),
                spoken: label.as_str().into(),
                text: about.map_or("", |entry| lang.text(entry)).into(),
                ..PickRow::default()
            };
        }
    };
    let say = |key: &str| lang.say(&format!("groups.{key}"), &[]);
    let place = if choice.depth == 0 {
        String::new()
    } else {
        lang.say("groups.place", &[("path", &choice.around)])
    };
    let mut text = lang.count("clips", choice.clips, &[]);
    if choice.inside > 0 {
        let inside = lang.count("groups.inside", choice.inside, &[]);
        text = format!("{text}, {inside}");
    }
    if choice.collects {
        text = format!("{text}\n{}", say("collects"));
    }
    let note = match (choice.open, choice.collects) {
        (true, true) => say("open-and-new-clips"),
        (true, false) => say("open"),
        (false, true) => say("new-clips"),
        (false, false) => String::new(),
    };
    // The text on the right is read out too, so what it says is left out here.
    let open = if choice.open {
        say("open")
    } else {
        String::new()
    };
    let mut spoken = vec![label.as_str(), &place, &open];
    spoken.retain(|part| !part.is_empty());
    PickRow {
        id: id.into(),
        number: choice.clips.to_string().into(),
        depth: if searching { 0 } else { choice.depth as i32 },
        label: label.as_str().into(),
        rtl: is_rtl(&label),
        hits: hits(&label, &choice.marks),
        beside: if searching { &choice.around } else { "" }.into(),
        note: note.into(),
        spoken: spoken.join(", ").into(),
        text: text.into(),
        place: place.into(),
        ..PickRow::default()
    }
}

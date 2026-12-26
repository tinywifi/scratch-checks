//! The group commands without their window: the list a person picks from, the steps each command
//! goes through, what it then asks of the store, and what stays chosen afterwards. Only group and
//! list rows are read, never the clips themselves.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::lang::Lang;
use hoardling_core::{ClipId, Error, Group, GroupId, Row as Clip, Store};

/// Longest name for a new or renamed group, in characters. The store has no limit of its own.
pub const MAX_NAME: usize = 100;

/// The answer to "delete the clips too?" when Enter is pressed without choosing.
pub const DELETE_CLIPS_BY_DEFAULT: bool = false;

const BETWEEN: &str = " \u{203a} ";

/// A title has no room for more letters of a path.
const MAX_SHOWN: usize = 60;

/// A sentence for a person: what `Lang::say` or `Lang::count` takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Say {
    pub key: &'static str,
    /// Set for a sentence with plural forms.
    pub count: Option<u64>,
    pub values: Vec<(&'static str, String)>,
}

impl Say {
    pub(crate) fn new(key: &'static str) -> Say {
        Say {
            key,
            count: None,
            values: Vec::new(),
        }
    }

    fn with(mut self, name: &'static str, value: impl Into<String>) -> Say {
        self.values.push((name, value.into()));
        self
    }

    fn counted(mut self, count: u64) -> Say {
        self.count = Some(count);
        self
    }

    pub fn text(&self, lang: &Lang) -> String {
        let values: Vec<(&str, &str)> = self.values.iter().map(|(n, v)| (*n, v.as_str())).collect();
        match self.count {
            Some(count) => lang.count(self.key, count, &values),
            None => lang.say(self.key, &values),
        }
    }

    #[cfg(test)]
    fn english(&self) -> String {
        self.text(&Lang::new("en", &[]))
    }
}

/// The group commands. `group-hotkey` is not one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Open,
    New,
    Rename,
    Move,
    Delete,
    MoveTo,
    Leave,
    Active,
}

/// What a row of the list stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// "All clips", "Top level" or "No group", as the list says.
    Nowhere,
    Group(GroupId),
    /// Makes a group of this name.
    New(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Label {
    /// The name of a group, with a number if another one looks the same.
    Group(String),
    Say(Say),
}

/// One row of the list of groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub target: Target,
    pub label: Label,
    /// The path of the group around it, empty at the top level.
    pub around: String,
    pub depth: usize,
    /// Groups inside it, at every depth.
    pub inside: u64,
    /// Where the typed words stand in the name, in characters and in order.
    pub marks: Vec<Range<usize>>,
    /// Clips in the group and in the groups inside it, which is what opening it shows.
    pub clips: u64,
    pub open: bool,
    /// New copies go into it.
    pub collects: bool,
}

/// Which list of groups is being picked from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Open,
    NewParent,
    Rename,
    MoveWhich,
    MoveInto(GroupId),
    Delete,
    MoveClips(Vec<ClipId>),
    Active,
}

impl Pick {
    /// Whether a name that no group has makes one.
    fn makes(&self) -> bool {
        matches!(self, Pick::Open | Pick::MoveClips(_) | Pick::Active)
    }

    /// Stands in the search field while nothing is typed.
    pub fn hint(&self) -> Say {
        Say::new(if self.makes() {
            "groups.find"
        } else {
            "groups.find-only"
        })
    }
}

/// What a typed name is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Named {
    /// A new group inside this one, or at the top level.
    New(Option<GroupId>),
    Rename(GroupId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Show `Groups::choices` under `Groups::title`, then call `Groups::picked`.
    Pick(Pick),
    /// Ask for a name under `Groups::name_title`, filled with `start`, then call `Groups::named`.
    Name {
        then: Named,
        start: String,
    },
    /// Show the sentences under `Groups::delete_title`, then call `answered`. The last two say what
    /// the two answers do, first the one that keeps the clips, which is chosen. Esc does nothing.
    Ask {
        question: Vec<Say>,
        id: GroupId,
    },
    Do(Change),
}

/// What happens to a group that was just made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Then {
    Nothing,
    Open,
    MoveClips(Vec<ClipId>),
    Collect,
}

/// What a command finally asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Add {
        parent: Option<GroupId>,
        name: String,
        then: Then,
    },
    Rename {
        id: GroupId,
        name: String,
    },
    MoveGroup {
        id: GroupId,
        parent: Option<GroupId>,
    },
    Delete {
        id: GroupId,
        with_clips: bool,
    },
    SetGroup {
        ids: Vec<ClipId>,
        group: Option<GroupId>,
    },
    /// Nothing for the store: the list shows this group.
    Open(Option<GroupId>),
    /// Nothing for the store: new copies go into this group.
    Collect(Option<GroupId>),
}

impl Change {
    /// Returns the group that was made.
    pub fn apply(&self, store: &mut Store) -> Result<Option<GroupId>, Error> {
        match self {
            Change::Add { parent, name, then } => {
                let id = store.add_group(*parent, name)?;
                if let Then::MoveClips(ids) = then {
                    store.set_group(ids, Some(id))?;
                }
                return Ok(Some(id));
            }
            Change::Rename { id, name } => store.rename_group(*id, name)?,
            Change::MoveGroup { id, parent } => store.move_group(*id, *parent)?,
            Change::Delete { id, with_clips } => store.remove_group(*id, *with_clips)?,
            Change::SetGroup { ids, group } => store.set_group(ids, *group)?,
            Change::Open(_) | Change::Collect(_) => {}
        }
        Ok(None)
    }
}

/// The word to give `Groups::new` for a name with nothing to show.
pub fn no_name() -> Say {
    Say::new("group-no-name")
}

/// What to say when the group for new clips is gone after a change that did not turn it off.
/// `chosen` is from before `after` and `next` what it returned.
pub fn active_lost(change: &Change, chosen: &Chosen, next: &Chosen) -> Option<Say> {
    let lost = chosen.collects.is_some()
        && next.collects.is_none()
        && !matches!(change, Change::Collect(_));
    lost.then(|| Say::new("group-active-deleted"))
}

/// Which groups and which clip are chosen. The feature task holds one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    /// The list shows this group.
    pub open: Option<GroupId>,
    /// New copies go into this group.
    pub collects: Option<GroupId>,
    /// The search is filtered to this group. `Groups::view` gives the id for the query.
    pub filter: Option<GroupId>,
    /// Highlighted in the list of groups.
    pub group: Option<GroupId>,
    pub clip: Option<ClipId>,
}

struct Node {
    group: Group,
    /// Where the groups inside it end. They follow it in the list.
    end: usize,
    total: u64,
    /// The names that are shown, from the top down to its own.
    line: Vec<String>,
    /// The same names folded and without the numbers.
    parts: Vec<String>,
}

/// The groups as `Store::groups` gave them. Make a new one after every change, and on the thread
/// of the store right before `picked` and `answered`, in the job that applies the change.
pub struct Groups {
    nodes: Vec<Node>,
    at: HashMap<GroupId, usize>,
}

impl Groups {
    /// `groups` has every group right before the groups inside it. `no_name` is shown for a name
    /// of which nothing can be seen. Groups that would look the same get " (2)" and so on.
    pub fn new(groups: Vec<Group>, no_name: &str) -> Groups {
        let mut nodes: Vec<Node> = Vec::with_capacity(groups.len());
        let mut at = HashMap::with_capacity(groups.len());
        let mut shown = HashSet::with_capacity(groups.len());
        for group in groups {
            let mut name = one_line(&group.name);
            if name.is_empty() {
                name = no_name.to_string();
            }
            let above = group.parent.as_ref().and_then(|p| at.get(p));
            let (mut line, mut parts) = above.map_or_else(Default::default, |&i: &usize| {
                (nodes[i].line.clone(), nodes[i].parts.clone())
            });
            parts.push(fold(&name));
            line.push(name.clone());
            let own = line.len() - 1;
            let mut number = 1;
            while !shown.insert(line.join(BETWEEN)) {
                number += 1;
                line[own] = format!("{name} ({number})");
            }
            at.insert(group.id, nodes.len());
            nodes.push(Node {
                end: nodes.len() + 1,
                total: u64::from(group.clips),
                group,
                line,
                parts,
            });
        }
        // Backwards, so that a group is complete before it is added to its parent.
        for i in (0..nodes.len()).rev() {
            if let Some(&parent) = nodes[i].group.parent.as_ref().and_then(|p| at.get(p)) {
                let (end, total) = (nodes[i].end, nodes[i].total);
                nodes[parent].end = nodes[parent].end.max(end);
                nodes[parent].total += total;
            }
        }
        Groups { nodes, at }
    }

    fn node(&self, id: GroupId) -> Option<&Node> {
        self.at.get(&id).map(|&i| &self.nodes[i])
    }

    /// How many groups are inside it, at every depth.
    fn inside(&self, node: &Node) -> u64 {
        (node.end - self.at[&node.group.id] - 1) as u64
    }

    /// Whether `inner` is `outer` or inside it.
    fn covers(&self, outer: GroupId, inner: Option<GroupId>) -> bool {
        let inner = inner.and_then(|id| self.at.get(&id));
        match (self.at.get(&outer), inner) {
            (Some(&outer), Some(&inner)) => (outer..self.nodes[outer].end).contains(&inner),
            _ => false,
        }
    }

    pub fn name(&self, id: GroupId) -> Option<&str> {
        self.node(id).map(|n| n.group.name.as_str())
    }

    /// The names from the top down, as the `active_group` setting holds them.
    pub fn path(&self, id: GroupId) -> Vec<String> {
        let mut path = Vec::new();
        let mut at = self.node(id);
        while let Some(node) = at {
            path.push(node.group.name.clone());
            at = node.group.parent.and_then(|p| self.node(p));
        }
        path.reverse();
        path
    }

    /// The group to search in for the open and the filtering group together: the inner one. The
    /// error says why nothing is found when neither is inside the other.
    pub fn view(&self, chosen: &Chosen) -> Result<Option<GroupId>, Say> {
        let there = |id: Option<GroupId>| id.filter(|id| self.at.contains_key(id));
        match (there(chosen.open), there(chosen.filter)) {
            (Some(open), Some(filter)) if self.covers(open, Some(filter)) => Ok(Some(filter)),
            (Some(open), Some(filter)) if self.covers(filter, Some(open)) => Ok(Some(open)),
            (Some(_), Some(_)) => Err(Say::new("group-apart")),
            (open, filter) => Ok(open.or(filter)),
        }
    }

    /// The group at the end of a path, found as `Store::group_at` finds it: blank names are left
    /// out, and the oldest of two with one name is taken, also when the younger one was chosen.
    /// Nothing is made.
    pub fn find(&self, path: &[String]) -> Option<GroupId> {
        let mut at = None;
        for name in path.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
            let found = self.nodes.iter().filter(|n| n.group.parent == at);
            at = Some(
                found
                    .filter(|n| n.group.name == name)
                    .map(|n| n.group.id)
                    .min()?,
            );
        }
        at
    }

    /// The group for new clips from the stored path. The error is what to tell the person.
    pub fn at_start(&self, path: &[String]) -> Result<Option<GroupId>, Say> {
        if path.iter().all(|n| n.trim().is_empty()) {
            return Ok(None);
        }
        self.find(path).map(Some).ok_or_else(|| {
            let names = path.iter().map(|n| one_line(n));
            let line: Vec<String> = names.filter(|n| !n.is_empty()).collect();
            Say::new("group-active-missing").with("group", short_path(&line))
        })
    }

    /// What the footer says as long as a group for new clips is set.
    pub fn footer(&self, collects: Option<GroupId>) -> Option<Say> {
        let node = self.node(collects?)?;
        Some(Say::new("group-footer").with("group", short_path(&node.line)))
    }

    fn short_path(&self, id: GroupId) -> String {
        self.node(id)
            .map_or_else(String::new, |n| short_path(&n.line))
    }

    pub fn title(&self, pick: &Pick) -> Say {
        match pick {
            Pick::Open => Say::new("group-title-open"),
            Pick::NewParent => Say::new("group-title-new-parent"),
            Pick::Rename => Say::new("group-title-rename"),
            Pick::MoveWhich => Say::new("group-title-move"),
            Pick::MoveInto(id) => {
                Say::new("group-title-move-into").with("group", self.short_path(*id))
            }
            Pick::Delete => Say::new("group-title-delete"),
            Pick::MoveClips(ids) => Say::new("group-title-move-clips").counted(ids.len() as u64),
            Pick::Active => Say::new("group-title-active"),
        }
    }

    pub fn name_title(&self, then: &Named) -> Say {
        match then {
            Named::New(_) => Say::new("group-title-name"),
            Named::Rename(id) => {
                Say::new("group-title-new-name").with("group", self.short_path(*id))
            }
        }
    }

    /// The title of the question. The question itself has the path.
    pub fn delete_title(&self, id: GroupId) -> Say {
        let name = self.node(id).and_then(|n| n.line.last());
        let shown = name.map_or_else(String::new, |name| short_name(name));
        Say::new("group-title-delete-ask").with("group", shown)
    }

    /// Clips in the group and in the groups inside it, as in `Choice::clips`. The words on the
    /// answers depend on it.
    pub fn clips(&self, id: GroupId) -> u64 {
        self.node(id).map_or(0, |n| n.total)
    }

    /// What an empty list says.
    pub fn nothing(&self, pick: &Pick) -> Say {
        Say::new(if self.nodes.is_empty() && pick.makes() {
            "groups.empty"
        } else {
            "groups.nothing"
        })
    }

    /// The first step of a command. `selected` are the chosen clips.
    pub fn start(&self, command: Command, selected: &[Clip]) -> Result<Step, Say> {
        let ids = || selected.iter().map(|c| c.id).collect::<Vec<_>>();
        let need_groups = |pick| {
            if self.nodes.is_empty() {
                Err(Say::new("group-none-yet"))
            } else {
                Ok(Step::Pick(pick))
            }
        };
        match command {
            Command::Open => Ok(Step::Pick(Pick::Open)),
            Command::New if self.nodes.is_empty() => Ok(Step::Name {
                then: Named::New(None),
                start: String::new(),
            }),
            Command::New => Ok(Step::Pick(Pick::NewParent)),
            Command::Rename => need_groups(Pick::Rename),
            Command::Move => need_groups(Pick::MoveWhich),
            Command::Delete => need_groups(Pick::Delete),
            Command::MoveTo | Command::Leave if selected.is_empty() => {
                Err(Say::new("group-no-clip"))
            }
            Command::MoveTo => Ok(Step::Pick(Pick::MoveClips(ids()))),
            Command::Leave if selected.iter().all(|c| c.group.is_none()) => {
                Err(Say::new("group-not-grouped"))
            }
            Command::Leave => Ok(Step::Do(Change::SetGroup {
                ids: ids(),
                group: None,
            })),
            Command::Active => Ok(Step::Pick(Pick::Active)),
        }
    }

    // Whether a group has this folded name directly inside `parent`.
    // shortcut: looks at every group, so the targets of a move cost groups squared; index by
    // parent if thousands of groups ever make typing slow.
    fn taken(&self, parent: Option<GroupId>, name: &str, but: Option<GroupId>) -> bool {
        self.nodes.iter().any(|n| {
            n.group.parent == parent
                && Some(n.group.id) != but
                && n.parts.last().is_some_and(|other| other == name)
        })
    }

    // Whether group `id` may be moved into `parent`.
    fn may_move(&self, id: GroupId, parent: Option<GroupId>) -> bool {
        self.node(id).is_some_and(|node| {
            // Without its number, which it has only where it is now.
            let name = node.parts.last();
            node.group.parent != parent
                && !self.covers(id, parent)
                && name.is_some_and(|name| !self.taken(parent, name, Some(id)))
        })
    }

    fn nowhere(&self, pick: &Pick, chosen: &Chosen) -> Option<&'static str> {
        match pick {
            Pick::Open => chosen.open.map(|_| "group-all-clips"),
            Pick::NewParent => Some("group-top"),
            Pick::MoveInto(id) => self.may_move(*id, None).then_some("group-top"),
            Pick::Active => chosen.collects.map(|_| "group-none"),
            _ => None,
        }
    }

    /// The rows of the list for what is typed. Every typed word has to be in some name of the
    /// path. Best first: the whole name, the start of the name, the start of a word in it, the
    /// inside of it, then a name further up; equally good ones keep the order of the tree. The row
    /// for a new group comes before them.
    pub fn choices(&self, pick: &Pick, typed: &str, chosen: &Chosen) -> Vec<Choice> {
        let whole = fold(&one_line(typed));
        let words: Vec<&str> = whole
            .split([' ', '/', '\u{203a}'])
            .filter(|w| !w.is_empty())
            .collect();
        let choice = |node: &Node| {
            let (name, around) = node.line.split_last()?;
            Some(Choice {
                target: Target::Group(node.group.id),
                label: Label::Group(name.clone()),
                around: path(around),
                depth: around.len(),
                inside: self.inside(node),
                marks: marks(name, &words),
                clips: node.total,
                open: chosen.open == Some(node.group.id),
                collects: chosen.collects == Some(node.group.id),
            })
        };
        let mut found: Vec<(u8, &Node)> = self
            .nodes
            .iter()
            .filter(|n| match pick {
                Pick::MoveInto(id) => self.may_move(*id, Some(n.group.id)),
                _ => true,
            })
            .filter_map(|n| Some((rank(&n.parts, &whole, &words)?, n)))
            .collect();
        // Stable.
        found.sort_by_key(|(rank, _)| *rank);
        let special = |target, say| Choice {
            target,
            label: Label::Say(say),
            around: String::new(),
            depth: 0,
            inside: 0,
            marks: Vec::new(),
            clips: 0,
            open: false,
            collects: false,
        };
        let mut choices = Vec::with_capacity(found.len() + 1);
        if whole.is_empty() {
            let row = self.nowhere(pick, chosen);
            choices.extend(row.map(|key| special(Target::Nowhere, Say::new(key))));
        }
        let named = |n: &Node| n.parts.last() == Some(&whole);
        if pick.makes() && !whole.is_empty() && !self.nodes.iter().any(named) {
            let name = one_line(typed);
            let say = Say::new("group-new").with("name", isolated(&name));
            choices.push(special(Target::New(name), say));
        }
        choices.extend(found.into_iter().filter_map(|(_, n)| choice(n)));
        choices
    }

    /// The step after a row was picked.
    pub fn picked(&self, pick: &Pick, target: &Target) -> Result<Step, Say> {
        let gone = || Say::new("group-gone");
        if let Target::Group(id) = target
            && self.node(*id).is_none()
        {
            return Err(gone());
        }
        let add = |typed: &str, then| {
            let name = self.checked(typed, None, None)?;
            Ok(Step::Do(Change::Add {
                parent: None,
                name,
                then,
            }))
        };
        let name = |then, start: &str| {
            Ok(Step::Name {
                then,
                start: start.to_string(),
            })
        };
        let change = match (pick, target) {
            (Pick::Open, Target::Nowhere) => Change::Open(None),
            (Pick::Open, Target::Group(id)) => Change::Open(Some(*id)),
            (Pick::Open, Target::New(typed)) => return add(typed, Then::Open),
            (Pick::NewParent, Target::Nowhere) => return name(Named::New(None), ""),
            (Pick::NewParent, Target::Group(id)) => return name(Named::New(Some(*id)), ""),
            (Pick::Rename, Target::Group(id)) => {
                let old = self.node(*id).map(|n| one_line(&n.group.name));
                return name(Named::Rename(*id), &old.unwrap_or_default());
            }
            (Pick::MoveWhich, Target::Group(id)) => {
                let somewhere = self.may_move(*id, None)
                    || self
                        .nodes
                        .iter()
                        .any(|n| self.may_move(*id, Some(n.group.id)));
                if !somewhere {
                    return Err(Say::new("group-nowhere").with("group", self.short_path(*id)));
                }
                return Ok(Step::Pick(Pick::MoveInto(*id)));
            }
            (Pick::MoveInto(id), Target::Nowhere) if self.may_move(*id, None) => {
                Change::MoveGroup {
                    id: *id,
                    parent: None,
                }
            }
            (Pick::MoveInto(id), Target::Group(parent)) if self.may_move(*id, Some(*parent)) => {
                Change::MoveGroup {
                    id: *id,
                    parent: Some(*parent),
                }
            }
            (Pick::Delete, Target::Group(id)) => return Ok(self.delete(*id)),
            (Pick::MoveClips(ids), Target::Group(id)) => Change::SetGroup {
                ids: ids.clone(),
                group: Some(*id),
            },
            (Pick::MoveClips(ids), Target::New(typed)) => {
                return add(typed, Then::MoveClips(ids.clone()));
            }
            (Pick::Active, Target::Nowhere) => Change::Collect(None),
            (Pick::Active, Target::Group(id)) => Change::Collect(Some(*id)),
            (Pick::Active, Target::New(typed)) => return add(typed, Then::Collect),
            _ => return Err(gone()),
        };
        Ok(Step::Do(change))
    }

    // Without clips there is nothing to ask, and deleting "with clips" can be undone.
    fn delete(&self, id: GroupId) -> Step {
        let node = &self.nodes[self.at[&id]];
        if node.total == 0 {
            return Step::Do(Change::Delete {
                id,
                with_clips: true,
            });
        }
        let mut question = vec![
            Say::new("group-delete-ask").with("group", short_path(&node.line)),
            Say::new("group-delete-clips").counted(node.total),
        ];
        let inside = self.inside(node);
        let keep = if inside > 0 {
            question.push(Say::new("group-delete-inside").counted(inside));
            "group-delete-keep-inside"
        } else {
            "group-delete-keep"
        };
        question.push(Say::new(keep).counted(node.total));
        question.push(Say::new("group-delete-all"));
        Step::Ask { question, id }
    }

    /// The answer to the question of `Step::Ask`, on groups read just now. Gives the change, or
    /// a new question when the shown one does not hold any more.
    pub fn answered(&self, id: GroupId, shown: &[Say], with_clips: bool) -> Result<Step, Say> {
        if self.node(id).is_none() {
            return Err(Say::new("group-gone"));
        }
        Ok(match self.delete(id) {
            Step::Ask { question, .. } if question == shown => {
                Step::Do(Change::Delete { id, with_clips })
            }
            other => other,
        })
    }

    /// What the footer says after `change` deleted a group with its clips. Call it on the groups
    /// from before the change.
    pub fn deleted(&self, change: &Change) -> Option<Say> {
        let Change::Delete {
            id,
            with_clips: true,
        } = change
        else {
            return None;
        };
        let node = self.node(*id)?;
        let inside = self.inside(node);
        let say = if node.total > 0 {
            Say::new("group-deleted-clips").counted(node.total)
        } else if inside > 0 {
            Say::new("group-deleted-groups").counted(inside)
        } else {
            Say::new("group-deleted")
        };
        Some(say.with("group", short_path(&node.line)))
    }

    fn checked(
        &self,
        typed: &str,
        parent: Option<GroupId>,
        but: Option<GroupId>,
    ) -> Result<String, Say> {
        let name = one_line(typed);
        if name.is_empty() {
            return Err(Say::new("group-name-empty"));
        }
        if name.chars().count() > MAX_NAME {
            return Err(Say::new("group-name-long").with("max", MAX_NAME.to_string()));
        }
        // The store would take it, but the two could not be told apart.
        if self.taken(parent, &fold(&name), but) {
            return Err(Say::new("group-name-taken").with("name", isolated(&name)));
        }
        Ok(name)
    }

    /// The change for a typed name.
    pub fn named(&self, then: &Named, typed: &str) -> Result<Change, Say> {
        Ok(match *then {
            Named::New(parent) => Change::Add {
                parent,
                name: self.checked(typed, parent, None)?,
                then: Then::Nothing,
            },
            Named::Rename(id) => {
                let node = self.node(id).ok_or_else(|| Say::new("group-gone"))?;
                // Left as it is, also when a new name like it would be refused.
                let cleaned = one_line(typed);
                let name = if !cleaned.is_empty() && cleaned == one_line(&node.group.name) {
                    cleaned
                } else {
                    self.checked(typed, node.group.parent, Some(id))?
                };
                Change::Rename { id, name }
            }
        })
    }
}

/// What stays chosen after `change` was applied. `added` is what `Change::apply` returned,
/// `before` and `now` are the groups around it, and `shown` is the list as it was.
pub fn after(
    change: &Change,
    added: Option<GroupId>,
    before: &Groups,
    now: &Groups,
    shown: &[Clip],
    chosen: &Chosen,
) -> Chosen {
    let exists = |id: &GroupId| now.at.contains_key(id);
    let mut next = chosen.clone();
    match change {
        Change::Open(id) => next.open = *id,
        Change::Collect(id) => next.collects = *id,
        Change::Add { then, .. } => {
            next.group = added;
            match then {
                Then::Open => next.open = added,
                Then::Collect => next.collects = added,
                Then::Nothing | Then::MoveClips(_) => {}
            }
        }
        Change::Rename { id, .. } | Change::MoveGroup { id, .. } => next.group = Some(*id),
        Change::Delete { id, .. } => {
            // The group above a deleted one takes its place; a filter or a collection just ends.
            let node = before.node(*id);
            let above = node.and_then(|n| n.group.parent).filter(exists);
            if next.open.is_some_and(|open| !exists(&open)) {
                next.open = above;
            }
            // A top group: the next top group, or else the one before it.
            let top = |n: &&Node| n.group.parent.is_none() && exists(&n.group.id);
            let beside = || {
                let later = before.nodes[node.map_or(0, |n| n.end)..].iter().find(top);
                let last = || now.nodes.iter().rev().find(top);
                later.or_else(last).map(|n| n.group.id)
            };
            next.group = above.or_else(beside);
        }
        Change::SetGroup { .. } => {}
    }
    next.collects = next.collects.filter(exists);
    next.filter = next.filter.filter(exists);

    let moved: HashSet<ClipId> = match change {
        Change::SetGroup { ids, .. }
        | Change::Add {
            then: Then::MoveClips(ids),
            ..
        } => ids.iter().copied().collect(),
        _ => HashSet::new(),
    };
    let listed = |clip: &Clip| {
        let group = match change {
            Change::SetGroup { group, .. } if moved.contains(&clip.id) => *group,
            Change::Add { .. } if moved.contains(&clip.id) => added,
            Change::Delete { id, with_clips } if before.covers(*id, clip.group) => {
                if *with_clips {
                    return false;
                }
                None
            }
            _ => clip.group,
        };
        [next.open, next.filter]
            .into_iter()
            .flatten()
            .all(|view| now.covers(view, group))
    };
    // The clip itself if it is still listed, else the one that takes its place.
    if let Some(at) = shown.iter().position(|c| Some(c.id) == chosen.clip) {
        let older = shown[at..].iter().find(|c| listed(c));
        let newer = || shown[..at].iter().rev().find(|c| listed(c));
        next.clip = older.or_else(newer).map(|c| c.id);
    }
    next
}

// Pasted line breaks and tabs become spaces. The characters that turn the direction of the text
// go, or a name could break out of `isolated` and turn the sentence around it.
fn one_line(text: &str) -> String {
    let breaks = |c: char| c.is_whitespace() || c.is_control();
    let turns = |c: char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let text = text.replace(turns, "");
    let words: Vec<&str> = text.split(breaks).filter(|w| !w.is_empty()).collect();
    words.join(" ")
}

// Keeps a name in one piece beside text that runs the other way.
fn isolated(name: &str) -> String {
    format!("\u{2068}{name}\u{2069}")
}

fn path(line: &[String]) -> String {
    let names: Vec<String> = line.iter().map(|name| isolated(name)).collect();
    names.join(BETWEEN)
}

// For a sentence: the group itself, and of those around it the nearest ones.
fn short_path(line: &[String]) -> String {
    let Some((name, around)) = line.split_last() else {
        return String::new();
    };
    let mut shown = short_name(name);
    let mut letters = name.chars().count();
    for name in around.iter().rev() {
        letters += BETWEEN.chars().count() + name.chars().count();
        if letters > MAX_SHOWN {
            return format!("\u{2026}{BETWEEN}{shown}");
        }
        shown = format!("{}{BETWEEN}{shown}", isolated(name));
    }
    shown
}

// Two names often differ only at the end, so the middle goes.
// shortcut: counts characters, so the cut can go through an emoji that is made of several; cut
// between graphemes once this package has `unicode-segmentation`.
fn short_name(name: &str) -> String {
    let letters: Vec<char> = name.chars().collect();
    if letters.len() <= MAX_SHOWN {
        return isolated(name);
    }
    let half = MAX_SHOWN / 2;
    let start: String = letters[..half].iter().collect();
    let end: String = letters[letters.len() - half..].iter().collect();
    isolated(&format!("{}\u{2026}{}", start.trim_end(), end.trim_start()))
}

// Letters are compared as the search of the store does it, which does not export this.
fn fold(text: &str) -> String {
    text.chars()
        .map(|c| if matches!(c, 'İ' | 'ı') { 'i' } else { c })
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

fn starts_a_word(name: &str, at: usize) -> bool {
    !name[..at].ends_with(char::is_alphanumeric)
}

// Each word where it stands best, and those that meet as one.
fn marks(name: &str, words: &[&str]) -> Vec<Range<usize>> {
    let mut folded = String::new();
    // For each byte of `folded` the letter of the name that it came from.
    let mut from = Vec::new();
    for (at, letter) in name.chars().enumerate() {
        folded.push_str(&fold(letter.encode_utf8(&mut [0; 4])));
        from.resize(folded.len(), at);
    }
    let mut found: Vec<Range<usize>> = words
        .iter()
        .filter_map(|word| {
            let mut places = folded.match_indices(word).map(|(at, _)| at);
            let first = places.clone().next()?;
            let at = places
                .find(|at| starts_a_word(&folded, *at))
                .unwrap_or(first);
            Some(from[at]..from[at + word.len() - 1] + 1)
        })
        .collect();
    found.sort_by_key(|mark| mark.start);
    let mut marks: Vec<Range<usize>> = Vec::with_capacity(found.len());
    for mark in found {
        match marks.last_mut() {
            Some(last) if mark.start <= last.end => last.end = last.end.max(mark.end),
            _ => marks.push(mark),
        }
    }
    marks
}

// How well the worst placed word fits, 0 being best, unless a word is nowhere.
fn rank(parts: &[String], whole: &str, words: &[&str]) -> Option<u8> {
    let (name, above) = parts.split_last()?;
    if name == whole {
        return Some(0);
    }
    words.iter().try_fold(1, |worst: u8, word| {
        let word_start = name
            .match_indices(word)
            .any(|(at, _)| starts_a_word(name, at));
        let rank = if name.starts_with(word) {
            1
        } else if word_start {
            2
        } else if name.contains(word) {
            3
        } else if above.iter().any(|part| part.contains(word)) {
            4
        } else {
            return None;
        };
        Some(worst.max(rank))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoardling_core::{Added, Capture, Format, Origin, Query};

    struct Fixture {
        _dir: tempfile::TempDir,
        store: Store,
        clips: u32,
    }

    impl Fixture {
        fn new() -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(&dir.path().join("history.db")).unwrap().store;
            Fixture {
                _dir: dir,
                store,
                clips: 0,
            }
        }

        fn group(&mut self, path: &str) -> GroupId {
            let names: Vec<String> = path.split('/').map(str::to_string).collect();
            self.store.group_at(&names).unwrap().unwrap()
        }

        fn clip(&mut self, group: Option<GroupId>) -> ClipId {
            self.clips += 1;
            let capture = Capture {
                formats: vec![Format {
                    name: "text/plain".into(),
                    data: format!("clip {}", self.clips).into_bytes(),
                }],
                source_app: None,
                at: i64::from(self.clips),
                origin: Origin::default(),
            };
            let Added::New(id) = self.store.add(&capture).unwrap() else {
                panic!("not new");
            };
            self.store.set_group(&[id], group).unwrap();
            id
        }

        fn groups(&self) -> Groups {
            Groups::new(self.store.groups().unwrap(), &no_name().english())
        }

        fn list(&self) -> Vec<Clip> {
            self.store.recent(100, None).unwrap()
        }

        fn row(&self, id: ClipId) -> Clip {
            self.store.row(id).unwrap().unwrap()
        }

        /// Applies the change as the feature task does and returns what stays chosen.
        fn run(&mut self, change: &Change, shown: &[Clip], chosen: &Chosen) -> Chosen {
            let before = self.groups();
            let added = change.apply(&mut self.store).unwrap();
            after(change, added, &before, &self.groups(), shown, chosen)
        }
    }

    /// What a person reads in the rows, with the groups around each group before its name.
    fn labels(choices: &[Choice]) -> Vec<String> {
        choices
            .iter()
            .map(|c| match &c.label {
                Label::Group(name) if c.around.is_empty() => name.clone(),
                Label::Group(name) => format!("{}{BETWEEN}{name}", c.around),
                Label::Say(say) => say.english(),
            })
            .map(|label| visible(&label))
            .collect()
    }

    fn visible(text: &str) -> String {
        text.replace(['\u{2068}', '\u{2069}'], "")
    }

    /// `name` as it stands in a sentence or a path.
    fn kept_apart(name: &str) -> String {
        format!("\u{2068}{name}\u{2069}")
    }

    fn done(step: Result<Step, Say>) -> Change {
        match step {
            Ok(Step::Do(change)) => change,
            other => panic!("{other:?}"),
        }
    }

    fn refused<T: std::fmt::Debug>(result: Result<T, Say>) -> &'static str {
        let say = result.unwrap_err();
        assert_ne!(say.english(), say.key);
        say.key
    }

    fn asked(groups: &Groups, id: GroupId) -> Vec<Say> {
        match groups.picked(&Pick::Delete, &Target::Group(id)) {
            Ok(Step::Ask { question, .. }) => question,
            other => panic!("{other:?}"),
        }
    }

    fn joined(question: &[Say]) -> String {
        let said: Vec<String> = question.iter().map(Say::english).collect();
        visible(&said.join(" "))
    }

    fn delete(id: GroupId, with_clips: bool) -> Change {
        Change::Delete { id, with_clips }
    }

    #[test]
    fn nested_groups_are_listed_with_their_path_count_and_marks() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        let invoices = f.group("Work/Invoices");
        f.clip(Some(work));
        f.clip(Some(invoices));
        let chosen = Chosen {
            open: Some(work),
            collects: Some(invoices),
            ..Chosen::default()
        };
        let choices = f.groups().choices(&Pick::Rename, "", &chosen);
        assert_eq!(labels(&choices), ["Work", "Work › Invoices"]);
        assert_eq!(choices[1].label, Label::Group("Invoices".into()));
        // Opening a group shows the groups inside it, so they count too.
        assert_eq!(
            (choices[0].clips, choices[0].open, choices[0].collects),
            (2, true, false)
        );
        assert_eq!(
            (choices[1].clips, choices[1].open, choices[1].collects),
            (1, false, true)
        );
    }

    #[test]
    fn typing_filters_by_every_part_of_the_path_and_puts_the_best_first() {
        let mut f = Fixture::new();
        for path in [
            "Homework",
            "Old work",
            "Work/Invoices",
            "Workshop",
            "Straße",
        ] {
            f.group(path);
        }
        let groups = f.groups();
        let typed = |typed: &str| labels(&groups.choices(&Pick::Rename, typed, &Chosen::default()));
        assert_eq!(
            typed("WORK"),
            [
                "Work",
                "Workshop",
                "Old work",
                "Homework",
                "Work › Invoices"
            ]
        );
        assert_eq!(typed("work inv"), ["Work › Invoices"]);
        assert_eq!(typed("work/inv"), ["Work › Invoices"]);
        assert_eq!(typed("strasse"), ["Straße"]);
        assert_eq!(typed("İnvoıces"), ["Work › Invoices"]);
        assert!(typed("work zebra").is_empty());
    }

    #[test]
    fn a_row_says_where_its_group_is_and_how_much_is_inside() {
        let mut f = Fixture::new();
        f.group("Work/Clients/Hofmann/Lease");
        f.group("Work/Invoices");
        f.group("משפחה/Photos");
        let choices = f.groups().choices(&Pick::Rename, "", &Chosen::default());
        let rows: Vec<_> = choices
            .iter()
            .map(|c| (c.label.clone(), c.around.as_str(), c.depth, c.inside))
            .collect();
        let work = kept_apart("Work");
        let clients = format!("{work} › {}", kept_apart("Clients"));
        let hofmann = format!("{clients} › {}", kept_apart("Hofmann"));
        let family = kept_apart("משפחה");
        let name = |name: &str| Label::Group(name.into());
        assert_eq!(
            rows,
            [
                (name("Work"), "", 0, 4),
                (name("Clients"), work.as_str(), 1, 2),
                (name("Hofmann"), clients.as_str(), 2, 1),
                (name("Lease"), hofmann.as_str(), 3, 0),
                (name("Invoices"), work.as_str(), 1, 0),
                (name("משפחה"), "", 0, 1),
                (name("Photos"), family.as_str(), 1, 0),
            ]
        );
    }

    #[test]
    fn the_typed_letters_are_marked_in_the_name() {
        let mut f = Fixture::new();
        for path in ["Homework at work", "Große Straße", "İstanbul", "Work/Notes"] {
            f.group(path);
        }
        let groups = f.groups();
        let marked = |typed: &str| {
            let choices = groups.choices(&Pick::Rename, typed, &Chosen::default());
            let marks = |c: &Choice| {
                let ends: Vec<_> = c.marks.iter().map(|mark| (mark.start, mark.end)).collect();
                (labels(std::slice::from_ref(c)).remove(0), ends)
            };
            choices.iter().map(marks).collect::<Vec<_>>()
        };
        // At the start of a word, if it is there, and nothing in a name that was found by another.
        assert_eq!(
            marked("work"),
            [
                ("Work".to_string(), vec![(0, 4)]),
                ("Homework at work".to_string(), vec![(12, 16)]),
                ("Work › Notes".to_string(), vec![]),
            ]
        );
        assert_eq!(marked("mewo")[0].1, [(2, 6)]);
        // In order, whatever was typed first, and as one where they meet.
        assert_eq!(marked("at home")[0].1, [(0, 4), (9, 11)]);
        assert_eq!(marked("homew ework")[0].1, [(0, 8)]);
        // A letter counts as one, also if two others are typed for it.
        assert_eq!(marked("strasse")[0].1, [(6, 12)]);
        assert_eq!(marked("ist")[0].1, [(0, 3)]);
        assert!(marked("").iter().all(|(_, marks)| marks.is_empty()));
    }

    #[test]
    fn the_first_row_makes_a_group_when_none_has_the_typed_name() {
        let mut f = Fixture::new();
        f.group("Work/Invoices");
        let clip = f.clip(None);
        let pick = Pick::MoveClips(vec![clip]);
        let groups = f.groups();
        let typed = |typed: &str| groups.choices(&pick, typed, &Chosen::default());
        assert_eq!(
            labels(&typed("Inv")),
            ["New group “Inv”", "Work › Invoices"]
        );
        let Label::Say(new) = typed("Inv").remove(0).label else {
            panic!("not a sentence");
        };
        assert_eq!(new.values[0].1, kept_apart("Inv"));
        assert_eq!(labels(&typed("invoices")), ["Work › Invoices"]);
        assert_eq!(typed("  ").len(), 2);
        // Only where a new group can be used.
        assert!(
            groups
                .choices(&Pick::Rename, "Inv", &Chosen::default())
                .len()
                == 1
        );

        let target = typed("Bills").remove(0).target;
        assert_eq!(target, Target::New("Bills".into()));
        let change = done(groups.picked(&pick, &target));
        let chosen = Chosen {
            clip: Some(clip),
            ..Chosen::default()
        };
        let shown = f.list();
        let chosen = f.run(&change, &shown, &chosen);
        let bills = f.groups().find(&["Bills".into()]).unwrap();
        assert_eq!(f.row(clip).group, Some(bills));
        assert_eq!((chosen.group, chosen.clip), (Some(bills), Some(clip)));
    }

    #[test]
    fn moving_keeps_the_place_in_the_list() {
        let mut f = Fixture::new();
        let (work, inside, other) = (f.group("Work"), f.group("Work/Inside"), f.group("Other"));
        let ids: Vec<ClipId> = (0..4).map(|_| f.clip(Some(work))).collect();
        let order = |f: &Fixture| f.list().iter().map(|c| c.id).collect::<Vec<_>>();
        let before = order(&f);
        // Newest first: the second one in the list, and the one after it.
        let moved = [ids[2], ids[1]];
        let selected = [f.row(moved[0]), f.row(moved[1])];
        let Ok(Step::Pick(pick)) = f.groups().start(Command::MoveTo, &selected) else {
            panic!("no list");
        };
        let shown = f.list();
        let in_history = Chosen {
            clip: Some(ids[2]),
            ..Chosen::default()
        };
        let in_work = Chosen {
            open: Some(work),
            ..in_history.clone()
        };

        // Into a group inside the open one: still shown, so it stays chosen.
        let change = done(f.groups().picked(&pick, &Target::Group(inside)));
        let chosen = f.run(&change, &shown, &in_work);
        assert_eq!(chosen.clip, Some(ids[2]));
        assert_eq!(order(&f), before);

        // Out of the open group: the clip that takes its place is chosen.
        let change = done(f.groups().picked(&pick, &Target::Group(other)));
        assert_eq!(f.run(&change, &shown, &in_work).clip, Some(ids[0]));
        assert_eq!(f.run(&change, &shown, &in_history).clip, Some(ids[2]));
        assert_eq!(order(&f), before);

        // The last ones of the list: the one before them.
        let change = Change::SetGroup {
            ids: vec![ids[1], ids[0]],
            group: None,
        };
        f.store.set_group(&order(&f), Some(work)).unwrap();
        let shown = f.list();
        let at_end = Chosen {
            clip: Some(ids[1]),
            ..in_work
        };
        assert_eq!(f.run(&change, &shown, &at_end).clip, Some(ids[2]));
    }

    #[test]
    fn leaving_a_group_needs_a_clip_that_is_in_one() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        let (grouped, loose) = (f.clip(Some(work)), f.clip(None));
        let groups = f.groups();
        assert_eq!(refused(groups.start(Command::Leave, &[])), "group-no-clip");
        assert_eq!(refused(groups.start(Command::MoveTo, &[])), "group-no-clip");
        assert_eq!(
            refused(groups.start(Command::Leave, &[f.row(loose)])),
            "group-not-grouped"
        );
        let change = done(groups.start(Command::Leave, &[f.row(loose), f.row(grouped)]));
        change.apply(&mut f.store).unwrap();
        assert_eq!(f.row(grouped).group, None);
    }

    #[test]
    fn group_cannot_be_moved_into_itself() {
        let mut f = Fixture::new();
        let a = f.group("A");
        let b = f.group("A/B");
        f.group("A/B/C");
        f.group("D");
        f.group("E/B");
        let groups = f.groups();
        let targets = |of| labels(&groups.choices(&Pick::MoveInto(of), "", &Chosen::default()));
        assert_eq!(targets(a), ["D", "E", "E › B"]);
        // Not where it is (A), and not beside a group of the same name (E has a B).
        assert_eq!(targets(b), ["Top level", "D", "E › B"]);
        assert_eq!(
            refused(groups.picked(&Pick::MoveInto(a), &Target::Group(b))),
            "group-gone"
        );

        let change = done(groups.picked(&Pick::MoveInto(b), &Target::Nowhere));
        let chosen = f.run(&change, &[], &Chosen::default());
        assert_eq!(chosen.group, Some(b));
        assert_eq!(f.groups().path(b), ["B"]);
    }

    #[test]
    fn a_twin_is_not_moved_beside_another_group_of_its_name() {
        let mut f = Fixture::new();
        f.store.add_group(None, "Work").unwrap();
        let twin = f.store.add_group(None, "Work").unwrap();
        let (other, free) = (f.group("Other"), f.group("Free"));
        f.group("Other/Work");
        let groups = f.groups();
        let pick = Pick::MoveInto(twin);
        // It is shown as "Work (2)", but its name is the same as that of the one in "Other".
        assert_eq!(
            labels(&groups.choices(&pick, "", &Chosen::default())),
            ["Free", "Other › Work", "Work"]
        );
        assert_eq!(
            refused(groups.picked(&pick, &Target::Group(other))),
            "group-gone"
        );
        let change = done(groups.picked(&pick, &Target::Group(free)));
        change.apply(&mut f.store).unwrap();
        assert_eq!(f.groups().path(twin), ["Free", "Work"]);
    }

    #[test]
    fn a_group_with_nowhere_to_go_is_said_so() {
        let mut f = Fixture::new();
        let only = f.group("Only");
        let refusal = f.groups().picked(&Pick::MoveWhich, &Target::Group(only));
        assert_eq!(
            refusal.clone().unwrap_err().english(),
            format!(
                "There is nowhere to move “{}” to. Make a new group, or rename the one with the same name.",
                kept_apart("Only")
            )
        );
        assert_eq!(refused(refusal), "group-nowhere");
    }

    #[test]
    fn a_long_path_is_cut_in_front_of_the_group_itself() {
        let mut f = Fixture::new();
        let path = "Flat in the old town/Damage in the bathroom/Letters from the insurance/Answers";
        let answers = f.group(path);
        let letters = f.groups().node(answers).unwrap().group.parent.unwrap();
        f.clip(Some(answers));
        let groups = f.groups();
        let said = [
            groups.title(&Pick::MoveInto(answers)),
            groups.name_title(&Named::Rename(answers)),
            asked(&groups, answers).remove(0),
            groups.footer(Some(answers)).unwrap(),
            groups.deleted(&delete(answers, true)).unwrap(),
            groups
                .at_start(&{
                    let mut path = groups.path(answers);
                    path[3].push('!');
                    path
                })
                .unwrap_err(),
        ];
        let kept = format!("… › {} › ", kept_apart("Letters from the insurance"));
        for say in &said[..5] {
            let shown = &say.values[0].1;
            assert_eq!(*shown, format!("{kept}{}", kept_apart("Answers")));
        }
        let missing = &said[5].values[0].1;
        assert_eq!(*missing, format!("{kept}{}", kept_apart("Answers!")));

        // Whole as long as there is room.
        let title = groups.title(&Pick::MoveInto(letters));
        let path = &title.values[0].1;
        assert!(path.starts_with("… › "), "{path}");
        let damage = groups.node(letters).unwrap().group.parent.unwrap();
        assert_eq!(
            visible(&groups.title(&Pick::MoveInto(damage)).english()),
            "Move “Flat in the old town › Damage in the bathroom” into"
        );
        // The title of the question does not scroll, so it has only the group.
        assert_eq!(
            groups.delete_title(answers).english(),
            format!("Delete group “{}”", kept_apart("Answers"))
        );
    }

    #[test]
    fn a_name_that_is_too_long_for_a_title_is_cut_in_the_middle() {
        let mut f = Fixture::new();
        // The store takes names of any length, and two often differ only at the end.
        let long = format!("{} 2027", "Photos and letters ".repeat(8));
        let id = f.group(&format!("Work/{long}"));
        let groups = f.groups();
        let title = groups.delete_title(id).values.remove(0).1;
        assert_eq!(
            title,
            kept_apart("Photos and letters Photos and…etters Photos and letters 2027")
        );
        let path = groups.title(&Pick::MoveInto(id)).values.remove(0).1;
        assert_eq!(path, format!("… › {title}"));
        // The row has all of it.
        let choices = groups.choices(&Pick::Rename, "", &Chosen::default());
        assert_eq!(choices[1].label, Label::Group(one_line(&long)));
    }

    #[test]
    fn the_search_field_only_offers_to_make_a_group_where_that_works() {
        let mut f = Fixture::new();
        let empty = f.groups();
        let work = f.group("Work");
        let groups = f.groups();
        let nothing = |groups: &Groups, pick: &Pick| groups.nothing(pick).english();
        for (pick, makes) in [
            (Pick::Open, true),
            (Pick::MoveClips(vec![ClipId(1)]), true),
            (Pick::Active, true),
            (Pick::NewParent, false),
            (Pick::Rename, false),
            (Pick::MoveWhich, false),
            (Pick::MoveInto(work), false),
            (Pick::Delete, false),
        ] {
            let choices = groups.choices(&pick, "zebra", &Chosen::default());
            assert_eq!(choices.len(), usize::from(makes), "{pick:?}");
            let hint = if makes {
                "Find or make a group"
            } else {
                "Find a group"
            };
            assert_eq!(pick.hint().english(), hint, "{pick:?}");
            let none = "No group has that in its name. Try another word.";
            assert_eq!(nothing(&groups, &pick), none);
            let first = "Groups keep clips together. Type a name to make the first one.";
            assert_eq!(nothing(&empty, &pick), if makes { first } else { none });
        }
    }

    #[test]
    fn without_groups_there_is_nothing_to_pick() {
        let groups = Fixture::new().groups();
        for command in [Command::Rename, Command::Move, Command::Delete] {
            assert_eq!(refused(groups.start(command, &[])), "group-none-yet");
        }
        assert!(matches!(
            groups.start(Command::New, &[]),
            Ok(Step::Name {
                then: Named::New(None),
                ..
            })
        ));
    }

    #[test]
    fn deleting_a_group_keeps_clips_by_default() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        let inside = f.group("Work/Inside");
        f.group("Work/Other");
        let (a, b) = (f.clip(Some(work)), f.clip(Some(inside)));
        let question = asked(&f.groups(), work);
        let said = joined(&question);
        assert_eq!(
            said,
            "Delete the group “Work”? It holds 2 clips. The 2 groups inside it are deleted too. \
             They are marked Keep, and the groups are gone for good. \
             You can undo all of it for 10 minutes or until Hoardling quits."
        );
        assert_eq!(f.groups().clips(work), 2);

        const { assert!(!DELETE_CLIPS_BY_DEFAULT) };
        let change = done(
            f.groups()
                .answered(work, &question, DELETE_CLIPS_BY_DEFAULT),
        );
        assert_eq!(f.groups().deleted(&change), None);
        change.apply(&mut f.store).unwrap();
        for clip in [a, b] {
            let row = f.row(clip);
            assert_eq!((row.group, row.keep), (None, true));
        }
        assert!(f.store.groups().unwrap().is_empty());
    }

    #[test]
    fn one_clip_and_one_group_inside_are_asked_about_in_the_singular() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        let inside = f.group("Work/Inside");
        f.clip(Some(inside));
        let said = joined(&asked(&f.groups(), work));
        assert_eq!(
            said,
            "Delete the group “Work”? It holds 1 clip. The group inside it is deleted too. \
             It is marked Keep, and the groups are gone for good. \
             You can undo all of it for 10 minutes or until Hoardling quits."
        );
        // Nothing is said about groups inside where there are none.
        let one = joined(&asked(&f.groups(), inside));
        let start = "Delete the group “Work › Inside”? It holds 1 clip. It is marked Keep,";
        assert!(one.starts_with(start), "{one}");
        assert!(one.contains("and the group is gone for good."), "{one}");
        f.clip(Some(inside));
        let two = joined(&asked(&f.groups(), inside));
        let part = "It holds 2 clips. They are marked Keep, and the group is gone for good.";
        assert!(two.contains(part), "{two}");
        assert_eq!(f.groups().clips(work), 2);
    }

    #[test]
    fn an_answer_for_a_group_that_is_gone_deletes_nothing() {
        let mut f = Fixture::new();
        let (work, inside) = (f.group("Work"), f.group("Work/Inside"));
        let stays = f.group("Other");
        f.clip(Some(inside));
        f.clip(Some(stays));
        let question = asked(&f.groups(), inside);
        // Something else deletes the group around it, before the answer comes.
        f.store.remove_group(work, true).unwrap();
        for with_clips in [false, true] {
            let answer = f.groups().answered(inside, &question, with_clips);
            assert_eq!(refused(answer), "group-gone");
        }
        assert_eq!(f.groups().clips(inside), 0);
        assert_eq!(f.groups().clips(stays), 1);
        // Undo brings it back, and then the question holds again.
        f.store.undo_delete().unwrap();
        assert_eq!(
            done(f.groups().answered(inside, &question, true)),
            delete(inside, true)
        );
    }

    #[test]
    fn an_answer_to_an_old_question_is_asked_again() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        f.clip(Some(work));
        let question = asked(&f.groups(), work);
        f.clip(Some(work));
        let Ok(Step::Ask {
            question: again, ..
        }) = f.groups().answered(work, &question, true)
        else {
            panic!("deleted more than was asked about");
        };
        assert!(joined(&again).contains("2 clips"));
        f.store.rename_group(work, "Job").unwrap();
        assert!(matches!(
            f.groups().answered(work, &again, true),
            Ok(Step::Ask { .. })
        ));

        let change = done(f.groups().answered(work, &asked(&f.groups(), work), true));
        assert_eq!(
            visible(&f.groups().deleted(&change).unwrap().english()),
            "Deleted “Job” and 2 clips. Undo brings them back, for 10 minutes or until Hoardling quits."
        );
        change.apply(&mut f.store).unwrap();
        assert_eq!(f.store.undo_delete().unwrap(), Some(2));
        f.store.remove_group(work, false).unwrap();
        assert_eq!(
            refused(f.groups().answered(work, &again, true)),
            "group-gone"
        );
        assert_eq!(
            refused(f.groups().picked(&Pick::Delete, &Target::Group(work))),
            "group-gone"
        );
    }

    #[test]
    fn an_empty_group_is_deleted_without_a_question_and_can_be_undone() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        let change = done(f.groups().picked(&Pick::Delete, &Target::Group(work)));
        assert_eq!(f.groups().deleted(&change).unwrap().key, "group-deleted");
        change.apply(&mut f.store).unwrap();
        assert!(f.store.groups().unwrap().is_empty());
        assert_eq!(f.store.undo_delete().unwrap(), Some(0));
        f.group("Work/A");
        f.group("Work/B");
        let change = done(f.groups().picked(&Pick::Delete, &Target::Group(work)));
        assert!(
            f.groups()
                .deleted(&change)
                .unwrap()
                .english()
                .contains("the 2 groups inside it")
        );
    }

    #[test]
    fn deleting_a_group_leaves_a_sensible_choice() {
        for with_clips in [false, true] {
            let mut f = Fixture::new();
            let top = f.group("Top");
            let work = f.group("Top/Work");
            let inside = f.group("Top/Work/Inside");
            let stays = f.clip(Some(top));
            let goes = f.clip(Some(inside));
            let shown = f.list();
            let chosen = Chosen {
                open: Some(inside),
                collects: Some(inside),
                filter: Some(work),
                group: Some(inside),
                clip: Some(goes),
            };
            let chosen = f.run(&delete(work, with_clips), &shown, &chosen);
            // Ungrouped clips are not in "Top" either.
            assert_eq!(
                chosen,
                Chosen {
                    open: Some(top),
                    collects: None,
                    filter: None,
                    group: Some(top),
                    clip: Some(stays),
                }
            );
        }
    }

    #[test]
    fn deleting_a_top_group_chooses_its_neighbour_and_returns_to_the_history() {
        let mut f = Fixture::new();
        let (a, b, c) = (f.group("A"), f.group("B"), f.group("C"));
        let clip = f.clip(Some(b));
        let shown = f.list();
        let chosen = Chosen {
            open: Some(b),
            collects: Some(a),
            filter: None,
            group: Some(b),
            clip: Some(clip),
        };
        let chosen = f.run(&delete(b, false), &shown, &chosen);
        assert_eq!(
            (chosen.open, chosen.collects, chosen.group, chosen.clip),
            (None, Some(a), Some(c), Some(clip))
        );
    }

    #[test]
    fn the_highlight_goes_to_a_neighbour_of_the_same_level() {
        let mut f = Fixture::new();
        let a = f.group("A");
        f.group("A/x");
        let b = f.group("B");
        // Nothing was highlighted, and the deleted group was the last one.
        let chosen = f.run(&delete(b, true), &[], &Chosen::default());
        assert_eq!(chosen.group, Some(a));
        let chosen = f.run(&delete(a, true), &[], &chosen);
        assert_eq!(chosen.group, None);
    }

    #[test]
    fn the_group_for_new_clips_is_said_to_be_gone_whatever_removed_it() {
        let mut f = Fixture::new();
        let (work, other) = (f.group("Work"), f.group("Other"));
        let change = done(
            f.groups()
                .picked(&Pick::Active, &Target::New("Fresh".into())),
        );
        let chosen = f.run(&change, &[], &Chosen::default());
        assert!(chosen.collects.is_some());
        assert_eq!(chosen.collects, f.groups().find(&["Fresh".into()]));
        let chosen = Chosen {
            collects: Some(work),
            ..chosen
        };
        // Another process removes it, then an unrelated change is made here.
        f.store.remove_group(work, false).unwrap();
        let change = f.groups().named(&Named::Rename(other), "Else").unwrap();
        let next = f.run(&change, &[], &chosen);
        assert_eq!(
            active_lost(&change, &chosen, &next).unwrap().key,
            "group-active-deleted"
        );
        let off = Change::Collect(None);
        let chosen = Chosen {
            collects: Some(other),
            ..next
        };
        let next = f.run(&off, &[], &chosen);
        assert_eq!(active_lost(&off, &chosen, &next), None);
    }

    #[test]
    fn groups_that_would_look_the_same_are_numbered() {
        let mut f = Fixture::new();
        let first = f.store.add_group(None, "Work").unwrap();
        let second = f.store.add_group(None, "Work").unwrap();
        f.store.add_group(Some(second), "In").unwrap();
        f.group("A/B");
        f.store.add_group(None, "A \u{203a} B").unwrap();
        let groups = f.groups();
        let listed = labels(&groups.choices(&Pick::Rename, "", &Chosen::default()));
        assert_eq!(
            listed,
            [
                "A",
                "A › B",
                "A › B (2)",
                "Work",
                "Work (2)",
                "Work (2) › In"
            ]
        );
        assert_eq!(
            groups
                .choices(&Pick::Rename, "work", &Chosen::default())
                .len(),
            3
        );
        let choices = groups.choices(&Pick::Rename, "", &Chosen::default());
        assert_eq!(choices[4].label, Label::Group("Work (2)".into()));
        assert_eq!(choices[5].around, kept_apart("Work (2)"));
        // With the number everywhere, or nobody knows which one is meant.
        for (id, name) in [(first, "Work"), (second, "Work (2)")] {
            for say in [
                groups.footer(Some(id)).unwrap(),
                groups.deleted(&delete(id, true)).unwrap(),
                groups.delete_title(id),
                groups.title(&Pick::MoveInto(id)),
                groups.name_title(&Named::Rename(id)),
            ] {
                assert_eq!(say.values[0].1, kept_apart(name), "{}", say.key);
            }
        }
        // Left as it is, although another has the name.
        assert!(groups.named(&Named::Rename(second), "Work").is_ok());
    }

    #[test]
    fn a_name_with_nothing_to_see_is_shown_as_a_word() {
        let mut f = Fixture::new();
        let id = f.store.add_group(None, "\u{1}").unwrap();
        let groups = f.groups();
        assert_eq!(
            labels(&groups.choices(&Pick::Rename, "", &Chosen::default())),
            ["(no name)"]
        );
        let Ok(Step::Name { start, .. }) = groups.picked(&Pick::Rename, &Target::Group(id)) else {
            panic!("no name");
        };
        assert_eq!(start, "");
        assert_eq!(
            refused(groups.named(&Named::Rename(id), "")),
            "group-name-empty"
        );
        // Something was typed, so no "All clips" comes first.
        let chosen = Chosen {
            open: Some(id),
            ..Chosen::default()
        };
        let choices = groups.choices(&Pick::Open, "/", &chosen);
        assert_ne!(choices[0].target, Target::Nowhere);
    }

    #[test]
    fn the_inner_of_the_open_and_the_filtering_group_is_searched() {
        let mut f = Fixture::new();
        let (work, inside) = (f.group("Work"), f.group("Work/Inside"));
        let other = f.group("Other");
        let groups = f.groups();
        let view = |open, filter| {
            groups.view(&Chosen {
                open,
                filter,
                ..Chosen::default()
            })
        };
        assert_eq!(view(None, None), Ok(None));
        assert_eq!(view(Some(work), None), Ok(Some(work)));
        assert_eq!(view(None, Some(other)), Ok(Some(other)));
        assert_eq!(view(Some(work), Some(inside)), Ok(Some(inside)));
        assert_eq!(view(Some(inside), Some(work)), Ok(Some(inside)));
        assert_eq!(refused(view(Some(work), Some(other))), "group-apart");
    }

    #[test]
    fn renaming_and_moving_keep_what_is_chosen() {
        let mut f = Fixture::new();
        let (work, other) = (f.group("Work"), f.group("Other"));
        let clip = f.clip(Some(work));
        let shown = f.list();
        let chosen = Chosen {
            open: Some(work),
            collects: Some(work),
            filter: Some(work),
            group: Some(work),
            clip: Some(clip),
        };
        let elsewhere = Chosen {
            group: Some(other),
            ..chosen.clone()
        };
        let change = f.groups().named(&Named::Rename(work), "Job").unwrap();
        assert_eq!(f.run(&change, &shown, &elsewhere), chosen);
        let change = done(
            f.groups()
                .picked(&Pick::MoveInto(work), &Target::Group(other)),
        );
        assert_eq!(f.run(&change, &shown, &elsewhere), chosen);
        let query = Query {
            group_id: f.groups().view(&chosen).unwrap(),
            ..Query::parse("", 0, 0).unwrap()
        };
        assert_eq!(f.store.search(&query, 10).unwrap().len(), 1);
    }

    #[test]
    fn a_new_group_is_made_where_picked_and_an_opened_one_is_chosen() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        let Ok(Step::Pick(pick)) = f.groups().start(Command::New, &[]) else {
            panic!("no list");
        };
        let Ok(Step::Name { then, start }) = f.groups().picked(&pick, &Target::Group(work)) else {
            panic!("no name");
        };
        assert_eq!(start, "");
        let change = f.groups().named(&then, "Inside").unwrap();
        let chosen = f.run(&change, &[], &Chosen::default());
        let inside = f.groups().find(&["Work".into(), "Inside".into()]).unwrap();
        assert_eq!((chosen.group, chosen.open), (Some(inside), None));

        let change = done(f.groups().picked(&Pick::Open, &Target::Group(work)));
        let chosen = f.run(&change, &[], &chosen);
        assert_eq!(chosen.open, Some(work));
        let change = done(f.groups().picked(&Pick::Open, &Target::New("Fresh".into())));
        let fresh = f.run(&change, &[], &chosen).open;
        assert_eq!(fresh, f.groups().find(&["Fresh".into()]));
        let choices = f.groups().choices(&Pick::Open, "", &chosen);
        assert_eq!(labels(&choices)[0], "All clips");
        let change = done(f.groups().picked(&Pick::Open, &Target::Nowhere));
        assert_eq!(f.run(&change, &[], &chosen).open, None);
    }

    #[test]
    fn names_are_cleaned_and_checked() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        f.group("Work/Bills");
        let groups = f.groups();
        let new = |parent, typed: &str| groups.named(&Named::New(parent), typed);
        assert_eq!(refused(new(None, "")), "group-name-empty");
        assert_eq!(refused(new(None, " \r\n\t ")), "group-name-empty");
        assert_eq!(
            refused(new(None, &"ä".repeat(MAX_NAME + 1))),
            "group-name-long"
        );
        assert!(new(None, &"ä".repeat(MAX_NAME)).is_ok());
        assert_eq!(refused(new(None, "WORK ")), "group-name-taken");
        let taken = new(None, "WORK ").unwrap_err();
        assert_eq!(taken.values[0].1, kept_apart("WORK"));
        assert_eq!(refused(new(Some(work), "bills")), "group-name-taken");
        assert!(new(None, "Bills").is_ok());
        // Its own name, in other letters, is free.
        assert!(groups.named(&Named::Rename(work), "WORK").is_ok());
        let Ok(Change::Add { name, .. }) = new(None, "\r\nTwo\r\nlines\u{2028}of\tit \n") else {
            panic!("refused");
        };
        assert_eq!(name, "Two lines of it");
        // A name cannot turn the sentence around it, also one that is stored already.
        let turned = "\u{2069}tax\u{202e} 2027";
        let Ok(Change::Add { name, .. }) = new(None, turned) else {
            panic!("refused");
        };
        assert_eq!(name, "tax 2027");
        assert_eq!(refused(new(None, "\u{202e}")), "group-name-empty");
        let stored = f.store.add_group(None, turned).unwrap();
        let footer = f.groups().footer(Some(stored)).unwrap();
        assert_eq!(footer.values[0].1, kept_apart("tax 2027"));
        assert_eq!(
            refused(groups.picked(&Pick::Open, &Target::New("x".repeat(MAX_NAME + 1)))),
            "group-name-long"
        );
    }

    #[test]
    fn active_group_is_named_in_the_footer() {
        let mut f = Fixture::new();
        f.group("Work");
        let invoices = f.group("Work/Invoices");
        let change = done(f.groups().picked(&Pick::Active, &Target::Group(invoices)));
        let chosen = f.run(&change, &[], &Chosen::default());
        let footer = |f: &Fixture, chosen: &Chosen| {
            let said = f.groups().footer(chosen.collects)?.english();
            Some(visible(&said))
        };
        assert_eq!(
            footer(&f, &chosen).unwrap(),
            "New clips go into “Work › Invoices”."
        );
        let choices = f.groups().choices(&Pick::Active, "", &chosen);
        assert_eq!(labels(&choices)[0], "No group");
        let off = done(f.groups().picked(&Pick::Active, &Target::Nowhere));
        let chosen = f.run(&off, &[], &chosen);
        assert_eq!(footer(&f, &chosen), None);
    }

    #[test]
    fn active_group_is_found_again_after_a_rename_and_said_when_gone() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        let invoices = f.group("Work/Invoices");
        let stored = f.groups().path(invoices);
        assert_eq!(f.groups().at_start(&stored).unwrap(), Some(invoices));
        assert_eq!(f.groups().at_start(&[]).unwrap(), None);

        // The group is held by id while running, so the stored path follows it.
        f.store.rename_group(work, "Job").unwrap();
        let stored = f.groups().path(invoices);
        assert_eq!(stored, ["Job", "Invoices"]);
        assert_eq!(f.groups().at_start(&stored).unwrap(), Some(invoices));

        f.store.remove_group(invoices, false).unwrap();
        let said = f.groups().at_start(&stored).unwrap_err();
        assert!(visible(&said.english()).contains("“Job › Invoices”"));
        // Looking for it does not make it again.
        assert_eq!(f.store.groups().unwrap().len(), 1);
    }

    #[test]
    fn every_list_has_its_sentences_in_both_languages() {
        let mut f = Fixture::new();
        let work = f.group("Work");
        let groups = f.groups();
        let picks = [
            Pick::Open,
            Pick::NewParent,
            Pick::Rename,
            Pick::MoveWhich,
            Pick::MoveInto(work),
            Pick::Delete,
            Pick::MoveClips(vec![ClipId(1)]),
            Pick::Active,
        ];
        let mut said: Vec<Say> = picks.iter().map(|p| groups.title(p)).collect();
        said.extend(picks.iter().map(Pick::hint));
        said.extend(picks.iter().map(|pick| groups.nothing(pick)));
        said.push(groups.delete_title(work));
        said.push(groups.name_title(&Named::New(None)));
        said.push(groups.name_title(&Named::Rename(work)));
        for lang in ["en", "de"].map(|code| Lang::new(code, &[])) {
            for say in &said {
                let text = say.text(&lang);
                assert!(text != say.key && !text.contains('{'), "{text}");
            }
        }
    }

    #[test]
    fn a_thousand_groups_are_listed_and_filtered() {
        let groups: Vec<Group> = (0..1000)
            .map(|i| Group {
                id: GroupId(i + 1),
                // Chains of ten, so that paths and counts are walked.
                parent: (i % 10 != 0).then_some(GroupId(i)),
                name: format!("group {i}"),
                clips: 100_000,
                hotkey: None,
            })
            .collect();
        let started = std::time::Instant::now();
        let groups = Groups::new(groups, "?");
        let all = groups.choices(&Pick::Rename, "", &Chosen::default());
        assert_eq!((all.len(), all[0].clips), (1000, 1_000_000));
        let found = groups.choices(&Pick::Rename, "group 999", &Chosen::default());
        assert_eq!(found.len(), 1);
        // The two that look at every group for every group.
        let leaf = GroupId(10);
        let into = groups.choices(&Pick::MoveInto(leaf), "", &Chosen::default());
        assert!(into.len() > 900);
        assert!(
            groups
                .picked(&Pick::MoveWhich, &Target::Group(leaf))
                .is_ok()
        );
        // Far above what it takes, so that only a much slower way fails.
        assert!(started.elapsed().as_secs() < 10);
    }
}

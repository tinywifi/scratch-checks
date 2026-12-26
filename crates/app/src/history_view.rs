//! The history commands without their window: what a command asks of the store, what it asks the
//! person first, what the footer says afterwards, and which clip is chosen then.

use std::collections::HashSet;
use std::time::Duration;

use crate::lang::Lang;
use hoardling_core::{ClipId, Error, Pin, Query, Row as Clip, Store, UNDO_MS};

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

    fn counted(key: &'static str, count: u64) -> Say {
        Say {
            count: Some(count),
            ..Say::new(key)
        }
    }

    /// The sentence, from `[say.history]` of the language files.
    pub fn said(&self, lang: &Lang) -> String {
        let key = format!("history.{}", self.key);
        let values: Vec<(&str, &str)> = (self.values.iter())
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        match self.count {
            Some(count) => lang.count(&key, count, &values),
            None => lang.say(&key, &values),
        }
    }

    #[cfg(test)]
    fn english(&self) -> String {
        self.said(&Lang::new("en", &[]))
    }

    #[cfg(test)]
    fn german(&self) -> String {
        self.said(&Lang::new("de", &[]))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Delete,
    UndoDelete,
    ForgetDeleted,
    ClearHistory,
    Keep,
    PinTop,
    PinBottom,
    Unpin,
    ShowKept,
    KeptFirst,
    SetExpiry,
    ShowInHistory,
    PasteMovesUp,
    OpenOn,
}

/// What the commands need to know besides the chosen clips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// Deleted clips can be brought back.
    pub undo: bool,
    /// How many clips clearing the history would delete. Only read when `undo` is off.
    pub clearable: u64,
    /// How many deleted clips are still in the history file.
    pub waiting: u64,
    /// The list shows kept and pinned clips only.
    pub kept_only: bool,
    pub kept_first: bool,
    pub paste_moves_up: bool,
    /// The setting `open_on` is `last`.
    pub open_on_last: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Do(Change),
    /// Show the sentences with "No" chosen. Only "Yes" applies the change.
    /// Show `choice_label` for each of `EXPIRY_CHOICES` and a field for a typed time, then call
    /// `expiry`.
    Expiry(Vec<ClipId>),
    Ask {
        question: Vec<Say>,
        change: Change,
    },
}

/// What a command finally asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Delete {
        ids: Vec<ClipId>,
        undo: bool,
    },
    Clear {
        undo: bool,
    },
    Undo,
    /// `count` is only for the footer: all deleted clips go.
    Forget {
        count: u64,
    },
    Keep {
        ids: Vec<ClipId>,
        on: bool,
    },
    Pin {
        ids: Vec<ClipId>,
        pin: Option<Pin>,
    },
    /// Nothing for the store: the query gets `kept`.
    ShowKept(bool),
    /// Nothing for the store: the setting `kept_first`.
    KeptFirst(bool),
    /// `at` in milliseconds; `None` takes the expiry time away.
    Expire {
        ids: Vec<ClipId>,
        at: Option<i64>,
    },
    /// Nothing for the store: clear the search and the kept filter, then call `show_in_history`.
    ShowInHistory(ClipId),
    /// Nothing for the store: the setting `paste_moves_up`.
    PasteMovesUp(bool),
    /// Nothing for the store: the setting `open_on`.
    OpenOnLast(bool),
    /// A pasted clip moves to the top.
    Touch {
        id: ClipId,
        at: i64,
    },
}

impl Change {
    /// The only place that writes to the store. Returns how many clips it was; `None` after
    /// `Undo` means there was nothing to bring back.
    pub fn apply(&self, store: &mut Store) -> Result<Option<u64>, Error> {
        // The store skips clips that are gone without saying so.
        let count = |store: &Store, ids: &[ClipId]| -> Result<Option<u64>, Error> {
            let mut there = 0;
            for &id in ids {
                there += u64::from(store.row(id)?.is_some());
            }
            Ok(Some(there))
        };
        Ok(match self {
            Change::Delete { ids, undo: true } => Some(store.delete(ids)? as u64),
            Change::Delete { ids, undo: false } => Some(store.delete_now(ids)? as u64),
            Change::Clear { undo } => {
                let cleared = store.clear_history()?;
                if !undo {
                    store.end_undo()?;
                }
                Some(cleared as u64)
            }
            Change::Undo => store.undo_delete()?.map(|n| n as u64),
            Change::Forget { .. } => {
                let waiting = store.deleted_waiting()?;
                store.forget_deleted()?;
                Some(waiting)
            }
            Change::Keep { ids, on } => {
                let there = count(store, ids)?;
                store.set_keep(ids, *on)?;
                there
            }
            Change::Pin { ids, pin } => {
                let there = count(store, ids)?;
                store.set_pin(ids, *pin)?;
                there
            }
            Change::Expire { ids, at } => {
                let there = count(store, ids)?;
                store.set_expires_at(ids, *at)?;
                there
            }
            Change::Touch { id, at } => {
                store.touch(*id, *at)?;
                Some(1)
            }
            Change::ShowKept(_)
            | Change::KeptFirst(_)
            | Change::ShowInHistory(_)
            | Change::PasteMovesUp(_)
            | Change::OpenOnLast(_) => None,
        })
    }

    /// The command whose key takes the change back, for the `key` of `footer`.
    pub fn taken_back_by(&self) -> Option<&'static str> {
        match self {
            Change::Delete { undo: true, .. } | Change::Clear { undo: true } => Some("undo-delete"),
            _ => None,
        }
    }

    // The clips the change names, which may leave their place in the list.
    fn ids(&self) -> &[ClipId] {
        match self {
            Change::Delete { ids, .. }
            | Change::Keep { ids, .. }
            | Change::Pin { ids, .. }
            | Change::Expire { ids, .. } => ids,
            Change::Touch { id, .. } => std::slice::from_ref(id),
            _ => &[],
        }
    }
}

/// `chosen` are the marked clips, or else the highlighted one, in the order of the list.
pub fn start(command: Command, chosen: &[Clip], state: &State) -> Result<Step, Say> {
    let ids = |of: &dyn Fn(&Clip) -> bool| -> Vec<ClipId> {
        chosen.iter().filter(|c| of(c)).map(|c| c.id).collect()
    };
    let needs_clip = matches!(
        command,
        Command::Delete
            | Command::Keep
            | Command::PinTop
            | Command::PinBottom
            | Command::Unpin
            | Command::SetExpiry
    );
    if needs_clip && chosen.is_empty() {
        return Err(Say::new("no-clip"));
    }
    let pin = |to: Option<Pin>, refusal| {
        let ids = ids(&|c| c.pin != to);
        if ids.is_empty() {
            Err(Say::new(refusal))
        } else {
            Ok(Step::Do(Change::Pin { ids, pin: to }))
        }
    };
    match command {
        // One rule for a mixed choice: all get the mark; only when all have it, all lose it.
        Command::Keep => {
            let on = !chosen.iter().all(|c| c.keep);
            let ids = ids(&|c| c.keep != on);
            Ok(Step::Do(Change::Keep { ids, on }))
        }
        Command::PinTop => pin(Some(Pin::Top), "pinned-top-already"),
        Command::PinBottom => pin(Some(Pin::Bottom), "pinned-bottom-already"),
        Command::Unpin => pin(None, "not-pinned"),
        Command::SetExpiry => Ok(Step::Expiry(ids(&|_| true))),
        Command::ShowInHistory => match chosen {
            [one] => Ok(Step::Do(Change::ShowInHistory(one.id))),
            [] => Err(Say::new("no-clip")),
            _ => Err(Say::new("one-clip")),
        },
        Command::PasteMovesUp => Ok(Step::Do(Change::PasteMovesUp(!state.paste_moves_up))),
        Command::OpenOn => Ok(Step::Do(Change::OpenOnLast(!state.open_on_last))),
        Command::ShowKept => Ok(Step::Do(Change::ShowKept(!state.kept_only))),
        Command::KeptFirst => Ok(Step::Do(Change::KeptFirst(!state.kept_first))),
        Command::Delete => {
            let ids = ids(&|_| true);
            let change = Change::Delete {
                ids,
                undo: state.undo,
            };
            Ok(if state.undo {
                Step::Do(change)
            } else {
                let question = vec![
                    Say::counted("delete-ask", chosen.len() as u64),
                    Say::new("delete-stays"),
                    Say::new("no-undo"),
                ];
                Step::Ask { question, change }
            })
        }
        Command::UndoDelete if !state.undo => Err(Say::new("undo-off")),
        Command::UndoDelete => Ok(Step::Do(Change::Undo)),
        Command::ForgetDeleted if state.waiting == 0 => Err(Say::new("none-waiting")),
        Command::ForgetDeleted => Ok(Step::Ask {
            question: vec![
                Say::counted("forget-ask", state.waiting),
                Say::new("forget-stays"),
            ],
            change: Change::Forget {
                count: state.waiting,
            },
        }),
        // `clearable` is not read while undo is on.
        Command::ClearHistory if state.undo => Ok(Step::Do(Change::Clear { undo: true })),
        Command::ClearHistory if state.clearable == 0 => Err(Say::new("nothing-to-clear")),
        Command::ClearHistory => Ok(Step::Ask {
            question: vec![
                Say::counted("clear-ask", state.clearable),
                Say::new("clear-stays"),
                Say::new("no-undo"),
            ],
            change: Change::Clear { undo: false },
        }),
    }
}

/// The footer after `change`, made at `done_at`; `done` is what `apply` returned. `key` is the
/// shown name of the key for `Change::taken_back_by`, empty if it has none. Call it again when
/// the footer is redrawn, so that the way back goes away with the undo time. While the search
/// field holds text (`typing`), the key may undo typing, so the command is named instead.
pub fn footer(
    change: &Change,
    done: Option<u64>,
    key: &str,
    typing: bool,
    done_at: i64,
    now: i64,
) -> Option<Say> {
    let n = done.unwrap_or(0);
    let counted = |name| Some(Say::counted(name, n));
    match change {
        Change::Clear { .. } if n == 0 => Some(Say::new("nothing-to-clear")),
        Change::Delete { .. }
        | Change::Keep { .. }
        | Change::Pin { .. }
        | Change::Expire { .. }
            if n == 0 =>
        {
            Some(clip_gone())
        }
        Change::Delete { undo, .. } | Change::Clear { undo } => {
            // The store takes a step this far in either direction, for a clock set back.
            if !undo || now.abs_diff(done_at) > UNDO_MS.unsigned_abs() {
                counted("deleted")
            } else if key.is_empty() || typing {
                counted("deleted-command")
            } else {
                let mut say = Say::counted("deleted-back", n);
                say.values.push(("key", key.to_string()));
                Some(say)
            }
        }
        Change::Undo => match done {
            None => Some(Say::new("nothing-to-undo")),
            Some(0) => Some(Say::new("group-back")),
            Some(_) => counted("brought-back"),
        },
        Change::Forget { count } => Some(Say::counted("forgotten", done.unwrap_or(*count))),
        Change::Keep { on, .. } => counted(if *on { "kept" } else { "unkept" }),
        Change::Pin { pin, .. } => counted(match pin {
            Some(Pin::Top) => "pinned-top",
            Some(Pin::Bottom) => "pinned-bottom",
            None => "unpinned",
        }),
        Change::Expire { at: Some(_), .. } => counted("expiry-set"),
        Change::Expire { at: None, .. } => counted("expiry-removed"),
        Change::ShowKept(true) => Some(Say::new("kept-only-on")),
        Change::ShowKept(false) => Some(Say::new("kept-only-off")),
        Change::KeptFirst(true) => Some(Say::new("kept-first-on")),
        Change::KeptFirst(false) => Some(Say::new("kept-first-off")),
        Change::PasteMovesUp(true) => Some(Say::new("paste-moves-up-on")),
        Change::PasteMovesUp(false) => Some(Say::new("paste-moves-up-off")),
        Change::OpenOnLast(true) => Some(Say::new("open-on-last")),
        Change::OpenOnLast(false) => Some(Say::new("open-on-newest")),
        Change::ShowInHistory(_) | Change::Touch { .. } => None,
    }
}

/// The clip to highlight after `change`. `before` and `now` are the list as shown before and
/// after it, `cursor` is the highlighted clip.
pub fn after(
    change: &Change,
    before: &[Clip],
    now: &[Clip],
    cursor: Option<ClipId>,
) -> Option<ClipId> {
    let changed: HashSet<ClipId> = change.ids().iter().copied().collect();
    let shown: HashSet<ClipId> = now.iter().map(|c| c.id).collect();
    let listed: HashSet<ClipId> = before.iter().map(|c| c.id).collect();
    let at = |list: &[Clip], id| list.iter().position(|c| c.id == id);
    let Some(cursor) = cursor else {
        return now.first().map(|c| c.id);
    };
    // A clip has moved when other clips are next to it on both sides. One side alone also changes
    // when that neighbour is copied again. New copies do not count.
    let stays = |id: &ClipId| !changed.contains(id) && shown.contains(id) && listed.contains(id);
    let below = |list: &[Clip]| {
        let mut rest = list.iter().skip_while(|c| c.id != cursor).skip(1);
        rest.find(|c| stays(&c.id)).map(|c| c.id)
    };
    let above = |list: &[Clip]| {
        let mut rest = list.iter().rev().skip_while(|c| c.id != cursor).skip(1);
        rest.find(|c| stays(&c.id)).map(|c| c.id)
    };
    if shown.contains(&cursor)
        && (!changed.contains(&cursor)
            || below(before) == below(now)
            || above(before) == above(now))
    {
        return Some(cursor);
    }
    let was = at(before, cursor).unwrap_or(0);
    let stayed = |c: &&Clip| shown.contains(&c.id) && !changed.contains(&c.id);
    before
        .iter()
        .skip(was + 1)
        .find(stayed)
        .or_else(|| before.iter().take(was).rev().find(stayed))
        .or_else(|| now.get(was.min(now.len().saturating_sub(1))))
        .map(|c| c.id)
}

/// The history list: clips pinned to the top, then `kept`, then `page`, then clips pinned to the
/// bottom. `pinned` is `Store::pinned`. `kept` is every kept clip while kept clips come first,
/// and empty otherwise.
pub fn listed(pinned: &[Clip], kept: &[Clip], page: &[Clip]) -> Vec<Clip> {
    let at = |end| pinned.iter().filter(move |c| c.pin == Some(end));
    let kept = kept.iter().filter(|c| c.pin.is_none());
    let first: HashSet<ClipId> = kept.clone().map(|c| c.id).collect();
    let rest = page
        .iter()
        .filter(|c| c.pin.is_none() && !first.contains(&c.id));
    at(Pin::Top)
        .chain(kept)
        .chain(rest)
        .chain(at(Pin::Bottom))
        .cloned()
        .collect()
}

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const LONGEST: u64 = 3650 * DAY;

pub const EXPIRY_CHOICES: [Option<Duration>; 5] = [
    None,
    Some(Duration::from_secs(HOUR)),
    Some(Duration::from_secs(DAY)),
    Some(Duration::from_secs(7 * DAY)),
    Some(Duration::from_secs(30 * DAY)),
];

// In the largest unit that fits, rounded up.
fn span(secs: u64, [minutes, hours, days]: [&'static str; 3]) -> Say {
    let m = secs.div_ceil(MINUTE);
    if m < 60 {
        Say::counted(minutes, m)
    } else if m.div_ceil(60) < 24 {
        Say::counted(hours, m.div_ceil(60))
    } else {
        Say::counted(days, secs.div_ceil(DAY))
    }
}

pub fn choice_label(after: Option<Duration>) -> Say {
    let Some(after) = after else {
        return Say::new("expiry-never");
    };
    let keys = [
        "expiry-after-minutes",
        "expiry-after-hours",
        "expiry-after-days",
    ];
    span(after.as_secs(), keys)
}

/// A typed time such as "3 days", "2 h" or "2 Std.". The error is what to tell the person.
pub fn typed_time(typed: &str) -> Result<Duration, Say> {
    let typed = typed.trim().to_lowercase();
    if typed.is_empty() {
        return Err(Say::new("time-empty"));
    }
    let end = typed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(typed.len());
    let (number, unit) = typed.split_at(end);
    let unit = unit.trim();
    let each = match unit.strip_suffix('.').unwrap_or(unit) {
        "m" => return Err(Say::new("time-m")),
        "min" | "mins" | "minute" | "minutes" | "minuten" => MINUTE,
        "h" | "hr" | "hrs" | "hour" | "hours" | "std" | "stunde" | "stunden" => HOUR,
        "d" | "day" | "days" | "t" | "tag" | "tage" | "tagen" => DAY,
        "w" | "week" | "weeks" | "woche" | "wochen" => 7 * DAY,
        _ => return Err(Say::new("time-unknown")),
    };
    if number.is_empty() {
        return Err(Say::new("time-unknown"));
    }
    // Digits only, so parsing fails only when the number is too large.
    let secs = number.parse::<u64>().ok().and_then(|n| n.checked_mul(each));
    match secs {
        Some(0) => Err(Say::new("time-zero")),
        Some(secs) if secs <= LONGEST => Ok(Duration::from_secs(secs)),
        _ => Err(Say::new("time-long")),
    }
}

/// The change for a choice or a typed time.
pub fn expiry(ids: Vec<ClipId>, after: Option<Duration>, now: i64) -> Change {
    let at = after.map(|after| {
        let ms = i64::try_from(after.as_millis()).unwrap_or(i64::MAX);
        now.saturating_add(ms)
    });
    Change::Expire { ids, at }
}

/// What the row of a clip with an expiry time says.
pub fn expires(at: i64, now: i64) -> Say {
    if at <= now {
        return Say::new("expires-now");
    }
    let keys = ["expires-minutes", "expires-hours", "expires-days"];
    span(at.abs_diff(now).div_ceil(1000), keys)
}

/// The list without a search: `page` with the pins at their ends and, with `kept_first`, the kept
/// clips before the others. If the clip `around` is not among them, the part of the history around it.
pub fn history(
    store: &Store,
    page: Vec<Clip>,
    limit: u32,
    kept_first: bool,
    around: Option<ClipId>,
) -> Result<Vec<Clip>, Error> {
    let kept = match Query::parse("is:kept", 0, 0) {
        Ok(query) if kept_first => store.search(&query, limit)?,
        _ => Vec::new(),
    };
    // shortcut: pins at the bottom follow the first page, move them once the list loads in parts.
    let rows = listed(&store.pinned()?, &kept, &page);
    let Some(id) = around.filter(|id| !rows.iter().any(|row| row.id == *id)) else {
        return Ok(rows);
    };
    Ok(show_in_history(store, id)?.map_or(rows, |shown| shown.rows))
}

/// How many clips `show_in_history` loads on each side, more than a window shows.
pub const EACH_SIDE: u32 = 50;

/// A part of the history around one clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// In history order, newest first, pinned clips in their own places.
    pub rows: Vec<Clip>,
    /// Where the clip is in `rows`. It stays chosen.
    pub index: usize,
}

/// `None` when the clip is gone; then say `clip_gone`.
pub fn show_in_history(store: &Store, id: ClipId) -> Result<Option<Shown>, Error> {
    let rows = store.around(id, EACH_SIDE)?;
    let index = rows.iter().position(|c| c.id == id);
    Ok(index.map(|index| Shown { rows, index }))
}

pub fn clip_gone() -> Say {
    Say::new("clip-gone")
}

/// The row to show at the top of a window of `visible` rows, so that row `index` of `len` is in
/// the middle as far as there are rows on both sides.
pub fn first_row(index: usize, len: usize, visible: usize) -> usize {
    index
        .saturating_sub(visible / 2)
        .min(len.saturating_sub(visible))
}

/// The clip chosen when the window opens. `last_used` is the row of the clip used last, `None`
/// when it is gone. A last used clip that is not in `list` has to be loaded with
/// `show_in_history`.
pub fn opening(open_on_last: bool, last_used: Option<&Clip>, list: &[Clip]) -> Option<ClipId> {
    match last_used {
        Some(last) if open_on_last => Some(last.id),
        // By age, as pinned clips stand above the newest one.
        _ => list.iter().max_by_key(|c| c.seq).map(|c| c.id),
    }
}

/// The change after a paste. `None` leaves order, highlight and scroll position as they are.
pub fn pasted(moves_up: bool, id: ClipId, at: i64) -> Option<Change> {
    moves_up.then_some(Change::Touch { id, at })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoardling_core::{Capture, Format, Kind};

    fn state() -> State {
        State {
            undo: true,
            clearable: 3,
            waiting: 2,
            kept_only: false,
            kept_first: false,
            paste_moves_up: true,
            open_on_last: false,
        }
    }

    fn clip(id: i64) -> Clip {
        Clip {
            id: ClipId(id),
            seq: id,
            kind: Kind::Text,
            preview: String::new(),
            source_app: None,
            used_at: 0,
            size: 1,
            keep: false,
            group: None,
            pin: None,
            title: None,
            hotkey: None,
            template: false,
        }
    }

    fn list(ids: &[i64]) -> Vec<Clip> {
        ids.iter().map(|&id| clip(id)).collect()
    }

    fn stored(texts: &[&str]) -> (Store, Vec<ClipId>) {
        let mut store = Store::in_memory().unwrap();
        let ids = texts
            .iter()
            .map(|text| {
                let format = Format {
                    name: "text/plain".into(),
                    data: (*text).into(),
                };
                let capture = Capture {
                    formats: vec![format],
                    source_app: None,
                    at: 1,
                    origin: Default::default(),
                };
                store.add(&capture).unwrap();
                store.recent(1, None).unwrap()[0].id
            })
            .collect();
        (store, ids)
    }

    fn left(store: &Store) -> usize {
        store.recent(100, None).unwrap().len()
    }

    fn done(command: Command, chosen: &[Clip], state: &State) -> Change {
        match start(command, chosen, state) {
            Ok(Step::Do(change)) => change,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn delete_asks_only_when_it_cannot_be_undone() {
        let marked = list(&[2, 1]);
        let ids = vec![ClipId(2), ClipId(1)];
        let change = done(Command::Delete, &marked, &state());
        assert_eq!(
            change,
            Change::Delete {
                ids: ids.clone(),
                undo: true
            }
        );

        let off = State {
            undo: false,
            ..state()
        };
        let Ok(Step::Ask { question, change }) = start(Command::Delete, &marked, &off) else {
            panic!("no question");
        };
        assert_eq!(change, Change::Delete { ids, undo: false });
        assert_eq!(question[0].english(), "Delete 2 clips?");
        assert_eq!(question[2].english(), "This cannot be undone.");

        let nothing = start(Command::Delete, &[], &state()).unwrap_err();
        assert_eq!(nothing.key, "no-clip");
    }

    #[test]
    fn delete_without_undo_leaves_nothing_to_bring_back() {
        let (mut store, ids) = stored(&["a", "b"]);
        let change = Change::Delete {
            ids: vec![ids[0]],
            undo: false,
        };
        assert_eq!(change.apply(&mut store).unwrap(), Some(1));
        assert_eq!(Change::Undo.apply(&mut store).unwrap(), None);
        assert_eq!(left(&store), 1);
    }

    #[test]
    fn clear_keeps_what_never_expires() {
        let (mut store, ids) = stored(&["kept", "pinned", "grouped", "plain"]);
        store.set_keep(&[ids[0]], true).unwrap();
        store.set_pin(&[ids[1]], Some(Pin::Top)).unwrap();
        let group = store.add_group(None, "g").unwrap();
        store.set_group(&[ids[2]], Some(group)).unwrap();
        let change = done(Command::ClearHistory, &[], &state());
        assert_eq!(change.apply(&mut store).unwrap(), Some(1));
        assert_eq!(left(&store), 3);
    }

    #[test]
    fn undo_brings_all_back_in_one_step() {
        let (mut store, ids) = stored(&["a", "b", "c"]);
        let change = Change::Delete { ids, undo: true };
        assert_eq!(change.apply(&mut store).unwrap(), Some(3));
        let undo = done(Command::UndoDelete, &[], &state());
        assert_eq!(undo.apply(&mut store).unwrap(), Some(3));
        assert_eq!(left(&store), 3);
    }

    #[test]
    fn clearing_and_forgetting_ask_with_their_counts() {
        let off = State {
            undo: false,
            ..state()
        };
        let Ok(Step::Ask { question, change }) = start(Command::ClearHistory, &[], &off) else {
            panic!("no question");
        };
        assert_eq!(change, Change::Clear { undo: false });
        assert_eq!(
            question[0].english(),
            "Clear the history and delete 3 clips?"
        );
        assert_eq!(question[1].key, "clear-stays");

        let Ok(Step::Ask { question, change }) = start(Command::ForgetDeleted, &[], &state())
        else {
            panic!("no question");
        };
        assert_eq!(change, Change::Forget { count: 2 });
        assert!(question[0].english().starts_with("Remove 2 deleted clips"));
        assert_eq!(question[1].key, "forget-stays");

        let none = State {
            waiting: 0,
            clearable: 0,
            ..state()
        };
        let refused = |command| start(command, &[], &none).unwrap_err().key;
        assert_eq!(refused(Command::ForgetDeleted), "none-waiting");
        // Without undo the count is asked for, so it is known.
        let none = State {
            undo: false,
            ..none
        };
        let cleared = start(Command::ClearHistory, &[], &none);
        assert_eq!(cleared.unwrap_err().key, "nothing-to-clear");
        let off = start(
            Command::UndoDelete,
            &[],
            &State {
                undo: false,
                ..state()
            },
        );
        assert_eq!(off.unwrap_err().key, "undo-off");
    }

    #[test]
    fn forgetting_ends_the_undo() {
        let (mut store, ids) = stored(&["a"]);
        store.delete(&ids).unwrap();
        Change::Forget { count: 1 }.apply(&mut store).unwrap();
        assert_eq!(store.undo_delete().unwrap(), None);
    }

    #[test]
    fn forgetting_deletes_the_copy_from_before_an_update_too() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("clips.db")).unwrap().store;
        let copy = dir.path().join("clips.db.before-update-1798000000000");
        std::fs::write(&copy, "still has the deleted clips").unwrap();
        Change::Forget { count: 1 }.apply(&mut store).unwrap();
        assert!(!copy.exists());
    }

    #[test]
    fn footer_names_the_key_only_while_it_works() {
        let change = Change::Delete {
            ids: Vec::new(),
            undo: true,
        };
        let said =
            |change: &Change, key, now| footer(change, Some(12), key, false, 0, now).unwrap();
        assert_eq!(
            said(&change, "Ctrl+Z", 0).english(),
            "12 clips deleted, Ctrl+Z brings them back."
        );
        assert_eq!(
            said(&change, "Strg+Z", UNDO_MS).german(),
            "12 Clips gelöscht, Strg+Z holt sie zurück."
        );
        assert_eq!(said(&change, "", 0).key, "deleted-command");
        assert_eq!(
            said(&change, "Ctrl+Z", UNDO_MS + 1).english(),
            "12 clips deleted."
        );
        let off = Change::Delete {
            ids: Vec::new(),
            undo: false,
        };
        assert_eq!(said(&off, "Ctrl+Z", 0).key, "deleted");
        assert_eq!(
            said(&Change::Clear { undo: true }, "Ctrl+Z", 0).key,
            "deleted-back"
        );
        assert_eq!(change.taken_back_by(), Some("undo-delete"));

        let back = |done| footer(&Change::Undo, done, "", false, 0, 0).unwrap().key;
        assert_eq!(back(None), "nothing-to-undo");
        assert_eq!(back(Some(0)), "group-back");
        assert_eq!(back(Some(2)), "brought-back");
    }

    #[test]
    fn delete_highlights_the_clip_below_and_never_jumps_up() {
        let before = list(&[5, 4, 3, 2, 1]);
        let delete = |ids: &[i64], now: &[i64], cursor| {
            let change = Change::Delete {
                ids: ids.iter().map(|&i| ClipId(i)).collect(),
                undo: true,
            };
            after(&change, &before, &list(now), Some(ClipId(cursor))).map(|id| id.0)
        };
        assert_eq!(delete(&[3], &[5, 4, 2, 1], 3), Some(2));
        assert_eq!(delete(&[1], &[5, 4, 3, 2], 1), Some(2));
        assert_eq!(delete(&[4, 3], &[5, 2, 1], 4), Some(2));
        // Marked clips away from the highlight.
        assert_eq!(delete(&[5, 1], &[4, 3, 2], 3), Some(3));
        assert_eq!(delete(&[5, 4, 3, 2, 1], &[], 3), None);
        // All loaded clips went and older ones came: stay at the same place.
        assert_eq!(delete(&[5, 4, 3, 2, 1], &[9, 8, 7], 3), Some(7));
    }

    #[test]
    fn keep_marks_all_and_removes_only_when_all_have_it() {
        let mut chosen = list(&[2, 1]);
        chosen[0].keep = true;
        let marked = done(Command::Keep, &chosen, &state());
        assert_eq!(
            marked,
            Change::Keep {
                ids: vec![ClipId(1)],
                on: true
            }
        );
        chosen[1].keep = true;
        let removed = done(Command::Keep, &chosen, &state());
        let ids = vec![ClipId(2), ClipId(1)];
        assert_eq!(removed, Change::Keep { ids, on: false });
    }

    #[test]
    fn pins_change_only_the_clips_that_differ() {
        let mut chosen = list(&[3, 2, 1]);
        chosen[0].pin = Some(Pin::Top);
        chosen[1].pin = Some(Pin::Bottom);
        let top = done(Command::PinTop, &chosen, &state());
        let ids = vec![ClipId(2), ClipId(1)];
        assert_eq!(
            top,
            Change::Pin {
                ids,
                pin: Some(Pin::Top)
            }
        );
        let unpin = done(Command::Unpin, &chosen, &state());
        let ids = vec![ClipId(3), ClipId(2)];
        assert_eq!(unpin, Change::Pin { ids, pin: None });
        let refused = |command, chosen: &[Clip]| start(command, chosen, &state()).unwrap_err().key;
        assert_eq!(refused(Command::PinTop, &chosen[..1]), "pinned-top-already");
        assert_eq!(refused(Command::Unpin, &chosen[2..]), "not-pinned");
        assert_eq!(refused(Command::Keep, &[]), "no-clip");
    }

    #[test]
    fn keep_and_pin_reach_the_store() {
        let (mut store, ids) = stored(&["a", "b"]);
        let keep = Change::Keep {
            ids: ids.clone(),
            on: true,
        };
        assert_eq!(keep.apply(&mut store).unwrap(), Some(2));
        let pin = Change::Pin {
            ids: vec![ids[0]],
            pin: Some(Pin::Top),
        };
        pin.apply(&mut store).unwrap();
        assert!(store.row(ids[1]).unwrap().unwrap().keep);
        assert_eq!(store.pinned().unwrap()[0].id, ids[0]);

        let said = footer(&keep, Some(2), "Ctrl+K", false, 0, 0).unwrap();
        assert_eq!(said.english(), "2 clips kept.");
        assert_eq!(keep.taken_back_by(), None);
        assert_eq!(
            footer(&pin, Some(1), "", false, 0, 0).unwrap().key,
            "pinned-top"
        );
    }

    #[test]
    fn highlight_stays_in_place_when_its_clip_moves_away() {
        let before = list(&[5, 4, 3]);
        let pin = Change::Pin {
            ids: vec![ClipId(4)],
            pin: Some(Pin::Top),
        };
        let now = list(&[4, 5, 3]);
        assert_eq!(after(&pin, &before, &now, Some(ClipId(4))), Some(ClipId(3)));
        let keep = Change::Keep {
            ids: vec![ClipId(4)],
            on: true,
        };
        assert_eq!(
            after(&keep, &before, &before, Some(ClipId(4))),
            Some(ClipId(4))
        );
        // A copy made meanwhile shifts the clip down without moving it.
        let now = list(&[9, 5, 4, 3]);
        assert_eq!(
            after(&keep, &before, &now, Some(ClipId(4))),
            Some(ClipId(4))
        );
    }

    #[test]
    fn kept_first_lists_all_kept_clips() {
        let mut all = list(&[6, 5, 4, 3, 2, 1]);
        all[1].pin = Some(Pin::Bottom);
        all[3].pin = Some(Pin::Top);
        all[5].keep = true;
        let pinned = vec![all[3].clone(), all[1].clone()];
        // The kept clip 1 is further down than the loaded page.
        let kept = vec![all[1].clone(), all[3].clone(), all[5].clone()];
        let ids = |rows: Vec<Clip>| rows.iter().map(|c| c.id.0).collect::<Vec<_>>();
        assert_eq!(ids(listed(&pinned, &kept, &all[..3])), [3, 1, 6, 4, 5]);
        assert_eq!(ids(listed(&pinned, &[], &all[..3])), [3, 6, 4, 5]);
    }

    #[test]
    fn typed_times_in_both_languages() {
        let secs = |typed| {
            typed_time(typed)
                .map(|d| d.as_secs())
                .map_err(|say| say.key)
        };
        assert_eq!(secs("3 days"), Ok(3 * DAY));
        assert_eq!(secs(" 2 h "), Ok(2 * HOUR));
        assert_eq!(secs("2h"), Ok(2 * HOUR));
        assert_eq!(secs("2 Std."), Ok(2 * HOUR));
        assert_eq!(secs("1 Stunde"), Ok(HOUR));
        assert_eq!(secs("5 Minuten"), Ok(5 * MINUTE));
        assert_eq!(secs("3 TAGE"), Ok(3 * DAY));
        assert_eq!(secs("2 Wochen"), Ok(14 * DAY));
        assert_eq!(secs("3650 d"), Ok(LONGEST));
        assert_eq!(secs(""), Err("time-empty"));
        for bad in ["soon", "3", "-1 h", "1.5 h", "1 day 2 h", "3 months", "h 3"] {
            assert_eq!(secs(bad), Err("time-unknown"), "{bad}");
        }
        // Could be months, and the clip would be gone for good.
        assert_eq!(secs("3 m"), Err("time-m"));
        assert_eq!(secs("3m"), Err("time-m"));
        assert_eq!(secs("0 h"), Err("time-zero"));
        assert_eq!(secs("3651 d"), Err("time-long"));
        assert_eq!(secs("99999999999999999999 d"), Err("time-long"));
    }

    #[test]
    fn an_expiry_is_set_removed_and_said_on_the_row() {
        let (mut store, ids) = stored(&["a"]);
        let marked = list(&[ids[0].0]);
        let Ok(Step::Expiry(chosen)) = start(Command::SetExpiry, &marked, &state()) else {
            panic!("no choices");
        };
        let three_days = EXPIRY_CHOICES[2].map(|day| day * 3);
        let set = expiry(chosen.clone(), three_days, 1_000);
        assert_eq!(set.apply(&mut store).unwrap(), Some(1));
        let at = store.details(ids[0]).unwrap().unwrap().expires_at.unwrap();
        assert_eq!(expires(at, 1_000).english(), "Expires in 3 days");
        assert_eq!(expires(at, at - 3_600_000).german(), "Läuft in 1 Stunde ab");
        assert_eq!(
            expires(at, at - 90 * 60_000).english(),
            "Expires in 2 hours"
        );
        assert_eq!(expires(at, at - 1).english(), "Expires in 1 minute");
        assert_eq!(expires(at, at).english(), "Expires now");
        assert_eq!(
            footer(&set, Some(1), "", false, 0, 0).unwrap().key,
            "expiry-set"
        );

        expiry(chosen, None, 1_000).apply(&mut store).unwrap();
        assert_eq!(store.details(ids[0]).unwrap().unwrap().expires_at, None);
        let labels: Vec<String> = EXPIRY_CHOICES.map(|c| choice_label(c).english()).into();
        assert_eq!(
            labels,
            [
                "Never",
                "After 1 hour",
                "After 1 day",
                "After 7 days",
                "After 30 days"
            ]
        );
    }

    #[test]
    fn show_in_history_keeps_the_clip_selected() {
        let (mut store, ids) = stored(&["a", "b", "c", "d", "e"]);
        let show = done(Command::ShowInHistory, &list(&[ids[2].0]), &state());
        assert_eq!(show, Change::ShowInHistory(ids[2]));
        for (clip, index) in [(ids[2], 2), (ids[4], 0), (ids[0], 4)] {
            let shown = show_in_history(&store, clip).unwrap().unwrap();
            assert_eq!(shown.index, index);
            assert_eq!(shown.rows[shown.index].id, clip);
            assert_eq!(shown.rows.len(), 5);
        }
        store.delete(&ids[2..3]).unwrap();
        assert_eq!(show_in_history(&store, ids[2]).unwrap(), None);
        let two = start(Command::ShowInHistory, &list(&[2, 1]), &state());
        assert_eq!(two.unwrap_err().key, "one-clip");
    }

    #[test]
    fn the_shown_clip_is_in_the_middle_where_it_can_be() {
        assert_eq!(first_row(50, 101, 9), 46);
        assert_eq!(first_row(0, 101, 9), 0);
        assert_eq!(first_row(100, 101, 9), 92);
        assert_eq!(first_row(2, 3, 9), 0);
    }

    #[test]
    fn reopens_on_the_last_used_clip() {
        let mut rows = list(&[3, 2, 1]);
        // A pinned clip stands first but is not the newest.
        rows.swap(0, 2);
        assert_eq!(opening(true, Some(&clip(2)), &rows), Some(ClipId(2)));
        assert_eq!(opening(true, None, &rows), Some(ClipId(3)));
        assert_eq!(opening(false, Some(&clip(2)), &rows), Some(ClipId(3)));
        assert_eq!(opening(true, None, &[]), None);
    }

    #[test]
    fn order_stays_when_pasting_does_not_move() {
        let (mut store, ids) = stored(&["a", "b"]);
        assert_eq!(pasted(false, ids[0], 9), None);
        let change = pasted(true, ids[0], 9).unwrap();
        change.apply(&mut store).unwrap();
        assert_eq!(store.recent(1, None).unwrap()[0].id, ids[0]);
        // The highlight keeps its row instead of following the clip up.
        let (before, now) = (list(&[3, 2, 1]), list(&[2, 3, 1]));
        let touch = Change::Touch {
            id: ClipId(2),
            at: 9,
        };
        assert_eq!(
            after(&touch, &before, &now, Some(ClipId(2))),
            Some(ClipId(1))
        );
    }

    #[test]
    fn every_sentence_has_both_languages_and_every_command_a_way() {
        let keys = |file: &str| -> Vec<String> {
            let file: toml_edit::DocumentMut = file.parse().unwrap();
            let history = file["say"]["history"].as_table_like().unwrap();
            let forms = history
                .iter()
                .flat_map(|(key, text)| match text.as_table_like() {
                    Some(forms) => forms
                        .iter()
                        .map(|(form, _)| format!("{key}.{form}"))
                        .collect(),
                    None => vec![key.to_string()],
                });
            forms.collect()
        };
        let english = keys(include_str!("../lang/en.toml"));
        assert_eq!(english, keys(include_str!("../lang/de.toml")));
        let toggled = |command| done(command, &[], &state());
        assert_eq!(toggled(Command::PasteMovesUp), Change::PasteMovesUp(false));
        assert_eq!(toggled(Command::OpenOn), Change::OpenOnLast(true));
        assert_eq!(toggled(Command::ShowKept), Change::ShowKept(true));
        assert_eq!(toggled(Command::KeptFirst), Change::KeptFirst(true));
    }

    fn after_apply(change: &Change, done: u64) -> Say {
        footer(change, Some(done), "Ctrl+Z", false, 0, 0).unwrap()
    }

    #[test]
    fn no_way_back_names_a_key_that_acts_on_another_clip() {
        let ids = vec![ClipId(1)];
        let kept = |on| {
            after_apply(
                &Change::Keep {
                    ids: ids.clone(),
                    on,
                },
                1,
            )
            .english()
        };
        assert_eq!(kept(true), "1 clip kept.");
        assert_eq!(kept(false), "1 clip no longer kept.");
        let off = Change::Keep {
            ids: ids.clone(),
            on: false,
        };
        assert_eq!(off.taken_back_by(), None);
        let pinned = Change::Pin {
            ids: ids.clone(),
            pin: Some(Pin::Bottom),
        };
        assert_eq!(after_apply(&pinned, 1).german(), "1 Clip unten angeheftet.");
        let expiring = Change::Expire { ids, at: Some(1) };
        assert_eq!(after_apply(&expiring, 2).english(), "2 clips will expire.");
    }

    #[test]
    fn clips_that_are_gone_are_not_counted() {
        let (mut store, ids) = stored(&["a", "b"]);
        store.delete(&ids[..1]).unwrap();
        let both = ids.clone();
        let changes = [
            Change::Keep {
                ids: both.clone(),
                on: true,
            },
            Change::Pin {
                ids: both.clone(),
                pin: Some(Pin::Top),
            },
            Change::Expire {
                ids: both,
                at: None,
            },
        ];
        for change in &changes {
            assert_eq!(change.apply(&mut store).unwrap(), Some(1), "{change:?}");
        }
        store.delete(&ids[1..]).unwrap();
        for change in &changes {
            assert_eq!(change.apply(&mut store).unwrap(), Some(0), "{change:?}");
            assert_eq!(after_apply(change, 0).key, "clip-gone");
        }
        let delete = Change::Delete { ids, undo: true };
        assert_eq!(delete.apply(&mut store).unwrap(), Some(0));
        assert_eq!(after_apply(&delete, 0).key, "clip-gone");
    }

    #[test]
    fn a_clear_that_removes_nothing_says_so() {
        let clear = Change::Clear { undo: true };
        assert_eq!(after_apply(&clear, 0).key, "nothing-to-clear");
    }

    #[test]
    fn clearing_without_undo_leaves_nothing_to_bring_back() {
        let (mut store, _) = stored(&["a"]);
        Change::Clear { undo: false }.apply(&mut store).unwrap();
        assert_eq!(store.undo_delete().unwrap(), None);
    }

    #[test]
    fn highlight_stays_when_the_clip_below_is_copied_again() {
        let keep = Change::Keep {
            ids: vec![ClipId(4)],
            on: true,
        };
        let (before, now) = (list(&[5, 4, 3]), list(&[3, 5, 4]));
        assert_eq!(
            after(&keep, &before, &now, Some(ClipId(4))),
            Some(ClipId(4))
        );
    }

    #[test]
    fn no_key_is_named_while_the_search_field_holds_text() {
        let change = Change::Delete {
            ids: Vec::new(),
            undo: true,
        };
        let say = footer(&change, Some(1), "Ctrl+Z", true, 0, 0).unwrap();
        assert_eq!(say.key, "deleted-command");
    }
}

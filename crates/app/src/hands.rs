//! The keys that belong to a part of the page of clips and to no command: those that answer a question,
//! and those that move among the places, the actions and the preview.

use crate::{Clips, KeysGoTo, LookName, MainWindow, Theme};
use slint::language::KeyboardModifiers;
use slint::platform::Key;
use slint::{ComponentHandle, Model, SharedString};

/// Comes before every command while the clips are shown. `true` when the key has done its work.
pub fn take(window: &MainWindow, text: &str, held: &KeyboardModifiers, repeated: bool) -> bool {
    let clips = window.global::<Clips>();
    let is = |key: Key| text == SharedString::from(key).as_str();
    let chord = held.control || held.alt || held.meta;
    let back = !chord && (is(Key::Backtab) || is(Key::Tab) && held.shift);
    let on = !chord && is(Key::Tab) && !held.shift;
    let chooses = !chord && !held.shift && (is(Key::Return) || is(Key::Space));
    let leaves = !chord && !held.shift && is(Key::Escape);

    if clips.get_question() {
        let answers = clips.get_answers().row_count() as i32;
        let answer = clips.get_answer().max(0);
        if back || on {
            clips.set_answer((answer + if on { 1 } else { -1 }).rem_euclid(answers.max(1)));
        } else if leaves && !repeated {
            clips.invoke_answered(0);
        } else if chooses && !repeated {
            clips.invoke_answered(answer);
        }
        return true;
    }

    let at = clips.get_keys_go_to();
    let look = window.global::<Theme>().get_look();
    if back || on {
        // The large preview covers what they would lead to.
        if !repeated && !clips.get_large() {
            clips.invoke_go_to(next(&clips, at, on, look));
        }
        return true;
    }
    if at == KeysGoTo::Clips {
        return false;
    }
    if leaves {
        if !repeated {
            clips.invoke_go_to(KeysGoTo::Clips);
        }
        return true;
    }
    let page = if at == KeysGoTo::Preview { 1 } else { i32::MAX };
    let step = if chord || held.shift {
        0
    } else if is(Key::UpArrow) || is(Key::LeftArrow) && at == KeysGoTo::Actions {
        -1
    } else if is(Key::DownArrow) || is(Key::RightArrow) && at == KeysGoTo::Actions {
        1
    } else if is(Key::PageUp) || is(Key::Home) {
        -page
    } else if is(Key::PageDown) || is(Key::End) {
        page
    } else {
        0
    };
    match at {
        KeysGoTo::Preview if is(Key::PageUp) || is(Key::PageDown) => {
            clips.invoke_scroll_by(step, 0);
            return true;
        }
        KeysGoTo::Preview if is(Key::UpArrow) || is(Key::DownArrow) => {
            clips.invoke_scroll_by(0, 2 * step);
            return true;
        }
        KeysGoTo::Places if step != 0 => {
            move_in_places(&clips, step, look);
            return true;
        }
        KeysGoTo::Actions if step != 0 => {
            move_in_actions(&clips, step, look);
            return true;
        }
        KeysGoTo::Places if chooses => {
            let place = clips.get_place_marked();
            if !repeated && !place.is_empty() {
                clips.invoke_open(place);
            }
            return true;
        }
        KeysGoTo::Actions if chooses => {
            if !repeated {
                act(&clips);
            }
            return true;
        }
        _ => {}
    }
    let only_a_modifier = [
        Key::Shift,
        Key::ShiftR,
        Key::Control,
        Key::ControlR,
        Key::Alt,
        Key::AltGr,
        Key::Meta,
        Key::MetaR,
        Key::CapsLock,
    ];
    if !only_a_modifier.into_iter().any(is) {
        // A letter goes on with the search, and a command is for the clip.
        clips.invoke_go_to(KeysGoTo::Clips);
    }
    false
}

/// The part that Tab goes on to, or with `on` false the one Shift+Tab goes back to.
fn next(clips: &Clips, at: KeysGoTo, on: bool, look: LookName) -> KeysGoTo {
    // The other looks have no preview that stays while the keys are somewhere else.
    let preview = look == LookName::Workbench && clips.get_rows().row_count() > 0;
    match (at, on) {
        (KeysGoTo::Clips, true) if stops(clips, look).is_empty() => KeysGoTo::Clips,
        (KeysGoTo::Clips, true) => KeysGoTo::Actions,
        (KeysGoTo::Clips, false) if clips.get_places().row_count() == 0 => KeysGoTo::Clips,
        (KeysGoTo::Clips, false) => KeysGoTo::Places,
        (KeysGoTo::Actions, true) if preview => KeysGoTo::Preview,
        (KeysGoTo::Preview, false) => KeysGoTo::Actions,
        _ => KeysGoTo::Clips,
    }
}

fn move_in_places(clips: &Clips, step: i32, look: LookName) {
    // Still and Inset show the groups there, and the rest elsewhere.
    let shown = |place: &crate::Place| match look {
        LookName::Still => place.group,
        LookName::Inset => place.group || place.id == "all",
        _ => true,
    };
    let places: Vec<SharedString> = clips
        .get_places()
        .iter()
        .filter(shown)
        .map(|place| place.id)
        .collect();
    let marked = clips.get_place_marked();
    let at = places.iter().position(|id| *id == marked);
    if let Some(id) = moved(at, step, places.len()).and_then(|at| places.get(at)) {
        clips.set_place_marked(id.clone());
    }
}

/// What the keys stop at among the actions.
#[derive(Clone, Copy, PartialEq)]
enum Stop {
    Primary,
    Key(i32),
    Answer(i32),
}

fn stops(clips: &Clips, look: LookName) -> Vec<Stop> {
    let keys = clips.get_keys();
    // A notice stands in the place of the actions there.
    let covered = look == LookName::Glide && !clips.get_notice().is_empty();
    let mut stops = Vec::new();
    if !clips.get_primary().id.is_empty() {
        stops.push(Stop::Primary);
    }
    let actions = keys
        .iter()
        .take_while(|key| !covered && clips.invoke_is_action(key.id.clone()))
        .count();
    stops.extend((0..actions as i32).map(Stop::Key));
    stops.extend((0..clips.get_answers().row_count() as i32).map(Stop::Answer));
    stops
}

fn stop(clips: &Clips) -> Stop {
    match (clips.get_answer(), clips.get_action()) {
        (answer @ 0.., _) => Stop::Answer(answer),
        (_, action @ 0..) => Stop::Key(action),
        _ => Stop::Primary,
    }
}

fn move_in_actions(clips: &Clips, step: i32, look: LookName) {
    let stops = stops(clips, look);
    let now = stop(clips);
    let at = stops.iter().position(|other| *other == now);
    let Some(to) = moved(at, step, stops.len()).map(|at| stops[at]) else {
        return;
    };
    let (action, answer) = match to {
        Stop::Primary => (-1, -1),
        Stop::Key(key) => (key, -1),
        Stop::Answer(answer) => (-1, answer),
    };
    clips.set_action(action);
    clips.set_answer(answer);
}

fn act(clips: &Clips) {
    let id = match stop(clips) {
        Stop::Answer(answer) => {
            clips.invoke_go_to(KeysGoTo::Clips);
            return clips.invoke_answered(answer);
        }
        Stop::Key(key) => clips.get_keys().row_data(key as usize).map(|key| key.id),
        Stop::Primary => Some(clips.get_primary().id),
    };
    if let Some(id) = id {
        clips.invoke_act(id);
    }
}

fn moved(at: Option<usize>, step: i32, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match at {
        Some(at) => at.saturating_add_signed(step as isize).min(last),
        None if step > 0 => 0,
        None => last,
    })
}

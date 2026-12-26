// The app is built without an edition of the Slint language, and so is this. Slint warns about that
// with a deprecated constant.
#![allow(deprecated)]

mod clip_screens;

use std::cell::{Cell, RefCell};
use std::mem;
use std::rc::Rc;
use std::sync::Arc;

use clip_screens::*;
use hoardling::draft::Draft;
use hoardling::edit_view::{self, Find};
use hoardling::external;
use hoardling::help::entry;
use hoardling::lang::Lang;
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use slint::language::ColorScheme;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

slint::slint! {
    import { Theme } from "../../ui/ui/theme.slint";
    import { Describe, Help } from "../../ui/ui/describe.slint";
    import { Keys } from "../../ui/ui/parts.slint";
    import { Editor, EditorAct, EditorPart, EditorScreen, EditorWords } from "../../ui/ui/editor.slint";
    import { Around, FooterKey, Frame } from "clip_screens/frame.slint";

    export { Around, Describe, Editor, EditorAct, EditorPart, EditorWords, FooterKey, Help, Keys, Theme }

    export component Stage inherits Frame {
        public function open() { screen.open(); }
        public function find() { screen.find(); }
        out property <bool> searching: Editor.searching;

        screen := EditorScreen { }
    }
}

impl Used for Stage {
    fn all(&self, role: AccessibleRole) -> Vec<ElementHandle> {
        all(self, role)
    }
}

const TEXT: &str = "Text of the clip";
const FIND: &str = "Find";
const REPLACE: &str = "Replace with";

type EditorWindow = Stage;

include!("../src/screens/editor_desk.rs");

struct Fixture {
    stage: Stage,
    edited: Rc<RefCell<Edited>>,
    clipboard: Rc<Clipboard>,
    calls: Rc<RefCell<Vec<String>>>,
}

/// Stands for the clipboard of the system.
#[derive(Default)]
struct Clipboard {
    /// `None` is a picture or nothing at all.
    text: RefCell<Option<String>>,
    /// Another program holds it open.
    refuses: Cell<bool>,
}

impl Fixture {
    fn new(text: &str) -> Fixture {
        i_slint_backend_testing::init_no_event_loop();
        Fixture::on_this_platform(text, &Lang::new("en", &[]))
    }

    fn on_this_platform(text: &str, lang: &Lang) -> Fixture {
        let stage = Stage::new().unwrap();
        let new = Edited::new(text, Arc::new(Lang::new(lang.code(), &[])));
        let edited = Rc::new(RefCell::new(new));
        let calls = Rc::new(RefCell::new(Vec::new()));
        let editor = stage.global::<Editor>();
        editor.set_words(words(lang, "Visual Studio Code"));
        edited.borrow_mut().tell(&editor);

        let clipboard = Rc::new(Clipboard::default());
        let (has, weak, shared) = (clipboard.clone(), stage.as_weak(), Rc::downgrade(&edited));
        connect(&stage, &edited, move |wish| {
            let come = match wish {
                Wish::Paste => has.text.borrow().clone().map(Answer::Paste),
                _ if has.refuses.get() => None,
                Wish::Copy(text) => {
                    has.text.replace(Some(text));
                    None
                }
                Wish::Cut(text) => {
                    has.text.replace(Some(text.clone()));
                    Some(Answer::Cut(text))
                }
            };
            if let Some(come) = come {
                answer(&weak.unwrap(), &shared.upgrade().unwrap(), come);
            }
        });
        let log = calls.clone();
        editor.on_finished(move || log.borrow_mut().push("finished".into()));
        let log = calls.clone();
        editor.on_answered(move |open| log.borrow_mut().push(format!("answered {open}")));
        let log = calls.clone();
        stage
            .global::<Around>()
            .on_left(move || log.borrow_mut().push("left".into()));

        editor.set_loads(1);
        stage.show().unwrap();
        stage.send(WindowEvent::WindowActiveChanged(true));
        stage.invoke_open();
        // Nothing can be confirmed before that.
        wait(600);
        Fixture {
            stage,
            edited,
            clipboard,
            calls,
        }
    }

    fn editor(&self) -> Editor<'_> {
        self.stage.global::<Editor>()
    }

    fn text(&self) -> String {
        self.edited.borrow().draft.text().to_string()
    }

    /// Another clip, or the same one after a save in the other program.
    fn load(&self, text: &str) {
        let editor = self.editor();
        if editor.get_outside().is_empty() {
            let edited = Edited::new(text, self.edited.borrow().lang.clone());
            *self.edited.borrow_mut() = edited;
        } else {
            self.edited.borrow_mut().reload(text);
        }
        self.edited.borrow_mut().tell(&editor);
        editor.set_loads(editor.get_loads() + 1);
        wait(1);
    }

    fn cursor(&self) -> usize {
        self.edited.borrow().draft.cursor()
    }

    fn clipboard(&self) -> Option<String> {
        self.clipboard.text.borrow().clone()
    }

    fn field(&self) -> ElementHandle {
        self.stage.part(AccessibleRole::TextInput, TEXT)
    }

    /// What the field holds.
    fn held(&self) -> String {
        self.field().accessible_value().unwrap().into()
    }

    fn described(&self) -> SharedString {
        self.stage.global::<Describe>().get_subject().help.label
    }

    fn tab_to(&self, label: &str) {
        for _ in 0..12 {
            self.stage.press(Key::Tab);
            if self.described() == label {
                return;
            }
        }
        panic!("no {label}");
    }

    fn calls(&self) -> Vec<String> {
        self.calls.take()
    }
}

/// Something else is shown now, and the time in which nothing can be confirmed has passed. It begins
/// with the next frame.
fn settle() {
    wait(1);
    wait(600);
}

/// So long that the field holds only a part of it. Every line can be told from the others.
fn long_text() -> String {
    let line = |n: usize| format!("{n:05} INFO request served in {} ms\n", n * 7 % 400);
    (0..2_000).map(line).collect()
}

#[test]
fn everything_can_be_reached_and_is_described() {
    let fixture = Fixture::new("Dear Ms Okafor,\n\nthank you for the offer.");
    fixture.editor().set_title("Reply to the offer".into());
    let stage = &fixture.stage;
    stage.invoke_find();
    stage.press(Key::Escape);
    stage.invoke_find();
    wait(1);

    let order = [
        (AccessibleRole::TextInput, FIND),
        (AccessibleRole::Switch, "Match case"),
        (AccessibleRole::Button, "Previous"),
        (AccessibleRole::Button, "Next"),
        (AccessibleRole::TextInput, REPLACE),
        (AccessibleRole::Button, "Replace"),
        (AccessibleRole::Button, "Replace all"),
        (AccessibleRole::TextInput, TEXT),
        (AccessibleRole::TextInput, "Set a title"),
        (AccessibleRole::Button, "Find and replace"),
    ];
    for (role, label) in order {
        assert_eq!(fixture.described(), label);
        let part = stage.part(role, label);
        assert!(
            !part.accessible_description().unwrap().is_empty(),
            "{label}"
        );
        stage.press(Key::Tab);
    }
    assert_eq!(fixture.described(), FIND);
    for (_, label) in order.iter().rev() {
        stage.press(Key::Backtab);
        assert_eq!(fixture.described(), *label);
    }
}

#[test]
fn what_is_typed_is_there_and_can_be_undone() {
    let fixture = Fixture::new("Room 214 is free");
    let stage = &fixture.stage;
    stage.go_to_end();
    stage.write(" on Friday");
    assert_eq!(fixture.text(), "Room 214 is free on Friday");
    assert_eq!(fixture.held(), fixture.text());
    wait(400);
    assert!(
        stage.says("26 characters, 6 words, 1 line, 26 bytes"),
        "{:?}",
        stage.sentences()
    );

    stage.with(&[Key::Control], "z");
    assert_eq!(fixture.held(), "Room 214 is free");
    assert_eq!(fixture.text(), fixture.held());
    stage.with(&[Key::Control], "z");
    assert_eq!(fixture.text(), "Room 214 is free");
    stage.with(&[Key::Control], "y");
    assert_eq!(fixture.held(), "Room 214 is free on Friday");
    stage.with(&[Key::Control], "z");
    stage.with(&[Key::Control, Key::Shift], "Z");
    assert_eq!(fixture.text(), "Room 214 is free on Friday");
    // The cursor is where the last step ended.
    stage.write("!");
    assert_eq!(fixture.text(), "Room 214 is free on Friday!");
}

#[test]
fn the_title_is_changed_beside_the_text() {
    let fixture = Fixture::new("ssh deploy@10.0.4.17");
    let stage = &fixture.stage;
    fixture.tab_to("Set a title");
    stage.write("Build server");
    assert_eq!(fixture.editor().get_title(), "Build server");
    assert_eq!(fixture.edited.borrow().title, "Build server");
    stage.press(Key::Return);
    assert_eq!(fixture.described(), TEXT);
    assert_eq!(fixture.text(), "ssh deploy@10.0.4.17");
}

#[test]
fn searching_marks_the_place_and_keeps_the_focus() {
    let fixture = Fixture::new("Tea, tea and more tea. Coffee.");
    let stage = &fixture.stage;
    stage.with(&[Key::Control], "f");
    assert_eq!(fixture.described(), FIND);
    stage.write("tea");
    assert!(stage.says("3 found"), "{:?}", stage.sentences());
    for place in ["1 of 3", "2 of 3", "3 of 3", "1 of 3"] {
        stage.press(Key::Return);
        assert!(stage.says(place), "{place} {:?}", stage.sentences());
        assert_eq!(fixture.described(), FIND);
    }
    stage.with(&[Key::Shift], Key::Return);
    assert!(stage.says("3 of 3"));

    fixture.tab_to("Match case");
    stage.press(" ");
    let switch = stage.part(AccessibleRole::Switch, "Match case");
    assert_eq!(switch.accessible_checked(), Some(true));
    assert!(stage.says("2 found"));
    stage.click_on("Previous");
    assert!(stage.says("1 of 2"), "{:?}", stage.sentences());

    // The place is still selected in the text, so what is typed there takes its place.
    fixture.tab_to(TEXT);
    stage.write("juice");
    assert_eq!(fixture.text(), "Tea, juice and more tea. Coffee.");
}

/// The next letter would replace it.
#[test]
fn what_was_just_typed_is_not_selected_after_leaving_the_text() {
    let fixture = Fixture::new("one");
    let stage = &fixture.stage;
    let selection = || fixture.edited.borrow().draft.selection();
    stage.write("a bc");
    stage.with(&[Key::Control], "f");
    assert_eq!(selection(), 4..4);
    stage.press(Key::Escape);
    stage.press(Key::Backspace);
    stage.press(Key::Tab);
    assert_ne!(fixture.described(), TEXT);
    assert_eq!(selection(), 3..3);
    stage.press(Key::Backtab);
    stage.write(" ");
    assert_eq!(fixture.text(), "a b one");
}

#[test]
fn escape_closes_the_search_and_then_leaves() {
    let fixture = Fixture::new("one two");
    let stage = &fixture.stage;
    stage.invoke_find();
    stage.write("two");
    stage.press(Key::Return);
    stage.press(Key::Escape);
    assert!(!fixture.editor().get_finding());
    assert_eq!(fixture.described(), TEXT);
    assert!(fixture.calls().is_empty());
    stage.write("three");
    assert_eq!(fixture.text(), "one three");
    // An Enter after it is meant for the text.
    stage.invoke_find();
    stage.press(Key::Escape);
    stage.press(Key::Return);
    assert_eq!(fixture.text(), "one three\n");
    stage.press(Key::Escape);
    assert_eq!(fixture.calls(), ["left"]);
}

#[test]
fn places_are_replaced_one_by_one_or_all_at_once() {
    let fixture = Fixture::new("port 80, port 81, port 82");
    let stage = &fixture.stage;
    stage.invoke_find();
    stage.write("port");
    fixture.tab_to(REPLACE);
    stage.write("Port");
    // The first time it only goes to a place, so that nothing is replaced unseen.
    stage.press(Key::Return);
    assert_eq!(fixture.text(), "port 80, port 81, port 82");
    stage.press(Key::Return);
    assert_eq!(fixture.text(), "Port 80, port 81, port 82");
    assert!(stage.says("2 of 3"), "{:?}", stage.sentences());
    stage.click_on("Replace all");
    assert_eq!(fixture.text(), "Port 80, Port 81, Port 82");
    assert!(stage.says("3 matches replaced."), "{:?}", stage.sentences());

    fixture.tab_to(TEXT);
    stage.with(&[Key::Control], "z");
    assert_eq!(fixture.held(), "Port 80, port 81, port 82");
    stage.with(&[Key::Control], "z");
    assert_eq!(fixture.held(), "port 80, port 81, port 82");
}

#[test]
fn a_long_text_is_there_from_end_to_end() {
    let text = long_text();
    let fixture = Fixture::new(&text);
    let stage = &fixture.stage;
    let is_part = |held: &str| held.len() < text.len() / 2 && text.contains(held);
    assert!(is_part(&fixture.held()));

    // Rolls down through all of it. What is in view must be lines that follow on each other.
    let mut last = 0;
    let mut turns = 0;
    while !fixture
        .held()
        .ends_with("01999 INFO request served in 393 ms\n")
    {
        stage.roll(-2_000.0);
        let held = fixture.held();
        assert!(is_part(&held));
        let start = text.find(&held).unwrap();
        assert!(start >= last, "{start} {last}");
        last = start;
        turns += 1;
        assert!(turns < 100);
    }
    // A line is about 16 points high, so 2,000 of them take about 16 turns.
    assert!(turns > 12, "{turns}");

    stage.with(&[Key::Control], Key::Home);
    assert!(fixture.held().starts_with("00000 "));
    stage.with(&[Key::Control], Key::End);
    assert!(fixture.held().ends_with("393 ms\n"));
    stage.write("end");
    assert_eq!(fixture.text(), format!("{text}end"));
    stage.with(&[Key::Control], "z");
    assert_eq!(fixture.text(), text);
}

#[test]
fn a_far_place_is_found_and_changed_in_a_long_text() {
    let text = long_text();
    let fixture = Fixture::new(&text);
    let stage = &fixture.stage;
    let in_view = |word: &str| {
        let (held, field) = (fixture.held(), fixture.field());
        let line = held[..held.find(word).unwrap()].matches('\n').count();
        let height = field.size().height / held.matches('\n').count() as f32;
        let y = field.absolute_position().y + line as f32 * height;
        assert!((140.0..380.0).contains(&y), "{word} {y}");
    };
    stage.invoke_find();
    for word in ["01800", "01234"] {
        stage.with(&[Key::Control], "a");
        stage.write(word);
        stage.press(Key::Return);
        in_view(word);
    }
    stage.press(Key::Escape);
    stage.write("here");
    assert_eq!(fixture.text(), text.replace("01234", "here"));

    // The view has gone on, but the letters still go to the cursor.
    stage.with(&[Key::Control], Key::Home);
    stage.write("a");
    for _ in 0..12 {
        stage.roll(-2_000.0);
    }
    assert!(!fixture.held().contains("00000 "));
    stage.write("b");
    assert!(
        fixture.text().starts_with("ab00000 "),
        "{}",
        &fixture.text()[..20]
    );
    assert!(fixture.held().starts_with("ab00000 "));
}

#[test]
fn a_selection_may_be_larger_than_the_field() {
    let text = long_text();
    let fixture = Fixture::new(&text);
    let stage = &fixture.stage;
    stage.with(&[Key::Control], "a");
    stage.with(&[Key::Control], "c");
    assert_eq!(fixture.clipboard().as_ref(), Some(&text));
    // Rolling must not lose it.
    fixture.clipboard.text.replace(None);
    stage.roll(-3000.0);
    stage.with(&[Key::Control], "c");
    assert_eq!(fixture.clipboard().as_ref(), Some(&text));
    stage.write("x");
    assert_eq!(fixture.text(), "x");
    stage.with(&[Key::Control], "z");
    assert_eq!(fixture.text(), text);

    stage.with(&[Key::Control], Key::Home);
    stage.with(&[Key::Control, Key::Shift], Key::End);
    stage.with(&[Key::Shift], Key::LeftArrow);
    stage.press(Key::Delete);
    assert_eq!(fixture.text(), "\n");
}

#[test]
fn a_short_text_may_grow_long_by_pasting() {
    let text = &long_text()[..30_000];
    let fixture = Fixture::new(text);
    let stage = &fixture.stage;
    for times in [2, 4] {
        stage.with(&[Key::Control], "a");
        stage.with(&[Key::Control], "c");
        stage.press(Key::RightArrow);
        stage.with(&[Key::Control], "v");
        assert_eq!(fixture.text().len(), times * text.len());
    }
    stage.write("end");
    assert!(fixture.held().len() < 60_000);
    assert_eq!(fixture.text(), text.repeat(4) + "end");
    stage.with(&[Key::Control], "z");
    stage.with(&[Key::Control], "z");
    assert_eq!(fixture.text(), text.repeat(2));
}

#[test]
fn only_what_is_there_can_be_pasted() {
    i_slint_backend_testing::init_no_event_loop();
    for text in [long_text(), "short".to_string()] {
        let fixture = Fixture::on_this_platform(&text, &Lang::new("en", &[]));
        let stage = &fixture.stage;
        stage.with(&[Key::Control], "a");
        // A picture is on the clipboard.
        stage.with(&[Key::Control], "v");
        assert_eq!(fixture.text(), text);
        stage.with(&[Key::Control], Key::Return);
        assert_eq!(fixture.text(), text);

        fixture.clipboard.text.replace(Some("one\r\ntwo".into()));
        stage.with(&[Key::Control], "v");
        assert_eq!(fixture.text(), "one\ntwo");
        assert_eq!(fixture.held(), "one\ntwo");
        stage.write("!");
        stage.with(&[Key::Control], "z");
        stage.with(&[Key::Control], "z");
        assert_eq!(fixture.text(), text);
    }
}

#[test]
fn cut_takes_away_only_what_the_clipboard_has() {
    i_slint_backend_testing::init_no_event_loop();
    for text in [long_text(), "short".to_string()] {
        let fixture = Fixture::on_this_platform(&text, &Lang::new("en", &[]));
        let stage = &fixture.stage;
        stage.with(&[Key::Control], "a");
        fixture.clipboard.refuses.set(true);
        stage.with(&[Key::Control], "x");
        assert_eq!((fixture.text(), fixture.clipboard()), (text.clone(), None));

        // Another program has the text, so it is only copied.
        fixture.clipboard.refuses.set(false);
        fixture.editor().set_outside("Elsewhere".into());
        settle();
        stage.with(&[Key::Control], "a");
        stage.with(&[Key::Control], "x");
        assert_eq!(
            (fixture.text(), fixture.clipboard()),
            (text.clone(), Some(text.clone()))
        );

        fixture.clipboard.text.replace(None);
        fixture.editor().set_outside("".into());
        settle();
        stage.with(&[Key::Control], "a");
        stage.with(&[Key::Control], "x");
        assert_eq!(
            (fixture.text(), fixture.clipboard()),
            (String::new(), Some(text))
        );
        // Without a selection there is nothing to take, and the clipboard keeps what it has.
        stage.with(&[Key::Control], "x");
        assert!(fixture.clipboard().is_some_and(|text| !text.is_empty()));
    }
}

/// The letter comes as a capital then.
#[test]
fn keys_do_the_same_with_caps_lock() {
    let text = long_text();
    let fixture = Fixture::new(&text);
    let stage = &fixture.stage;
    stage.write("x");
    stage.with(&[Key::Control], "Z");
    assert_eq!(fixture.text(), text);
    stage.with(&[Key::Control], "Y");
    assert_eq!(fixture.text(), format!("x{text}"));
    stage.with(&[Key::Control], "Z");
    stage.with(&[Key::Control], "A");
    stage.with(&[Key::Control], "C");
    assert_eq!(fixture.clipboard().as_ref(), Some(&text));
    stage.with(&[Key::Control], "X");
    assert_eq!(fixture.text(), "");
    stage.with(&[Key::Control], "V");
    assert_eq!(fixture.text(), text);
    stage.with(&[Key::Control], "F");
    assert_eq!(fixture.described(), FIND);
}

#[test]
fn alt_changes_nothing_about_a_key_and_altgr_writes_letters() {
    let text = long_text();
    let fixture = Fixture::new(&text);
    let stage = &fixture.stage;
    stage.with(&[Key::Control], "a");
    stage.with(&[Key::Control, Key::Alt], "x");
    assert_eq!(fixture.text(), "");
    assert_eq!(fixture.clipboard().as_ref(), Some(&text));
    for letter in ["\u{107}", "@", "x", "c", "v", "z"] {
        stage.with(&[Key::AltGr], letter);
    }
    assert_eq!(fixture.text(), "\u{107}@xcvz");
    stage.with(&[Key::Control, Key::Alt], "v");
    assert_eq!(fixture.text().len(), 7 + text.len());
}

#[test]
fn a_shorter_text_from_outside_moves_the_cursor_into_it() {
    let text = long_text();
    let shorter = &text[..text.len() - 100];
    // In the second one, the old place would lie inside of a letter.
    i_slint_backend_testing::init_no_event_loop();
    for new in [shorter.to_string(), format!("{shorter}{}", "é".repeat(200))] {
        let fixture = Fixture::on_this_platform(&text, &Lang::new("en", &[]));
        let stage = &fixture.stage;
        stage.with(&[Key::Control], Key::End);
        stage.with(&[Key::Shift], Key::LeftArrow);
        fixture.editor().set_outside("Elsewhere".into());
        wait(1);
        fixture.load(&new);
        stage.with(&[Key::Control], "c");
        fixture.editor().set_outside("".into());
        settle();
        stage.with(&[Key::Control, Key::Shift], Key::Home);
        let cursor = fixture.edited.borrow().draft.selection().end;
        assert!(cursor > new.len() - 400, "{cursor}");
        stage.write("x");
        assert_eq!(fixture.text(), format!("x{}", &new[cursor..]));
    }
}

#[test]
fn an_arrow_leaves_a_far_selection_at_its_end() {
    let text = long_text();
    let fixture = Fixture::new(&text);
    let stage = &fixture.stage;
    for (key, to) in [
        (Key::LeftArrow, 0),
        (Key::RightArrow, text.len()),
        (Key::UpArrow, 0),
        (Key::DownArrow, text.len()),
        (Key::PageUp, 0),
        (Key::PageDown, text.len()),
    ] {
        stage.with(&[Key::Control], "a");
        stage.press(key);
        assert_eq!(fixture.edited.borrow().draft.selection(), to..to, "{key:?}");
        stage.write("x");
        assert_eq!(fixture.text().find('x'), Some(to));
        stage.with(&[Key::Control], "z");
        assert_eq!(fixture.text(), text);
    }
    // The same after Shift and a click far away, also when nothing of it is near the view any more.
    stage.with(&[Key::Control], Key::Home);
    let top = fixture.field().absolute_position().y + 4.0;
    let bottom = 440.0 - 33.0 - 30.0;
    let middle = (top + bottom) / 2.0;
    for (key, at_start, further) in [
        (Key::LeftArrow, true, false),
        (Key::RightArrow, false, false),
        (Key::LeftArrow, true, true),
    ] {
        stage.with(&[Key::Control], Key::Home);
        stage.drag((712.0, top), (712.0, middle));
        let shift = SharedString::from(Key::Shift);
        stage.send(WindowEvent::KeyPressed {
            text: shift.clone(),
        });
        stage.click(300.0, 250.0);
        stage.send(WindowEvent::KeyReleased { text: shift });
        let selection = fixture.edited.borrow().draft.selection();
        assert!(
            selection.start == 0 && selection.end > 20_000,
            "{selection:?}"
        );
        if further {
            stage.drag((712.0, middle), (712.0, bottom));
        }
        stage.press(key);
        let to = if at_start { 0 } else { selection.end };
        assert_eq!(fixture.edited.borrow().draft.selection(), to..to, "{key:?}");
    }
}

#[test]
fn a_tool_cannot_write_into_a_text_that_is_open_elsewhere() {
    i_slint_backend_testing::init_no_event_loop();
    for text in [long_text(), "short".to_string()] {
        let fixture = Fixture::on_this_platform(&text, &Lang::new("en", &[]));
        fixture.editor().set_outside("Elsewhere".into());
        wait(1);
        fixture.field().set_accessible_value("dictated");
        wait(1);
        assert_eq!(fixture.text(), text);
        let held = fixture.held();
        assert!(text.contains(&held) && held.len() >= text.len().min(10_000));
        fixture.editor().set_outside("".into());
        settle();
        let held = fixture.held();
        fixture
            .field()
            .set_accessible_value(format!("dictated {held}"));
        wait(1);
        assert_eq!(fixture.text(), format!("dictated {text}"));
    }
}

#[test]
fn a_held_or_a_second_enter_writes_nothing_into_the_text() {
    let fixture = Fixture::new("one two");
    let stage = &fixture.stage;
    let unchanged = |what: &str| {
        stage.press(Key::Return);
        stage.hold(Key::Return, 3);
        assert_eq!(fixture.text(), "one two", "{what}");
        assert_eq!(fixture.described(), TEXT, "{what}");
        wait(600);
        // It is still the same press.
        stage.send(WindowEvent::KeyPressRepeated {
            text: Key::Return.into(),
        });
        assert_eq!(fixture.text(), "one two", "{what}");
        stage.press(Key::Return);
        assert_eq!(fixture.text(), "\none two", "{what}");
        stage.with(&[Key::Control], "z");
    };
    fixture.tab_to("Set a title");
    stage.hold(Key::Return, 3);
    unchanged("title");

    stage.invoke_open();
    unchanged("opened from the list");

    stage.invoke_find();
    fixture.tab_to("Find and replace");
    stage.hold(Key::Return, 3);
    assert!(!fixture.editor().get_finding());
    unchanged("closed the search");

    fixture.editor().set_question("Do you?".into());
    settle();
    stage.press(Key::Return);
    assert_eq!(fixture.calls(), ["answered false"]);
    fixture.editor().set_question("".into());
    wait(1);
    unchanged("cancelled");

    fixture.editor().set_outside("Elsewhere".into());
    settle();
    fixture.tab_to("Finish editing");
    stage.hold(Key::Return, 3);
    assert_eq!(fixture.calls(), ["finished"]);
    fixture.editor().set_outside("".into());
    wait(1);
    unchanged("finished");
}

#[test]
fn a_held_enter_and_a_double_click_replace_once() {
    let fixture = Fixture::new("port 80, port 81, port 82");
    let stage = &fixture.stage;
    stage.invoke_find();
    stage.write("port");
    fixture.tab_to(REPLACE);
    stage.write("Port");
    stage.hold(Key::Return, 5);
    assert_eq!(fixture.text(), "port 80, port 81, port 82");
    stage.hold(Key::Return, 5);
    assert_eq!(fixture.text(), "Port 80, port 81, port 82");

    let fixture = Fixture::on_this_platform("banana", &Lang::new("en", &[]));
    let stage = &fixture.stage;
    stage.invoke_find();
    stage.write("a");
    fixture.tab_to(REPLACE);
    stage.write("aa");
    stage.click_on("Replace all");
    stage.click_on("Replace all");
    assert_eq!(fixture.text(), "baanaanaa");
    wait(600);
    stage.click_on("Replace all");
    assert_eq!(fixture.text(), "baaaanaaaanaaaa");
}

#[test]
fn the_buttons_of_the_search_know_its_keys() {
    let fixture = Fixture::new("port 80, port 81");
    let stage = &fixture.stage;
    assert!(!stage.get_searching());
    stage.invoke_find();
    wait(1);
    assert!(stage.get_searching());
    stage.write("port");
    fixture.tab_to(REPLACE);
    stage.write("Port");
    stage.click_on("Replace all");
    assert_eq!(fixture.text(), "Port 80, Port 81");
    stage.with(&[Key::Control], "z");
    assert_eq!(fixture.text(), "port 80, port 81");
    stage.with(&[Key::Control], "y");
    assert_eq!(fixture.text(), "Port 80, Port 81");
    stage.press(Key::F3);
    assert!(stage.says("1 of 2") || stage.says("2 of 2"));
    // The footer must not change when somebody goes to another window for a moment.
    stage.send(WindowEvent::WindowActiveChanged(false));
    assert!(stage.get_searching());
    stage.send(WindowEvent::WindowActiveChanged(true));

    for label in ["Replace all", "Previous", "Find and replace"] {
        stage.invoke_find();
        fixture.tab_to(label);
        assert!(stage.get_searching(), "{label}");
        // The first one closes the box with the description, which came with Tab.
        stage.press(Key::Escape);
        assert!(fixture.editor().get_finding(), "{label}");
        stage.press(Key::Escape);
        assert!(!fixture.editor().get_finding(), "{label}");
        assert!(!stage.get_searching(), "{label}");
        assert_eq!(fixture.described(), TEXT, "{label}");
        assert!(fixture.calls().is_empty(), "{label}");
    }
    stage.press(Key::Escape);
    assert_eq!(fixture.calls(), ["left"]);
}

#[test]
fn f3_shows_what_it_found() {
    let text = format!("tea\n{}tea", "\n".repeat(200));
    let fixture = Fixture::new(&text);
    let stage = &fixture.stage;
    // There is nothing to look for yet.
    stage.press(Key::F3);
    assert_eq!(fixture.described(), FIND);
    stage.write("tea");
    stage.press(Key::Escape);
    assert!(!fixture.editor().get_finding());

    let top = || fixture.field().absolute_position().y;
    stage.press(Key::F3);
    wait(1);
    let first = top();
    assert!(fixture.editor().get_finding());
    assert!(stage.says("1 of 2"), "{:?}", stage.sentences());
    assert_eq!(fixture.described(), TEXT);
    stage.press(Key::F3);
    assert!(stage.says("2 of 2"));
    // The place is 200 lines further down, and comes into view.
    assert!(top() < first - 2_500.0, "{first} {}", top());
    stage.with(&[Key::Shift], Key::F3);
    assert!(stage.says("1 of 2"));
    assert_eq!(top(), first);
    stage.write("juice");
    assert!(fixture.text().starts_with("juice\n"));
    stage.press(Key::F3);
    stage.press(Key::F3);
    stage.write("");
    fixture.editor().set_wanted("cake".into());
    stage.press(Key::F3);
    assert!(stage.says("Not found"));
}

#[test]
fn a_line_of_windows_is_joined_with_one_key() {
    let fixture = Fixture::new("one\r\ntwo\r\nthree");
    let stage = &fixture.stage;
    let counts = "13 characters, 3 words, 3 lines, 15 bytes";
    assert!(stage.says(counts), "{:?}", stage.sentences());
    stage.press(Key::DownArrow);
    stage.go_to_start();
    stage.press(Key::Backspace);
    assert_eq!(fixture.held(), "onetwo\nthree");
    stage.press(Key::Return);
    stage.press(Key::Return);
    let saved = fixture.edited.borrow().draft.saved();
    assert_eq!(saved, "one\r\n\r\ntwo\r\nthree");
}

#[test]
fn the_mark_beside_a_long_text_reaches_every_part() {
    let text = long_text();
    let fixture = Fixture::new(&text);
    let stage = &fixture.stage;
    let field = fixture.field().absolute_position();
    // The window is 440 high, and the footer and the counts are below the text.
    let bottom = 440.0 - 33.0 - 30.0;
    stage.drag((712.0, field.y + 4.0), (712.0, bottom + 40.0));
    assert!(fixture.held().ends_with("393 ms\n"));
    stage.drag(
        (712.0, bottom - 4.0),
        (712.0, field.y + (bottom - field.y) / 2.0),
    );
    assert!(
        fixture.held().contains("01000 "),
        "{}",
        &fixture.held()[..40]
    );
    stage.drag((712.0, field.y + (bottom - field.y) / 2.0), (712.0, 0.0));
    assert!(fixture.held().starts_with("00000 "));
    assert_eq!(fixture.text(), text);
}

#[test]
fn a_text_in_another_program_is_only_shown() {
    let fixture = Fixture::new(&long_text());
    let stage = &fixture.stage;
    let lang = Lang::new("en", &[]);
    let sentence = lang.say("editor.outside", &[("program", "Visual Studio Code")]);
    fixture.editor().set_outside(sentence.as_str().into());
    settle();
    assert!(stage.says(&sentence));
    assert_eq!(fixture.field().accessible_read_only(), Some(true));
    let before = fixture.text();
    stage.write("x");
    stage.press(Key::Delete);
    stage.with(&[Key::Control], "a");
    stage.press(Key::Backspace);
    stage.with(&[Key::Control], "z");
    stage.invoke_find();
    assert_eq!(fixture.text(), before);
    assert!(!fixture.editor().get_finding());

    // A save in the other program leaves the view where it was.
    for _ in 0..40 {
        stage.roll(-300.0);
    }
    // Into the number of a line, which begins at the same place whatever comes after it.
    let pointed = || {
        stage.click(50.0, 250.0);
        fixture.cursor()
    };
    let was = pointed();
    assert!(was > 20_000, "{was}");
    // In most fonts this is much wider.
    fixture.load(&before.replace("INFO", "WWWW"));
    assert!(fixture.held().contains("WWWW"));
    assert_eq!(pointed(), was);

    fixture.tab_to("Finish editing");
    stage.press(Key::Return);
    assert_eq!(fixture.calls(), ["finished"]);
    fixture.editor().set_outside("".into());
    settle();
    // The second click in the same place has selected something.
    stage.press(Key::LeftArrow);
    stage.write("x");
    assert_eq!(fixture.text().len(), before.len() + 1);
}

#[test]
fn no_key_changes_or_searches_a_text_in_another_program() {
    let fixture = Fixture::new("one two");
    let stage = &fixture.stage;
    stage.write("x");
    fixture.clipboard.text.replace(Some("three".into()));
    fixture.editor().set_wanted("two".into());
    fixture.editor().set_outside("Elsewhere".into());
    settle();
    for key in ["z", "v"] {
        stage.with(&[Key::Control], key);
        assert_eq!(fixture.text(), "xone two", "{key}");
    }
    stage.press(Key::F3);
    assert!(!fixture.editor().get_finding());
    assert_eq!(fixture.cursor(), 1);
}

#[test]
fn a_save_in_another_program_can_be_undone() {
    let fixture = Fixture::new("one\r\ntwo");
    let stage = &fixture.stage;
    stage.write("typed ");
    fixture.editor().set_outside("Elsewhere".into());
    settle();
    fixture.load("wrong");
    fixture.editor().set_outside("".into());
    settle();
    let saved = || fixture.edited.borrow().draft.saved();
    for (key, text) in [
        ("z", "typed one\r\ntwo"),
        ("z", "one\r\ntwo"),
        ("y", "typed one\r\ntwo"),
        ("y", "wrong"),
    ] {
        stage.with(&[Key::Control], key);
        assert_eq!(saved(), text);
        assert_eq!(fixture.held(), fixture.text());
    }
}

#[test]
fn an_encrypted_history_asks_before_it_writes_a_file() {
    let fixture = Fixture::new("one two");
    let stage = &fixture.stage;
    let lang = Lang::new("en", &[]);
    let question = lang.say("editor.ask", &[("program", "Visual Studio Code")]);
    fixture.editor().set_question(question.as_str().into());
    wait(4);
    assert!(stage.says(&question));
    // The key that asked is still down for a moment, and nothing may open by that. Neither may a
    // click that was meant for what stood there before.
    assert_eq!(fixture.described(), "Cancel");
    stage.click_on("Open in Visual Studio Code");
    stage.press(Key::Return);
    assert!(fixture.calls().is_empty());
    wait(600);
    stage.press(Key::Return);
    assert_eq!(fixture.calls(), ["answered false"]);
    fixture.tab_to("Open in Visual Studio Code");
    stage.press(Key::Return);
    assert_eq!(fixture.calls(), ["answered true"]);

    fixture.editor().set_question("".into());
    wait(1);
    stage.write("x");
    assert_eq!(fixture.text(), "xone two");
}

#[test]
fn another_text_starts_at_its_top_and_keeps_the_focus() {
    let fixture = Fixture::new(&long_text());
    let stage = &fixture.stage;
    stage.with(&[Key::Control], Key::End);
    fixture.load("short");
    assert_eq!(fixture.held(), "short");
    stage.write("a ");
    assert_eq!(fixture.text(), "a short");
    fixture.load("");
    assert_eq!(fixture.held(), "");
    stage.write("new");
    assert_eq!(fixture.text(), "new");
}

#[test]
fn the_lost_formatting_is_named_after_the_first_change() {
    let fixture = Fixture::new("Agenda");
    fixture.edited.borrow_mut().formatted = true;
    let warning = "Saving keeps only the plain text, so this clip loses its formatting.";
    assert!(!fixture.stage.says(warning));
    fixture.stage.write("x");
    wait(400);
    assert!(fixture.stage.says(warning));
}

#[test]
fn what_cannot_be_saved_is_said_as_long_as_it_is_so() {
    let fixture = Fixture::new("Agenda");
    let stage = &fixture.stage;
    fixture.edited.borrow_mut().most = 20;
    let empty = "An empty text is not saved, so this clip keeps the text it had.";
    stage.with(&[Key::Control], "a");
    stage.press(Key::Delete);
    wait(400);
    assert!(stage.says(empty), "{:?}", stage.sentences());
    stage.write("more than twenty bytes");
    wait(400);
    let note = fixture.editor().get_note();
    assert!(note.contains("not saved yet"), "{note}");
    assert!(stage.says(&note));
    for _ in 0..2 {
        stage.press(Key::Backspace);
    }
    wait(400);
    assert_eq!(fixture.editor().get_note(), "");
}

#[test]
fn long_words_stay_in_a_small_window() {
    i_slint_backend_testing::init_no_event_loop();
    let lang = Lang::new("de", &[]);
    let fixture = Fixture::on_this_platform(&long_text(), &lang);
    let stage = &fixture.stage;
    let mut words = words(&lang, "Visual Studio Code");
    let check = |what: &str| {
        for (width, height) in [(480.0, 260.0), (720.0, 440.0)] {
            stage.resize(width, height);
            wait(1);
            let roles = [AccessibleRole::Button, AccessibleRole::Switch];
            for part in roles.into_iter().flat_map(|role| stage.all(role)) {
                assert!(
                    is_inside(&part, width, height - 33.0),
                    "{what} {:?} {width}",
                    part.accessible_label()
                );
                assert!(
                    part.size().width > 20.0,
                    "{what} {:?} {width}",
                    part.accessible_label()
                );
            }
            let fields = stage.all(AccessibleRole::TextInput);
            assert!(
                fields.iter().all(|field| field.size().width > 50.0),
                "{what} {width}"
            );
        }
    };
    stage.invoke_find();
    stage.write("nirgends");
    check("find");
    let most = lang.number(1_000_000);
    for sentence in [
        edit_view::ReplaceError::SearchTooLong.sentence(&lang),
        lang.say("edit.too-many-places", &[]),
        lang.say("edit.place-more", &[("number", &most), ("count", &most)]),
    ] {
        fixture.editor().set_status(sentence.into());
        check("sentence");
    }
    for help in [
        &mut words.find,
        &mut words.wanted,
        &mut words.match_case,
        &mut words.previous,
        &mut words.next,
        &mut words.replacement,
        &mut words.replace,
        &mut words.replace_all,
        &mut words.finish,
        &mut words.keep,
        &mut words.open,
    ] {
        help.label = format!("{0} {0}", help.label).into();
    }
    fixture.editor().set_words(words);
    check("twice as long");
    let sentence = lang.say("editor.outside", &[("program", "Visual Studio Code")]);
    fixture.editor().set_outside(sentence.into());
    check("outside");
    let question = lang.say("editor.ask", &[("program", "Visual Studio Code")]);
    fixture.editor().set_question(question.into());
    check("question");
}

const LETTER: &str = "Dear Ms Okafor,\n\nthank you for sending the offer for the reading room so quickly. We have gone through it with the building office, and there are three points we would like to settle before we sign.\n\nFirst, the shelves along the north wall have to stay clear of the radiators. The drawing from 14 November shows them 4 cm apart, but the fire rules ask for 10 cm. Second, the delivery in the week of 12 January clashes with the exams. Could the van come after 4 pm, or on Saturday 17 January instead?\n\nThird, the offer lists 38 shelves and the drawing shows 36. Please send us an offer that matches the drawing, and we will return it signed the same day.\n\nThe room is open on weekdays from 8 am to 6 pm if you want to measure again. Mr Lindqvist at the front desk has the key and knows about it.\n\nKind regards,\nPriya Raman\nLibrary of the Faculty of Law";

const ARABIC: &str = "السيدة أوكافور المحترمة،\n\nشكرا على إرسال عرض رفوف قاعة القراءة بهذه السرعة. يصل العمال يوم السبت 17 يناير في الساعة 4 مساء، ويحتاجون إلى مفتاح الباب الشمالي.\n\nمع أطيب التحيات،\nبريا رامان";

const JAPANESE: &str = "閲覧室の新しい棚は、一月十七日の土曜日、午後四時ごろに届きます。北側の扉の鍵と台車を用意し、搬入口を三時間ほど空けておいてください。古い棚は、回収の業者が来るまで廊下に置いておきます。\n\n何か変わりましたら、内線二一四までお電話ください。\n\n";

const CODE: &str = "use std::collections::HashMap;\n\n/// Counts how often each word is in the text.\npub fn count_words(text: &str) -> HashMap<String, usize> {\n    let mut counts = HashMap::new();\n    for word in text.split_whitespace() {\n        let word = word.trim_matches(|c: char| !c.is_alphanumeric());\n        if word.is_empty() {\n            continue;\n        }\n        *counts.entry(word.to_lowercase()).or_insert(0) += 1;\n    }\n    counts\n}\n\n/// The words that are there most often, with equal ones in the order of the alphabet.\npub fn most_common(text: &str, limit: usize) -> Vec<(String, usize)> {\n    let mut words: Vec<_> = count_words(text).into_iter().collect();\n    words.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));\n    words.truncate(limit);\n    words\n}\n";

fn server_log() -> String {
    let paths = [
        "/api/clips",
        "/api/login",
        "/assets/app.css",
        "/api/groups/7/clips",
        "/health",
    ];
    let line = |n: usize| {
        let (path, time) = (paths[n * n % 5], 3 + n * 37 % 240);
        let status = if n % 41 == 40 { "503" } else { "200" };
        format!(
            "2026-11-{:02}T{:02}:{:02}:{:02}Z GET {path} {status} {time}ms\n",
            1 + n / 1_440 % 28,
            n / 60 % 24,
            n % 60,
            n * 13 % 60
        )
    };
    (0..20_000).map(line).collect()
}

/// Slint cuts off the cursor at the right edge, so a text from the right would open without one.
#[test]
fn a_text_from_the_right_opens_with_its_cursor() {
    let screen = screen();
    let fixture = Fixture::on_this_platform(ARABIC, &Lang::new("en", &[]));
    set_size(&screen, 720, 440, 1.0);
    fixture.editor().set_rtl(true);
    wait(1);
    let ink = fixture.stage.global::<Theme>().get_text();
    let has_cursor = || {
        let field = fixture.field();
        let (at, size) = (field.absolute_position(), field.size());
        let width = screen.size().width as usize;
        let pixel = draw(&screen)[(at.y as usize + 8) * width + (at.x + size.width) as usize];
        (pixel.r, pixel.g, pixel.b) == (ink.red(), ink.green(), ink.blue())
    };
    assert!(has_cursor());
    // It stays at the edge when the edge moves.
    set_size(&screen, 900, 440, 1.0);
    assert!(has_cursor());
    fixture.stage.press(Key::RightArrow);
    fixture.stage.press(Key::RightArrow);
    assert!(fixture.cursor() > 0);
    assert!(!has_cursor());
}

/// PICTURES=<folder> cargo test -p hoardling --test editor_screen -- --ignored pictures
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = picture_folder();
    let screen = screen();
    let english = Lang::new("en", &[]);
    let german = Lang::new("de", &[]);
    let program = [("program", "Visual Studio Code")];
    type Prepare<'a> = &'a dyn Fn(&Fixture, &Lang);
    type State<'a> = (&'a str, &'a str, bool, (u32, u32), &'a Lang, Prepare<'a>);
    let search: Prepare = &|fixture, _| {
        fixture.stage.invoke_find();
        fixture.stage.write("word");
        fixture.stage.press(Key::Return);
        fixture.stage.press(Key::Return);
        fixture.stage.press(Key::Return);
        fixture.stage.press(Key::Return);
    };
    let log = server_log();
    let states: [State; 18] = [
        (
            "prose",
            LETTER,
            false,
            (720, 440),
            &english,
            &|fixture, _| {
                fixture.editor().set_title("Reply about the shelves".into());
            },
        ),
        ("code", CODE, true, (720, 440), &english, &|_, _| {}),
        ("find", CODE, true, (720, 440), &english, search),
        (
            "description",
            CODE,
            true,
            (720, 440),
            &english,
            &|fixture, _| {
                fixture.stage.invoke_find();
                fixture.stage.write("word");
                fixture.tab_to("Replace all");
            },
        ),
        (
            "replaced",
            CODE,
            true,
            (720, 440),
            &english,
            &|fixture, lang| {
                fixture.stage.invoke_find();
                fixture.stage.write("word");
                fixture.editor().set_replacement("term".into());
                let button = lang.say("editor.replace-all", &[]);
                fixture.stage.click_on(&button);
            },
        ),
        (
            "too-long",
            LETTER,
            false,
            (720, 440),
            &english,
            &|fixture, lang| {
                fixture.stage.invoke_find();
                fixture
                    .editor()
                    .set_wanted(LETTER.replace('\n', " ").into());
                let sentence = edit_view::ReplaceError::SearchTooLong.sentence(lang);
                fixture.editor().set_status(sentence.into());
            },
        ),
        (
            "long-text",
            &log,
            true,
            (720, 440),
            &english,
            &|fixture, _| {
                for _ in 0..60 {
                    fixture.stage.roll(-300.0);
                }
            },
        ),
        (
            "formatting",
            LETTER,
            false,
            (720, 440),
            &english,
            &|fixture, _| {
                fixture.edited.borrow_mut().formatted = true;
                fixture.stage.write("Subject: shelves\n\n");
                fixture.editor().invoke_rested();
            },
        ),
        ("emptied", "", false, (720, 440), &english, &|fixture, _| {
            fixture.edited.borrow_mut().original = LETTER.into();
            fixture.editor().invoke_rested();
        }),
        (
            "too-large",
            LETTER,
            false,
            (720, 440),
            &english,
            &|fixture, _| {
                fixture.edited.borrow_mut().most = 1 << 20;
                let text = LETTER.repeat(1_400);
                fixture.edited.borrow_mut().draft.paste(&text);
                fixture.editor().set_loads(2);
                fixture.editor().invoke_rested();
            },
        ),
        (
            "outside",
            LETTER,
            false,
            (720, 440),
            &english,
            &|fixture, lang| {
                fixture
                    .editor()
                    .set_outside(lang.say("editor.outside", &program).into());
            },
        ),
        (
            "outside-refused",
            LETTER,
            false,
            (720, 440),
            &english,
            &|fixture, lang| {
                fixture
                    .editor()
                    .set_outside(lang.say("editor.outside", &program).into());
                let file = r"C:\Users\Ada\AppData\Local\Hoardling\editing\7f3a\clip.txt";
                let error = external::Error::NotStored(file.into());
                fixture.editor().set_note(error.sentence(lang).into());
            },
        ),
        (
            "question",
            LETTER,
            false,
            (720, 440),
            &english,
            &|fixture, lang| {
                fixture
                    .editor()
                    .set_question(lang.say("editor.ask", &program).into());
            },
        ),
        ("empty", "", false, (720, 440), &english, &|_, _| {}),
        (
            "right-to-left",
            ARABIC,
            false,
            (720, 440),
            &english,
            &|fixture, _| fixture.editor().set_rtl(true),
        ),
        ("small", LETTER, false, (480, 260), &english, &|_, _| {}),
        ("small-find", CODE, true, (480, 260), &german, search),
        (
            "small-outside",
            LETTER,
            false,
            (480, 260),
            &german,
            &|fixture, lang| {
                fixture
                    .editor()
                    .set_outside(lang.say("editor.outside", &program).into());
            },
        ),
    ];
    // The sentences that are not written on a control, once more in German.
    let twice = [
        "find",
        "replaced",
        "too-long",
        "formatting",
        "emptied",
        "too-large",
        "outside-refused",
    ];
    let pictures = states.into_iter().flat_map(|state| {
        let also = (twice.contains(&state.0)).then_some((state, &german, "-de"));
        [(state, state.4, "")].into_iter().chain(also)
    });
    for ((name, text, code, (width, height), _, prepare), lang, ending) in pictures {
        for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
            for scale in [1.0, 2.0] {
                let fixture = Fixture::on_this_platform(text, lang);
                fixture.stage.global::<Theme>().set_wanted(scheme);
                fixture.editor().set_code(code);
                let around = fixture.stage.global::<Around>();
                around.set_name("Search".into());
                let footer = [("Ctrl+Z", "undo"), ("Esc", "save and close")];
                let footer = footer.map(|(key, action)| FooterKey {
                    key: key.into(),
                    action: action.into(),
                });
                around.set_footer(ModelRc::new(VecModel::from(footer.to_vec())));
                set_size(&screen, width, height, scale);
                prepare(&fixture, lang);
                wait(1);
                draw(&screen);
                let file = format!("{name}{ending}-{theme}-{}.png", (scale * 100.0) as u32);
                save(&screen, &folder.join(file));
            }
        }
    }
}

/// cargo test --release -p hoardling --test editor_screen -- --ignored --nocapture timing
#[test]
#[ignore = "measures, and proves nothing in a debug build"]
fn timing() {
    let screen = screen();
    let memory = || {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let line = status.lines().find(|line| line.starts_with("VmRSS"));
        let number = line.and_then(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok());
        number.unwrap_or_default() / 1024
    };
    let load = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    println!("load {load}");
    let long = |text: &str| text.repeat((1 << 20) / text.len() + 1);
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
    // One paragraph with no line end at all is the worst that can come.
    let one_line = long(LETTER).replace('\n', " ");
    let texts = [
        ("code", long(CODE), true),
        ("prose", long(LETTER), false),
        ("one line", one_line, false),
        ("Japanese", long(JAPANESE), false),
        (
            "joined emoji",
            format!("{}\n", family.repeat(40)).repeat(400),
            false,
        ),
    ];
    for (width, height) in [(720, 440), (1280, 900)] {
        for (name, text, code) in &texts {
            set_size(&screen, width, height, 1.0);
            let fixture = Fixture::on_this_platform("", &Lang::new("en", &[]));
            let stage = &fixture.stage;
            set_size(&screen, width, height, 1.0);
            fixture.editor().set_code(*code);
            draw(&screen);
            let before = memory();
            let time = |what: &str, times: usize, act: &dyn Fn()| {
                let one = |_| {
                    let start = std::time::Instant::now();
                    act();
                    draw(&screen);
                    start.elapsed()
                };
                let mut all: Vec<_> = (0..times).map(one).collect();
                all.sort();
                let (median, worst) = (all[times / 2], all[times - 1]);
                println!("  {what}: median {median:.1?}, worst {worst:.1?}");
            };
            println!("{name}, {} bytes, {width} x {height}", text.len());
            time("open", 1, &|| fixture.load(text));
            time("roll", 400, &|| stage.roll(-300.0));
            time("type at the top", 40, &|| stage.press("a"));
            fixture.edited.borrow_mut().draft.go(text.len() / 2, false);
            // There is nothing to do again, so it only goes to the cursor.
            stage.with(&[Key::Control], "y");
            time("type in the middle", 40, &|| stage.press("a"));
            time("rest", 5, &|| fixture.editor().invoke_rested());
            time("to the end and back", 5, &|| {
                stage.with(&[Key::Control], Key::End);
                stage.with(&[Key::Control], Key::Home);
            });
            stage.invoke_find();
            time("look for a letter", 1, &|| stage.press("e"));
            time("next place", 20, &|| stage.press(Key::Return));
            println!("  memory: {} MB more", memory().saturating_sub(before));
        }
    }
}

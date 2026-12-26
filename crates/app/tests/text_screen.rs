// The app is built without an edition of the Slint language, and so are its parts here. Slint warns
// about that with a deprecated constant.
#![allow(deprecated)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use hoardling::help;
use hoardling::keymap::Keymap;
use hoardling::lang::Lang;
use hoardling::palette::{Applies, Palette};
use hoardling::settings::TextChain;
use hoardling_core::transform::{Transform, TransformError, chain};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time};
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Model, ModelRc, PhysicalSize, PlatformError,
    Rgb8Pixel, SharedString, VecModel,
};

slint::slint! {
    import { Theme } from "../../ui/ui/theme.slint";
    import { Describe, Descriptions, Help } from "../../ui/ui/describe.slint";
    import { Keys, QuietLabel } from "../../ui/ui/parts.slint";
    import { NamePart, TextScreen, TextTools, ToolRow, ToolText } from "../../ui/ui/text.slint";

    export { Describe, Help, Keys, NamePart, TextTools, Theme, ToolRow, ToolText }

    export struct Hint {
        key: string,
        action: string,
    }

    // What the window puts around a screen that is searched.
    export component Frame inherits Window {
        in property <[Hint]> keys;
        in property <string> placeholder: "Search the text tools";
        out property <bool> can-use: TextTools.can-use;
        out property <bool> tool: TextTools.tool;
        out property <bool> own: TextTools.own;
        out property <bool> naming: TextTools.naming;
        out property <bool> searching: field.has-focus;
        in-out property <string> typed <=> TextTools.typed;
        callback escaped();

        public function open() {
            screen.open();
            field.focus();
        }

        preferred-width: 720px;
        preferred-height: 440px;
        background: Theme.surface;
        default-font-size: Theme.body;

        Descriptions {
            FocusScope {
                focus-on-click: false;
                focus-on-tab-navigation: false;
                key-pressed(event) => {
                    if event.text == Key.Escape {
                        root.escaped();
                        return accept;
                    }
                    return reject;
                }

                VerticalLayout {
                    Rectangle {
                        height: 48px;

                        if field.text.is-empty: QuietLabel {
                            x: Theme.edge;
                            text: root.placeholder;
                            font-size: 15px;
                        }

                        field := TextInput {
                            x: Theme.edge;
                            width: parent.width - 2 * self.x;
                            text <=> TextTools.typed;
                            color: Theme.text;
                            font-size: 15px;
                            vertical-alignment: center;
                            single-line: true;
                            key-pressed(event) => { return TextTools.key(event) ? accept : reject; }
                            accessible-role: text-input;
                            accessible-label: root.placeholder;
                        }
                    }

                    Rectangle {
                        height: 1px;
                        background: Theme.line;
                    }

                    screen := TextScreen {
                        vertical-stretch: 1;
                        active: field.has-focus;
                        finished => { field.focus(); }
                    }

                    Rectangle {
                        height: 1px;
                        background: Theme.line;
                    }

                    Rectangle {
                        height: 32px;
                        clip: true;

                        HorizontalLayout {
                            x: Theme.edge;
                            width: self.preferred-width;
                            spacing: 2 * Theme.gap;

                            for hint in root.keys: HorizontalLayout {
                                spacing: 5px;

                                QuietLabel {
                                    text: hint.key;
                                    color: Theme.text;
                                }

                                QuietLabel { text: hint.action; }
                            }
                        }
                    }
                }
            }
        }

        Rectangle {
            border-width: 1px;
            border-color: Theme.mark;
        }
    }
}

include!("../src/screens/text_bench.rs");

struct Fixture {
    frame: Frame,
    bench: Rc<RefCell<Bench>>,
    escaped: Rc<Cell<usize>>,
}

thread_local! {
    /// The time of `Screen`, which has no clock of its own.
    static NOW: Cell<Option<Duration>> = const { Cell::new(None) };
}

fn wait(millis: u64) {
    let time = Duration::from_millis(millis);
    match NOW.get() {
        Some(now) => {
            NOW.set(Some(now + time));
            slint::platform::update_timers_and_animations();
        }
        None => mock_elapsed_time(time),
    }
}

/// A turn for what was typed, and one for what follows from it.
fn turns() {
    wait(2);
    wait(2);
}

const LIST: &str = "  Milk\nbread  \n\n  apples\nbread\nCoffee ";

fn own(name: &str, steps: &[&str]) -> TextChain {
    TextChain {
        name: name.into(),
        steps: steps.iter().map(|step| step.to_string()).collect(),
    }
}

impl Fixture {
    fn new(text: Option<&str>) -> Fixture {
        Fixture::with(text, Vec::new())
    }

    fn with(text: Option<&str>, chains: Vec<TextChain>) -> Fixture {
        i_slint_backend_testing::init_no_event_loop();
        Fixture::on_this_platform(Bench::new(text, chains, Lang::new("en", &[])))
    }

    fn on_this_platform(bench: Bench) -> Fixture {
        let frame = Frame::new().unwrap();
        let bench = Rc::new(RefCell::new(bench));
        connect(&frame, &bench, Rc::new(|| {}));
        bench.borrow().show_original(&frame.global::<TextTools>());
        let escaped = Rc::new(Cell::new(0));
        let count = escaped.clone();
        frame.on_escaped(move || count.set(count.get() + 1));
        frame.show().unwrap();
        let fixture = Fixture {
            frame,
            bench,
            escaped,
        };
        fixture.send(WindowEvent::WindowActiveChanged(true));
        fixture.frame.invoke_open();
        turns();
        fixture
    }

    fn screen(&self) -> TextTools<'_> {
        self.frame.global::<TextTools>()
    }

    fn send(&self, event: WindowEvent) {
        self.frame.window().dispatch_event(event);
        turns();
    }

    fn hit(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        self.send(WindowEvent::KeyReleased { text });
    }

    /// After a look at the screen.
    fn press(&self, key: impl Into<SharedString>) {
        wait(500);
        self.hit(key);
    }

    fn with_control(&self, key: impl Into<SharedString>) {
        wait(500);
        self.hit_with_control(key);
    }

    fn hit_with_control(&self, key: impl Into<SharedString>) {
        let control = SharedString::from(Key::Control);
        self.send(WindowEvent::KeyPressed {
            text: control.clone(),
        });
        self.hit(key);
        self.send(WindowEvent::KeyReleased { text: control });
    }

    fn times(&self, count: usize, key: Key) {
        for _ in 0..count {
            self.press(key);
        }
    }

    fn write(&self, text: &str) {
        for letter in text.chars() {
            self.hit(letter);
        }
    }

    fn click(&self, element: &ElementHandle) {
        wait(500);
        self.click_times(element, 1);
    }

    fn click_times(&self, element: &ElementHandle, times: usize) {
        let (at, size) = (element.absolute_position(), element.size());
        let position = LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        self.send(WindowEvent::PointerMoved { position });
        for _ in 0..times {
            self.send(WindowEvent::PointerPressed { position, button });
            self.send(WindowEvent::PointerReleased { position, button });
        }
    }

    fn all(&self, role: AccessibleRole) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.frame)
            .match_accessible_role(role)
            .find_all()
    }

    fn labels(&self, role: AccessibleRole) -> Vec<String> {
        let all = self.all(role);
        let labels = all.iter().filter_map(|part| part.accessible_label());
        labels.map(String::from).collect()
    }

    fn part(&self, role: AccessibleRole, label: &str) -> ElementHandle {
        let mut found = self.all(role).into_iter();
        let is_it = |part: &ElementHandle| part.accessible_label().is_some_and(|l| l == label);
        found
            .find(is_it)
            .unwrap_or_else(|| panic!("no {role:?} {label}, but {:?}", self.labels(role)))
    }

    fn says(&self, text: &str) -> bool {
        let labels = self.labels(AccessibleRole::Text);
        labels.iter().any(|t| t.replace('\u{a0}', " ") == text)
    }

    fn picked(&self) -> String {
        let rows = self.screen().get_tools();
        let row = rows.row_data(self.screen().get_current() as usize);
        row.map_or(String::new(), |row| row.help.label.to_string())
    }

    fn pasted(&self) -> Vec<String> {
        self.bench.borrow().pasted.clone()
    }

    /// Every way there is to use a result.
    fn use_it(&self) {
        self.press(Key::Return);
        self.with_control(Key::Return);
        self.with_control("s");
        for button in ["Paste", "New clip", "Add step"] {
            let button = self.part(AccessibleRole::Button, button);
            assert_eq!(button.accessible_enabled(), Some(false));
            button.invoke_accessible_default_action();
            self.click(&button);
        }
        assert!(self.frame.get_searching());
        let bench = self.bench.borrow();
        assert!(bench.pasted.is_empty() && bench.saved.is_empty() && bench.steps.is_empty());
    }
}

#[test]
fn every_tool_is_listed_once() {
    let mut listed: Vec<&str> = SECTIONS.iter().flat_map(|(_, ids)| *ids).copied().collect();
    let mut all: Vec<&str> = Transform::ALL.iter().map(|tool| tool.id()).collect();
    listed.sort();
    all.sort();
    assert_eq!(listed, all);
}

#[test]
fn a_result_is_seen_before_it_is_used() {
    let fixture = Fixture::new(Some(LIST));
    assert!(fixture.says(LIST));
    assert!(fixture.says("6 lines, 38 characters"));
    assert!(fixture.says("Pick a tool to see what it makes of this text."));
    fixture.use_it();

    fixture.press(Key::DownArrow);
    assert_eq!(fixture.picked(), "UPPER CASE");
    assert!(fixture.says(&LIST.to_uppercase()));
    assert!(fixture.says(LIST));
    assert!(fixture.pasted().is_empty());
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted(), [LIST.to_uppercase()]);
    fixture.with_control("s");
    assert_eq!(fixture.bench.borrow().saved, [LIST.to_uppercase()]);

    // Up from the first tool picks none again.
    fixture.press(Key::UpArrow);
    assert_eq!(fixture.picked(), "");
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted().len(), 1);
    fixture.press(Key::Escape);
    assert_eq!(fixture.escaped.get(), 1);
}

#[test]
fn typing_finds_a_tool() {
    let fixture = Fixture::new(Some(LIST));
    fixture.write("sort");
    assert_eq!(fixture.picked(), "Sort lines");
    let row = fixture.screen().get_tools().row_data(0).unwrap();
    let parts: Vec<_> = row.parts.iter().collect();
    assert_eq!(parts[0].text, "Sort");
    assert!(parts[0].found && !parts[1].found);
    let item = fixture.part(AccessibleRole::ListItem, "Sort lines");
    assert_eq!(item.accessible_item_selected(), Some(true));

    // The sections are gone, since what fits best stands first.
    assert!(!fixture.says("letters"));
    fixture.write("xyz");
    assert!(fixture.says("No tool has this in its name or description."));
    fixture.press(Key::Return);
    assert!(fixture.pasted().is_empty());

    // The keys that delete belong to the text while there is some.
    fixture.times(7, Key::Backspace);
    assert_eq!(fixture.picked(), "");
    assert!(fixture.says("letters"));
}

#[test]
fn the_keys_go_through_the_whole_list() {
    let fixture = Fixture::new(Some(LIST));
    fixture.press(Key::End);
    assert_eq!(fixture.picked(), "Decode base64");
    let last = fixture.part(AccessibleRole::ListItem, "Decode base64");
    let end = last.absolute_position().y + last.size().height;
    assert!(end <= 440.0 - 33.0, "{end}");
    fixture.press(Key::PageUp);
    let up = fixture.screen().get_current();
    assert!((10..25).contains(&up), "{up}");
    fixture.press(Key::Home);
    assert_eq!(fixture.picked(), "UPPER CASE");
    fixture.press(Key::PageDown);
    assert!(fixture.screen().get_current() > 5);
}

#[test]
fn a_tool_that_fails_says_why_and_changes_nothing() {
    let fixture = Fixture::new(Some("{\"name\": \"Mira\",\n \"age\" 34}"));
    fixture.write("format json");
    assert_eq!(fixture.picked(), "Format JSON");
    let sentence = "This is not valid JSON. Look at line 2, character 8. Nothing was changed.";
    assert!(
        fixture.says(sentence),
        "{:?}",
        fixture.screen().get_failure()
    );
    assert!(!fixture.frame.get_can_use());
    fixture.use_it();
    // What failed is no step for others.
    assert_eq!(fixture.screen().get_steps(), 0);
}

#[test]
fn a_chain_with_an_unknown_step_does_nothing() {
    let fixture = Fixture::with(Some(LIST), vec![own("Old", &["trim", "rot13"])]);
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.picked(), "Old");
    assert!(fixture.says("There is no tool called \u{201c}rot13\u{201d}. Nothing was changed."));
    fixture.use_it();
}

#[test]
fn every_error_has_its_sentence_in_both_languages() {
    let errors = [
        TransformError::InvalidJson { line: 3, column: 9 },
        TransformError::InvalidBase64 { line: 3, column: 9 },
        TransformError::InvalidPercent { line: 3, column: 9 },
        TransformError::UnclearPath { line: 3, column: 9 },
        TransformError::NoAscii { line: 3 },
        TransformError::NotText,
        TransformError::JsonTooDeep { limit: 3 },
        TransformError::TooLarge { limit: 3 << 20 },
    ];
    for language in ["en", "de"] {
        let lang = Lang::new(language, &[]);
        for error in &errors {
            let said = why(&lang, error);
            let bare = *error == TransformError::NotText;
            assert!(said.contains('3') || bare, "{said}");
            assert!(said.ends_with('.') && !said.contains('{'), "{said}");
        }
    }
}

#[test]
fn several_tools_run_one_after_the_other() {
    let fixture = Fixture::new(Some(LIST));
    fixture.write("each");
    assert_eq!(fixture.picked(), "Trim each line");
    fixture.with_control(Key::Return);
    // The field is free for the next tool, and the result of the first one stays in sight.
    assert_eq!(fixture.frame.get_typed(), "");
    assert_eq!(fixture.picked(), "");
    assert!(fixture.says("Milk\nbread\n\napples\nbread\nCoffee"));
    fixture.write("duplicate");
    fixture.with_control(Key::Return);
    fixture.write("sort");
    let sorted = "\napples\nbread\nCoffee\nMilk";
    assert!(fixture.says("1 Trim each line   2 Remove duplicate lines   3 Sort lines"));
    assert!(
        fixture.says(sorted),
        "{:?}",
        fixture.screen().get_result().text
    );
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted(), [sorted]);

    // Backspace first takes the letters away, and then the steps from the last one on.
    fixture.times(4, Key::Backspace);
    assert_eq!(fixture.screen().get_steps(), 2);
    fixture.press(Key::Backspace);
    assert!(fixture.says("1 Trim each line"));
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted()[1], "Milk\nbread\n\napples\nbread\nCoffee");
    fixture.press(Key::Backspace);
    assert_eq!(fixture.screen().get_steps(), 0);
    fixture.press(Key::Backspace);
    assert!(!fixture.frame.get_can_use());
}

#[test]
fn a_chain_names_the_step_that_failed() {
    let fixture = Fixture::new(Some("[1, 2]"));
    fixture.write("upper");
    fixture.with_control(Key::Return);
    fixture.write("decode base64");
    let failure = fixture.screen().get_failure();
    assert!(
        failure.starts_with("Step 2, \u{201c}Decode base64\u{201d}: This is not base64."),
        "{failure}"
    );
    assert!(failure.ends_with("Nothing was changed."));
    let (line, screen) = (fixture.screen().get_line(), fixture.screen());
    let marked = screen.get_failed_from() as usize..screen.get_failed_to() as usize;
    assert_eq!(&line[marked], "2\u{a0}Decode base64");
    fixture.press(Key::Return);
    fixture.with_control(Key::Return);
    assert!(fixture.pasted().is_empty());
    // The step before it is still there.
    assert_eq!(fixture.screen().get_steps(), 1);
}

#[test]
fn a_chain_is_kept_under_a_name() {
    let fixture = Fixture::with(Some(LIST), vec![own("Tidy", &["trim", "upper"])]);
    fixture.write("each");
    fixture.with_control(Key::Return);
    fixture.write("sort");
    fixture.press(Key::Tab);
    fixture.press(Key::Tab);
    assert!(!fixture.frame.get_searching());
    fixture.write("tidy");
    fixture.press(Key::Return);
    assert!(fixture.says("Another tool of your own has this name."));
    assert_eq!(fixture.bench.borrow().chains.len(), 1);
    fixture.write(" list");
    fixture.press(Key::Return);
    assert_eq!(
        fixture.bench.borrow().chains[1],
        own("tidy list", &["trim-lines", "sort-lines"])
    );
    // The keys are back in the search field, and the same steps need no second name.
    assert!(fixture.frame.get_searching());
    assert!(!fixture.screen().get_nameable());

    // It works like the others, and can be removed.
    fixture.times(4, Key::Backspace);
    fixture.press(Key::Backspace);
    fixture.write("tidy l");
    assert_eq!(fixture.picked(), "tidy list");
    assert!(fixture.frame.get_own());
    fixture.press(Key::Return);
    let expected = "\napples\nbread\nbread\nCoffee\nMilk";
    assert_eq!(fixture.pasted(), [expected]);
    fixture.press(Key::Delete);
    assert_eq!(fixture.bench.borrow().chains.len(), 2);
    fixture.times(6, Key::Backspace);
    fixture.times(2, Key::DownArrow);
    assert_eq!(fixture.picked(), "tidy list");
    fixture.press(Key::Delete);
    assert_eq!(fixture.bench.borrow().chains.len(), 1);
    assert_eq!(fixture.picked(), "");
    // A tool that comes with the app stays.
    fixture.times(2, Key::DownArrow);
    fixture.press(Key::Delete);
    assert_eq!(fixture.picked(), "UPPER CASE");
}

#[test]
fn a_name_waits_for_the_result() {
    let fixture = Fixture::new(Some(LIST));
    fixture.write("each");
    fixture.with_control(Key::Return);
    fixture.write("sort");
    fixture.times(2, Key::Tab);
    assert!(!fixture.frame.get_searching());
    // Something else asks for the result once more.
    fixture.bench.borrow_mut().slow = true;
    let picked = fixture.bench.borrow().picked.clone();
    fixture.screen().invoke_picked(picked.into());
    fixture.write("tidy");
    fixture.press(Key::Return);
    assert!(!fixture.frame.get_searching());
    assert!(fixture.bench.borrow().chains.is_empty());

    fixture.bench.borrow_mut().show(&fixture.screen());
    turns();
    fixture.write("tidy");
    fixture.press(Key::Return);
    let expected = own("tidy", &["trim-lines", "sort-lines"]);
    assert_eq!(fixture.bench.borrow().chains, [expected]);
}

#[test]
fn a_tool_is_known_by_its_id_and_not_by_its_row() {
    let fixture = Fixture::new(Some(LIST));
    fixture.press(Key::DownArrow);
    // Another computer syncs a chain, which stands first.
    {
        let mut bench = fixture.bench.borrow_mut();
        bench.take_chains(&fixture.screen(), vec![own("Tidy", &["trim", "lower"])]);
    }
    turns();
    assert_eq!(fixture.picked(), "UPPER CASE");
    assert_eq!(fixture.screen().get_current(), 1);
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted(), [LIST.to_uppercase()]);
    assert!(fixture.frame.get_searching());
}

#[test]
fn nothing_is_used_while_the_result_is_on_its_way() {
    let fixture = Fixture::new(Some(LIST));
    fixture.press(Key::DownArrow);
    fixture.bench.borrow_mut().slow = true;
    fixture.press(Key::DownArrow);
    fixture.use_it();
    fixture.bench.borrow_mut().show(&fixture.screen());
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted(), [LIST.to_lowercase()]);
}

#[test]
fn a_second_click_does_not_take_the_result_away() {
    let fixture = Fixture::new(Some(LIST));
    fixture.bench.borrow_mut().slow = true;
    let row = fixture.part(AccessibleRole::ListItem, "UPPER CASE");
    wait(500);
    fixture.click_times(&row, 1);
    let asked = fixture.bench.borrow().asked;
    fixture.bench.borrow_mut().show(&fixture.screen());
    fixture.click_times(&row, 1);
    assert_eq!(fixture.pasted(), [LIST.to_uppercase()]);
    // Only for the answer.
    assert_eq!(fixture.bench.borrow().asked, asked + 1);
}

#[test]
fn a_tool_that_comes_under_the_pointer_is_not_used() {
    let fixture = Fixture::new(Some(LIST));
    let row = fixture.part(AccessibleRole::ListItem, "lower case");
    wait(500);
    fixture.click_times(&row, 1);
    assert_eq!(fixture.picked(), "lower case");
    // Two rows change places. Slint does not count the clicks on a new row together by itself, but
    // it does if a row only gets other values.
    let rows = fixture.screen().get_tools();
    let (lower, title) = (rows.row_data(1).unwrap(), rows.row_data(2).unwrap());
    rows.set_row_data(1, title);
    rows.set_row_data(2, lower);
    fixture.screen().set_current(2);
    turns();
    let row = fixture.part(AccessibleRole::ListItem, "Title Case");
    fixture.click_times(&row, 1);
    assert_eq!(fixture.picked(), "Title Case");
    assert!(fixture.pasted().is_empty());
}

#[test]
fn what_is_shown_is_what_is_pasted() {
    let fixture = Fixture::with(Some(LIST), vec![own("Loud", &["trim", "upper"])]);
    fixture.press(Key::DownArrow);
    let loud = LIST.trim().to_uppercase();
    assert!(fixture.says(&loud));
    // The settings have lost it, but the screen has not heard of that.
    let chains = std::mem::take(&mut fixture.bench.borrow_mut().chains);
    fixture.press(Key::Return);
    fixture.with_control("s");
    assert_eq!(fixture.pasted(), [&*loud]);
    assert_eq!(fixture.bench.borrow().saved, [&*loud]);
    fixture.with_control(Key::Return);
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted()[1], loud);
    fixture.times(2, Key::Backspace);

    // Once it has, there is nothing to use.
    let take = |chains| {
        let mut bench = fixture.bench.borrow_mut();
        bench.take_chains(&fixture.screen(), chains);
    };
    take(chains.clone());
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.picked(), "Loud");
    take(Vec::new());
    turns();
    assert!(!fixture.says(&loud));
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted().len(), 2);
    // And when it is back, it can be picked again.
    take(chains);
    fixture.press(Key::DownArrow);
    assert!(fixture.says(&loud));
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted().len(), 3);
}

#[test]
fn a_result_belongs_to_its_clip() {
    let fixture = Fixture::new(Some("first clip"));
    fixture.press(Key::DownArrow);
    assert!(fixture.says("FIRST CLIP"));
    fixture.bench.borrow_mut().text = Some("second clip".into());
    fixture.bench.borrow_mut().show(&fixture.screen());
    turns();
    assert!(fixture.says("SECOND CLIP"));
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted(), ["SECOND CLIP"]);
}

#[test]
fn a_quick_writer_pastes_at_once() {
    let fixture = Fixture::new(Some(LIST));
    for pause in [60, 100, 150] {
        let pasted_once = || {
            fixture.hit(Key::Return);
            let pasted = std::mem::take(&mut fixture.bench.borrow_mut().pasted);
            assert_eq!(pasted, [LIST.to_uppercase()], "{pause} ms");
        };
        let write = || {
            for letter in "up".chars() {
                wait(pause);
                fixture.hit(letter);
            }
            wait(pause);
        };
        // Right after the screen appeared, after a step and after the letters were deleted.
        fixture.frame.invoke_open();
        write();
        pasted_once();
        fixture.with_control(Key::Return);
        write();
        pasted_once();
        fixture.times(2, Key::Backspace);
        write();
        pasted_once();
        fixture.times(2, Key::Backspace);
        fixture.press(Key::Backspace);
    }
}

#[test]
fn a_second_click_or_enter_confirms_nothing_new() {
    let fixture = Fixture::with(Some(LIST), vec![own("Tidy", &["trim", "upper"])]);
    let steps = || fixture.screen().get_steps();
    let button = |label: &str| fixture.part(AccessibleRole::Button, label);
    fixture.press(Key::DownArrow);
    fixture.hit_with_control(Key::Return);
    assert_eq!(steps(), 2);
    fixture.hit_with_control(Key::Return);
    fixture.hit(Key::Return);
    fixture.hit_with_control("s");
    // An arrow key lets Enter work again, but no click and no key that takes something away. The
    // first button stands where the one was that adds a step.
    fixture.hit(Key::DownArrow);
    fixture.hit(Key::Delete);
    fixture.click_times(&button("Paste"), 2);
    fixture.click_times(&button("Take back"), 2);
    assert_eq!((steps(), fixture.picked().as_str()), (2, "Tidy"));
    assert!(fixture.pasted().is_empty() && fixture.bench.borrow().saved.is_empty());
    assert_eq!(fixture.bench.borrow().chains.len(), 1);

    // One step for two clicks, and one paste.
    wait(500);
    fixture.click_times(&button("Take back"), 2);
    assert_eq!(steps(), 1);
    wait(500);
    fixture.click_times(&button("Paste"), 2);
    assert_eq!(fixture.pasted().len(), 1);
    fixture.press(Key::DownArrow);
    fixture.click_times(&button("New clip"), 2);
    assert_eq!(fixture.bench.borrow().saved.len(), 1);

    // Whoever types a name and Enter means what was typed.
    wait(500);
    fixture.write("sort");
    fixture.hit(Key::Return);
    assert_eq!(fixture.pasted().len(), 2);
    // The letters set only the keys free.
    fixture.write(" l");
    assert_eq!(fixture.picked(), "Sort lines");
    fixture.click_times(&button("Paste"), 1);
    fixture.click_times(&button("Add step"), 1);
    fixture.click_times(&button("New clip"), 1);
    assert_eq!((fixture.pasted().len(), steps()), (2, 1));
    assert_eq!(fixture.bench.borrow().saved.len(), 1);
    fixture.times(2, Key::Backspace);
    // One Backspace too many takes no step.
    fixture.times(3, Key::Backspace);
    fixture.hit(Key::Backspace);
    fixture.hit(Key::Backspace);
    assert_eq!((fixture.frame.get_typed().as_str(), steps()), ("", 1));
    fixture.press(Key::Backspace);
    assert_eq!(steps(), 0);

    // The screen has just appeared.
    fixture.press(Key::DownArrow);
    fixture.frame.invoke_open();
    fixture.hit(Key::DownArrow);
    fixture.click_times(&button("Paste"), 2);
    assert_eq!(fixture.pasted().len(), 2);
    fixture.hit(Key::Return);
    fixture.hit(Key::Return);
    assert_eq!(fixture.pasted().len(), 3);
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted().len(), 4);
}

#[test]
fn the_keys_of_the_list_and_enter_work_at_every_speed() {
    let tidy = own("Tidy", &["trim", "upper"]);
    let fixture = Fixture::with(Some(LIST), vec![tidy]);
    for pause in [0, 60, 150, 240] {
        for key in [Key::DownArrow, Key::PageDown, Key::Home] {
            let go = || {
                wait(pause);
                fixture.hit(key);
                wait(pause);
                fixture.hit(Key::Return);
                let pasted = std::mem::take(&mut fixture.bench.borrow_mut().pasted);
                assert_eq!(pasted.len(), 1, "{:?} after {pause} ms", fixture.picked());
            };
            // Right after the screen appeared, and after a step.
            fixture.frame.invoke_open();
            go();
            fixture.with_control(Key::Return);
            go();
            fixture.frame.invoke_open();
            while fixture.screen().get_steps() > 0 {
                fixture.press(Key::Backspace);
            }
        }
    }
}

/// What a screen reader is told by itself, apart from sentences that can be seen.
fn told(fixture: &Fixture) -> String {
    let texts = fixture.all(AccessibleRole::Text).into_iter();
    let spoken = texts.filter(|text| text.size().width == 1.0 && text.size().height == 1.0);
    let labels: Vec<_> = spoken.filter_map(|text| text.accessible_label()).collect();
    assert_eq!(labels.len(), 1, "{labels:?}");
    labels[0].replace('\u{a0}', " ")
}

#[test]
fn a_screen_reader_hears_what_is_picked() {
    let fixture = Fixture::new(Some("[1, 2]"));
    assert_eq!(told(&fixture), "");
    fixture.press(Key::DownArrow);
    assert_eq!(told(&fixture), "UPPER CASE, unchanged");
    fixture.write("format");
    assert_eq!(told(&fixture), "Format JSON, 4 lines, 12 characters");
    fixture.with_control(Key::Return);
    assert_eq!(told(&fixture), "1 Format JSON, 4 lines, 12 characters");
    // The sentence itself is read where it stands.
    fixture.write("decode base64");
    assert_eq!(told(&fixture), "Decode base64");
    fixture.write("xyz");
    assert_eq!(told(&fixture), "");
    fixture.frame.set_typed("".into());
    turns();
    fixture.bench.borrow_mut().slow = true;
    fixture.press(Key::DownArrow);
    assert_eq!(told(&fixture), "");
    fixture.bench.borrow_mut().show(&fixture.screen());
    assert_eq!(told(&fixture), "UPPER CASE, 4 lines, 12 characters");
    // A window that is hidden has no focus.
    fixture.send(WindowEvent::WindowActiveChanged(false));
    assert_eq!(told(&fixture), "");
}

#[test]
fn an_old_result_does_not_pass_for_the_new_one() {
    let fixture = Fixture::new(Some(LIST));
    fixture.write("trim");
    assert_eq!(fixture.picked(), "Trim");
    assert!(fixture.says("6 lines, 35 characters"));
    fixture.bench.borrow_mut().slow = true;
    fixture.press(Key::DownArrow);
    assert!(!fixture.says("6 lines, 35 characters"));
    assert!(fixture.says("6 lines, 38 characters"));
}

#[test]
fn a_mac_removes_with_its_own_key() {
    let fixture = Fixture::with(Some(LIST), vec![own("Tidy", &["trim", "upper"])]);
    let keys = fixture.frame.global::<Keys>();
    keys.set_is_mac(false);
    fixture.press(Key::DownArrow);
    fixture.press(Key::Backspace);
    assert_eq!(fixture.bench.borrow().chains.len(), 1);
    keys.set_is_mac(true);
    fixture.with_control(Key::Return);
    fixture.press(Key::DownArrow);
    // The steps come first, whatever is picked.
    fixture.times(2, Key::Backspace);
    assert_eq!(fixture.screen().get_steps(), 0);
    assert_eq!(fixture.bench.borrow().chains.len(), 1);
    fixture.press(Key::DownArrow);
    fixture.press(Key::Backspace);
    assert!(fixture.bench.borrow().chains.is_empty());
}

#[test]
fn the_footer_speaks_of_the_field_that_has_the_keys() {
    let fixture = Fixture::new(Some(LIST));
    fixture.write("each");
    fixture.with_control(Key::Return);
    fixture.write("sort");
    let frame = &fixture.frame;
    assert!(frame.get_can_use() && !frame.get_naming());
    fixture.times(2, Key::Tab);
    assert!(!frame.get_can_use() && !frame.get_naming());
    fixture.write("Tidy");
    assert!(!frame.get_can_use() && frame.get_naming());
    fixture.press(Key::Escape);
    assert!(!frame.get_naming());
    assert_eq!(fixture.escaped.get(), 0);
    fixture.write("Tidy");
    fixture.press(Key::Return);
    assert!(frame.get_can_use() && !frame.get_naming());
    assert_eq!(fixture.bench.borrow().chains.len(), 1);
    // The Enter that kept the name pastes nothing.
    fixture.hit(Key::Return);
    assert!(fixture.pasted().is_empty());
}

#[test]
fn a_name_that_finds_nothing_uses_nothing() {
    let fixture = Fixture::new(Some(LIST));
    fixture.write("each");
    fixture.with_control(Key::Return);
    assert!(fixture.frame.get_can_use());
    fixture.write("rhyme");
    assert!(!fixture.frame.get_can_use());
    fixture.press(Key::Return);
    fixture.with_control("s");
    assert!(fixture.pasted().is_empty() && fixture.bench.borrow().saved.is_empty());
    fixture.times(5, Key::Backspace);
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted().len(), 1);
}

#[test]
fn two_own_tools_may_have_the_same_name() {
    let chains = vec![
        own("Tidy", &["trim", "upper"]),
        own("Tidy", &["trim", "lower"]),
    ];
    let fixture = Fixture::with(Some(LIST), chains);
    fixture.times(2, Key::DownArrow);
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted(), [LIST.trim().to_lowercase()]);
    fixture.press(Key::Delete);
    assert_eq!(
        fixture.bench.borrow().chains,
        [own("Tidy", &["trim", "upper"])]
    );
}

#[test]
fn many_steps_leave_room_for_the_buttons() {
    let many: Vec<&str> = std::iter::repeat_n("unique-lines", 30).collect();
    let mut fails = many.clone();
    fails[2] = "base64-decode";
    let chains = || vec![own("Many", &many), own("Fails", &fails)];
    i_slint_backend_testing::init_no_event_loop();
    for (language, width, height) in [
        ("en", 720.0, 440.0),
        ("de", 720.0, 440.0),
        ("en", 720.0, 330.0),
        ("de", 480.0, 340.0),
        ("en", 480.0, 260.0),
        ("de", 480.0, 260.0),
    ] {
        let bench = Bench::new(Some(LIST), chains(), Lang::new(language, &[]));
        let fixture = Fixture::on_this_platform(bench);
        let size = LogicalSize::new(width, height);
        fixture.send(WindowEvent::Resized { size });
        let line = || {
            let line = fixture.screen().get_line().to_string();
            fixture.part(AccessibleRole::Text, &line)
        };
        let place = || {
            let labels = ["the steps", "die Schritte"];
            let groups = fixture.all(AccessibleRole::Groupbox).into_iter();
            let mut groups = groups.filter(|group| {
                let label = group.accessible_label().unwrap_or_default();
                labels.contains(&label.as_str())
            });
            let group = groups.next().expect("the line of steps");
            (group.absolute_position().y, group.size().height)
        };
        let inside = |state: &str| {
            let paste = say(&fixture.bench.borrow().lang, "paste");
            let paste = fixture.part(AccessibleRole::Button, &paste);
            let end = paste.absolute_position().y + paste.size().height;
            assert!(end <= height - 33.0, "{state} at {width} x {height}: {end}");
        };
        // The last step is in sight, and the keys go up to the first one.
        fixture.press(Key::DownArrow);
        inside("many");
        let (top, tall) = place();
        let end = || line().absolute_position().y + line().size().height;
        assert!((top..=top + tall).contains(&end()), "{} {top}", end());
        assert!(line().absolute_position().y < top);
        fixture.press(Key::Tab);
        fixture.press(Key::Home);
        assert_eq!(line().absolute_position().y, top + 2.0);
        fixture.press(Key::Backtab);

        fixture.with_control(Key::Return);
        inside("steps with a name");
        assert_eq!(fixture.screen().get_steps(), 30);
        fixture.press(Key::DownArrow);
        fixture.press(Key::DownArrow);
        inside("failed");
        let from = fixture.screen().get_failed_from() as usize;
        assert!(fixture.screen().get_line()[from..].starts_with("33\u{a0}"));
        // The line that it ends in is in sight. Which one that is depends on the font, so the steps
        // up to there are measured by themselves.
        let at = line().absolute_position().y;
        let screen = fixture.screen();
        let all = screen.get_line();
        screen.set_line(screen.get_failed_line());
        turns();
        let end = at + line().size().height;
        screen.set_line(all);
        turns();
        assert!((top + 14.0..=top + tall).contains(&end), "{end} {top}");
        // And the whole sentence can be read.
        let failure = fixture.screen().get_failure();
        let sentence = || fixture.part(AccessibleRole::Text, &failure);
        while !fixture.frame.get_searching() {
            fixture.press(Key::Tab);
        }
        let paste = say(&fixture.bench.borrow().lang, "paste");
        let limit = fixture.part(AccessibleRole::Button, &paste);
        let limit = limit.absolute_position().y;
        let end = || sentence().absolute_position().y + sentence().size().height;
        fixture.press(Key::Tab);
        for _ in 0..4 {
            fixture.press(Key::End);
            if end() <= limit {
                break;
            }
            fixture.press(Key::Tab);
        }
        assert!(end() <= limit, "{} {limit}", end());
    }
}

#[test]
fn a_text_that_scrolls_has_a_name() {
    let text = "line\n".repeat(100);
    let fixture = Fixture::new(Some(&text));
    let group = fixture.part(AccessibleRole::Groupbox, "as it was copied");
    let inside = group
        .query_descendants()
        .match_accessible_role(AccessibleRole::Text);
    let inside = inside.find_all();
    assert_eq!(inside[0].accessible_label().unwrap(), text);
}

#[test]
fn a_window_without_the_focus_runs_no_timer() {
    let fixture = Fixture::new(Some("[1, 2]"));
    fixture.write("upper");
    fixture.with_control(Key::Return);
    fixture.write("decode base64");
    fixture.send(WindowEvent::WindowActiveChanged(false));
    wait(3_000);
    wait(1);
    let due = slint::platform::duration_until_next_timer_update();
    assert_eq!(due, None);
}

#[test]
fn the_step_that_failed_is_marked_on_the_screen() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    NOW.set(Some(Duration::ZERO));
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    let bench = Bench::new(Some("[1, 2]"), Vec::new(), Lang::new("en", &[]));
    let fixture = Fixture::on_this_platform(bench);
    screen.set_size(PhysicalSize::new(720, 440));
    let theme = fixture.frame.global::<Theme>();
    theme.set_wanted(ColorScheme::Light);
    let marked = || {
        let colour = theme.get_refused();
        let colour = Rgb8Pixel::new(colour.red(), colour.green(), colour.blue());
        let picture = draw(&screen);
        picture.iter().filter(|pixel| **pixel == colour).count()
    };
    fixture.write("upper");
    fixture.with_control(Key::Return);
    fixture.write("sort");
    assert_eq!(marked(), 0);
    fixture.times(4, Key::Backspace);
    fixture.write("decode base64");
    assert!(marked() > 500, "{}", marked());
}

#[test]
fn a_held_key_works_once() {
    let fixture = Fixture::new(Some(LIST));
    fixture.press(Key::DownArrow);
    let text = SharedString::from(Key::Return);
    fixture.send(WindowEvent::KeyPressed { text: text.clone() });
    for _ in 0..3 {
        fixture.send(WindowEvent::KeyPressRepeated { text: text.clone() });
    }
    fixture.send(WindowEvent::KeyReleased { text });
    assert_eq!(fixture.pasted().len(), 1);

    // Also for longer than a second key has to wait.
    let hold = |text: SharedString| {
        fixture.press(text.clone());
        for _ in 0..3 {
            wait(600);
            fixture.send(WindowEvent::KeyPressRepeated { text: text.clone() });
        }
    };
    let control = SharedString::from(Key::Control);
    fixture.send(WindowEvent::KeyPressed {
        text: control.clone(),
    });
    hold("s".into());
    fixture.send(WindowEvent::KeyReleased { text: control });
    assert_eq!(fixture.bench.borrow().saved.len(), 1);
    fixture.with_control(Key::Return);
    fixture.press(Key::DownArrow);
    fixture.with_control(Key::Return);
    assert_eq!(fixture.screen().get_steps(), 2);
    hold(Key::Backspace.into());
    assert_eq!(fixture.screen().get_steps(), 1);
}

#[test]
fn everything_works_with_the_pointer() {
    let fixture = Fixture::with(Some(LIST), vec![own("Tidy", &["trim", "upper"])]);
    fixture.click(&fixture.part(AccessibleRole::ListItem, "lower case"));
    assert!(fixture.says(&LIST.to_lowercase()));
    assert!(fixture.pasted().is_empty());
    fixture.click(&fixture.part(AccessibleRole::Button, "Add step"));
    assert_eq!(fixture.screen().get_steps(), 1);
    // The next key goes to the search field.
    assert!(fixture.frame.get_searching());
    fixture.click(&fixture.part(AccessibleRole::Button, "Take back"));
    assert_eq!(fixture.screen().get_steps(), 0);
    assert!(fixture.frame.get_searching());

    fixture.click(&fixture.part(AccessibleRole::ListItem, "Tidy"));
    fixture.click(&fixture.part(AccessibleRole::Button, "New clip"));
    let tidy = LIST.trim().to_uppercase();
    assert_eq!(fixture.bench.borrow().saved, [tidy]);
    fixture.click(&fixture.part(AccessibleRole::Button, "Remove"));
    assert!(fixture.bench.borrow().chains.is_empty());

    wait(1_000);
    fixture.click_times(&fixture.part(AccessibleRole::ListItem, "UPPER CASE"), 2);
    assert_eq!(fixture.pasted(), [LIST.to_uppercase()]);
    fixture.click(&fixture.part(AccessibleRole::Button, "Paste"));
    assert_eq!(fixture.pasted().len(), 2);
}

#[test]
fn a_clip_without_text_says_so() {
    let fixture = Fixture::new(None);
    assert!(fixture.says("This clip has no text to work on."));
    fixture.press(Key::DownArrow);
    fixture.press(Key::Return);
    fixture.with_control(Key::Return);
    fixture.with_control("s");
    let bench = fixture.bench.borrow();
    assert!(bench.pasted.is_empty() && bench.saved.is_empty() && bench.steps.is_empty());
}

#[test]
fn a_screen_reader_gets_the_list_and_both_texts() {
    let fixture = Fixture::new(Some(LIST));
    let list = fixture.part(AccessibleRole::List, "Text tools");
    assert_eq!(list.accessible_item_count(), Some(Transform::ALL.len()));
    fixture.press(Key::DownArrow);
    let row = fixture.part(AccessibleRole::ListItem, "UPPER CASE");
    assert_eq!(row.accessible_item_selected(), Some(true));
    assert_eq!(row.accessible_item_index(), Some(0));
    assert_eq!(
        row.accessible_description().unwrap(),
        "Makes every letter a capital."
    );
    let before = fixture.part(AccessibleRole::Text, LIST);
    assert_eq!(
        before.accessible_description().unwrap(),
        "as it was copied, 6 lines, 38 characters"
    );
    let after = fixture.part(AccessibleRole::Text, &LIST.to_uppercase());
    assert_eq!(
        after.accessible_description().unwrap(),
        "the result, 6 lines, 38 characters"
    );
    let other = fixture.part(AccessibleRole::ListItem, "lower case");
    other.invoke_accessible_default_action();
    turns();
    assert_eq!(fixture.picked(), "lower case");
}

#[test]
fn a_long_text_is_scrolled_by_keyboard() {
    let text: String = (0..3_000).map(|n| format!("line {n}\n")).collect();
    let fixture = Fixture::new(Some(&text));
    let lang = Lang::new("en", &[]);
    let count = |key: &str, count| lang.count(&format!("text-tools.{key}"), count, &[]);
    let (lines, letters) = (count("lines", 3_000), count("characters", 28_890));
    assert!(fixture.says(&format!("{lines}, {letters}, only the start is shown")));
    fixture.write("upper");
    let result = fixture.screen().get_result().text;
    assert_eq!(result.chars().count(), SHOWN);
    let top = |text: &str| {
        let shown = fixture.part(AccessibleRole::Text, text);
        shown.absolute_position().y
    };
    let shown = result.to_string();
    let before = top(&shown);
    // The first is the text as it was copied, the second the result.
    fixture.press(Key::Tab);
    fixture.press(Key::Tab);
    assert!(!fixture.frame.get_searching());
    fixture.press(Key::PageDown);
    assert!(top(&shown) < before - 50.0);
    fixture.press(Key::Home);
    assert_eq!(top(&shown), before);
    // All of it is pasted, and not only what is shown.
    fixture.press(Key::PageDown);
    fixture.press(Key::Backtab);
    fixture.press(Key::Backtab);
    fixture.press(Key::Return);
    assert_eq!(fixture.pasted(), [text.to_uppercase()]);

    // Another result starts at its top.
    fixture.times(5, Key::Backspace);
    fixture.times(3, Key::DownArrow);
    assert_eq!(fixture.picked(), "Title Case");
    let title = fixture.screen().get_result().text;
    fixture.times(2, Key::Tab);
    fixture.press(Key::PageDown);
    fixture.times(2, Key::Backtab);
    assert!(top(&title) < before - 50.0);
    fixture.times(2, Key::UpArrow);
    assert_eq!(top(&shown), before);
}

#[test]
fn only_the_tools_in_view_are_drawn() {
    let chains = (0..500).map(|n| own(&format!("Tool {n}"), &["trim", "upper"]));
    let fixture = Fixture::with(Some(LIST), chains.collect());
    let drawn = || ElementHandle::find_by_element_type_name(&fixture.frame, "Tool").count();
    assert!((5..40).contains(&drawn()), "{}", drawn());
    fixture.times(30, Key::PageDown);
    let row = fixture.part(AccessibleRole::ListItem, &fixture.picked());
    let at = row.absolute_position().y;
    assert!((49.0..380.0).contains(&at), "{at}");
    assert!((5..40).contains(&drawn()), "{}", drawn());
}

#[test]
fn everything_stays_inside_the_smallest_window() {
    let chains = vec![own(&"A long name of my own ".repeat(8), &["trim", "upper"])];
    let fixture = Fixture::with(Some(&"word ".repeat(400)), chains);
    let size = LogicalSize::new(480.0, 260.0);
    fixture.send(WindowEvent::Resized { size });
    let inside = |state: &str| {
        for element in ElementQuery::from_root(&fixture.frame).find_all() {
            let (at, size) = (element.absolute_position(), element.size());
            let end = at.x + size.width;
            assert!(end <= 481.0, "{state}: {:?} ends at {end}", element.id());
        }
        let paste = fixture.part(AccessibleRole::Button, "Paste");
        let end = paste.absolute_position().y + paste.size().height;
        assert!(end <= 260.0 - 33.0, "{state}: {end}");
    };
    inside("nothing picked");
    fixture.press(Key::DownArrow);
    inside("own");
    fixture.with_control(Key::Return);
    fixture.write("sort");
    inside("steps");
}

struct Screen(Rc<MinimalSoftwareWindow>);

impl Platform for Screen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        NOW.get().unwrap()
    }
}

fn draw(screen: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    screen.request_redraw();
    let size = screen.size();
    let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    screen.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, size.width as usize);
    });
    pixels
}

fn save(screen: &MinimalSoftwareWindow, path: std::path::PathBuf) {
    let size = screen.size();
    let pixels = draw(screen);
    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let file = std::fs::File::create(path).unwrap();
    let mut picture = png::Encoder::new(file, size.width, size.height);
    picture.set_color(png::ColorType::Rgb);
    let mut picture = picture.write_header().unwrap();
    picture.write_image_data(&bytes).unwrap();
}

fn hints(fixture: &Fixture, german: bool) {
    let word = |en: &'static str, de: &'static str| if german { de } else { en };
    let frame = &fixture.frame;
    let mut keys = Vec::new();
    if frame.get_naming() {
        keys.push(("Enter", word("keep", "\u{fc}bernehmen")));
        keys.push(("Esc", word("drop", "verwerfen")));
    }
    if frame.get_can_use() {
        keys.push(("Enter", word("paste", "einf\u{fc}gen")));
        if frame.get_tool() {
            keys.push(("Ctrl+Enter", word("add step", "Schritt hinzuf\u{fc}gen")));
        }
        keys.push(("Ctrl+S", word("new clip", "neuer Clip")));
    }
    if frame.get_own() && frame.get_typed().is_empty() {
        keys.push(("Delete", word("remove", "entfernen")));
    }
    if !frame.get_naming() {
        keys.push(match frame.get_typed().is_empty() {
            true => ("Esc", word("back", "zur\u{fc}ck")),
            false => ("Esc", word("clear", "leeren")),
        });
    }
    let keys = keys.into_iter().map(|(key, action)| Hint {
        key: key.into(),
        action: action.into(),
    });
    let model = ModelRc::new(keys.collect::<VecModel<_>>());
    frame.set_keys(model);
}

/// PICTURES=<folder> cargo test -p hoardling --test text_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = std::path::PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    std::fs::create_dir_all(&folder).unwrap();
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    NOW.set(Some(Duration::ZERO));
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();

    let guests = "  Mira Holub\nJonas Weber  \n\nAda Lindqvist\nJonas Weber\n  Tom\u{e1}s Rivera\nPriya Nair ";
    let json = r#"{"order": 48213, "customer": {"name": "Mira Holub", "city": "Prague"}, "items": [{"title": "Desk lamp", "price": 39.9}, {"title": "Bulb", "price": 4.5}], "paid": true}"#;
    let broken = json.replace("\"city\": ", "\"city\" ");
    let mail = "Could we move Thursday's call to 3 pm? The room is\nbooked until half past two, and Mira arrives with the\n2:40 train.\n\nThe numbers in the March sheet are the old ones. I'll\nsend the corrected file tonight.\n";
    let hebrew = "  \u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5de}\u{5d9}\u{5e8}\u{5d4},  \u{5d4}\u{5e8}\u{5db}\u{5d1}\u{5ea} \u{5de}\u{5d2}\u{5d9}\u{5e2}\u{5d4} \u{5d1}-14:20  \n  \u{5e0}\u{5ea}\u{5e8}\u{5d0}\u{5d4} \u{5d1}\u{5ea}\u{5d7}\u{5e0}\u{5d4} ";
    let log: String = (1..400)
        .map(|n| {
            format!(
                "2026-12-25 14:{:02}:{:02} GET /orders/{}\n",
                n / 60,
                n % 60,
                48_000 + n
            )
        })
        .collect();
    let mine = || {
        vec![
            own("Tidy list", &["trim-lines", "one-break", "sort-lines"]),
            own("Link text", &["ascii", "slug"]),
        ]
    };

    type Set<'a> = Box<dyn Fn(&Fixture) + 'a>;
    type State<'a> = (&'a str, (u32, u32), &'a str, Option<&'a str>, Set<'a>);
    let normal = (720, 440);
    let states: Vec<State> = vec![
        ("start", normal, "en", Some(guests), Box::new(|_| ())),
        (
            "tool",
            normal,
            "en",
            Some(mail),
            Box::new(|f| f.write("wrap")),
        ),
        (
            "list-end",
            normal,
            "en",
            Some(mail),
            Box::new(|f| {
                f.press(Key::End);
                f.times(6, Key::UpArrow);
            }),
        ),
        (
            "steps",
            normal,
            "en",
            Some(guests),
            Box::new(|f| {
                f.write("each");
                f.with_control(Key::Return);
                f.write("duplicate");
                f.with_control(Key::Return);
                f.write("sort");
            }),
        ),
        (
            "naming",
            normal,
            "en",
            Some(guests),
            Box::new(|f| {
                f.write("each");
                f.with_control(Key::Return);
                f.write("duplicate");
                f.times(2, Key::Tab);
                f.write("Guest list");
            }),
        ),
        (
            "own",
            normal,
            "en",
            Some(guests),
            Box::new(|f| f.press(Key::DownArrow)),
        ),
        (
            "many-steps",
            normal,
            "en",
            Some(guests),
            Box::new(|f| {
                for _ in 0..8 {
                    f.press(Key::DownArrow);
                    f.with_control(Key::Return);
                }
            }),
        ),
        (
            "waiting",
            normal,
            "en",
            Some(guests),
            Box::new(|f| {
                f.times(3, Key::DownArrow);
                f.bench.borrow_mut().slow = true;
                f.press(Key::DownArrow);
            }),
        ),
        (
            "json",
            normal,
            "en",
            Some(json),
            Box::new(|f| f.write("format")),
        ),
        (
            "failed",
            normal,
            "en",
            Some(&broken),
            Box::new(|f| f.write("format")),
        ),
        (
            "failed-step",
            normal,
            "en",
            Some(json),
            Box::new(|f| {
                f.write("compact");
                f.with_control(Key::Return);
                f.write("decode base64");
            }),
        ),
        (
            "nothing-found",
            normal,
            "en",
            Some(guests),
            Box::new(|f| f.write("rhyme")),
        ),
        ("no-text", normal, "en", None, Box::new(|_| ())),
        (
            "long",
            normal,
            "en",
            Some(&log),
            Box::new(|f| {
                f.write("upper");
                f.times(2, Key::Tab);
                f.press(Key::PageDown);
            }),
        ),
        (
            "rtl",
            normal,
            "en",
            Some(hebrew),
            Box::new(|f| f.write("each")),
        ),
        (
            "german",
            normal,
            "de",
            Some(guests),
            Box::new(|f| {
                f.write("zeilenr");
                f.with_control(Key::Return);
                f.write("sort");
            }),
        ),
        (
            "small",
            (480, 260),
            "en",
            Some(guests),
            Box::new(|f| f.write("sort")),
        ),
        (
            "small-failed-step",
            (480, 260),
            "de",
            Some(json),
            Box::new(|f| {
                for _ in 0..5 {
                    f.write("json verk");
                    f.with_control(Key::Return);
                }
                f.write("base64 dek");
            }),
        ),
        (
            "small-steps",
            (480, 260),
            "de",
            Some(guests),
            Box::new(|f| {
                f.write("zeilenr");
                f.with_control(Key::Return);
                f.write("sort");
            }),
        ),
    ];
    let only = std::env::var("ONLY").unwrap_or_default();
    for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
        for scale in [1, 2] {
            for (name, (width, height), language, text, set) in &states {
                if !format!("{name}-{theme}-{scale}00").contains(&only) {
                    continue;
                }
                let mut bench = Bench::new(*text, mine(), Lang::new(language, &[]));
                bench.code = text.is_some_and(|text| text.starts_with('{'));
                let fixture = Fixture::on_this_platform(bench);
                fixture.send(WindowEvent::ScaleFactorChanged {
                    scale_factor: scale as f32,
                });
                screen.set_size(PhysicalSize::new(width * scale, height * scale));
                fixture.frame.global::<Theme>().set_wanted(scheme);
                if *language == "de" {
                    fixture.frame.set_placeholder("Textwerkzeuge suchen".into());
                }
                set(&fixture);
                hints(&fixture, *language == "de");
                turns();
                save(
                    &screen,
                    folder.join(format!("{name}-{theme}-{scale}00.png")),
                );
            }
        }
    }
}

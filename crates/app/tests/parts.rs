// The app is built without an edition of the Slint language, and so are its parts here. Slint warns
// about that with a deprecated constant.
#![allow(deprecated)]

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use i_slint_backend_testing::{
    AccessibleLiveness, AccessibleRole, ElementHandle, ElementQuery, ElementRoot, mock_elapsed_time,
};
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Model, ModelRc, PhysicalSize, PlatformError,
    Rgb8Pixel, SharedString, VecModel,
};

slint::slint! {
    import { Theme } from "../../ui/ui/theme.slint";
    import { Describe, Described, Descriptions, Help } from "../../ui/ui/describe.slint";
    import { Fade, ScrollMark } from "../../ui/ui/list.slint";
    import { Button, Calm, Choice, Chord, Dot, EntryList, Keys, Link, Notice, Number, QuietLabel, Switch, Table, TextLine, Word } from "../../ui/ui/parts.slint";

    export { Describe, Help, Keys, Theme }

    // One of each, the way a screen uses them.
    export component Sheet inherits Window {
        // In the order of their controls.
        in property <[Help]> helps;
        in property <[string]> options;
        in property <[string]> entries;
        in property <string> no-limit;
        in property <string> unit: "days";
        in property <string> limits: "Takes 20 to 1000.";
        in property <string> add: "Add an app";
        in property <string> remove: "Remove";
        in property <bool> boxed: true;
        in property <bool> takes-escape: true;
        in-out property <length> scrolled <=> page.content-y;
        out property <length> bottom: page.height - page.content-height;
        in property <string> held;
        in property <bool> locked;
        in property <int> maximum: 1000;
        in property <string> state: "3 rules";
        in property <[string]> separators;
        in-out property <bool> on;
        in-out property <int> number: 50;
        in-out property <int> chosen;
        in-out property <string> text: "winword.exe";
        in-out property <int> images: 90;
        in-out property <int> separator;
        in-out property <string> own;
        in property <string> refusal: "That is not a name.";
        in property <string> emptied;
        in property <bool> takes-nothing: true;
        in property <bool> preselected;
        in property <string> subject: "first";
        in property <bool> code;

        callback edited(what: string);
        callback take(text: string) -> bool;
        callback add-entry(text: string) -> bool;
        callback change-entry(index: int, was: string, text: string) -> bool;
        callback remove-entry(index: int, was: string);
        callback escaped();

        public function focus-number() {
            number-line.focus();
        }

        public function focus-text() {
            text-line.focus();
        }

        preferred-width: 480px;
        preferred-height: 620px;
        forward-focus: screen;
        background: Theme.surface;
        default-font-size: Theme.body;

        Descriptions {
            boxed: root.boxed;
            takes-escape: root.takes-escape;

            screen := FocusScope {
                focus-on-click: false;
                focus-on-tab-navigation: false;
                key-pressed(event) => {
                    if event.text == Key.Escape {
                        root.escaped();
                        return accept;
                    }
                    return reject;
                }

                page := Flickable {
                    mouse-drag-pan-enabled: false;

                    VerticalLayout {
                        alignment: start;
                        padding: Theme.gap;
                        // Room for the scroll mark, as on every page.
                        padding-right: 12px;

                        Switch {
                            help: root.helps[0];
                            held: root.held;
                            locked: root.locked;
                            on: root.on;
                            edited(on) => {
                                root.on = on;
                                root.edited("switch");
                            }
                        }

                        number-line := Number {
                            help: root.helps[1];
                            held: root.held;
                            locked: root.locked;
                            value: root.number;
                            minimum: 20;
                            maximum: root.maximum;
                            no-limit: root.no-limit;
                            unit: root.unit;
                            limits: root.limits;
                            edited(value) => {
                                root.number = value;
                                root.edited("number " + value);
                            }
                        }

                        Choice {
                            help: root.helps[2];
                            held: root.held;
                            locked: root.locked;
                            options: root.options;
                            chosen: root.chosen;
                            edited(index) => {
                                root.chosen = index;
                                root.edited("choice " + index);
                            }
                        }

                        text-line := TextLine {
                            help: root.helps[3];
                            preselected: root.preselected;
                            subject: root.subject;
                            code: root.code;
                            held: root.held;
                            locked: root.locked;
                            value: root.text;
                            hint: "none";
                            refusal: root.refusal;
                            edited(text) => {
                                if !root.take(text) {
                                    return false;
                                }
                                root.text = text;
                                return true;
                            }
                            accepted => { root.edited("accepted"); }
                        }

                        EntryList {
                            help: root.helps[4];
                            held: root.held;
                            locked: root.locked;
                            entries: root.entries;
                            add: root.add;
                            remove: root.remove;
                            refusal: root.refusal;
                            emptied: root.emptied;
                            added(text) => { return root.add-entry(text); }
                            edited(index, was, text) => { return root.change-entry(index, was, text); }
                            removed(index, was) => { root.remove-entry(index, was); }
                        }

                        Rectangle { height: Theme.gap; }

                        HorizontalLayout {
                            padding-left: Theme.gap;

                            Button {
                                help: root.helps[5];
                                held: root.held;
                                locked: root.locked;
                                chosen => { root.edited("button"); }
                            }
                        }

                        Rectangle { height: Theme.gap; }

                        Link {
                            help: root.helps[6];
                            held: root.held;
                            locked: root.locked;
                            state: root.state;
                            opened => { root.edited("link"); }
                        }

                        Table {
                            help: root.helps[7];
                            held: root.held;

                            Number {
                                help: root.helps[8];
                                value: root.images;
                                minimum: 1;
                                maximum: 1000;
                                no-limit: "no limit";
                                unit: root.unit;
                                limits: root.limits;
                                held: root.held;
                                locked: root.locked;
                                edited(value) => {
                                    root.images = value;
                                    root.edited("images " + value);
                                }
                            }
                        }

                        Choice {
                            help: root.helps[9];
                            held: root.held;
                            locked: root.locked;
                            options: root.separators;
                            chosen: root.separator;
                            edited(index) => {
                                root.separator = index;
                                root.edited("separator " + index);
                            }
                        }

                        if root.separator == 3: TextLine {
                            help: root.helps[10];
                            held: root.held;
                            locked: root.locked;
                            value: root.own;
                            edited(text) => {
                                root.own = text;
                                root.edited("own " + text);
                                return true;
                            }
                        }
                    }
                }

                // The end of the clip list looks the same.
                Fade {
                    spare: Theme.gap;
                    content: page.content-height;
                    offset: page.content-y;
                }

                ScrollMark {
                    inset: 4px;
                    spare: Theme.gap;
                    view: page.height;
                    content: page.content-height;
                    offset <=> page.content-y;
                }
            }
        }
    }

    // A page that scrolls the way it does under a finger.
    export component Page inherits Window {
        in-out property <int> number: 50;
        callback did(what: string);

        preferred-width: 480px;
        preferred-height: 200px;
        default-font-size: Theme.body;
        // Nobody hears of a Tab while nothing has the focus. In the window of the app something has it.
        forward-focus: around;

        around := Descriptions {
            Flickable {
                mouse-drag-pan-enabled: true;
                viewport-height: 600px;

                VerticalLayout {
                    alignment: start;

                    Number {
                        help: { label: "Age" };
                        limits: "Takes 20 to 1000.";
                        value: root.number;
                        minimum: 20;
                        maximum: 1000;
                        edited(value) => {
                            root.number = value;
                            root.did("number " + value);
                        }
                    }

                    Switch {
                        help: { label: "Read text" };
                        edited => { root.did("switch"); }
                    }

                    Choice {
                        help: { label: "Colours" };
                        options: ["light", "dark"];
                        edited(index) => { root.did("choice " + index); }
                    }

                    Button {
                        help: { label: "Export" };
                        chosen => { root.did("button"); }
                    }

                    Link {
                        help: { label: "Rules" };
                        opened => { root.did("link"); }
                    }
                }
            }
        }
    }

    // The small parts of pages and rows.
    export component Samples inherits Window {
        in property <bool> locked;
        in property <bool> fresh;
        in property <bool> opens: true;
        callback did(what: string);

        preferred-width: 480px;
        preferred-height: 400px;
        background: Theme.surface;
        default-font-size: Theme.body;

        Descriptions {
            VerticalLayout {
                alignment: start;
                padding: Theme.gap;
                spacing: 2 * Theme.gap;

                // The way back stands at the left end and what the page is for at the right.
                HorizontalLayout {
                    alignment: space-between;

                    Button {
                        help: { label: "Back" };
                        locked: root.locked;
                        chosen => { root.did("back"); }
                    }

                    Button {
                        help: { label: "Restore\u{2026}" };
                        primary: true;
                        locked: root.locked;
                        chosen => { root.did("restore"); }
                    }
                }

                Notice {
                    text: "Something about the page.";
                    fresh: root.fresh;
                }

                Notice {
                    text: "No script runs while \"Run scripts on copy\" is off, and that is what most people want. It can be changed at any time.";
                    word: "Change";
                    fresh: root.fresh;
                    opened => { root.did("word"); }
                }

                Notice {
                    text: "Sync is off.";
                    opens: root.opens;
                    opened => { root.did("bar"); }
                }

                // The same in a row and in a marked one.
                for marked in [false, true]: Rectangle {
                    height: Theme.row;
                    border-radius: Theme.radius;
                    background: marked ? Theme.accent : Theme.surface;

                    HorizontalLayout {
                        padding-left: Theme.gap;
                        padding-right: Theme.gap;
                        spacing: Theme.gap;

                        Chord {
                            text: "Ctrl+Shift+F1";
                            marked: marked;
                        }

                        Word {
                            text: "Edit";
                            marked: marked;
                            chosen => { root.did(marked ? "marked" : "plain"); }
                        }
                        HorizontalLayout {
                            spacing: 4px;

                            Dot { marked: marked; }

                            QuietLabel {
                                text: "failed";
                                color: marked ? Theme.on-accent : Theme.wrong;
                            }
                        }
                    }
                }
            }
        }
    }

    // Controls that go, or become another one, while the pointer is down on them.
    export component Shifting inherits Window {
        in property <bool> asks: true;
        in property <string> name: "Rename";
        callback did(what: string);

        preferred-width: 480px;
        preferred-height: 200px;
        default-font-size: Theme.body;

        Descriptions {
            VerticalLayout {
                alignment: start;

                if root.asks: Button {
                    help: { label: root.name };
                    chosen => { root.did(root.name); }
                }

                Link {
                    help: { label: "Work" };
                    opened => { root.did("work"); }
                }

                Word {
                    text: root.name;
                    chosen => { root.did("word " + root.name); }
                }

                Switch {
                    help: { label: root.name };
                    edited => { root.did("switch " + root.name); }
                }

                Link {
                    help: { label: root.name };
                    opened => { root.did("link " + root.name); }
                }
            }
        }
    }

    // Two pages. The second confirms something in the place where the first one opened it.
    export component Paged inherits Window {
        in-out property <int> page;
        in property <string> question: "One clip?";
        // Like a finger on any page that scrolls.
        in property <bool> drags;
        in-out property <length> scrolled <=> list.content-y;
        in-out property <string> name;
        in property <bool> keys-go-on;
        callback did(what: string);

        public function restart() {
            calm.restart();
        }

        preferred-width: 480px;
        preferred-height: 200px;
        default-font-size: Theme.body;

        Descriptions {
            calm := Calm {
                page: root.page + root.question;
                keys-go-on: root.keys-go-on;

                list := Flickable {
                    mouse-drag-pan-enabled: root.drags;
                    content-height: 600px;

                    VerticalLayout {
                        alignment: start;

                        if root.page == 0: Button {
                            help: { label: "Open" };
                            init => { self.focus(); }
                            chosen => {
                                root.did("open");
                                root.page = 1;
                            }
                        }

                        if root.page == 1: Button {
                            help: { label: "Confirm" };
                            chosen => { root.did("confirm"); }
                        }

                        if root.page == 1: Described {
                            height: Theme.row;
                            focused: keys.has-focus;
                            clicked => { root.did("row"); }

                            // It minds neither the pause nor whether a key is held.
                            keys := FocusScope {
                                focus-on-click: false;
                                init => { self.focus(); }
                                key-pressed(event) => {
                                    if event.text == Key.Tab {
                                        return reject;
                                    }
                                    root.did(Keys.press(event) ? "row" : "key");
                                    return accept;
                                }
                            }
                        }

                        TextLine {
                            help: { label: "Name" };
                            value: root.name;
                            edited(text) => {
                                root.name = text;
                                return true;
                            }
                            accepted => { root.did("accepted"); }
                        }
                    }
                }
            }
        }
    }

    // One control of any size in any place.
    export component Anywhere inherits Window {
        in property <length> at-x;
        in property <length> at-y;
        in property <length> wide;
        in property <length> high;
        in property <length> head: root.high;
        in property <bool> names-itself;
        in property <Help> help;

        Descriptions {
            Described {
                x: root.at-x;
                y: root.at-y;
                width: root.wide;
                height: root.high;
                head: root.head;
                names-itself: root.names-itself;
                help: root.help;
                focused: scope.has-focus;

                scope := FocusScope { }
            }
        }
    }
}

/// Where the keys in a text field are others.
const IS_MAC: bool = cfg!(target_os = "macos");

const COST: &str = "About 2 MB of memory while it is on.";

fn help(label: &str, description: &str, cost: &str) -> Help {
    Help {
        label: label.into(),
        description: description.into(),
        cost: cost.into(),
    }
}

fn helps() -> [Help; 11] {
    [
        help(
            "Read text in images",
            "Finds clips by the words in a picture. Nothing leaves this computer.",
            COST,
        ),
        help(
            "Age",
            "Removes clips that were not used for this many days.",
            "",
        ),
        help(
            "Light or dark",
            "Follows the system, or is always light or always dark.",
            "",
        ),
        help(
            "Program for editing",
            "The program that opens a clip for editing.",
            "",
        ),
        help(
            "Apps to leave out",
            "Nothing copied from these apps is saved. Give a name or a full path, with * for any letters.",
            "",
        ),
        help(
            "Compact the history file",
            "Gives the space of deleted clips back to the disk.",
            "",
        ),
        help(
            "What is never saved",
            "Leaves out copies whose text matches a rule.",
            "",
        ),
        help(
            "Age by kind",
            "Removes clips of one kind earlier than the others.",
            "",
        ),
        help(
            "Images",
            "Removes clips of one kind earlier than the others.",
            "",
        ),
        help(
            "Between pasted clips",
            "Stands between several clips that are pasted together.",
            "",
        ),
        help(
            "Own text",
            "Stands between several clips that are pasted together.",
            "",
        ),
    ]
}

/// What Tab goes through. The heading of a table takes no focus, and nobody has asked for a text of
/// their own yet.
fn stops() -> [SharedString; 9] {
    [0, 1, 2, 3, 4, 5, 6, 8, 9].map(|index: usize| helps()[index].label.clone())
}

fn names(names: &[&str]) -> ModelRc<SharedString> {
    let names: Vec<SharedString> = names.iter().map(|name| (*name).into()).collect();
    ModelRc::new(VecModel::from(names))
}

struct Fixture {
    sheet: Sheet,
    entries: Rc<VecModel<SharedString>>,
    calls: Rc<RefCell<Vec<String>>>,
    /// Makes the screen put this in front of the entries with the next change of one.
    intruder: Rc<RefCell<Option<SharedString>>>,
}

impl Fixture {
    fn new() -> Self {
        i_slint_backend_testing::init_no_event_loop();
        Self::on_this_platform()
    }

    fn on_this_platform() -> Self {
        let sheet = Sheet::new().unwrap();
        sheet.set_helps(ModelRc::new(VecModel::from(helps().to_vec())));
        sheet.set_options(names(&["system", "light", "dark"]));
        sheet.set_separators(names(&["new line", "tab", "comma", "own text"]));
        let entries = Rc::new(VecModel::from(vec![
            SharedString::from("KeePassXC.exe"),
            "mstsc.exe".into(),
        ]));
        sheet.set_entries(entries.clone().into());

        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = calls.clone();
        sheet.on_edited(move |what| log.borrow_mut().push(what.into()));
        let log = calls.clone();
        sheet.on_escaped(move || log.borrow_mut().push("escaped".into()));
        let log = calls.clone();
        let window = sheet.as_weak();
        sheet.on_take(move |text| {
            log.borrow_mut().push(format!("text {text}"));
            text != "bad" && (!text.is_empty() || window.unwrap().get_takes_nothing())
        });
        let (log, list) = (calls.clone(), entries.clone());
        sheet.on_add_entry(move |text| {
            log.borrow_mut().push(format!("add {text}"));
            if text != "bad" {
                list.push(text.clone());
            }
            text != "bad"
        });
        let intruder = Rc::new(RefCell::new(None));
        let (log, list, next) = (calls.clone(), entries.clone(), intruder.clone());
        sheet.on_change_entry(move |index, was, text| {
            log.borrow_mut()
                .push(format!("change {index} {was} to {text}"));
            if text == "bad" || list.row_data(index as usize) != Some(was) {
                return false;
            }
            list.set_row_data(index as usize, text.clone());
            if let Some(entry) = next.take() {
                list.insert(0, entry);
            }
            true
        });
        let (log, list) = (calls.clone(), entries.clone());
        sheet.on_remove_entry(move |index, was| {
            log.borrow_mut().push(format!("remove {index} {was}"));
            if list.row_data(index as usize) == Some(was) {
                list.remove(index as usize);
            }
        });

        sheet.show().unwrap();
        send(&sheet, WindowEvent::WindowActiveChanged(true));
        Self {
            sheet,
            entries,
            calls,
            intruder,
        }
    }

    fn send(&self, event: WindowEvent) {
        send(&self.sheet, event);
    }

    fn press(&self, key: impl Into<SharedString>) {
        press(&self.sheet, key);
    }

    fn type_text(&self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }

    /// Goes there with Tab, as many times as it takes.
    fn tab_to(&self, label: &str) {
        for _ in 0..10 {
            self.press(Key::Tab);
            if self.described() == label {
                return;
            }
        }
        panic!("no {label}");
    }

    /// One click with the pointer, with a turn of the event loop between down and up.
    fn click(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.send(WindowEvent::PointerMoved { position });
        self.send(WindowEvent::PointerPressed { position, button });
        self.send(WindowEvent::PointerReleased { position, button });
    }

    /// Down, three repeats and up.
    fn hold(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        for _ in 0..3 {
            self.send(WindowEvent::KeyPressRepeated { text: text.clone() });
        }
        self.send(WindowEvent::KeyReleased { text });
    }

    /// Also so that everything on the page is in sight. What is not cannot be found.
    fn resize(&self, width: f32, height: f32) {
        let size = LogicalSize::new(width, height);
        self.send(WindowEvent::Resized { size });
    }

    fn with(&self, held: Key, key: impl Into<SharedString>) {
        self.send(WindowEvent::KeyPressed { text: held.into() });
        self.press(key);
        self.send(WindowEvent::KeyReleased { text: held.into() });
    }

    /// Slint says Control for Cmd on a Mac.
    fn select_all(&self) {
        self.with(Key::Control, "a");
    }

    /// In a text field. Home and End do nothing there on a Mac.
    fn go_to_start(&self) {
        if IS_MAC {
            self.with(Key::Control, Key::LeftArrow);
        } else {
            self.press(Key::Home);
        }
    }

    fn go_to_end(&self) {
        if IS_MAC {
            self.with(Key::Control, Key::RightArrow);
        } else {
            self.press(Key::End);
        }
    }

    fn age(&self) -> SharedString {
        self.part(AccessibleRole::Spinbox, "Age, days")
            .accessible_value()
            .unwrap()
    }

    /// Whether the field of the list is open.
    fn is_writing(&self) -> bool {
        ElementQuery::from_root(&self.sheet)
            .match_accessible_role(AccessibleRole::TextInput)
            .find_all()
            .iter()
            .filter_map(|field| field.accessible_label())
            .any(|label| label == "Apps to leave out" || label == "Add an app")
    }

    /// The entry that the keys work on. There is none while they are on the line that adds.
    fn current(&self) -> Option<usize> {
        let entries = ElementQuery::from_root(&self.sheet)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all();
        let list = self.part(AccessibleRole::List, "Apps to leave out");
        let lines = list.accessible_item_count().unwrap();
        let current = entries
            .iter()
            .find(|entry| entry.accessible_item_selected() == Some(true))?;
        // A list that can be added to has one line more, and it comes first.
        let before = lines - self.sheet.get_entries().row_count();
        Some(current.accessible_item_index().unwrap() - before)
    }

    /// Goes to the list with Tab, and to one of its lines with the arrow keys.
    fn go_to_entry(&self, wanted: Option<usize>) {
        self.tab_to("Apps to leave out");
        for _ in 0..self.sheet.get_entries().row_count() {
            self.press(Key::UpArrow);
        }
        for _ in 0..wanted.map_or(0, |index| index + 1) {
            self.press(Key::DownArrow);
        }
        assert_eq!(self.current(), wanted);
    }

    fn described(&self) -> SharedString {
        self.sheet.global::<Describe>().get_subject().help.label
    }

    fn find(&self, label: &str) -> ElementHandle {
        let mut found = ElementHandle::find_by_accessible_label(&self.sheet, label);
        found.next().unwrap_or_else(|| panic!("no {label}"))
    }

    fn starting_with(&self, label: &str) -> ElementHandle {
        let label = label.to_string();
        ElementQuery::from_root(&self.sheet)
            .match_predicate(move |part| {
                part.accessible_label()
                    .is_some_and(|name| name.starts_with(&label))
            })
            .find_first()
            .unwrap()
    }

    fn part(&self, role: AccessibleRole, label: &str) -> ElementHandle {
        let found = ElementQuery::from_root(&self.sheet)
            .match_accessible_role(role)
            .find_all();
        let mut found = found
            .into_iter()
            .filter(|part| part.accessible_label().is_some_and(|name| name == label));
        found
            .next()
            .unwrap_or_else(|| panic!("no {role:?} {label}"))
    }

    fn point_at(&self, element: &ElementHandle) {
        let (at, size) = (element.absolute_position(), element.size());
        self.move_to(at.x + size.width / 2.0, at.y + size.height / 2.0);
    }

    fn move_to(&self, x: f32, y: f32) {
        self.send(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
    }

    fn box_is_shown(&self) -> bool {
        box_in(&self.sheet).is_some()
    }

    fn notes(&self) -> Vec<String> {
        ElementQuery::from_root(&self.sheet)
            .match_accessible_role(AccessibleRole::Text)
            .find_all()
            .iter()
            .filter_map(|text| text.accessible_label())
            .map(String::from)
            .collect()
    }

    fn entries(&self) -> Vec<String> {
        self.entries.iter().map(String::from).collect()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.take()
    }
}

fn wait(millis: u64) {
    mock_elapsed_time(Duration::from_millis(millis));
}

/// The same after a click in a window that is really drawn, where the clock is the real one.
fn let_act() {
    std::thread::sleep(Duration::from_millis(5));
    slint::platform::update_timers_and_animations();
}

fn send(window: &impl ComponentHandle, event: WindowEvent) {
    window.window().dispatch_event(event);
    wait(1);
}

fn press(window: &impl ComponentHandle, key: impl Into<SharedString>) {
    let text = key.into();
    send(window, WindowEvent::KeyPressed { text: text.clone() });
    send(window, WindowEvent::KeyReleased { text });
}

#[derive(Clone, Copy, Debug)]
struct Area {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Area {
    fn meets(self, other: Area) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }

    fn is_inside(self, width: f32, height: f32) -> bool {
        self.x >= 0.0
            && self.y >= 0.0
            && self.x + self.width <= width
            && self.y + self.height <= height
    }
}

struct Placed(Anywhere);

impl Anywhere {
    fn placed() -> Placed {
        i_slint_backend_testing::init_no_event_loop();
        let window = Anywhere::new().unwrap();
        window.show().unwrap();
        send(&window, WindowEvent::WindowActiveChanged(true));
        Placed(window)
    }
}

impl Placed {
    fn resize(&self, width: f32, height: f32) {
        let size = LogicalSize::new(width, height);
        send(&self.0, WindowEvent::Resized { size });
    }

    fn put(&self, control: Area, head: f32) {
        self.0.set_at_x(control.x);
        self.0.set_at_y(control.y);
        self.0.set_wide(control.width);
        self.0.set_high(control.height);
        self.0.set_head(head);
        press(&self.0, Key::Tab);
    }

    /// The box as it comes up while the pointer is there.
    fn describe_from(&self, position: LogicalPosition) -> Option<Area> {
        send(&self.0, WindowEvent::PointerMoved { position });
        self.0.global::<Describe>().invoke_show();
        box_in(&self.0)
    }
}

/// The description box, if a person can see it.
fn box_in(window: &impl ElementRoot) -> Option<Area> {
    let found: Vec<_> = ElementHandle::find_by_element_id(window, "Descriptions::box").collect();
    assert!(found.len() < 2, "{} boxes", found.len());
    found.first().map(|found| Area {
        x: found.absolute_position().x,
        y: found.absolute_position().y,
        width: found.size().width,
        height: found.size().height,
    })
}

#[test]
fn description_shows_on_hover_and_focus() {
    let fixture = Fixture::new();
    let switch = fixture.find("Read text in images");
    let at = switch.absolute_position();

    fixture.move_to(at.x + 20.0, at.y + 10.0);
    wait(400);
    // The pointer rests only once it stops moving.
    fixture.move_to(at.x + 30.0, at.y + 10.0);
    wait(400);
    assert!(!fixture.box_is_shown());
    wait(100);
    assert!(fixture.box_is_shown());
    let subject = fixture.sheet.global::<Describe>().get_subject();
    assert_eq!(subject.help, helps()[0]);

    // It stays where it is while the pointer moves on the control, and goes with it.
    let before = box_in(&fixture.sheet).unwrap();
    fixture.move_to(at.x + 200.0, at.y + 14.0);
    assert_eq!(box_in(&fixture.sheet).unwrap().x, before.x);
    fixture.move_to(at.x + 200.0, 610.0);
    assert!(!fixture.box_is_shown());
    wait(1000);
    assert!(!fixture.box_is_shown());

    for label in stops() {
        fixture.press(Key::Tab);
        assert_eq!(fixture.described(), label);
        assert!(fixture.box_is_shown(), "{label}");
    }

    // The heading of a table has only the pointer for it.
    let table = fixture.part(AccessibleRole::Groupbox, "Age by kind");
    let at = table.absolute_position();
    fixture.move_to(at.x + 20.0, at.y + 10.0);
    wait(500);
    assert_eq!(fixture.described(), "Age by kind");
}

#[test]
fn a_click_shows_no_description() {
    let fixture = Fixture::new();
    for label in ["Read text in images", "Program for editing"] {
        let at = fixture.find(label).absolute_position();
        fixture.move_to(at.x + 20.0, at.y + 10.0);
        wait(500);
        assert!(fixture.box_is_shown(), "{label}");
        fixture.click(at.x + 20.0, at.y + 10.0);
        wait(2000);
        assert!(!fixture.box_is_shown(), "{label}");

        // It comes back without leaving the control first.
        fixture.move_to(at.x + 22.0, at.y + 10.0);
        wait(400);
        assert!(!fixture.box_is_shown(), "{label}");
        wait(100);
        assert!(fixture.box_is_shown(), "{label}");
        assert_eq!(fixture.described(), label);
    }
}

#[test]
fn a_box_of_the_pointer_gives_way_to_the_keys() {
    let fixture = Fixture::new();
    let at = fixture.find("Read text in images").absolute_position();
    fixture.move_to(at.x + 20.0, at.y + 10.0);
    wait(500);
    assert!(fixture.box_is_shown());
    fixture.press("x");
    assert!(!fixture.box_is_shown());

    // Nor does it come while a person types.
    fixture.move_to(at.x + 22.0, at.y + 10.0);
    wait(400);
    fixture.press("x");
    wait(2000);
    assert!(!fixture.box_is_shown());

    // Esc goes on to the window at once.
    fixture.move_to(at.x + 24.0, at.y + 10.0);
    wait(500);
    assert!(fixture.box_is_shown());
    fixture.calls();
    fixture.press(Key::Escape);
    assert!(!fixture.box_is_shown());
    assert_eq!(fixture.calls(), ["escaped"]);
}

#[test]
fn only_tab_brings_the_box_with_the_focus() {
    let fixture = Fixture::new();
    // A screen is left with Esc, and the control that gets the focus then is not what was asked for.
    fixture.send(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    fixture.sheet.invoke_focus_number();
    wait(1);
    assert_eq!(fixture.described(), "Age");
    assert!(!fixture.box_is_shown());
    fixture.send(WindowEvent::KeyReleased {
        text: Key::Escape.into(),
    });
    fixture.press(Key::Backtab);
    assert_eq!(fixture.described(), "Read text in images");
    assert!(fixture.box_is_shown());

    // Tab may be let go in another window.
    fixture.send(WindowEvent::KeyPressed {
        text: Key::Tab.into(),
    });
    let at = fixture.find("Program for editing").absolute_position();
    fixture.click(at.x + 20.0, at.y + 10.0);
    assert_eq!(fixture.described(), "Program for editing");
    assert!(!fixture.box_is_shown());
}

#[test]
fn a_place_beside_goes_back_to_the_focus() {
    let fixture = Fixture::new();
    fixture.sheet.set_boxed(false);
    fixture.tab_to("Light or dark");
    let at = fixture
        .part(AccessibleRole::Spinbox, "Age, days")
        .absolute_position();
    fixture.move_to(at.x + 20.0, at.y + 10.0);
    wait(100);
    assert_eq!(fixture.described(), "Light or dark");
    wait(400);
    assert_eq!(fixture.described(), "Age");
    // The keys still change the control in focus.
    fixture.press(Key::RightArrow);
    assert_eq!(fixture.described(), "Light or dark");

    fixture.move_to(at.x + 22.0, at.y + 10.0);
    wait(500);
    assert_eq!(fixture.described(), "Age");
    fixture.move_to(at.x + 22.0, 430.0);
    assert_eq!(fixture.described(), "Light or dark");
}

#[test]
fn esc_hides_the_description_first() {
    let fixture = Fixture::new();
    fixture.tab_to("Age");
    fixture.type_text("7");
    assert!(fixture.box_is_shown());

    assert_eq!(fixture.age(), "7");
    fixture.press(Key::Escape);
    assert!(!fixture.box_is_shown());
    assert_eq!(fixture.age(), "7");
    fixture.press(Key::Escape);
    assert_eq!(fixture.age(), "50");
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["escaped"]);

    // Nothing to hide where a screen has its own place for it.
    fixture.sheet.set_boxed(false);
    fixture.press(Key::Tab);
    assert_eq!(fixture.described(), "Light or dark");
    assert!(!fixture.box_is_shown());
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["escaped"]);

    // In the list of clips it always closes the window.
    fixture.sheet.set_boxed(true);
    fixture.sheet.set_takes_escape(false);
    fixture.press(Key::Backtab);
    assert!(fixture.box_is_shown());
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["escaped"]);
}

#[test]
fn a_new_screen_forgets_the_description() {
    let fixture = Fixture::new();
    fixture.tab_to("Age");
    fixture.point_at(&fixture.find("Read text in images"));
    fixture.sheet.global::<Describe>().invoke_forget();
    assert!(!fixture.box_is_shown());
    assert_eq!(fixture.described(), "");
    // There is no empty box either.
    fixture.sheet.global::<Describe>().invoke_show();
    assert!(!fixture.box_is_shown());
}

#[test]
fn the_box_repeats_no_label_in_plain_sight() {
    let fixture = Fixture::new();
    let labels = || ElementHandle::find_by_element_id(&fixture.sheet, "Words::label").count();
    for label in stops() {
        fixture.press(Key::Tab);
        assert!(fixture.box_is_shown());
        assert_eq!(labels(), 0, "{label}");
    }

    // A button cuts a long one, and the box has all of it.
    let mut texts = helps();
    texts[5].label = "Compact the history file ".repeat(5).into();
    let label = texts[5].label.clone();
    fixture
        .sheet
        .set_helps(ModelRc::new(VecModel::from(texts.to_vec())));
    fixture.tab_to(&label);
    assert_eq!(labels(), 1);
}

#[test]
fn description_reaches_screen_readers() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 1000.0);
    let texts = helps().map(|text| Help {
        cost: format!("{} costs nothing.", text.label).into(),
        ..text
    });
    fixture
        .sheet
        .set_helps(ModelRc::new(VecModel::from(texts.to_vec())));
    fixture.sheet.set_held("Windows only.".into());
    fixture.sheet.set_separator(3);
    let parts = [
        (AccessibleRole::Switch, "Read text in images"),
        (AccessibleRole::Spinbox, "Age, days"),
        (AccessibleRole::RadioGroup, "Light or dark"),
        (AccessibleRole::TextInput, "Program for editing"),
        (AccessibleRole::List, "Apps to leave out"),
        (AccessibleRole::Button, "Compact the history file"),
        (AccessibleRole::Button, "What is never saved, 3 rules"),
        (AccessibleRole::Groupbox, "Age by kind"),
        (AccessibleRole::Spinbox, "Images, days"),
        (AccessibleRole::RadioGroup, "Between pasted clips"),
        (AccessibleRole::TextInput, "Own text"),
    ];
    assert_eq!(parts.len(), texts.len());
    for (text, (role, label)) in texts.iter().zip(parts) {
        let part = fixture.part(role, label);
        let said = format!("{} {} Windows only.", text.description, text.cost);
        assert_eq!(part.accessible_description().unwrap(), said);
    }

    for element in ElementQuery::from_root(&fixture.sheet).find_all() {
        let role = element.accessible_role().unwrap_or(AccessibleRole::None);
        let name = element.accessible_label().unwrap_or_default();
        assert!(
            role == AccessibleRole::None || !name.trim().is_empty(),
            "{role:?} {:?} without a name",
            element.id()
        );
    }
    let dark = fixture.part(AccessibleRole::RadioButton, "dark");
    assert_eq!(dark.accessible_item_index(), Some(2));
}

#[test]
fn screen_readers_can_change_every_part() {
    let fixture = Fixture::new();
    fixture
        .part(AccessibleRole::Switch, "Read text in images")
        .invoke_accessible_default_action();
    let number = fixture.part(AccessibleRole::Spinbox, "Age, days");
    number.invoke_accessible_increment_action();
    number.set_accessible_value("90");
    fixture
        .part(AccessibleRole::RadioButton, "dark")
        .invoke_accessible_default_action();
    let text = fixture.part(AccessibleRole::TextInput, "Program for editing");
    text.set_accessible_value("code.exe");
    fixture
        .part(AccessibleRole::Button, "Compact the history file")
        .invoke_accessible_default_action();
    fixture
        .part(AccessibleRole::Button, "What is never saved, 3 rules")
        .invoke_accessible_default_action();
    assert_eq!(
        fixture.calls(),
        [
            "switch",
            "number 51",
            "number 90",
            "choice 2",
            "text code.exe",
            "button",
            "link"
        ]
    );

    // What was not taken is said. A number goes back, and a text stays to be put right.
    number.set_accessible_value("5000");
    assert!(fixture.notes().contains(&"Takes 20 to 1000.".into()));
    assert_eq!(number.accessible_value().unwrap(), "90");
    text.set_accessible_value("bad");
    assert!(fixture.notes().contains(&"That is not a name.".into()));
    assert_eq!(text.accessible_value().unwrap(), "bad");
    assert_eq!(fixture.calls(), ["text bad"]);

    let entry = fixture.part(AccessibleRole::ListItem, "mstsc.exe");
    entry.invoke_accessible_default_action();
    wait(1);
    let field = fixture.part(AccessibleRole::TextInput, "Apps to leave out");
    field.set_accessible_value("bad");
    assert_eq!(field.accessible_value().unwrap(), "bad");
    field.set_accessible_value("putty.exe");
    assert_eq!(
        fixture.calls(),
        [
            "change 1 mstsc.exe to bad",
            "change 1 mstsc.exe to putty.exe"
        ]
    );
    assert!(!fixture.is_writing());

    // One step from no limit would be the strictest one.
    fixture.sheet.set_no_limit("no limit".into());
    fixture.sheet.set_number(0);
    wait(1);
    number.invoke_accessible_increment_action();
    number.invoke_accessible_decrement_action();
    assert_eq!(fixture.calls(), [""; 0]);
}

#[test]
fn description_never_covers_the_pointer() {
    let window = Anywhere::placed();
    let texts = helps();
    let long = "A sentence that says what it does and what it costs, in twice as many words. ";
    let long = help("A label that is twice as long", &long.repeat(2), COST);

    let mut shown = 0;
    for (width, height) in [(480.0, 260.0), (720.0, 440.0)] {
        window.resize(width, height);
        for text in [&texts[1], &long] {
            window.0.set_help(text.clone());
            for (wide, high) in [(60.0, 28.0), (width - 16.0, 28.0), (200.0, height - 120.0)] {
                for (across, down) in [
                    (0, 0),
                    (1, 0),
                    (2, 0),
                    (0, 1),
                    (1, 1),
                    (2, 1),
                    (0, 2),
                    (2, 2),
                ] {
                    let control = Area {
                        x: 8.0 + (width - 16.0 - wide) * across as f32 / 2.0,
                        y: 8.0 + (height - 16.0 - high) * down as f32 / 2.0,
                        width: wide,
                        height: high,
                    };
                    window.put(control, high);
                    for step in 0..28 {
                        let position = LogicalPosition::new(
                            width * (step % 7) as f32 / 6.5,
                            height * (step / 7) as f32 / 3.5,
                        );
                        let arrow = Area {
                            x: position.x,
                            y: position.y,
                            width: 12.0,
                            height: 20.0,
                        };
                        let Some(found) = window.describe_from(position) else {
                            // Only a high control leaves no room.
                            assert!(high > 28.0, "no box for {control:?} with {arrow:?}");
                            continue;
                        };
                        shown += 1;
                        let what = format!("{found:?} for {control:?} with {arrow:?}");
                        assert!(!found.meets(arrow), "{what}");
                        assert!(!found.meets(control), "{what}");
                        assert!(found.is_inside(width, height), "{what}");
                    }
                }
            }
        }
    }
    assert!(shown > 1800, "{shown}");
}

#[test]
fn a_control_as_high_as_the_window_is_described_all_the_same() {
    let window = Anywhere::placed();
    window.resize(480.0, 440.0);
    window.0.set_help(helps()[4].clone());
    let head = 28.0;
    for y in [0.0, 100.0] {
        let control = Area {
            x: 8.0,
            y,
            width: 464.0,
            height: 440.0 - y,
        };
        window.put(control, head);
        // Resting on the heading, on an entry and on the last one.
        for down in [10.0, 80.0, 300.0] {
            let position = LogicalPosition::new(60.0, y + down);
            let found = window.describe_from(position).unwrap();
            let heading = Area {
                height: head,
                ..control
            };
            assert!(!found.meets(heading), "{found:?} at {y} from {down}");
            assert!(found.is_inside(480.0, 440.0));
            // Below the heading it lies on the entries.
            assert_eq!(found.y < y, y > 0.0, "{found:?}");
        }
    }
}

#[test]
fn a_long_description_gets_a_wide_box_and_not_a_high_one() {
    let window = Anywhere::placed();
    let control = Area {
        x: 8.0,
        y: 206.0,
        width: 464.0,
        height: 28.0,
    };
    let words = "Ein Satz auf Deutsch, der sagt, was die Einstellung macht. ";
    let size = |width: f32, times: usize| {
        window.resize(width, 440.0);
        window.0.set_help(help("", &words.repeat(times), COST));
        window.put(control, control.height);
        let found = window.describe_from(LogicalPosition::new(60.0, 215.0));
        found.unwrap()
    };
    // As wide as the window, but no wider than a person can read well.
    assert_eq!(size(480.0, 5).width, 464.0);
    assert_eq!(size(720.0, 5).width, 640.0);
    assert!(size(720.0, 5).height < size(480.0, 5).height);
    window.0.set_help(help("", "Short.", ""));
    let short = window.describe_from(LogicalPosition::new(60.0, 215.0));
    assert!(short.unwrap().width < 120.0);
}

#[test]
fn the_description_makes_way_for_the_pointer() {
    let fixture = Fixture::new();
    // Under this box there is nothing else that has a description.
    fixture.tab_to("Between pasted clips");
    fixture.resize(480.0, 600.0);
    wait(1);
    let found = box_in(&fixture.sheet).unwrap();
    fixture.move_to(found.x + 5.0, found.y + 5.0);
    assert!(!fixture.box_is_shown());
    fixture.move_to(found.x + found.width + 5.0, found.y + 5.0);
    assert!(fixture.box_is_shown());
}

#[test]
fn switch_is_changed_by_keyboard() {
    let fixture = Fixture::new();
    fixture.tab_to("Read text in images");
    fixture.press(" ");
    assert!(fixture.sheet.get_on());
    fixture.press(Key::Return);
    assert!(!fixture.sheet.get_on());

    // Holding the key does not flicker, and other keys are left alone.
    fixture.hold(" ");
    fixture.press("x");
    assert_eq!(fixture.calls(), ["switch"; 3]);
    let switch = fixture.find("Read text in images");
    assert_eq!(switch.accessible_checked(), Some(true));
}

#[test]
fn a_click_beside_a_switch_only_takes_the_focus() {
    let fixture = Fixture::new();
    fixture.tab_to("Age");
    fixture.type_text("365");
    let switch = fixture.find("Read text in images");
    let (at, size) = (switch.absolute_position(), switch.size());
    let middle = at.y + size.height / 2.0;
    fixture.click(at.x + size.width / 2.0, middle);
    assert_eq!(fixture.calls(), ["number 365"]);
    assert_eq!(fixture.described(), "Read text in images");
    fixture.click(at.x + 20.0, middle);
    fixture.click(at.x + size.width - 20.0, middle);
    assert_eq!(fixture.calls(), ["switch"; 2]);

    let link = fixture.part(AccessibleRole::Button, "What is never saved, 3 rules");
    let (at, size) = (link.absolute_position(), link.size());
    let middle = at.y + size.height / 2.0;
    fixture.click(at.x + size.width / 2.0, middle);
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.click(at.x + size.width - 20.0, middle);
    assert_eq!(fixture.calls(), ["link"]);
}

#[test]
fn a_click_acts_after_what_was_typed_is_handed_over() {
    i_slint_backend_testing::init_no_event_loop();
    let click = |role, label: &str, right: bool| {
        let fixture = Fixture::on_this_platform();
        fixture.tab_to("Age");
        fixture.type_text("365");
        let part = fixture.part(role, label);
        let (at, size) = (part.absolute_position(), part.size());
        let x = if right { size.width - 20.0 } else { 20.0 };
        fixture.click(at.x + x, at.y + size.height / 2.0);
        fixture.calls()
    };
    let button = click(AccessibleRole::Button, "Compact the history file", false);
    assert_eq!(button, ["number 365", "button"]);
    let link = click(AccessibleRole::Button, "What is never saved, 3 rules", true);
    assert_eq!(link, ["number 365", "link"]);
    let switch = click(AccessibleRole::Switch, "Read text in images", true);
    assert_eq!(switch, ["number 365", "switch"]);
    let option = click(AccessibleRole::RadioButton, "dark", false);
    assert_eq!(option, ["number 365", "choice 2"]);
}

#[test]
fn a_part_shows_what_the_screen_gives_it() {
    let fixture = Fixture::new();
    fixture.sheet.set_on(true);
    fixture.sheet.set_number(300);
    fixture.sheet.set_chosen(1);
    fixture.sheet.set_text("gvim".into());
    wait(1);
    assert_eq!(
        fixture.find("Read text in images").accessible_checked(),
        Some(true)
    );
    assert_eq!(fixture.age(), "300");
    assert_eq!(fixture.find("light").accessible_checked(), Some(true));
    let text = fixture.find("Program for editing");
    assert_eq!(text.accessible_value().unwrap(), "gvim");
    assert_eq!(fixture.calls(), [""; 0]);
}

#[test]
fn a_locked_part_can_be_seen_but_not_changed() {
    let fixture = Fixture::new();
    fixture.sheet.set_separator(3);
    fixture.sheet.set_locked(true);
    fixture.sheet.set_held("This is always on.".into());
    fixture.resize(480.0, 950.0);
    let parts = [
        (AccessibleRole::Switch, "Read text in images"),
        (AccessibleRole::Spinbox, "Age, days"),
        (AccessibleRole::RadioGroup, "Light or dark"),
        (AccessibleRole::RadioButton, "dark"),
        (AccessibleRole::TextInput, "Program for editing"),
        (AccessibleRole::List, "Apps to leave out"),
        (AccessibleRole::ListItem, "mstsc.exe"),
        (AccessibleRole::Button, "Compact the history file"),
        (AccessibleRole::Button, "What is never saved, 3 rules"),
    ];
    for (role, label) in parts {
        let part = fixture.part(role, label);
        assert_eq!(part.accessible_enabled(), Some(false), "{label}");
        let (at, size) = (part.absolute_position(), part.size());
        for x in [20.0, size.width - 20.0] {
            fixture.click(at.x + x, at.y + size.height.min(28.0) / 2.0);
            fixture.press("7");
            for key in [
                Key::Return,
                Key::Space,
                Key::UpArrow,
                Key::RightArrow,
                Key::Delete,
                Key::Backspace,
            ] {
                fixture.press(key);
            }
            assert_eq!(fixture.age(), "50", "{label}");
        }
        part.invoke_accessible_default_action();
        part.invoke_accessible_increment_action();
        part.invoke_accessible_decrement_action();
        part.set_accessible_value("70");
        fixture.press(Key::Tab);
        assert_eq!(fixture.calls(), [""; 0], "{label}");
    }
    assert_eq!(fixture.age(), "50");
    // Every part says why, the table and its line too.
    assert_eq!(
        ElementHandle::find_by_element_type_name(&fixture.sheet, "Sentence").count(),
        helps().len()
    );

    // The description comes as ever.
    fixture.tab_to("Images");
    assert!(fixture.box_is_shown());
    fixture.point_at(&fixture.find("Read text in images"));
    wait(500);
    assert_eq!(fixture.described(), "Read text in images");
    assert!(fixture.box_is_shown());
}

#[test]
fn number_is_changed_by_keyboard() {
    let fixture = Fixture::new();
    fixture.tab_to("Age");
    fixture.type_text("365");
    // The 3 of 365 would throw away all but the last three days.
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["number 365"]);

    fixture.press(Key::UpArrow);
    fixture.press(Key::UpArrow);
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), ["number 367"]);
    assert_eq!(fixture.age(), "367");

    // A key that is held runs, but nothing is handed over before it is let go and Enter pressed.
    fixture.press(Key::Backtab);
    fixture.hold(Key::DownArrow);
    assert_eq!(fixture.age(), "363");
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["number 363"]);
}

#[test]
fn number_stays_within_its_limits() {
    let fixture = Fixture::new();
    let limits = || fixture.notes().contains(&"Takes 20 to 1000.".into());
    fixture.tab_to("Age");
    fixture.type_text("5");
    // It may become 500.
    assert!(!limits());
    fixture.press(Key::Return);
    assert!(limits());
    assert_eq!(fixture.age(), "5");
    fixture.type_text("000");
    assert!(limits());
    fixture.press(Key::Tab);
    assert_eq!(fixture.age(), "50");
    assert!(limits());
    assert_eq!(fixture.calls(), [""; 0]);
    // It was said, and there is nothing wrong any more.
    fixture.press(Key::Tab);
    assert!(!limits());

    fixture.tab_to("Age");
    fixture.type_text("999");
    fixture.press(Key::UpArrow);
    fixture.press(Key::UpArrow);
    assert_eq!(fixture.age(), "1000");
    fixture.type_text("-.a");
    assert_eq!(fixture.age(), "1000");

    // No limit is not on offer here.
    fixture.type_text("\u{8}\u{8}\u{8}\u{8}");
    fixture.press(Key::Return);
    assert_eq!(fixture.age(), "");
    assert!(limits());
    assert_eq!(fixture.calls(), [""; 0]);
}

#[test]
fn the_largest_number_is_exact() {
    let fixture = Fixture::new();
    let limits = || fixture.notes().contains(&"Takes 20 to 1000.".into());
    fixture.sheet.set_maximum(10_000_000);
    fixture.tab_to("Age");
    for (typed, value) in [("9999999", 9_999_999), ("10000000", 10_000_000)] {
        fixture.select_all();
        fixture.type_text(typed);
        assert!(!limits());
        fixture.press(Key::Return);
        assert_eq!(fixture.calls(), [format!("number {value}")]);
        assert_eq!(fixture.sheet.get_number(), value);
    }
    fixture.select_all();
    fixture.type_text("10000001");
    assert!(limits());

    // A wrong line in the settings file can lead to this one. Nobody typed it.
    let fixture = Fixture::on_this_platform();
    fixture.sheet.set_maximum(i32::MAX);
    fixture.sheet.set_number(i32::MAX);
    wait(1);
    assert_eq!(fixture.age(), "2147483647");
    assert_eq!(fixture.notes(), [""; 0]);
    fixture.tab_to("Age");
    fixture.press(Key::Tab);
    assert_eq!(fixture.notes(), [""; 0]);
    assert_eq!(fixture.calls(), [""; 0]);
}

#[test]
fn number_can_have_no_limit() {
    let fixture = Fixture::new();
    fixture.sheet.set_no_limit("no limit".into());
    fixture.tab_to("Age");
    fixture.press(Key::Backspace);
    fixture.press(Key::Backspace);
    assert_eq!(fixture.age(), "no limit");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["number 0"]);

    fixture.press(Key::UpArrow);
    fixture.press(Key::DownArrow);
    fixture.press(Key::Return);
    fixture.type_text("0");
    fixture.press(Key::Return);
    assert_eq!(fixture.age(), "no limit");
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.type_text("30");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["number 30"]);
}

#[test]
fn a_change_from_elsewhere_leaves_a_draft_alone() {
    let fixture = Fixture::new();
    fixture.sheet.set_maximum(10_000);
    fixture.tab_to("Age");
    fixture.type_text("365");
    fixture.sheet.set_number(60);
    wait(1);
    assert_eq!(fixture.age(), "365");
    fixture.type_text("0");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["number 3650"]);

    // Without one, the field follows.
    fixture.sheet.set_number(70);
    wait(1);
    assert_eq!(fixture.age(), "70");
}

/// The settings and the other screens stay when the person changes to another window. Only the list
/// of clips closes then.
#[test]
fn another_window_leaves_a_draft_as_it_is() {
    let fixture = Fixture::new();
    fixture.tab_to("Age");
    fixture.type_text("20");
    fixture.send(WindowEvent::WindowActiveChanged(false));
    assert_eq!(fixture.calls(), [""; 0]);
    assert_eq!(fixture.age(), "20");
    fixture.send(WindowEvent::WindowActiveChanged(true));
    fixture.type_text("0");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["number 200"]);
}

#[test]
fn choice_is_changed_by_keyboard() {
    let fixture = Fixture::new();
    let long = names(&[
        "always what the system is set to",
        "always light, whatever happens",
        "always dark, whatever happens",
    ]);
    fixture.tab_to("Light or dark");
    for options in [names(&["system", "light", "dark"]), long] {
        fixture.sheet.set_options(options);
        fixture.press(Key::RightArrow);
        fixture.press(Key::RightArrow);
        // There is nothing after the last one or before the first.
        fixture.press(Key::RightArrow);
        assert_eq!(fixture.sheet.get_chosen(), 2);
        fixture.press(Key::LeftArrow);
        fixture.press(Key::LeftArrow);
        fixture.press(Key::LeftArrow);
        assert_eq!(
            fixture.calls(),
            ["choice 1", "choice 2", "choice 1", "choice 0"]
        );

        // Holding the key goes one step, and up and down change nothing.
        fixture.hold(Key::RightArrow);
        assert_eq!(fixture.calls(), ["choice 1"]);
        fixture.press(Key::UpArrow);
        fixture.press(Key::DownArrow);
        assert_eq!(fixture.calls(), [""; 0]);
        fixture.press(Key::LeftArrow);
        fixture.calls();
    }

    let label = fixture.find("Light or dark").absolute_position();
    let first = fixture
        .find("always what the system is set to")
        .absolute_position();
    let last = fixture
        .find("always dark, whatever happens")
        .absolute_position();
    assert!(first.y < last.y);
    assert!(first.x > label.x + 8.0, "not set in");
}

#[test]
fn a_text_of_their_own_belongs_to_the_last_option() {
    let fixture = Fixture::new();
    fixture.tab_to("Between pasted clips");
    for _ in 0..3 {
        fixture.press(Key::RightArrow);
    }
    assert_eq!(
        fixture.calls(),
        ["separator 1", "separator 2", "separator 3"]
    );
    fixture.press(Key::Tab);
    assert_eq!(fixture.described(), "Own text");
    fixture.type_text(" / ");
    // The click takes the field away, but not before the text is handed over.
    let comma = fixture.find("comma");
    let (at, size) = (comma.absolute_position(), comma.size());
    fixture.click(at.x + size.width / 2.0, at.y + size.height / 2.0);
    assert_eq!(fixture.calls(), ["own  / ", "separator 2"]);
    let mut field = ElementHandle::find_by_accessible_label(&fixture.sheet, "Own text");
    assert!(field.next().is_none());
}

#[test]
fn the_wheel_changes_nothing() {
    let fixture = Fixture::new();
    fixture.tab_to("Age");
    for label in ["Age, days", "dark", "Program for editing", "mstsc.exe"] {
        let part = fixture.find(label);
        part.scroll(0.0, 40.0);
        part.scroll(0.0, -40.0);
        wait(1);
    }
    assert_eq!(fixture.age(), "50");
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), [""; 0]);
}

#[test]
fn text_is_changed_by_keyboard() {
    let fixture = Fixture::new();
    let value = || fixture.find("Program for editing").accessible_value();
    fixture.tab_to("Program for editing");
    fixture.go_to_end();
    fixture.type_text(" -n");
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["text winword.exe -n", "accepted"]);

    fixture.type_text("x");
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), ["text winword.exe -nx"]);
    assert_eq!(value().unwrap(), "winword.exe -nx");
}

#[test]
fn text_that_is_refused_stays_until_it_is_changed() {
    let fixture = Fixture::new();
    let value = || {
        fixture
            .find("Program for editing")
            .accessible_value()
            .unwrap()
    };
    let refused = || fixture.notes().contains(&"That is not a name.".into());
    fixture.sheet.set_text("".into());
    fixture.tab_to("Program for editing");
    fixture.type_text("bad");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["text bad"]);
    assert_eq!(value(), "bad");
    assert!(refused());
    fixture.type_text("ly");
    assert!(!refused());
    fixture.press(Key::Backspace);
    fixture.press(Key::Backspace);

    // Leaving with Tab or a click is no other than Enter, and what was typed can still be put right.
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), ["text bad"]);
    for _ in 0..3 {
        assert_eq!(value(), "bad");
        assert!(refused());
        fixture.press(Key::Tab);
    }
    // It is asked for once, and not with every move of the focus.
    assert_eq!(fixture.calls(), [""; 0]);
    // Another sentence is about another text.
    fixture.sheet.set_refusal("Something else.".into());
    wait(1);
    assert!(refused());

    fixture.tab_to("Program for editing");
    assert!(refused());
    fixture.go_to_end();
    fixture.type_text("ly");
    assert!(!refused());
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), ["text badly"]);
    assert_eq!(value(), "badly");

    // Esc brings the old text back.
    fixture.press(Key::Backtab);
    fixture.type_text("bad");
    fixture.press(Key::Tab);
    fixture.press(Key::Backtab);
    fixture.press(Key::Escape);
    fixture.press(Key::Escape);
    assert_eq!(value(), "badly");
    assert!(!fixture.notes().contains(&"Something else.".into()));
    assert_eq!(fixture.calls(), ["text bad"]);
}

#[test]
fn enter_offers_an_empty_text_too() {
    let fixture = Fixture::new();
    fixture.sheet.set_takes_nothing(false);
    fixture.sheet.set_text("".into());
    fixture.sheet.set_refusal("A name is missing.".into());
    fixture.tab_to("Program for editing");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["text "]);
    assert_eq!(fixture.notes(), ["A name is missing."]);
    // Where nothing is a good answer, Enter goes on.
    fixture.sheet.set_takes_nothing(true);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["text ", "accepted"]);
    assert_eq!(fixture.notes(), [""; 0]);
    // Only passing through asks for nothing.
    fixture.press(Key::Tab);
    fixture.press(Key::Backtab);
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), [""; 0]);
}

#[test]
fn an_old_text_can_be_there_to_be_typed_over() {
    i_slint_backend_testing::init_no_event_loop();
    let opened = |preselected| {
        let fixture = Fixture::on_this_platform();
        fixture.sheet.set_preselected(preselected);
        fixture.sheet.invoke_focus_text();
        wait(1);
        fixture
    };
    let value = |fixture: &Fixture| {
        let line = fixture.find("Program for editing");
        line.accessible_value().unwrap()
    };
    let fixture = opened(false);
    fixture.type_text("x");
    assert_eq!(value(&fixture), "winword.exex");

    let fixture = opened(true);
    fixture.type_text("x");
    assert_eq!(value(&fixture), "x");
    fixture.type_text("y");
    assert_eq!(value(&fixture), "xy");
    // Another window in front for a moment selects nothing.
    fixture.send(WindowEvent::WindowActiveChanged(false));
    fixture.send(WindowEvent::WindowActiveChanged(true));
    fixture.type_text("z");
    assert_eq!(value(&fixture), "xyz");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["text xyz", "accepted"]);

    // A click into a text that is already open only moves the caret.
    let fixture = opened(true);
    let line = area_of(&fixture.find("Program for editing"));
    fixture.click(line.x + line.width - 20.0, line.y + 14.0);
    fixture.type_text("x");
    assert_eq!(value(&fixture), "winword.exex");
}

/// A window with two pages, for which a person has had time.
struct Pages(Paged, Rc<RefCell<Vec<String>>>);

impl Pages {
    fn new() -> Self {
        let pages = Paged::new().unwrap();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = calls.clone();
        pages.on_did(move |what| log.borrow_mut().push(what.into()));
        pages.show().unwrap();
        send(&pages, WindowEvent::WindowActiveChanged(true));
        let pages = Self(pages, calls);
        // Even the first page is new to whoever opened it with a double click.
        pages.click(14.0);
        assert_eq!(pages.calls(), [""; 0]);
        wait(500);
        pages
    }

    /// The second page, which has been read.
    fn second() -> Self {
        let pages = Self::new();
        pages.click(14.0);
        wait(500);
        assert_eq!(pages.calls(), ["open"]);
        pages
    }

    fn pointer(&self, y: f32, down: bool) {
        let position = LogicalPosition::new(20.0, y);
        let button = PointerEventButton::Left;
        send(&self.0, WindowEvent::PointerMoved { position });
        send(
            &self.0,
            if down {
                WindowEvent::PointerPressed { position, button }
            } else {
                WindowEvent::PointerReleased { position, button }
            },
        );
    }

    fn click(&self, y: f32) {
        self.pointer(y, true);
        self.pointer(y, false);
    }

    fn calls(&self) -> Vec<String> {
        self.1.take()
    }
}

#[test]
fn a_second_click_confirms_nothing_on_a_new_page() {
    i_slint_backend_testing::init_no_event_loop();
    let pages = Pages::new();
    pages.click(14.0);
    for _ in 0..4 {
        wait(100);
        pages.click(14.0);
    }
    assert_eq!(pages.calls(), ["open"]);
    wait(100);
    pages.click(14.0);
    pages.click(42.0);
    assert_eq!(pages.calls(), ["confirm", "row"]);

    let pages = Pages::new();
    for _ in 0..5 {
        press(&pages.0, Key::Return);
        press(&pages.0, " ");
        wait(80);
    }
    assert_eq!(pages.calls(), ["open"]);
    wait(200);
    press(&pages.0, Key::Return);
    press(&pages.0, " ");
    assert_eq!(pages.calls(), ["row"; 2]);
}

#[test]
fn a_new_question_has_to_be_read_too() {
    i_slint_backend_testing::init_no_event_loop();
    type Change = fn(&Paged);
    let changes: [Change; 2] = [
        |pages| pages.set_question("All 300 clips?".into()),
        |pages| pages.invoke_restart(),
    ];
    for change in changes {
        let pages = Pages::second();
        change(&pages.0);
        // The pause begins with the next turn of the event loop.
        wait(1);
        wait(400);
        pages.click(14.0);
        press(&pages.0, Key::Return);
        assert_eq!(pages.calls(), [""; 0]);
        wait(100);
        pages.click(14.0);
        press(&pages.0, Key::Return);
        assert_eq!(pages.calls(), ["confirm"; 2]);

        // Once more before the first pause is over makes it longer.
        change(&pages.0);
        wait(1);
        wait(300);
        pages.0.invoke_restart();
        wait(300);
        press(&pages.0, Key::Return);
        assert_eq!(pages.calls(), [""; 0]);

        // The pointer went down on the old question, however long ago that was.
        for (y, call) in [(14.0, "confirm"), (42.0, "row")] {
            for later in [10, 700] {
                let pages = Pages::second();
                pages.pointer(y, true);
                change(&pages.0);
                wait(1);
                wait(later);
                pages.pointer(y, false);
                wait(600);
                assert_eq!(pages.calls(), [""; 0], "{call} after {later}");
                pages.click(y);
                assert_eq!(pages.calls(), [call]);
            }
        }
    }
}

#[test]
fn a_key_that_is_held_confirms_nothing_on_a_new_page() {
    i_slint_backend_testing::init_no_event_loop();
    for key in [Key::Return, Key::Space] {
        let pages = Pages::new();
        let text: SharedString = key.into();
        send(&pages.0, WindowEvent::KeyPressed { text: text.clone() });
        for _ in 0..40 {
            wait(30);
            send(
                &pages.0,
                WindowEvent::KeyPressRepeated { text: text.clone() },
            );
        }
        send(&pages.0, WindowEvent::KeyReleased { text });
        assert_eq!(pages.calls(), ["open"]);
        press(&pages.0, key);
        assert_eq!(pages.calls(), ["row"]);
    }
}

#[test]
fn a_new_page_stops_nothing_but_a_confirmation() {
    i_slint_backend_testing::init_no_event_loop();
    let pages = Pages::second();
    pages.0.invoke_restart();
    for key in [Key::DownArrow, Key::Escape, Key::Delete] {
        press(&pages.0, key);
    }
    assert_eq!(pages.calls(), ["key"; 3]);
    let find = |label: &str| {
        let mut found = ElementHandle::find_by_accessible_label(&pages.0, label);
        found.next().unwrap()
    };
    // A screen reader reads first and has a way of its own to act.
    find("Confirm").invoke_accessible_default_action();
    assert_eq!(pages.calls(), ["confirm"]);
    let position = LogicalPosition::new(20.0, 100.0);
    let (delta_x, delta_y) = (0.0, -30.0);
    send(
        &pages.0,
        WindowEvent::PointerScrolled {
            position,
            delta_x,
            delta_y,
        },
    );
    assert_eq!(pages.0.get_scrolled(), -30.0);

    // Tab gets to the field at once and nowhere in between. A blank in a text is no confirmation, but
    // Enter is one there too.
    press(&pages.0, Key::Tab);
    for letter in ["a", " ", "b"] {
        press(&pages.0, letter);
    }
    press(&pages.0, Key::Return);
    assert_eq!(find("Name").accessible_value().unwrap(), "a b");
    assert_eq!(pages.calls(), [""; 0]);
    wait(500);
    press(&pages.0, Key::Return);
    assert_eq!(pages.calls(), ["accepted"]);
    assert_eq!(pages.0.get_name(), "a b");
}

#[test]
fn a_page_without_a_question_lets_the_keys_go_on() {
    i_slint_backend_testing::init_no_event_loop();
    let enter_after = |key: SharedString, keys_go_on: bool| {
        let pages = Pages::second();
        pages.0.set_keys_go_on(keys_go_on);
        pages.0.invoke_restart();
        press(&pages.0, Key::Return);
        assert_eq!(pages.calls(), [""; 0]);
        press(&pages.0, key);
        pages.calls();
        press(&pages.0, Key::Return);
        let calls = pages.calls();

        // Clicks wait all the same, and so does Enter after the next change.
        pages.click(14.0);
        pages.0.invoke_restart();
        press(&pages.0, Key::Return);
        assert_eq!(pages.calls(), [""; 0]);
        calls
    };
    let moves = [Key::UpArrow, Key::RightArrow, Key::Home, Key::End];
    let typed = ["a", "7", "\u{5e9}"].map(SharedString::from);
    for key in typed.into_iter().chain(moves.map(SharedString::from)) {
        assert_eq!(enter_after(key.clone(), true), ["row"], "{key:?}");
        assert_eq!(enter_after(key.clone(), false), [""; 0], "{key:?}");
    }
    let others = [Key::Space, Key::Tab, Key::Escape, Key::Delete, Key::Shift];
    for key in others {
        assert_eq!(enter_after(key.into(), true), [""; 0], "{key:?}");
    }
}

/// Slint holds a press on a page that can be dragged back for 100 ms. By then the page may be another.
#[test]
fn a_press_that_was_held_back_answers_no_new_question() {
    i_slint_backend_testing::init_no_event_loop();
    for (y, call) in [(14.0, "confirm"), (42.0, "row")] {
        for (before, after) in [(30, 30), (30, 200), (30, 700), (90, 30), (150, 30)] {
            let pages = Pages::second();
            pages.0.set_drags(true);
            pages.pointer(y, true);
            wait(before);
            pages.0.set_question("All 300 clips?".into());
            for _ in 0..after / 10 {
                wait(10);
            }
            pages.pointer(y, false);
            wait(600);
            assert_eq!(pages.calls(), [""; 0], "{call}, {before} and {after} ms");
            pages.click(y);
            wait(5);
            assert_eq!(pages.calls(), [call], "{before} and {after} ms");
        }
    }
}

#[test]
fn an_emptied_entry_says_how_to_remove_it() {
    let fixture = Fixture::new();
    // Something else on the page was refused before, and the screen has one sentence for all.
    fixture.sheet.set_refusal("That is no number.".into());
    fixture
        .sheet
        .set_emptied("Press Delete to remove it.".into());
    let empty = || {
        fixture.press(Key::Return);
        fixture.select_all();
        fixture.press(Key::Backspace);
        fixture.press(Key::Return);
    };
    fixture.go_to_entry(Some(0));
    empty();
    assert_eq!(fixture.notes(), ["Press Delete to remove it."]);
    // The screen never gets it. It might take an empty entry for one to be dropped.
    assert_eq!(fixture.calls(), [""; 0]);

    // Another text is refused for a reason of its own.
    fixture.type_text("bad");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["change 0 KeePassXC.exe to bad"]);
    assert_eq!(fixture.notes(), ["That is no number."]);
    fixture.press(Key::Escape);

    // A screen without the sentence shows what it showed before.
    fixture.sheet.set_emptied("".into());
    empty();
    assert_eq!(fixture.notes(), ["That is no number."]);
    assert_eq!(fixture.entries(), ["KeePassXC.exe", "mstsc.exe"]);
}

#[test]
fn enter_with_another_key_confirms_nothing_on_a_new_page_either() {
    i_slint_backend_testing::init_no_event_loop();
    // A text field takes Enter whatever is held with it.
    for held in [Key::Control, Key::Shift, Key::Alt, Key::Meta] {
        let pages = Pages::second();
        press(&pages.0, Key::Tab);
        press(&pages.0, "a");
        pages.0.invoke_restart();
        let enter = || {
            let text: SharedString = held.into();
            send(&pages.0, WindowEvent::KeyPressed { text: text.clone() });
            press(&pages.0, Key::Return);
            send(&pages.0, WindowEvent::KeyReleased { text });
        };
        enter();
        assert_eq!(pages.calls(), [""; 0], "{:?}", char::from(held));
        wait(500);
        enter();
        assert_eq!(pages.calls(), ["accepted"], "{:?}", char::from(held));
    }
}

#[test]
fn a_refused_text_does_not_go_over_to_another_thing() {
    let fixture = Fixture::new();
    let value = || {
        let line = fixture.find("Program for editing");
        line.accessible_value().unwrap()
    };
    fixture.tab_to("Program for editing");
    fixture.type_text("bad");
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), ["text bad"]);
    // Another value of the same thing leaves it alone.
    fixture.sheet.set_text("second.exe".into());
    wait(1);
    assert_eq!(value(), "bad");
    // The screen shows the next thing in the same line.
    fixture.sheet.set_subject("second".into());
    wait(1);
    assert_eq!(value(), "second.exe");
    assert_eq!(fixture.notes(), [""; 0]);
    fixture.press(Key::Backtab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["accepted"]);
}

#[test]
fn a_locked_list_without_entries_shows_the_focus() {
    let (fixture, screen) = Fixture::drawn(480, 600);
    while fixture.entries.row_count() > 0 {
        fixture.entries.remove(0);
    }
    let accent = rgb(fixture.sheet.global::<Theme>().get_accent());
    let ring = || {
        let list = area_of(&fixture.part(AccessibleRole::List, "Apps to leave out"));
        let picture = draw(&screen);
        let rows = list.y as usize..(list.y + list.height) as usize;
        let rows = rows.flat_map(|y| &picture[y * 480..(y + 1) * 480]);
        rows.filter(|pixel| **pixel == accent).count() > 100
    };
    fixture.sheet.set_locked(true);
    wait(1);
    assert!(!ring());
    fixture.tab_to("Apps to leave out");
    // The box goes, and the focus stays.
    fixture.press(Key::Escape);
    assert_eq!(fixture.described(), "Apps to leave out");
    assert!(ring());
}

#[test]
fn a_key_with_another_one_acts_on_nothing() {
    let fixture = Fixture::new();
    for (label, call) in [
        ("Read text in images", "switch"),
        ("Compact the history file", "button"),
        ("What is never saved", "link"),
        ("Apps to leave out", ""),
    ] {
        fixture.tab_to(label);
        for held in [Key::Control, Key::Shift, Key::Alt, Key::Meta] {
            for key in [Key::Space, Key::Return] {
                fixture.with(held, key);
                assert_eq!(fixture.calls(), [""; 0], "{label}");
                assert!(!fixture.is_writing(), "{label}");
            }
        }
        fixture.press(Key::Return);
        if call.is_empty() {
            assert!(fixture.is_writing());
            fixture.press(Key::Escape);
        } else {
            assert_eq!(fixture.calls(), [call]);
        }
    }
}

#[test]
fn a_refused_entry_stays_until_it_is_changed() {
    let fixture = Fixture::new();
    for (entry, label, call) in [
        (None, "Add an app", "add bad"),
        (Some(1), "Apps to leave out", "change 1 mstsc.exe to bad"),
    ] {
        fixture.go_to_entry(entry);
        fixture.press(Key::Return);
        fixture.select_all();
        fixture.type_text("bad");
        let field = || {
            let field = fixture.part(AccessibleRole::TextInput, label);
            field.accessible_value().unwrap()
        };
        // It is asked for once, and stays however far the focus goes.
        for _ in 0..3 {
            fixture.press(Key::Tab);
            assert_eq!(field(), "bad", "{label}");
            assert_eq!(fixture.notes(), ["That is not a name."], "{label}");
        }
        assert_eq!(fixture.calls(), [call]);
        // A number that was typed in the meantime is handed over on the way back.
        fixture.tab_to("Age");
        fixture.select_all();
        fixture.type_text("60");
        fixture.tab_to("Apps to leave out");
        assert_eq!(fixture.calls(), ["number 60"]);
        assert_eq!(fixture.notes(), ["That is not a name."], "{label}");
        fixture.sheet.set_number(50);
        // It can be put right, or given up.
        fixture.go_to_end();
        fixture.type_text("ly");
        assert_eq!(field(), "badly");
        assert_eq!(fixture.notes(), [""; 0]);
        // The box that came with Tab goes first.
        fixture.press(Key::Escape);
        fixture.press(Key::Escape);
        assert!(!fixture.is_writing(), "{label}");
        fixture.press(Key::Tab);
        assert_eq!(fixture.calls(), [""; 0]);
    }

    // The keys get to it as well when the screen gives the focus to the list or its heading is clicked.
    fixture.go_to_entry(Some(1));
    fixture.press(Key::Return);
    fixture.select_all();
    fixture.type_text("bad");
    fixture.press(Key::Tab);
    let list = area_of(&fixture.part(AccessibleRole::List, "Apps to leave out"));
    fixture.click(list.x + 20.0, list.y + 14.0);
    fixture.go_to_end();
    fixture.type_text("2");
    fixture.press(Key::Return);
    assert_eq!(
        fixture.calls(),
        ["change 1 mstsc.exe to bad", "change 1 mstsc.exe to bad2"]
    );
    assert!(!fixture.is_writing());

    // There is one line to write in. Whoever goes on to another entry gives this one up.
    fixture.press(Key::Return);
    fixture.select_all();
    fixture.type_text("bad");
    fixture.press(Key::Tab);
    fixture.calls();
    let entry = area_of(&fixture.find("KeePassXC.exe"));
    fixture.click(entry.x + 20.0, entry.y + 10.0);
    let field = fixture.part(AccessibleRole::TextInput, "Apps to leave out");
    assert_eq!(field.accessible_value().unwrap(), "KeePassXC.exe");
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), [""; 0]);

    // Removing another one gives it up as well, and nothing is written into the wrong entry.
    fixture.go_to_entry(Some(1));
    fixture.press(Key::Return);
    fixture.select_all();
    fixture.type_text("bad");
    fixture.press(Key::Tab);
    fixture.calls();
    fixture.point_at(&fixture.find("KeePassXC.exe"));
    let remove = area_of(&fixture.find("Remove"));
    fixture.click(remove.x + 10.0, remove.y + 10.0);
    assert_eq!(fixture.calls(), ["remove 0 KeePassXC.exe"]);
    assert!(!fixture.is_writing());
    assert_eq!(fixture.entries(), ["bad2"]);
}

#[test]
fn a_notice_that_opens_again_has_no_ring_without_the_focus() {
    let drawn = Drawn::new(ColorScheme::Light);
    let ring = rgb(drawn.samples.global::<Theme>().get_accent());
    let has_ring = || drawn.colour(&drawn.part("Sync is off."), 0.0, 14.0) == ring;
    for _ in 0..4 {
        drawn.press(Key::Tab);
    }
    assert!(has_ring());
    for opens in [false, true] {
        drawn.samples.set_opens(opens);
        let_act();
        assert!(!has_ring(), "{opens}");
    }
    drawn.press(Key::Return);
    assert_eq!(drawn.calls.take(), [""; 0]);
}

#[test]
fn the_line_below_a_field_can_be_seen_under_the_pointer() {
    let (fixture, screen) = Fixture::drawn(480, 440);
    let theme = fixture.sheet.global::<Theme>();
    for scheme in [ColorScheme::Light, ColorScheme::Dark] {
        theme.set_wanted(scheme);
        let number = fixture.part(AccessibleRole::Spinbox, "Age, days");
        let fields = number
            .query_descendants()
            .match_inherits("Field")
            .find_all();
        let entry = area_of(&fixture.find("KeePassXC.exe"));
        // The line of a field is its last row, and that of an entry stands five above its end.
        let field = area_of(&fields[0]);
        for (x, y) in [
            (field.x + 4.0, field.y + field.height - 1.0),
            (entry.x + 100.0, entry.y + entry.height - 5.0),
        ] {
            let colour = |y: f32| draw(&screen)[y as usize * 480 + x as usize];
            fixture.move_to(200.0, 435.0);
            assert_eq!(colour(y), rgb(theme.get_mark()));
            fixture.move_to(x, y - 5.0);
            let (line, ground) = (colour(y), colour(y - 3.0));
            assert_eq!(ground, rgb(theme.get_hover()));
            let ratio = contrast(line, ground);
            assert!(ratio >= 3.0, "{ratio} in {scheme:?}");
        }
    }
}

#[test]
fn a_page_that_stays_costs_nothing() {
    i_slint_backend_testing::init_no_event_loop();
    let pages = Pages::second();
    // Away from everything that has a description.
    let position = LogicalPosition::new(20.0, 180.0);
    send(&pages.0, WindowEvent::PointerMoved { position });
    pages.0.invoke_restart();
    wait(1);
    assert!(slint::platform::duration_until_next_timer_update().is_some());
    wait(500);
    wait(1);
    assert_eq!(slint::platform::duration_until_next_timer_update(), None);
}

#[test]
fn a_screen_at_rest_runs_no_timer() {
    let fixture = Fixture::new();
    let due = || {
        wait(3000);
        wait(1);
        slint::platform::duration_until_next_timer_update()
    };
    assert_eq!(due(), None);
    // A list that was changed and a control that was used come to rest as well.
    fixture.go_to_entry(Some(1));
    fixture.press(Key::Return);
    fixture.press(Key::Return);
    fixture.press(Key::Delete);
    fixture.tab_to("Compact the history file");
    fixture.press(Key::Return);
    assert_eq!(due(), None);
}

/// Slint does it by itself, but not on a Mac. There it only moves the focus, as it is done here.
#[test]
fn tab_selects_the_old_text_on_every_system() {
    let fixture = Fixture::new();
    fixture.sheet.global::<Describe>().set_tab_down(true);
    fixture.sheet.invoke_focus_text();
    wait(1);
    fixture.type_text("x");
    let line = fixture.find("Program for editing");
    assert_eq!(line.accessible_value().unwrap(), "x");
}

#[test]
fn a_text_is_corrected_with_the_keys_of_the_system() {
    let fixture = Fixture::new();
    let value = || {
        let line = fixture.find("Program for editing");
        line.accessible_value().unwrap()
    };
    fixture.sheet.set_text("one two three".into());
    wait(1);
    fixture.sheet.invoke_focus_text();
    // By words, which a Mac does with Option.
    let word = if IS_MAC { Key::Alt } else { Key::Control };
    fixture.with(word, Key::LeftArrow);
    fixture.type_text("x");
    assert_eq!(value(), "one two xthree");
    fixture.with(word, Key::Backspace);
    fixture.with(word, Key::Backspace);
    assert_eq!(value(), "one three");
    fixture.go_to_start();
    fixture.with(word, Key::Delete);
    fixture.type_text("a");
    assert_eq!(value(), "a three");
    fixture.go_to_end();
    fixture.type_text("b");
    assert_eq!(value(), "a threeb");
    if IS_MAC {
        fixture.with(Key::Control, Key::Backspace);
        assert_eq!(value(), "");
    }
    fixture.type_text("c");
    fixture.select_all();
    fixture.type_text("new.exe");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["text new.exe", "accepted"]);
}

#[test]
fn the_caret_stands_behind_an_old_text() {
    let fixture = Fixture::new();
    let line = || fixture.find("Program for editing");
    let value = || line().accessible_value().unwrap();
    // More bytes than letters.
    fixture.sheet.set_text("Gr\u{fc}\u{df}e.exe".into());
    wait(1);
    fixture.sheet.invoke_focus_text();
    fixture.type_text("x");
    assert_eq!(value(), "Gr\u{fc}\u{df}e.exex");
    fixture.press(Key::Escape);
    fixture.type_text("y");
    assert_eq!(value(), "Gr\u{fc}\u{df}e.exey");
    fixture.press(Key::Escape);

    // An entry of a list is no other.
    fixture.go_to_entry(Some(1));
    fixture.press(Key::Return);
    fixture.type_text("2");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["change 1 mstsc.exe to mstsc.exe2"]);

    // A click still says where it goes.
    let fields = line()
        .query_descendants()
        .match_inherits("Field")
        .find_all();
    let field = area_of(&fields[0]);
    fixture.click(field.x + 1.0, field.y + 10.0);
    fixture.type_text("z");
    assert_eq!(value(), "zGr\u{fc}\u{df}e.exe");
}

#[test]
fn a_pattern_stands_in_the_font_for_code() {
    let (fixture, screen) = Fixture::drawn(480, 440);
    let line = area_of(&fixture.find("Program for editing"));
    let drawn = || {
        let picture = draw(&screen);
        picture[line.y as usize * 480..(line.y + line.height) as usize * 480].to_vec()
    };
    for (text, changes) in [("^[0-9]{4}$", true), ("", false)] {
        fixture.sheet.set_text(text.into());
        wait(1);
        // While it is only shown, and while it is written.
        for focused in [false, true] {
            // The caret is as high as its font, also without a letter.
            if focused && text.is_empty() {
                break;
            }
            if focused {
                fixture.sheet.invoke_focus_text();
            }
            fixture.sheet.set_code(false);
            let usual = drawn();
            fixture.sheet.set_code(true);
            assert_eq!(drawn() != usual, changes, "{text:?} {focused}");
        }
        fixture.sheet.invoke_focus_number();
        wait(1);
    }
}

#[test]
fn a_click_on_a_locked_button_leaves_the_focus_alone() {
    let drawn = Drawn::new(ColorScheme::Light);
    drawn.samples.set_locked(true);
    for _ in 0..3 {
        drawn.press(Key::Tab);
    }
    for label in ["Back", "Restore\u{2026}"] {
        drawn.pointer(&drawn.part(label), Some(true));
        drawn.pointer(&drawn.part(label), Some(false));
        drawn.press(Key::Return);
        assert_eq!(drawn.calls.take(), ["word"], "{label}");
    }
    // Tab still gets to it, so that a screen reader can say what it is and why it is locked.
    drawn.press(Key::Backtab);
    drawn.press(Key::Return);
    assert_eq!(drawn.calls.take(), [""; 0]);
}

#[test]
fn a_control_acts_only_on_a_press_of_its_own() {
    i_slint_backend_testing::init_no_event_loop();
    let shifting = || {
        let window = Shifting::new().unwrap();
        let calls = Rc::new(RefCell::new(Vec::<String>::new()));
        let log = calls.clone();
        window.on_did(move |what| log.borrow_mut().push(what.into()));
        window.show().unwrap();
        send(&window, WindowEvent::WindowActiveChanged(true));
        (window, calls)
    };
    let button = PointerEventButton::Left;
    let position = LogicalPosition::new(20.0, 14.0);

    // The button goes while the pointer is down on it, and the link moves up into its place. It has
    // had a click before.
    let (window, calls) = shifting();
    let below = LogicalPosition::new(20.0, 42.0);
    for event in [
        WindowEvent::PointerMoved { position: below },
        WindowEvent::PointerPressed {
            position: below,
            button,
        },
        WindowEvent::PointerReleased {
            position: below,
            button,
        },
    ] {
        send(&window, event);
    }
    assert_eq!(calls.take(), ["work"]);
    send(&window, WindowEvent::PointerMoved { position });
    send(&window, WindowEvent::PointerPressed { position, button });
    window.set_asks(false);
    wait(20);
    send(&window, WindowEvent::PointerReleased { position, button });
    wait(20);
    assert_eq!(calls.take(), [""; 0]);
    // The next click is the link's own.
    send(&window, WindowEvent::PointerPressed { position, button });
    send(&window, WindowEvent::PointerReleased { position, button });
    assert_eq!(calls.take(), ["work"]);

    // The same place, but it stands for something else by now.
    let places = |kind: &str| {
        let (window, _calls) = shifting();
        let found = ElementHandle::find_by_element_type_name(&window, kind);
        found.last().map(|part| area_of(&part).y + 8.0).unwrap()
    };
    for y in ["Button", "Word", "Switch", "Link"].map(places) {
        let (window, calls) = shifting();
        let position = LogicalPosition::new(12.0, y);
        send(&window, WindowEvent::PointerMoved { position });
        send(&window, WindowEvent::PointerPressed { position, button });
        window.set_name("Delete".into());
        send(&window, WindowEvent::PointerReleased { position, button });
        assert_eq!(calls.take(), [""; 0], "at {y}");
        send(&window, WindowEvent::PointerPressed { position, button });
        send(&window, WindowEvent::PointerReleased { position, button });
        assert_eq!(calls.take().len(), 1, "at {y}");
    }

    // An entry too, and above all the word that removes it.
    let fixture = Fixture::on_this_platform();
    let entry = area_of(&fixture.find("KeePassXC.exe"));
    fixture.move_to(entry.x + 20.0, entry.y + 10.0);
    let remove = area_of(&fixture.find("Remove"));
    for x in [entry.x + 20.0, remove.x + 20.0] {
        for anew in [false, true] {
            let position = LogicalPosition::new(x, entry.y + 10.0);
            fixture.entries.set_row_data(0, "one".into());
            fixture.sheet.set_entries(fixture.entries.clone().into());
            fixture.send(WindowEvent::PointerMoved { position });
            fixture.send(WindowEvent::PointerPressed { position, button });
            if anew {
                fixture.sheet.set_entries(names(&["two", "three"]));
            } else {
                fixture.entries.set_row_data(0, "two".into());
            }
            fixture.send(WindowEvent::PointerReleased { position, button });
            assert_eq!(fixture.calls(), [""; 0], "at {x}, {anew}");
            assert!(!fixture.is_writing(), "at {x}, {anew}");
        }
    }
}

#[test]
fn every_text_line_is_as_wide_as_the_others() {
    let fixture = Fixture::new();
    fixture.sheet.set_separator(3);
    wait(1);
    let widths: Vec<_> = ["Program for editing", "Own text"]
        .map(|label| {
            let fields = fixture
                .part(AccessibleRole::TextInput, label)
                .query_descendants()
                .match_inherits("Field")
                .find_all();
            fields[0].size().width
        })
        .to_vec();
    assert!(widths[0] >= 180.0);
    assert_eq!(widths[0], widths[1]);
}

#[test]
fn list_is_changed_by_keyboard() {
    let fixture = Fixture::new();
    fixture.sheet.global::<Keys>().set_is_mac(true);
    fixture.go_to_entry(Some(1));
    fixture.press(Key::Return);
    fixture.go_to_end();
    for _ in 0..4 {
        fixture.press(Key::Backspace);
    }
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["change 1 mstsc.exe to mstsc"]);

    // Several can be added in a row.
    fixture.press(Key::UpArrow);
    fixture.press(Key::UpArrow);
    fixture.press(Key::Return);
    fixture.type_text("a b");
    fixture.press(Key::Return);
    fixture.type_text("c");
    fixture.press(Key::Return);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["add a b", "add c"]);
    assert_eq!(fixture.entries(), ["KeePassXC.exe", "mstsc", "a b", "c"]);

    // The line that adds cannot be removed. The key that a Mac calls delete is Backspace.
    fixture.press(Key::Delete);
    for _ in 0..4 {
        fixture.press(Key::DownArrow);
    }
    fixture.press(Key::Delete);
    assert_eq!(fixture.current(), Some(2));
    fixture.press(Key::UpArrow);
    fixture.press(Key::Backspace);
    assert_eq!(fixture.calls(), ["remove 3 c", "remove 1 mstsc"]);
    assert_eq!(fixture.entries(), ["KeePassXC.exe", "a b"]);

    // There is no way back from it, so nothing but the bare key will do.
    for held in [Key::Control, Key::Shift, Key::Alt] {
        fixture.with(held, Key::Delete);
    }
    fixture.hold("x");
    assert_eq!(fixture.calls(), [""; 0]);

    fixture.press(Key::Tab);
    assert_eq!(fixture.described(), "Compact the history file");
}

#[test]
fn shift_and_tab_leave_an_entry_like_tab() {
    let fixture = Fixture::new();
    for (key, next) in [
        (Key::Backtab, "Program for editing"),
        (Key::Tab, "Compact the history file"),
    ] {
        fixture.go_to_entry(None);
        fixture.press(Key::Return);
        fixture.type_text("k");
        fixture.press(key);
        assert_eq!(fixture.described(), next);
        assert_eq!(fixture.calls(), ["add k"]);
        assert!(!fixture.is_writing());
    }
}

#[test]
fn esc_hands_nothing_over() {
    let fixture = Fixture::new();
    fixture.tab_to("Apps to leave out");
    fixture.press(Key::Escape);
    assert!(!fixture.box_is_shown());
    fixture.press(Key::Return);
    fixture.type_text("k");
    // The text and the line go in one step.
    fixture.press(Key::Escape);
    assert!(!fixture.is_writing());
    assert_eq!(fixture.calls(), [""; 0]);
    assert_eq!(fixture.entries(), ["KeePassXC.exe", "mstsc.exe"]);
    fixture.press(Key::Return);
    assert!(fixture.is_writing());
    fixture.press(Key::Escape);
    assert!(!fixture.is_writing());
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["escaped"]);
}

#[test]
fn list_keeps_an_entry_that_is_refused() {
    let fixture = Fixture::new();
    let refused = || fixture.notes().contains(&"That is not a name.".into());
    fixture.go_to_entry(Some(0));
    fixture.press(Key::Return);
    fixture.select_all();
    fixture.type_text("bad");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["change 0 KeePassXC.exe to bad"]);
    assert!(refused());
    let field = fixture.part(AccessibleRole::TextInput, "Apps to leave out");
    assert_eq!(field.accessible_value().unwrap(), "bad");

    // Emptying an entry does not remove it, because that could switch off a privacy rule.
    for _ in 0..3 {
        fixture.press(Key::Backspace);
    }
    fixture.press(Key::Return);
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), [""; 0]);
    assert_eq!(fixture.entries(), ["KeePassXC.exe", "mstsc.exe"]);
    assert!(refused());
}

#[test]
fn a_list_that_changes_underneath_keeps_its_other_entries() {
    let fixture = Fixture::new();
    fixture.go_to_entry(Some(1));
    fixture.press(Key::Return);
    fixture.go_to_end();
    fixture.type_text("2");
    fixture.entries.insert(0, "first.exe".into());
    wait(1);
    let field = fixture.part(AccessibleRole::TextInput, "Apps to leave out");
    assert_eq!(field.accessible_value().unwrap(), "mstsc.exe2");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["change 1 mstsc.exe to mstsc.exe2"]);
    let all = ["first.exe", "KeePassXC.exe", "mstsc.exe"];
    assert_eq!(fixture.entries(), all);

    // The same without a letter typed before the change.
    fixture.press(Key::Escape);
    fixture.press(Key::Return);
    fixture.entries.remove(0);
    // Even as a new model, which builds every line anew.
    let entries: Vec<_> = fixture.entries.iter().collect();
    fixture
        .sheet
        .set_entries(ModelRc::new(VecModel::from(entries)));
    wait(1);
    assert!(fixture.is_writing());
    fixture.go_to_end();
    fixture.type_text("3");
    fixture.press(Key::Return);
    assert_eq!(
        fixture.calls(),
        ["change 1 KeePassXC.exe to KeePassXC.exe3"]
    );
    assert_eq!(fixture.entries(), ["KeePassXC.exe", "mstsc.exe"]);
}

#[test]
fn handing_over_an_entry_may_move_the_others() {
    let fixture = Fixture::new();
    let click = |label: &str| {
        let at = fixture.find(label).absolute_position();
        fixture.click(at.x + 20.0, at.y + 10.0);
    };
    click("KeePassXC.exe");
    fixture.go_to_end();
    fixture.type_text("2");
    *fixture.intruder.borrow_mut() = Some("first.exe".into());
    // Where it was clicked, another entry stands now.
    click("mstsc.exe");
    assert!(!fixture.is_writing());
    assert_eq!(
        fixture.calls(),
        ["change 0 KeePassXC.exe to KeePassXC.exe2"]
    );
    let all = ["first.exe", "KeePassXC.exe2", "mstsc.exe"];
    assert_eq!(fixture.entries(), all);

    click("KeePassXC.exe2");
    fixture.go_to_end();
    fixture.type_text("3");
    *fixture.intruder.borrow_mut() = Some("second.exe".into());
    fixture.point_at(&fixture.find("mstsc.exe"));
    let remove = fixture.find("Remove").absolute_position();
    fixture.click(remove.x + 10.0, remove.y + 10.0);
    assert_eq!(
        fixture.calls(),
        [
            "change 1 KeePassXC.exe2 to KeePassXC.exe23",
            "remove 2 mstsc.exe"
        ]
    );
    let all = ["second.exe", "first.exe", "KeePassXC.exe23", "mstsc.exe"];
    assert_eq!(fixture.entries(), all);
}

#[test]
fn list_works_with_the_pointer() {
    let fixture = Fixture::new();
    let click = |label: &str| {
        fixture
            .find(label)
            .mock_single_click(PointerEventButton::Left);
        wait(1);
    };
    click("Add an app");
    fixture.type_text("new");
    // Going on to another entry takes what was typed as a new one, not as a change to that entry.
    click("mstsc.exe");
    assert_eq!(fixture.calls(), ["add new"]);
    fixture.go_to_end();
    fixture.type_text("2");
    click("Add an app");
    assert_eq!(fixture.calls(), ["change 1 mstsc.exe to mstsc.exe2"]);
    fixture.type_text("third");
    fixture.press(Key::Return);
    assert_eq!(
        fixture.entries(),
        ["KeePassXC.exe", "mstsc.exe2", "new", "third"]
    );
    assert_eq!(fixture.calls(), ["add third"]);
    fixture.press(Key::Escape);
    assert!(!fixture.is_writing());

    fixture.point_at(&fixture.find("KeePassXC.exe"));
    click("Remove");
    assert_eq!(fixture.calls(), ["remove 0 KeePassXC.exe"]);
}

#[test]
fn button_is_pressed_by_keyboard() {
    let fixture = Fixture::new();
    for (label, call) in [
        ("Compact the history file", "button"),
        ("What is never saved", "link"),
    ] {
        fixture.tab_to(label);
        fixture.press(" ");
        fixture.press(Key::Return);
        fixture.hold(Key::Return);
        assert_eq!(fixture.calls(), [call; 3]);
        assert!(!fixture.box_is_shown());
    }
}

#[test]
fn the_lines_of_a_table_are_set_in() {
    let fixture = Fixture::new();
    let table = fixture.part(AccessibleRole::Groupbox, "Age by kind");
    let line = fixture.part(AccessibleRole::Spinbox, "Images, days");
    let (at, inner) = (table.absolute_position(), line.absolute_position());
    assert!(inner.x > at.x && inner.y > at.y);
    let (all, line) = (table.size(), line.size());
    assert_eq!(inner.x + line.width, at.x + all.width);
    assert!(inner.y + line.height <= at.y + all.height);
    fixture.tab_to("Images");
    fixture.type_text("30");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["images 30"]);
}

#[test]
fn long_texts_are_not_cut_without_a_mark() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 1600.0);
    fixture.sheet.set_separator(3);
    wait(1);
    let long = |text: &str| SharedString::from(format!("{text} and as much of it again").repeat(3));
    let texts = helps().map(|text| Help {
        label: long(&text.label),
        ..text
    });
    fixture.sheet.set_unit("".into());
    let height = |text: &Help| fixture.starting_with(&text.label).size().height;
    let before = helps().map(|text| height(&text));
    fixture
        .sheet
        .set_helps(ModelRc::new(VecModel::from(texts.to_vec())));
    fixture.sheet.set_text(long("C:\\Programs").clone());
    wait(1);

    // Labels go on in the next line. A button has only one line.
    for (index, before) in before.into_iter().enumerate() {
        let grows = height(&texts[index]) > before;
        assert_eq!(grows, index != 5, "{}", texts[index].label);
    }

    let marks = || ElementHandle::find_by_element_type_name(&fixture.sheet, "Cut").count();
    assert_eq!(marks(), 0);
    fixture.tab_to(&texts[3].label);
    fixture.go_to_start();
    assert_eq!(marks(), 1);
    for _ in 0..60 {
        fixture.press(Key::RightArrow);
    }
    assert_eq!(marks(), 2);
    fixture.go_to_end();
    assert_eq!(marks(), 1);
}

#[test]
fn a_text_with_one_line_ends_with_a_mark_when_it_is_cut() {
    let (fixture, screen) = Fixture::drawn(380, 800);
    let rows = |fixture: &Fixture, text: &str| {
        let field = fixture.part(AccessibleRole::TextInput, "Program for editing");
        let number = fixture.part(AccessibleRole::Spinbox, "Age, days");
        let link = fixture.starting_with("What is never saved");
        [
            ("option", fixture.part(AccessibleRole::RadioButton, text)),
            ("text", field),
            ("entry", fixture.part(AccessibleRole::ListItem, text)),
            ("last line", fixture.part(AccessibleRole::Button, text)),
            ("no limit", number),
            ("state", link),
            ("button", fixture.starting_with("W button")),
        ]
        .map(|(name, element)| (name, element.absolute_position(), element.size()))
    };
    for (letters, cut) in [(3, false), (80, true)] {
        let text = "W".repeat(letters);
        let sheet = &fixture.sheet;
        sheet.set_options(names(&["none", &text, "both of them for sure"]));
        sheet.set_text(text.as_str().into());
        sheet.set_no_limit(text.as_str().into());
        sheet.set_number(0);
        sheet.set_add(text.as_str().into());
        sheet.set_state(text.as_str().into());
        fixture.entries.set_row_data(0, text.as_str().into());
        let mut texts = helps();
        texts[5].label = format!("W button {text}").into();
        sheet.set_helps(ModelRc::new(VecModel::from(texts.to_vec())));
        wait(1);
        let picture = draw(&screen);
        for (name, at, size) in rows(&fixture, &text) {
            // Neither the round corners nor the arrow of a link.
            let right = at.x + size.width - if name == "state" { 24.0 } else { 9.0 };
            let left = right - 60.0f32.min(size.width - 20.0);
            let middle = at.y + size.height / 2.0;
            let ends = ends_with_dots(&picture, 380, left..right, middle);
            assert_eq!(ends, cut, "{name} with {letters} letters");
        }
    }
}

#[test]
fn only_a_text_that_was_refused_has_the_colour_for_it() {
    let (fixture, screen) = Fixture::drawn(480, 440);
    let refused = Rgb8Pixel::new(0xf4, 0xc3, 0xc3);
    let is_drawn = || draw(&screen).contains(&refused);
    fixture.tab_to("Age");
    fixture.type_text("5");
    assert!(!is_drawn());
    fixture.press(Key::Return);
    assert!(is_drawn());
    // The reason is written in the red ink, below a number and in a list.
    let is_red = |reason: &str| {
        let area = area_of(&fixture.part(AccessibleRole::Text, reason));
        let picture = draw(&screen);
        let rows = area.y as usize..(area.y + area.height) as usize;
        let mut inks = rows.flat_map(|y| {
            let row = &picture[y * 480..(y + 1) * 480];
            &row[area.x as usize..(area.x + area.width) as usize]
        });
        inks.any(|ink| ink.r > ink.g.saturating_add(80))
    };
    assert!(is_red("Takes 20 to 1000."));
    fixture.press(Key::Tab);
    assert!(!is_drawn());
    fixture.press(Key::Backtab);
    fixture.type_text("5000");
    assert!(is_drawn());
    fixture.press(Key::Escape);
    fixture.press(Key::Escape);

    fixture.sheet.set_maximum(i32::MAX);
    fixture.sheet.set_number(i32::MAX);
    wait(1);
    assert!(!is_drawn());

    // Another entry has nothing to do with the one that was refused.
    let click = |label: &str| {
        let at = fixture.find(label).absolute_position();
        fixture.click(at.x + 20.0, at.y + 10.0);
        let_act();
    };
    click("Add an app");
    fixture.type_text("bad");
    fixture.press(Key::Return);
    assert!(is_drawn());
    assert!(is_red("That is not a name."));
    click("mstsc.exe");
    assert!(fixture.is_writing());
    assert!(!is_drawn());
}

/// Writes this into the last line of the list and leaves it there.
fn write_an_entry(fixture: &Fixture, text: &str) {
    fixture.go_to_entry(None);
    fixture.press(Key::Return);
    fixture.type_text(text);
}

/// This many more entries, from program-0.exe on.
fn programs(fixture: &Fixture, more: usize) {
    for index in 0..more {
        fixture.entries.push(format!("program-{index}.exe").into());
    }
}

#[test]
fn a_click_acts_although_it_moves_the_rows() {
    i_slint_backend_testing::init_no_event_loop();
    let button = "Compact the history file";
    // An option is a little lower than the others.
    let click = |fixture: &Fixture, label: &str, down: f32| {
        let part = fixture.find(label);
        let (at, size) = (part.absolute_position(), part.size());
        fixture.click(at.x + 20.0, at.y + down.min(size.height - 2.0));
        at.y
    };
    for down in [4.0, 10.0, 14.0, 20.0, 24.0] {
        // A new entry makes the list a row longer.
        for (label, call) in [
            (button, "button"),
            ("What is never saved, 3 rules", "link"),
            ("comma", "separator 2"),
        ] {
            let fixture = Fixture::on_this_platform();
            write_an_entry(&fixture, "foo.exe");
            let before = click(&fixture, label, down);
            assert_eq!(fixture.calls(), ["add foo.exe", call], "{label} at {down}");
            assert!(fixture.find(label).absolute_position().y > before + 20.0);
        }

        // A number that is refused gets a sentence below it.
        let fixture = Fixture::on_this_platform();
        fixture.tab_to("Age");
        fixture.type_text("5");
        click(&fixture, "dark", down);
        assert_eq!(fixture.notes(), ["Takes 20 to 1000."]);
        assert_eq!(fixture.calls(), ["choice 2"], "at {down}");

        // The sentence goes when the focus moves on.
        click(&fixture, button, down);
        assert_eq!(fixture.notes(), [""; 0]);
        assert_eq!(fixture.calls(), ["button"], "at {down}");
    }
}

#[test]
fn a_short_tap_acts_after_what_was_typed_is_handed_over() {
    i_slint_backend_testing::init_no_event_loop();
    let button = PointerEventButton::Left;
    // The page waits for 100 ms before it lets a control have the finger.
    for held in [20, 60, 99, 150] {
        for (label, call) in [
            ("Read text", "switch"),
            ("dark", "choice 1"),
            ("Export", "button"),
            ("Rules", "link"),
        ] {
            for (typed, handed_over) in [("365", vec!["number 365"]), ("5", vec![])] {
                let page = Page::new().unwrap();
                let calls = Rc::new(RefCell::new(Vec::<String>::new()));
                let log = calls.clone();
                page.on_did(move |what| log.borrow_mut().push(what.into()));
                page.show().unwrap();
                send(&page, WindowEvent::WindowActiveChanged(true));
                press(&page, Key::Tab);
                press(&page, typed);
                let part = ElementHandle::find_by_accessible_label(&page, label).next();
                let at = part.unwrap().absolute_position();
                let position = LogicalPosition::new(at.x + 20.0, at.y + 14.0);
                send(&page, WindowEvent::PointerMoved { position });
                send(&page, WindowEvent::PointerPressed { position, button });
                wait(held - 1);
                send(&page, WindowEvent::PointerReleased { position, button });
                let expected = [handed_over, vec![call]].concat();
                assert_eq!(calls.take(), expected, "{held} ms after {typed}");
            }
        }
    }
}

#[test]
fn only_a_whole_click_acts() {
    let fixture = Fixture::new();
    for label in [
        "Compact the history file",
        "What is never saved, 3 rules",
        "Read text in images",
        "dark",
    ] {
        let at = fixture.find(label).absolute_position();
        let position = LogicalPosition::new(at.x + 20.0, at.y + 14.0);
        for (button, end) in [
            (PointerEventButton::Left, at.y + 60.0),
            (PointerEventButton::Right, at.y + 14.0),
        ] {
            fixture.send(WindowEvent::PointerMoved { position });
            fixture.send(WindowEvent::PointerPressed { position, button });
            let position = LogicalPosition::new(at.x + 20.0, end);
            fixture.send(WindowEvent::PointerMoved { position });
            fixture.send(WindowEvent::PointerReleased { position, button });
            assert_eq!(fixture.calls(), [""; 0], "{label} with {button:?}");
        }
    }
}

#[test]
fn a_double_click_on_remove_removes_one_entry() {
    let fixture = Fixture::new();
    for name in ["a.exe", "b.exe"] {
        fixture.entries.push(name.into());
    }
    fixture.point_at(&fixture.find("KeePassXC.exe"));
    let at = fixture.find("Remove").absolute_position();
    let click = || fixture.click(at.x + 20.0, at.y + 14.0);
    click();
    wait(100);
    click();
    assert_eq!(fixture.calls(), ["remove 0 KeePassXC.exe"]);
    // Nor does the second one open the entry that has come to stand there.
    assert!(!fixture.is_writing());

    wait(400);
    click();
    assert_eq!(fixture.calls(), ["remove 0 mstsc.exe"]);
    assert_eq!(fixture.entries(), ["a.exe", "b.exe"]);
}

#[test]
fn backspace_removes_an_entry_only_on_a_mac() {
    let fixture = Fixture::new();
    let keys = fixture.sheet.global::<Keys>();
    assert_eq!(keys.get_is_mac(), IS_MAC);
    for (is_mac, calls) in [(false, vec![]), (true, vec!["remove 0 KeePassXC.exe"])] {
        keys.set_is_mac(is_mac);
        fixture.go_to_entry(Some(0));
        fixture.press(Key::Backspace);
        assert_eq!(fixture.calls(), calls);
    }
    // The key with the other name does it everywhere.
    keys.set_is_mac(false);
    fixture.press(Key::Delete);
    assert_eq!(fixture.calls(), ["remove 0 mstsc.exe"]);
}

#[test]
fn backspace_after_enter_was_meant_for_the_text() {
    i_slint_backend_testing::init_no_event_loop();
    // Two entries and one letter more in the second of them, and Enter.
    let written = |is_mac| {
        let fixture = Fixture::on_this_platform();
        fixture.sheet.global::<Keys>().set_is_mac(is_mac);
        fixture.go_to_entry(Some(1));
        fixture.press(Key::Return);
        fixture.go_to_end();
        fixture.type_text("x");
        fixture.press(Key::Return);
        assert_eq!(fixture.calls(), ["change 1 mstsc.exe to mstsc.exex"]);
        fixture
    };
    for is_mac in [false, true] {
        let fixture = written(is_mac);
        fixture.press(Key::Backspace);
        wait(900);
        fixture.press(Key::Backspace);
        assert_eq!(fixture.calls(), [""; 0]);
        wait(100);
        fixture.press(Key::Backspace);
        let removed = if is_mac {
            vec!["remove 1 mstsc.exex"]
        } else {
            vec![]
        };
        assert_eq!(fixture.calls(), removed);
    }

    // Whoever goes to another entry first means that one.
    let fixture = written(true);
    fixture.press(Key::UpArrow);
    fixture.press(Key::Backspace);
    assert_eq!(fixture.calls(), ["remove 0 KeePassXC.exe"]);
    let fixture = written(true);
    let at = fixture.find("KeePassXC.exe").absolute_position();
    fixture.click(at.x + 20.0, at.y + 10.0);
    fixture.press(Key::Escape);
    assert!(!fixture.is_writing());
    fixture.press(Key::Backspace);
    assert_eq!(fixture.calls(), ["remove 0 KeePassXC.exe"]);
}

#[test]
fn an_entry_can_be_removed_while_it_is_open() {
    let fixture = Fixture::new();
    let removes = || {
        let words = ElementHandle::find_by_accessible_label(&fixture.sheet, "Remove");
        words
            .filter(|word| word.accessible_role() == Some(AccessibleRole::Button))
            .count()
    };
    let entry = fixture.find("mstsc.exe");
    let (at, size) = (entry.absolute_position(), entry.size());
    // A finger leaves no pointer behind, and the word only comes up under it.
    let tap = |x: f32| {
        let position = LogicalPosition::new(x, at.y + 14.0);
        let button = PointerEventButton::Left;
        fixture.send(WindowEvent::PointerPressed { position, button });
        fixture.send(WindowEvent::PointerReleased { position, button });
        fixture.send(WindowEvent::PointerExited);
    };
    let end = at.x + size.width - 20.0;
    tap(end);
    assert!(fixture.is_writing());
    assert_eq!(removes(), 1);
    // The second half of a double tap.
    wait(100);
    tap(end);
    assert!(fixture.is_writing());
    assert_eq!(fixture.calls(), [""; 0]);

    // What was typed is not handed over first.
    fixture.type_text("x");
    wait(500);
    tap(end);
    assert_eq!(fixture.calls(), ["remove 1 mstsc.exe"]);
    assert_eq!(fixture.entries(), ["KeePassXC.exe"]);
    assert!(!fixture.is_writing());
    assert_eq!(removes(), 0);

    // There is nothing to remove yet in the line that adds.
    wait(500);
    fixture.press(Key::UpArrow);
    fixture.press(Key::Return);
    assert!(fixture.is_writing());
    assert_eq!(removes(), 0);
}

impl Fixture {
    /// What a screen reader says when the list has the focus. The testing backend cannot ask for it.
    fn line_read_out(&self) -> Option<SharedString> {
        use slint::private_unstable_api::re_exports::{
            AccessibleStringProperty, WindowInner, vtable::VRc,
        };
        let tree = WindowInner::from_pub(self.sheet.window()).component();
        let tree = VRc::borrow_pin(&tree);
        let mut items = 0..tree.as_ref().get_item_tree().len() as u32;
        let list = items.find(|item| tree.as_ref().accessible_role(*item) == AccessibleRole::List);
        let mut line = SharedString::new();
        let what = AccessibleStringProperty::DelegateFocus;
        let given = tree.as_ref();
        assert!(given.accessible_string_property(list.unwrap(), what, &mut line));

        let lines = self.part(AccessibleRole::List, "Apps to leave out");
        lines
            .query_descendants()
            .match_predicate(move |part| {
                let index = part.accessible_item_index();
                index.is_some_and(|index| line == index.to_string().as_str())
            })
            .find_first()?
            .accessible_label()
    }
}

#[test]
fn a_screen_reader_goes_through_every_line_of_a_list() {
    let fixture = Fixture::new();
    let list = fixture.part(AccessibleRole::List, "Apps to leave out");
    fixture.tab_to("Apps to leave out");
    for line in ["Add an app", "KeePassXC.exe", "mstsc.exe"] {
        assert_eq!(fixture.line_read_out().unwrap(), line);
        fixture.press(Key::DownArrow);
    }
    assert_eq!(list.accessible_item_count(), Some(3));

    // Nothing can be added to a locked one, and the keys do not go where nothing is.
    fixture.sheet.set_locked(true);
    wait(1);
    assert_eq!(list.accessible_item_count(), Some(2));
    assert_eq!(fixture.line_read_out().unwrap(), "mstsc.exe");
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.line_read_out().unwrap(), "mstsc.exe");
}

#[test]
fn the_keys_stay_on_a_line_of_a_list_that_changes() {
    let fixture = Fixture::new();
    for name in ["a.exe", "b.exe", "c.exe"] {
        fixture.entries.push(name.into());
    }
    fixture.go_to_entry(Some(4));
    fixture.sheet.set_entries(names(&["one", "two"]));
    wait(1);
    assert_eq!(fixture.current(), Some(1));
    fixture.press(Key::UpArrow);
    assert_eq!(fixture.current(), Some(0));

    // An entry that comes from elsewhere does not push the keys off the line that adds.
    fixture.sheet.set_entries(fixture.entries.clone().into());
    write_an_entry(&fixture, "");
    fixture.entries.push("d.exe".into());
    wait(1);
    fixture.press(Key::Escape);
    assert_eq!(fixture.current(), None);
}

#[test]
fn a_held_key_does_one_thing_in_a_list() {
    i_slint_backend_testing::init_no_event_loop();
    let space = SharedString::from(" ");
    for key in [space.clone(), Key::Return.into()] {
        for (line, field, text) in [
            (Some(0), "Apps to leave out", "KeePassXC.exe"),
            (None, "Add an app", ""),
        ] {
            let fixture = Fixture::on_this_platform();
            fixture.go_to_entry(line);
            fixture.hold(key.clone());
            assert!(fixture.is_writing(), "{key:?} on {line:?}");
            let field = fixture.part(AccessibleRole::TextInput, field);
            assert_eq!(field.accessible_value().unwrap(), text);

            // From then on it writes as ever.
            fixture.go_to_end();
            fixture.hold(space.clone());
            let blanks = field.accessible_value().unwrap();
            assert_eq!(blanks, format!("{text}    "));
            fixture.type_text("a");
            fixture.hold(Key::Return);
            assert_eq!(fixture.calls().len(), 1);
            // Several can be added in a row, so the line that adds stays open.
            assert_eq!(fixture.is_writing(), line.is_none());
        }
    }

    let fixture = Fixture::on_this_platform();
    fixture.tab_to("Program for editing");
    fixture.type_text("x");
    fixture.hold(Key::Return);
    assert_eq!(fixture.calls(), ["text x", "accepted"]);
}

#[test]
fn holding_esc_closes_one_thing() {
    let fixture = Fixture::new();
    fixture.tab_to("Apps to leave out");
    fixture.hold(Key::Escape);
    assert!(!fixture.box_is_shown());
    fixture.press(Key::Return);
    fixture.type_text("x");
    fixture.hold(Key::Escape);
    assert!(!fixture.is_writing());
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.hold(Key::Escape);
    assert_eq!(fixture.calls(), ["escaped"]);
}

#[test]
fn the_box_of_a_high_list_spares_its_heading_and_goes_with_the_keys() {
    i_slint_backend_testing::init_no_event_loop();
    for (key, opens) in [
        (Key::DownArrow, false),
        (Key::Return, true),
        (Key::Space, true),
    ] {
        let fixture = Fixture::on_this_platform();
        programs(&fixture, 14);
        // Scrolled so far that the list begins where the window does.
        fixture.resize(480.0, 300.0);
        fixture.tab_to("Apps to leave out");
        let list = fixture.part(AccessibleRole::List, "Apps to leave out");
        fixture.sheet.set_scrolled(-list.absolute_position().y);
        wait(1);
        let list = fixture.part(AccessibleRole::List, "Apps to leave out");
        let heading = Area {
            height: fixture.sheet.global::<Theme>().get_row(),
            ..area_of(&list)
        };
        assert!(heading.y < 12.0);
        let found = box_in(&fixture.sheet).unwrap();
        assert!(!found.meets(heading), "{found:?} on {heading:?}");
        fixture.press(key);
        assert!(!fixture.box_is_shown(), "{opens}");
        assert_eq!(fixture.is_writing(), opens);
    }
}

#[test]
fn a_part_that_is_locked_hands_no_draft_over() {
    i_slint_backend_testing::init_no_event_loop();
    for label in ["Age", "Program for editing", "Apps to leave out"] {
        let fixture = Fixture::on_this_platform();
        fixture.tab_to(label);
        let role = match label {
            "Age" => AccessibleRole::Spinbox,
            _ => AccessibleRole::TextInput,
        };
        if label == "Apps to leave out" {
            fixture.press(Key::DownArrow);
            fixture.press(Key::Return);
        }
        fixture.type_text("7");
        fixture.sheet.set_locked(true);
        wait(1);
        fixture.type_text("8");
        let name = if label == "Age" { "Age, days" } else { label };
        let value = fixture.part(role, name).accessible_value().unwrap();
        assert!(value.contains('7') && !value.contains('8'), "{value}");
        fixture.press(Key::Return);
        fixture.press(Key::Tab);
        assert_eq!(fixture.calls(), [""; 0], "{label}");
        assert_eq!(fixture.entries(), ["KeePassXC.exe", "mstsc.exe"]);
        // Nothing was wrong with it.
        assert_eq!(fixture.notes(), [""; 0], "{label}");
        assert!(!fixture.is_writing());
    }

    // A line that was open keeps its place and offers nothing.
    let fixture = Fixture::on_this_platform();
    write_an_entry(&fixture, "k");
    fixture.sheet.set_held("Not now.".into());
    fixture.sheet.set_locked(true);
    wait(1);
    let field = fixture.part(AccessibleRole::TextInput, "Add an app");
    let (at, size) = (field.absolute_position(), field.size());
    for held in ElementHandle::find_by_element_type_name(&fixture.sheet, "Sentence") {
        let (top, height) = (held.absolute_position().y, held.size().height);
        assert!(top >= at.y + size.height || top + height <= at.y, "{top}");
    }
    fixture.press(Key::Escape);
    fixture.press(Key::Return);
    assert!(!fixture.is_writing());
    assert_eq!(fixture.calls(), [""; 0]);
}

#[test]
fn a_click_beside_the_text_of_an_open_line_does_nothing() {
    i_slint_backend_testing::init_no_event_loop();
    for (line, label) in [(Some(0), "Apps to leave out"), (None, "Add an app")] {
        let fixture = Fixture::on_this_platform();
        fixture.go_to_entry(line);
        fixture.press(Key::Return);
        fixture.type_text("ke");
        let field = fixture.part(AccessibleRole::TextInput, label);
        let (at, size) = (field.absolute_position(), field.size());
        let text = field.accessible_value();
        for y in [at.y - 2.0, at.y + size.height + 2.0] {
            fixture.click(at.x + 60.0, y);
            assert_eq!(fixture.calls(), [""; 0], "{label} at {y}");
            assert!(fixture.is_writing());
            assert_eq!(field.accessible_value(), text);
        }
        fixture.press(Key::Return);
        assert_eq!(fixture.calls().len(), 1);
    }
}

#[test]
fn a_control_out_of_sight_has_no_box() {
    let window = Anywhere::placed();
    window.resize(480.0, 440.0);
    window.0.set_help(helps()[1].clone());
    for (x, y, width, seen) in [
        (8.0, -500.0, 60.0, false),
        (8.0, -28.0, 200.0, false),
        (8.0, 440.0, 60.0, false),
        (8.0, 900.0, 200.0, false),
        (8.0, 900.0, 464.0, false),
        (-60.0, 100.0, 60.0, false),
        (480.0, 100.0, 60.0, false),
        // Scrolled halfway out.
        (8.0, -14.0, 200.0, true),
        (8.0, 426.0, 60.0, true),
    ] {
        let control = Area {
            x,
            y,
            width,
            height: 28.0,
        };
        window.put(control, 28.0);
        window.0.global::<Describe>().invoke_show();
        assert_eq!(box_in(&window.0).is_some(), seen, "{control:?}");
    }
}

#[test]
fn a_step_by_a_screen_reader_goes_on_from_what_was_typed() {
    let fixture = Fixture::new();
    fixture.tab_to("Age");
    let number = fixture.part(AccessibleRole::Spinbox, "Age, days");
    fixture.type_text("70");
    number.invoke_accessible_increment_action();
    assert_eq!(fixture.calls(), ["number 71"]);
    assert_eq!(fixture.age(), "71");
    fixture.type_text("\u{8}\u{8}80");
    number.invoke_accessible_decrement_action();
    assert_eq!(fixture.calls(), ["number 79"]);
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), [""; 0]);
    assert_eq!(fixture.age(), "79");
}

#[test]
fn the_colour_of_a_refused_text_has_room_and_round_corners() {
    let (fixture, screen) = Fixture::drawn(480, 440);
    let refused = Rgb8Pixel::new(0xf4, 0xc3, 0xc3);
    let coloured = || {
        let picture = draw(&screen);
        let of = |x: usize, y: usize| picture[y * 480 + x] == refused;
        let rows: Vec<_> = (0..440).filter(|y| (0..480).any(|x| of(x, *y))).collect();
        let columns: Vec<_> = (0..480).filter(|x| (0..440).any(|y| of(*x, y))).collect();
        let (left, right) = (columns[0], columns[columns.len() - 1]);
        let (top, bottom) = (rows[0], rows[rows.len() - 1]);
        for (x, y) in [(left, top), (right, top), (left, bottom), (right, bottom)] {
            assert!(!of(x, y), "a corner at {x}, {y}");
        }
        (left as f32, right as f32 + 1.0)
    };

    fixture.tab_to("Age");
    fixture.type_text("5");
    fixture.press(Key::Return);
    let part = fixture.part(AccessibleRole::Spinbox, "Age, days");
    let end = part.absolute_position().x + part.size().width - 8.0;
    assert_eq!(
        coloured(),
        (
            end - fixture.sheet.global::<Theme>().get_short_field() - 4.0,
            end + 4.0
        )
    );
    fixture.press(Key::Escape);
    fixture.press(Key::Escape);

    write_an_entry(&fixture, "bad");
    fixture.press(Key::Return);
    let field = fixture.part(AccessibleRole::TextInput, "Add an app");
    let (at, size) = (field.absolute_position(), field.size());
    assert_eq!(coloured(), (at.x - 4.0, at.x + size.width + 4.0));
}

#[test]
fn the_mark_for_more_text_is_not_cut_itself() {
    let (fixture, screen) = Fixture::drawn(480, 440);
    // Large enough to see where a dot ends.
    let scale_factor = 2.0;
    fixture.send(WindowEvent::ScaleFactorChanged { scale_factor });
    screen.set_size(PhysicalSize::new(960, 880));
    fixture.sheet.set_text("W".repeat(80).into());
    fixture.tab_to("Program for editing");
    fixture.go_to_end();
    for _ in 0..40 {
        fixture.press(Key::LeftArrow);
    }
    let picture = draw(&screen);
    let marks: Vec<_> = ElementHandle::find_by_element_type_name(&fixture.sheet, "Cut")
        .map(|mark| (mark.absolute_position(), mark.size()))
        .collect();
    assert_eq!(marks.len(), 2);
    let first = marks[0].0.x.min(marks[1].0.x);
    for (at, size) in marks {
        let (left, right) = (at.x as usize * 2, (at.x + size.width) as usize * 2);
        let (top, bottom) = (at.y as usize * 2, (at.y + size.height) as usize * 2);
        let paper = picture[top * 960 + left];
        let has_ink = |x: &usize| (top..bottom - 2).any(|y| picture[y * 960 + x] != paper);
        let inked: Vec<_> = (left..right).filter(has_ink).collect();
        let (before, after) = (inked[0] - left, right - 1 - inked[inked.len() - 1]);
        // Room between the dots and the text.
        let room = if at.x == first { after } else { before };
        assert!(room >= 4, "{before} and {after} around {inked:?}");
    }
}

#[test]
fn a_screen_reader_says_at_once_why_a_text_was_refused() {
    let fixture = Fixture::new();
    let said = || -> Vec<_> {
        let texts = ElementQuery::from_root(&fixture.sheet)
            .match_accessible_role(AccessibleRole::Text)
            .find_all();
        let texts = texts.iter();
        texts
            .map(|text| (text.accessible_label(), text.accessible_live_region()))
            .collect()
    };
    let polite = Some(AccessibleLiveness::Polite);
    fixture.tab_to("Age");
    fixture.type_text("5");
    fixture.press(Key::Return);
    assert_eq!(said(), [(Some("Takes 20 to 1000.".into()), polite)]);
    fixture.press(Key::Escape);
    fixture.press(Key::Escape);

    write_an_entry(&fixture, "bad");
    fixture.press(Key::Return);
    assert_eq!(said(), [(Some("That is not a name.".into()), polite)]);
}

#[test]
fn the_box_goes_when_the_pointer_goes_down() {
    let fixture = Fixture::new();
    // The list has the focus already, so that its lines cannot hide the box by taking it. The others
    // have it the second time.
    fixture.tab_to("Apps to leave out");
    for (label, times) in [
        ("KeePassXC.exe", 1),
        ("Remove", 1),
        ("Add an app", 1),
        ("Read text in images", 2),
        ("dark", 2),
        ("Program for editing", 2),
        ("Compact the history file", 2),
        ("What is never saved, 3 rules", 2),
    ] {
        if label == "Remove" {
            fixture.press(Key::Escape);
            wait(500);
        }
        let at = fixture.find(label).absolute_position();
        for time in 0..times {
            let position = LogicalPosition::new(at.x + 20.0 + time as f32, at.y + 10.0);
            let button = PointerEventButton::Left;
            fixture.send(WindowEvent::PointerMoved { position });
            wait(500);
            assert!(fixture.box_is_shown(), "{label}");
            fixture.send(WindowEvent::PointerPressed { position, button });
            assert!(!fixture.box_is_shown(), "{label}");
            fixture.send(WindowEvent::PointerReleased { position, button });
        }
    }
}

#[test]
fn no_grey_line_stands_inside_the_ring() {
    let (fixture, screen) = Fixture::drawn(480, 620);
    let mark = rgb(fixture.sheet.global::<Theme>().get_mark());
    let lines = |role, label: &str| {
        let part = fixture.part(role, label);
        let (at, size) = (part.absolute_position(), part.size());
        let picture = draw(&screen);
        let rows = at.y as usize..(at.y + size.height) as usize;
        rows.filter(|y| {
            let row = &picture[y * 480..(y + 1) * 480];
            row.iter().filter(|pixel| **pixel == mark).count() > 60
        })
        .count()
    };
    for (stop, role, label) in [
        ("Age", AccessibleRole::Spinbox, "Age, days"),
        (
            "Program for editing",
            AccessibleRole::TextInput,
            "Program for editing",
        ),
        (
            "Apps to leave out",
            AccessibleRole::ListItem,
            "KeePassXC.exe",
        ),
        ("Images", AccessibleRole::Spinbox, "Images, days"),
    ] {
        assert_eq!(lines(role, label), 1, "{label}");
        fixture.tab_to(stop);
        if role == AccessibleRole::ListItem {
            fixture.press(Key::DownArrow);
        }
        fixture.press(Key::Escape);
        assert_eq!(lines(role, label), 0, "{label}");
    }

    // The same for a line that is open, also while another window is in front.
    write_an_entry(&fixture, "x");
    let add = (AccessibleRole::Button, "Add an app");
    assert_eq!(lines(add.0, add.1), 0);
    fixture.send(WindowEvent::WindowActiveChanged(false));
    assert_eq!(lines(add.0, add.1), 0);
    fixture.send(WindowEvent::WindowActiveChanged(true));
    fixture.press(Key::Tab);
    fixture.press(Key::Escape);
    assert_eq!(lines(add.0, add.1), 1);
}

/// The parts with a description of their own, from the top to the bottom of the sheet.
const DESCRIBED: [(AccessibleRole, &str); 10] = [
    (AccessibleRole::Switch, "Read text in images"),
    (AccessibleRole::Spinbox, "Age, days"),
    (AccessibleRole::RadioGroup, "Light or dark"),
    (AccessibleRole::TextInput, "Program for editing"),
    (AccessibleRole::List, "Apps to leave out"),
    (AccessibleRole::Button, "Compact the history file"),
    (AccessibleRole::Button, "What is never saved, 3 rules"),
    (AccessibleRole::Groupbox, "Age by kind"),
    (AccessibleRole::RadioGroup, "Between pasted clips"),
    (AccessibleRole::TextInput, "Own text"),
];

impl Fixture {
    /// Descriptions in place, the way a screen full of settings has them. The line of the table has
    /// none, because it would only repeat the one of its heading.
    fn describe_in_place(&self, mut texts: [Help; 11]) {
        texts[8].description = "".into();
        let texts = ModelRc::new(VecModel::from(texts.to_vec()));
        self.sheet.set_helps(texts);
        self.sheet.set_separator(3);
        self.sheet.global::<Describe>().set_in_place(true);
        wait(1);
    }

    fn descriptions(&self) -> Vec<Area> {
        ElementHandle::find_by_element_type_name(&self.sheet, "Description")
            .map(|text| area_of(&text))
            .collect()
    }
}

fn area_of(element: &ElementHandle) -> Area {
    let (at, size) = (element.absolute_position(), element.size());
    Area {
        x: at.x,
        y: at.y,
        width: size.width,
        height: size.height,
    }
}

#[test]
fn a_screen_can_have_the_descriptions_in_place_of_a_box() {
    let fixture = Fixture::new();
    assert_eq!(fixture.descriptions().len(), 0);
    let before = fixture.find("Compact the history file").size().height;
    fixture.describe_in_place(helps());
    fixture.resize(480.0, 900.0);

    // Each stands directly beneath its label, and the control stays beside the label.
    let found = fixture.descriptions();
    assert_eq!(found.len(), DESCRIBED.len());
    for (text, (role, label)) in found.iter().zip(DESCRIBED) {
        let part = area_of(&fixture.part(role, label));
        let row = fixture.sheet.global::<Theme>().get_row();
        assert!(
            (row - 4.0..row + 2.0).contains(&(text.y - part.y)),
            "{label} {text:?} {part:?}"
        );
        assert!(text.y + text.height <= part.y + part.height, "{label}");
    }
    assert!(fixture.find("Compact the history file").size().height > before);
    let dark = area_of(&fixture.find("dark"));
    let choice = area_of(&fixture.find("Light or dark"));
    assert!(dark.y < choice.y + 4.0);

    // No box comes, neither with Tab nor with the pointer, and so Esc has nothing to hide.
    for label in stops() {
        fixture.press(Key::Tab);
        assert_eq!(fixture.described(), label);
        assert!(!fixture.box_is_shown(), "{label}");
    }
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["escaped"]);
    for (role, label) in DESCRIBED {
        let part = area_of(&fixture.part(role, label));
        fixture.move_to(part.x + 40.0, part.y + 14.0);
        wait(1000);
        assert!(label.starts_with(&*fixture.described()), "{label}");
        assert!(!fixture.box_is_shown(), "{label}");
    }

    // Off again, the box is back.
    fixture.sheet.global::<Describe>().set_in_place(false);
    wait(1);
    assert_eq!(fixture.descriptions().len(), 0);
    fixture.tab_to("Age");
    assert!(fixture.box_is_shown());
}

#[test]
fn a_page_shows_whether_it_goes_on() {
    let fixture = Fixture::new();
    let shown = |id: &str| ElementHandle::find_by_element_id(&fixture.sheet, id).count();
    for (height, goes_on) in [(620.0, false), (300.0, true)] {
        fixture.resize(480.0, height);
        assert_eq!(shown("Fade::shade"), usize::from(goes_on), "{height}");
        assert_eq!(shown("ScrollMark::mark"), usize::from(goes_on), "{height}");
    }
    // At its end there is nothing left to fade out.
    fixture.sheet.set_scrolled(fixture.sheet.get_bottom());
    wait(1);
    assert_eq!(shown("Fade::shade"), 0);
    assert_eq!(shown("ScrollMark::mark"), 1);
}

#[test]
fn settings_with_a_description_stand_apart() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 1400.0);
    let bottom = |element: &ElementHandle| {
        let area = area_of(element);
        area.y + area.height
    };
    // How much of a part is left free below what can be seen of it.
    let room = |role: AccessibleRole, label: &str| {
        let part = fixture.part(role, label);
        let inner = |name: &str| part.query_descendants().match_inherits(name).find_all();
        let last = match label {
            "Age by kind" => fixture.part(AccessibleRole::Spinbox, "Images, days"),
            "Apps to leave out" | "Compact the history file" => inner("Sentence").pop().unwrap(),
            // The ring of the focus goes around what is read together, and not around the room.
            _ => inner("Highlight").remove(0),
        };
        bottom(&part) - bottom(&last)
    };
    let mut texts = helps();
    // A text that belongs to the choice above it has no description of its own.
    texts[10].description = "".into();
    fixture.sheet.set_held("Not now.".into());
    fixture.describe_in_place(texts);
    for (role, label) in DESCRIBED {
        let own = match label {
            "Own text" => 0.0,
            // The sentence that says why has room of its own below it.
            "Apps to leave out" | "Compact the history file" => 16.0,
            _ => 8.0,
        };
        assert_eq!(room(role, label), own, "{label}");
    }
    assert_eq!(room(AccessibleRole::Spinbox, "Images, days"), 0.0);

    // Where a box says it, the rows stand as close as ever.
    fixture.sheet.global::<Describe>().set_in_place(false);
    wait(1);
    for (role, label) in DESCRIBED {
        let own = match label {
            "Apps to leave out" | "Compact the history file" => 8.0,
            _ => 0.0,
        };
        assert_eq!(room(role, label), own, "{label}");
    }
}

#[test]
fn what_is_not_one_of_the_parts_keeps_its_box() {
    let window = Anywhere::placed();
    window.resize(480.0, 440.0);
    window.0.set_help(helps()[1].clone());
    window.0.global::<Describe>().set_in_place(true);
    let control = Area {
        x: 8.0,
        y: 206.0,
        width: 100.0,
        height: 28.0,
    };
    window.put(control, control.height);
    let found = window.describe_from(LogicalPosition::new(20.0, 215.0));
    assert!(found.is_some());
}

#[test]
fn a_description_in_place_is_read_only_once() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 1000.0);
    let mut texts = helps();
    texts[1].cost = "One more sentence.".into();
    fixture.describe_in_place(texts.clone());
    for (role, label) in DESCRIBED {
        let part = fixture.part(role, label);
        let index = texts
            .iter()
            .position(|text| label.split(", ").next() == Some(&*text.label));
        let text = &texts[index.unwrap()];
        let said = format!("{} {}", text.description, text.cost);
        assert_eq!(part.accessible_description().unwrap(), said.trim_end());
    }
    // The text on the screen itself is nothing to a screen reader.
    let said: Vec<_> = texts.iter().map(|text| &text.description).collect();
    let mut seen = 0;
    for element in ElementQuery::from_root(&fixture.sheet).find_all() {
        let name = element.accessible_label().unwrap_or_default();
        if said
            .iter()
            .any(|text| !text.is_empty() && name.starts_with(&***text))
        {
            assert_eq!(element.accessible_role(), Some(AccessibleRole::None));
            seen += 1;
        }
        // The cost is the last sentence of it.
        let costs = name.ends_with("this many days. One more sentence.");
        assert_eq!(costs, name.starts_with("Removes clips that were not used"));
    }
    assert_eq!(seen, DESCRIBED.len());
}

#[test]
fn descriptions_in_place_find_room() {
    let fixture = Fixture::new();
    let mut heights = Vec::new();
    for (width, times) in [(480.0, 1), (480.0, 2), (320.0, 2)] {
        fixture.resize(width, 2000.0);
        fixture.describe_in_place(helps().map(|text| Help {
            label: text.label,
            description: [&*text.description; 2][..times].join(" ").into(),
            cost: text.cost,
        }));
        let texts = fixture.descriptions();
        for (above, below) in texts.iter().zip(&texts[1..]) {
            // At least the line of the next label stands between two of them.
            assert!(
                above.y + above.height + 24.0 <= below.y,
                "{above:?}, {below:?}"
            );
        }
        assert!(texts.iter().all(|text| text.x + text.width <= width));
        heights.push(texts.iter().map(|text| text.height).sum::<f32>());
    }
    assert!(
        heights[0] < heights[1] && heights[1] < heights[2],
        "{heights:?}"
    );
}

#[test]
fn a_button_shows_its_whole_label_where_no_box_does() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 1000.0);
    let mut texts = helps();
    let label = "Compact the history file ".repeat(5);
    texts[5].label = label.as_str().into();
    fixture.describe_in_place(texts);
    let buttons = ElementHandle::find_by_element_id(&fixture.sheet, "Button::face");
    let heights: Vec<_> = buttons.map(|button| button.size().height).collect();
    assert_eq!(heights.len(), 1);
    assert!(heights[0] > 30.0, "{heights:?}");
}

#[test]
fn the_box_stands_close_to_its_control() {
    let fixture = Fixture::new();
    let is_close = |found: Area| {
        let control = fixture.sheet.global::<Describe>().get_subject();
        let above = control.y - 4.0 - found.y - found.height;
        let below = found.y - control.y - control.head - 4.0;
        above.abs() < 0.1 || below.abs() < 0.1
    };
    for width in [480.0, 720.0] {
        fixture.resize(width, 620.0);
        for label in stops() {
            fixture.press(Key::Tab);
            let found = box_in(&fixture.sheet).unwrap();
            assert!(is_close(found), "{found:?} for {label}");
            // The text begins where the label does, unless it needs the room.
            let control = fixture.sheet.global::<Describe>().get_subject();
            let last = width - 8.0 - found.width;
            assert_eq!(found.x, control.x.min(last), "{label}");
        }
    }

    // On an entry it is the heading of the list that it belongs to.
    for (label, down) in [
        ("KeePassXC.exe", 4.0),
        ("mstsc.exe", 14.0),
        ("Add an app", 24.0),
    ] {
        let entry = area_of(&fixture.find(label));
        fixture.move_to(entry.x + 200.0, entry.y + down);
        wait(500);
        assert_eq!(fixture.described(), "Apps to leave out");
        let found = box_in(&fixture.sheet).unwrap();
        let heading = area_of(&fixture.part(AccessibleRole::List, "Apps to leave out"));
        assert!(is_close(found), "{found:?} for {label}");
        assert!(found.y + found.height <= heading.y);
    }
}

#[test]
fn nearly_every_description_fits_in_two_lines() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    let window = Placed(Anywhere::new().unwrap());
    window.0.set_names_itself(true);
    window.0.show().unwrap();
    send(&window.0, WindowEvent::WindowActiveChanged(true));
    let control = Area {
        x: 8.0,
        y: 206.0,
        width: 464.0,
        height: window.0.global::<Theme>().get_row(),
    };
    for (width, most) in [(720, 20), (480, 4)] {
        screen.set_size(PhysicalSize::new(width, 440));
        window.put(control, control.height);
        let height = |text: &str| {
            window.0.set_help(help("", text, ""));
            wait(1);
            let found = window.describe_from(LogicalPosition::new(60.0, 220.0));
            found.unwrap().height
        };
        let one = height("Short.");
        let two = height("One.\nTwo.");
        assert!(one < two);
        // All of the next row and none of the letters in the one after it.
        assert!(two + 4.0 <= control.height + 12.0, "{two}");
        let all = hoardling::help::ALL;
        let higher = all.iter().filter(|entry| height(entry.text) > two).count();
        assert!(higher * most <= all.len(), "{higher} at {width}");
    }
}

impl Fixture {
    fn long(entries: usize) -> Self {
        let fixture = Fixture::on_this_platform();
        programs(&fixture, entries - 2);
        wait(1);
        fixture
    }

    /// Where the entries are seen, without the line that adds.
    fn rows(&self) -> Area {
        let mut rows = ElementHandle::find_by_element_id(&self.sheet, "EntryList::rows");
        area_of(&rows.next().unwrap())
    }

    /// How many entries are out of sight above the others.
    fn rows_above(&self) -> f32 {
        let entries = ElementQuery::from_root(&self.sheet)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all();
        let first = &entries[0];
        // The line that adds has the index 0.
        let index = first.accessible_item_index().unwrap() - 1;
        index as f32 + (self.rows().y - first.absolute_position().y) / first.size().height
    }

    /// One notch of the wheel.
    fn turn(&self, x: f32, y: f32, by: f32) {
        self.send(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(x, y),
            delta_x: 0.0,
            delta_y: by,
        });
    }

    fn is_in_sight(&self, label: &str) -> bool {
        let rows = self.rows();
        let entry = area_of(&self.part(AccessibleRole::ListItem, label));
        entry.y > rows.y - 0.5 && entry.y + entry.height < rows.y + rows.height + 0.5
    }
}

#[test]
fn a_long_list_is_five_and_a_half_rows_high() {
    i_slint_backend_testing::init_no_event_loop();
    for (entries, high) in [(2, 2.0), (6, 6.0), (7, 5.5), (200, 5.5)] {
        let fixture = Fixture::long(entries);
        fixture.resize(480.0, 900.0);
        let rows = fixture.rows();
        let row = fixture.sheet.global::<Theme>().get_row();
        assert_eq!(rows.height, high * row, "{entries}");
        let goes_on = usize::from(entries > 6);
        let shown = |id: &str| ElementHandle::find_by_element_id(&fixture.sheet, id).count();
        assert_eq!(shown("Fade::shade"), goes_on, "{entries}");
        assert_eq!(shown("ScrollMark::mark"), goes_on, "{entries}");
        // The line that adds stands directly above the entries, and below the heading.
        let add = area_of(&fixture.part(AccessibleRole::Button, "Add an app"));
        let list = area_of(&fixture.part(AccessibleRole::List, "Apps to leave out"));
        assert_eq!((add.y, add.y + add.height), (list.y + row, rows.y));
        assert_eq!(list.height, 2.0 * row + rows.height);
    }
}

/// Notes which rows are asked for.
struct Counted(usize, RefCell<std::collections::BTreeSet<usize>>);

impl Model for Counted {
    type Data = SharedString;

    fn row_count(&self) -> usize {
        self.0
    }

    fn row_data(&self, row: usize) -> Option<SharedString> {
        self.1.borrow_mut().insert(row);
        (row < self.0).then(|| format!("program-{row}.exe").into())
    }

    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &()
    }
}

#[test]
fn a_long_list_builds_only_what_is_seen() {
    let fixture = Fixture::new();
    let entries = Rc::new(Counted(10_000, RefCell::default()));
    fixture.sheet.set_entries(entries.clone().into());
    wait(1);
    fixture.tab_to("Apps to leave out");
    let asked = entries.1.borrow().len();
    assert!((6..12).contains(&asked), "{asked}");
}

#[test]
fn the_arrow_keys_go_through_a_long_list() {
    let fixture = Fixture::new();
    programs(&fixture, 198);
    fixture.tab_to("Apps to leave out");
    let page = fixture.sheet.get_scrolled();
    let entries = fixture.entries();
    let rows = fixture.rows();
    let is_right = |index: usize| {
        let mut found = ElementQuery::from_root(&fixture.sheet)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all();
        found.retain(|entry| entry.accessible_item_selected() == Some(true));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].accessible_label().unwrap(), entries[index]);
        let entry = area_of(&found[0]);
        // The fade would lie on the last row, so half of the next one is there too.
        let next = if index == 199 {
            0.0
        } else {
            entry.height / 2.0
        };
        assert!(entry.y >= rows.y, "{index}");
        assert!(
            entry.y + entry.height + next <= rows.y + rows.height,
            "{index}"
        );
    };
    for index in 0..200 {
        fixture.press(Key::DownArrow);
        is_right(index);
    }
    // There is nothing after it.
    fixture.press(Key::DownArrow);
    is_right(199);
    assert_eq!(fixture.rows_above(), 194.5);
    assert_eq!(fixture.line_read_out().unwrap(), "program-197.exe");

    for index in (0..199).rev() {
        fixture.press(Key::UpArrow);
        is_right(index);
    }
    fixture.press(Key::UpArrow);
    assert_eq!(fixture.line_read_out().unwrap(), "Add an app");
    assert_eq!(fixture.rows_above(), 0.0);
    fixture.hold(Key::DownArrow);
    is_right(3);
    // Nothing else moved or changed.
    assert_eq!(fixture.sheet.get_scrolled(), page);
    assert_eq!(fixture.calls(), [""; 0]);
}

#[test]
fn a_new_entry_comes_into_sight() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::long(50);
    let add = area_of(&fixture.part(AccessibleRole::Button, "Add an app"));
    let rows = fixture.rows();
    for _ in 0..7 {
        fixture.turn(200.0, rows.y + 40.0, -60.0);
    }
    assert!(fixture.rows_above() > 10.0);
    // The line that adds stays where it is.
    let after = area_of(&fixture.part(AccessibleRole::Button, "Add an app"));
    assert_eq!(after.y, add.y);
    fixture.click(add.x + 20.0, add.y + 10.0);
    let before = fixture.rows_above();
    fixture.type_text("bad");
    fixture.press(Key::Return);
    assert_eq!(fixture.rows_above(), before);
    // The reason stands directly below what was typed.
    let reason = area_of(&fixture.part(AccessibleRole::Text, "That is not a name."));
    assert!(reason.y < add.y + add.height + 4.0 && reason.y + reason.height <= fixture.rows().y);

    fixture.select_all();
    for (name, count) in [("new.exe", 51.0), ("newer.exe", 52.0)] {
        fixture.type_text(name);
        fixture.press(Key::Return);
        assert!(fixture.is_in_sight(name), "{name}");
        assert_eq!(fixture.rows_above(), count - 5.5);
        assert!(fixture.is_writing());
    }
    assert_eq!(fixture.calls(), ["add bad", "add new.exe", "add newer.exe"]);

    // The seventh entry makes the list one that scrolls.
    let fixture = Fixture::long(6);
    write_an_entry(&fixture, "new.exe");
    fixture.press(Key::Return);
    assert!(fixture.is_in_sight("new.exe"));
    assert_eq!(fixture.rows_above(), 1.5);
}

#[test]
fn an_open_entry_can_scroll_out_of_sight() {
    i_slint_backend_testing::init_no_event_loop();
    let open = || {
        let fixture = Fixture::long(50);
        fixture.go_to_entry(Some(3));
        fixture.press(Key::Return);
        fixture.go_to_end();
        fixture.type_text("x");
        let rows = fixture.rows();
        for _ in 0..13 {
            fixture.turn(200.0, rows.y + 40.0, -60.0);
        }
        assert!(fixture.rows_above() > 20.0);
        // It is cut off with the row that it belongs to.
        assert!(!fixture.is_writing());
        assert_eq!(fixture.calls(), [""; 0]);
        fixture
    };

    // The next letter brings it back, with all that was typed.
    let fixture = open();
    fixture.type_text("y");
    let field = fixture.part(AccessibleRole::TextInput, "Apps to leave out");
    assert_eq!(field.accessible_value().unwrap(), "program-1.exexy");
    let (field, entry) = (area_of(&field), fixture.rows());
    assert!(field.y > entry.y && field.y + field.height < entry.y + entry.height);
    fixture.press(Key::Return);
    let call = "change 3 program-1.exe to program-1.exexy";
    assert_eq!(fixture.calls(), [call]);

    let fixture = open();
    fixture.press(Key::Escape);
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), [""; 0]);

    // A click on another one hands it over and opens the one that was clicked.
    let fixture = open();
    let entry = area_of(&fixture.find("program-20.exe"));
    fixture.click(entry.x + 20.0, entry.y + 10.0);
    assert_eq!(
        fixture.calls(),
        ["change 3 program-1.exe to program-1.exex"]
    );
    let field = fixture.part(AccessibleRole::TextInput, "Apps to leave out");
    assert_eq!(field.accessible_value().unwrap(), "program-20.exe");
    let field = area_of(&field);
    assert_eq!(field.y + field.height / 2.0, entry.y + entry.height / 2.0);
}

#[test]
fn the_wheel_goes_on_to_the_page() {
    let fixture = Fixture::new();
    programs(&fixture, 28);
    fixture.resize(480.0, 300.0);
    let page = || fixture.sheet.get_scrolled();
    let (x, y) = (200.0, fixture.rows().y + 14.0);
    // First the list, all the way to its end.
    let mut notches = 0;
    while fixture.rows_above() < 24.5 {
        fixture.turn(x, y, -60.0);
        notches += 1;
        assert_eq!(page(), 0.0);
        assert!(notches < 20);
    }
    // Then the page, without a rest.
    for down in [60.0, 120.0] {
        fixture.turn(x, y, -60.0);
        assert_eq!(page(), -down);
        assert_eq!(fixture.rows_above(), 24.5);
    }

    // After a rest the list has it again, and at its other end the page.
    wait(1000);
    for _ in 0..notches {
        fixture.turn(x, y, 60.0);
    }
    assert_eq!((fixture.rows_above(), page()), (0.0, -120.0));
    fixture.turn(x, y, 60.0);
    assert_eq!((fixture.rows_above(), page()), (0.0, -60.0));
}

#[test]
fn a_page_that_scrolls_keeps_the_wheel() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::long(30);
    fixture.resize(480.0, 300.0);
    let page = || fixture.sheet.get_scrolled();
    // Above the list, which comes under the pointer.
    let (x, y) = (200.0, 60.0);
    for down in [60.0, 120.0, 180.0] {
        fixture.turn(x, y, -60.0);
        assert_eq!(page(), -down);
    }
    let rows = fixture.rows();
    assert!(rows.y < y && rows.y + rows.height > y);
    // Not even at the end of the page.
    for _ in 0..3 {
        fixture.turn(x, y, -60.0);
    }
    assert_eq!(fixture.rows_above(), 0.0);
    let rows = fixture.rows();
    assert!(rows.y < y && rows.y + rows.height > y);
    wait(1000);
    fixture.turn(x, y, -60.0);
    assert!(fixture.rows_above() > 1.0);

    // A list that is all there never takes it.
    let fixture = Fixture::long(6);
    fixture.resize(480.0, 300.0);
    fixture.turn(200.0, fixture.rows().y + 40.0, -60.0);
    assert_eq!(fixture.sheet.get_scrolled(), -60.0);
}

#[test]
fn a_key_removes_no_entry_that_is_out_of_sight() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::long(50);
    fixture.go_to_entry(Some(3));
    for _ in 0..10 {
        fixture.turn(200.0, fixture.rows().y + 40.0, -60.0);
    }
    fixture.press(Key::Delete);
    assert_eq!(fixture.calls(), [""; 0]);
    assert!(fixture.is_in_sight("program-1.exe"));
    fixture.press(Key::Delete);
    assert_eq!(fixture.calls(), ["remove 3 program-1.exe"]);

    // The next one is current then, and stays in sight, at the end of the list too.
    let fixture = Fixture::long(9);
    fixture.go_to_entry(Some(8));
    for (removed, next) in [(8, 7), (7, 6), (6, 5), (5, 4)] {
        fixture.press(Key::Delete);
        assert_eq!(fixture.calls().len(), 1);
        assert_eq!(fixture.current(), Some(next));
        let label = fixture.entries()[next].clone();
        assert!(fixture.is_in_sight(&label), "after {removed}");
    }
    assert_eq!(fixture.rows_above(), 0.0);
}

#[test]
fn a_double_click_on_the_half_row_opens_one_entry() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::long(50);
    let rows = fixture.rows();
    let y = rows.y + 5.25 * fixture.sheet.global::<Theme>().get_row();
    fixture.click(rows.x + 40.0, y);
    assert!(fixture.is_in_sight("program-3.exe"));
    wait(100);
    fixture.click(rows.x + 40.0, y);
    assert_eq!(fixture.calls(), [""; 0]);
    let field = fixture.part(AccessibleRole::TextInput, "Apps to leave out");
    assert_eq!(field.accessible_value().unwrap(), "program-3.exe");
}

#[test]
fn a_list_that_shrinks_leaves_no_empty_place() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::long(50);
    fixture.resize(480.0, 900.0);
    let rows = fixture.rows();
    // With the mark at the right edge, all the way down.
    let mut marks = ElementHandle::find_by_element_id(&fixture.sheet, "ScrollMark::mark");
    let mark = area_of(&marks.next().unwrap());
    let button = PointerEventButton::Left;
    let position = LogicalPosition::new(mark.x + 1.0, mark.y + 5.0);
    fixture.send(WindowEvent::PointerMoved { position });
    fixture.send(WindowEvent::PointerPressed { position, button });
    let position = LogicalPosition::new(mark.x + 1.0, rows.y + rows.height);
    fixture.send(WindowEvent::PointerMoved { position });
    fixture.send(WindowEvent::PointerReleased { position, button });
    assert_eq!(fixture.rows_above(), 44.5);
    for (left, above) in [(8, 2.5), (7, 1.5), (6, 0.0), (1, 0.0)] {
        while fixture.entries.row_count() > left {
            fixture.entries.remove(0);
        }
        wait(1);
        assert_eq!(fixture.rows_above(), above, "{left}");
    }
}

/// The small parts in a window that is really drawn.
struct Drawn {
    samples: Samples,
    screen: Rc<MinimalSoftwareWindow>,
    calls: Rc<RefCell<Vec<String>>>,
}

impl Drawn {
    fn new(scheme: ColorScheme) -> Self {
        let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
        Self::on(&screen, scheme)
    }

    fn on(screen: &Rc<MinimalSoftwareWindow>, scheme: ColorScheme) -> Self {
        let samples = Samples::new().unwrap();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = calls.clone();
        samples.on_did(move |what| log.borrow_mut().push(what.into()));
        samples.show().unwrap();
        send(&samples, WindowEvent::WindowActiveChanged(true));
        screen.set_size(PhysicalSize::new(480, 400));
        samples.global::<Theme>().set_wanted(scheme);
        wait(1);
        Self {
            samples,
            screen: screen.clone(),
            calls,
        }
    }

    fn part(&self, label: &str) -> ElementHandle {
        // Not the text on it.
        let mut found = ElementHandle::find_by_accessible_label(&self.samples, label)
            .filter(|part| part.accessible_role() != Some(AccessibleRole::None));
        found.next().unwrap_or_else(|| panic!("no {label}"))
    }

    fn press(&self, key: impl Into<SharedString>) {
        press(&self.samples, key);
    }

    fn pointer(&self, element: &ElementHandle, down: Option<bool>) {
        let area = area_of(element);
        let position = LogicalPosition::new(area.x + 10.0, area.y + area.height / 2.0);
        let button = PointerEventButton::Left;
        send(&self.samples, WindowEvent::PointerMoved { position });
        match down {
            Some(true) => send(
                &self.samples,
                WindowEvent::PointerPressed { position, button },
            ),
            Some(false) => {
                send(
                    &self.samples,
                    WindowEvent::PointerReleased { position, button },
                );
                let_act();
            }
            None => (),
        }
    }

    /// The colour at this place of a part.
    fn colour(&self, element: &ElementHandle, x: f32, y: f32) -> Rgb8Pixel {
        let area = area_of(element);
        draw(&self.screen)[(area.y + y) as usize * 480 + (area.x + x) as usize]
    }
}

fn rgb(colour: slint::Color) -> Rgb8Pixel {
    let colour = colour.to_argb_u8();
    Rgb8Pixel::new(colour.red, colour.green, colour.blue)
}

/// How well one can be read on the other, from 1 to 21, the way WCAG counts it.
fn contrast(one: Rgb8Pixel, other: Rgb8Pixel) -> f32 {
    let light = |colour: Rgb8Pixel| {
        let [red, green, blue] = [colour.r, colour.g, colour.b].map(|channel| {
            let share = f32::from(channel) / 255.0;
            if share <= 0.04045 {
                share / 12.92
            } else {
                ((share + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * red + 0.7152 * green + 0.0722 * blue + 0.05
    };
    light(one).max(light(other)) / light(one).min(light(other))
}

/// How much of an ink the strongest of these pixels has, from 0 to 1. Thin strokes never have all of it.
fn strongest(pixels: &[Rgb8Pixel], ink: Rgb8Pixel, ground: Rgb8Pixel) -> f32 {
    let parts = |colour: Rgb8Pixel| [colour.r, colour.g, colour.b].map(f32::from);
    let (ink, ground) = (parts(ink), parts(ground));
    let way = [0, 1, 2].map(|part| ink[part] - ground[part]);
    let widest = (0..3).max_by(|a, b| way[*a].abs().total_cmp(&way[*b].abs()));
    let share =
        |pixel: [f32; 3]| (pixel[widest.unwrap()] - ground[widest.unwrap()]) / way[widest.unwrap()];
    let on_the_way = |pixel: &[f32; 3]| {
        (0..3).all(|part| (ground[part] + share(*pixel) * way[part] - pixel[part]).abs() < 6.0)
    };
    let pixels = pixels.iter().map(|pixel| parts(*pixel));
    pixels.filter(on_the_way).map(share).fold(0.0, f32::max)
}

#[test]
fn the_filled_button_can_be_read_in_every_state() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    for scheme in [ColorScheme::Light, ColorScheme::Dark] {
        let drawn = Drawn::on(&screen, scheme);
        let button = drawn.part("Restore\u{2026}");
        let theme = drawn.samples.global::<Theme>();
        let (surface, ink) = (rgb(theme.get_surface()), rgb(theme.get_on_accent()));
        let accent = rgb(theme.get_accent());
        // Left of the label and in the middle of the height.
        let fill = || drawn.colour(&button, 8.0, 14.0);
        assert_eq!(fill(), accent);
        drawn.pointer(&button, None);
        let hovered = fill();
        drawn.pointer(&button, Some(true));
        let pressed = fill();
        // The label is written in the ink that belongs on it.
        let area = area_of(&button);
        let picture = draw(&drawn.screen);
        let label = (area.y as usize + 8..area.y as usize + 20).flat_map(|y| {
            let row = &picture[y * 480..(y + 1) * 480];
            row[area.x as usize + 12..(area.x + area.width) as usize - 12].iter()
        });
        let best = label
            .map(|pixel| contrast(*pixel, pressed))
            .fold(1.0, f32::max);
        assert!(best >= 4.5, "{best} in {scheme:?}");
        assert!(hovered != accent && pressed != hovered && pressed != accent);
        for fill in [accent, hovered, pressed] {
            assert!(contrast(fill, ink) >= 4.5, "{fill:?} in {scheme:?}");
            assert!(contrast(fill, surface) >= 3.0, "{fill:?} in {scheme:?}");
        }
        drawn.pointer(&button, Some(false));
        assert_eq!(drawn.calls.take(), ["restore"]);

        // The click gave it the focus. The ring stands around it, with a gap in between.
        let width = area_of(&button).width;
        for x in [1.0, width - 2.0] {
            assert_eq!(drawn.colour(&button, x, 14.0), accent);
        }
        for x in [3.0, width - 4.0] {
            assert_eq!(drawn.colour(&button, x, 14.0), surface);
        }
        assert_ne!(fill(), surface);

        // One that is locked is not filled.
        drawn.samples.set_locked(true);
        wait(1);
        drawn.pointer(&drawn.part("Back"), None);
        assert_eq!(fill(), surface);
        drawn.press(Key::Return);
        drawn.pointer(&button, Some(true));
        drawn.pointer(&button, Some(false));
        assert_eq!(drawn.calls.take(), [""; 0]);
    }
}

#[test]
fn a_notice_opens_what_it_names() {
    let drawn = Drawn::new(ColorScheme::Light);
    let polite = Some(AccessibleLiveness::Polite);
    // One that opens nothing is a text, and Tab goes past it.
    let plain = drawn.part("Something about the page.");
    assert_eq!(plain.accessible_role(), Some(AccessibleRole::Text));
    assert_ne!(plain.accessible_live_region(), polite);
    drawn.pointer(&plain, Some(true));
    drawn.pointer(&plain, Some(false));
    drawn.press(Key::Tab);
    drawn.press(Key::Tab);
    assert_eq!(drawn.calls.take(), [""; 0]);

    let ring = rgb(drawn.samples.global::<Theme>().get_accent());
    for (start, call) in [("No script runs", "word"), ("Sync is off.", "bar")] {
        let opener = ElementQuery::from_root(&drawn.samples)
            .match_accessible_role(AccessibleRole::Button)
            .find_all();
        let mut opener = opener.into_iter().filter(|part| {
            let label = part.accessible_label();
            label.is_some_and(|label| label.starts_with(start))
        });
        let opener = opener.next().unwrap();
        // A screen reader hears the word with the text, and all of it only once.
        let label = opener.accessible_label().unwrap();
        assert_eq!(label.ends_with(" Change"), call == "word");
        let said = ElementHandle::find_by_accessible_label(&drawn.samples, &label);
        let said = said.filter(|part| part.accessible_role() != Some(AccessibleRole::None));
        assert_eq!(said.count(), 1);

        assert_ne!(drawn.colour(&opener, 0.0, 20.0), ring);
        drawn.press(Key::Tab);
        assert_eq!(drawn.colour(&opener, 0.0, 20.0), ring);
        assert!(box_in(&drawn.samples).is_none());
        drawn.press(Key::Return);
        drawn.press(" ");
        drawn.pointer(&opener, Some(true));
        drawn.pointer(&opener, Some(false));
        opener.invoke_accessible_default_action();
        assert_eq!(drawn.calls.take(), [call; 4]);
    }

    // Only what appears just now is said without being asked for.
    drawn.samples.set_fresh(true);
    wait(1);
    assert_eq!(plain.accessible_live_region(), polite);
}

#[test]
fn what_went_wrong_can_be_seen() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    for scheme in [ColorScheme::Light, ColorScheme::Dark] {
        let drawn = Drawn::on(&screen, scheme);
        let theme = drawn.samples.global::<Theme>();
        let wrong = rgb(theme.get_wrong());
        for ground in [theme.get_surface(), theme.get_hover(), theme.get_marked()] {
            let ratio = contrast(wrong, rgb(ground));
            assert!(ratio >= 4.5, "{ratio} in {scheme:?}");
        }
        let dots = ElementHandle::find_by_element_type_name(&drawn.samples, "Dot");
        let dots: Vec<_> = dots.collect();
        assert_eq!(dots.len(), 2);
        for (dot, ground) in dots
            .iter()
            .zip([theme.get_surface(), theme.get_on_accent()])
        {
            let middle = area_of(dot).height / 2.0;
            assert_eq!(drawn.colour(dot, 4.0, middle), wrong);
            // What lies around it, on the marked row too.
            assert_eq!(drawn.colour(dot, 4.0, middle - 4.0), rgb(ground));
            assert!(contrast(wrong, rgb(ground)) >= 4.5);
        }
    }
}

#[test]
fn a_chord_stands_in_one_light_pill() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    for scheme in [ColorScheme::Light, ColorScheme::Dark] {
        let drawn = Drawn::on(&screen, scheme);
        let theme = drawn.samples.global::<Theme>();
        let chords = ElementHandle::find_by_element_type_name(&drawn.samples, "Chord");
        let chords: Vec<_> = chords.collect();
        for (chord, ground) in chords.iter().zip([theme.get_hover(), theme.get_surface()]) {
            let area = area_of(chord);
            // As wide as its text, and lower than the row.
            assert!(area.width > 60.0 && area.width < 120.0, "{area:?}");
            let middle = area.height / 2.0;
            assert_eq!(drawn.colour(chord, 3.0, middle), rgb(ground));
            assert_ne!(drawn.colour(chord, 3.0, middle - 11.0), rgb(ground));
            assert!(contrast(rgb(theme.get_text()), rgb(ground)) >= 4.5);
            // The row says it.
            let texts = chord.query_descendants().match_inherits("QuietLabel");
            let role = texts.find_first().unwrap().accessible_role();
            assert_eq!(role, Some(AccessibleRole::None));
        }
        assert_eq!(chords.len(), 2);
    }
}

#[test]
fn a_word_can_be_clicked_in_any_row() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    for scheme in [ColorScheme::Light, ColorScheme::Dark] {
        let drawn = Drawn::on(&screen, scheme);
        let theme = drawn.samples.global::<Theme>();
        let words = ElementHandle::find_by_element_type_name(&drawn.samples, "Word");
        let words: Vec<_> = words.collect();
        assert_eq!(words.len(), 2);
        let inks = |word: &ElementHandle| {
            let area = area_of(word);
            let picture = draw(&drawn.screen);
            let rows = area.y as usize + 4..(area.y + area.height) as usize - 4;
            let columns = area.x as usize..(area.x + area.width) as usize;
            rows.flat_map(|y| columns.clone().map(move |x| (x, y)))
                .map(|(x, y)| picture[y * 480 + x])
                .collect::<Vec<_>>()
        };
        for (word, call, ground, ink, hovered) in [
            (
                &words[0],
                "plain",
                theme.get_surface(),
                theme.get_quiet(),
                theme.get_text(),
            ),
            (
                &words[1],
                "marked",
                theme.get_accent(),
                theme.get_on_accent(),
                theme.get_on_accent(),
            ),
        ] {
            assert_eq!(word.accessible_role(), Some(AccessibleRole::Button));
            assert_eq!(word.accessible_label().unwrap(), "Edit");
            for ink in [ink, hovered] {
                assert!(contrast(rgb(ink), rgb(ground)) >= 4.5, "{call}");
            }
            let share = strongest(&inks(word), rgb(ink), rgb(ground));
            assert!(share > 0.4, "{call} {share}");
            let before = inks(word);
            drawn.pointer(word, Some(true));
            drawn.pointer(word, Some(false));
            let after = strongest(&inks(word), rgb(hovered), rgb(ground));
            assert!(after > share - 0.05, "{call} {share} {after}");
            assert_ne!(inks(word), before);
            word.invoke_accessible_default_action();
            assert_eq!(drawn.calls.take(), [call; 2]);
        }
    }
}

struct Screen(Rc<MinimalSoftwareWindow>);

impl Platform for Screen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

impl Fixture {
    /// One whose window is really drawn.
    fn drawn(width: u32, height: u32) -> (Self, Rc<MinimalSoftwareWindow>) {
        let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
        let fixture = Fixture::on_this_platform();
        screen.set_size(PhysicalSize::new(width, height));
        fixture
            .sheet
            .global::<Theme>()
            .set_wanted(ColorScheme::Light);
        wait(1);
        (fixture, screen)
    }
}

/// Whether the last thing to see there is the mark for a text that goes on, and not a letter.
fn ends_with_dots(picture: &[Rgb8Pixel], width: usize, across: Range<f32>, middle: f32) -> bool {
    // The input underline sits six pixels below the middle of the row.
    let rows = middle as usize - 7..middle as usize + 6;
    // A wide letter can cover the left sample. The space above the last
    // dot or the blank end of a short label is clear.
    let paper = picture[(middle as usize - 7) * width + across.end as usize - 1];
    let ink = |x: usize| {
        let mut inked = rows
            .clone()
            .filter(move |y| picture[y * width + x] != paper);
        inked
            .next()
            .map(|top| (top, inked.next_back().unwrap_or(top)))
    };
    let columns = across.start as usize..across.end as usize;
    let inked: Vec<_> = columns.filter_map(|x| Some((x, ink(x)?))).collect();
    let Some((last, _)) = inked.last() else {
        return false;
    };
    let bottom = inked.iter().map(|(_, (_, low))| *low).max().unwrap();
    // One dot and the gap before it. In some fonts all three are not much wider than a letter.
    let mut end = inked.iter().filter(|(x, _)| x + 4 > *last);
    end.all(|(_, (top, _))| top + 3 > bottom)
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

/// PICTURES=<folder> cargo test -p hoardling --test parts -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = std::path::PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();

    let shown = |sheet: &Sheet| sheet.global::<Describe>().invoke_show();
    let german = |fixture: &Fixture| {
        let texts = [
            help(
                "Text in Bildern und Bildschirmfotos erkennen",
                "Findet Clips anhand der W\u{f6}rter, die in einem Bild oder Bildschirmfoto zu lesen sind. Nichts davon verl\u{e4}sst jemals diesen Computer.",
                "Braucht etwa 2 MB Arbeitsspeicher, solange die Texterkennung eingeschaltet ist.",
            ),
            help(
                "Unbenutzte Clips entfernen nach einem Alter von",
                "Entfernt Clips, die so viele Tage nicht verwendet wurden.",
                "",
            ),
            help(
                "Was ein Doppelklick auf einen Clip bewirkt",
                "Legt fest, was ein Doppelklick macht.",
                "",
            ),
            help(
                "Programm zum Bearbeiten au\u{df}erhalb von Hoardling",
                "Das Programm, in dem ein Clip bearbeitet wird.",
                "",
            ),
            help(
                "Programme, aus denen niemals etwas im Verlauf gespeichert werden soll",
                "Aus diesen Programmen wird nichts gespeichert.",
                "",
            ),
            help(
                "Nicht mehr ben\u{f6}tigten Speicherplatz der Verlaufsdatei jetzt freigeben, auch wenn das lange dauert",
                "Gibt den Platz gel\u{f6}schter Clips frei.",
                "",
            ),
            help(
                "Regeln f\u{fc}r Inhalte, die niemals gespeichert werden",
                "Kopien, deren Text zu einer Regel passt, werden nicht gespeichert.",
                "",
            ),
            help(
                "H\u{f6}chstalter je nach Art des Inhalts",
                "Entfernt Clips einer Art fr\u{fc}her als die anderen.",
                "",
            ),
            help("Bilder und Bildschirmfotos", "", ""),
            help(
                "Was zwischen mehreren eingef\u{fc}gten Clips steht",
                "Steht zwischen Clips, die zusammen eingef\u{fc}gt werden.",
                "",
            ),
            help("Eigener Text", "", ""),
        ];
        let sheet = &fixture.sheet;
        sheet.set_helps(ModelRc::new(VecModel::from(texts.to_vec())));
        sheet.set_options(names(&[
            "In die vorherige Anwendung einf\u{fc}gen",
            "Als reinen Text ohne Formatierung einf\u{fc}gen",
            "Nur in die Zwischenablage kopieren",
        ]));
        sheet.set_separators(names(&[
            "Zeilenumbruch",
            "Tabulatorzeichen",
            "Komma mit Leerzeichen",
            "eigener Text",
        ]));
        sheet.set_state("3 Regeln".into());
        sheet.set_text(
            "C:\\Program Files\\JetBrains\\IntelliJ IDEA Community Edition 2026.2\\bin\\idea64.exe"
                .into(),
        );
        sheet.set_no_limit("unbegrenzt".into());
        sheet.set_unit("Tage".into());
        sheet.set_limits("Erlaubt sind 20 bis 1000. Leer bedeutet unbegrenzt.".into());
        sheet.set_add("Ein weiteres Programm hinzuf\u{fc}gen".into());
        sheet.set_remove("Entfernen".into());
        fixture.entries.push("C:\\Program Files (x86)\\Remote Desktop Connection Manager\\RDCMan with a long name.exe".into());
    };

    // What help.rs says, with a cost for one of them.
    let in_place = |fixture: &Fixture, word: fn(&str) -> String| {
        let long = |text: &str| {
            let words: Vec<_> = text.split(' ').map(word).collect();
            SharedString::from(words.join(" "))
        };
        let mut texts = helps();
        texts[0].cost = COST.into();
        let ids = [
            "ocr",
            "max-age-days",
            "theme",
            "outside-editor",
            "skip-apps",
            "compact",
            "skip-patterns",
            "kind-limits",
            "",
            "paste-separator",
        ];
        for (text, id) in texts.iter_mut().zip(ids) {
            if let Some(entry) = hoardling::help::entry(id) {
                text.description = entry.text.into();
            }
        }
        texts[10].description = "".into();
        fixture.describe_in_place(texts.map(|text| Help {
            label: long(&text.label),
            description: long(&text.description),
            cost: long(&text.cost),
        }));
    };

    for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
        for scale in [1, 2] {
            for name in ["small", "small-hover", "small-focus", "small-locked"] {
                let drawn = Drawn::on(&screen, scheme);
                let scale_factor = scale as f32;
                let event = WindowEvent::ScaleFactorChanged { scale_factor };
                send(&drawn.samples, event);
                screen.set_size(PhysicalSize::new(480 * scale, 400 * scale));
                match name {
                    "small-hover" => drawn.pointer(&drawn.part("Restore\u{2026}"), None),
                    "small-focus" => {
                        drawn.press(Key::Tab);
                        drawn.press(Key::Tab);
                    }
                    _ => drawn.samples.set_locked(name == "small-locked"),
                }
                save(
                    &screen,
                    folder.join(format!("{name}-{theme}-{scale}00.png")),
                );
            }
        }
    }

    type Set<'a> = &'a dyn Fn(&Fixture);
    let states: [(&str, u32, Set); 23] = [
        ("rest", 440, &|_| ()),
        ("hover", 440, &|fixture| {
            fixture.move_to(90.0, 18.0);
            shown(&fixture.sheet);
        }),
        ("switch", 440, &|fixture| {
            fixture.tab_to("Read text in images")
        }),
        ("number", 440, &|fixture| fixture.tab_to("Age")),
        ("number-refused", 440, &|fixture| {
            fixture.tab_to("Age");
            fixture.type_text("5");
            fixture.press(Key::Return);
            fixture.press(Key::Escape);
        }),
        ("number-put-back", 440, &|fixture| {
            fixture.tab_to("Age");
            fixture.type_text("5");
            fixture.press(Key::Tab);
            fixture.press(Key::Escape);
        }),
        ("choice", 440, &|fixture| {
            fixture.sheet.set_no_limit("no limit".into());
            fixture.sheet.set_number(0);
            fixture.tab_to("Light or dark");
        }),
        ("own-text", 440, &|fixture| {
            fixture.sheet.set_separator(3);
            fixture.sheet.set_own(" / ".into());
            fixture.tab_to("Own text");
        }),
        ("text", 700, &|fixture| {
            german(fixture);
            fixture.tab_to("Programm zum Bearbeiten au\u{df}erhalb von Hoardling");
            fixture.go_to_end();
            for _ in 0..30 {
                fixture.press(Key::LeftArrow);
            }
            fixture.press(Key::Escape);
        }),
        ("list-writing", 440, &|fixture| {
            write_an_entry(fixture, "bad");
            fixture.press(Key::Return);
        }),
        ("list-open", 440, &|fixture| {
            fixture.go_to_entry(Some(0));
            fixture.press(Key::Return);
            fixture.go_to_end();
        }),
        ("list-3", 440, &|fixture| {
            programs(fixture, 1);
            fixture.go_to_entry(Some(1));
        }),
        ("list-7", 440, &|fixture| {
            programs(fixture, 5);
            fixture.tab_to("Apps to leave out");
        }),
        ("list-200", 440, &|fixture| {
            programs(fixture, 198);
            fixture.go_to_entry(Some(90));
        }),
        ("button", 440, &|fixture| {
            fixture.tab_to("Compact the history file")
        }),
        ("link", 440, &|fixture| {
            fixture.tab_to("What is never saved")
        }),
        ("table", 440, &|fixture| fixture.tab_to("Images")),
        ("held", 700, &|fixture| {
            let held = "Does nothing while \"Sync with your other machines\" is off.";
            fixture.sheet.set_held(held.into());
        }),
        ("locked", 700, &|fixture| {
            fixture.sheet.set_held("This is always on.".into());
            fixture.sheet.set_locked(true);
            fixture.tab_to("Light or dark");
        }),
        ("long", 700, &|fixture| {
            german(fixture);
            fixture.move_to(90.0, 18.0);
            shown(&fixture.sheet);
        }),
        ("in-place", 700, &|fixture| {
            in_place(fixture, |word| word.into());
            fixture.tab_to("Age");
        }),
        ("in-place-long", 930, &|fixture| {
            in_place(fixture, |word| word.repeat(2));
        }),
        ("in-place-narrow", 900, &|fixture| {
            in_place(fixture, |word| word.into());
        }),
    ];
    for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
        for scale in [1, 2] {
            for (name, height, set) in states {
                let fixture = Fixture::on_this_platform();
                let scale_factor = scale as f32;
                fixture.send(WindowEvent::ScaleFactorChanged { scale_factor });
                // What is left of the smallest window beside a column with the areas.
                let width = if name == "in-place-narrow" { 320 } else { 480 };
                screen.set_size(PhysicalSize::new(width * scale, height * scale));
                fixture.sheet.global::<Theme>().set_wanted(scheme);
                fixture.sheet.set_on(true);
                set(&fixture);
                save(
                    &screen,
                    folder.join(format!("{name}-{theme}-{scale}00.png")),
                );
            }
        }
    }
}

// As in parts.rs: the app is built without an edition of the Slint language.
#![allow(deprecated)]

// No message of a test here may hold a typed password, so passwords are compared with `assert!` and
// the log of the calls says only which one it was.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use hoardling::lang::Lang;
use hoardling::unlock_view::{
    self, Facts, Failed, Left, Old, OpenedBy, Page, Questions, Reader, Refused, Shut, State, View,
    Words,
};
use i_slint_backend_testing::{
    AccessibleLiveness, AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time,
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
    import { Describe, Descriptions, Help } from "../../ui/ui/describe.slint";
    import { QuietLabel } from "../../ui/ui/parts.slint";
    import { Password, Passwords, Unlock, UnlockPage, UnlockScreen } from "../../ui/ui/unlock.slint";

    export { Describe, Help, Passwords, Theme, Unlock, UnlockPage }

    export struct KeyHint { key: string, action: string }

    component KeyHelp inherits HorizontalLayout {
        in property <KeyHint> hint;
        spacing: 5px;

        QuietLabel {
            text: root.hint.key;
            color: Theme.text;
        }

        QuietLabel { text: root.hint.action; }
    }

    // The frame as far as this screen needs it, with stand-ins for its head and its footer.
    export component Sheet inherits Window {
        in property <[KeyHint]> keys;
        in-out property <string> other <=> other-field.text;
        callback closed();
        out property <int> escapes;

        public function open() {
            screen.open();
        }

        public function focus-other() {
            other-field.focus();
        }

        preferred-width: 720px;
        preferred-height: 440px;
        default-font-size: Theme.body;
        forward-focus: frame;
        background: Theme.surface;

        Descriptions {
            frame := FocusScope {
                focus-on-click: false;
                focus-on-tab-navigation: false;
                key-pressed(event) => {
                    if event.text == Key.Escape {
                        root.escapes += 1;
                        if !Unlock.escape() {
                            root.closed();
                        }
                        return accept;
                    }
                    return reject;
                }

                VerticalLayout {
                    Rectangle {
                        height: 48px;

                        Rectangle {
                            y: parent.height - self.height;
                            height: 1px;
                            background: Theme.line;
                        }
                    }

                    screen := UnlockScreen { }

                    Rectangle {
                        height: 1px;
                        background: Theme.line;
                    }

                    Rectangle {
                        height: 32px;

                        HorizontalLayout {
                            alignment: start;
                            padding-left: Theme.edge;
                            spacing: 2 * Theme.gap;

                            for shown in root.keys: KeyHelp { hint: shown; }
                        }
                    }
                }

                // A field of another program, as far as copying goes.
                other-field := TextInput {
                    accessible-role: none;
                    width: 0;
                    height: 0;
                }
            }
        }
    }

    // The field by itself, as another screen would use it.
    export component Alone inherits Window {
        in property <Help> help;
        in property <Help> show-help;
        in property <string> busy <=> field.busy;
        out property <string> typed <=> field.text;
        out property <bool> shown <=> field.shown;
        callback accepted <=> field.accepted;

        public function refuse(why: string) {
            field.refuse(why);
        }

        public function focus-other() {
            other-field.focus();
        }

        preferred-width: 480px;
        preferred-height: 200px;
        default-font-size: Theme.body;

        Descriptions {
            VerticalLayout {
                alignment: start;

                field := Password {
                    help: root.help;
                    show: root.show-help;
                }

                other-field := TextInput { }
            }
        }
    }
}

const PASSWORD: &str = "correct horse battery";
const OTHER: &str = "something else";
const HISTORY: &str = "/Users/ada/Library/Application Support/Hoardling/history.db";
const KEY_FILE: &str = "history.db.key";
const COPY: &str = "/Users/ada/Library/Application Support/Hoardling/history.db.old";
/// The other kind, which was set aside with an earlier history.
const ASIDE_COPY: &str =
    "/Users/ada/Library/Application Support/Hoardling/history.db.kept-1766700000000.readable";
const BACKUPS: &str = "/Volumes/Backups";

thread_local! {
    /// The time of a window that is drawn, which has no other clock. A busy machine cannot change it.
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

fn wait(millis: u64) {
    let time = Duration::from_millis(millis);
    CLOCK.set(CLOCK.get() + time);
    mock_elapsed_time(time);
}

/// Until a page that has just appeared takes a click or Enter.
fn pause() {
    wait(500);
}

fn send(window: &impl ComponentHandle, event: WindowEvent) {
    window.window().dispatch_event(event);
    wait(1);
}

fn press(window: &impl ComponentHandle, key: impl Into<SharedString>) {
    let text = key.into();
    send(window, WindowEvent::KeyPressed { text: text.clone() });
    send(window, WindowEvent::KeyReleased { text });
    // What a button does, it does a moment later.
    wait(5);
}

fn type_text(window: &impl ComponentHandle, text: &str) {
    for letter in text.chars() {
        press(window, letter);
    }
}

fn press_with(window: &impl ComponentHandle, held: &[Key], letter: char) {
    for key in held {
        let text = SharedString::from(*key);
        send(window, WindowEvent::KeyPressed { text });
    }
    press(window, letter);
    for key in held {
        let text = SharedString::from(*key);
        send(window, WindowEvent::KeyReleased { text });
    }
}

fn press_control(window: &impl ComponentHandle, letter: char) {
    press_with(window, &[Key::Control], letter);
}

fn middle(element: &ElementHandle) -> LogicalPosition {
    let (at, size) = (element.absolute_position(), element.size());
    LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0)
}

/// The beginning of its label. The room beside a label does nothing.
fn beginning(element: &ElementHandle) -> LogicalPosition {
    let at = element.absolute_position();
    LogicalPosition::new(at.x + 20.0, at.y + 12.0)
}

fn click(window: &impl ComponentHandle, element: &ElementHandle) {
    click_at(window, middle(element));
}

fn click_at(window: &impl ComponentHandle, position: LogicalPosition) {
    let button = PointerEventButton::Left;
    send(window, WindowEvent::PointerMoved { position });
    send(window, WindowEvent::PointerPressed { position, button });
    send(window, WindowEvent::PointerReleased { position, button });
    wait(5);
}

fn all(window: &impl ComponentHandle, role: AccessibleRole) -> Vec<ElementHandle> {
    ElementQuery::from_root(window)
        .match_accessible_role(role)
        .find_all()
}

fn labels(window: &impl ComponentHandle, role: AccessibleRole) -> Vec<String> {
    all(window, role)
        .iter()
        .filter_map(|part| part.accessible_label())
        .map(String::from)
        .collect()
}

fn part(window: &impl ComponentHandle, role: AccessibleRole, label: &str) -> ElementHandle {
    all(window, role)
        .into_iter()
        .find(|part| part.accessible_label().is_some_and(|name| name == label))
        .unwrap_or_else(|| panic!("no {role:?} {label}: {:?}", labels(window, role)))
}

/// What a screen reader is told about all there is in the window.
fn told(window: &impl ComponentHandle) -> Vec<SharedString> {
    ElementQuery::from_root(window)
        .match_descendants()
        .find_all()
        .iter()
        .flat_map(|part| {
            [
                part.accessible_label(),
                part.accessible_value(),
                part.accessible_description(),
                part.accessible_placeholder_text(),
            ]
        })
        .flatten()
        .collect()
}

/// The text of the focused field as Slint hands it to Windows and macOS: that of the first text
/// field inside the part that has a role. The testing backend cannot tell which one it is.
fn handed_to_the_system(window: &impl ComponentHandle) -> SharedString {
    use slint::private_unstable_api::re_exports::{
        ItemRef, ItemTreeNode, TextInput, WindowInner, vtable::VRc,
    };
    let focused = WindowInner::from_pub(window.window())
        .focus_item
        .borrow()
        .upgrade()
        .expect("nothing has the focus");
    let tree = VRc::borrow_pin(focused.item_tree());
    let tree = tree.as_ref();
    let nodes = tree.get_item_tree();
    let mut wrapper = focused.index();
    while tree.accessible_role(wrapper) == AccessibleRole::None {
        wrapper = nodes[wrapper as usize].parent_index();
    }
    let mut open = vec![wrapper];
    while let Some(at) = open.pop() {
        if let ItemTreeNode::Item {
            children_index,
            children_count,
            ..
        } = &nodes[at as usize]
        {
            let item = tree.get_item_ref(at);
            if let Some(input) = ItemRef::downcast_pin::<TextInput>(item) {
                return input.text();
            }
            open.extend((*children_index..children_index + children_count).rev());
        }
    }
    panic!("no text field in the focused part");
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// The words of `say.unlock`, or the same ones several times over, for a language that needs more.
struct Speech {
    lang: Lang,
    times: usize,
}

impl Speech {
    fn stretch(&self, words: &str) -> SharedString {
        vec![words; if words.is_empty() { 1 } else { self.times }]
            .join(" ")
            .into()
    }

    fn say(&self, key: &str) -> String {
        let file = match key {
            "gone-backup" | "all-gone" => HISTORY,
            "plain-copy" | "shut.plain-copy" => COPY,
            "aside-copy" => ASIDE_COPY,
            _ => KEY_FILE,
        };
        let values = [("file", file), ("name", "Touch ID")];
        let words = self.lang.say(&format!("unlock.{key}"), &values);
        self.stretch(&words).into()
    }
}

/// What the app does with a `View`.
fn show(sheet: &Sheet, speech: &Speech, view: &View) {
    let data = sheet.global::<Unlock>();
    let text = |words: &str| speech.stretch(words);
    let help = |words: &Words| Help {
        label: text(&words.label),
        description: text(&words.about),
        cost: SharedString::new(),
    };
    data.set_notice(text(&view.notice));
    data.set_lines(model(view.lines.iter().map(|line| text(line)).collect()));
    data.set_failed(view.failed);
    data.set_waiting_words(text(&view.waiting));
    data.set_back_help(help(&view.back));
    data.set_more_help(help(&view.more));
    data.set_again_help(help(&view.again));
    data.set_folder_help(help(&view.folder));
    data.set_use_copy_help(help(&view.use_copy));
    data.set_copy_is_best(view.copy_is_best);
    data.set_backup_help(help(&view.backup));
    data.set_aside_help(help(&view.aside));
    data.set_aside_yes_help(help(&view.aside_yes));
    data.set_password_help(help(&view.password));
    data.set_show_help(help(&view.show));
    data.set_unlock_help(help(&view.unlock));
    data.set_forgot_help(help(&view.forgot));
    data.set_use_presence_help(help(&view.use_reader));
    data.set_login_help(help(&view.login));
    data.set_login_on(view.login_on);
    data.set_login_problem(text(&view.login_problem));
    data.set_presence_help(help(&view.reader));
    data.set_presence_on(view.reader_on);
    data.set_presence_problem(text(&view.reader_problem));
    data.set_change_help(help(&view.change));
    data.set_off_help(help(&view.off));
    data.set_old_needed(view.old_needed);
    data.set_old_help(help(&view.old));
    data.set_new_help(help(&view.new));
    data.set_repeat_help(help(&view.repeat));
    data.set_encrypt_help(help(&view.encrypt));
    data.set_change_yes_help(help(&view.change_yes));
    data.set_off_yes_help(help(&view.off_yes));
    data.set_checking_words(text(&view.checking));
    data.set_empty_words(text(&view.empty));
    data.set_differ_words(text(&view.differ));
    data.set_forget_words(text(&view.forget));
    data.set_page(match view.page {
        Page::Locked => UnlockPage::Locked,
        Page::Shut => UnlockPage::Shut,
        Page::Readable => UnlockPage::Readable,
        Page::Aside => UnlockPage::Aside,
        Page::Home => UnlockPage::Home,
        Page::KeyLost => UnlockPage::KeyLost,
        Page::On => UnlockPage::On,
        Page::Change => UnlockPage::Change,
        Page::Off => UnlockPage::Off,
        Page::Running => UnlockPage::Running,
        Page::Message => UnlockPage::Message,
    });
}

/// By the names of the pictures.
fn case(name: &str) -> (State, Facts<'static>) {
    let mut facts = Facts {
        history: Path::new(HISTORY),
        plain_copy: None,
        complete_copy: false,
        copy_failed: name == "key-missing-copy-failed",
        backups: 0,
        backup_folder: Path::new(BACKUPS),
        damaged: 0,
        opened_by: OpenedBy::Password,
        password_damaged: name.ends_with("-password-damaged"),
        login_on: false,
        reader: None,
        reader_on: false,
        no_tpm: false,
        refused: None,
    };
    let copy = Some(Path::new(COPY));
    let touch_id = Some(Reader::TouchId);
    let left = |is_open, last_key| Left {
        is_open,
        last_key,
        is_away: name == "failed-away",
    };
    let state = match name {
        "locked" | "wrong" | "checking" | "shown" => State::Locked,
        "login-refused" => {
            facts.refused = Some(Refused::Login);
            facts.plain_copy = copy;
            State::Locked
        }
        "touch-id" | "touch-id-asks" | "touch-id-not-now" | "touch-id-failed" | "touch-id-gone" => {
            facts.reader = touch_id;
            // Shown as off, because it cannot open the history any more.
            facts.reader_on = name != "touch-id-gone";
            facts.refused = match name {
                "touch-id-not-now" => Some(Refused::ReaderNotNow),
                "touch-id-failed" => Some(Refused::Reader),
                "touch-id-gone" => Some(Refused::ReaderGone),
                _ => None,
            };
            State::Locked
        }
        "hello" => {
            facts.reader = Some(Reader::WindowsHello);
            facts.reader_on = true;
            State::Locked
        }
        "hello-not-now" => {
            facts.reader = Some(Reader::WindowsHello);
            facts.reader_on = true;
            facts.refused = Some(Refused::ReaderNotNow);
            State::Locked
        }
        "hello-gone" => {
            facts.reader = Some(Reader::WindowsHello);
            facts.refused = Some(Refused::ReaderGone);
            State::Locked
        }
        "gone" => State::Gone,
        "all-gone" => State::AllGone,
        "key-missing" => State::Shut(Shut::KeyMissing),
        "key-missing-copy" | "key-missing-copy-failed" => {
            facts.plain_copy = copy;
            facts.complete_copy = true;
            State::Shut(Shut::KeyMissing)
        }
        "key-damaged" => State::Shut(Shut::KeyDamaged),
        "key-damaged-touch-id" | "key-damaged-touch-id-copy" => {
            facts.reader = touch_id;
            facts.reader_on = true;
            facts.complete_copy = name.ends_with("-copy");
            facts.plain_copy = copy.filter(|_| facts.complete_copy);
            State::Shut(Shut::KeyDamaged)
        }
        "key-does-not-fit" => State::Shut(Shut::KeyDoesNotFit),
        "newer" => State::Shut(Shut::Newer),
        "in-use" => State::Shut(Shut::InUse),
        "unreadable" => State::Shut(Shut::Unreadable),
        "damaged" => State::Shut(Shut::Damaged),
        "full" => State::Shut(Shut::Full),
        "readable" => State::Readable,
        "aside" => State::Aside(Old::Unknown),
        "aside-copy" => {
            facts.plain_copy = copy;
            facts.complete_copy = true;
            State::Aside(Old::Unknown)
        }
        "aside-readable" => State::Aside(Old::Readable),
        "aside-same-key" => State::Aside(Old::SameKey),
        "home" => State::Home,
        "home-password-damaged" => {
            facts.plain_copy = copy;
            State::Home
        }
        "home-copy" => {
            facts.plain_copy = copy;
            facts.backups = 5;
            State::Home
        }
        "home-copy-aside" => {
            facts.plain_copy = Some(Path::new(ASIDE_COPY));
            State::Home
        }
        "home-touch-id" | "home-touch-id-asks" => {
            facts.reader = touch_id;
            State::Home
        }
        "home-touch-id-failed" => {
            facts.reader = touch_id;
            facts.refused = Some(Refused::Reader);
            State::Home
        }
        "home-hello" | "home-hello-no-tpm" => {
            facts.reader = Some(Reader::WindowsHello);
            facts.reader_on = name == "home-hello";
            facts.no_tpm = !facts.reader_on;
            State::Home
        }
        "key-lost" => State::KeyLost,
        "on" | "on-differ" => {
            facts.backups = 5;
            facts.damaged = 1;
            State::On
        }
        "change" | "change-wrong" | "change-password-damaged" => State::Change,
        "change-login" => {
            facts.opened_by = OpenedBy::Login;
            State::Change
        }
        "change-touch-id" | "change-touch-id-asks" => {
            facts.reader = touch_id;
            facts.reader_on = true;
            facts.opened_by = OpenedBy::Reader;
            State::Change
        }
        // From now on it is the password that says who it is.
        "change-touch-id-failed" => {
            facts.reader = touch_id;
            facts.refused = Some(Refused::Reader);
            State::Change
        }
        "off" | "off-password-damaged" => State::Off,
        "off-login" => {
            facts.opened_by = OpenedBy::Login;
            State::Off
        }
        "off-touch-id" => {
            facts.reader = touch_id;
            facts.reader_on = true;
            facts.opened_by = OpenedBy::Reader;
            State::Off
        }
        "running" => State::Encrypting,
        "encrypted" | "encrypted-copy" => {
            facts.backups = 5;
            facts.plain_copy = copy.filter(|_| name.ends_with("-copy"));
            State::Encrypted
        }
        "decrypted" => State::Decrypted { has_backups: true },
        "failed-full" => State::Failed(Failed::NoRoom, left(true, false)),
        "failed-damaged" => State::Failed(Failed::Damaged(Old::Readable), left(true, false)),
        "failed-damaged-last-key" | "failed-damaged-password-damaged" => {
            State::Failed(Failed::Damaged(Old::Unknown), left(true, true))
        }
        "failed-closed" => State::Failed(Failed::InUse, left(false, false)),
        "failed-last-key" | "failed-closed-password-damaged" => {
            State::Failed(Failed::InUse, left(false, true))
        }
        "failed-still-lost" => {
            facts.plain_copy = copy;
            State::Failed(Failed::InUse, left(true, true))
        }
        "failed-away" => State::Failed(Failed::Unexpected, left(false, true)),
        "failed-copy" => {
            facts.plain_copy = copy;
            State::Failed(Failed::Copy, left(true, false))
        }
        "failed-aside" => State::AsideFailed { open: false },
        "failed-backups" => State::BackupsKept(2),
        _ => panic!("no case {name}"),
    };
    (state, facts)
}

fn fill(sheet: &Sheet, speech: &Speech, name: &str) {
    let (state, facts) = case(name);
    show(
        sheet,
        speech,
        &unlock_view::view(&speech.lang, state, &facts),
    );
    sheet.invoke_open();
}

struct Fixture {
    sheet: Sheet,
    speech: Rc<Speech>,
    calls: Rc<RefCell<Vec<String>>>,
    /// The state that a call leads to. Without one, the page stays.
    leads: Rc<RefCell<Vec<(&'static str, &'static str)>>>,
}

impl Fixture {
    fn new() -> Self {
        i_slint_backend_testing::init_no_event_loop();
        Self::on_this_platform("en", 1)
    }

    fn on_this_platform(code: &str, times: usize) -> Self {
        let lang = Lang::new(code, &[]);
        let speech = Rc::new(Speech { lang, times });
        let sheet = Sheet::new().unwrap();

        let calls = Rc::new(RefCell::new(Vec::<String>::new()));
        let leads = Rc::new(RefCell::new(Vec::<(&str, &str)>::new()));
        let called = {
            let (sheet, speech) = (sheet.as_weak(), speech.clone());
            let (calls, leads) = (calls.clone(), leads.clone());
            Rc::new(move |call: String| {
                let to = leads
                    .borrow()
                    .iter()
                    .find(|(from, _)| *from == call)
                    .copied();
                calls.borrow_mut().push(call);
                if let Some((_, state)) = to {
                    fill(&sheet.unwrap(), &speech, state);
                }
            })
        };
        let which = |password: SharedString| match password.as_str() {
            PASSWORD => "the password",
            OTHER => "the other one",
            "" => "nothing",
            _ => "a wrong text",
        };
        let data = sheet.global::<Unlock>();
        macro_rules! log {
            ($on:ident, || $what:expr) => {{
                let called = called.clone();
                data.$on(move || called($what.into()));
            }};
            ($on:ident, |$($arg:ident),+| $what:expr) => {{
                let called = called.clone();
                data.$on(move |$($arg),+| {
                    called($what.into());
                    Default::default()
                });
            }};
        }
        log!(on_unlock, |password| format!("unlock {}", which(password)));
        log!(on_use_presence, || "use-presence");
        log!(on_again, || "again");
        log!(on_open_folder, || "open-folder");
        log!(on_use_copy, || "use-copy");
        log!(on_choose_backup, || "choose-backup");
        log!(on_ask_aside, || "ask-aside");
        log!(on_go_on, || "go-on");
        log!(on_start_new, || "start-new");
        log!(on_login, |on| format!("login {on}"));
        log!(on_presence, |on| format!("presence {on}"));
        log!(on_open, |page| format!("open {page:?}"));
        log!(on_encrypt, |password| format!(
            "encrypt {}",
            which(password)
        ));
        log!(on_change, |old, new| format!(
            "change {} to {}",
            which(old),
            which(new)
        ));
        log!(on_decrypt, |password| format!(
            "decrypt {}",
            which(password)
        ));
        log!(on_more, || "more");
        log!(on_back, || "back");
        let log = calls.clone();
        sheet.on_closed(move || log.borrow_mut().push("closed".into()));

        sheet.show().unwrap();
        send(&sheet, WindowEvent::WindowActiveChanged(true));
        Self {
            sheet,
            speech,
            calls,
            leads,
        }
    }

    fn data(&self) -> Unlock<'_> {
        self.sheet.global::<Unlock>()
    }

    fn say(&self, key: &str) -> String {
        self.speech.say(key)
    }

    /// A page that has been there for a while.
    fn show(&self, state: &str) {
        self.appear(state);
        pause();
        self.type_for(state);
    }

    fn appear(&self, state: &str) {
        fill(&self.sheet, &self.speech, state);
        wait(5);
        wait(5);
    }

    /// What a person does on the page to come into this state.
    fn type_for(&self, state: &str) {
        match state {
            "wrong" | "change-wrong" => {
                type_text(&self.sheet, OTHER);
                self.answer(&self.say("wrong"));
            }
            "checking" => {
                type_text(&self.sheet, OTHER);
                self.data().invoke_start_check();
            }
            _ if state.ends_with("-asks") => {
                if state.starts_with("change") {
                    self.type_twice();
                }
                self.data().set_asking(true);
            }
            "shown" => {
                type_text(&self.sheet, "Lamp 1l O0 river ox");
                click(&self.sheet, &self.show_word("password"));
            }
            "on-differ" => {
                type_text(&self.sheet, PASSWORD);
                press(&self.sheet, Key::Return);
                type_text(&self.sheet, OTHER);
                press(&self.sheet, Key::Return);
            }
            _ => {}
        }
    }

    /// A new password, and Enter after it.
    fn type_twice(&self) {
        for _ in 0..2 {
            type_text(&self.sheet, PASSWORD);
            press(&self.sheet, Key::Return);
        }
    }

    /// The system does not ask any more, and the page stays.
    fn end_asking(&self, state: &str) {
        let (state, facts) = case(state);
        let view = unlock_view::view(&self.speech.lang, state, &facts);
        show(&self.sheet, &self.speech, &view);
        self.data().set_asking(false);
        wait(5);
    }

    /// The word that shows what was typed into the field with this name.
    fn show_word(&self, field: &str) -> ElementHandle {
        let name = format!("{}, {}", self.say("show"), self.say(field));
        part(&self.sheet, AccessibleRole::Button, &name)
    }

    fn button(&self, key: &str) -> ElementHandle {
        part(&self.sheet, AccessibleRole::Button, &self.say(key))
    }

    /// What the feature does while the key is computed and after it.
    fn answer(&self, wrong: &str) {
        self.data().invoke_start_check();
        wait(1);
        self.data().invoke_end_check(wrong.into());
        wait(1);
    }

    fn reads(&self, text: &str) -> bool {
        labels(&self.sheet, AccessibleRole::Text)
            .iter()
            .any(|read| read == text)
    }

    /// What a screen reader says by itself, without the focus being there.
    fn announced(&self) -> Vec<String> {
        all(&self.sheet, AccessibleRole::Text)
            .iter()
            .filter(|part| {
                part.accessible_live_region()
                    .is_some_and(|live| live != AccessibleLiveness::Off)
            })
            .filter_map(|part| part.accessible_label())
            .map(String::from)
            .collect()
    }

    fn focused(&self) -> String {
        let subject = self.sheet.global::<Describe>().get_subject();
        subject.help.label.into()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.take()
    }
}

const NOTHING: [&str; 0] = [];

#[test]
fn a_locked_history_starts_in_the_field_and_says_that_nothing_is_recorded() {
    let fixture = Fixture::new();
    fixture.show("locked");
    assert_eq!(fixture.focused(), "Password");
    assert!(fixture.reads("Nothing you copy is recorded until the history is open."));

    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), NOTHING);
    assert!(fixture.reads("Type a password."));

    type_text(&fixture.sheet, PASSWORD);
    assert!(!fixture.reads("Type a password."));
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["unlock the password"]);
    let unlock = part(&fixture.sheet, AccessibleRole::Button, "Unlock");
    click(&fixture.sheet, &unlock);
    assert_eq!(fixture.calls(), ["unlock the password"]);

    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["closed"]);
}

#[test]
fn a_password_is_sent_once_and_the_page_stays_usable() {
    let fixture = Fixture::new();
    fixture.show("locked");
    type_text(&fixture.sheet, PASSWORD);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["unlock the password"]);
    fixture.data().invoke_start_check();
    wait(1);
    assert!(fixture.reads("Checking the password."));

    press(&fixture.sheet, Key::Return);
    let unlock = part(&fixture.sheet, AccessibleRole::Button, "Unlock");
    assert_eq!(unlock.accessible_enabled(), Some(false));
    click(&fixture.sheet, &unlock);
    assert_eq!(fixture.calls(), NOTHING);

    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["closed"]);
}

/// What the password was typed for goes on, so a step back would only look like one.
#[test]
fn nobody_steps_back_while_the_password_is_checked() {
    let fixture = Fixture::new();
    for (state, back) in [("locked", "forgot"), ("off", "back"), ("change", "back")] {
        fixture.show(state);
        type_text(&fixture.sheet, OTHER);
        fixture.data().invoke_start_check();
        wait(1);
        let button = fixture.button(back);
        assert_eq!(button.accessible_enabled(), Some(false), "{state}");
        click(&fixture.sheet, &button);
        assert_eq!(fixture.calls(), NOTHING);
        press(&fixture.sheet, Key::Escape);
        let wanted: &[&str] = if state == "locked" { &["closed"] } else { &[] };
        assert_eq!(fixture.calls(), wanted, "{state}");

        fixture.answer(&fixture.say("wrong"));
        press(&fixture.sheet, Key::Escape);
        let wanted = if state == "locked" { "closed" } else { "back" };
        assert_eq!(fixture.calls(), [wanted]);
    }

    // Here the login opened the history, so no field asks for the present password.
    fixture.show("change-login");
    for _ in 0..2 {
        type_text(&fixture.sheet, PASSWORD);
        press(&fixture.sheet, Key::Return);
    }
    assert_eq!(fixture.calls(), ["change nothing to the password"]);
    fixture.data().invoke_start_check();
    wait(1);
    assert!(fixture.reads("Checking the password."));
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), NOTHING);
}

/// Two clicks or two times Enter, the second on what the first one has just brought up.
#[test]
fn a_page_that_has_just_appeared_takes_no_click_and_no_enter() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    fixture.leads.replace(vec![
        ("ask-aside", "aside"),
        ("encrypt the password", "encrypted"),
        ("more", "failed-backups"),
        ("back", "home"),
    ]);

    // The first call leads to the second page, where the button would do something else.
    for (state, first, then, wanted) in [
        ("key-missing", "shut.aside", "aside.yes", "start-new"),
        ("locked", "forgot", "back", "back"),
    ] {
        fixture.show(state);
        click(sheet, &fixture.button(first));
        assert_eq!(fixture.calls(), ["ask-aside"]);
        click(sheet, &fixture.button(then));
        wait(400);
        click(sheet, &fixture.button(then));
        assert_eq!(fixture.calls(), NOTHING);
        pause();
        click(sheet, &fixture.button(then));
        assert_eq!(fixture.calls(), [wanted]);
    }

    fixture.show("on");
    for _ in 0..2 {
        type_text(sheet, PASSWORD);
        press(sheet, Key::Return);
    }
    assert_eq!(fixture.calls(), ["encrypt the password"]);
    assert_eq!(fixture.focused(), "Done");
    press(sheet, Key::Return);
    press(sheet, " ");
    assert_eq!(fixture.calls(), NOTHING);
    pause();
    // The page stays and only its words change.
    press(sheet, Key::Tab);
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), ["more"]);
    let again = part(sheet, AccessibleRole::Button, "Delete 2 backups");
    click(sheet, &again);
    assert_eq!(fixture.calls(), NOTHING);
    pause();
    press(sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["back"]);

    assert_eq!(fixture.focused(), "Unlock the history with your login");
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), NOTHING);
    pause();
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), ["login true"]);
}

#[test]
fn a_password_can_be_typed_as_soon_as_its_field_appears() {
    let fixture = Fixture::new();
    fixture.appear("locked");
    let (start, end) = PASSWORD.split_at(PASSWORD.rfind(' ').unwrap() + 1);
    // With its blanks, which mean nothing else in a field.
    type_text(&fixture.sheet, start);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), NOTHING);
    pause();
    type_text(&fixture.sheet, end);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["unlock the password"]);
}

#[test]
fn a_held_enter_sends_nothing_again() {
    let fixture = Fixture::new();
    fixture.show("locked");
    type_text(&fixture.sheet, PASSWORD);
    let text = SharedString::from(Key::Return);
    send(
        &fixture.sheet,
        WindowEvent::KeyPressRepeated { text: text.clone() },
    );
    assert_eq!(fixture.calls(), NOTHING);
    send(&fixture.sheet, WindowEvent::KeyPressed { text });
    assert_eq!(fixture.calls(), ["unlock the password"]);
}

#[test]
fn a_wrong_password_is_marked_so_that_typing_replaces_it() {
    let fixture = Fixture::new();
    fixture.show("wrong");
    let wrong = fixture.say("wrong");
    assert!(fixture.reads(&wrong));
    assert_eq!(fixture.focused(), "Password");
    let field = part(&fixture.sheet, AccessibleRole::TextInput, "Password");
    let description = field.accessible_description().unwrap();
    assert!(description.contains(&wrong), "{description}");

    type_text(&fixture.sheet, PASSWORD);
    assert!(!fixture.reads(&wrong));
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["unlock the password"]);

    // The same answer a second time.
    fixture.answer(&wrong);
    assert!(fixture.reads(&wrong));
}

#[test]
fn an_answer_does_not_replace_what_was_typed_meanwhile() {
    let fixture = Fixture::new();
    fixture.show("checking");
    press_control(&fixture.sheet, 'a');
    let (start, end) = PASSWORD.split_at(5);
    type_text(&fixture.sheet, start);
    fixture.data().invoke_end_check(fixture.say("wrong").into());
    wait(1);
    type_text(&fixture.sheet, end);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["unlock the password"]);
}

#[test]
fn a_right_password_does_not_stay_in_the_field() {
    let fixture = Fixture::new();
    type Way = fn(&Fixture);
    let ways: [Way; 5] = [
        |fixture| fixture.answer(""),
        |fixture| fixture.sheet.invoke_open(),
        |fixture| fixture.data().invoke_leave(),
        |fixture| press(&fixture.sheet, Key::Escape),
        |fixture| fixture.sheet.global::<Passwords>().invoke_wipe(),
    ];
    for way in ways {
        fixture.show("locked");
        type_text(&fixture.sheet, PASSWORD);
        way(&fixture);
        wait(5);
        press(&fixture.sheet, Key::Return);
        let calls = fixture.calls();
        assert!(calls.iter().all(|call| call == "closed"), "{calls:?}");
    }
}

#[test]
fn nothing_brings_a_wiped_password_back() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    let undo = || press_control(sheet, 'z');
    let redo = || {
        press_with(sheet, &[Key::Control, Key::Shift], 'z');
        press_control(sheet, 'y');
    };
    // By hand, so that there is nothing left for the screen to take away.
    let by_letters = || (0..PASSWORD.len()).for_each(|_| press(sheet, Key::Backspace));
    let at_once = || {
        press_control(sheet, 'a');
        press(sheet, Key::Backspace);
    };
    let nothing = || ();
    type Way<'a> = (&'a dyn Fn(), &'a dyn Fn());
    let ways: [Way; 4] = [
        (&nothing, &undo),
        (&by_letters, &undo),
        (&at_once, &undo),
        (&undo, &redo),
    ];
    for state in ["locked", "off"] {
        for (n, (before, after)) in ways.iter().enumerate() {
            fixture.show(state);
            type_text(sheet, PASSWORD);
            before();
            fixture.data().invoke_leave();
            wait(60_000);
            sheet.invoke_open();
            wait(5);
            // After each step, because one more would take the password away again.
            for _ in 0..3 {
                after();
                press(sheet, Key::Return);
            }
            assert_eq!(fixture.calls(), NOTHING, "{state}, way {n}");
        }
    }
}

#[test]
fn a_screen_reader_hears_neither_the_password_nor_its_length() {
    let fixture = Fixture::new();
    fixture.show("locked");
    assert!(handed_to_the_system(&fixture.sheet).is_empty());
    type_text(&fixture.sheet, PASSWORD);

    let dots: String = PASSWORD.chars().map(|_| '\u{25cf}').collect();
    let is_quiet = || {
        assert!(handed_to_the_system(&fixture.sheet).is_empty());
        let told = told(&fixture.sheet);
        assert!(told.iter().any(|text| text == "Password"));
        for text in told {
            assert!(!text.contains(PASSWORD) && !text.contains(&dots));
            assert!(text != PASSWORD.len().to_string().as_str());
        }
    };
    is_quiet();
    click(&fixture.sheet, &fixture.show_word("password"));
    is_quiet();

    // It may still write into the field.
    let field = part(&fixture.sheet, AccessibleRole::TextInput, "Password");
    field.set_accessible_value(OTHER);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["unlock the other one"]);
}

#[test]
fn a_password_can_be_pasted_but_not_copied() {
    let fixture = Fixture::new();
    fixture.show("locked");
    type_text(&fixture.sheet, OTHER);
    let copied = |keys: &[char]| {
        for key in keys {
            press_control(&fixture.sheet, *key);
        }
        fixture.sheet.set_other("".into());
        fixture.sheet.invoke_focus_other();
        wait(1);
        press_control(&fixture.sheet, 'v');
        fixture.sheet.get_other()
    };
    assert!(copied(&['a', 'c']).is_empty());
    let field = part(&fixture.sheet, AccessibleRole::TextInput, "Password");
    click(&fixture.sheet, &field);
    assert!(copied(&['a', 'x']).is_empty());
    click(&fixture.sheet, &fixture.show_word("password"));
    assert!(copied(&['a', 'c', 'x']).is_empty());

    fixture.sheet.set_other(PASSWORD.into());
    fixture.sheet.invoke_focus_other();
    wait(1);
    press_control(&fixture.sheet, 'a');
    press_control(&fixture.sheet, 'c');
    click(&fixture.sheet, &field);
    press_control(&fixture.sheet, 'a');
    press_control(&fixture.sheet, 'v');
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["unlock the password"]);
}

fn alone() -> Alone {
    i_slint_backend_testing::init_no_event_loop();
    let help = |label: &str| Help {
        label: label.into(),
        ..Help::default()
    };
    let alone = Alone::new().unwrap();
    alone.set_help(help("Password"));
    alone.set_show_help(help("Show"));
    alone.show().unwrap();
    send(&alone, WindowEvent::WindowActiveChanged(true));
    press(&alone, Key::Tab);
    type_text(&alone, PASSWORD);
    assert!(alone.get_typed() == PASSWORD);
    alone
}

#[test]
fn a_shown_password_is_hidden_again_by_itself() {
    let alone = alone();
    let show = part(&alone, AccessibleRole::Button, "Show, Password");
    let turn_on = || {
        assert!(!alone.get_shown());
        assert_eq!(show.accessible_checked(), Some(false));
        click(&alone, &show);
        assert!(alone.get_shown());
        assert_eq!(show.accessible_checked(), Some(true));
        wait(14_900);
        assert!(alone.get_shown());
    };
    turn_on();
    wait(200);

    turn_on();
    click(&alone, &show);

    // Every time gets the whole time.
    turn_on();
    press(&alone, "x");

    turn_on();
    alone.invoke_focus_other();
    wait(5);

    // The word brings the focus along, or nothing would hide the text when it leaves.
    turn_on();
    alone.invoke_focus_other();
    wait(5);
    assert!(!alone.get_shown());
    show.invoke_accessible_default_action();
    wait(5);
    assert!(alone.get_shown());
    alone.invoke_focus_other();
    wait(5);

    turn_on();
    alone.set_busy("Checking".into());
    wait(1);
    alone.set_busy("".into());

    turn_on();
    send(&alone, WindowEvent::WindowActiveChanged(false));
    assert!(!alone.get_shown());
    send(&alone, WindowEvent::WindowActiveChanged(true));

    turn_on();
    alone.global::<Passwords>().invoke_wipe();
    wait(1);
    assert!(!alone.get_shown());
    assert!(alone.get_typed().is_empty());
}

#[test]
fn the_word_can_be_worked_with_the_keyboard() {
    let alone = alone();
    press(&alone, Key::Tab);
    press(&alone, " ");
    assert!(alone.get_shown());
    let text = SharedString::from(" ");
    send(&alone, WindowEvent::KeyPressRepeated { text });
    assert!(alone.get_shown());
    press(&alone, Key::Return);
    assert!(!alone.get_shown());
}

#[test]
fn a_history_that_stays_shut_says_why_and_can_be_tried_again() {
    let fixture = Fixture::new();
    for state in SHUT {
        fixture.show(state);
        assert!(
            fixture.reads(&fixture.say(&format!("shut.{state}"))),
            "{state}"
        );
        assert!(fixture.reads(&fixture.say("not-recording")), "{state}");
        assert_eq!(fixture.focused(), "Try again");
        press(&fixture.sheet, Key::Return);
        press(&fixture.sheet, Key::Escape);
        assert_eq!(fixture.calls(), ["again", "closed"]);
        // There is no password to ask for.
        assert!(all(&fixture.sheet, AccessibleRole::TextInput).is_empty());
    }
}

/// While "Try again" opens the history, a click may not set it aside.
#[test]
fn nothing_else_begins_while_something_runs() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    let mut free = Vec::new();
    for (state, keys) in [
        ("damaged", ["shut.aside", "shut.again"].as_slice()),
        (
            "key-missing-copy",
            &["shut.use-copy", "shut.aside", "shut.again"],
        ),
        ("touch-id", &["presence.use", "forgot", "unlock"]),
        ("gone", &["shut.again", "forgot", "aside.yes"]),
        ("all-gone", &["shut.backup", "aside.yes", "shut.again"]),
        ("aside", &["back", "aside.yes"]),
        ("readable", &["readable.go-on", "readable.encrypt"]),
        ("key-lost", &["shut.folder", "shut.again", "off.start"]),
        ("failed-damaged", &["back", "shut.aside"]),
        ("home-touch-id", &["change.start", "home.off"]),
    ] {
        fixture.show(state);
        fixture.data().invoke_start_check();
        wait(1);
        for key in keys {
            let button = fixture.button(key);
            click(sheet, &button);
            button.invoke_accessible_default_action();
            if button.accessible_enabled() != Some(false) || !fixture.calls().is_empty() {
                free.push(format!("{state} {key}"));
            }
        }
        for switch in all(sheet, AccessibleRole::Switch) {
            switch.invoke_accessible_default_action();
        }
        press(sheet, Key::Return);
        if !fixture.calls().is_empty() {
            free.push(format!("{state} Enter"));
        }
        fixture.data().invoke_end_check("".into());
        wait(1);
        let button = fixture.button(keys[0]);
        assert_eq!(button.accessible_enabled(), Some(true), "{state}");
    }
    assert_eq!(free, NOTHING);

    fixture.show("encrypted");
    let delete = part(sheet, AccessibleRole::Button, "Delete 5 backups");
    click(sheet, &delete);
    fixture.data().invoke_start_check();
    wait(1);
    click(sheet, &delete);
    click(sheet, &fixture.button("done"));
    press(sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["more"]);
}

#[test]
fn a_new_password_is_hidden_while_the_present_one_is_checked() {
    let fixture = Fixture::new();
    for state in ["change", "change-login"] {
        fixture.show(state);
        type_text(&fixture.sheet, PASSWORD);
        let show = fixture.show_word("change.new");
        click(&fixture.sheet, &show);
        assert_eq!(show.accessible_checked(), Some(true), "{state}");
        fixture.data().invoke_start_check();
        wait(1);
        assert_eq!(show.accessible_checked(), Some(false), "{state}");
        fixture.data().invoke_end_check("".into());
        wait(1);
    }
}

/// Or the first of the two fields would be set, and nobody compared it with the second one again.
#[test]
fn a_new_password_stays_as_it_is_while_something_else_is_asked() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    let names = ["change.new", "on.repeat"];
    for (state, asks) in [
        ("change", false),
        ("change-login", false),
        ("change-touch-id", true),
    ] {
        fixture.show(state);
        if state == "change" {
            type_text(sheet, OTHER);
            press(sheet, Key::Return);
        }
        fixture.type_twice();
        let sent = fixture.calls();
        if asks {
            fixture.data().set_asking(true);
        } else {
            fixture.data().invoke_start_check();
        }
        wait(5);
        for name in names {
            let field = part(sheet, AccessibleRole::TextInput, &fixture.say(name));
            assert_eq!(field.accessible_read_only(), Some(true), "{state} {name}");
            field.set_accessible_value(OTHER);
            click(sheet, &field);
            assert_eq!(fixture.focused(), fixture.say(name));
            type_text(sheet, "x");
            press(sheet, Key::Backspace);
            press(sheet, Key::Backspace);
        }
        if asks {
            fixture.data().set_asking(false);
        } else {
            fixture.data().invoke_end_check(fixture.say("wrong").into());
        }
        wait(5);
        if state == "change" {
            type_text(sheet, OTHER);
        }
        click(sheet, &fixture.button("change.start"));
        // Both fields hold what they held before, or it would not be sent.
        assert_eq!(fixture.calls(), sent, "{state}");
        let field = part(sheet, AccessibleRole::TextInput, &fixture.say(names[1]));
        click(sheet, &field);
        type_text(sheet, "x");
        click(sheet, &fixture.button("change.start"));
        assert!(fixture.reads(&fixture.say("differ")), "{state}");
        assert_eq!(fixture.calls(), NOTHING, "{state}");
    }
}

#[test]
fn a_damaged_history_can_be_replaced_and_what_it_leaves_can_be_read() {
    let fixture = Fixture::new();
    fixture.leads.replace(vec![("more", "aside-readable")]);
    fixture.show("failed-full");
    assert_eq!(labels(&fixture.sheet, AccessibleRole::Button), ["Back"]);
    fixture.show("failed-damaged");
    assert!(fixture.reads(&fixture.say("fail.damaged")));
    click(&fixture.sheet, &fixture.button("shut.aside"));
    assert_eq!(fixture.calls(), ["more"]);
    assert!(fixture.reads(&fixture.say("aside.question")));
    assert!(fixture.reads(&fixture.say("aside.readable")));
}

#[test]
fn a_new_history_is_never_the_first_choice() {
    let fixture = Fixture::new();
    fixture.show("key-missing");
    press(&fixture.sheet, Key::Backtab);
    assert_eq!(fixture.focused(), "Start a new history\u{2026}");
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Backtab);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["ask-aside", "open-folder"]);
    // It would only bring the same trouble again.
    fixture.show("newer");
    assert_eq!(
        labels(&fixture.sheet, AccessibleRole::Button),
        ["Open the folder", "Try again"]
    );

    fixture.show("aside");
    assert_eq!(fixture.focused(), "Back");
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["back", "back"]);
    press(&fixture.sheet, Key::Tab);
    press(&fixture.sheet, " ");
    assert_eq!(fixture.calls(), ["start-new"]);
}

#[test]
fn the_login_is_off_until_a_person_turns_it_on() {
    let fixture = Fixture::new();
    let name = "Unlock the history with your login";
    // Nothing is decided about it while the password is set.
    fixture.show("on");
    assert!(all(&fixture.sheet, AccessibleRole::Switch).is_empty());

    fixture.show("home");
    let login = part(&fixture.sheet, AccessibleRole::Switch, name);
    assert_eq!(login.accessible_checked(), Some(false));
    let about = login.accessible_description().unwrap();
    assert!(about.contains("anyone who can log in as you"), "{about}");
    assert_eq!(fixture.focused(), name);
    press(&fixture.sheet, " ");
    assert_eq!(fixture.calls(), ["login true"]);

    let why = fixture.say("home.login-failed");
    fixture.data().set_login_problem(why.as_str().into());
    wait(1);
    let login = part(&fixture.sheet, AccessibleRole::Switch, name);
    let about = login.accessible_description().unwrap();
    assert!(about.ends_with(&why), "{about}");

    press(&fixture.sheet, Key::Tab);
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Tab);
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["open Change", "open Off", "closed"]);
}

#[test]
fn encryption_needs_the_same_password_twice() {
    let fixture = Fixture::new();
    // High enough for the button at the end of the page, which is clicked without scrolling.
    let size = LogicalSize::new(720.0, 800.0);
    fixture.sheet.window().set_size(size);
    fixture.show("on");
    for key in ["on.about", "on.not-protected", "on.forget"] {
        assert!(fixture.reads(&fixture.say(key)), "{key}");
    }
    assert!(fixture.reads(
        "5 earlier backups in /Volumes/Backups can be read without a password. They stay like that until you delete them."
    ));
    // Setting them aside promised that nothing is lost.
    assert!(
        fixture.reads("1 damaged history that was set aside is deleted for good when you encrypt.")
    );
    assert_eq!(fixture.focused(), "Password");
    let start = part(
        &fixture.sheet,
        AccessibleRole::Button,
        "Encrypt the history",
    );
    click(&fixture.sheet, &start);
    assert!(fixture.reads("Type a password."));

    type_text(&fixture.sheet, PASSWORD);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.focused(), "The same password again");
    type_text(&fixture.sheet, OTHER);
    press(&fixture.sheet, Key::Return);
    assert!(fixture.reads(&fixture.say("differ")));
    assert_eq!(fixture.calls(), NOTHING);
    // The marked text is replaced.
    type_text(&fixture.sheet, PASSWORD);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["encrypt the password"]);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), NOTHING);
    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["back"]);
}

#[test]
fn a_new_password_that_cannot_be_one_stays_in_the_field() {
    let fixture = Fixture::new();
    fixture.show("on");
    let fine = Rc::new(Cell::new(false));
    let (is_fine, log) = (fine.clone(), fixture.calls.clone());
    fixture.data().on_encrypt(move |_| {
        log.borrow_mut().push("encrypt".into());
        SharedString::from(if is_fine.get() {
            ""
        } else {
            "Type a password."
        })
    });
    for _ in 0..2 {
        type_text(&fixture.sheet, "  ");
        press(&fixture.sheet, Key::Return);
    }
    assert_eq!(fixture.calls(), ["encrypt"]);
    assert!(fixture.reads("Type a password."));
    assert_eq!(fixture.focused(), "Password");
}

#[test]
fn nothing_stops_the_running_work() {
    let fixture = Fixture::new();
    fixture.show("on");
    fixture.show("running");
    assert!(fixture.reads(&fixture.say("running.later")));
    assert!(all(&fixture.sheet, AccessibleRole::Button).is_empty());
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), NOTHING);
    assert!(
        fixture.sheet.get_escapes() == 1,
        "Esc did not reach the frame"
    );
}

/// A readable copy that could not be deleted. Without the login there may be no locked page to say it.
#[test]
fn a_readable_copy_is_named_wherever_it_can_be_left() {
    let fixture = Fixture::new();
    let words = fixture.say("plain-copy");
    assert!(words.contains(COPY));
    for state in ["home-copy", "encrypted-copy", "failed-copy"] {
        fixture.show(state);
        // At home the backups follow in the same notice.
        let announced = fixture.announced();
        assert!(
            announced.iter().any(|text| text.starts_with(&words)),
            "{state}"
        );
    }
    // The encrypted history may never open again.
    for state in [
        "login-refused",
        "key-missing-copy",
        "home-password-damaged",
        "failed-still-lost",
    ] {
        fixture.show(state);
        assert!(fixture.reads(&fixture.say("shut.plain-copy")), "{state}");
    }
    // Hoardling does not delete this one.
    fixture.show("home-copy-aside");
    assert!(fixture.reads(&fixture.say("aside-copy")));
}

/// It brings clips back, and a new history does not. But Enter out of habit must not turn the
/// encryption off.
#[test]
fn a_readable_copy_is_the_first_choice_where_the_key_is_lost_but_not_that_of_enter() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    // The same page without the button, and with it.
    for before in ["key-missing", "home"] {
        fixture.show(before);
        fixture.show("key-missing-copy");
        assert!(fixture.reads(&fixture.say("shut.copy-is-older")));
        let use_copy = fixture.say("shut.use-copy");
        assert_eq!(
            labels(sheet, AccessibleRole::Button),
            [
                &use_copy,
                "Open the folder",
                "Start a new history\u{2026}",
                "Try again"
            ]
        );
        let below = |key: &str| fixture.button(key).absolute_position().y;
        assert!(below("shut.aside") > below("shut.use-copy"));
        assert_eq!(fixture.focused(), "Try again", "after {before}");
        press(sheet, Key::Return);
        // The frame asks for the focus again.
        press(sheet, Key::Tab);
        sheet.invoke_open();
        wait(5);
        pause();
        assert_eq!(fixture.focused(), "Try again");
        for key in ["shut.use-copy", "shut.aside", "shut.again"] {
            click(sheet, &fixture.button(key));
        }
        assert_eq!(fixture.calls(), ["again", "use-copy", "ask-aside", "again"]);
    }

    // It was damaged. The page stays, and the button that had the focus goes.
    fixture.show("key-missing-copy");
    for _ in 0..3 {
        press(sheet, Key::Backtab);
    }
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), ["use-copy"]);
    fixture.end_asking("key-missing-copy-failed");
    pause();
    assert!(fixture.reads(&fixture.say("shut.copy-failed")));
    assert_eq!(fixture.focused(), "Try again");
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), ["again"]);

    fixture.show("aside-copy");
    assert!(fixture.reads(&fixture.say("aside.copy")));
    assert_eq!(fixture.focused(), "Back");
}

#[test]
fn a_lost_history_can_come_back_before_a_new_one_begins() {
    let fixture = Fixture::new();
    fixture.show("gone");
    for key in ["gone", "gone-backup", "gone-new", "not-recording"] {
        assert!(fixture.reads(&fixture.say(key)), "{key}");
    }
    assert!(fixture.say("gone-backup").contains(HISTORY));
    assert_eq!(
        labels(&fixture.sheet, AccessibleRole::Button),
        [
            "Open the folder",
            "Try again",
            "Show, Password",
            "I forgot the password",
            "Start a new history"
        ]
    );
    click(&fixture.sheet, &fixture.button("shut.folder"));
    click(&fixture.sheet, &fixture.button("shut.again"));
    assert_eq!(fixture.calls(), ["open-folder", "again"]);
}

/// Then there is nothing that a question could be about, and no password that something could check.
#[test]
fn a_history_that_is_gone_with_its_key_file_is_not_replaced_unasked() {
    let fixture = Fixture::new();
    fixture.show("all-gone");
    for key in ["all-gone", "all-gone-new", "not-recording"] {
        assert!(fixture.reads(&fixture.say(key)), "{key}");
    }
    assert!(fixture.say("all-gone").contains(HISTORY));
    assert!(all(&fixture.sheet, AccessibleRole::TextInput).is_empty());
    assert_eq!(
        labels(&fixture.sheet, AccessibleRole::Button),
        [
            "Choose a backup\u{2026}",
            "Start a new history",
            "Try again"
        ]
    );
    assert_eq!(fixture.focused(), "Try again");
    press(&fixture.sheet, Key::Return);
    click(&fixture.sheet, &fixture.button("shut.backup"));
    click(&fixture.sheet, &fixture.button("aside.yes"));
    press(&fixture.sheet, Key::Escape);
    assert_eq!(
        fixture.calls(),
        ["again", "choose-backup", "start-new", "closed"]
    );
}

#[test]
fn nothing_is_recorded_into_a_readable_backup_unasked() {
    let fixture = Fixture::new();
    fixture.show("readable");
    for key in ["readable.about", "readable.choose"] {
        assert!(fixture.reads(&fixture.say(key)), "{key}");
    }
    // Enter leads to a page where nothing has happened yet.
    assert_eq!(fixture.focused(), fixture.say("readable.encrypt"));
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["open On", "closed"]);
    press(&fixture.sheet, Key::Backtab);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["go-on"]);
}

#[test]
fn a_lost_key_file_leaves_one_way_out_that_needs_no_password() {
    let fixture = Fixture::new();
    fixture.show("key-lost");
    for key in ["home.key-lost", "home.key-lost-way-out"] {
        assert!(fixture.reads(&fixture.say(key)), "{key}");
    }
    assert!(all(&fixture.sheet, AccessibleRole::Switch).is_empty());
    assert!(all(&fixture.sheet, AccessibleRole::TextInput).is_empty());
    // Enter does not make the history readable by accident.
    assert_eq!(fixture.focused(), "Open the folder");
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["open-folder", "closed"]);
    // The right key file can be back.
    press(&fixture.sheet, Key::Tab);
    assert_eq!(fixture.focused(), "Try again");
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Tab);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["again", "decrypt nothing"]);
}

/// The history did not open again, and only the program still has the key.
#[test]
fn the_last_key_is_tried_again() {
    let fixture = Fixture::new();
    fixture.show("failed-last-key");
    for key in ["fail.in-use", "fail.last-key", "not-recording"] {
        assert!(fixture.reads(&fixture.say(key)), "{key}");
    }
    let buttons = labels(&fixture.sheet, AccessibleRole::Button);
    assert_eq!(buttons, ["Try again"]);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["back"]);
}

/// Nothing can check the present one then.
#[test]
fn a_damaged_password_is_not_asked_for() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    fixture.show("home-password-damaged");
    assert!(fixture.reads(&fixture.say("home.password-damaged")));

    fixture.show("change-password-damaged");
    assert!(fixture.reads(&fixture.say("change.password-damaged")));
    assert_eq!(
        labels(sheet, AccessibleRole::TextInput),
        ["New password", "The same password again"]
    );
    fixture.type_twice();
    assert_eq!(fixture.calls(), ["change nothing to the password"]);

    fixture.show("off-password-damaged");
    assert!(fixture.reads(&fixture.say("change.password-damaged")));
    assert!(all(sheet, AccessibleRole::TextInput).is_empty());
    // Nobody is asked for anything, so Enter does not do it by accident.
    assert_eq!(fixture.focused(), "Back");
    press(sheet, Key::Tab);
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), ["decrypt nothing"]);
}

#[test]
fn the_password_counts_while_the_system_asks_for_the_person() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    fixture.show("touch-id");
    assert_eq!(fixture.focused(), "Password");
    let button = part(sheet, AccessibleRole::Button, "Use Touch ID");
    click(sheet, &button);
    assert_eq!(fixture.calls(), ["use-presence"]);

    fixture.data().set_asking(true);
    wait(5);
    assert!(
        fixture
            .announced()
            .contains(&"Touch ID is waiting for you.".into())
    );
    assert!(!fixture.reads(&fixture.say("locked")));
    assert_eq!(button.accessible_enabled(), Some(false));
    click(sheet, &button);
    assert_eq!(fixture.calls(), NOTHING);
    type_text(sheet, PASSWORD);
    // The person said no. What was typed meanwhile stays.
    fixture.end_asking("touch-id");
    assert!(fixture.reads(&fixture.say("locked")));
    assert_eq!(button.accessible_enabled(), Some(true));
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), ["unlock the password"]);

    for (state, why, stays) in [
        ("touch-id-not-now", "presence.touch-id.not-now", true),
        ("hello-not-now", "presence.windows-hello.not-now", true),
        ("touch-id-failed", "presence.failed", true),
        ("touch-id-gone", "presence.touch-id.gone", false),
        ("hello-gone", "presence.windows-hello.gone", false),
    ] {
        fixture.show("touch-id-asks");
        fixture.end_asking(state);
        let mut why = fixture.say(why);
        if state.ends_with("-not-now") {
            why = format!("{why} {}", fixture.say("presence.password-works"));
        }
        assert!(fixture.announced().contains(&why), "{state}");
        assert_eq!(fixture.focused(), "Password", "{state}");
        let buttons = labels(sheet, AccessibleRole::Button);
        let offers = buttons.iter().any(|label| label.starts_with("Use "));
        assert_eq!(offers, stays, "{state}");
    }
    // Neither for a new history nor without a reader.
    for state in ["locked", "gone"] {
        fixture.show(state);
        let buttons = labels(sheet, AccessibleRole::Button);
        assert!(!buttons.iter().any(|label| label.starts_with("Use")));
    }
}

#[test]
fn the_reader_is_offered_only_where_there_is_one() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    let one_way = fixture.say("home.one-way");
    fixture.show("home");
    assert_eq!(all(sheet, AccessibleRole::Switch).len(), 1);
    assert!(!fixture.reads(&one_way));

    fixture.show("home-hello");
    let hello = part(sheet, AccessibleRole::Switch, "Unlock with Windows Hello");
    assert_eq!(hello.accessible_checked(), Some(true));
    let about = hello.accessible_description().unwrap();
    assert!(
        about.contains("whoever knows the PIN can open it"),
        "{about}"
    );
    press(sheet, Key::Tab);
    press(sheet, " ");
    assert_eq!(fixture.calls(), ["presence false"]);

    fixture.show("home-touch-id");
    assert!(fixture.reads(&one_way));
    press(sheet, Key::Tab);
    assert_eq!(fixture.focused(), "Unlock with Touch ID");
    press(sheet, " ");
    assert_eq!(fixture.calls(), ["presence true"]);
    fixture.data().set_asking(true);
    wait(1);
    assert!(fixture.reads("Touch ID is waiting for you."));
    press(sheet, " ");
    for switch in all(sheet, AccessibleRole::Switch) {
        assert_eq!(switch.accessible_enabled(), Some(false));
        switch.invoke_accessible_default_action();
    }
    click(sheet, &fixture.button("home.off"));
    assert_eq!(fixture.calls(), NOTHING);

    fixture.end_asking("home-touch-id-failed");
    let touch_id = part(sheet, AccessibleRole::Switch, "Unlock with Touch ID");
    assert_eq!(touch_id.accessible_checked(), Some(false));
    let about = touch_id.accessible_description().unwrap();
    assert!(about.ends_with("That did not work. Try again."), "{about}");
}

#[test]
fn who_came_in_with_the_reader_is_asked_by_it_and_can_still_use_the_password() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    let enough = fixture.say("change.presence-is-enough");
    fixture.show("change-touch-id");
    assert!(fixture.reads(&enough));
    assert_eq!(fixture.focused(), "New password");
    fixture.type_twice();
    assert_eq!(fixture.calls(), ["change nothing to the password"]);
    fixture.data().set_asking(true);
    wait(5);
    press(sheet, Key::Return);
    let start = fixture.button("change.start");
    assert_eq!(start.accessible_enabled(), Some(false));
    click(sheet, &start);
    assert_eq!(fixture.calls(), NOTHING);

    fixture.end_asking("change-touch-id-failed");
    assert!(fixture.reads(&fixture.say("presence.failed")));
    assert!(!fixture.reads(&enough));
    assert_eq!(fixture.focused(), "Present password");
    type_text(sheet, OTHER);
    // The page says something new, so it holds Enter back like a new one.
    pause();
    // The new password is still in its fields.
    for _ in 0..3 {
        press(sheet, Key::Return);
    }
    assert_eq!(fixture.calls(), ["change the other one to the password"]);

    fixture.show("off-touch-id");
    assert!(all(sheet, AccessibleRole::TextInput).is_empty());
    assert_eq!(fixture.focused(), "Back");
    press(sheet, Key::Tab);
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), ["decrypt nothing"]);
    fixture.data().set_asking(true);
    wait(5);
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), NOTHING);
    fixture.end_asking("off");
    assert_eq!(fixture.focused(), "Password");
}

/// The answer of the system can come hours later or never.
#[test]
fn stepping_back_from_a_question_leaves_home_free() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    fixture.show("change-touch-id-asks");
    fixture.calls();
    let mut questions = Questions::default();
    assert!(questions.ask());
    assert!(fixture.data().get_asking() == questions.is_open());
    press(sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["back"]);
    // What the app does then.
    questions.end();
    fixture.show("home-touch-id");
    fixture.data().set_asking(questions.is_open());
    wait(5);

    assert!(!questions.answer());
    assert!(fixture.reads(&fixture.say("home.is-on")));
    for switch in all(sheet, AccessibleRole::Switch) {
        assert_eq!(switch.accessible_enabled(), Some(true));
    }
    click_at(sheet, beginning(&fixture.button("change.start")));
    assert_eq!(fixture.calls(), ["open Change"]);
}

/// The app fills a new page while the system still asks: "I forgot the password" beside the question of
/// Touch ID, or a password that found the history shut.
#[test]
fn a_question_of_the_system_hides_no_other_sentence_than_that_of_its_page() {
    let fixture = Fixture::new();
    let mut hidden = Vec::new();
    for (state, first) in [
        ("aside", "aside.question"),
        ("readable", "readable.about"),
        ("key-damaged", "shut.key-damaged"),
        ("gone", "gone"),
        ("key-lost", "home.key-lost"),
    ] {
        fixture.show("touch-id-asks");
        fixture.show(state);
        assert!(fixture.data().get_asking());
        if !fixture.reads(&fixture.say(first)) {
            hidden.push(first);
        }
    }
    assert_eq!(hidden, NOTHING);
}

/// The sentence about a damaged password comes first there, so the two that start the pause stay the
/// same.
#[test]
fn a_reader_that_comes_late_takes_no_click_beside_a_damaged_password() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    fixture.show("home-password-damaged");
    let (state, mut facts) = case("home-password-damaged");
    facts.reader = Some(Reader::TouchId);
    let view = unlock_view::view(&fixture.speech.lang, state, &facts);
    show(sheet, &fixture.speech, &view);
    wait(5);
    let late = part(sheet, AccessibleRole::Switch, "Unlock with Touch ID");
    let late = beginning(&late);
    click_at(sheet, late);
    assert_eq!(fixture.calls(), NOTHING);
    pause();
    click_at(sheet, late);
    assert_eq!(fixture.calls(), ["presence true"]);
}

/// Whether there is a reader is known only a moment after the page is there.
#[test]
fn a_control_that_comes_later_takes_no_click_at_once() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    let come = |state: &str| {
        let (state, facts) = case(state);
        let view = unlock_view::view(&fixture.speech.lang, state, &facts);
        show(sheet, &fixture.speech, &view);
        wait(5);
    };
    for (before, after, role, name, call) in [
        (
            "home",
            "home-touch-id",
            AccessibleRole::Switch,
            "Unlock with Touch ID",
            "presence true",
        ),
        (
            "locked",
            "touch-id",
            AccessibleRole::Button,
            "Use Touch ID",
            "use-presence",
        ),
    ] {
        fixture.show(before);
        come(after);
        let late = part(sheet, role, name);
        for _ in 0..2 {
            click_at(sheet, beginning(&late));
            assert_eq!(fixture.calls(), NOTHING, "{after}");
            wait(200);
        }
        pause();
        click_at(sheet, beginning(&late));
        assert_eq!(fixture.calls(), [call]);
    }
}

#[test]
fn a_page_that_waited_in_a_hidden_window_takes_no_enter_at_once() {
    let fixture = Fixture::new();
    for state in ["encrypted", "home", "off-password-damaged"] {
        fixture.show(state);
        fixture.sheet.invoke_open();
        wait(5);
        press(&fixture.sheet, Key::Return);
        press(&fixture.sheet, " ");
        assert_eq!(fixture.calls(), NOTHING, "{state}");
        pause();
        press(&fixture.sheet, Key::Return);
        assert_eq!(fixture.calls().len(), 1, "{state}");
    }
}

/// Slint turns the input method on when a field gets the focus and again when a click reaches it.
#[test]
fn a_click_brings_the_focus_but_does_not_reach_the_text() {
    let fixture = Fixture::new();
    let sheet = &fixture.sheet;
    let entered = Rc::new(Cell::new(0));
    let count = entered.clone();
    fixture.show("home");
    let passwords = sheet.global::<Passwords>();
    passwords.on_entered(move || count.set(count.get() + 1));
    fixture.show("locked");
    assert_eq!(entered.get(), 1);

    let (most, last) = PASSWORD.split_at(PASSWORD.len() - 1);
    type_text(sheet, most);
    let field = part(sheet, AccessibleRole::TextInput, "Password");
    let (at, width) = (field.absolute_position(), field.size().width);
    let click_on_the_dots = || {
        click_at(
            sheet,
            LogicalPosition::new(at.x + width - 60.0, at.y + 14.0),
        );
    };
    // Twice would mark a word, and once would move the cursor.
    click_on_the_dots();
    click_on_the_dots();
    assert_eq!(entered.get(), 1);

    sheet.invoke_focus_other();
    wait(5);
    click_on_the_dots();
    assert_eq!(fixture.focused(), "Password");
    assert_eq!(entered.get(), 2);
    type_text(sheet, last);
    press(sheet, Key::Return);
    assert_eq!(fixture.calls(), ["unlock the password"]);

    send(sheet, WindowEvent::WindowActiveChanged(false));
    send(sheet, WindowEvent::WindowActiveChanged(true));
    wait(5);
    assert_eq!(entered.get(), 3);
}

#[test]
fn a_screen_reader_says_what_a_page_is_about() {
    let fixture = Fixture::new();
    for state in STATES {
        fixture.show(state);
        let announced = fixture.announced();
        let mut lines: Vec<_> = fixture.data().get_lines().iter().collect();
        if fixture.data().get_asking() {
            lines[0] = fixture.data().get_waiting_words();
        }
        for line in lines {
            assert!(announced.contains(&line.into()), "{state}");
        }
        let notice = fixture.data().get_notice();
        assert!(
            notice.is_empty() || announced.contains(&notice.into()),
            "{state}"
        );
        fixture.data().set_asking(false);
    }
    fixture.show("on");
    assert!(fixture.announced().contains(&fixture.say("on.forget")));
}

/// Once. If the focus comes with the refusal, the reason is read with the field.
#[test]
fn a_refusal_is_said_once() {
    let fixture = Fixture::new();
    let wrong = fixture.say("wrong");
    fixture.show("locked");
    type_text(&fixture.sheet, OTHER);
    press(&fixture.sheet, Key::Return);
    fixture.answer(&wrong);
    assert!(fixture.announced().contains(&wrong));

    type_text(&fixture.sheet, OTHER);
    click(&fixture.sheet, &fixture.button("unlock"));
    fixture.answer(&wrong);
    assert!(fixture.reads(&wrong));
    assert!(!fixture.announced().contains(&wrong));
    let field = part(&fixture.sheet, AccessibleRole::TextInput, "Password");
    assert!(field.accessible_description().unwrap().contains(&wrong));
}

#[test]
fn deleting_the_backups_is_offered_but_not_first() {
    let fixture = Fixture::new();
    fixture.show("encrypted");
    assert!(fixture.reads(&fixture.say("message.encrypted")));
    assert_eq!(fixture.focused(), "Done");
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Tab);
    assert_eq!(fixture.focused(), "Delete 5 backups");
    press(&fixture.sheet, Key::Return);
    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["back", "more", "back"]);

    fixture.show("failed-backups");
    assert_eq!(fixture.focused(), "Back");
    assert_eq!(
        labels(&fixture.sheet, AccessibleRole::Button),
        ["Back", "Delete 2 backups"]
    );
}

#[test]
fn a_change_needs_the_present_password_unless_the_login_opened_the_history() {
    let fixture = Fixture::new();
    fixture.show("change");
    assert!(fixture.reads(&fixture.say("change.old-copies")));
    // Each word says which field it belongs to.
    assert_eq!(
        labels(&fixture.sheet, AccessibleRole::Button)[..2],
        ["Show, Present password", "Show, New password"]
    );
    assert_eq!(fixture.focused(), "Present password");
    type_text(&fixture.sheet, OTHER);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.focused(), "New password");
    type_text(&fixture.sheet, PASSWORD);
    press(&fixture.sheet, Key::Return);
    type_text(&fixture.sheet, PASSWORD);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["change the other one to the password"]);

    // Only the wrong one has to be typed again.
    fixture.answer(&fixture.say("wrong"));
    assert_eq!(fixture.focused(), "Present password");
    type_text(&fixture.sheet, PASSWORD);
    let start = part(
        &fixture.sheet,
        AccessibleRole::Button,
        "Change the password",
    );
    click(&fixture.sheet, &start);
    assert_eq!(fixture.calls(), ["change the password to the password"]);
    fixture.answer("");
    click(&fixture.sheet, &start);
    assert_eq!(fixture.calls(), NOTHING);

    fixture.show("change-login");
    assert_eq!(fixture.focused(), "New password");
    type_text(&fixture.sheet, PASSWORD);
    press(&fixture.sheet, Key::Return);
    type_text(&fixture.sheet, PASSWORD);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["change nothing to the password"]);
}

#[test]
fn turning_it_off_needs_the_present_password() {
    let fixture = Fixture::new();
    fixture.show("off");
    assert!(fixture.reads(&fixture.say("off.about")));
    assert!(!fixture.reads(&fixture.say("off.login")));
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), NOTHING);
    type_text(&fixture.sheet, PASSWORD);
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), ["decrypt the password"]);
    fixture.answer(&fixture.say("wrong"));
    assert!(fixture.reads(&fixture.say("wrong")));
    press(&fixture.sheet, Key::Escape);
    assert_eq!(fixture.calls(), ["back"]);

    // Whoever forgot it can set a new one without it.
    fixture.show("off-login");
    assert!(fixture.reads(&fixture.say("off.login")));
    press(&fixture.sheet, Key::Return);
    assert_eq!(fixture.calls(), NOTHING);
}

struct Screen(Rc<MinimalSoftwareWindow>);

impl Platform for Screen {
    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }

    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn screen() -> Rc<MinimalSoftwareWindow> {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    screen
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

/// Without the testing backend, what comes into view is laid out only when a picture is drawn.
fn settle(screen: &MinimalSoftwareWindow) {
    for _ in 0..3 {
        wait(5);
        draw(screen);
    }
    pause();
    draw(screen);
}

fn save(screen: &MinimalSoftwareWindow, path: &Path) {
    let size = screen.size();
    let bytes: Vec<u8> = draw(screen).iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let mut picture = png::Encoder::new(File::create(path).unwrap(), size.width, size.height);
    picture.set_color(png::ColorType::Rgb);
    let mut picture = picture.write_header().unwrap();
    picture.write_image_data(&bytes).unwrap();
}

/// Every reason of `Shut`.
const SHUT: [&str; 8] = [
    "key-missing",
    "key-damaged",
    "key-does-not-fit",
    "newer",
    "in-use",
    "full",
    "damaged",
    "unreadable",
];

const STATES: &[&str] = &[
    "locked",
    "wrong",
    "checking",
    "shown",
    "login-refused",
    "touch-id",
    "touch-id-asks",
    "touch-id-not-now",
    "touch-id-failed",
    "touch-id-gone",
    "hello",
    "hello-not-now",
    "hello-gone",
    "gone",
    "all-gone",
    "key-missing",
    "key-missing-copy",
    "key-missing-copy-failed",
    "key-damaged",
    "key-damaged-touch-id",
    "key-damaged-touch-id-copy",
    "key-does-not-fit",
    "newer",
    "in-use",
    "full",
    "damaged",
    "unreadable",
    "readable",
    "aside",
    "aside-copy",
    "aside-readable",
    "aside-same-key",
    "home",
    "home-copy",
    "home-copy-aside",
    "home-touch-id",
    "home-touch-id-asks",
    "home-touch-id-failed",
    "home-hello",
    "home-hello-no-tpm",
    "home-password-damaged",
    "key-lost",
    "on",
    "on-differ",
    "change",
    "change-wrong",
    "change-password-damaged",
    "change-login",
    "change-touch-id",
    "change-touch-id-asks",
    "change-touch-id-failed",
    "off",
    "off-login",
    "off-password-damaged",
    "off-touch-id",
    "running",
    "encrypted",
    "encrypted-copy",
    "decrypted",
    "failed-full",
    "failed-damaged",
    "failed-closed",
    "failed-damaged-last-key",
    "failed-damaged-password-damaged",
    "failed-last-key",
    "failed-closed-password-damaged",
    "failed-still-lost",
    "failed-away",
    "failed-copy",
    "failed-aside",
    "failed-backups",
];

fn keys(state: &str) -> Vec<KeyHint> {
    let (state, facts) = case(state);
    let is_over = matches!(state, State::Encrypted | State::Decrypted { .. });
    let keys: &[(&str, &str)] = match state {
        State::Locked => &[("Enter", "unlock"), ("Esc", "close")],
        State::Gone => &[("Enter", "start"), ("Esc", "close")],
        State::Shut(_) | State::AllGone => &[("Enter", "try again"), ("Esc", "close")],
        State::Home => &[("Space", "turn on or off"), ("Esc", "back")],
        State::Readable => &[("Esc", "close")],
        State::On => &[("Enter", "encrypt"), ("Tab", "next field"), ("Esc", "back")],
        State::Change => &[("Enter", "change"), ("Tab", "next field"), ("Esc", "back")],
        State::Off if facts.opened_by != OpenedBy::Reader && !facts.password_damaged => {
            &[("Enter", "turn off"), ("Esc", "back")]
        }
        State::Encrypting => &[],
        _ if is_over => &[("Esc", "done")],
        _ => &[("Esc", "back")],
    };
    let hint = |(key, action): &(&str, &str)| KeyHint {
        key: (*key).into(),
        action: (*action).into(),
    };
    keys.iter().map(hint).collect()
}

/// Of the smallest window, without its head and its footer.
const PAGE: std::ops::Range<f32> = 48.0..227.0;

fn pixels(screen: &MinimalSoftwareWindow, part: &ElementHandle) -> Vec<Rgb8Pixel> {
    let (at, size) = (part.absolute_position(), part.size());
    let pixels = draw(screen);
    let row = screen.size().width as usize;
    let columns = at.x as usize..(at.x + size.width) as usize;
    (at.y as usize..(at.y + size.height) as usize)
        .flat_map(|y| &pixels[y * row + columns.start..y * row + columns.end])
        .copied()
        .collect()
}

#[test]
fn colours_warn_and_do_not_recommend() {
    let screen = screen();
    screen.set_size(PhysicalSize::new(720, 440));
    let fixture = Fixture::on_this_platform("en", 1);
    let theme = fixture.sheet.global::<Theme>();
    // Paper and calm text are grey. The letters of Windows are so thin that hardly a pixel has the
    // whole colour.
    let red = |key: &str| {
        let line = part(&fixture.sheet, AccessibleRole::Text, &fixture.say(key));
        let pixels = pixels(&screen, &line);
        pixels
            .iter()
            .filter(|p| p.r > p.g.saturating_add(40))
            .count()
    };

    fixture.appear("key-lost");
    settle(&screen);
    assert!(red("home.key-lost") > 50);
    assert_eq!(red("home.key-lost-way-out"), 0);
    for state in ["failed-full", "failed-damaged", "failed-copy"] {
        fixture.appear(state);
        settle(&screen);
        let why = state.replace("failed-", "fail.");
        let why = red(&why);
        assert!(why > 50, "{state}: {why}");
        assert_eq!(red("fail.unchanged"), 0, "{state}");
    }
    fixture.appear("encrypted");
    settle(&screen);
    assert_eq!(red("message.encrypted"), 0);
    // It stands for the sentence about the damage meanwhile, and nothing went wrong with it.
    let (state, mut facts) = case("home-password-damaged");
    facts.reader = Some(Reader::TouchId);
    let view = unlock_view::view(&fixture.speech.lang, state, &facts);
    show(&fixture.sheet, &fixture.speech, &view);
    settle(&screen);
    assert!(red("home.password-damaged") > 50);
    fixture.data().set_asking(true);
    settle(&screen);
    assert_eq!(red("presence.waiting"), 0);
    fixture.data().set_asking(false);

    // More than the ring around the one in focus.
    let is_filled = |button: &ElementHandle| {
        let (size, accent) = (button.size(), theme.get_accent());
        let accent = (accent.red(), accent.green(), accent.blue());
        let pixels = pixels(&screen, button);
        let filled = pixels.iter().filter(|p| (p.r, p.g, p.b) == accent).count();
        filled as f32 > size.width * size.height / 4.0
    };
    for (state, button, filled) in [
        ("locked", "unlock", true),
        ("locked", "forgot", false),
        ("key-missing", "shut.aside", false),
        ("key-missing", "shut.again", true),
        ("key-missing-copy", "shut.use-copy", true),
        ("key-missing-copy", "shut.aside", false),
        ("key-missing-copy", "shut.again", false),
        ("key-damaged-touch-id-copy", "shut.use-copy", false),
        ("key-damaged-touch-id-copy", "shut.again", true),
        ("aside", "aside.yes", false),
        ("aside", "back", false),
        ("failed-damaged", "shut.aside", false),
        ("encrypted", "done", false),
    ] {
        fixture.appear(state);
        settle(&screen);
        assert_eq!(
            is_filled(&fixture.button(button)),
            filled,
            "{state} {button}"
        );
    }
    let delete = part(&fixture.sheet, AccessibleRole::Button, "Delete 5 backups");
    assert!(!is_filled(&delete));
}

/// Enter in the second field begins the work, so by then the warning must have been in sight.
#[test]
#[ignore = "next version"]
fn the_warning_about_a_forgotten_password_is_seen_before_the_last_enter() {
    let screen = screen();
    for (code, width) in [("en", 480), ("de", 480), ("en", 560), ("de", 640)] {
        screen.set_size(PhysicalSize::new(width, 260));
        for state in ["on", "change-login"] {
            let fixture = Fixture::on_this_platform(code, 1);
            let warning = fixture.say("on.forget");
            let is_whole = || {
                settle(&screen);
                let lines = all(&fixture.sheet, AccessibleRole::Text);
                let line = lines
                    .into_iter()
                    .find(|line| line.accessible_label().is_some_and(|text| text == warning));
                line.is_some_and(|line| {
                    let (top, height) = (line.absolute_position().y, line.size().height);
                    top >= PAGE.start - 1.0 && top + height <= PAGE.end + 1.0
                })
            };
            fixture.appear(state);
            let mut was_whole = is_whole();
            type_text(&fixture.sheet, PASSWORD);
            was_whole |= is_whole();
            press(&fixture.sheet, Key::Return);
            was_whole |= is_whole();
            assert!(was_whole, "{state}, {code}, {width}");
            fixture.sheet.hide().unwrap();
        }
    }
}

/// In the smallest window the control that has the focus can be below the edge then.
#[test]
fn every_page_starts_at_its_top_and_the_first_key_shows_where_the_focus_is() {
    let screen = screen();
    for code in ["en", "de"] {
        let fixture = Fixture::on_this_platform(code, 1);
        for state in STATES {
            let first_line = || {
                fixture.appear(state);
                settle(&screen);
                let lines = all(&fixture.sheet, AccessibleRole::Text);
                let tops = lines.iter().map(|line| line.absolute_position().y);
                tops.fold(f32::MAX, f32::min)
            };
            screen.set_size(PhysicalSize::new(480, 3000));
            let top = first_line();
            screen.set_size(PhysicalSize::new(480, 260));
            assert_eq!(first_line(), top, "{code} {state}");
            assert!((PAGE.start..PAGE.start + 30.0).contains(&top));
            // Nothing on this page has a place that could be shown.
            if *state == "running" {
                continue;
            }

            press(&fixture.sheet, "x");
            settle(&screen);
            let at = fixture.sheet.global::<Describe>().get_subject();
            let is_in_sight = at.y >= PAGE.start - 1.0 && at.y + at.height <= PAGE.end + 1.0;
            assert!(is_in_sight, "{code} {state}: {} {}", at.y, at.height);
        }
    }
}

#[test]
fn long_words_stay_inside_the_smallest_window_and_every_control_can_be_reached() {
    let screen = screen();
    let fullest = [
        "wrong",
        "login-refused",
        "touch-id-gone",
        "gone",
        "all-gone",
        "key-missing-copy",
        "readable",
        "aside",
        "home-copy",
        "home-touch-id-failed",
        "home-hello-no-tpm",
        "home-password-damaged",
        "key-lost",
        "on-differ",
        "change-wrong",
        "change-touch-id-failed",
        "off-login",
        "encrypted-copy",
        "failed-damaged",
        "failed-last-key",
        "failed-backups",
    ];
    for (state, times) in fullest
        .into_iter()
        .flat_map(|state| [(state, 1), (state, 2)])
    {
        let case = format!("{state} {times}");
        let fixture = Fixture::on_this_platform("de", times);
        // The search finds only what is in sight, and here that is everything.
        screen.set_size(PhysicalSize::new(480, 3000));
        fixture.appear(state);
        settle(&screen);
        let mut wanted: Vec<String> = [
            AccessibleRole::TextInput,
            AccessibleRole::Button,
            AccessibleRole::Switch,
        ]
        .into_iter()
        .flat_map(|role| labels(&fixture.sheet, role))
        .collect();

        screen.set_size(PhysicalSize::new(480, 260));
        settle(&screen);
        fixture.type_for(state);
        settle(&screen);

        // Nothing is drawn in the outermost columns, so nothing runs out of the window.
        let pixels = draw(&screen);
        let paper = pixels[0];
        // Allows for the rounding where a rounded corner is blended onto the same colour.
        let is_paper = |p: Rgb8Pixel| {
            p.r.abs_diff(paper.r) < 8 && p.g.abs_diff(paper.g) < 8 && p.b.abs_diff(paper.b) < 8
        };
        let page = PAGE.start as usize..PAGE.end as usize;
        for line in pixels.chunks(480).skip(page.start).take(page.len()) {
            assert!(is_paper(line[0]) && is_paper(line[479]), "{case}");
        }

        // One step more for the field outside of the page.
        let mut reached = Vec::new();
        for _ in 0..=wanted.len() {
            press(&fixture.sheet, Key::Tab);
            settle(&screen);
            let at = fixture.sheet.global::<Describe>().get_subject();
            assert!(at.x >= 0.0 && at.x + at.width <= 480.0, "{case}");
            // A control higher than the page shows its beginning.
            let bottom = at.y + at.height.min(PAGE.end - PAGE.start);
            let is_in_sight = at.y >= PAGE.start - 1.0 && bottom <= PAGE.end + 1.0;
            let name = String::from(at.help.label);
            assert!(is_in_sight, "{case}: {name} {} {}", at.y, at.height);
            reached.push(name);
        }
        // The word beside a field has the name of the field too, for a screen reader.
        let show = fixture.say("show");
        for name in &mut wanted {
            if name.starts_with(&format!("{show}, ")) {
                name.clone_from(&show);
            }
        }
        wanted.sort();
        reached.sort();
        reached.dedup();
        wanted.dedup();
        assert_eq!(reached, wanted, "{case}");
        fixture.sheet.hide().unwrap();
    }
}

/// Words that run from right to left, without a language for them.
fn turn_around(fixture: &Fixture) {
    let help = |label: &str| Help {
        label: label.into(),
        ..Help::default()
    };
    let data = fixture.data();
    let lines = [
        "\u{5d4}\u{5d9}\u{5e1}\u{5d8}\u{5d5}\u{5e8}\u{5d9}\u{5d4} \u{5e0}\u{5e2}\u{5d5}\u{5dc}\u{5d4}. \u{5d4}\u{5e7}\u{5dc}\u{5d3} \u{5d0}\u{5ea} \u{5d4}\u{5e1}\u{5d9}\u{5e1}\u{5de}\u{5d4}.",
    ];
    data.set_lines(model(lines.map(Into::into).to_vec()));
    data.set_password_help(help("\u{5e1}\u{5d9}\u{5e1}\u{5de}\u{5d4}"));
    data.set_show_help(help("\u{5d4}\u{5e6}\u{5d2}"));
    data.set_unlock_help(help("\u{5e4}\u{5ea}\u{5d7}"));
    data.set_forgot_help(help("\u{5e9}\u{5db}\u{5d7}\u{5ea}\u{5d9}"));
}

/// PICTURES=<folder> cargo test -p hoardling --test unlock_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    let screen = screen();
    let paint = |state: &str, code: &str, scheme, (width, height), name: String| {
        let fixture = Fixture::on_this_platform(code, 1);
        screen.set_size(PhysicalSize::new(width, height));
        fixture.sheet.global::<Theme>().set_wanted(scheme);
        fixture.sheet.set_keys(model(keys(state)));
        fixture.appear(state);
        if name.starts_with("rtl") {
            turn_around(&fixture);
        }
        settle(&screen);
        fixture.type_for(state);
        settle(&screen);
        save(&screen, &folder.join(name + ".png"));
        fixture.sheet.hide().unwrap();
    };
    let (light, dark) = (ColorScheme::Light, ColorScheme::Dark);
    let (usual, smallest) = ((720, 440), (480, 260));
    for state in STATES {
        paint(state, "en", light, usual, format!("{state}-light"));
        paint(state, "en", dark, usual, format!("{state}-dark"));
        paint(state, "de", light, usual, format!("german-{state}"));
    }
    paint("locked", "en", light, usual, "rtl-locked".into());
    let warnings = [
        "login-refused",
        "touch-id",
        "touch-id-gone",
        "gone",
        "all-gone",
        "key-missing",
        "key-missing-copy",
        "key-does-not-fit",
        "damaged",
        "readable",
        "aside",
        "aside-readable",
        "home-copy",
        "home-touch-id",
        "home-hello-no-tpm",
        "home-password-damaged",
        "key-lost",
        "on",
        "on-differ",
        "change",
        "change-login",
        "change-touch-id-failed",
        "off",
        "off-login",
        "encrypted-copy",
        "failed-damaged",
        "failed-last-key",
        "failed-backups",
    ];
    for state in warnings {
        for code in ["en", "de"] {
            let name = format!("smallest-{state}-{code}");
            paint(state, code, light, smallest, name);
        }
    }
}

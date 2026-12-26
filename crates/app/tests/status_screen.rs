use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use hoardling::backup_plan::Trouble;
use hoardling::health::{
    self, Event, Health, HotkeyFault, ListenerFault, NotSaved, OpenFolder, Recording,
    SettingsFault, Unlogged, WhyNoHotkey,
};
use hoardling::help::is_later;
use hoardling::lang::Lang;
use hoardling::screens::status::{Rows, fill, row};
use hoardling::settings::Every;
use hoardling::startup::{self, Checked, Elevation, LoginEntry, ProblemKind, Prompt};
use hoardling::status_view::{self, Known};
use hoardling::sync_view;
use hoardling::{Condition, Describe, Frame, Help, KeyHint, MainWindow, Screen, Theme};
use hoardling_sys::{Blocked, Pasted};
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

// The states that the tests and the pictures show.

fn well() -> Known {
    let now = SystemTime::now();
    Known {
        now,
        data: r"C:\Users\mira\AppData\Local\Hoardling".into(),
        health: health_after(vec![]),
        paused_since: None,
        start: Vec::new(),
        wants_login: true,
        login: Some(Ok(LoginEntry::Current)),
        folder: None,
        readable_copy: None,
        old_settings: Some(None),
        old_history: None,
        damaged: false,
        backup_failed: None,
        foreign_backups: false,
        backups: Every::Day,
        last_backup: Some(Ok(Some(now - Duration::from_secs(3 * 3600 + 60)))),
        elevated: false,
        elevation: None,
        prompt: None,
        ended_early: false,
        removable: false,
        portable: false,
        history: Some(Ok((1204, 50_540_000))),
        sync: false,
        never_send_is_cut: false,
        sync_faults: Vec::new(),
        looks_for_updates: true,
        newer: None,
        checked: Some(Checked::UpToDate),
        has_log: true,
    }
}

/// What a start without a fault sends, and then these.
fn health_after(events: Vec<Event>) -> health::Status {
    let mut health = Health::default();
    let start = [
        Event::Recording(Recording::On),
        Event::ListenerStarted,
        Event::Hotkeys(Vec::new()),
    ];
    for event in start.into_iter().chain(events) {
        health.handle(event);
    }
    health.status().clone()
}

fn with(events: Vec<Event>) -> Known {
    Known {
        health: health_after(events),
        ..well()
    }
}

fn hotkey(command: &str, why: WhyNoHotkey) -> HotkeyFault {
    HotkeyFault {
        command: command.into(),
        keys: Unlogged("Ctrl+Shift+V".into()),
        why,
    }
}

fn taken() -> Event {
    Event::Hotkeys(vec![hotkey("hotkey", WhyNoHotkey::Taken)])
}

fn one_fault() -> Known {
    with(vec![taken()])
}

fn unread(key: &str) -> Event {
    Event::Recording(Recording::Unread(vec![key.into()]))
}

fn four_faults() -> Known {
    Known {
        login: Some(Ok(LoginEntry::Other)),
        ..with(vec![
            unread("skip_patterns"),
            taken(),
            Event::Pasted(Pasted::OnlyCopied(Blocked::ElevatedTarget)),
        ])
    }
}

fn paused() -> Known {
    Known {
        paused_since: Some("14:32".into()),
        ..with(vec![Event::Recording(Recording::Paused)])
    }
}

fn administrator() -> Known {
    Known {
        elevated: true,
        ..well()
    }
}

fn denied(kind: ProblemKind) -> startup::Problem {
    startup::Problem {
        kind,
        text: "",
        reason: "Access is denied. (os error 5)".into(),
    }
}

fn with_damaged_settings(events: Vec<Event>) -> Known {
    Known {
        start: vec![startup::Problem {
            reason: "key with no value, expected `=`".into(),
            ..denied(ProblemKind::Settings)
        }],
        ..with(events)
    }
}

/// Every fault, as many at once as there can be.
fn everything() -> Known {
    let refused = WhyNoHotkey::Other(Unlogged("Access is denied.".into()));
    Known {
        start: [
            ProblemKind::DataFolder,
            ProblemKind::Settings,
            ProblemKind::LoginEntry,
        ]
        .map(denied)
        .into(),
        login: Some(Ok(LoginEntry::Missing)),
        folder: Some(OpenFolder::WasOpen),
        readable_copy: Some("hoardling.db.old".into()),
        old_settings: Some(Some("settings.toml.bad".into())),
        old_history: Some("hoardling.db.damaged-17".into()),
        damaged: true,
        backup_failed: Some(Trouble::Missing),
        foreign_backups: true,
        elevation: Some(Elevation::NotAtLogin),
        prompt: Some(Prompt::Ended),
        ended_early: true,
        removable: true,
        sync: true,
        sync_faults: vec![sync_view::Fault {
            id: "a1b2 unreached".into(),
            sentence: "The laptop was not reached. It gave no answer.".into(),
        }],
        checked: Some(Checked::Older),
        ..with(vec![
            Event::NotSaved(NotSaved::Full),
            Event::Recording(Recording::Without(vec!["skip_apps".into()])),
            Event::RulesNotAllowed(vec!["skip-windows"]),
            Event::ListenerFailed(ListenerFault::NotStarted),
            Event::SettingsNotSaved(SettingsFault::Other(Unlogged("The disk is full.".into()))),
            Event::MayUseApps(false),
            Event::Hotkeys(vec![
                hotkey("hotkey", WhyNoHotkey::Taken),
                hotkey("win-v", refused),
            ]),
            Event::SyncListens(false),
        ])
    }
}

struct Fixture {
    frame: MainWindow,
    lang: Lang,
    rows: Rows,
    calls: Rc<RefCell<Vec<String>>>,
}

impl Fixture {
    fn new(known: fn() -> Known) -> Self {
        i_slint_backend_testing::init_no_event_loop();
        Self::on_this_platform("en", known)
    }

    fn on_this_platform(code: &str, known: fn() -> Known) -> Self {
        let frame = MainWindow::new().unwrap();
        let lang = Lang::new(code, &[]);
        let title = lang.say("screens.status", &[]);
        frame.global::<Frame>().set_title(title.into());
        let rows = Rows::default();
        let data = frame.global::<Condition>();
        data.set_points(rows.points.clone().into());
        data.set_facts(rows.facts.clone().into());
        fill(&frame, &lang, &known(), &rows);

        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = |name: &'static str| {
            let calls = calls.clone();
            move |id: SharedString| calls.borrow_mut().push(format!("{name} {id}"))
        };
        data.on_act(log("act"));
        data.on_act_other(log("other"));
        data.on_act_on_fact(log("fact"));
        let (open, copy, close) = (log("open"), log("copy"), log("esc"));
        data.on_open_log(move || open("log".into()));
        data.on_copy_facts(move || copy("facts".into()));
        frame.on_key(move |text, _, _| {
            let is_escape = text == SharedString::from(Key::Escape);
            if is_escape {
                close("".into());
            }
            is_escape
        });

        frame.show().unwrap();
        send(&frame, WindowEvent::WindowActiveChanged(true));
        let fixture = Self {
            frame,
            lang,
            rows,
            calls,
        };
        fixture.open();
        wait(TOO_SOON);
        fixture
    }

    /// The screen is built anew, as each time in the app.
    fn open(&self) {
        for shown in [Screen::Clips, Screen::Status] {
            self.frame.global::<Frame>().set_shown(shown);
            // Asking for the elements builds them, as drawing them does.
            ElementQuery::from_root(&self.frame).find_all();
            wait(5);
        }
    }

    fn show(&self, known: Known) {
        fill(&self.frame, &self.lang, &known, &self.rows);
        self.settle();
        wait(TOO_SOON);
    }

    /// Until the page knows whether the button in focus is still there.
    fn settle(&self) {
        for millis in [5, 5, 40, 5, 5] {
            // Asking for the elements makes the rows, as drawing them does.
            self.buttons();
            wait(millis);
        }
    }

    fn resize(&self, width: f32, height: f32) {
        let size = LogicalSize::new(width, height);
        self.frame.window().set_size(size);
        send(&self.frame, WindowEvent::Resized { size });
        self.settle();
        wait(TOO_SOON);
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        send(&self.frame, WindowEvent::KeyPressed { text: text.clone() });
        send(&self.frame, WindowEvent::KeyReleased { text });
        wait(5);
    }

    fn click(&self, element: &ElementHandle) {
        let (at, size) = (element.absolute_position(), element.size());
        let position = LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            send(&self.frame, event);
        }
        // What a button does, it does a moment later.
        wait(5);
    }

    fn all(&self, role: AccessibleRole) -> Vec<ElementHandle> {
        let screen = ElementHandle::find_by_element_type_name(&self.frame, "StatusScreen").next();
        let parts = screen.unwrap().query_descendants();
        parts.match_accessible_role(role).find_all()
    }

    fn labels(&self, role: AccessibleRole) -> Vec<String> {
        let labels = self.all(role);
        let labels = labels.iter().filter_map(|part| part.accessible_label());
        labels.map(String::from).collect()
    }

    fn buttons(&self) -> Vec<String> {
        self.labels(AccessibleRole::Button)
    }

    fn button(&self, label: &str) -> ElementHandle {
        let mut all = self.all(AccessibleRole::Button).into_iter();
        all.find(|part| part.accessible_label().is_some_and(|name| name == label))
            .unwrap_or_else(|| panic!("no button {label}: {:?}", self.buttons()))
    }

    fn reads(&self, text: &str) -> bool {
        let texts = self.labels(AccessibleRole::Text);
        texts.iter().any(|label| label == text)
    }

    /// The label of the button in focus, or nothing.
    fn focused(&self) -> String {
        let subject = self.frame.global::<Describe>().get_subject();
        subject.help.label.into()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.take()
    }
}

/// How long a page that has changed works nothing, in milliseconds.
const TOO_SOON: u64 = 500;

fn wait(millis: u64) {
    mock_elapsed_time(Duration::from_millis(millis));
}

fn send(window: &impl ComponentHandle, event: WindowEvent) {
    window.window().dispatch_event(event);
    wait(1);
}

#[test]
fn all_well_is_one_line_and_the_facts() {
    let fixture = Fixture::new(well);
    assert_eq!(fixture.rows.points.row_count(), 0);
    for text in [
        "Everything works.",
        "Recording: on",
        "History: 1,204 clips, 48.2 MB",
        "Last backup: 3 hours ago",
    ] {
        assert!(fixture.reads(text), "{text}");
    }
    assert!(!fixture.reads("Sync: off"));
    let version = format!("Version: {}, the newest", env!("CARGO_PKG_VERSION"));
    assert!(fixture.reads(&version));
    assert_eq!(
        fixture.buttons(),
        ["Open the folder with the log", "Copy the facts"]
    );
}

#[test]
fn an_enter_meant_for_the_list_of_commands_presses_nothing() {
    let fixture = Fixture::new(four_faults);
    fixture.press(Key::Return);
    fixture.press(" ");
    assert_eq!(fixture.calls(), Vec::<String>::new());
    // The focus is on the page all the same, or Esc would not be heard.
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["esc "]);
}

#[test]
fn the_keyboard_reaches_every_action_and_works_it() {
    let fixture = Fixture::new(four_faults);
    for (label, call) in [
        ("Open the data folder", "act settings"),
        ("Record anyway", "other settings"),
        ("Choose other keys", "act hotkey hotkey"),
        ("Open the setting", "act login-other"),
        ("Open the folder with the log", "open log"),
        ("Copy the facts", "copy facts"),
    ] {
        fixture.press(Key::Tab);
        assert_eq!(fixture.focused(), label);
        fixture.press(Key::Return);
        assert_eq!(fixture.calls(), [call]);
        fixture.press(" ");
        assert_eq!(fixture.calls(), [call]);
    }
    fixture.press(Key::Backtab);
    assert_eq!(fixture.focused(), "Open the folder with the log");
}

#[test]
fn a_click_works_every_action() {
    let fixture = Fixture::new(four_faults);
    fixture.resize(720.0, 900.0);
    for (label, call) in [
        ("Record anyway", "other settings"),
        ("Open the data folder", "act settings"),
        ("Open the setting", "act login-other"),
        ("Open the folder with the log", "open log"),
        ("Copy the facts", "copy facts"),
    ] {
        fixture.click(&fixture.button(label));
        assert_eq!(fixture.calls(), [call]);
        assert_eq!(fixture.focused(), label);
    }
}

#[test]
fn a_second_click_works_nothing_that_has_just_moved_there() {
    let fixture = Fixture::new(four_faults);
    fixture.resize(720.0, 900.0);
    let below = fixture.button("Open the setting").absolute_position();

    // The point before it is repaired, and its button moves up.
    let mut fewer = four_faults();
    fewer.health.hotkeys.clear();
    fill(&fixture.frame, &fixture.lang, &fewer, &fixture.rows);
    fixture.settle();
    let moved = fixture.button("Open the setting");
    assert!(moved.absolute_position().y < below.y);
    fixture.click(&moved);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    wait(TOO_SOON);
    fixture.click(&moved);
    assert_eq!(fixture.calls(), ["act login-other"]);

    // Another line in the text above moves it as well.
    let before = moved.absolute_position();
    let mut longer = fixture.rows.points.row_data(1).unwrap();
    longer.reason = "Reason: that window belongs to an administrator.".into();
    fixture.rows.points.set_row_data(1, longer);
    fixture.settle();
    let moved = fixture.button("Open the setting");
    assert!(moved.absolute_position().y > before.y);
    fixture.click(&moved);
    assert_eq!(fixture.calls(), Vec::<String>::new());

    // And so does the screen itself when it opens under the pointer.
    // Every change begins the moment again.
    wait(TOO_SOON);
    for _ in 0..2 {
        fixture.open();
        wait(TOO_SOON - 100);
    }
    fixture.click(&fixture.button("Record anyway"));
    assert_eq!(fixture.calls(), Vec::<String>::new());
    wait(TOO_SOON);
    fixture.click(&fixture.button("Record anyway"));
    assert_eq!(fixture.calls(), ["other settings"]);
}

/// The one beside it moves then, and nothing else on the page has to.
#[test]
fn the_button_for_the_log_comes_and_goes_with_a_pause() {
    let fixture = Fixture::new(well);
    let data = fixture.frame.global::<Condition>();
    let log = data.get_log_help();
    for shown in [Help::default(), log] {
        let copy = || fixture.button("Copy the facts");
        let before = copy().absolute_position();
        data.set_log_help(shown);
        fixture.settle();
        assert_ne!(copy().absolute_position().x, before.x);
        fixture.click(&copy());
        assert_eq!(fixture.calls(), Vec::<String>::new());
        wait(TOO_SOON);
        fixture.click(&copy());
        assert_eq!(fixture.calls(), ["copy facts"]);
        wait(TOO_SOON);
    }
}

/// The page scrolls to a button that takes the focus, and the button takes it with the click.
#[test]
fn a_button_that_is_only_half_in_sight_works_with_one_click() {
    let fixture = Fixture::new(four_faults);
    let place = || fixture.button("Open the setting").absolute_position();
    // The footer begins 9 px below the upper edge of the button.
    fixture.resize(720.0, place().y + 9.0 + 33.0);
    let at = place();
    let position = LogicalPosition::new(at.x + 20.0, at.y + 5.0);
    let button = PointerEventButton::Left;
    for event in [
        WindowEvent::PointerMoved { position },
        WindowEvent::PointerPressed { position, button },
        WindowEvent::PointerReleased { position, button },
    ] {
        send(&fixture.frame, event);
        wait(20);
    }
    assert!(place().y < at.y);
    assert_eq!(fixture.calls(), ["act login-other"]);
}

#[test]
fn a_newer_version_and_a_pause_have_their_actions() {
    let fixture = Fixture::new(|| Known {
        newer: Some("9.1.0".into()),
        ..paused()
    });
    assert!(fixture.reads("Recording has been paused since 14:32."));
    assert!(!fixture.reads("Recording: on"));
    fixture.press(Key::Tab);
    assert_eq!(fixture.focused(), "Resume recording");
    fixture.press(Key::Return);
    fixture.press(Key::Tab);
    assert_eq!(fixture.focused(), "Download it");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["act paused", "fact version"]);

    fixture.show(Known {
        newer: Some("9.1.0".into()),
        portable: true,
        ..well()
    });
    assert!(!fixture.buttons().contains(&"Download it".into()));
    let version = env!("CARGO_PKG_VERSION");
    assert!(fixture.reads(&format!(
        "Version: {version}, and 9.1.0 is out. Extract the new portable zip over the folder of this \
         copy."
    )));
}

#[test]
fn a_button_keeps_the_focus_when_another_point_comes() {
    let fixture = Fixture::new(four_faults);
    for _ in 0..4 {
        fixture.press(Key::Tab);
    }
    assert_eq!(fixture.focused(), "Open the setting");
    let mut more = four_faults();
    more.folder = Some(OpenFolder::WasOpen);
    fixture.show(more);
    assert_eq!(fixture.rows.points.row_count(), 5);
    assert_eq!(fixture.focused(), "Open the setting");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["act login-other"]);

    // One before it is repaired.
    let mut fewer = four_faults();
    fewer.health.hotkeys.clear();
    fixture.show(fewer);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["act login-other"]);
}

#[test]
fn the_page_takes_the_focus_of_a_repaired_point() {
    let fixture = Fixture::new(one_fault);
    fixture.press(Key::Tab);
    assert_eq!(fixture.focused(), "Choose other keys");
    fixture.show(well());
    assert_eq!(fixture.focused(), "");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["esc "]);
    fixture.press(Key::Tab);
    assert_eq!(fixture.focused(), "Open the folder with the log");
}

/// The permission is given in the system settings, and the point is gone when the person is back.
#[test]
fn a_point_that_goes_while_the_window_is_in_the_background_leaves_the_keys_working() {
    let fixture = Fixture::new(one_fault);
    fixture.press(Key::Tab);
    send(&fixture.frame, WindowEvent::WindowActiveChanged(false));
    fixture.show(well());
    send(&fixture.frame, WindowEvent::WindowActiveChanged(true));
    fixture.press(Key::Return);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["esc "]);

    // One that stays has the focus again.
    fixture.show(one_fault());
    fixture.press(Key::Tab);
    assert_eq!(fixture.focused(), "Choose other keys");
    send(&fixture.frame, WindowEvent::WindowActiveChanged(false));
    fixture.show(four_faults());
    send(&fixture.frame, WindowEvent::WindowActiveChanged(true));
    fixture.press(Key::Return);
    let calls = fixture.calls();
    assert!(
        calls.len() == 1 && calls[0].starts_with("act hotkey"),
        "{calls:?}"
    );
}

#[test]
fn a_button_that_is_made_anew_has_the_focus_again() {
    let fixture = Fixture::new(four_faults);
    for _ in 0..4 {
        fixture.press(Key::Tab);
    }
    let mut anew = status_view::points(&fixture.lang, &four_faults());
    anew.remove(1);
    let anew: Vec<_> = anew.iter().map(|p| row(&fixture.lang, p)).collect();
    fixture.rows.points.set_vec(anew);
    fixture.show({
        let mut known = four_faults();
        known.health.pasting = None;
        known
    });
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["act login-other"]);
}

#[test]
fn a_button_that_means_something_else_now_loses_the_focus() {
    let fixture = Fixture::new(one_fault);
    fixture.press(Key::Tab);
    let mut other = fixture.rows.points.row_data(0).unwrap();
    other.id = "something else".into();
    fixture.rows.points.set_row_data(0, other.clone());
    fixture.settle();
    wait(TOO_SOON);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["esc "]);

    // Nor does a second click work it, though nothing has moved.
    other.id = "a third thing".into();
    fixture.rows.points.set_row_data(0, other);
    fixture.settle();
    let button = fixture.button("Choose other keys");
    fixture.click(&button);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    wait(TOO_SOON);
    fixture.click(&button);
    assert_eq!(fixture.calls(), ["act a third thing"]);
}

#[test]
fn a_screen_reader_hears_what_a_button_is_about() {
    let fixture = Fixture::new(four_faults);
    fixture.resize(720.0, 900.0);
    let page = fixture.all(AccessibleRole::Groupbox).remove(0);
    assert_eq!(page.accessible_label().unwrap(), "Status");
    assert_eq!(
        page.accessible_description().unwrap(),
        "4 things need attention."
    );
    let button = fixture.button("Open the setting");
    let said = button.accessible_description().unwrap();
    assert_eq!(
        said,
        "The login entry starts another copy of Hoardling or starts it in another way. Shows this \
         setting."
    );
    let copy = fixture.button("Copy the facts");
    let said = copy.accessible_description().unwrap();
    assert!(said.starts_with("Version, system"), "{said}");
    let screen = ElementHandle::find_by_element_type_name(&fixture.frame, "StatusScreen").next();
    for element in screen.unwrap().query_descendants().find_all() {
        let role = element.accessible_role().unwrap_or(AccessibleRole::None);
        let name = element.accessible_label().unwrap_or_default();
        assert!(
            role == AccessibleRole::None || !name.is_empty(),
            "{role:?} {:?} without a name",
            element.id()
        );
    }
}

#[test]
fn an_administrator_copy_offers_no_other_program() {
    let faults = || Known {
        start: vec![denied(ProblemKind::DataFolder)],
        ..four_faults()
    };
    let fixture = Fixture::new(well);
    fixture.show(faults());
    fixture.resize(720.0, 900.0);
    let folder = |buttons: &[String]| buttons.contains(&"Open the data folder".into());
    assert!(folder(&fixture.buttons()));

    fixture.show(Known {
        elevated: true,
        ..faults()
    });
    assert_eq!(
        fixture.buttons(),
        [
            "Record anyway",
            "Choose other keys",
            "Open the setting",
            "Open the setting",
            "Copy the facts"
        ]
    );
    let place = format!("The data folder is here: {}", well().data.display());
    let texts = fixture.labels(AccessibleRole::Text);
    assert!(texts.contains(&place), "{texts:?}");
}

/// What each fault says and what to do about it, read from the page and not from the model.
#[test]
fn every_line_of_every_point_is_on_the_page() {
    let mut paused = everything();
    paused.health.recording = None;
    paused.health.saving = None;
    paused.health.paused = true;
    let broken = Known {
        elevated: true,
        ..with(vec![
            Event::Recording(Recording::BrokenRules(vec!["skip-patterns"])),
            Event::NotSaved(NotSaved::Damaged),
        ])
    };
    let fixture = Fixture::new(well);
    fixture.resize(720.0, 4000.0);
    for known in [everything(), paused, broken, four_faults(), well()] {
        let page = status_view::page(&fixture.lang, &known);
        fixture.show(known);
        let texts = fixture.labels(AccessibleRole::Text);
        for point in &page.points {
            // The dot is only to be seen.
            let word = if point.fault { "Needs attention: " } else { "" };
            let mut lines = vec![format!("{word}{}", point.sentence)];
            lines.extend([point.todo.clone(), point.reason.clone()]);
            for line in lines.iter().filter(|line| !line.is_empty()) {
                assert!(texts.contains(line), "{}: {line}", point.id);
            }
        }
        // This version has no sync, so the screen leaves that fact out.
        for fact in page.facts.iter().filter(|fact| !is_later(fact.id)) {
            let line = format!("{}: {}", fact.name, fact.value);
            assert!(texts.contains(&line), "{line}");
        }
        assert!(texts.contains(&page.headline) && texts.contains(&page.report));

        let faults = page.points.iter().filter(|point| point.fault);
        let beside: Vec<f32> = faults
            .map(|point| {
                let said = format!("Needs attention: {}", point.sentence);
                let mut texts = fixture.all(AccessibleRole::Text).into_iter();
                let text = texts.find(|text| text.accessible_label().unwrap_or_default() == said);
                text.unwrap().absolute_position().y
            })
            .collect();
        let dots: Vec<ElementHandle> =
            ElementHandle::find_by_element_type_name(&fixture.frame, "Dot").collect();
        assert_eq!(dots.len(), beside.len());
        for (dot, line) in dots.iter().zip(beside) {
            let (at, size) = (dot.absolute_position(), dot.size());
            assert!(size.width >= 4.0 && size.height == size.width);
            assert!(at.x >= 0.0 && at.y > line && at.y + size.height < line + 20.0);
        }
    }
}

#[test]
fn a_new_headline_is_news_for_a_screen_reader() {
    let fixture = Fixture::new(well);
    for (known, said) in [
        (well(), "Everything works."),
        (paused(), "Recording is paused."),
        (one_fault(), "One thing needs attention."),
    ] {
        fixture.show(known);
        let texts = fixture.all(AccessibleRole::Text).into_iter();
        let mut news =
            texts.filter(|text| text.accessible_live_region() == Some(AccessibleLiveness::Polite));
        assert_eq!(news.next().unwrap().accessible_label().unwrap(), said);
        assert!(news.next().is_none());
    }
}

/// "Record anyway" for one setting was not meant for another one.
#[test]
fn a_button_that_is_about_something_else_now_waits_and_keeps_the_focus() {
    let fixture = Fixture::new(|| with(vec![unread("skip_apps")]));
    fixture.press(Key::Tab);
    fixture.press(Key::Tab);
    assert_eq!(fixture.focused(), "Record anyway");
    let other = with(vec![unread("skip_patterns")]);
    fill(&fixture.frame, &fixture.lang, &other, &fixture.rows);
    fixture.settle();
    fixture.press(Key::Return);
    fixture.click(&fixture.button("Record anyway"));
    assert_eq!(fixture.calls(), Vec::<String>::new());
    wait(TOO_SOON);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["other settings"]);
}

#[test]
fn filling_the_page_again_does_not_keep_its_buttons_from_working() {
    let newer = || Known {
        newer: Some("9.1.0".into()),
        ..four_faults()
    };
    let fixture = Fixture::new(newer);
    fixture.resize(720.0, 900.0);
    for clips in 0..4 {
        let known = Known {
            history: Some(Ok((2000 + clips, 50_540_000))),
            ..newer()
        };
        fill(&fixture.frame, &fixture.lang, &known, &fixture.rows);
        fixture.settle();
        wait(TOO_SOON - 200);
    }
    assert!(fixture.reads("History: 2,003 clips, 48.2 MB"));
    fixture.click(&fixture.button("Download it"));
    fixture.click(&fixture.button("Record anyway"));
    assert_eq!(fixture.calls(), ["fact version", "other settings"]);
}

#[test]
fn a_button_beside_a_fact_shows_its_whole_label_in_a_small_window() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::on_this_platform("de", || Known {
        newer: Some("10.12.134".into()),
        ..well()
    });
    let width = || fixture.button("Herunterladen").size().width;
    let wide = width();
    fixture.resize(480.0, 600.0);
    assert_eq!(width(), wide);
}

fn twice(text: &mut SharedString) {
    let words = text.split(' ').map(|word| word.repeat(2));
    *text = words.collect::<Vec<_>>().join(" ").into();
}

#[test]
fn long_words_find_room_in_a_small_window() {
    let fixture = Fixture::new(four_faults);
    for at in 0..fixture.rows.points.row_count() {
        let mut point = fixture.rows.points.row_data(at).unwrap();
        for text in [
            &mut point.sentence,
            &mut point.todo,
            &mut point.act.label,
            &mut point.other.label,
        ] {
            twice(text);
        }
        fixture.rows.points.set_row_data(at, point);
    }
    let data = fixture.frame.global::<Condition>();
    let facts = data.get_facts();
    for at in 0..facts.row_count() {
        let mut fact = facts.row_data(at).unwrap();
        twice(&mut fact.name);
        twice(&mut fact.value);
        facts.set_row_data(at, fact);
    }
    // Only what is in sight is found, so first in a window that is as high as the page.
    fixture.resize(480.0, 2000.0);
    let parts = [AccessibleRole::Text, AccessibleRole::Button].map(|role| fixture.all(role));
    assert_eq!(parts[1].len(), 6);
    for part in parts.iter().flatten() {
        let (at, size) = (part.absolute_position(), part.size());
        // The footer of this test has no keys, so everything found is on the screen.
        let label = part.accessible_label();
        assert!(
            at.x >= 16.0 && at.x + size.width <= 480.0 - 12.0,
            "{label:?}"
        );
    }
    for point in fixture.rows.points.iter() {
        let mut texts = parts[0].iter();
        let text = texts.find(|text| {
            let said = text.accessible_label().unwrap_or_default();
            said.ends_with(point.sentence.as_str())
        });
        // The buttons leave it at least half of the page.
        assert!(text.unwrap().size().width >= 220.0, "{}", point.sentence);
    }
    fixture.resize(480.0, 260.0);
    let (above, below) = (49.0, 260.0 - 33.0);
    for _ in 0..6 {
        fixture.press(Key::Tab);
        let button = fixture.button(&fixture.focused());
        let (at, size) = (button.absolute_position(), button.size());
        assert!(
            at.y >= above && at.y + size.height <= below,
            "{} at {at:?}",
            fixture.focused()
        );
    }
}

#[test]
fn the_arrows_move_a_page_that_is_too_long() {
    let fixture = Fixture::new(four_faults);
    fixture.resize(480.0, 260.0);
    // Found by its id, since a text that is out of sight has no role.
    let top = || {
        let mut found = ElementHandle::find_by_element_id(&fixture.frame, "StatusScreen::body");
        found.next().unwrap().absolute_position().y
    };
    let start = top();
    fixture.press(Key::DownArrow);
    assert_eq!(top(), start - fixture.frame.global::<Theme>().get_row());
    fixture.press(Key::Home);
    assert_eq!(top(), start);
    fixture.press(Key::UpArrow);
    assert_eq!(top(), start);
    fixture.press(Key::End);
    let copy = fixture.button("Copy the facts");
    assert!(copy.absolute_position().y + copy.size().height <= 260.0 - 33.0);
    let end = top();
    fixture.press(Key::PageDown);
    assert_eq!(top(), end);
    // Opened again, it starts at the top.
    fixture.open();
    assert_eq!(top(), start);
}

struct Drawn(Rc<MinimalSoftwareWindow>);

impl Platform for Drawn {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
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

fn draw_at_rest(screen: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    // Without the testing backend, timers go by the real clock and run when a picture is drawn.
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(5));
        draw(screen);
    }
    draw(screen)
}

/// No screen reader says it, so it is looked for in a picture.
#[test]
fn only_the_button_that_repairs_the_first_fault_is_filled() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Drawn(screen.clone()))).unwrap();
    let fixture = Fixture::on_this_platform("en", four_faults);
    let width = 720;
    screen.set_size(PhysicalSize::new(width, 900));
    let theme = fixture.frame.global::<Theme>();
    theme.set_wanted(ColorScheme::Light);
    let picture = draw_at_rest(&screen);
    let accent = theme.get_accent();
    let accent = Rgb8Pixel::new(accent.red(), accent.green(), accent.blue());
    for label in [
        "Open the data folder",
        "Record anyway",
        "Choose other keys",
        "Open the setting",
        "Copy the facts",
    ] {
        // Left of the label.
        let at = fixture.button(label).absolute_position();
        let (x, y) = (at.x as u32 + 5, at.y as u32 + 14);
        let is_filled = picture[(y * width + x) as usize] == accent;
        assert_eq!(is_filled, label == "Open the data folder", "{label}");
    }
}

fn save(screen: &MinimalSoftwareWindow, path: PathBuf) {
    let size = screen.size();
    let pixels = draw_at_rest(screen);
    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let file = std::fs::File::create(path).unwrap();
    let mut picture = png::Encoder::new(file, size.width, size.height);
    picture.set_color(png::ColorType::Rgb);
    let mut picture = picture.write_header().unwrap();
    picture.write_image_data(&bytes).unwrap();
}

/// What the footer says, as the report lists it.
fn footer(fixture: &Fixture) {
    let german = fixture.lang.code() == "de";
    let mut keys = Vec::new();
    let focused = fixture.focused();
    if !focused.is_empty() {
        keys.push(("Enter", focused.as_str()));
    }
    keys.push(("Tab", if german { "weiter" } else { "next" }));
    keys.push(("Esc", if german { "zurück" } else { "back" }));
    let keys = keys.into_iter().map(|(key, action)| KeyHint {
        key: key.into(),
        action: action.into(),
        ..KeyHint::default()
    });
    let keys: Vec<KeyHint> = keys.collect();
    fixture.frame.set_keys(ModelRc::new(VecModel::from(keys)));
}

/// Hebrew words with a path in them, as a translation would have.
fn right_to_left(fixture: &Fixture) {
    let hebrew =
        "\u{5d4}\u{5d4}\u{5e7}\u{5dc}\u{5d8}\u{5d4} \u{5de}\u{5d5}\u{5e9}\u{5d4}\u{5d9}\u{5ea}";
    for at in 0..fixture.rows.points.row_count() {
        let mut point = fixture.rows.points.row_data(at).unwrap();
        point.sentence = format!("{hebrew} (Ctrl+V) {hebrew} {hebrew} {hebrew}.").into();
        point.todo = format!("{hebrew} settings.toml {hebrew}.").into();
        point.act.label = hebrew.into();
        fixture.rows.points.set_row_data(at, point);
    }
}

/// PICTURES=<folder> cargo test -p hoardling --test status_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    let only = std::env::var("ONLY").unwrap_or_default();
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Drawn(screen.clone()))).unwrap();

    type State = (&'static str, &'static str, (u32, u32), fn() -> Known, usize);
    let narrow = (480, 260);
    let usual = (720, 440);
    // Closures without a state are functions, and so is a state.
    let newer: fn() -> Known = || Known {
        newer: Some("0.2.0".into()),
        sync: true,
        ..well()
    };
    let later: fn() -> Known = || Known {
        sync: true,
        never_send_is_cut: true,
        ..with(vec![Event::WinVWaits(true)])
    };
    let reasons: fn() -> Known = || Known {
        start: [ProblemKind::DataFolder, ProblemKind::LoginEntry]
            .map(denied)
            .into(),
        login: Some(Ok(LoginEntry::Missing)),
        ..well()
    };
    let full: fn() -> Known = || with(vec![Event::NotSaved(NotSaved::Full)]);
    let copy: fn() -> Known = || Known {
        readable_copy: Some("hoardling.db.old".into()),
        ..well()
    };
    let old: fn() -> Known = || Known {
        old_settings: Some(Some("settings.toml.bad".into())),
        ..well()
    };
    let locked: fn() -> Known = || Known {
        history: None,
        ..with(vec![Event::Recording(Recording::NoHistory)])
    };
    let damaged: fn() -> Known = || Known {
        damaged: true,
        ..well()
    };
    let aside: fn() -> Known = || Known {
        old_history: Some("hoardling.db.kept-1766700000000".into()),
        history: Some(Ok((3, 212_000))),
        ..well()
    };
    let stick: fn() -> Known = || Known {
        data: r"E:\Hoardling\data".into(),
        folder: Some(OpenFolder::Drive),
        portable: true,
        removable: true,
        ..well()
    };
    let installed: fn() -> Known = || Known {
        folder: Some(OpenFolder::Drive),
        ..well()
    };
    let not_corrected: fn() -> Known = || {
        with_damaged_settings(vec![
            Event::Recording(Recording::Unread(Vec::new())),
            Event::SettingsNotSaved(SettingsFault::Damaged),
        ])
    };
    let unread_and_paused: fn() -> Known =
        || with_damaged_settings(vec![Event::Recording(Recording::PausedUnread(Vec::new()))]);
    let before: fn() -> Known = || with(vec![Event::Recording(Recording::Unread(Vec::new()))]);
    let anyway: fn() -> Known = || with(vec![Event::Recording(Recording::Without(Vec::new()))]);
    let some: fn() -> Known = || {
        with(vec![
            Event::Recording(Recording::Without(vec!["skip_apps".into()])),
            taken(),
        ])
    };
    let states: &[State] = &[
        ("all-well", "en", usual, well, 0),
        ("newer-version", "en", usual, newer, 0),
        ("win-v-later", "en", usual, later, 0),
        ("win-v-later-german", "de", usual, later, 0),
        ("one-problem", "en", usual, one_fault, 0),
        ("one-problem-focus", "en", usual, one_fault, 1),
        ("four-problems", "en", usual, four_faults, 0),
        ("four-problems-end", "en", usual, four_faults, 6),
        ("description", "en", usual, before, 2),
        ("right-to-left", "en", usual, four_faults, 0),
        ("reasons", "en", usual, reasons, 0),
        ("administrator", "en", usual, administrator, 0),
        ("german", "de", usual, four_faults, 0),
        ("narrow", "en", narrow, four_faults, 0),
        ("narrow-german", "de", narrow, four_faults, 2),
        ("narrow-newer-german", "de", narrow, newer, 1),
        ("paused", "en", usual, paused, 0),
        ("paused-german", "de", usual, paused, 0),
        ("drive-full", "en", usual, full, 0),
        ("drive-full-german", "de", usual, full, 0),
        ("record-anyway", "en", usual, anyway, 0),
        ("record-anyway-german", "de", usual, anyway, 0),
        ("record-anyway-in-part", "en", usual, some, 0),
        ("old-settings", "en", usual, old, 0),
        ("locked", "en", usual, locked, 0),
        ("locked-german", "de", usual, locked, 0),
        ("damaged", "en", usual, damaged, 0),
        ("damaged-german", "de", usual, damaged, 0),
        ("set-aside", "en", usual, aside, 0),
        ("set-aside-german", "de", usual, aside, 0),
        ("folder-portable", "en", usual, stick, 0),
        ("folder-portable-german", "de", usual, stick, 0),
        ("folder-installed", "en", usual, installed, 0),
        ("folder-installed-german", "de", usual, installed, 0),
        ("settings-damaged", "en", usual, not_corrected, 0),
        ("settings-damaged-german", "de", usual, not_corrected, 0),
        ("settings-and-pause", "en", usual, unread_and_paused, 0),
        ("readable-copy", "en", usual, copy, 0),
        ("readable-copy-german", "de", usual, copy, 0),
        ("everything", "en", (720, 2150), everything, 0),
        ("everything-german", "de", (720, 2400), everything, 0),
    ];
    for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
        for scale in [1, 2] {
            for (name, code, (width, height), known, tabs) in states.iter().copied() {
                if !name.starts_with(&only) {
                    continue;
                }
                let fixture = Fixture::on_this_platform(code, known);
                send(
                    &fixture.frame,
                    WindowEvent::ScaleFactorChanged {
                        scale_factor: scale as f32,
                    },
                );
                screen.set_size(PhysicalSize::new(width * scale, height * scale));
                fixture.frame.global::<Theme>().set_wanted(scheme);
                if name == "right-to-left" {
                    right_to_left(&fixture);
                }
                draw(&screen);
                for _ in 0..tabs {
                    fixture.press(Key::Tab);
                    draw(&screen);
                }
                // The box with the description would lie on what the picture is for.
                if name != "description" {
                    fixture.frame.global::<Describe>().invoke_close();
                }
                footer(&fixture);
                save(
                    &screen,
                    folder.join(format!("{name}-{theme}-{scale}00.png")),
                );
                fixture.frame.hide().unwrap();
            }
        }
    }
}

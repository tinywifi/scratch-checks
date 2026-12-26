//! The settings screen in the app itself: the real window, worker and store.

mod desk;

use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use desk::{App, HOTKEY, PATIENCE, capture};
use hoardling::commands::Here;
use hoardling::data_folder::HISTORY;
use hoardling::help;
use hoardling::screens::News;
use hoardling::settings as stored;
use hoardling::settings_view::{Section, State, Widget, sections};
use hoardling::startup::LoginEntry;
use hoardling::worker::Job;
use hoardling::{
    Clips, Commands, Describe, Frame, MainWindow, Screen, SettingKind, SettingRow, Settings,
    SettingsSection, Theme,
};
use hoardling_core::Store;
use hoardling_sys::fake::Fake;
use i_slint_backend_testing::{
    AccessibleLiveness, AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time,
};
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Model, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedString,
};
use tempfile::TempDir;

const DAY: i64 = 24 * 60 * 60 * 1000;

/// A history with that many clips, one from today, one from yesterday and so on.
fn history(clips: u32) -> Store {
    let mut store = Store::in_memory().unwrap();
    for age in (0..clips).rev() {
        let mut clip = capture(&format!("clip {age}"));
        clip.at -= i64::from(age) * DAY;
        store.add(&clip).unwrap();
    }
    store
}

/// Leaves only that many clips.
fn thin_out(store: &mut Store, clips: usize) {
    let rows = store.recent(1000, None).unwrap();
    let ids: Vec<_> = rows[clips..].iter().map(|row| row.id).collect();
    store.delete_now(&ids).unwrap();
}

struct Fixture {
    app: App,
    /// The worker takes its time: nothing that it answers has arrived yet.
    is_slow: Cell<bool>,
    /// How many of the calls of the system `calls` has seen.
    seen: Cell<usize>,
}

impl Fixture {
    fn new() -> Self {
        Self::with(stored::Settings::default())
    }

    fn with(settings: stored::Settings) -> Self {
        Self::in_language("en", settings)
    }

    fn in_language(language: &str, settings: stored::Settings) -> Self {
        Self::on(App::with(history(0), speaking(language, settings)))
    }

    /// With the settings on the screen.
    fn on(app: App) -> Self {
        if !app.view.is_open() {
            app.view.on_event(HOTKEY);
        }
        let fixture = Self {
            app,
            is_slow: Cell::default(),
            seen: Cell::default(),
        };
        fixture.resize(720.0, 440.0);
        fixture.open_at("");
        fixture
    }

    /// The window of the app. It is a new one after it was closed.
    fn frame(&self) -> MainWindow {
        self.app.window()
    }

    /// Handles what the other threads send until the worker has nothing to do.
    fn arrive(&self) {
        // One answer can ask for the next.
        for _ in 0..3 {
            let done = Arc::new(AtomicBool::default());
            let tell = done.clone();
            self.app.view.send(Job::Read(Box::new(move |_| {
                Box::new(move |_| tell.store(true, Ordering::SeqCst))
            })));
            self.until(|| done.load(Ordering::SeqCst));
        }
    }

    fn until(&self, done: impl Fn() -> bool) {
        let end = Instant::now() + PATIENCE;
        while !done() {
            assert!(Instant::now() < end, "it does not happen");
            if let Ok(call) = self.app.calls.recv_timeout(Duration::from_millis(10)) {
                call(&self.app.view);
                wait(1);
            }
        }
        wait(1);
    }

    fn sync(&self) {
        if !self.is_slow.get() {
            self.arrive();
        }
    }

    /// Until the pause after a new page or a new question is over.
    fn settle(&self) {
        // A question without its number comes after 100 ms, and its pause begins only then.
        for millis in [1, 2, 100, 2] {
            wait(millis);
            self.sync();
        }
        wait(600);
        self.sync();
    }

    fn send(&self, event: WindowEvent) {
        self.frame().window().dispatch_event(event);
        wait(1);
        self.sync();
    }

    fn settings(&self) -> stored::Settings {
        self.app.view.settings()
    }

    /// What the screen has led to since the last time. Another screen is left again.
    fn calls(&self) -> Vec<String> {
        let calls = self.app.fake.calls();
        let new = &calls[self.seen.replace(calls.len())..];
        let files = new.iter().filter(|call| call.starts_with("choose "));
        let mut calls: Vec<String> = files.map(|call| call.to_string()).collect();
        match self.app.view.shown() {
            Screen::Settings => {}
            Screen::Clips => calls.push("escaped".into()),
            screen => {
                let at = self.frame().global::<Frame>().get_at();
                calls.push(format!("open {screen:?} at {at}"));
                self.settle();
                self.press(Key::Escape);
                self.settle();
                assert!(self.app.view.shown() == Screen::Settings);
            }
        }
        calls
    }

    /// The sentence in the footer.
    fn told(&self) -> String {
        self.frame().get_notice().into()
    }

    /// Changes the settings from elsewhere.
    fn set(&self, change: impl FnOnce(&mut stored::Settings)) {
        let mut settings = self.settings();
        change(&mut settings);
        self.app.view.change_settings(settings);
        self.settle();
    }

    /// From now on no change of the settings can be saved, or it can again.
    fn hold_file(&self, held: bool) {
        let path = self.app.dir.path().join("settings.toml");
        // It can be there or not, and be either of the two.
        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(&path);
        if held {
            fs::create_dir(path).unwrap();
        }
    }

    fn change_history(&self, change: impl FnOnce(&mut Store) + Send + 'static) {
        self.app.view.send(Job::With(Box::new(move |store| {
            change(store);
            Box::new(|view| view.follow(News::Clips))
        })));
        self.sync();
    }

    fn resize(&self, width: f32, height: f32) {
        // Dispatching Resized alone leaves the test adapter's pointer coordinates at the old size.
        self.frame()
            .window()
            .set_size(LogicalSize::new(width, height));
        wait(1);
        self.sync();
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        self.send(WindowEvent::KeyReleased { text });
    }

    fn type_text(&self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }

    /// Replaces a number and presses Enter.
    fn enter(&self, text: &str) {
        for _ in 0..8 {
            self.press(Key::Backspace);
        }
        self.type_text(text);
        self.press(Key::Return);
    }

    fn click(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.send(WindowEvent::PointerMoved { position });
        self.send(WindowEvent::PointerPressed { position, button });
        self.send(WindowEvent::PointerReleased { position, button });
        wait(2);
        self.sync();
    }

    fn scroll(&self, by: f32) {
        let frame = self.frame();
        let window = frame.window();
        let size = window.size().to_logical(window.scale_factor());
        self.send(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(size.width - 60.0, size.height / 2.0),
            delta_x: 0.0,
            delta_y: by,
        });
        wait(500);
    }

    /// The section, with the keyboard in the list on the left.
    fn go_to(&self, section: &str) {
        if self.app.view.shown() != Screen::Settings {
            self.open_at("");
        }
        let frame = self.frame();
        frame.global::<Settings>().invoke_picked(section.into());
        self.settle();
        self.open_at("");
    }

    /// Whatever is shown now, and also if the window is closed.
    fn open_at(&self, id: &str) {
        self.app.view.go(Screen::Settings, id);
        self.arrive();
        self.send(WindowEvent::WindowActiveChanged(true));
        self.settle();
    }

    /// The window hides with the screen open.
    fn leave(&self) {
        self.app.view.close();
        wait(1);
        self.sync();
    }

    /// Goes to a control of the section with Tab.
    fn tab_to(&self, id: &str, part: &str) {
        for _ in 0..42 {
            self.press(Key::Tab);
            if self.focus() == (id.to_string(), part.to_string()) {
                return;
            }
        }
        panic!("no {id} {part}");
    }

    fn all(&self) -> Vec<Section> {
        let state = State {
            macos: cfg!(target_os = "macos"),
            ..State::default()
        };
        sections(&self.settings(), state, &self.app.view.lang())
    }

    fn rows(&self) -> Vec<SettingRow> {
        let frame = self.frame();
        frame.global::<Settings>().get_rows().iter().collect()
    }

    fn row(&self, id: &str) -> SettingRow {
        let mut rows = self.rows().into_iter();
        rows.find(|row| row.line.id == id).unwrap()
    }

    /// The names on the left.
    fn left(&self) -> Vec<SettingsSection> {
        let frame = self.frame();
        frame.global::<Settings>().get_sections().iter().collect()
    }

    /// Puts something else into the rows than the app has said.
    fn change_rows(&self, change: impl Fn(&mut SettingRow)) {
        let frame = self.frame();
        let rows = frame.global::<Settings>().get_rows();
        for (at, mut row) in self.rows().into_iter().enumerate() {
            change(&mut row);
            rows.set_row_data(at, row);
        }
        self.settle();
    }

    /// What stands above the rows.
    fn screen_notice(&self) -> String {
        let frame = self.frame();
        frame.global::<Settings>().get_notice().text.into()
    }

    fn section(&self) -> String {
        let at = self.frame().global::<Settings>().get_section();
        self.left()[at as usize].id.clone().into()
    }

    fn kind(&self) -> SettingKind {
        self.frame().global::<Settings>().get_focused().kind
    }

    fn focus(&self) -> (String, String) {
        let focused = self.frame().global::<Settings>().get_focused();
        (focused.id.into(), focused.part.into())
    }

    /// What the footer says that the keys do.
    fn keys(&self) -> Vec<String> {
        let keys = self.frame().get_keys();
        keys.iter().map(|key| key.action.into()).collect()
    }

    /// Everything on the screen. The list of clips behind it is there too, but hidden.
    fn elements(&self) -> Vec<ElementHandle> {
        self.query().find_all()
    }

    fn query(&self) -> ElementQuery {
        let frame = self.frame();
        let mut screens = ElementHandle::find_by_element_type_name(&frame, "SettingsScreen");
        screens.next().expect("the screen").query_descendants()
    }

    fn by_role(&self, role: AccessibleRole) -> Vec<ElementHandle> {
        self.query().match_accessible_role(role).find_all()
    }

    fn by_id(&self, id: &str) -> Vec<ElementHandle> {
        self.query().match_id(id).find_all()
    }

    fn by_type(&self, name: &str) -> Vec<ElementHandle> {
        self.query().match_inherits(name).find_all()
    }

    fn page(&self) -> Place {
        area(&self.by_id("SettingsScreen::page")[0])
    }

    /// Where the control in focus is on screen.
    fn spot(&self) -> Place {
        let subject = self.frame().global::<Describe>().get_subject();
        Place {
            x: subject.x,
            y: subject.y,
            width: subject.width,
            height: subject.height,
        }
    }

    fn part(&self, role: AccessibleRole, label: &str) -> ElementHandle {
        let mut found = self.by_role(role).into_iter();
        found
            .find(|e| e.accessible_label().is_some_and(|name| name == label))
            .unwrap_or_else(|| panic!("no {role:?} {label}"))
    }

    fn has(&self, role: AccessibleRole, label: &str) -> bool {
        let mut found = self.by_role(role).into_iter();
        found.any(|e| e.accessible_label().is_some_and(|name| name == label))
    }

    fn click_on(&self, role: AccessibleRole, label: &str) {
        let at = area(&self.part(role, label));
        self.click(at.x + 30.0, at.y + 12.0);
    }

    /// Whether Esc works on the control in focus before it leaves the screen.
    fn is_open(&self) -> bool {
        self.frame().global::<Settings>().get_focused().open
    }

    fn headings(&self) -> Vec<String> {
        let headings = self.rows().into_iter().map(|row| String::from(row.heading));
        headings.filter(|heading| !heading.is_empty()).collect()
    }

    fn shown_ids(&self) -> Vec<String> {
        let rows = self.rows().into_iter();
        rows.map(|row| row.line.id.into()).collect()
    }

    /// Writes over all that stands in the search field.
    fn write(&self, text: &str) {
        self.click(200.0, 24.0);
        self.press(Key::End);
        for _ in 0..self.frame().get_query().chars().count() {
            self.press(Key::Backspace);
        }
        self.type_text(text);
    }

    fn search(&self, typed: &str) {
        self.write(typed);
        wait(100);
        self.settle();
    }
}

fn speaking(language: &str, settings: stored::Settings) -> stored::Settings {
    stored::Settings {
        language: language.into(),
        ..settings
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Place {
    fn holds(self, other: Place) -> bool {
        other.y > self.y - 0.6 && other.y + other.height < self.y + self.height + 0.6
    }
}

fn area(element: &ElementHandle) -> Place {
    let (at, size) = (element.absolute_position(), element.size());
    Place {
        x: at.x,
        y: at.y,
        width: size.width,
        height: size.height,
    }
}

thread_local! {
    /// How long the test has waited so far.
    static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

fn wait(millis: u64) {
    let time = Duration::from_millis(millis);
    WAITED.set(WAITED.get() + time);
    mock_elapsed_time(time);
}

/// Every stop of the Tab key in a section, the way the logic lists them.
fn stops(section: &Section) -> Vec<(String, String)> {
    let mut stops = Vec::new();
    for item in section.groups.iter().flat_map(|g| &g.items) {
        let id = item.entry.id;
        if item.widget != Widget::Table {
            stops.push((id.to_string(), String::new()));
        }
        let parts = item.fields.iter().map(|f| (id.to_string(), f.name.clone()));
        stops.extend(parts);
    }
    stops
}

#[test]
fn every_setting_is_shown_once() {
    let fixture = Fixture::new();
    let all = fixture.all();
    let left: Vec<_> = fixture
        .by_role(AccessibleRole::ListItem)
        .iter()
        .map(|e| String::from(e.accessible_label().unwrap()))
        .collect();
    let labels: Vec<_> = all.iter().map(|s| s.label.clone()).collect();
    assert_eq!(left, labels);

    // What is scrolled out of the window cannot be found.
    fixture.resize(720.0, 3000.0);
    let mut said = Vec::new();
    for section in &all {
        fixture.go_to(section.id);
        for element in fixture.elements() {
            let role = element.accessible_role().unwrap_or(AccessibleRole::None);
            if role != AccessibleRole::None {
                said.extend(element.accessible_description());
            }
        }
    }
    let settings = help::offered().filter(|e| e.control != help::Control::None);
    for entry in settings {
        let count = said.iter().filter(|text| text.starts_with(entry.text));
        assert_eq!(count.count(), 1, "{}", entry.id);
    }
}

#[test]
fn the_keyboard_reaches_every_control_and_keeps_it_in_view() {
    let fixture = Fixture::new();
    let all = fixture.all();
    for (width, height) in [(720.0, 440.0), (480.0, 260.0)] {
        fixture.resize(width, height);
        fixture.go_to("history");
        for (at, section) in all.iter().enumerate() {
            assert_eq!(fixture.kind(), SettingKind::Sections);
            let page = fixture.page();
            for stop in stops(section) {
                fixture.press(Key::Tab);
                assert_eq!(fixture.focus(), stop);
                let spot = fixture.spot();
                // Of a list that is too high, the line of the keys is in view.
                let high = spot.height > page.height;
                let top = spot.y >= page.y - 0.6 || fixture.kind() == SettingKind::List;
                assert!(
                    page.holds(spot) || (high && top),
                    "{stop:?} at {spot:?} in {page:?}"
                );
            }
            // Back the same way.
            for stop in stops(section).iter().rev().skip(1) {
                fixture.press(Key::Backtab);
                assert_eq!(fixture.focus(), *stop);
                let spot = fixture.spot();
                assert!(page.holds(spot) || spot.height > page.height, "{stop:?}");
            }
            fixture.press(Key::Backtab);
            assert_eq!(fixture.kind(), SettingKind::Sections);
            fixture.press(Key::DownArrow);
            let next = (at + 1).min(all.len() - 1);
            assert_eq!(fixture.section(), all[next].id);
            // The chosen section is in view on the left too.
            let left = fixture.by_role(AccessibleRole::ListItem);
            let chosen = left
                .iter()
                .find(|e| e.accessible_item_selected() == Some(true));
            assert!(page.holds(area(chosen.expect("a chosen section"))));
        }
    }
}

#[test]
fn every_kind_of_control_is_worked_by_keyboard_and_keeps_the_focus() {
    let fixture = Fixture::new();
    let stays = |id: &str, part: &str| {
        assert_eq!(fixture.focus(), (id.to_string(), part.to_string()));
    };
    fixture.tab_to("max-age-days", "");
    fixture.type_text("50");
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_age_days, Some(50));
    stays("max-age-days", "");
    fixture.press(Key::UpArrow);
    fixture.press(Key::Tab);
    assert_eq!(fixture.settings().max_age_days, Some(51));
    stays("kind-limits", "image");
    fixture.type_text("90");
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().kind_limits.image, Some(90));
    stays("kind-limits", "image");
    fixture.press(Key::UpArrow);
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().kind_limits.image, Some(91));

    fixture.tab_to("clear-on-quit", "");
    for on in [true, false] {
        fixture.press(" ");
        assert_eq!(fixture.settings().clear_on_quit, on);
        stays("clear-on-quit", "");
    }
    fixture.tab_to("compact", "");
    fixture.press(Key::Return);
    let told = "The history file is compacted and takes 0 KB now.";
    fixture.until(|| fixture.told() == told);
    fixture.settle();
    fixture.tab_to("scheduled-backup", "every");
    fixture.press(Key::RightArrow);
    fixture.press(Key::RightArrow);
    assert_eq!(fixture.settings().scheduled_backup.every.name(), "week");
    fixture.press(Key::Tab);
    fixture.type_text("D:\\Backup");
    // Without a folder there was a sentence, which moved the rows.
    fixture.settle();
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().scheduled_backup.folder, "D:\\Backup");
    stays("scheduled-backup", "folder");
    // There is no such folder, and the notice about it moves the rows.
    fixture.until(|| fixture.told().contains("folder"));
    fixture.settle();
    fixture.tab_to("file-rules", "");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open Rules at file-rules"]);

    fixture.go_to("privacy");
    fixture.tab_to("skip-apps", "");
    fixture.press(Key::Return);
    fixture.type_text("KeePassXC.exe");
    fixture.press(Key::Return);
    fixture.type_text("mstsc.exe");
    fixture.press(Key::Return);
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().skip_apps, ["KeePassXC.exe", "mstsc.exe"]);
    stays("skip-apps", "");
    fixture.press(Key::DownArrow);
    fixture.press(Key::DownArrow);
    fixture.press(Key::Delete);
    assert_eq!(fixture.settings().skip_apps, ["KeePassXC.exe"]);
    stays("skip-apps", "");

    fixture.go_to("window");
    fixture.tab_to("hotkey", "");
    fixture.press(" ");
    assert_eq!(fixture.calls(), ["open Keys at hotkey"]);
}

#[test]
fn a_change_that_touches_other_rows_leaves_the_focus_alone() {
    let fixture = Fixture::new();
    fixture.go_to("pasting");
    fixture.tab_to("clean-links", "");
    let held = |id: &str| String::from(fixture.row(id).line.held);
    let before = fixture.spot().y;
    assert_ne!(held("clean-clipboard"), "");
    fixture.press(" ");
    assert_eq!(held("clean-clipboard"), "");
    assert_eq!(fixture.focus().0, "clean-links");
    assert_eq!(fixture.spot().y, before);
    fixture.press(" ");
    assert!(!fixture.settings().clean_links);

    // Another language changes every word there is.
    fixture.go_to("history");
    fixture.tab_to("kind-limits", "files");
    fixture.type_text("7");
    fixture.set(|settings| {
        settings.language = "de".into();
        settings.sync = true;
    });
    assert_eq!(fixture.focus().1, "files");
    fixture.type_text("5");
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().kind_limits.files, Some(75));
    fixture.part(AccessibleRole::Spinbox, "Dateien, Tage");
}

#[test]
fn a_text_of_their_own_gets_a_field_and_the_focus_is_never_lost() {
    let fixture = Fixture::new();
    fixture.go_to("pasting");
    fixture.tab_to("paste-separator", "");
    let fields = || {
        fixture
            .by_role(AccessibleRole::TextInput)
            .iter()
            .filter(|e| e.accessible_label().is_some_and(|name| name == "Own text"))
            .count()
    };
    assert_eq!(fields(), 0);
    for want in ["\t", ",", ""] {
        fixture.press(Key::RightArrow);
        assert_eq!(fixture.settings().paste_separator, want);
        assert_eq!(fixture.kind(), SettingKind::Choice);
    }
    assert_eq!(fields(), 1);
    fixture.press(Key::Tab);
    assert_eq!(fixture.kind(), SettingKind::Text);
    fixture.type_text(" / ");
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().paste_separator, " / ");
    assert_eq!(fixture.kind(), SettingKind::Text);

    // Exactly what one of the choices stands for: the field goes, and the choice has the focus.
    for _ in 0..3 {
        fixture.press(Key::Backspace);
    }
    fixture.type_text(",");
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().paste_separator, ",");
    assert_eq!(fields(), 0);
    assert_eq!(fixture.kind(), SettingKind::Choice);
    fixture.press(Key::LeftArrow);
    assert_eq!(fixture.settings().paste_separator, "\t");

    // The text of their own comes back after a look at the other choices.
    fixture.set(|settings| settings.paste_separator = " / ".into());
    fixture.press(Key::LeftArrow);
    assert_eq!(fixture.settings().paste_separator, ",");
    fixture.press(Key::RightArrow);
    assert_eq!(fixture.settings().paste_separator, " / ");
}

#[test]
fn typing_narrows_the_settings_and_says_where_they_belong() {
    let fixture = Fixture::new();
    fixture.search("images");
    assert!(fixture.shown_ids().contains(&"ocr".to_string()));
    assert_eq!(
        fixture.headings(),
        [
            "History \u{203a} how much is kept",
            "Pasting and editing \u{203a} editing and tools",
            "Sync \u{203a} each paired computer",
            "System \u{203a} start and updates",
        ][..fixture.headings().len()]
    );
    // No section is the one on screen, and those with a hit are told apart.
    let left = fixture.by_role(AccessibleRole::ListItem);
    assert!(
        left.iter()
            .all(|e| e.accessible_item_selected() != Some(true))
    );
    let found = fixture.left();
    assert_eq!(found.iter().filter(|s| s.found).count(), {
        let mut sections: Vec<_> = fixture.headings();
        sections
            .iter_mut()
            .for_each(|h| *h = h.split(" \u{203a} ").next().unwrap().to_string());
        sections.dedup();
        sections.len()
    });

    // The limits by kind need their heading when the age is not there.
    fixture.search("limits by kind");
    assert_eq!(fixture.shown_ids(), ["kind-limits"]);
    fixture.part(AccessibleRole::Groupbox, "Limits by kind");
    assert_eq!(fixture.by_type("Table").len(), 1);

    // A hit is changed like any other row.
    fixture.tab_to("kind-limits", "image");
    fixture.type_text("30");
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().kind_limits.image, Some(30));
    assert_eq!(fixture.focus().1, "image");

    // The keys belong to the search field again.
    fixture.click(200.0, 24.0);
    assert_eq!(fixture.kind(), SettingKind::Nothing);

    fixture.search("qqqq");
    let nothing = "No setting matches. Try another word.";
    fixture.part(AccessibleRole::Text, nothing);
    assert_eq!(fixture.shown_ids(), [""; 0]);

    // Picking a section ends the search.
    let system = area(&fixture.part(AccessibleRole::ListItem, "System"));
    fixture.click(system.x + 80.0, system.y + 10.0);
    assert_eq!(fixture.frame().get_query(), "");
    assert_eq!(
        fixture.headings(),
        ["start and updates", "on every copy", "settings file"]
    );
    assert_eq!(fixture.kind(), SettingKind::Sections);
}

#[test]
fn a_click_on_a_section_first_hands_over_what_was_typed() {
    // More than that needs no question.
    let fixture = Fixture::with(stored::Settings {
        max_clips: Some(400),
        ..stored::Settings::default()
    });
    fixture.tab_to("max-clips", "");
    fixture.type_text("500");
    let privacy = area(&fixture.part(AccessibleRole::ListItem, "Privacy"));
    fixture.click(privacy.x + 80.0, privacy.y + 10.0);
    assert_eq!(fixture.settings().max_clips, Some(500));
    assert_eq!(fixture.section(), "privacy");

    // A screen reader presses it without going there first.
    fixture.go_to("history");
    fixture.tab_to("max-clips", "");
    fixture.type_text("700");
    let system = fixture.part(AccessibleRole::ListItem, "System");
    system.invoke_accessible_default_action();
    fixture.settle();
    assert_eq!(fixture.settings().max_clips, Some(700));
    assert_eq!(fixture.section(), "system");
}

#[test]
fn a_list_that_changed_underneath_is_not_overwritten() {
    let fixture = Fixture::with(stored::Settings {
        skip_apps: vec!["KeePassXC.exe".into(), "mstsc.exe".into()],
        ..stored::Settings::default()
    });
    fixture.go_to("privacy");
    fixture.tab_to("skip-apps", "");
    fixture.press(Key::DownArrow);
    fixture.press(Key::Return);
    fixture.press(Key::End);
    fixture.type_text("x");
    let other = ["1Password.exe", "KeePassXC.exe", "mstsc.exe"];
    fixture.set(|settings| settings.skip_apps = other.map(String::from).to_vec());
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().skip_apps, other);
    let said = "Apps to leave out has changed in the meantime. Try again.";
    fixture.part(AccessibleRole::Text, said);
}

#[test]
fn a_number_that_is_refused_says_why_in_view() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 260.0);
    fixture.go_to("look");
    fixture.tab_to("row-height", "");
    let page = fixture.page();
    fixture.type_text("99");
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().row_height, 1);
    let why = "Row height must be a whole number from 1 to 10.";
    let why = area(&fixture.part(AccessibleRole::Text, why));
    assert!(page.holds(why), "{why:?} in {page:?}");
    assert_eq!(fixture.focus().0, "row-height");

    // A sentence of several lines asks for more room than there is beneath the control.
    let german = Fixture::in_language("de", stored::Settings::default());
    german.resize(480.0, 260.0);
    german.go_to("history");
    for part in ["image", "files", "other"] {
        german.tab_to("kind-limits", part);
        // It is there while the person still types.
        german.type_text("99999999");
        let texts = german.by_role(AccessibleRole::Text);
        let why = texts
            .iter()
            .find(|e| e.accessible_label().unwrap().contains("ganze Zahl"));
        let why = area(why.unwrap());
        assert!(german.page().holds(why), "{part} {why:?}");
        german.press(Key::Escape);
    }
}

#[test]
fn a_page_scrolls_only_when_it_has_to() {
    let fixture = Fixture::new();
    let marks = || fixture.by_id("ScrollMark::mark").len();
    let shades = || fixture.by_id("Fade::shade").len();
    fixture.resize(720.0, 1200.0);
    fixture.go_to("system");
    assert_eq!((marks(), shades()), (0, 0));

    fixture.resize(720.0, 440.0);
    fixture.go_to("pasting");
    assert_eq!((marks(), shades()), (1, 1));
    let top = || area(&fixture.by_id("SettingsScreen::rows")[0]).y;
    let start = top();
    fixture.tab_to("plain-by-default", "");
    assert_eq!(top(), start);
    fixture.scroll(-300.0);
    assert!(top() < start - 200.0, "{} {start}", top());
    // The keys bring back what they work on.
    fixture.press(" ");
    assert!(fixture.settings().plain_by_default);
    assert!(fixture.page().holds(fixture.spot()));

    // Down at the end the shade is gone, and another section starts at the top.
    fixture.scroll(-9000.0);
    assert_eq!((marks(), shades()), (1, 0));
    fixture.go_to("window");
    assert_eq!(top(), start);
    fixture.scroll(-300.0);
    fixture.press(Key::UpArrow);
    assert_eq!(fixture.section(), "look");
    assert_eq!(top(), start);
}

#[test]
fn a_click_does_not_move_the_page() {
    let fixture = Fixture::new();
    fixture.go_to("pasting");
    let bottom = fixture.page().y + fixture.page().height;
    let top = || area(&fixture.by_id("SettingsScreen::rows")[0]).y;
    // One that can be turned and whose label is cut off by the lower edge.
    let cut = || {
        let switches = fixture.by_role(AccessibleRole::Switch);
        let free = switches
            .iter()
            .filter(|s| s.accessible_enabled() != Some(false))
            // Asks for the rights first.
            .filter(|s| !s.accessible_label().unwrap().contains("administrator"));
        let mut switches = free.map(area);
        switches.find(|s| s.y + 18.0 < bottom && s.y + 23.0 > bottom)
    };
    for _ in 0..200 {
        if cut().is_some() {
            break;
        }
        fixture.scroll(-3.0);
    }
    let last = cut().unwrap();
    let start = top();
    let before = fixture.settings();
    fixture.click(last.x + last.width - 20.0, last.y + 14.0);
    let focus = fixture.focus();
    assert!(
        fixture.settings() != before,
        "{last:?} above {bottom}, focus on {focus:?}"
    );
    assert_eq!(fixture.kind(), SettingKind::Switch);
    wait(500);
    assert!((top() - start).abs() < 0.5, "{} {start}", top());
}

#[test]
fn rings_and_marked_rows_keep_the_same_distance_from_the_edges() {
    let fixture = Fixture::new();
    let gap = fixture.frame().global::<Theme>().get_gap();
    for (width, height) in [(720.0, 440.0), (480.0, 260.0)] {
        fixture.resize(width, height);
        fixture.go_to("history");
        let page = fixture.page();
        fixture.tab_to("max-clips", "");
        let ring = fixture.spot();
        assert_eq!(ring.x, page.x + gap);
        assert_eq!(ring.x + ring.width, width - 12.0);
        for mark in fixture.by_id("ScrollMark::mark") {
            let mark = area(&mark);
            let (left, right) = (mark.x, mark.x + mark.width);
            assert!(right < page.x && left > page.x - 1.0 - gap || left > ring.x + ring.width);
        }
        let row = area(&fixture.by_id("Sections::marked")[0]);
        assert_eq!((row.x, row.x + row.width), (gap, page.x - 1.0 - gap));
    }
}

#[test]
fn it_opens_at_any_setting() {
    let fixture = Fixture::new();
    let all = fixture.all();
    for (width, height) in [(720.0, 440.0), (480.0, 260.0)] {
        fixture.resize(width, height);
        let page = fixture.page();
        for section in all.iter().rev() {
            for item in section.groups.iter().flat_map(|g| &g.items) {
                let id = item.entry.id;
                fixture.open_at(id);
                assert_eq!(fixture.section(), section.id);
                let part = item.fields.first().map(|f| f.name.clone());
                let part = part.filter(|_| item.widget == Widget::Table);
                assert_eq!(fixture.focus(), (id.to_string(), part.unwrap_or_default()));
                let rows = fixture.by_id("SettingsScreen::shown");
                let spot = fixture.spot();
                let row = rows.iter().map(area).find(|r| r.holds(spot)).unwrap();
                assert!(page.holds(row) || row.y.round() == page.y, "{id} {row:?}");
            }
        }
    }

    // Again where it already is, after the page has moved, and out of a search.
    fixture.open_at("sound-on-copy");
    fixture.scroll(-9000.0);
    fixture.open_at("sound-on-copy");
    assert!(fixture.page().holds(fixture.spot()));
    fixture.press(" ");
    assert!(fixture.settings().sound_on_copy);
    fixture.search("images");
    fixture.open_at("row-height");
    assert_eq!(fixture.focus().0, "row-height");
    fixture.press(Key::UpArrow);
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().row_height, 2);

    // It asks for the focus once and not whenever the section is shown.
    fixture.go_to("privacy");
    fixture.go_to("look");
    assert_eq!(fixture.kind(), SettingKind::Sections);
    fixture.open_at("no-such-setting");
    assert_eq!(fixture.section(), "look");
}

#[test]
fn a_long_list_keeps_the_line_of_the_keys_in_view() {
    let apps = (1..=30).map(|n| format!("program-{n}.exe"));
    let fixture = Fixture::with(stored::Settings {
        skip_apps: apps.collect(),
        ..stored::Settings::default()
    });
    fixture.go_to("privacy");
    fixture.tab_to("skip-apps", "");
    let page = fixture.page();
    let line = || {
        let current = fixture.by_role(AccessibleRole::ListItem);
        let mut current = current.iter().filter(|e| {
            let name = e.accessible_label().unwrap_or_default();
            name.starts_with("program-") && e.accessible_item_selected() == Some(true)
        });
        current.next().map(area)
    };
    for _ in 1..30 {
        fixture.press(Key::DownArrow);
        let line = line().unwrap();
        assert!(page.holds(line), "{line:?} in {page:?}");
    }
    // Writing in it keeps it there, and leaving the list and coming back too.
    fixture.press(Key::Return);
    fixture.press("x");
    assert!(page.holds(line().unwrap()));
    fixture.press(Key::Escape);
    fixture.press(Key::Backtab);
    fixture.press(Key::Tab);
    assert_eq!(fixture.focus().0, "skip-apps");
    assert!(page.holds(line().unwrap()));
}

#[test]
fn a_screen_reader_gets_role_state_and_description_once() {
    let fixture = Fixture::with(stored::Settings {
        max_age_days: Some(50),
        clear_on_quit: true,
        ..stored::Settings::default()
    });
    fixture.resize(720.0, 3000.0);
    // It is measured again whenever the window comes to the front, with what waits beside the file.
    let path = fixture.app.dir.path().join(HISTORY);
    for (name, size) in [
        (HISTORY, 14 << 20),
        (format!("{HISTORY}-wal").as_str(), 200 << 10),
    ] {
        let file = fs::File::create(path.with_file_name(name)).unwrap();
        file.set_len(size).unwrap();
    }
    fixture.app.view.on_front();
    fixture.settle();
    let age = fixture.part(AccessibleRole::Spinbox, "Keep history for, days");
    assert_eq!(age.accessible_value().unwrap(), "50");
    let quit = fixture.part(AccessibleRole::Switch, "Clear history when quitting");
    assert_eq!(quit.accessible_checked(), Some(true));
    let kinds = fixture.part(AccessibleRole::Groupbox, "Limits by kind");
    let text = help::entry("kind-limits").unwrap().text;
    assert_eq!(kinds.accessible_description().unwrap(), text);
    fixture.part(AccessibleRole::Button, "Group for new clips, none");
    fixture.part(AccessibleRole::Text, "14.2 MB");
    let compact = fixture.part(AccessibleRole::Button, "Compact the history file");
    let said = compact.accessible_description().unwrap();
    assert!(said.ends_with(&format!("The history is in {}.", path.display())));
    let left = fixture.part(AccessibleRole::List, "Sections");
    assert_eq!(left.accessible_item_count(), Some(fixture.all().len()));
    let history = fixture.part(AccessibleRole::ListItem, "History");
    assert_eq!(history.accessible_item_index(), Some(0));
    assert_eq!(history.accessible_item_selected(), Some(true));

    let all = fixture.all();
    for section in &all {
        fixture.go_to(section.id);
        for element in fixture.elements() {
            let role = element.accessible_role().unwrap_or(AccessibleRole::None);
            let name = element.accessible_label().unwrap_or_default();
            assert!(
                role == AccessibleRole::None || !name.trim().is_empty(),
                "{role:?} {:?} without a name",
                element.id()
            );
            let described = help::ALL.iter().any(|e| name.starts_with(e.text));
            assert!(
                role == AccessibleRole::None || !described,
                "read twice: {name}"
            );
        }
    }
}

#[test]
fn what_the_limits_spare_is_said_once() {
    let fixture = Fixture::new();
    fixture.resize(720.0, 3000.0);
    let spared = "Kept, pinned and grouped clips and clips with a hotkey stay.";
    // Shown as a text of its own, at the end of a shown text, and at the end of what is read out.
    let said = || {
        let all = fixture.elements();
        let labels: Vec<_> = all.iter().filter_map(|e| e.accessible_label()).collect();
        let own = labels.iter().filter(|text| *text == spared).count();
        let ends = labels.iter().filter(|text| text.ends_with(spared)).count();
        let read = all.iter().filter_map(|e| e.accessible_description());
        (
            own,
            ends,
            read.filter(|text| text.ends_with(spared)).count(),
        )
    };
    assert_eq!(said(), (1, 1, 5));
    fixture.search("max-clips");
    assert_eq!(fixture.shown_ids(), ["max-clips"]);
    assert_eq!(said(), (1, 1, 1));
    fixture.search("limits by kind");
    assert_eq!(said(), (1, 1, 1));
    fixture.search("max-clip-mb");
    assert_eq!(fixture.shown_ids(), ["max-clip-mb"]);
    assert_eq!(said(), (0, 0, 0));
}

fn twice(text: &mut SharedString) {
    let words = text.split(' ').map(|word| word.repeat(2));
    *text = words.collect::<Vec<_>>().join(" ").into();
}

#[test]
fn long_words_find_room_in_a_small_window() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 260.0);
    let all = fixture.all();
    for section in &all {
        fixture.go_to(section.id);
        fixture.change_rows(|row| {
            twice(&mut row.heading);
            twice(&mut row.note);
            twice(&mut row.line.help.label);
            twice(&mut row.line.help.description);
            twice(&mut row.line.held);
            twice(&mut row.line.text);
        });
        let page = fixture.page();
        assert!(page.width > 280.0);
        // The names on the left have the room that is there.
        let names = fixture.by_role(AccessibleRole::ListItem);
        assert!(names.iter().map(area).all(|n| n.x + n.width <= page.x));
        let mut below = 0.0;
        let rows = fixture.by_id("SettingsScreen::shown");
        assert!(!rows.is_empty());
        for row in rows {
            let row = area(&row);
            assert!(row.x + row.width <= page.x + page.width, "{}", section.id);
            assert!(row.y >= below - 0.1);
            below = row.y + row.height;
        }
        for _ in stops(section) {
            fixture.press(Key::Tab);
            let spot = fixture.spot();
            assert!(spot.x + spot.width <= page.x + page.width);
            assert!(page.holds(spot) || spot.height > page.height);
        }
    }
}

#[test]
fn a_locked_setting_can_be_seen_but_not_changed() {
    let fixture = Fixture::new();
    fixture.go_to("window");
    // It is so on a Mac.
    fixture.change_rows(|row| {
        if row.line.id == "win-v" {
            row.line.locked = true;
            row.line.held = "Windows only.".into();
        }
    });
    fixture.tab_to("win-v", "");
    fixture.press(" ");
    assert!(!fixture.settings().win_v);
    let win_v = fixture.part(AccessibleRole::Switch, "Open with Win+V");
    assert_eq!(win_v.accessible_enabled(), Some(false));
    let said = win_v.accessible_description().unwrap();
    assert!(said.ends_with("Windows only."), "{said}");
}

const LOST: &str = "45 clips would be deleted for good.";
const UNCOUNTED: &str = "Clips could be deleted for good.";

/// Somebody with 50 clips, the oldest of them 49 days old.
fn hoarder() -> Fixture {
    let settings = stored::Settings {
        max_clips: Some(60),
        ..stored::Settings::default()
    };
    Fixture::on(App::with(history(50), speaking("en", settings)))
}

#[test]
fn a_limit_that_deletes_clips_waits_for_a_yes() {
    type Way = (&'static str, fn(&Fixture));
    let ways: [Way; 8] = [
        ("Enter", |f| f.press(Key::Return)),
        ("Tab", |f| f.press(Key::Tab)),
        ("Shift+Tab", |f| f.press(Key::Backtab)),
        ("an arrow key and Tab", |f| {
            f.press(Key::UpArrow);
            f.press(Key::DownArrow);
            f.press(Key::Tab);
        }),
        ("a click into the search field", |f| f.click(200.0, 24.0)),
        ("a click on another setting", |f| {
            // At minimum height the previous field is above the visible part of the list.
            if !f.has(AccessibleRole::Spinbox, "Other clips, days") {
                f.scroll(f.page().height);
            }
            f.click_on(AccessibleRole::Spinbox, "Other clips, days");
        }),
        ("a click on a section", |f| {
            f.click_on(AccessibleRole::ListItem, "Privacy");
        }),
        ("a screen reader", |f| {
            f.press(Key::Escape);
            let limit = f.part(AccessibleRole::Spinbox, "Number of clips, clips");
            limit.set_accessible_value("5");
            f.settle();
        }),
    ];
    for (way, leave) in ways {
        for (width, height) in [(720.0, 440.0), (480.0, 260.0)] {
            let fixture = hoarder();
            fixture.resize(width, height);
            fixture.settle();
            fixture.tab_to("max-clips", "");
            fixture.type_text("5");
            assert_eq!(fixture.settings().max_clips, Some(60));
            leave(&fixture);
            fixture.settle();
            assert_eq!(fixture.settings().max_clips, Some(60), "{way}");
            assert_eq!(fixture.section(), "history", "{way}");
            let asks = fixture.has(AccessibleRole::Text, LOST);
            assert!(asks, "{way} {width}");
            let question = fixture.part(AccessibleRole::Text, LOST);
            let polite = Some(AccessibleLiveness::Polite);
            assert_eq!(question.accessible_live_region(), polite);
            assert!(fixture.page().holds(area(&question)), "{way} {width}");
            let field = fixture.part(AccessibleRole::Spinbox, "Number of clips, clips");
            assert_eq!(field.accessible_value().unwrap(), "5");
            assert!(field.accessible_description().unwrap().ends_with(LOST));

            // No is a click away, and yes is too.
            fixture.click_on(AccessibleRole::Button, "Keep 60");
            assert_eq!(fixture.settings().max_clips, Some(60), "{way}");
            assert!(!fixture.has(AccessibleRole::Text, LOST), "{way}");
            let field = fixture.part(AccessibleRole::Spinbox, "Number of clips, clips");
            assert_eq!(field.accessible_value().unwrap(), "60");
            assert_eq!(fixture.focus().0, "max-clips");
            fixture.settle();
            fixture.enter("5");
            fixture.settle();
            fixture.click_on(AccessibleRole::Button, "Delete them");
            assert_eq!(fixture.settings().max_clips, Some(5), "{way}");
            assert!(!fixture.has(AccessibleRole::Text, LOST), "{way}");
        }
    }
}

#[test]
fn a_question_is_answered_by_keyboard_but_not_by_chance() {
    let fixture = hoarder();
    fixture.tab_to("max-clips", "");
    fixture.type_text("5");
    fixture.press(Key::Return);
    assert!(fixture.is_open());
    // Keys right after it were meant for something else.
    fixture.press(Key::Tab);
    fixture.press(Key::RightArrow);
    assert_eq!(fixture.kind(), SettingKind::Answer);
    fixture.press(Key::Return);
    fixture.press(" ");
    let delete = area(&fixture.part(AccessibleRole::Button, "Delete them"));
    fixture.click(delete.x + 10.0, delete.y + 10.0);
    assert_eq!(fixture.settings().max_clips, Some(60));
    fixture.settle();
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_clips, Some(5));
    // The answer is gone, and the keyboard is where it was.
    assert_eq!(fixture.kind(), SettingKind::Number);
    assert_eq!(fixture.focus().0, "max-clips");
    assert!(!fixture.is_open());

    // The first one keeps the old value, and so does Esc from anywhere.
    let fixture = hoarder();
    let (left, right) = (Key::LeftArrow, Key::RightArrow);
    let ways: [&[Key]; 6] = [
        &[Key::Tab, Key::Return],
        &[Key::Tab, left, Key::Return],
        &[Key::Tab, right, right, left, Key::Return],
        &[Key::Tab, Key::Escape],
        &[Key::Tab, right, Key::Escape],
        &[Key::Escape],
    ];
    for way in ways {
        fixture.tab_to("max-clips", "");
        fixture.type_text("5");
        fixture.press(Key::Return);
        fixture.settle();
        for key in way {
            fixture.press(*key);
        }
        assert_eq!(fixture.settings().max_clips, Some(60));
        assert!(!fixture.has(AccessibleRole::Text, LOST));
        assert_eq!(fixture.focus().0, "max-clips");
        assert_eq!(fixture.calls(), [""; 0]);
        fixture.settle();
    }
    // Only the next Esc leaves.
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["escaped"]);

    // Another number asks again, and one that deletes nothing asks for nothing.
    fixture.open_at("max-clips");
    fixture.enter("5");
    fixture.settle();
    fixture.enter("49");
    fixture.part(AccessibleRole::Text, "1 clip would be deleted for good.");
    fixture.part(AccessibleRole::Button, "Delete it");
    fixture.settle();
    fixture.enter("70");
    assert_eq!(fixture.settings().max_clips, Some(70));
    assert!(!fixture.has(AccessibleRole::Button, "Delete it"));

    // The same for one of the kinds, and before the number is there.
    fixture.is_slow.set(true);
    fixture.settle();
    fixture.tab_to("kind-limits", "image");
    fixture.type_text("7");
    fixture.press(Key::Return);
    fixture.settle();
    fixture.part(AccessibleRole::Text, UNCOUNTED);
    assert_eq!(fixture.settings().kind_limits.image, None);
    fixture.click_on(AccessibleRole::Button, "Delete them");
    assert_eq!(fixture.settings().kind_limits.image, Some(7));
    assert_eq!(fixture.focus(), ("kind-limits".into(), "image".into()));
}

/// With 150 ms between the keys, as somebody types who does not look up.
#[test]
fn the_next_number_answers_no_question() {
    let type_on = |fixture: &Fixture, keys: &[&str]| {
        for key in keys {
            wait(140);
            fixture.press(*key);
        }
    };
    let (tab, back) = (
        SharedString::from(Key::Tab),
        SharedString::from(Key::Backtab),
    );

    // On to the next limit.
    let fixture = hoarder();
    fixture.tab_to("max-clips", "");
    type_on(&fixture, &["1", "0", "\n", &tab, "2", "0", "0", "\n"]);
    assert_eq!(fixture.settings().max_clips, Some(60));

    // On to the next field, where the question comes up, and back to put the slip right.
    let fixture = hoarder();
    fixture.tab_to("max-clips", "");
    type_on(&fixture, &["5", &tab, &back, "1", "0", "\n"]);
    assert_eq!(fixture.settings().max_clips, Some(60));

    // Tab and Shift+Tab pass over the one that deletes.
    let fixture = hoarder();
    fixture.tab_to("max-clips", "");
    fixture.enter("5");
    fixture.settle();
    fixture.press(Key::Tab);
    assert_eq!(fixture.kind(), SettingKind::Answer);
    fixture.press(Key::Tab);
    assert_eq!(fixture.focus().0, "max-history-mb");
    fixture.press(Key::Backtab);
    fixture.press(Key::Backtab);
    assert_eq!(fixture.focus().0, "max-clips");
    assert_eq!(fixture.kind(), SettingKind::Number);
}

#[test]
fn a_screen_reader_can_give_both_answers() {
    for (answer, limit) in [("Keep 60", 60), ("Delete them", 5)] {
        let fixture = hoarder();
        fixture.tab_to("max-clips", "");
        fixture.enter("5");
        fixture.settle();
        let answer = fixture.part(AccessibleRole::Button, answer);
        // It says what is answered, wherever somebody comes from.
        assert_eq!(answer.accessible_description().unwrap(), LOST);
        answer.invoke_accessible_default_action();
        fixture.settle();
        assert_eq!(fixture.settings().max_clips, Some(limit));
        assert!(!fixture.has(AccessibleRole::Text, LOST));
        assert_eq!(fixture.focus().0, "max-clips");
    }
}

#[test]
fn a_question_that_ends_by_itself_leaves_the_keyboard_in_its_field() {
    type Way = (&'static str, fn(&Fixture));
    let ways: [Way; 5] = [
        ("Tab after the old number", |f| {
            f.press(Key::Backspace);
            f.type_text("60");
            f.press(Key::Tab);
        }),
        ("Keep after the old number", |f| {
            f.press(Key::Backspace);
            f.type_text("60");
            f.click_on(AccessibleRole::Button, "Keep 60");
        }),
        ("Delete after the old number", |f| {
            f.press(Key::Backspace);
            f.type_text("60");
            f.click_on(AccessibleRole::Button, "Delete them");
        }),
        ("a change from elsewhere", |f| {
            f.press(Key::Tab);
            f.change_history(|store| thin_out(store, 3));
            f.set(|settings| settings.max_age_days = Some(900));
        }),
        ("a yes", |f| {
            f.press(Key::Tab);
            f.press(Key::RightArrow);
            f.press(Key::Return);
        }),
    ];
    for (way, end) in ways {
        let fixture = hoarder();
        fixture.tab_to("max-clips", "");
        fixture.enter("5");
        fixture.settle();
        end(&fixture);
        fixture.settle();
        assert!(!fixture.has(AccessibleRole::Text, LOST), "{way}");
        assert_eq!(fixture.kind(), SettingKind::Number, "{way}");
        assert_eq!(fixture.focus().0, "max-clips", "{way}");
        fixture.press(Key::Escape);
        assert_eq!(fixture.calls(), ["escaped"], "{way}");
    }
}

#[test]
fn a_yes_is_for_the_number_that_stands_there() {
    let fixture = hoarder();
    // The sentence is the same for every number then.
    fixture.is_slow.set(true);
    fixture.tab_to("max-clips", "");
    fixture.enter("20");
    fixture.settle();
    for _ in 0..2 {
        fixture.press(Key::Backspace);
    }
    fixture.type_text("5");
    fixture.press(Key::Tab);
    fixture.press(Key::RightArrow);
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_clips, Some(60));
    fixture.settle();
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_clips, Some(5));
}

#[test]
fn a_number_that_comes_later_is_read_before_it_is_answered() {
    let fixture = hoarder();
    fixture.is_slow.set(true);
    fixture.tab_to("max-clips", "");
    fixture.enter("5");
    // Most numbers are there before anybody can read this.
    assert!(!fixture.has(AccessibleRole::Text, UNCOUNTED));
    wait(100);
    fixture.part(AccessibleRole::Text, UNCOUNTED);
    fixture.press(Key::Tab);
    fixture.press(Key::RightArrow);
    fixture.settle();
    fixture.arrive();
    fixture.part(AccessibleRole::Text, LOST);
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_clips, Some(60));
    fixture.settle();
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_clips, Some(5));

    // It is answered without a number too.
    fixture.settle();
    fixture.enter("4");
    fixture.settle();
    fixture.press(Key::Tab);
    fixture.press(Key::RightArrow);
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_clips, Some(4));
    fixture.arrive();
    assert!(!fixture.has(AccessibleRole::Text, UNCOUNTED));

    // Nothing would be deleted, so nobody has to say yes.
    fixture.change_history(|store| thin_out(store, 2));
    fixture.arrive();
    fixture.settle();
    fixture.enter("3");
    wait(100);
    fixture.press(Key::Tab);
    assert_eq!(fixture.kind(), SettingKind::Answer);
    fixture.arrive();
    assert_eq!(fixture.settings().max_clips, Some(3));
    assert!(!fixture.has(AccessibleRole::Text, UNCOUNTED));
    assert_eq!(fixture.kind(), SettingKind::Number);
}

#[test]
fn a_number_that_finds_nobody_any_more_deletes_nothing() {
    for (typed, limit) in [("5", 60), ("55", 55)] {
        let fixture = hoarder();
        fixture.is_slow.set(true);
        fixture.tab_to("max-clips", "");
        fixture.enter(typed);
        wait(100);
        fixture.part(AccessibleRole::Text, UNCOUNTED);
        fixture.leave();
        assert_eq!(fixture.settings().max_clips, Some(60));
        // One that deletes nothing needs no yes, so it counts from now on.
        fixture.arrive();
        assert_eq!(fixture.settings().max_clips, Some(limit));
        fixture.open_at("max-clips");
        assert!(!fixture.has(AccessibleRole::Text, UNCOUNTED));
        assert!(!fixture.has(AccessibleRole::Text, LOST));
        assert_eq!(fixture.settings().max_clips, Some(limit));
    }
}

#[test]
fn a_changed_history_brings_a_new_number_and_a_new_pause() {
    let ask = || {
        let fixture = hoarder();
        fixture.tab_to("max-clips", "");
        fixture.enter("10");
        fixture.settle();
        fixture.press(Key::Tab);
        fixture.press(Key::RightArrow);
        fixture.is_slow.set(true);
        fixture
    };
    let add = |store: &mut Store| {
        store.add(&capture("another one")).unwrap();
    };

    let fixture = ask();
    fixture.change_history(add);
    fixture.until(|| {
        let has = |lost| {
            let said = format!("{lost} clips would be deleted for good.");
            fixture.has(AccessibleRole::Text, &said)
        };
        // The old one stands there until the new one is known.
        assert!(has(40) || has(41));
        has(41)
    });
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_clips, Some(60));
    fixture.settle();
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_clips, Some(10));

    // A change that leaves the number as it is holds nobody up.
    let fixture = ask();
    fixture.change_history(move |store| {
        thin_out(store, 49);
        add(store);
    });
    fixture.arrive();
    fixture.press(Key::Return);
    assert_eq!(fixture.settings().max_clips, Some(10));
}

#[test]
fn fewer_backups_ask_like_a_limit() {
    let fixture = Fixture::new();
    let kept = || fixture.settings().scheduled_backup.keep;
    // Nobody can count them without the list of them.
    fs::create_dir(fixture.app.dir.path().join("backup-id")).unwrap();
    fixture.tab_to("scheduled-backup", "keep");
    for (keys, want) in [
        (&[Key::Return][..], 5),
        (&[Key::RightArrow, Key::Return], 2),
    ] {
        fixture.enter("2");
        let asks = "Older backups could be deleted.";
        fixture.until(|| fixture.has(AccessibleRole::Text, asks));
        fixture.part(AccessibleRole::Button, "Keep 5");
        assert_eq!(kept(), 5);
        fixture.settle();
        fixture.press(Key::Tab);
        for key in keys {
            fixture.press(*key);
        }
        assert_eq!(kept(), want);
        assert!(!fixture.has(AccessibleRole::Button, "Keep 5"));
        fixture.settle();
    }
    fixture.enter("3");
    assert_eq!(kept(), 3);
}

#[test]
fn fewer_backups_need_no_question_if_there_are_none() {
    let fixture = Fixture::new();
    fixture.tab_to("scheduled-backup", "keep");
    fixture.enter("2");
    fixture.until(|| fixture.settings().scheduled_backup.keep == 2);
    assert!(!fixture.has(AccessibleRole::Button, "Keep 5"));
}

#[test]
fn leaving_keeps_the_old_limit() {
    let fixture = hoarder();
    let number = || fixture.part(AccessibleRole::Spinbox, "Number of clips, clips");
    let is_old = || {
        assert_eq!(fixture.settings().max_clips, Some(60));
        assert!(!fixture.has(AccessibleRole::Text, LOST));
        assert_eq!(number().accessible_value().unwrap(), "60");
    };
    // Typed only, and already asked about.
    for enter in [false, true] {
        fixture.tab_to("max-clips", "");
        fixture.type_text("5");
        if enter {
            fixture.press(Key::Return);
            fixture.part(AccessibleRole::Text, LOST);
        }
        fixture.leave();
        assert_eq!(fixture.settings().max_clips, Some(60));
        fixture.open_at("");
        is_old();
        // And it does not come back with the next key.
        fixture.press(Key::Tab);
        fixture.settle();
        is_old();
        fixture.open_at("");
    }

    // Going to another section is no yes either.
    fixture.tab_to("max-clips", "");
    fixture.type_text("5");
    fixture.click_on(AccessibleRole::ListItem, "Privacy");
    fixture.click_on(AccessibleRole::ListItem, "Privacy");
    assert_eq!(fixture.section(), "history");
    fixture.settle();
    fixture.click_on(AccessibleRole::ListItem, "Privacy");
    assert_eq!(fixture.section(), "privacy");
    fixture.go_to("history");
    is_old();
}

#[test]
fn leaving_hands_over_what_is_finished() {
    let typed = |section: &str, id: &str, enter: bool, text: &str| {
        let fixture = Fixture::new();
        fixture.go_to(section);
        fixture.tab_to(id, "");
        if enter {
            fixture.press(Key::Return);
        }
        fixture.type_text(text);
        assert!(fixture.is_open());
        fixture.leave();
        let after = fixture.settings();
        // Nothing of it is left to be handed over later.
        fixture.open_at("");
        assert!(!fixture.is_open());
        for _ in 0..12 {
            fixture.press(Key::Tab);
            assert!(!fixture.is_open());
        }
        assert!(fixture.settings() == after, "{id}");
        after
    };
    let after = typed("privacy", "clear-clipboard-after", false, "30");
    assert_eq!(after.clear_clipboard_after, Some(30));
    let after = typed("privacy", "skip-apps", true, "KeePassXC.exe");
    assert_eq!(after.skip_apps, ["KeePassXC.exe"]);
    let after = typed("pasting", "timestamp-format", false, "x");
    assert!(after.timestamp_format.contains('x'));
    // These cannot be taken. The entry would stop all recording, and nobody would see it.
    let usual = speaking("en", stored::Settings::default());
    assert!(typed("privacy", "skip-apps", true, "a.exe -x") == usual);
    assert!(typed("look", "row-height", false, "99") == usual);
}

#[test]
fn the_screen_opens_at_a_setting_while_it_is_made() {
    let fixture = Fixture::new();
    for id in ["theme", "clear-on-quit", "import-settings", "theme"] {
        fixture.leave();
        fixture.open_at(id);
        assert_eq!(fixture.focus().0, id);
        assert!(fixture.page().holds(fixture.spot()), "{id}");
    }
    fixture.leave();
    fixture.open_at("");
    assert_eq!(fixture.kind(), SettingKind::Sections);
}

#[test]
fn an_entry_that_would_stop_recording_is_refused() {
    let fixture = Fixture::new();
    fixture.go_to("privacy");
    fixture.tab_to("skip-apps", "");
    fixture.press(Key::Return);
    fixture.type_text("a.exe -x");
    fixture.press(Key::Return);
    assert!(fixture.settings().skip_apps.is_empty());
    let why = "This never matches. Name only the program, with nothing after it.";
    fixture.part(AccessibleRole::Text, why);
    assert_eq!(fixture.screen_notice(), "");
}

#[test]
fn paused_recording_is_said_above_the_rows() {
    let fixture = Fixture::with(stored::Settings {
        skip_apps: vec!["ok.exe".into(), "a.exe -x".into()],
        ..stored::Settings::default()
    });
    fixture.resize(480.0, 260.0);
    fixture.settle();
    let bar = "Recording is paused because of \u{201c}Apps to leave out\u{201d}.";
    let notice = || fixture.part(AccessibleRole::Button, &format!("{bar} Change"));
    // It stays in sight, and its keys lead to the entry.
    let at = area(&notice());
    fixture.scroll(-9000.0);
    assert_eq!(area(&notice()), at);
    fixture.press(Key::Tab);
    assert_eq!(fixture.kind(), SettingKind::Notice);
    fixture.press(Key::Return);
    fixture.settle();
    assert_eq!(fixture.section(), "privacy");
    assert_eq!(fixture.focus().0, "skip-apps");
    // The entry and the sentence together are higher than the small page.
    fixture.resize(720.0, 440.0);
    let why = "a.exe -x: This never matches. Name only the program, with nothing after it. Recording is paused until you correct it.";
    let said = fixture.part(AccessibleRole::Text, why);
    let polite = Some(AccessibleLiveness::Polite);
    assert_eq!(said.accessible_live_region(), polite);
    let list = fixture.part(AccessibleRole::List, "Apps to leave out");
    assert!(list.accessible_description().unwrap().ends_with(why));

    // A text that was deleted says how the entry goes.
    fixture.settle();
    fixture.press(Key::DownArrow);
    fixture.press(Key::Return);
    for _ in 0..8 {
        fixture.press(Key::Backspace);
    }
    fixture.press(Key::Return);
    fixture.part(
        AccessibleRole::Text,
        "Press Esc and then Delete to remove it.",
    );
    fixture.press(Key::Escape);
    fixture.settle();
    fixture.press(Key::UpArrow);

    // Corrected, both are gone.
    fixture.press(Key::DownArrow);
    fixture.press(Key::DownArrow);
    fixture.press(Key::Delete);
    assert_eq!(fixture.settings().skip_apps, ["ok.exe"]);
    assert!(!fixture.has(AccessibleRole::Text, why));
    assert!(!fixture.has(AccessibleRole::Button, &format!("{bar} Change")));

    // The focus does not go with a notice, whether it goes away or leads nowhere any more.
    for is_saved in [true, false] {
        fixture.set(|settings| settings.skip_apps.push("a.exe -x".into()));
        fixture.open_at("");
        fixture.press(Key::Tab);
        assert_eq!(fixture.kind(), SettingKind::Notice);
        fixture.hold_file(!is_saved);
        fixture.set(|settings| settings.skip_apps.truncate(1));
        assert_eq!(fixture.screen_notice().is_empty(), is_saved);
        assert_eq!(fixture.kind(), SettingKind::Sections);
        fixture.press(Key::DownArrow);
        fixture.press(Key::UpArrow);
        assert_eq!(fixture.section(), "privacy");
    }

    // Without a word it leads nowhere and takes no focus.
    fixture.go_to("history");
    let bar = "The settings could not be saved, so the last changes are lost when Hoardling quits.";
    fixture.part(AccessibleRole::Text, bar);
    fixture.press(Key::Tab);
    assert_eq!(fixture.focus().0, "max-age-days");
    // The next change that can be saved takes it away.
    fixture.hold_file(false);
    fixture.set(|settings| settings.sound_on_copy = true);
    assert_eq!(fixture.screen_notice(), "");
}

#[test]
fn settings_that_could_not_be_read_lead_to_the_status_screen() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("settings.toml"), "skip_apps = [").unwrap();
    let mut loaded = stored::Settings::load(dir.path());
    loaded.settings.language = "en".into();
    let app = App::in_dir(dir, Fake::default(), history(0), loaded);
    let fixture = Fixture::on(app);
    let bar = "Recording is paused, because the settings could not be read whole. Details";
    fixture.click_on(AccessibleRole::Button, bar);
    assert_eq!(fixture.calls(), ["open Status at "]);
    fixture.press(Key::Tab);
    assert_eq!(fixture.kind(), SettingKind::Notice);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open Status at "]);
}

#[test]
fn a_notice_leaves_the_control_in_focus_in_view() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 260.0);
    fixture.settle();
    fixture.tab_to("max-history-mb", "");
    let before = fixture.page().height;
    fixture.hold_file(true);
    fixture.set(|settings| settings.sound_on_copy = true);
    let page = fixture.page();
    assert!(page.height < before - 20.0, "{page:?}");
    let field = area(&fixture.part(AccessibleRole::Spinbox, "Size of the history, MB"));
    assert!(page.holds(field), "{field:?} in {page:?}");
}

#[test]
fn a_switch_that_the_system_turned_off_says_so() {
    let fixture = Fixture::with(stored::Settings {
        autostart: true,
        ..stored::Settings::default()
    });
    fixture.go_to("system");
    let found = Ok(LoginEntry::SwitchedOff);
    fixture.app.view.on_login_entry(found);
    fixture.settle();
    let why = "Your system has switched off start at login for Hoardling. Allow it in the settings for startup apps of your computer.";
    let start = fixture.part(AccessibleRole::Switch, "Start at login");
    assert_eq!(start.accessible_checked(), Some(false));
    fixture.part(AccessibleRole::Text, why);
    // The switch goes by what is shown, although the settings say yes already.
    assert!(!fixture.app.fake.calls().contains(&"start at login"));
    fixture.tab_to("autostart", "");
    fixture.press(" ");
    assert!(fixture.app.fake.calls().contains(&"start at login"));
    assert!(fixture.settings().autostart);
    let start = fixture.part(AccessibleRole::Switch, "Start at login");
    assert_eq!(start.accessible_checked(), Some(true));
    assert!(!fixture.has(AccessibleRole::Text, why));
}

#[test]
fn what_is_refused_keeps_the_page_and_moves_nothing_under_a_click() {
    let fixture = Fixture::new();
    // Beneath the last row there is room for the sentence only after the page has moved.
    fixture.tab_to("scheduled-backup", "keep");
    fixture.type_text("0");
    let said =
        "Backups to keep: the number of backups to keep must be a whole number from 1 to 100.";
    fixture.click_on(AccessibleRole::ListItem, "Privacy");
    fixture.click_on(AccessibleRole::ListItem, "Privacy");
    assert_eq!(fixture.section(), "history");
    let why = area(&fixture.part(AccessibleRole::Text, said));
    assert!(fixture.page().holds(why), "{why:?}");
    fixture.settle();
    fixture.click_on(AccessibleRole::ListItem, "Privacy");
    assert_eq!(fixture.section(), "privacy");

    // A double click on any place of the page. The sentence comes in between.
    fixture.go_to("look");
    let before = fixture.settings();
    let page = fixture.page();
    let mut moved = 0;
    for step in 0..(page.height / 6.0) as i32 {
        fixture.go_to("look");
        fixture.tab_to("row-height", "");
        // The sentence from the last round went away just now.
        fixture.settle();
        fixture.type_text("0");
        let y = page.y + 3.0 + step as f32 * 6.0;
        // In the middle of a description, where a click changes nothing.
        let at = |label: &str| area(&fixture.part(AccessibleRole::Spinbox, label)).y;
        let below = at("Preview size, %");
        fixture.click(page.x + 200.0, y);
        moved += usize::from(at("Preview size, %") != below);
        fixture.click(page.x + 60.0, y);
        let after = fixture.settings();
        assert!(after == before, "{y}");
        fixture.settle();
    }
    assert!(moved > 20, "{moved}");
}

#[test]
fn a_double_click_starts_a_command_once() {
    let fixture = Fixture::new();
    fixture.go_to("system");
    fixture.tab_to("export-settings", "");
    fixture.press(Key::Return);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["choose a new file"]);
    fixture.settle();
    let button = area(&fixture.part(AccessibleRole::Button, "Export settings"));
    fixture.click(button.x + 20.0, button.y + 10.0);
    fixture.click(button.x + 20.0, button.y + 10.0);
    assert_eq!(fixture.calls(), ["choose a new file"]);
    fixture.settle();
    fixture.press(" ");
    assert_eq!(fixture.calls(), ["choose a new file"]);
}

#[test]
fn rows_that_move_up_wait_before_they_are_clicked() {
    let settings = stored::Settings {
        skip_pages: vec!["https://bank.example/*".into()],
        ..stored::Settings::default()
    };
    for down in [4.0, 10.0, 14.0, 20.0, 26.0] {
        let fixture = Fixture::with(settings.clone());
        fixture.go_to("privacy");
        fixture.tab_to("skip-pages", "");
        fixture.press(Key::DownArrow);
        fixture.settle();
        // A double click. The list has one line less after the first.
        let remove = area(&fixture.part(AccessibleRole::Button, "Remove"));
        let (x, y) = (remove.x + remove.width - 12.0, remove.y + down);
        fixture.click(x, y);
        fixture.click(x, y);
        assert_eq!(fixture.calls(), [""; 0], "{down}");
        assert!(fixture.settings().skip_pages.is_empty() || down > remove.height);
    }
}

#[test]
fn rows_that_a_sentence_moves_wait_before_they_are_clicked() {
    let fixture = Fixture::new();
    fixture.resize(720.0, 1400.0);
    fixture.settle();
    let link = || area(&fixture.part(AccessibleRole::Button, "Group for new clips, none"));
    fixture.tab_to("scheduled-backup", "every");
    let before = link().y;
    fixture.press(Key::RightArrow);
    let after = link();
    assert!(after.y > before + 10.0);
    let (x, y) = (after.x + after.width - 14.0, after.y + 10.0);
    fixture.click(x, y);
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.settle();
    fixture.click(x, y);
    assert_eq!(fixture.calls(), ["open Groups at active-group"]);

    // The same for the notice above all rows.
    fixture.tab_to("file-rules", "");
    fixture.settle();
    fixture.hold_file(true);
    let mut settings = fixture.settings();
    settings.sound_on_copy = true;
    fixture.app.view.change_settings(settings);
    wait(1);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [""; 0]);
    fixture.settle();
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open Rules at file-rules"]);
}

#[test]
fn zero_stands_for_no_limit_and_keeps_no_page() {
    let fixture = hoarder();
    fixture.tab_to("max-clips", "");
    fixture.type_text("0");
    fixture.click_on(AccessibleRole::ListItem, "Privacy");
    assert_eq!(fixture.section(), "privacy");
    assert_eq!(fixture.settings().max_clips, None);
}

#[test]
fn a_search_keeps_its_rows_and_the_focus() {
    let fixture = Fixture::new();
    fixture.search("translations");
    assert_eq!(fixture.shown_ids(), ["language"]);
    fixture.tab_to("language", "");
    fixture.set(|settings| settings.language = "de".into());
    let hint = fixture.frame().global::<Frame>().get_hint();
    assert_eq!(hint, "Einstellung suchen");
    // No German text has the word.
    assert_eq!(fixture.shown_ids(), ["language"]);
    assert_eq!(fixture.kind(), SettingKind::Choice);
    fixture.press(Key::LeftArrow);
    assert!(fixture.settings().language != "de");

    // The search ends elsewhere, and the row in focus goes away with it.
    fixture.frame().set_query("".into());
    fixture.frame().global::<Clips>().invoke_search("".into());
    wait(100);
    fixture.settle();
    assert_eq!(fixture.kind(), SettingKind::Sections);
    assert_eq!(fixture.shown_ids()[0], "max-age-days");

    // Typed, and on to a field of the page before the hits are there. The keyboard is still somewhere.
    fixture.write("teapot");
    fixture.click(300.0, 120.0);
    assert_eq!(fixture.kind(), SettingKind::Number);
    wait(100);
    fixture.settle();
    assert_eq!(fixture.shown_ids(), [""; 0]);
    assert_eq!(fixture.kind(), SettingKind::Sections);
    // Whoever still types in the search field stays there.
    fixture.search("clip");
    assert_eq!(fixture.kind(), SettingKind::Nothing);
}

#[test]
fn a_search_shows_where_the_keys_are_and_what_it_found() {
    let fixture = Fixture::new();
    fixture.go_to("pasting");
    fixture.search("start");
    let count = fixture.shown_ids().len();
    let said = fixture.part(AccessibleRole::Text, &format!("{count} settings match."));
    let polite = Some(AccessibleLiveness::Polite);
    assert_eq!(said.accessible_live_region(), polite);
    let selected = || {
        let left = fixture.by_role(AccessibleRole::ListItem);
        let mut left = left.iter();
        let chosen = left.find(|e| e.accessible_item_selected() == Some(true));
        chosen.map(|e| String::from(e.accessible_label().unwrap()))
    };
    assert_eq!(selected(), None);
    // Past the button for the settings.
    fixture.press(Key::Tab);
    fixture.press(Key::Tab);
    assert_eq!(fixture.kind(), SettingKind::Sections);
    assert_eq!(selected().unwrap(), "Pasting and editing");
    // Down passes over the sections without a hit.
    let found = fixture.left();
    let next = found[3..].iter().find(|s| s.found).unwrap();
    assert!(next.id != found[3].id);
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.section(), next.id.as_str());
    assert_eq!(fixture.frame().get_query(), "");

    // Another word shows its hits from the top.
    fixture.search("clip");
    let top = || area(&fixture.by_id("SettingsScreen::rows")[0]).y;
    let start = top();
    fixture.scroll(-300.0);
    assert!(top() < start - 200.0);
    fixture.search("clips");
    assert_eq!(top(), start);

    fixture.search("teapot");
    let nothing = "No setting matches. Try another word.";
    let said = fixture.part(AccessibleRole::Text, nothing);
    assert_eq!(said.accessible_live_region(), polite);
    assert!(!fixture.has(AccessibleRole::Text, "0 settings match."));
}

#[test]
fn opening_at_a_setting_loses_nothing_that_was_typed() {
    let fixture = hoarder();
    fixture.go_to("privacy");
    fixture.tab_to("clear-clipboard-after", "");
    fixture.type_text("30");
    fixture.open_at("theme");
    assert_eq!(fixture.settings().clear_clipboard_after, Some(30));
    assert_eq!(fixture.focus().0, "theme");
    // A question is not left alone.
    fixture.go_to("history");
    fixture.tab_to("max-clips", "");
    fixture.type_text("5");
    fixture.open_at("theme");
    assert_eq!(fixture.section(), "history");
    let question = area(&fixture.part(AccessibleRole::Text, LOST));
    assert!(fixture.page().holds(question));
    assert_eq!(fixture.settings().max_clips, Some(60));
}

#[test]
fn the_list_on_the_left_follows_the_arrow_keys() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 260.0);
    fixture.settle();
    let list = area(&fixture.by_id("SettingsScreen::left")[0]);
    for (key, last) in [(Key::DownArrow, "System"), (Key::UpArrow, "History")] {
        for _ in 0..6 {
            fixture.press(key);
        }
        let row = area(&fixture.part(AccessibleRole::ListItem, last));
        assert!(list.holds(row), "{last}: {row:?} in {list:?}");
    }
}

#[test]
fn an_unknown_section_is_the_first_one() {
    let fixture = Fixture::new();
    let frame = fixture.frame();
    let screen = frame.global::<Settings>();
    screen.invoke_picked("appearance".into());
    fixture.settle();
    assert_eq!(fixture.shown_ids()[0], "max-age-days");
    let left = fixture.by_role(AccessibleRole::ListItem);
    assert_eq!(left[0].accessible_item_selected(), Some(true));
}

#[test]
fn esc_belongs_to_a_control_that_is_open() {
    let fixture = Fixture::new();
    let escapes = |id: &str| {
        assert!(fixture.is_open(), "{id}");
        fixture.press(Key::Escape);
        assert!(!fixture.is_open(), "{id}");
        assert_eq!(fixture.calls(), [""; 0], "{id}");
        assert_eq!(fixture.focus().0, id);
        fixture.press(Key::Escape);
        assert_eq!(fixture.calls(), ["escaped"], "{id}");
        fixture.open_at("");
    };
    fixture.tab_to("max-age-days", "");
    assert!(!fixture.is_open());
    fixture.type_text("50");
    escapes("max-age-days");
    fixture.go_to("pasting");
    fixture.tab_to("timestamp-format", "");
    assert!(!fixture.is_open());
    fixture.type_text("x");
    escapes("timestamp-format");
    fixture.go_to("privacy");
    fixture.tab_to("skip-apps", "");
    assert!(!fixture.is_open());
    fixture.press(Key::Return);
    escapes("skip-apps");
}

#[test]
fn a_hotkey_stands_in_its_pill() {
    let fixture = Fixture::with(stored::Settings {
        hotkey: "F9".into(),
        ..stored::Settings::default()
    });
    fixture.go_to("window");
    let pills = || fixture.by_type("Chord");
    let shown = pills();
    assert_eq!(shown.len(), 1);
    let pill = area(&shown[0]);
    fixture.part(AccessibleRole::Button, "Hotkey for the window, F9");
    fixture.click(pill.x + 5.0, pill.y + 9.0);
    assert_eq!(fixture.calls(), ["open Keys at hotkey"]);
    assert_eq!(fixture.kind(), SettingKind::Key);
    // Between the label and the pill a click only takes the focus.
    fixture.settle();
    fixture.click(pill.x - 40.0, pill.y + 9.0);
    assert_eq!(fixture.calls(), [""; 0]);

    fixture.set(|settings| settings.hotkey.clear());
    assert_eq!(pills().len(), 0);
    fixture.part(AccessibleRole::Button, "Hotkey for the window, no key");
}

#[test]
fn a_note_stands_beneath_its_switch() {
    let fixture = Fixture::new();
    fixture.resize(720.0, 3000.0);
    fixture.go_to("pasting");
    let notes = || fixture.by_type("Held").len();
    let height =
        || area(&fixture.part(AccessibleRole::Switch, "Use cleaned text everywhere")).height;
    let (before, tall) = (notes(), height());
    fixture.set(|settings| settings.clean_links = true);
    assert_eq!(notes(), before - 1);
    assert!(height() < tall - 10.0, "{} {tall}", height());
}

/// A click as a person makes it, with time between down and up.
fn slow_click(fixture: &Fixture, label: &str) {
    let at = area(&fixture.part(AccessibleRole::Button, label));
    let position = LogicalPosition::new(at.x + 30.0, at.y + 12.0);
    let button = PointerEventButton::Left;
    fixture.send(WindowEvent::PointerMoved { position });
    fixture.send(WindowEvent::PointerPressed { position, button });
    wait(80);
    fixture.send(WindowEvent::PointerReleased { position, button });
    wait(2);
}

#[test]
fn a_click_on_delete_says_no_yes_to_a_number_that_was_not_read() {
    let fixture = hoarder();
    fixture.tab_to("max-clips", "");
    fixture.enter("20");
    fixture.settle();
    // Typed over, not handed over yet, and then the click on the answer to 20.
    for _ in 0..2 {
        fixture.press(Key::Backspace);
    }
    fixture.type_text("5");
    slow_click(&fixture, "Delete them");
    assert_ne!(fixture.settings().max_clips, Some(5));
}

#[test]
fn a_limit_changed_elsewhere_ends_a_question_that_would_only_loosen_it() {
    for elsewhere in [10, 20] {
        let fixture = hoarder();
        fixture.tab_to("max-clips", "");
        fixture.enter("20");
        fixture.settle();
        fixture.set(|settings| settings.max_clips = Some(elsewhere));
        fixture.settle();
        assert!(
            !fixture.has(AccessibleRole::Button, "Delete them"),
            "limit is {elsewhere} now, and the screen still asks"
        );
    }
}

#[test]
fn a_question_is_counted_again_when_something_changes_its_number() {
    let fixture = hoarder();
    let asks = |lost: u32| {
        let said = format!("{lost} clips would be deleted for good.");
        fixture.has(AccessibleRole::Text, &said)
    };
    fixture.tab_to("max-clips", "");
    fixture.enter("20");
    assert!(asks(30));
    // Nine clips are from the last nine days.
    fixture.set(|settings| settings.max_age_days = Some(9));
    assert!(asks(41));
    // Nobody says so when clips only grow older, so the window asks when it comes to the front.
    fixture.app.view.send(Job::With(Box::new(|store| {
        thin_out(store, 30);
        Box::new(|_| {})
    })));
    fixture.arrive();
    assert!(asks(41));
    fixture.app.view.on_front();
    fixture.arrive();
    assert!(asks(21));
    assert_eq!(fixture.settings().max_clips, Some(60));
}

/// A start in this folder with that settings file, as if somebody had written it by hand.
fn start(dir: TempDir, file: &str) -> App {
    let file = format!("language = \"en\"\n{file}\n");
    fs::write(dir.path().join("settings.toml"), file).unwrap();
    start_again(dir)
}

fn start_again(dir: TempDir) -> App {
    let loaded = stored::Settings::load(dir.path());
    App::in_dir(dir, Fake::default(), history(50), loaded)
}

#[test]
fn a_stricter_limit_in_the_settings_file_waits_for_a_yes() {
    let held = "\u{201c}Number of clips\u{201d} is stricter in the settings file than it was before. The old limit stays until you have answered in the settings.";
    for (answer, limit) in [("Delete them", 5), ("Keep 60", 60)] {
        let app = start(tempfile::tempdir().unwrap(), "max_clips = 60");
        let app = start(app.dir, "max_clips = 5");
        assert_eq!(app.view.settings().max_clips, Some(60));
        app.view.on_event(HOTKEY);
        app.until("the sentence", |app| app.window().get_notice() == held);

        let fixture = Fixture::on(app);
        // Leaving the screen is no answer.
        fixture.go_to("privacy");
        fixture.leave();
        fixture.open_at("");
        assert_eq!(fixture.screen_notice(), held);
        assert_eq!(fixture.settings().max_clips, Some(60));
        fixture.click_on(AccessibleRole::Button, &format!("{held} Answer"));
        fixture.settle();
        assert_eq!(fixture.focus().0, "max-clips");
        fixture.part(AccessibleRole::Text, LOST);
        fixture.click_on(AccessibleRole::Button, answer);
        assert_eq!(fixture.settings().max_clips, Some(limit));
        assert_eq!(fixture.screen_notice(), "");

        // It is in the file now, and nobody is asked twice.
        fixture.leave();
        let fixture = Fixture::on(start_again(fixture.app.dir));
        assert_eq!(fixture.settings().max_clips, Some(limit));
        assert_eq!(fixture.screen_notice(), "");
    }
}

#[test]
fn a_limit_in_the_settings_file_that_deletes_nothing_asks_nothing() {
    let first = "max_clips = 60\nmax_age_days = 100";
    let app = start(tempfile::tempdir().unwrap(), first);
    let app = start(app.dir, "max_clips = 55\nmax_age_days = 200");
    // A longer time needs no number.
    assert_eq!(app.view.settings().max_age_days, Some(200));
    assert_eq!(app.view.settings().max_clips, Some(60));
    app.view.on_event(HOTKEY);
    app.until("the number", |app| {
        app.view.settings().max_clips == Some(55)
    });
    assert_eq!(app.window().get_notice(), "");
    assert_eq!(Fixture::on(app).screen_notice(), "");
}

#[test]
fn a_start_at_login_that_is_refused_says_so() {
    let fixture = Fixture::new();
    fixture.app.fake.refuse("start at login");
    fixture.go_to("system");
    fixture.tab_to("autostart", "");
    fixture.press(" ");
    let start = fixture.part(AccessibleRole::Switch, "Start at login");
    assert_eq!(start.accessible_checked(), Some(false));
    let why = "Start at login could not be set up. Turn the switch on again in the settings.";
    let problem = || String::from(fixture.row("autostart").line.problem);
    assert!(problem().starts_with(why), "{}", problem());

    fixture.app.fake.refuse_nothing();
    fixture.settle();
    fixture.press(" ");
    let start = fixture.part(AccessibleRole::Switch, "Start at login");
    assert_eq!(start.accessible_checked(), Some(true));
    assert_eq!(problem(), "");
}

// A Mac has no such key.
#[cfg(not(target_os = "macos"))]
#[test]
fn win_v_says_that_it_waits_for_the_next_sign_in() {
    let fixture = Fixture::new();
    fixture.app.fake.hold_win_v();
    fixture.go_to("window");
    fixture.tab_to("win-v", "");
    let why = "Win+V opens Hoardling once you have signed in to Windows again.";
    assert!(!fixture.has(AccessibleRole::Text, why));
    fixture.press(" ");
    assert!(fixture.settings().win_v);
    fixture.part(AccessibleRole::Text, why);
    fixture.settle();
    fixture.press(" ");
    assert!(!fixture.has(AccessibleRole::Text, why));
}

#[test]
fn the_footer_says_what_the_keys_do() {
    let fixture = hoarder();
    assert_eq!(fixture.keys(), ["section", "next setting", "back"]);
    let step = ["one step", "take it", "next setting"];
    fixture.tab_to("max-clips", "");
    assert_eq!(fixture.keys(), [&step[..], &["back"]].concat());
    // Esc belongs to what was typed, and then to the question.
    fixture.type_text("5");
    assert_eq!(fixture.keys(), [&step[..], &["do not change"]].concat());
    fixture.press(Key::Return);
    fixture.settle();
    fixture.press(Key::Tab);
    let answer = ["choose", "take it", "next setting", "do not change"];
    assert_eq!(fixture.keys(), answer);
    fixture.press(Key::Escape);
    for (section, id, part, does) in [
        ("history", "clear-on-quit", "", "turn on or off"),
        ("history", "compact", "", "start"),
        ("history", "scheduled-backup", "every", "choose"),
        ("history", "scheduled-backup", "folder", "take it"),
        ("history", "file-rules", "", "open"),
        ("privacy", "skip-apps", "", "add"),
        ("window", "hotkey", "", "open"),
    ] {
        fixture.go_to(section);
        fixture.tab_to(id, part);
        assert_eq!(fixture.keys(), [does, "next setting", "back"], "{id}");
    }

    // The last line of a list is for a new entry, and only the others can go.
    fixture.set(|settings| settings.skip_apps = vec!["KeePassXC.exe".into()]);
    fixture.go_to("privacy");
    fixture.tab_to("skip-apps", "");
    let entry = ["change", "remove", "next setting", "back"];
    assert_eq!(fixture.keys(), entry);
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.keys(), ["add", "next setting", "back"]);
}

#[test]
fn quitting_hands_over_what_was_typed() {
    let fixture = Fixture::new();
    fixture.go_to("privacy");
    fixture.tab_to("clear-clipboard-after", "");
    fixture.type_text("30");
    fixture.app.view.quit();
    wait(1);
    fixture.until(|| {
        let saved = stored::Settings::load(fixture.app.dir.path()).settings;
        saved.clear_clipboard_after == Some(30)
    });
}

/// Runs one of the two commands about the settings file from its row.
fn run(fixture: &Fixture, id: &str) {
    fixture.go_to("system");
    fixture.tab_to(id, "");
    fixture.press(Key::Return);
}

/// The answers to the question about a file, with what stands beside them.
fn answers(fixture: &Fixture) -> Vec<(String, String)> {
    fixture.until(|| fixture.app.view.shown() == Screen::Commands);
    fixture.settle();
    let frame = fixture.frame();
    let rows = frame.global::<Commands>().get_rows();
    let rows = rows.iter().map(|row| (row.label.into(), row.text.into()));
    rows.collect()
}

/// The settings file of somebody with a few settings of their own.
fn settings_file(dir: &TempDir) -> PathBuf {
    let theirs = Fixture::with(stored::Settings {
        theme: stored::Theme::Dark,
        skip_apps: vec!["KeePassXC.exe".into()],
        max_clips: Some(400),
        ..stored::Settings::default()
    });
    let file = dir.path().join("taken along.toml");
    theirs.app.fake.choose(Some(file.clone()));
    run(&theirs, "export-settings");
    let told = format!("The settings are now also in {}.", file.display());
    theirs.until(|| theirs.told() == told);
    file
}

#[test]
fn settings_out_of_a_file_are_taken_over_after_a_yes() {
    let dir = tempfile::tempdir().unwrap();
    let file = settings_file(&dir);
    let fixture = Fixture::new();
    fixture.app.fake.choose(Some(file));
    let before = fixture.settings();

    run(&fixture, "import-settings");
    let asked = answers(&fixture);
    let labels: Vec<&str> = asked.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(labels, ["Take over 2 settings", "Take over nothing"]);
    // All of it stands beside both answers, also what the file cannot do.
    for (_, text) in &asked {
        assert!(
            text.contains("Light or dark: system \u{2192} dark"),
            "{text}"
        );
        assert!(text.contains("KeePassXC.exe"), "{text}");
        let (_, left) = text.split_once("Not taken over:").unwrap();
        assert!(left.contains("Number of clips: It could delete clips"));
    }
    assert!(fixture.settings() == before);
    fixture.press(Key::DownArrow);
    fixture.press(Key::Return);
    fixture.settle();
    assert!(fixture.app.view.shown() == Screen::Settings);
    assert!(fixture.settings() == before);

    run(&fixture, "import-settings");
    answers(&fixture);
    fixture.press(Key::Return);
    fixture.until(|| fixture.told() == "2 settings were taken over.");
    assert!(fixture.app.view.shown() == Screen::Settings);
    let after = stored::Settings {
        theme: stored::Theme::Dark,
        skip_apps: vec!["KeePassXC.exe".into()],
        ..before
    };
    assert!(fixture.settings() == after);
}

#[test]
fn a_setting_that_changed_before_the_yes_stays_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let file = settings_file(&dir);
    let fixture = Fixture::new();
    fixture.app.fake.choose(Some(file));
    run(&fixture, "import-settings");
    answers(&fixture);
    fixture.set(|settings| settings.theme = stored::Theme::Light);
    fixture.press(Key::Return);
    let told =
        "1 setting was taken over. Changed in the meantime and left as they are: Light or dark.";
    fixture.until(|| fixture.told() == told);
    assert!(fixture.settings().theme == stored::Theme::Light);
    assert_eq!(fixture.settings().skip_apps, ["KeePassXC.exe"]);
}

#[test]
fn a_settings_file_that_brings_nothing_says_why() {
    let fixture = Fixture::new();
    let file = fixture.app.dir.path().join("a.toml");
    fixture.app.fake.choose(Some(file.clone()));
    let run_with = |id: &str, told: &str| {
        run(&fixture, id);
        fixture.until(|| fixture.told().starts_with(told));
        assert!(fixture.app.view.shown() == Screen::Settings);
    };
    run_with("import-settings", "The file could not be read.");
    run_with("export-settings", "The settings are now also in ");
    let same = "The file holds the same settings as this computer.";
    run_with("import-settings", same);
    fs::write(&file, "something else").unwrap();
    run_with(
        "import-settings",
        "This file is not a Hoardling settings file.",
    );
    fixture.app.fake.refuse("choose a file");
    run_with("import-settings", "No file could be chosen: ");

    // Nobody picks one.
    fixture.app.fake.refuse_nothing();
    fixture.app.fake.choose(None);
    run_with("import-settings", "No file could be chosen: ");
}

#[test]
fn a_person_is_asked_for_one_file_at_a_time() {
    let fixture = Fixture::new();
    fixture.calls();
    let start = |id: &str| {
        assert!(fixture.app.view.run_on(id, &Here::default()));
    };
    start("import-settings");
    start("import-settings");
    start("export-settings");
    assert_eq!(fixture.calls(), ["choose a file"]);
    // The first one is over.
    fixture.until(|| {
        start("export-settings");
        fixture.calls() == ["choose a new file"]
    });
}

struct Canvas(Rc<MinimalSoftwareWindow>);

impl Platform for Canvas {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }

    /// Without this, a pause would last as long as the real clock says.
    fn duration_since_start(&self) -> Duration {
        WAITED.get()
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

fn canvas() -> Rc<MinimalSoftwareWindow> {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Canvas(screen.clone()))).unwrap();
    desk::has_platform();
    screen
}

#[test]
fn the_colours_on_the_left_say_where_the_keys_and_the_hits_are() {
    let screen = canvas();
    let fixture = Fixture::new();
    screen.set_size(PhysicalSize::new(720, 440));
    let frame = fixture.frame();
    let theme = frame.global::<Theme>();
    theme.set_wanted(ColorScheme::Light);
    fixture.settle();
    let ink = |color: slint::Color| (color.red(), color.green(), color.blue());
    let focus = ink(theme.get_focus());
    // What is painted in the marked part of a row on the left.
    let painted = |index: usize| {
        let row = area(&fixture.by_id("Sections::marked")[index]);
        let pixels = draw(&screen);
        let line = |y: usize| {
            let from = y * 720 + row.x as usize;
            &pixels[from..from + row.width as usize]
        };
        let lines = (row.y as usize..(row.y + row.height) as usize).flat_map(line);
        lines.map(|p| (p.r, p.g, p.b)).collect::<Vec<_>>()
    };
    let count = |index: usize, ink| painted(index).iter().filter(|p| **p == ink).count();
    let focused = count(0, focus);
    assert!(focused > 200);
    fixture.press(Key::Tab);
    let stripe = count(0, focus);
    assert!(stripe > 0 && stripe < focused);

    fixture.search("start");
    let quiet = ink(theme.get_quiet());
    let light = |ink: (u8, u8, u8)| u32::from(ink.0) + u32::from(ink.1) + u32::from(ink.2);
    let darkest = |index: usize| painted(index).into_iter().map(light).min().unwrap();
    for (index, section) in fixture.left().iter().enumerate() {
        let is_quiet = darkest(index) >= light(quiet) - 20;
        assert_eq!(is_quiet, !section.found, "{}", section.label);
    }
    // In a search there is a ring instead, and only while the keys are there.
    assert_eq!(count(0, focus), 0);
    fixture.press(Key::Tab);
    fixture.press(Key::Tab);
    assert_eq!(fixture.kind(), SettingKind::Sections);
    let ring = count(0, focus);
    assert!(ring > 200 && ring < 1000, "{ring}");
}

fn save(screen: &MinimalSoftwareWindow, path: std::path::PathBuf) {
    let size = screen.size();
    let pixels = draw(screen);
    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let file = fs::File::create(path).unwrap();
    let mut picture = png::Encoder::new(file, size.width, size.height);
    picture.set_color(png::ColorType::Rgb);
    let mut picture = picture.write_header().unwrap();
    picture.write_image_data(&bytes).unwrap();
}

/// The settings of somebody who has used the app for a while.
fn used() -> stored::Settings {
    let rule = |pattern: &str| stored::PatternRule {
        pattern: pattern.into(),
        app: None,
    };
    let mut settings = stored::Settings {
        max_age_days: Some(50),
        max_clips: Some(5000),
        max_history_mb: Some(500),
        active_group: vec!["Work".into(), "Invoices".into()],
        skip_apps: vec!["KeePassXC.exe".into(), "mstsc.exe".into()],
        skip_pages: vec!["https://bank.example/*".into()],
        skip_patterns: vec![
            rule("4[0-9]{15}"),
            rule("^sk-"),
            rule(concat!("BEGIN ", "PRIVATE KEY")),
        ],
        clear_clipboard_after: Some(45),
        paste_separator: " / ".into(),
        clean_links: true,
        ocr: true,
        ..stored::Settings::default()
    };
    settings.kind_limits.image = Some(90);
    settings.scheduled_backup.every = stored::Every::Week;
    settings.scheduled_backup.folder = "/Volumes/Backup".into();
    settings.outside_editor.text = Some("C:\\Program Files\\Notepad++\\notepad++.exe".into());
    settings
}

/// PICTURES=<folder> cargo test -p hoardling --test settings_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = std::path::PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    let only = std::env::var("ONLY").unwrap_or_default();
    let screen = canvas();

    let ask = |f: &Fixture| {
        f.tab_to("max-clips", "");
        f.enter("5");
        f.settle();
        f.press(Key::Tab);
    };
    let ask_backups = |f: &Fixture| {
        f.tab_to("scheduled-backup", "keep");
        f.enter("2");
        f.settle();
        f.press(Key::Tab);
    };
    let pause = |f: &Fixture| {
        f.set(|settings| settings.skip_apps.push("tools/a.exe".into()));
        f.go_to("privacy");
    };
    let search_left = |f: &Fixture, typed: &str| {
        f.go_to("pasting");
        f.search(typed);
        f.press(Key::Tab);
        f.press(Key::Tab);
    };

    type Set<'a> = &'a dyn Fn(&Fixture);
    let states: [(&str, &str, (u32, u32), Set); 30] = [
        ("question", "en", (720, 440), &ask),
        ("question-german", "de", (720, 440), &ask),
        ("question-small", "de", (480, 260), &ask),
        ("question-backups", "en", (720, 440), &ask_backups),
        ("question-backups-german", "de", (720, 440), &ask_backups),
        ("paused", "en", (720, 440), &pause),
        ("paused-german", "de", (720, 440), &pause),
        ("paused-small", "de", (480, 260), &pause),
        ("search-left", "en", (720, 440), &|f| search_left(f, "sync")),
        ("search-left-german", "de", (720, 440), &|f| {
            search_left(f, "sync")
        }),
        ("history-end-german", "de", (720, 440), &|f| {
            f.scroll(-9000.0)
        }),
        ("history", "en", (720, 440), &|_| ()),
        ("history-end", "en", (720, 440), &|f| f.scroll(-9000.0)),
        ("history-whole", "en", (720, 1100), &|_| ()),
        ("privacy", "en", (720, 440), &|f| {
            f.go_to("privacy");
            f.tab_to("skip-apps", "");
            f.press(Key::DownArrow);
        }),
        ("privacy-whole", "en", (720, 1200), &|f| f.go_to("privacy")),
        ("pasting", "en", (720, 440), &|f| f.go_to("pasting")),
        ("pasting-whole", "en", (720, 1300), &|f| f.go_to("pasting")),
        ("look", "en", (720, 440), &|f| {
            f.go_to("look");
            f.tab_to("theme", "");
        }),
        ("window-whole", "en", (720, 1300), &|f| f.go_to("window")),
        ("sync", "en", (720, 440), &|f| f.go_to("sync")),
        ("system-whole", "en", (720, 1100), &|f| f.go_to("system")),
        ("search", "en", (720, 440), &|f| f.search("images")),
        ("search-limits", "en", (720, 440), &|f| f.search("size")),
        ("no-hits", "en", (720, 440), &|f| f.search("teapot")),
        ("number", "en", (720, 440), &|f| {
            f.tab_to("max-age-days", "");
            f.type_text("365");
        }),
        ("refused", "en", (720, 440), &|f| {
            f.go_to("look");
            f.tab_to("row-height", "");
            f.type_text("99");
            f.press(Key::Return);
        }),
        ("history-german", "de", (720, 440), &|_| ()),
        ("german", "de", (720, 440), &|f| f.go_to("pasting")),
        ("small", "de", (480, 260), &|_| ()),
    ];
    for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
        for scale in [1, 2] {
            for (name, lang, (width, height), set) in states {
                if !name.starts_with(&only) {
                    continue;
                }
                let app = App::with(history(50), speaking(lang, used()));
                let fixture = Fixture::on(app);
                let scale_factor = scale as f32;
                fixture.send(WindowEvent::ScaleFactorChanged { scale_factor });
                screen.set_size(PhysicalSize::new(width * scale, height * scale));
                fixture.frame().global::<Theme>().set_wanted(scheme);
                // The new size counts as a change of the page, which holds back the first Enter.
                fixture.settle();
                set(&fixture);
                save(
                    &screen,
                    folder.join(format!("{name}-{theme}-{scale}00.png")),
                );
            }
        }
    }
}

use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use hoardling::keymap::Keymap;
use hoardling::lang::Lang;
use hoardling::palette::{Applies, Palette};
use hoardling::screens::commands::pick_rows;
use hoardling::{Clips, Commands, Frame, Hit, KeyHint, MainWindow, PickRow, Theme};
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

/// The letters of a label that were typed, as the screen takes them.
fn hits(label: &str, mark: Range<usize>) -> ModelRc<Hit> {
    let part = |from: usize, to: usize| -> SharedString {
        let letters = label.chars().skip(from).take(to - from);
        letters.collect::<String>().into()
    };
    let hit = Hit {
        upto: part(0, mark.end),
        text: part(mark.start, mark.end),
    };
    ModelRc::new(VecModel::from(vec![hit]))
}

const COMMANDS: [(Key, &str); 12] = [
    (Key::UpArrow, "up"),
    (Key::DownArrow, "down"),
    (Key::PageUp, "page-up"),
    (Key::PageDown, "page-down"),
    (Key::Home, "first"),
    (Key::End, "last"),
    (Key::Return, "paste"),
    (Key::F7, "scroll-up"),
    (Key::F8, "scroll-down"),
    (Key::F9, "scroll-page-up"),
    (Key::F10, "scroll-page-down"),
    (Key::F11, "keep"),
];

/// What the app holds while the list is open.
struct List {
    lang: Lang,
    palette: Palette,
    recent: Vec<&'static str>,
    typed: String,
    open: bool,
    rows: Rc<VecModel<PickRow>>,
}

/// What applies to one clip of plain text that is in no group, while the list itself is open.
fn applies(id: &str) -> Applies {
    match id {
        "leave-group" | "undo-delete" | "restore-original" | "unpin" | "unpair" => Applies::No,
        "save-image" | "read-image" | "open-folder" | "paste-paths" => Applies::No,
        // The list is open, and these are the keys in it.
        "commands" | "search" | "up" | "down" | "page-up" | "page-down" | "first" | "last" => {
            Applies::No
        }
        "edit-outside" => Applies::Because("This is off."),
        _ => Applies::Yes,
    }
}

impl List {
    fn new(language: &str) -> List {
        let lang = Lang::new(language, &[]);
        List {
            palette: Palette::new(&lang, &Keymap::default(), |_| None, applies),
            lang,
            recent: vec!["move-to-group", "text-join-lines", "qr-code"],
            typed: String::new(),
            open: false,
            rows: Rc::default(),
        }
    }

    /// Belongs after every change of what is typed and of the palette. Returns the row where the
    /// marked command stands now, or -1. The caller hands it to `settle`.
    fn fill(&mut self, marked: &str) -> i32 {
        let found = self.palette.list(&self.typed, &self.recent);
        let row = found.iter().position(|hit| marked == hit.row.entry.id);
        self.rows
            .set_vec(pick_rows(&found, &self.typed, &self.recent, &self.lang));
        // Nothing is marked yet when the list opens.
        let was_open = std::mem::replace(&mut self.open, true);
        row.filter(|_| was_open).map_or(-1, |row| row as i32)
    }

    fn footer(&self, id: &str) -> Vec<KeyHint> {
        let found = self.palette.list(&self.typed, &self.recent);
        let marked = found.iter().find(|hit| hit.row.entry.id == id);
        let enter = marked.map(|hit| {
            let does = match (hit.row.setting, hit.row.asks_more) {
                (true, _) => "commands.key.setting",
                (_, true) => "commands.key.next",
                _ => "commands.key.run",
            };
            ("Enter", self.lang.say(does, &[]))
        });
        let close = ("Esc", "clear search".to_string());
        let hints = enter.into_iter().chain([close]);
        hints
            .map(|(key, action)| KeyHint {
                key: key.into(),
                action: action.into(),
                ..KeyHint::default()
            })
            .collect()
    }
}

/// `state` is not borrowed any more when the screen says where the mark went.
fn settle(frame: &MainWindow, state: &RefCell<List>, typing: bool) {
    let opens = !state.borrow().open;
    let commands = frame.global::<Commands>();
    let row = state.borrow_mut().fill(&commands.get_marked_id());
    commands.invoke_settle(row, if opens || typing { 0 } else { -1 }, typing);
}

struct Fixture {
    frame: MainWindow,
    list: Rc<RefCell<List>>,
    calls: Rc<RefCell<Vec<String>>>,
}

impl Fixture {
    fn new() -> Self {
        i_slint_backend_testing::init_no_event_loop();
        Self::on_this_platform("en")
    }

    fn on_this_platform(language: &str) -> Self {
        let frame = MainWindow::new().unwrap();
        let list = Rc::new(RefCell::new(List::new(language)));
        let calls = Rc::new(RefCell::new(Vec::new()));
        let commands = frame.global::<Commands>();
        {
            let list = list.borrow();
            commands.set_rows(list.rows.clone().into());
            commands.set_name(list.lang.say("commands.name", &[]).into());
            commands.set_nothing(list.lang.say("commands.nothing", &[]).into());
        }

        let (weak, state) = (frame.as_weak(), list.clone());
        frame.global::<Clips>().on_search(move |query| {
            let frame = weak.unwrap();
            let Some(typed) = query.strip_prefix('>') else {
                state.borrow_mut().open = false;
                return frame.global::<Frame>().set_shown(hoardling::Screen::Clips);
            };
            frame
                .global::<Frame>()
                .set_shown(hoardling::Screen::Commands);
            state.borrow_mut().typed = typed.into();
            settle(&frame, &state, true);
        });
        let (weak, state) = (frame.as_weak(), list.clone());
        commands.on_moved(move |id| {
            let hints = state.borrow().footer(&id);
            weak.unwrap().set_keys(ModelRc::new(VecModel::from(hints)));
        });
        let log = calls.clone();
        let weak = frame.as_weak();
        frame.on_key(move |text, _, repeated| {
            let of = |key: Key| text == SharedString::from(key);
            if of(Key::Escape) {
                log.borrow_mut().push("escaped".into());
                return true;
            }
            let command = COMMANDS.iter().find(|(key, _)| of(*key));
            command.is_some_and(|(_, id)| {
                let frame = weak.unwrap();
                let commands = frame.global::<Commands>();
                commands.invoke_run((*id).into(), repeated)
            })
        });
        let log = calls.clone();
        commands.on_chosen(move |id| log.borrow_mut().push(id.into()));

        frame.show().unwrap();
        let fixture = Self { frame, list, calls };
        fixture.send(WindowEvent::WindowActiveChanged(true));
        fixture.resize(720.0, 440.0);
        fixture
    }

    fn send(&self, event: WindowEvent) {
        self.frame.window().dispatch_event(event);
        wait(1);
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

    fn resize(&self, width: f32, height: f32) {
        self.send(WindowEvent::Resized {
            size: LogicalSize::new(width, height),
        });
    }

    /// Once the pause after the change of screens is over.
    fn click(&self, element: &ElementHandle) {
        let at = area_of(element);
        let position = LogicalPosition::new(at.x + at.width / 2.0, at.y + at.height / 2.0);
        let button = PointerEventButton::Left;
        self.send(WindowEvent::PointerMoved { position });
        self.send(WindowEvent::PointerPressed { position, button });
        self.send(WindowEvent::PointerReleased { position, button });
    }

    fn marked(&self) -> String {
        self.frame.global::<Commands>().get_marked_id().into()
    }

    /// The rows that are built, from the top.
    fn built(&self) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.frame)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all()
    }

    /// The one row that a screen reader is told is selected.
    fn selected(&self) -> ElementHandle {
        let mut rows = self.built();
        rows.retain(|row| row.accessible_item_selected() == Some(true));
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    }

    fn by_id(&self, id: &str) -> Vec<ElementHandle> {
        ElementHandle::find_by_element_id(&self.frame, id).collect()
    }

    /// What stands on the right.
    fn beside(&self) -> Vec<String> {
        ElementHandle::find_by_element_type_name(&self.frame, "Paragraph")
            .filter_map(|text| text.accessible_label())
            .map(String::from)
            .collect()
    }

    fn ids(&self) -> Vec<String> {
        let rows = &self.list.borrow().rows;
        rows.iter().map(|row| row.id.into()).collect()
    }

    fn row(&self, id: &str) -> PickRow {
        let rows = &self.list.borrow().rows;
        rows.iter().find(|row| row.id == id).unwrap()
    }

    /// The other commands apply from now on.
    fn change(&self, applies: impl Fn(&str) -> Applies) {
        let mut list = self.list.borrow_mut();
        list.palette = Palette::new(&list.lang, &Keymap::default(), |_| None, applies);
        drop(list);
        settle(&self.frame, &self.list, false);
        wait(1);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.take()
    }
}

fn wait(millis: u64) {
    mock_elapsed_time(Duration::from_millis(millis));
}

#[derive(Clone, Copy, Debug)]
struct Area {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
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
fn the_sign_shows_the_commands_in_the_place_of_the_clips() {
    let fixture = Fixture::new();
    assert!(fixture.built().is_empty());

    fixture.type_text(">");
    assert_eq!(fixture.marked(), "move-to-group");
    assert_eq!(fixture.row("move-to-group").heading, "used last");
    assert_eq!(fixture.row("paste").heading, "Clips");

    fixture.press(Key::Backspace);
    assert!(fixture.built().is_empty());
}

#[test]
fn a_command_that_changes_nothing_is_not_there() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    let ids = fixture.ids();
    assert!(ids.contains(&"quit".into()));
    for id in ["leave-group", "commands", "down", "edit-outside", "send-to"] {
        assert!(!ids.contains(&id.into()), "{id}");
    }
    // Neither are the settings, until something is typed.
    assert!(!ids.contains(&"theme".into()));
    fixture.type_text("take out of the group");
    assert!(!fixture.ids().contains(&"leave-group".into()));
}

#[test]
fn every_command_is_reached_by_key() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    let ids = fixture.ids();
    for id in &ids {
        assert_eq!(fixture.marked(), *id);
        assert_eq!(fixture.selected().accessible_label().unwrap(), {
            fixture.row(id).spoken
        });
        fixture.press(Key::DownArrow);
    }
    assert_eq!(&fixture.marked(), ids.last().unwrap());

    fixture.press(Key::Home);
    assert_eq!(fixture.marked(), ids[0]);
    fixture.press(Key::PageDown);
    let page = ids.iter().position(|id| *id == fixture.marked()).unwrap();
    assert!((5..9).contains(&page), "{page}");
    fixture.press(Key::PageUp);
    assert_eq!(fixture.marked(), ids[0]);
    fixture.press(Key::UpArrow);
    assert_eq!(fixture.marked(), ids[0]);

    // The focus never left the search field.
    fixture.type_text("quit");
    assert_eq!(fixture.frame.get_query(), ">quit");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["quit"]);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["escaped"]);
}

#[test]
fn a_held_enter_runs_a_command_once() {
    let fixture = Fixture::new();
    fixture.type_text(">qui");
    let text: SharedString = Key::Return.into();
    fixture.send(WindowEvent::KeyPressed { text: text.clone() });
    fixture.send(WindowEvent::KeyPressRepeated { text: text.clone() });
    fixture.send(WindowEvent::KeyReleased { text });
    assert_eq!(fixture.calls(), ["quit"]);
}

#[test]
fn commands_of_the_clips_stay_out_of_the_list() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    let commands = fixture.frame.global::<Commands>();
    for command in ["keep", "delete", "paste-plain", "paste-row:2"] {
        assert!(!commands.invoke_run(command.into(), false), "{command}");
    }
    assert!(fixture.calls().is_empty());
}

#[test]
fn a_click_marks_and_a_double_click_runs() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    wait(501);
    let before = fixture.built();
    let third = fixture.ids()[2].clone();
    fixture.click(&before[2]);
    assert_eq!(fixture.marked(), third);
    assert_eq!(fixture.row(&third).text, *fixture.beside()[0]);
    assert!(fixture.calls().is_empty());

    // Nothing moved under the pointer.
    fixture.click(&fixture.built()[2]);
    assert_eq!(fixture.calls(), [third]);
    // And the keys go on from there.
    fixture.press(Key::UpArrow);
    assert_eq!(fixture.marked(), fixture.ids()[1]);
}

#[test]
fn the_marked_command_is_described_in_the_place_of_the_preview() {
    let fixture = Fixture::new();
    fixture.type_text(">large prev");
    // A cost that nobody has measured is not told.
    assert!(fixture.row("preview").aside.is_empty());
    assert_eq!(
        fixture.beside(),
        ["Shows the selected clip across the whole window. Use it again to go back."]
    );
    // It starts where a preview does.
    let line = area_of(&fixture.by_id("CommandsScreen::line")[0]);
    assert_eq!((line.x, line.width), (288.0, 1.0));
    let text = ElementHandle::find_by_element_type_name(&fixture.frame, "Paragraph").next();
    assert_eq!(area_of(&text.unwrap()).x, 309.0);
}

#[test]
fn what_matches_by_its_label_comes_first() {
    let fixture = Fixture::new();
    fixture.type_text(">join");
    let rows: Vec<PickRow> = fixture.list.borrow().rows.iter().collect();
    let about = rows.iter().position(|row| !row.heading.is_empty()).unwrap();
    assert_eq!(rows[about].heading, "in the description");
    assert!(about > 2 && about < rows.len());
    for (at, row) in rows.iter().enumerate() {
        assert_eq!(row.label.to_lowercase().contains("join"), at < about);
        assert_eq!(row.hits.row_count() == 1, at < about, "{}", row.label);
    }
    assert_eq!(rows[0].id, *fixture.marked());
}

#[test]
fn the_letters_that_were_typed_are_marked() {
    let fixture = Fixture::new();
    // The first size of the sheet has room for the whole label.
    fixture.resize(832.0, 520.0);
    fixture.type_text(">text plain");
    let row = fixture.row("paste-plain");
    let hits: Vec<_> = row.hits.iter().map(|hit| (hit.upto, hit.text)).collect();
    let expected = [("Paste as plain", "plain"), ("Paste as plain text", "text")];
    assert_eq!(
        hits,
        expected.map(|(upto, text)| (upto.into(), text.into()))
    );

    // One area for each, behind the letters and not beside them.
    let label = area_of(&fixture.by_id("Entry::label")[0]);
    let marks: Vec<_> = fixture.by_id("Entry::mark").iter().map(area_of).collect();
    let (plain, text) = (marks[0], marks[1]);
    assert!(plain.x > label.x + 40.0 && plain.width > 20.0, "{plain:?}");
    let space = text.x - (plain.x + plain.width);
    assert!((2.0..6.0).contains(&space), "{plain:?}, {text:?}");
    let end = label.x + label.width - (text.x + text.width);
    assert!((0.0..1.5).contains(&end), "{label:?}, {text:?}");
}

#[test]
fn a_mark_follows_a_label_from_the_right() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    let mut row = fixture.row("paste");
    row.label = "הדבקה כטקסט פשוט".into();
    row.rtl = true;
    row.hits = hits(&row.label, 0..5);
    row.heading = "".into();
    fixture.list.borrow().rows.set_vec([row]);
    fixture
        .frame
        .global::<Commands>()
        .invoke_settle(-1, 0, true);
    wait(1);
    let label = area_of(&fixture.by_id("Entry::label")[0]);
    let mark = area_of(&fixture.by_id("Entry::mark")[0]);
    let end = label.x + label.width - (mark.x + mark.width);
    assert!(end.abs() < 1.0, "{label:?}, {mark:?}");
    assert!(mark.width < label.width / 2.0);
}

#[test]
fn the_mark_stays_on_its_command_when_the_list_changes() {
    let fixture = Fixture::new();
    fixture.type_text(">pas");
    // Nobody moved the mark, so it is on the best one with every letter.
    assert_eq!(fixture.marked(), fixture.ids()[0]);
    for _ in 0..3 {
        fixture.press(Key::DownArrow);
    }
    let kept = fixture.marked();
    let before = fixture.ids().iter().position(|id| *id == kept).unwrap();
    assert_eq!(before, 3);

    // Two commands above it are gone, and what stood on its row is another one.
    let gone = fixture.ids()[..2].to_vec();
    fixture.change(|id| {
        if gone.iter().any(|gone| gone == id) {
            Applies::No
        } else {
            applies(id)
        }
    });
    assert_eq!(fixture.marked(), kept);
    assert_eq!(fixture.ids()[1], kept);
    let label = fixture.selected().accessible_label().unwrap();
    assert_eq!(label, fixture.row(&kept).spoken);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), std::slice::from_ref(&kept));

    // Gone itself, none takes its place, or Enter would run something else.
    fixture.change(|id| if id == kept { Applies::No } else { applies(id) });
    assert_eq!(fixture.marked(), "");
    fixture.press(Key::Return);
    assert!(fixture.calls().is_empty());
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.marked(), fixture.ids()[0]);
}

#[test]
fn typing_marks_the_best_command_wherever_the_mark_was() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    while fixture.row(&fixture.marked()).label != "Forget deleted clips now" {
        fixture.press(Key::DownArrow);
    }
    // It has the word in its label too, and takes away the way back for deleted clips.
    let marked = fixture.marked();
    fixture.type_text("delete");
    fixture.row(&marked);
    assert_eq!(fixture.marked(), "delete");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["delete"]);
    // The same when letters are taken away.
    fixture.press(Key::DownArrow);
    fixture.press(Key::Backspace);
    assert_eq!(fixture.marked(), fixture.ids()[0]);
}

/// This screen has no pause, so nothing gets lost between two keys that come right after each other.
#[test]
fn a_command_runs_as_soon_as_it_is_typed() {
    let fixture = Fixture::new();
    fixture.type_text(">qui");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["quit"]);
}

/// What can be seen of the list goes by the letters, and the last row may be cut below them.
#[test]
fn every_command_comes_into_view_page_by_page() {
    i_slint_backend_testing::init_no_event_loop();
    for (width, height) in [(720.0, 440.0), (480.0, 260.0), (720.0, 900.0)] {
        let fixture = Fixture::on_this_platform("en");
        fixture.resize(width, height);
        fixture.type_text(">");
        let last = fixture.ids().last().unwrap().clone();
        for (page, end) in [(Key::PageDown, &last), (Key::PageUp, &fixture.ids()[0])] {
            let mut seen = HashSet::new();
            let mut pages = 0;
            loop {
                for row in fixture.built() {
                    let at = area_of(&row);
                    if at.y >= 49.0 && at.y + 22.0 <= height - 33.0 {
                        seen.insert(row.accessible_label().unwrap());
                    }
                }
                if fixture.marked() == *end {
                    break;
                }
                fixture.press(page);
                pages += 1;
                // The marked one is among those in view after every key.
                let marked = area_of(&fixture.selected());
                let end = marked.y + marked.height;
                assert!(marked.y >= 49.0 && end <= height - 33.0, "{marked:?}");
            }
            let rows = &fixture.list.borrow().rows;
            let missed: Vec<_> = rows
                .iter()
                .filter(|row| !seen.contains(&row.spoken))
                .map(|row| row.label)
                .collect();
            assert!(missed.is_empty(), "{height}: {missed:?}");
            // And it is still much quicker than row by row.
            assert!(pages <= rows.row_count() / 2, "{height}: {pages}");
        }
    }
}

#[test]
fn a_change_does_not_move_a_mark_that_nobody_moved() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    assert_eq!(fixture.marked(), "move-to-group");
    // The commands used last stand in another order, for example after a hotkey.
    fixture.list.borrow_mut().recent.reverse();
    fixture.change(applies);
    assert_eq!(fixture.marked(), "move-to-group");
    assert_eq!(fixture.ids()[2], "move-to-group");
    // Typing is for the best one again.
    fixture.type_text("qr");
    assert_eq!(fixture.marked(), "qr-code");
}

#[test]
fn the_list_opens_on_the_first_command_every_time() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    fixture.press(Key::End);
    assert_ne!(fixture.marked(), fixture.ids()[0]);
    fixture.press(Key::Backspace);
    fixture.type_text(">");
    assert_eq!(fixture.marked(), fixture.ids()[0]);
    let first = area_of(&fixture.selected());
    assert!(first.y < 100.0, "{first:?}");
}

#[test]
fn a_screen_reader_is_told_all_of_it() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    let list = ElementQuery::from_root(&fixture.frame)
        .match_accessible_role(AccessibleRole::List)
        .find_first()
        .unwrap();
    assert_eq!(list.accessible_label().unwrap(), "Commands");
    assert_eq!(list.accessible_item_count(), Some(fixture.ids().len()));

    fixture.press(Key::DownArrow);
    fixture.type_text("paste as pl");
    let row = fixture.selected();
    assert_eq!(
        row.accessible_label().unwrap(),
        "Paste as plain text, Shift+Enter"
    );
    assert_eq!(row.accessible_item_index(), Some(0));
    assert_eq!(row.accessible_enabled(), Some(true));
    let text = fixture.row("paste-plain").text;
    assert_eq!(row.accessible_description().unwrap(), text);

    // The focus is in the search field, so this is how the marked row is read out.
    let news = &fixture.by_id("PickList::news")[0];
    assert_eq!(
        news.accessible_live_region(),
        Some(AccessibleLiveness::Polite)
    );
    let said = format!("Paste as plain text, Shift+Enter. {text}");
    assert_eq!(news.accessible_label().unwrap(), said);

    row.invoke_accessible_default_action();
    assert_eq!(fixture.calls(), ["paste-plain"]);
}

#[test]
fn a_setting_says_that_it_is_one() {
    let fixture = Fixture::new();
    fixture.type_text(">keep hist");
    let row = fixture.row("max-age-days");
    assert_eq!(row.note, "setting");
    assert_eq!(row.spoken, "Keep history for, setting");
    let hint = fixture.frame.get_keys().row_data(0).unwrap();
    assert_eq!((&*hint.key, &*hint.action), ("Enter", "open the setting"));
}

#[test]
fn only_the_rows_in_view_are_built() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    assert!(fixture.ids().len() > 100);
    assert!((8..20).contains(&fixture.built().len()));
    fixture.press(Key::End);
    assert!((8..20).contains(&fixture.built().len()));
    let last = area_of(&fixture.selected());
    assert!(last.y > 300.0 && last.y + last.height < 408.0, "{last:?}");
}

#[test]
fn typing_brings_a_scrolled_list_back() {
    let fixture = Fixture::new();
    fixture.type_text(">");
    fixture.send(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(100.0, 200.0),
        delta_x: 0.0,
        delta_y: -900.0,
    });
    let rows = fixture.built();
    assert!(
        rows.iter()
            .all(|row| row.accessible_item_selected() == Some(false))
    );
    // A change by the app leaves the list where the person scrolled it.
    fixture.change(applies);
    assert!(
        fixture
            .built()
            .iter()
            .all(|row| row.accessible_item_selected() == Some(false))
    );
    fixture.type_text("e");
    let first = area_of(&fixture.selected());
    assert!(first.y < 100.0, "{first:?}");
}

#[test]
fn an_empty_list_says_what_to_do() {
    let fixture = Fixture::new();
    fixture.type_text(">xyzzy");
    assert!(fixture.built().is_empty());
    assert_eq!(fixture.beside(), [""]);
    let nothing = fixture.list.borrow().lang.say("commands.nothing", &[]);
    let shown = ElementHandle::find_by_accessible_label(&fixture.frame, &nothing).count();
    // On the screen, and for a screen reader that is told of news.
    assert_eq!(shown, 2);
    fixture.press(Key::Return);
    assert!(fixture.calls().is_empty());
    for _ in 0..5 {
        fixture.press(Key::Backspace);
    }
    assert_eq!(fixture.marked(), "move-to-group");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["move-to-group"]);
}

#[test]
fn everything_finds_room_in_the_smallest_window() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 260.0);
    fixture.type_text(">paste as plain");
    let mut row = fixture.row("paste-plain");
    row.label = [&*row.label; 2].join(" ").into();
    row.text = [&*row.text; 4].join(" ").into();
    row.note = "Ctrl+Shift+Enter".into();
    fixture.list.borrow().rows.set_vec([row.clone()]);
    fixture
        .frame
        .global::<Commands>()
        .invoke_settle(-1, 0, true);
    wait(1);

    // The key gives way to the label in the row, and still stands at the top of the right side.
    assert!(fixture.by_id("Entry::note").is_empty());
    let keys: Vec<_> = ElementHandle::find_by_accessible_label(&fixture.frame, &row.note).collect();
    assert_eq!(keys.len(), 1);
    assert!(area_of(&keys[0]).x > 192.0);
    let label = area_of(&fixture.by_id("Entry::label")[0]);
    assert!(label.x + label.width <= 192.0 - 14.0, "{label:?}");

    let bottom = || {
        let text = ElementHandle::find_by_element_type_name(&fixture.frame, "Paragraph").last();
        let text = area_of(&text.unwrap());
        assert!(text.x + text.width <= 480.0, "{text:?}");
        text.y + text.height
    };
    let end = 260.0 - 33.0;
    let before = bottom();
    assert!(before > end, "{before}");
    fixture.press(Key::F8);
    // One step, or less where the end comes first.
    let after = bottom();
    assert!(
        after == before - 72.0 || (after < before && after <= end),
        "{before} {after}"
    );
    fixture.press(Key::F7);
    assert_eq!(bottom(), before);
    for _ in 0..9 {
        fixture.press(Key::F10);
    }
    assert!(bottom() <= end, "{}", bottom());
}

struct Screen(Rc<MinimalSoftwareWindow>);

impl Platform for Screen {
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

/// Whether the last thing to see in a stretch of a line is the mark for a text that goes on. All of
/// its ink is below the middle of the line, and every letter reaches above it.
fn ends_with_dots(picture: &[Rgb8Pixel], width: usize, area: Area) -> bool {
    let (left, right) = (area.x as usize, (area.x + area.width) as usize);
    let rows = area.y as usize + 2..(area.y + area.height) as usize - 2;
    let paper = picture[rows.start * width + left];
    let inked: Vec<(usize, usize)> = (left..right)
        .flat_map(|x| rows.clone().map(move |y| (x, y)))
        .filter(|(x, y)| picture[y * width + x] != paper)
        .collect();
    let last = inked.iter().map(|(x, _)| *x).max().unwrap();
    let middle = (area.y + area.height / 2.0) as usize;
    // One dot and the gap before it. In some fonts all three are not much wider than a letter.
    let mut end = inked.iter().filter(|(x, _)| x + 4 > last);
    end.all(|(_, y)| *y > middle)
}

#[test]
fn a_label_that_is_too_long_ends_with_a_mark() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    let fixture = Fixture::on_this_platform("en");
    screen.set_size(PhysicalSize::new(720, 440));
    let theme = fixture.frame.global::<Theme>();
    theme.set_wanted(ColorScheme::Light);
    fixture.type_text(">unpin");
    for (label, cut) in [
        ("Pin", false),
        ("Remove all of the empty lines on every copy", true),
    ] {
        let mut row = fixture.list.borrow().rows.row_data(0).unwrap_or_default();
        row.label = label.into();
        row.hits = ModelRc::default();
        fixture.list.borrow().rows.set_vec([row]);
        fixture
            .frame
            .global::<Commands>()
            .invoke_settle(-1, 0, true);
        wait(1);
        let area = area_of(&fixture.by_id("Entry::label")[0]);
        assert_eq!(ends_with_dots(&draw(&screen), 720, area), cut, "{label}");
    }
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

/// PICTURES=<folder> cargo test -p hoardling --test commands_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = std::path::PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();

    type Set<'a> = &'a dyn Fn(&Fixture);
    let hebrew = |fixture: &Fixture| {
        let labels = [
            ("הדבקה כטקסט פשוט", 6..11, "Shift+Enter"),
            ("הדבקת כמה פריטים יחד, כל אחד בשורה משלו", 0..5, ""),
            ("הדבקה ואז Enter", 0..5, ""),
        ];
        let rows = fixture.list.borrow().rows.clone();
        rows.set_vec(labels.map(|(label, mark, note)| PickRow {
            id: label.into(),
            label: label.into(),
            rtl: true,
            hits: hits(label, mark),
            note: note.into(),
            text: "מדביק רק את הטקסט, בלי גופנים, צבעים וקישורים.".into(),
            ..Default::default()
        }));
        let commands = fixture.frame.global::<Commands>();
        commands.invoke_settle(-1, 1, true);
        wait(1);
    };
    let states: [(&str, &str, (u32, u32), Set); 11] = [
        ("open", "en", (720, 440), &|fixture| fixture.type_text(">")),
        ("moved", "en", (720, 440), &|fixture| {
            fixture.type_text(">");
            for _ in 0..11 {
                fixture.press(Key::DownArrow);
            }
        }),
        ("search", "en", (720, 440), &|fixture| {
            fixture.type_text(">pas")
        }),
        ("description", "en", (720, 440), &|fixture| {
            fixture.type_text(">join")
        }),
        ("setting", "en", (720, 440), &|fixture| {
            fixture.type_text(">histo");
            for _ in 0..5 {
                fixture.press(Key::DownArrow);
            }
        }),
        ("cost", "en", (720, 440), &|fixture| {
            fixture.type_text(">edit in");
        }),
        ("end", "en", (720, 440), &|fixture| {
            fixture.type_text(">");
            fixture.press(Key::End);
        }),
        ("nothing", "en", (720, 440), &|fixture| {
            fixture.type_text(">telegram")
        }),
        ("german", "de", (720, 440), &|fixture| {
            fixture.type_text(">einf");
            fixture.press(Key::DownArrow);
        }),
        ("small", "de", (480, 260), &|fixture| {
            fixture.type_text(">einf");
            fixture.press(Key::DownArrow);
        }),
        ("right-to-left", "en", (720, 440), &|fixture| {
            fixture.type_text(">");
            hebrew(fixture);
        }),
    ];
    for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
        for scale in [1, 2] {
            for (name, language, (width, height), set) in states {
                let fixture = Fixture::on_this_platform(language);
                fixture.send(WindowEvent::ScaleFactorChanged {
                    scale_factor: scale as f32,
                });
                screen.set_size(PhysicalSize::new(width * scale, height * scale));
                fixture.frame.global::<Theme>().set_wanted(scheme);
                set(&fixture);
                let file = format!("{name}-{theme}-{scale}00.png");
                save(&screen, folder.join(file));
            }
        }
    }
}

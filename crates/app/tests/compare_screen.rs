// The app is built without an edition of the Slint language, and so is this. Slint warns about that
// with a deprecated constant.
#![allow(deprecated)]

mod clip_screens;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use clip_screens::*;
use hoardling::direction::is_rtl;
use hoardling::edit_view::{Comparison, Row, Rows, comparison, folded_sentence};
use hoardling::lang::Lang;
use hoardling_core::compare::{Change, compare};
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use slint::language::ColorScheme;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, ModelRc, ModelTracker, SharedString, StyledText, VecModel};
use unicode_segmentation::UnicodeSegmentation;

slint::slint! {
    import { Theme } from "../../ui/ui/theme.slint";
    import { Describe, Help } from "../../ui/ui/describe.slint";
    import { Keys } from "../../ui/ui/parts.slint";
    import { ChangeKind, ChangeLine, ChangeRow, Changes } from "../../ui/ui/changes.slint";
    import { Compare, CompareScreen } from "../../ui/ui/compare.slint";
    import { Around, FooterKey, Frame } from "clip_screens/frame.slint";

    export { Around, ChangeKind, ChangeLine, ChangeRow, Compare, Describe, FooterKey, Help, Keys, Theme }

    export component Stage inherits Frame {
        // Only the lines, the way another screen has them.
        in property <bool> alone;
        in property <[ChangeRow]> rows;
        in property <[int]> changes;

        public function open() { screen.open(); }

        screen := CompareScreen { visible: !root.alone; }

        if root.alone: Changes {
            rows: root.rows;
            changes: root.changes;
        }
    }
}

impl Used for Stage {
    fn all(&self, role: AccessibleRole) -> Vec<ElementHandle> {
        all(self, role)
    }
}

const LINES: &str = "Lines of both clips";

const OLD_LETTER: &str = "Dear Mr Lindqvist,\n\nthe van with the shelves comes on Monday 12 January at 9 am. Please keep the loading bay free for about two hours.\n\nThe crew brings its own tools. They need:\n- the key to the north door\n- a trolley\n- a parking permit for one van\n\nThe old shelves stay in the hall until the recycling firm collects them.\n\nIf anything changes, call me on extension 214.\n\nKind regards,\nPriya Raman\n";
const NEW_LETTER: &str = "Dear Mr Lindqvist,\n\nthe van with the shelves comes on Saturday 17 January at 4 pm. Please keep the loading bay free for about three hours.\n\nThe crew brings its own tools. They need:\n- the key to the north door\n- a parking permit for two vans\n\nThe old shelves stay in the hall until the recycling firm collects them.\nThe firm has promised to come before the exams start on 19 January.\n\nIf anything changes, call me on extension 214.\n\nKind regards,\nPriya Raman\n";

const OLD_ARABIC: &str =
    "تصل السيارة يوم الاثنين 12 يناير في الساعة 9 صباحا.\nالرفوف القديمة تبقى في القاعة.\n";
const NEW_ARABIC: &str =
    "تصل السيارة يوم السبت 17 يناير في الساعة 4 مساء.\nالرفوف القديمة تبقى في القاعة.\n";

const OLD_CODE: &str = "use std::collections::HashMap;\n\npub fn count_words(text: &str) -> HashMap<String, usize> {\n    let mut counts = HashMap::new();\n    for word in text.split(' ') {\n        *counts.entry(word.to_string()).or_insert(0) += 1;\n    }\n    counts\n}\n\npub fn most_common(text: &str) -> Vec<(String, usize)> {\n    let mut words: Vec<_> = count_words(text).into_iter().collect();\n    words.sort_by(|a, b| b.1.cmp(&a.1));\n    words\n}\n";
const NEW_CODE: &str = "use std::collections::HashMap;\n\npub fn count_words(text: &str) -> HashMap<String, usize> {\n    let mut counts = HashMap::new();\n    for word in text.split_whitespace() {\n        let word = word.trim_matches(|c: char| !c.is_alphanumeric());\n        if word.is_empty() {\n            continue;\n        }\n        *counts.entry(word.to_lowercase()).or_insert(0) += 1;\n    }\n    counts\n}\n\npub fn most_common(text: &str, limit: usize) -> Vec<(String, usize)> {\n    let mut words: Vec<_> = count_words(text).into_iter().collect();\n    words.sort_by(|a, b| b.1.cmp(&a.1));\n    words.truncate(limit);\n    words\n}\n";

include!("../src/screens/compare_desk.rs");
include!("../src/screens/changes_desk.rs");

struct Fixture {
    stage: Stage,
    lang: &'static str,
    calls: Rc<RefCell<Vec<String>>>,
}

impl Fixture {
    fn new(old: &str, new: &str) -> Fixture {
        i_slint_backend_testing::init_no_event_loop();
        Fixture::on_this_platform(old, new, "en")
    }

    fn on_this_platform(old: &str, new: &str, lang: &'static str) -> Fixture {
        let stage = Stage::new().unwrap();
        let screen = stage.global::<Compare>();
        set_words(&screen, Arc::new(Lang::new(lang, &[])));
        screen.set_left_name("Yesterday, 16:42".into());
        screen.set_right_name("Today, 09:15".into());
        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = calls.clone();
        let around = stage.global::<Around>();
        around.on_left(move || log.borrow_mut().push("left".into()));
        let fixture = Fixture { stage, lang, calls };
        fixture.load(old, new);
        fixture.stage.show().unwrap();
        fixture.stage.send(WindowEvent::WindowActiveChanged(true));
        fixture.stage.invoke_open();
        wait(1);
        fixture
    }

    /// What the feature does with two clips.
    fn load(&self, old: &str, new: &str) {
        let screen = self.stage.global::<Compare>();
        let lang = Arc::new(Lang::new(self.lang, &[]));
        fill(&screen, comparison(Some(old), Some(new)), &lang);
        wait(1);
    }

    /// Only the lines, with no change marked.
    fn show_alone(&self, old: &str, new: &str) {
        let Comparison::Rows(rows) = comparison(Some(old), Some(new)) else {
            panic!("they differ");
        };
        let rows = ChangeRows::new(rows, Arc::new(Lang::new("en", &[])));
        let firsts = VecModel::from(rows.firsts().to_vec());
        self.stage.set_changes(ModelRc::new(firsts));
        self.stage.set_rows(ModelRc::new(rows));
        self.stage.set_alone(true);
        wait(1);
    }

    fn described(&self) -> SharedString {
        self.stage.global::<Describe>().get_subject().help.label
    }

    fn tab_to(&self, label: &str) {
        for _ in 0..4 {
            self.stage.press(Key::Tab);
            if self.described() == label {
                return;
            }
        }
        panic!("no {label}");
    }

    fn rows(&self) -> Vec<ElementHandle> {
        self.stage.all(AccessibleRole::ListItem)
    }

    /// The label of the first row of the present change, which has to be in view.
    fn marked(&self) -> String {
        let rows = self.rows();
        let mut marked = rows
            .iter()
            .filter(|row| row.accessible_item_selected() == Some(true));
        let row = marked.next().expect("the present change is there");
        let list = self.stage.part(AccessibleRole::List, LINES);
        let (top, at) = (list.absolute_position().y, row.absolute_position().y);
        assert!(at >= top, "{at} {top}");
        assert!(at + 20.0 <= top + list.size().height, "{at}");
        row.accessible_label().unwrap().into()
    }
}

/// 10,000 lines each, with a change in every thousand.
fn long_texts() -> (String, String) {
    let paths = ["/api/clips", "/api/login", "/assets/app.css", "/health"];
    let line = |n: usize, time: usize| {
        let path = paths[n * n % 4];
        format!(
            "{:02}:{:02}:{:02} GET {path} {time}ms #{n}\n",
            n / 3_600,
            n / 60 % 60,
            n % 60
        )
    };
    let old = (0..10_000).map(|n| line(n, 3 + n * 37 % 240));
    let slow = |n: usize| if n % 1_000 == 500 { 4_000 } else { 0 };
    let new = (0..10_000).map(|n| line(n, 3 + n * 37 % 240 + slow(n)));
    (old.collect(), new.collect())
}

#[test]
fn the_keys_go_from_change_to_change() {
    let fixture = Fixture::new(OLD_LETTER, NEW_LETTER);
    let stage = &fixture.stage;
    // Nothing else tells a screen reader what the keys lead to.
    let told = |place: &str| {
        let sentence = format!("{place}. {}", fixture.marked());
        assert!(stage.says(&sentence), "{sentence} {:?}", stage.sentences());
    };
    told("Change 1 of 3");
    assert!(
        fixture
            .marked()
            .starts_with("Changed: the van with the shelves")
    );
    let steps = [
        (Key::DownArrow, "Change 2 of 3", "Removed: - a trolley"),
        (
            Key::DownArrow,
            "Change 3 of 3",
            "Added: The firm has promised",
        ),
        (Key::UpArrow, "Change 2 of 3", "Removed: - a trolley"),
    ];
    for (key, place, label) in steps {
        stage.press(key);
        told(place);
        assert!(fixture.marked().starts_with(label), "{}", fixture.marked());
    }
    // The one before the first is the last.
    stage.press(Key::UpArrow);
    stage.press(Key::UpArrow);
    told("Change 3 of 3");
    stage.click_on("Next");
    told("Change 1 of 3");
    stage.click_on("Previous");
    told("Change 3 of 3");

    for label in [LINES, "Previous", "Next", LINES] {
        while fixture.described() != label {
            stage.press(Key::Tab);
        }
    }
    stage.press(Key::Escape);
    stage.press(Key::Escape);
    assert_eq!(fixture.calls.take().last().unwrap(), "left");
}

#[test]
fn a_screen_reader_gets_the_lines_with_what_happened_to_them() {
    let fixture = Fixture::new("a\nport 80\nz\n", "a\nport 8080\nz\nend\n");
    let list = fixture.stage.part(AccessibleRole::List, LINES);
    assert_eq!(list.accessible_item_count(), Some(4));
    let description = list.accessible_description().unwrap();
    assert!(description.contains("Down and Up"), "{description}");
    let rows = fixture.rows();
    let labels: Vec<_> = rows
        .iter()
        .filter_map(|row| row.accessible_label())
        .collect();
    assert_eq!(
        labels,
        ["a", "Changed: port 80. Now: port 8080", "z", "Added: end"]
    );
    let places: Vec<_> = rows.iter().map(|row| row.accessible_item_index()).collect();
    assert_eq!(places, [Some(0), Some(1), Some(2), Some(3)]);
    for label in ["Previous", "Next"] {
        let button = fixture.stage.part(AccessibleRole::Button, label);
        assert!(!button.accessible_description().unwrap().is_empty());
    }
}

#[test]
fn ten_thousand_lines_build_only_what_is_in_view() {
    let (old, new) = long_texts();
    let fixture = Fixture::new(&old, &new);
    let stage = &fixture.stage;
    // Everything that is the same is folded, so a text without folds comes from two that differ.
    let count = |fixture: &Fixture| fixture.rows().len();
    assert!(count(&fixture) < 60, "{}", count(&fixture));
    for turn in 2..=10 {
        stage.press(Key::DownArrow);
        let label = fixture.marked();
        assert!(stage.says(&format!("Change {turn} of 10. {label}")));
        assert!(label.contains(&format!("#{}500", turn - 1)), "{label}");
    }

    let shifted = old.replace("GET", "HEAD");
    fixture.load(&old, &shifted);
    let list = stage.part(AccessibleRole::List, LINES);
    assert_eq!(list.accessible_item_count(), Some(10_000));
    for key in [Key::PageDown, Key::End, Key::PageUp, Key::Home] {
        stage.press(key);
        assert!((5..60).contains(&count(&fixture)), "{}", count(&fixture));
    }
    stage.press(Key::End);
    let last = fixture.rows().last().unwrap().accessible_label().unwrap();
    assert!(last.contains("#9999"), "{last}");
}

#[test]
fn a_sentence_stands_there_when_there_is_nothing_to_show() {
    let fixture = Fixture::new("the same\n", "the same\n");
    let stage = &fixture.stage;
    assert!(stage.says("Both texts are the same."));
    assert!(fixture.rows().is_empty());
    assert!(stage.all(AccessibleRole::Button).is_empty());
    stage.press(Key::Escape);
    assert_eq!(fixture.calls.take(), ["left"]);

    // The comparison was still at work and is done now.
    fixture.load("one\n", "two\n");
    stage.press(Key::DownArrow);
    assert_eq!(fixture.described(), LINES);
    assert_eq!(fixture.marked(), "Changed: one. Now: two");
    fixture.load("", "");
    stage.press(Key::Escape);
    assert_eq!(fixture.calls.take(), ["left"]);
}

#[test]
fn a_description_comes_with_tab_and_not_from_the_pointer() {
    let fixture = Fixture::new(OLD_CODE, NEW_CODE);
    let stage = &fixture.stage;
    let shown = || {
        let describe = stage.global::<Describe>();
        describe.get_shown() && !describe.get_subject().describes_itself
    };
    stage.press(Key::Tab);
    stage.press(Key::Tab);
    stage.press(Key::Tab);
    assert_eq!(fixture.described(), LINES);
    assert!(shown());
    stage.click(300.0, 250.0);
    stage.send(WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(301.0, 251.0),
    });
    wait(600);
    assert_eq!(fixture.described(), LINES);
    assert!(!shown());
}

#[test]
fn long_words_and_lines_stay_in_a_small_window() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::on_this_platform(OLD_LETTER, NEW_LETTER, "de");
    let stage = &fixture.stage;
    let screen = stage.global::<Compare>();
    let long = |help: Help| Help {
        label: format!("{0} {0}", help.label).into(),
        ..help
    };
    screen.set_note(Lang::new("de", &[]).say("edit.rough", &[]).into());
    screen.set_left_name("Montag, 24. November 2026, 16:42, aus Visual Studio Code".into());
    for (width, height) in [(480.0, 260.0), (720.0, 440.0)] {
        for _ in 0..2 {
            stage.resize(width, height);
            wait(1);
            for button in stage.all(AccessibleRole::Button) {
                assert!(is_inside(&button, width, height - 33.0), "{width}");
                assert!(button.size().width > 20.0, "{width}");
            }
            for row in fixture.rows() {
                let (at, size) = (row.absolute_position(), row.size());
                assert!(at.x >= 0.0 && at.x + size.width <= width, "{width}");
            }
            screen.set_previous(long(screen.get_previous()));
            screen.set_next(long(screen.get_next()));
        }
        let say = |key: &str| control(&Lang::new("de", &[]), &format!("compare.{key}"));
        screen.set_previous(say("previous"));
        screen.set_next(say("next"));
    }
}

#[test]
fn another_screen_can_show_only_the_lines() {
    let (old, new) = long_texts();
    let fixture = Fixture::new("", "");
    fixture.show_alone(&old, &new);
    let rows = fixture.rows();
    let labels: Vec<_> = rows
        .iter()
        .filter_map(|row| row.accessible_label())
        .collect();
    assert!(
        labels
            .iter()
            .any(|label| label.starts_with("Changed: 00:08:20")),
        "{labels:?}"
    );
    assert!(
        rows.iter()
            .all(|row| row.accessible_item_selected() == Some(false))
    );
}

/// The colours of what is drawn, which nothing else can tell.
#[test]
fn the_marked_change_is_tinted_and_has_a_ring() {
    let screen = screen();
    let fixture = Fixture::on_this_platform("a\nb\nc\nd\n", "a\nx\nc\nd\ne\nf\n", "en");
    set_size(&screen, 720, 440, 1.0);
    let rows: Vec<_> = fixture
        .rows()
        .iter()
        .map(|row| (row.absolute_position().y, row.size().height))
        .collect();
    assert_eq!(rows.len(), 6);
    let theme = fixture.stage.global::<Theme>();
    let colour = |brush: slint::Brush| {
        let colour = brush.color();
        [colour.red(), colour.green(), colour.blue()]
    };
    let seen = |x: usize, y: f32| {
        let pixel = draw(&screen)[y as usize * 720 + x];
        [pixel.r, pixel.g, pixel.b]
    };
    let accent = colour(theme.get_accent().into());
    let (marked, other) = (
        colour(theme.get_marked().into()),
        colour(theme.get_hover().into()),
    );
    assert_ne!(marked, other);
    // An added line has its colour only at the right.
    let inside = |row: usize| seen(690, rows[row].0 + rows[row].1 - 4.0);
    let ring = |row: usize| {
        let (y, height) = rows[row];
        [
            seen(9, y + height / 2.0),
            seen(707, y + height / 2.0),
            seen(330, y + 1.0),
            seen(330, y + height - 1.0),
        ]
        .map(|pixel| pixel == accent)
    };
    assert_eq!((inside(1), inside(4)), (marked, other));
    assert_ne!(inside(0), other);
    assert_eq!((ring(0), ring(1)), ([false; 4], [true; 4]));

    // The second change has two rows and one ring.
    fixture.stage.press(Key::DownArrow);
    assert_eq!((inside(1), inside(4)), (other, marked));
    assert_eq!(ring(1), [false; 4]);
    assert_eq!(ring(4), [true, true, true, false]);
    assert_eq!(ring(5), [true, true, false, true]);
    fixture.tab_to("Next");
    assert_eq!(ring(4), [false; 4]);
}

#[test]
fn without_a_marked_change_the_ring_is_around_all_lines() {
    let screen = screen();
    let fixture = Fixture::on_this_platform("", "", "en");
    set_size(&screen, 720, 440, 1.0);
    fixture.show_alone("a\nb\nc\n", "x\nb\nc\nd\n");
    let accent = fixture.stage.global::<Theme>().get_accent();
    let has_ring = || {
        let pixel = draw(&screen)[250 * 720 + 9];
        (pixel.r, pixel.g, pixel.b) == (accent.red(), accent.green(), accent.blue())
    };
    assert!(!has_ring());
    fixture.stage.click(300.0, 250.0);
    assert!(has_ring());
    // The change before none is the last one, and the ring goes there.
    fixture.stage.press(Key::UpArrow);
    assert!(!has_ring());
    let selected = |row: &ElementHandle| row.accessible_item_selected() == Some(true);
    let marked: Vec<_> = fixture.rows().iter().map(selected).collect();
    assert_eq!(marked, [false, false, false, true]);
}

/// PICTURES=<folder> cargo test -p hoardling --test compare_screen -- --ignored pictures
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = picture_folder();
    let screen = screen();
    let (old_log, new_log) = long_texts();
    let wide = "SELECT id, title, created_at, app, kind, length FROM clips WHERE kept = 0 AND created_at < 1764547200 AND id NOT IN (SELECT clip_id FROM groups_clips) ORDER BY created_at LIMIT 500;";
    let wide_new = wide
        .replace("LIMIT 500", "LIMIT 5000")
        .replace("title, ", "");
    type Prepare<'a> = &'a dyn Fn(&Stage, &Lang);
    type State<'a> = (
        &'a str,
        &'a str,
        &'a str,
        bool,
        (u32, u32),
        &'static str,
        Prepare<'a>,
    );
    // Longer than what is shown of a line.
    let cut = OLD_LETTER.replace('\n', " ").repeat(2);
    let cut_new = cut.replacen("Monday", "Saturday afternoon,", 1);
    let states: [State; 14] = [
        (
            "prose",
            OLD_LETTER,
            NEW_LETTER,
            false,
            (720, 440),
            "en",
            &|_, _| {},
        ),
        (
            "code",
            OLD_CODE,
            NEW_CODE,
            true,
            (720, 440),
            "en",
            &|stage, _| {
                stage.press(Key::DownArrow);
            },
        ),
        (
            "long-text",
            &old_log,
            &new_log,
            true,
            (720, 440),
            "en",
            &|stage, _| {
                for _ in 0..4 {
                    stage.press(Key::DownArrow);
                }
            },
        ),
        (
            "long-lines",
            wide,
            &wide_new,
            true,
            (720, 440),
            "en",
            &|_, _| {},
        ),
        (
            "cut-lines",
            &cut,
            &cut_new,
            false,
            (720, 440),
            "en",
            &|_, _| {},
        ),
        (
            "invisible-letters",
            "port 80\nAda\nThe family \u{1F469}\u{200D}\u{1F469}\u{200D}\u{1F467} comes at 4\n",
            "port\u{200b} 80\nAda\u{feff}\nThe family \u{1F469}\u{200D}\u{1F469}\u{200D}\u{1F467} comes at 5\n",
            false,
            (720, 440),
            "en",
            &|_, _| {},
        ),
        (
            "description",
            OLD_CODE,
            NEW_CODE,
            true,
            (720, 440),
            "en",
            &|stage, _| {
                for _ in 0..3 {
                    stage.press(Key::Tab);
                }
            },
        ),
        (
            "rough",
            OLD_LETTER,
            NEW_LETTER,
            false,
            (720, 440),
            "en",
            &|stage, lang| {
                let note = lang.say("edit.rough", &[]);
                stage.global::<Compare>().set_note(note.into());
            },
        ),
        (
            "right-to-left",
            OLD_ARABIC,
            NEW_ARABIC,
            false,
            (720, 440),
            "en",
            &|_, _| {},
        ),
        (
            "same",
            OLD_LETTER,
            OLD_LETTER,
            false,
            (720, 440),
            "en",
            &|_, _| {},
        ),
        (
            "small",
            OLD_LETTER,
            NEW_LETTER,
            false,
            (480, 260),
            "de",
            &|_, _| {},
        ),
        (
            "narrow",
            OLD_LETTER,
            NEW_LETTER,
            false,
            (560, 440),
            "en",
            &|_, _| {},
        ),
        (
            "only-lines",
            OLD_LETTER,
            NEW_LETTER,
            false,
            (720, 440),
            "en",
            &|stage, _| {
                let compare = stage.global::<Compare>();
                stage.set_changes(compare.get_changes());
                stage.set_rows(compare.get_rows());
                stage.set_alone(true);
            },
        ),
        (
            "only-lines-with-focus",
            OLD_LETTER,
            NEW_LETTER,
            false,
            (720, 440),
            "en",
            &|stage, _| {
                let compare = stage.global::<Compare>();
                stage.set_changes(compare.get_changes());
                stage.set_rows(compare.get_rows());
                stage.set_alone(true);
                wait(1);
                stage.press(Key::Tab);
                stage.press(Key::Tab);
                stage.press(Key::Tab);
            },
        ),
    ];
    // The sentences that are not written on a control, once more in German.
    let twice = ["long-text", "rough", "same"];
    let pictures = states.into_iter().flat_map(|state| {
        let also = (twice.contains(&state.0)).then_some((state, "de", "-de"));
        [(state, state.5, "")].into_iter().chain(also)
    });
    for ((name, old, new, code, (width, height), _, prepare), lang, ending) in pictures {
        for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
            for scale in [1.0, 2.0] {
                let fixture = Fixture::on_this_platform(old, new, lang);
                let stage = &fixture.stage;
                stage.global::<Theme>().set_wanted(scheme);
                stage.global::<Compare>().set_code(code);
                let around = stage.global::<Around>();
                around.set_name("Search".into());
                let footer = [
                    ("Down", "next change"),
                    ("Up", "previous change"),
                    ("Esc", "back"),
                ];
                let footer = footer.map(|(key, action)| FooterKey {
                    key: key.into(),
                    action: action.into(),
                });
                around.set_footer(ModelRc::new(VecModel::from(footer.to_vec())));
                set_size(&screen, width, height, scale);
                prepare(stage, &Lang::new(lang, &[]));
                wait(1);
                draw(&screen);
                let file = format!("{name}{ending}-{theme}-{}.png", (scale * 100.0) as u32);
                save(&screen, &folder.join(file));
            }
        }
    }
}

/// Every sign of Markdown and HTML must come through as it is.
#[test]
fn a_line_of_code_is_shown_as_it_is() {
    let lines = [
        "    if a < b && *c == '_' { print(\"<u>#1</u> ~~x~~ \\n\") } ",
        "# not a heading",
        "1. not a list",
        "- [ ] https://example.org/a_b_c?d=e&f=g <mail@example.org> &amp;",
        "```",
        "| a | b |",
    ];
    for line in lines {
        let shown = format!("{:?}", styled(&[(line, false)], (false, false)));
        let words: Vec<_> = line.split_whitespace().collect();
        for word in words.iter().filter(|word| word.is_ascii()) {
            let quoted = format!("{word:?}");
            assert!(
                shown.contains(quoted.trim_matches('"')),
                "{word} in {shown}"
            );
        }
    }
    let signs = StyledText::from_markdown(&("\u{a0}".repeat(8) + "x\u{fffd}")).unwrap();
    assert_eq!(styled(&[("\t\tx\u{7}", false)], (false, false)), signs);
}

#[test]
fn letters_that_nobody_can_see_are_shown() {
    for (line, shown) in [
        ("port\u{200b} 80\u{feff}", "port\u{fffd} 80\u{fffd}"),
        (
            "a\u{200d}b\u{202e}c \u{200c}",
            "a\u{fffd}b\u{fffd}c \u{fffd}",
        ),
        ("key\u{e0061}\u{e0062}", "key\u{fffd}\u{fffd}"),
        // These are needed where they stand.
        ("👩\u{200d}👧", "👩\u{200d}👧"),
        (
            "🏴\u{e0065}\u{e006e}\u{e007f}",
            "🏴\u{e0065}\u{e006e}\u{e007f}",
        ),
        ("می\u{200c}خواهم", "می\u{200c}خواهم"),
    ] {
        let expected = StyledText::from_markdown(shown).unwrap();
        assert_eq!(styled(&[(line, false)], (false, false)), expected);
    }
}

#[test]
fn only_the_words_that_differ_are_marked() {
    let (old, new) = words("  the van comes at 4 pm", "  the van comes at 5 pm!");
    assert_eq!(
        old,
        [("  the van comes at ", false), ("4", true), (" pm", false)]
    );
    assert_eq!(
        new,
        [
            ("  the van comes at ", false),
            ("5", true),
            (" pm", false),
            ("!", true)
        ]
    );
    let (old, new) = words("Kind regards,", "See you on Friday at the library");
    assert!(old.iter().chain(&new).all(|(_, changed)| !changed));
}

fn compared(old: &str, new: &str) -> ChangeRows {
    let Comparison::Rows(rows) = comparison(Some(old), Some(new)) else {
        panic!("they differ");
    };
    ChangeRows::new(rows, Arc::new(Lang::new("en", &[])))
}

#[test]
fn a_removed_line_stands_beside_the_one_that_took_its_place() {
    let rows = compared("a\nb\nc\nd\n", "a\nx\nc\nd\ne\n");
    let kinds: Vec<_> = rows.iter().map(|row| (row.kind, row.change)).collect();
    use ChangeKind::*;
    assert_eq!(
        kinds,
        [(Same, -1), (Changed, 0), (Same, -1), (Same, -1), (Added, 1)]
    );
    assert_eq!(rows.firsts(), [1, 4]);
    let row = rows.row_data(1).unwrap();
    assert_eq!((&*row.left.number, &*row.right.number), ("2", "2"));
    assert_eq!(row.spoken, "Changed: b. Now: x");
}

#[test]
fn a_changed_line_finds_its_old_one_past_a_removed_one() {
    let old = "- a trolley\n- a permit for one van\n- tea\n";
    let new = "- a permit for two vans\n- tea\n- milk\n";
    let rows = compared(old, new);
    let spoken: Vec<_> = rows.iter().map(|row| row.spoken).collect();
    assert_eq!(
        spoken,
        [
            "Removed: - a trolley",
            "Changed: - a permit for one van. Now: - a permit for two vans",
            "- tea",
            "Added: - milk"
        ]
    );
}

/// The numbers and the marks as the window gets them.
#[test]
fn a_row_has_its_numbers_and_its_marks() {
    let old = "a\nold line\nb\nport 80 is open\n\u{5d0} \u{5d1}\nz\n";
    let new = "a\nb\nport 8080 is open\n\u{5d0} \u{5d1}\nz\nnew line\n";
    let rows = compared(old, new);
    let numbers: Vec<_> = rows
        .iter()
        .map(|row| [row.left.number, row.right.number].map(String::from))
        .collect();
    let expected = [
        ["1", "1"],
        ["2", ""],
        ["3", "2"],
        ["4", "3"],
        ["5", "4"],
        ["6", "5"],
        ["", "6"],
    ];
    assert_eq!(numbers, expected);

    let marked = |text| StyledText::from_markdown(text).unwrap();
    let row = rows.row_data(3).unwrap();
    assert_eq!(row.kind, ChangeKind::Changed);
    assert_eq!(row.left.text, marked("port <u>80</u> is open"));
    assert_eq!(row.right.text, marked("port <u>8080</u> is open"));
    let rtl: Vec<_> = rows
        .iter()
        .map(|row| (row.left.rtl, row.right.rtl))
        .collect();
    assert_eq!(rtl[4], (true, true));
    assert_eq!(rtl.iter().filter(|rtl| rtl.0 || rtl.1).count(), 1);
}

#[test]
fn two_long_lines_show_where_they_differ() {
    let long = "word ".repeat(400);
    let rows = compared(&format!("short\n{long}old"), &format!("{long}new"));
    let kinds: Vec<_> = rows.iter().map(|row| row.kind).collect();
    assert_eq!(kinds, [ChangeKind::Removed, ChangeKind::Changed]);
    let row = rows.row_data(1).unwrap();
    let shown = "word ".repeat(16);
    for (line, word) in [(row.left, "old"), (row.right, "new")] {
        let text = format!("\u{2026}{shown}<u>{word}</u>");
        assert_eq!(line.text, StyledText::from_markdown(&text).unwrap());
    }
    assert_eq!(
        row.spoken,
        format!("Changed: {shown}old, shortened. Now: {shown}new, shortened")
    );
    // At the end as well, and in a line that stands alone.
    let rows = compared("a", &format!("a\n{long}"));
    let row = rows.row_data(1).unwrap();
    assert!(format!("{:?}", row.right.text).contains("word \u{2026}"));
    assert!(row.spoken.ends_with(", shortened"), "{}", row.spoken);
}

#[test]
fn where_two_long_lines_are_cut_is_no_change() {
    let old: String = (0..400).map(|n| format!("w{n} ")).collect();
    let shown = |line: &str, changed: &str| {
        let marked = line[..500].replacen(changed, &format!("<u>{changed}</u>"), 1);
        StyledText::from_markdown(&(marked + "\u{2026}")).unwrap()
    };
    let longer = old.replacen("w3", "something_longer", 1);
    // Only the end differs, and that is the change.
    let end = old.replacen("w119", "last", 1);
    for (new, was, is) in [(&longer, "w3", "something_longer"), (&end, "w119", "last")] {
        let row = compared(&old, new).row_data(0).unwrap();
        assert_eq!(row.left.text, shown(&old, was));
        assert_eq!(row.right.text, shown(new, is));
    }
    let shorter = old.replacen("w3 ", "", 1);
    let row = compared(&old, &shorter).row_data(0).unwrap();
    assert_eq!(row.left.text, shown(&old, "w3 "));
    let unmarked = format!("{}\u{2026}", &shorter[..500]);
    assert_eq!(
        row.right.text,
        StyledText::from_markdown(&unmarked).unwrap()
    );
}

/// cargo test --release -p hoardling --test compare_screen -- --ignored --nocapture timing
#[test]
#[ignore = "measures, and proves nothing in a debug build"]
fn timing() {
    let screen = screen();
    set_size(&screen, 720, 440, 1.0);
    let (old, new) = long_texts();
    let all_changed = old.replace("GET", "HEAD");
    for (name, new) in [("10 lines changed", &new), ("all changed", &all_changed)] {
        let fixture = Fixture::on_this_platform("a\n", "b\n", "en");
        draw(&screen);
        let start = std::time::Instant::now();
        let compared = comparison(Some(&old), Some(new));
        println!("{name}: compared in {:.1?}", start.elapsed());
        drop(compared);
        let start = std::time::Instant::now();
        fixture.load(&old, new);
        draw(&screen);
        println!("  compared and drawn in {:.1?}", start.elapsed());
        for key in [Key::DownArrow, Key::PageDown] {
            let start = std::time::Instant::now();
            for _ in 0..9 {
                fixture.stage.press(key);
                draw(&screen);
            }
            println!("  {key:?}: mean {:.1?}", start.elapsed() / 9);
        }
    }
}

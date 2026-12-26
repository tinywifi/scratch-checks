// As in parts.rs: the app is built without an edition of the Slint language.
#![allow(deprecated)]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use hoardling::help::{self, Cost};
use hoardling::lang::Lang;
use hoardling::transfer_view::{self, BackupFile, Failure, Form, Import, Source};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time};
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, Model, ModelRc, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedString, VecModel,
};

slint::slint! {
    import { Theme } from "../../ui/ui/theme.slint";
    import { Describe, Descriptions, Help } from "../../ui/ui/describe.slint";
    import { BackupLine, Transfer, TransferAction, TransferPage, TransferScreen } from "../../ui/ui/transfer.slint";

    export { BackupLine, Describe, Help, Theme, Transfer, TransferAction, TransferPage }

    // The frame as far as this screen needs it.
    export component Sheet inherits Window {
        callback closed();

        public function open() {
            screen.open();
        }

        preferred-width: 720px;
        preferred-height: 360px;
        default-font-size: Theme.body;
        forward-focus: frame;
        background: Theme.surface;

        Descriptions {
            frame := FocusScope {
                focus-on-click: false;
                focus-on-tab-navigation: false;
                key-pressed(event) => {
                    if event.text == Key.Escape {
                        if !Transfer.escape() {
                            root.closed();
                        }
                        return accept;
                    }
                    return reject;
                }

                screen := TransferScreen { }
            }
        }
    }
}

// What the feature task can copy.

fn help_of(lang: &Lang, id: &str) -> Help {
    let entry = help::entry(id).unwrap();
    // A cost that nobody measured is not shown.
    let cost = match entry.cost {
        Cost::Measured(text) => text.to_string(),
        _ => String::new(),
    };
    Help {
        label: lang.label(entry).into(),
        description: lang.text(entry).into(),
        cost: cost.into(),
    }
}

/// `label` and `about` are keys under `transfer.screen`, `about` may be empty.
fn words(lang: &Lang, label: &str, about: &str) -> Help {
    let say = |key: &str| lang.say(&format!("transfer.screen.{key}"), &[]);
    Help {
        label: say(label).into(),
        description: if about.is_empty() {
            SharedString::new()
        } else {
            say(about).into()
        },
        cost: SharedString::new(),
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn strings(items: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    model(items.into_iter().map(SharedString::from).collect())
}

/// Nothing gives the offset of the computer yet. This is the stand-in: one hour east of Greenwich.
fn when(lang: &Lang, made: SystemTime) -> SharedString {
    let since = made.duration_since(SystemTime::UNIX_EPOCH).unwrap();
    lang.moment(since.as_millis() as i64, 60).into()
}

/// The short form of the reason that `restore_list` gives, if it proposes one.
fn hint(lang: &Lang, reason: &str) -> String {
    let key = reason.rsplit('.').next().unwrap();
    lang.say(&format!("transfer.screen.hint-{key}"), &[])
}

/// The rows of `restore_list`, the place of the proposed one and what stands above the list.
/// `encrypted` says whether a key file lies beside a backup, in place of `BackupFile::encrypted`.
fn backups(
    lang: &Lang,
    files: Vec<BackupFile>,
    now: SystemTime,
    encrypted: impl Fn(&Path) -> bool,
    history_encrypted: bool,
) -> (Vec<BackupLine>, i32, String) {
    let restore = transfer_view::restore_list(lang, files, now);
    let proposed = restore.proposed;
    let mut lines: Vec<BackupLine> = restore
        .rows
        .iter()
        .enumerate()
        .map(|(at, row)| {
            let locked = encrypted(&row.file.path);
            let size = || format!("{} \u{b7} {}", row.clips, row.size);
            let (note, opens) = match row.file.clips {
                // Made with an earlier password, or it would have opened.
                None if locked => (lang.say("transfer.screen.needs-password", &[]), true),
                None => (row.clips.clone(), false),
                Some(_) if history_encrypted && !locked => {
                    (lang.say("transfer.screen.not-encrypted", &[]), false)
                }
                Some(_) => (size(), true),
            };
            let why = proposed == Some(at) && opens;
            BackupLine {
                id: row.file.path.to_string_lossy().as_ref().into(),
                age: row.age.as_str().into(),
                when: when(lang, row.file.made),
                file: SharedString::new(),
                hint: if why {
                    hint(lang, restore.reason).into()
                } else {
                    SharedString::new()
                },
                reason: if why {
                    restore.why.as_str().into()
                } else {
                    SharedString::new()
                },
                note: note.into(),
                opens,
                encrypted: locked,
            }
        })
        .collect();
    // Two of the same minute are told apart by their files.
    let whens: Vec<SharedString> = lines.iter().map(|line| line.when.clone()).collect();
    for (line, row) in lines.iter_mut().zip(&restore.rows) {
        if whens.iter().filter(|&when| *when == line.when).count() > 1 {
            let name = row.file.path.file_name().unwrap_or_default();
            line.file = name.to_string_lossy().as_ref().into();
        }
    }
    // The reason of the proposed row stands on that row. That none opens is not true if one can be
    // chosen. A sentence that follows the reason stays.
    let said = lang.say(restore.reason, &[]);
    let none = restore.reason.ends_with("none-opens") && lines.iter().any(|line| line.opens);
    let why = match restore.why.strip_prefix(&said) {
        Some(rest) if proposed.is_some() || none => rest.trim().to_string(),
        _ => restore.why,
    };
    // One that cannot be restored is not marked for the person.
    let first = || lines.iter().position(|line: &BackupLine| line.opens);
    let proposed = proposed.filter(|&at| lines[at].opens).or_else(first);
    (lines, proposed.map_or(-1, |at| at as i32), why)
}

/// What the app answers to `backup-place`.
fn place(lines: &Rc<VecModel<BackupLine>>) -> impl Fn(SharedString) -> i32 + 'static {
    let lines = lines.clone();
    move |id| {
        let at = lines.iter().position(|line| line.id == id);
        at.map_or(-1, |at| at as i32)
    }
}

fn texts(sheet: &Sheet, lang: &Lang) {
    let data = sheet.global::<Transfer>();
    let say = |key: &str| SharedString::from(lang.say(key, &[]));
    data.set_import_ditto_help(help_of(lang, "import-ditto"));
    data.set_import_file_help(help_of(lang, "import-file"));
    data.set_export_file_help(help_of(lang, "export-file"));
    data.set_export_text_help(help_of(lang, "export-text"));
    data.set_backup_now_help(help_of(lang, "backup-now"));
    data.set_restore_help(help_of(lang, "restore-backup"));
    data.set_regular_help(help_of(lang, "scheduled-backup"));
    data.set_regular_state(say("choice.every.week"));
    data.set_import_section(say("transfer.screen.section-import"));
    data.set_export_section(say("transfer.screen.section-export"));
    data.set_backup_section(say("transfer.screen.section-backups"));
    data.set_last_short(
        lang.say(
            "transfer.screen.last-short",
            &[("age", &lang.count("transfer.age.hours", 3, &[]))],
        )
        .into(),
    );
    data.set_cancel_help(words(lang, "cancel", ""));
    data.set_back_help(words(lang, "back", ""));
    data.set_what_help(words(lang, "what", "what-about"));
    data.set_form_help(words(lang, "form", "form-about"));
    data.set_forms(strings(
        [Form::Hoard, Form::Text, Form::Csv].map(|form| form.label(lang)),
    ));
    data.set_write_help(words(lang, "write", ""));
    data.set_backups_help(words(lang, "backups", "backups-about"));
    data.set_other_file_help(words(lang, "other-file", ""));
    data.set_choose_help(words(lang, "choose", ""));
    data.set_password_help(words(lang, "password", "password-about"));
    data.set_restore_now_help(words(lang, "restore", ""));
    data.set_every_help(Help {
        label: say("transfer.screen.every"),
        ..help_of(lang, "scheduled-backup")
    });
    data.set_everys(strings(
        ["off", "day", "week"].map(|every| lang.say(&format!("choice.every.{every}"), &[])),
    ));
    data.set_folder_help(words(lang, "folder", "folder-about"));
    data.set_keep_help(words(lang, "keep", "keep-about"));
    data.set_keep_limits(say("transfer.screen.keep-limits"));
}

fn files(now: SystemTime) -> Vec<BackupFile> {
    let file = |hours: u64, clips: Option<u64>, size: u64| BackupFile {
        path: PathBuf::from(format!("D:/Backups/hoardling-{hours}.db")),
        made: now - Duration::from_secs(hours * 3600),
        size,
        clips,
        foreign: false,
        encrypted: false,
    };
    vec![
        file(3, Some(2_140), 14_900_000),
        file(27, Some(2_098), 14_600_000),
        file(75, None, 1_024),
        file(195, Some(1_870), 12_100_000),
    ]
}

struct Fixture {
    sheet: Sheet,
    lang: Lang,
    lines: Rc<VecModel<BackupLine>>,
    calls: Rc<RefCell<Vec<String>>>,
}

impl Fixture {
    fn new() -> Self {
        i_slint_backend_testing::init_no_event_loop();
        Self::on_this_platform("en")
    }

    fn on_this_platform(code: &str) -> Self {
        let lang = Lang::new(code, &[]);
        let sheet = Sheet::new().unwrap();
        texts(&sheet, &lang);
        let data = sheet.global::<Transfer>();
        let now = SystemTime::now();
        let (lines, proposed, why) = backups(&lang, files(now), now, |_| false, false);
        let lines = Rc::new(VecModel::from(lines));
        data.set_backups(lines.clone().into());
        data.on_backup_place(place(&lines));
        data.set_proposed(proposed);
        data.set_why(why.into());

        let calls = Rc::new(RefCell::new(Vec::<String>::new()));
        macro_rules! log {
            ($on:ident, || $what:expr) => {{
                let log = calls.clone();
                data.$on(move || log.borrow_mut().push($what.into()));
            }};
            ($on:ident, |$($arg:ident),+| $what:expr) => {{
                let log = calls.clone();
                data.$on(move |$($arg),+| log.borrow_mut().push($what.into()));
            }};
        }
        log!(on_open, |action| format!("open {action:?}"));
        log!(on_yes, || "yes");
        log!(on_no, || "no");
        log!(on_other, |on| format!("other {on}"));
        log!(on_cancel, || "cancel");
        log!(on_back, || "back");
        log!(on_set_what, |index| format!("what {index}"));
        log!(on_set_form, |index| format!("form {index}"));
        log!(on_write, || "write");
        log!(on_other_file, || "other-file");
        log!(on_ask_restore, |id| format!("ask {id}"));
        log!(on_restore, |id, password| format!(
            "restore {id} [{password}]"
        ));
        log!(on_set_every, |index| format!("every {index}"));
        log!(on_choose_folder, || "folder");
        log!(on_set_keep, |keep| format!("keep {keep}"));
        let log = calls.clone();
        sheet.on_closed(move || log.borrow_mut().push("closed".into()));

        sheet.show().unwrap();
        send(&sheet, WindowEvent::WindowActiveChanged(true));
        Self {
            sheet,
            lang,
            lines,
            calls,
        }
    }

    fn show(&self, page: TransferPage) {
        self.sheet.global::<Transfer>().set_page(page);
        wait(1);
        self.sheet.invoke_open();
        wait(5);
        wait(5);
        // Until the page can be answered.
        wait(600);
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        send(&self.sheet, WindowEvent::KeyPressed { text: text.clone() });
        send(&self.sheet, WindowEvent::KeyReleased { text });
        // What a button does, it does a moment later.
        wait(5);
    }

    fn all(&self, role: AccessibleRole) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.sheet)
            .match_accessible_role(role)
            .find_all()
    }

    fn reads(&self, start: &str) -> bool {
        self.all(AccessibleRole::Text)
            .iter()
            .filter_map(|text| text.accessible_label())
            .any(|text| text.starts_with(start))
    }

    fn focused(&self) -> String {
        let subject = self.sheet.global::<Describe>().get_subject();
        subject.help.label.into()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.take()
    }

    fn id(&self, at: usize) -> String {
        self.lines.row_data(at).unwrap().id.into()
    }
}

fn wait(millis: u64) {
    mock_elapsed_time(Duration::from_millis(millis));
}

fn send(window: &impl ComponentHandle, event: WindowEvent) {
    window.window().dispatch_event(event);
    wait(1);
}

#[test]
fn the_start_leads_to_everything_with_the_keyboard() {
    let fixture = Fixture::new();
    fixture.show(TransferPage::Home);
    assert_eq!(fixture.focused(), "Import from Ditto");
    for _ in 0..7 {
        fixture.press(Key::Return);
        fixture.press(Key::Tab);
    }
    let all = [
        "ImportDitto",
        "ImportFile",
        "ExportFile",
        "ExportText",
        "BackupNow",
        "Restore",
        "Regular",
    ];
    assert_eq!(fixture.calls(), all.map(|name| format!("open {name}")));
    // The first Esc hides the box that came with Tab.
    fixture.press(Key::Escape);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["closed"]);
}

fn ask(fixture: &Fixture, source: Source, clips: Option<u64>) {
    let data = fixture.sheet.global::<Transfer>();
    let step = Import::Ask {
        source,
        clips,
        other_computers: false,
    };
    data.set_lines(strings(step.lines(&fixture.lang)));
    data.set_yes_help(words(&fixture.lang, "import", ""));
    data.set_no_help(words(&fixture.lang, "cancel", ""));
    data.set_other_help(Help {
        label: fixture.lang.say("transfer.other-computers", &[]).into(),
        ..Default::default()
    });
    data.set_other_warning(
        fixture
            .lang
            .say("transfer.other-computers-warning", &[])
            .into(),
    );
}

#[test]
fn an_import_says_what_comes_and_does_not_begin_by_itself() {
    let fixture = Fixture::new();
    ask(&fixture, Source::Ditto, Some(3_412));
    fixture.show(TransferPage::Ask);
    assert!(fixture.reads("3412 clips were found.") || fixture.reads("3,412 clips were found."));
    assert!(fixture.reads("The clips, groups and dates are copied"));
    assert!(fixture.reads("Opening or pasting one connects"));
    assert_eq!(fixture.focused(), "Cancel");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["no"]);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["yes"]);
    fixture.press(Key::Backtab);
    fixture.press(Key::Backtab);
    fixture.press(" ");
    assert_eq!(fixture.calls(), ["other true"]);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["no"]);
}

fn running(fixture: &Fixture) {
    let data = fixture.sheet.global::<Transfer>();
    let step = Import::Running {
        done: 1_200,
        total: Some(3_412),
        stopping: false,
    };
    data.set_lines(strings(step.lines(&fixture.lang)));
    data.set_progress(1_200.0 / 3_412.0);
}

#[test]
fn running_work_shows_how_far_it_is_and_can_be_cancelled() {
    let fixture = Fixture::new();
    running(&fixture);
    fixture.show(TransferPage::Running);
    let bar = &fixture.all(AccessibleRole::ProgressIndicator)[0];
    assert_eq!(bar.accessible_value().unwrap(), "35");
    assert!(fixture.reads("1,200 of 3,412"));
    assert_eq!(fixture.focused(), "Cancel");
    fixture.press(Key::Return);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["cancel", "cancel"]);
    fixture.sheet.global::<Transfer>().set_stopping(true);
    wait(5);
    let cancel = &fixture.all(AccessibleRole::Button)[0];
    assert_eq!(cancel.accessible_enabled(), Some(false));
}

fn done() -> Import {
    Import::Done {
        added: 3_180,
        merged: 214,
        skipped: vec![
            "it is too large",
            "it is too large",
            "it lists files on another computer",
        ],
    }
}

#[test]
fn the_end_of_an_import_counts_with_the_reasons_grouped() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Transfer>();
    data.set_lines(strings(done().lines(&fixture.lang)));
    data.set_back_help(words(&fixture.lang, "done", ""));
    fixture.show(TransferPage::Message);
    assert!(fixture.reads("Added "));
    assert!(fixture.reads("Skipped 3 clips or parts of clips: too large: 2"));
    assert_eq!(fixture.focused(), "Done");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["back"]);
}

fn export(fixture: &Fixture, form: Form) {
    let data = fixture.sheet.global::<Transfer>();
    let choices = transfer_view::export_choices(&fixture.lang, 3, 2_140);
    data.set_whats(strings(choices.into_iter().map(|(_, words)| words)));
    data.set_form(match form {
        Form::Hoard => 0,
        Form::Text => 1,
        Form::Csv => 2,
    });
    data.set_lines(strings(transfer_view::export_notes(&fixture.lang, form, 3)));
}

#[test]
fn an_export_says_who_can_read_it() {
    let fixture = Fixture::new();
    export(&fixture, Form::Hoard);
    fixture.show(TransferPage::Export);
    assert!(fixture.reads("The export is not encrypted. Anyone who can open it"));
    assert_eq!(fixture.focused(), "What");
    fixture.press(Key::RightArrow);
    fixture.press(Key::Tab);
    fixture.press(Key::RightArrow);
    fixture.press(Key::Tab);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["what 1", "form 1", "write"]);
}

#[test]
fn a_backup_is_chosen_by_its_path_and_a_broken_one_cannot_be() {
    let fixture = Fixture::new();
    fixture.show(TransferPage::Restore);
    assert_eq!(fixture.focused(), "Backups");
    let rows = fixture.all(AccessibleRole::ListItem);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[2].accessible_enabled(), Some(false));
    let description = rows[0].accessible_description().unwrap();
    assert!(description.contains("newest"), "{description}");
    assert!(description.ends_with(&fixture.id(0)), "{description}");
    let description = rows[2].accessible_description().unwrap();
    assert!(description.contains("cannot be opened"), "{description}");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("ask {}", fixture.id(0))]);
    fixture.press(Key::DownArrow);
    fixture.press(Key::DownArrow);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());

    // A newer one arrives while the list is open. The mark stays on its backup.
    fixture.press(Key::UpArrow);
    let marked = fixture.id(1);
    let mut newer = fixture.lines.row_data(0).unwrap();
    newer.id = "D:/Backups/newer.db".into();
    fixture.lines.insert(0, newer);
    wait(5);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("ask {marked}")]);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["back"]);
}

#[test]
fn only_the_backups_in_view_are_built_and_the_marked_one_stays_in_view() {
    let fixture = Fixture::new();
    let first = fixture.lines.row_data(0).unwrap();
    for n in 0..200 {
        let mut line = first.clone();
        line.id = format!("D:/Backups/{n}.db").into();
        fixture.lines.push(line);
    }
    fixture.sheet.global::<Transfer>().set_proposed(150);
    fixture.show(TransferPage::Restore);
    let rows = fixture.all(AccessibleRole::ListItem);
    assert!(rows.len() < 20, "{}", rows.len());
    assert!(
        rows.iter()
            .any(|row| row.accessible_item_selected() == Some(true))
    );
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("ask {}", fixture.id(150))]);
}

#[test]
fn restoring_is_asked_and_never_the_default() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Transfer>();
    // A file that was chosen is not the marked backup.
    data.set_marked("D:/Backups/a.db".into());
    data.set_asked("E:/chosen.db".into());
    fixture.show(TransferPage::Confirm);
    assert_eq!(fixture.focused(), "Cancel");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["back"]);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["restore E:/chosen.db []"]);
}

#[test]
fn an_encrypted_backup_asks_for_the_password_and_never_reads_it_out() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Transfer>();
    data.set_asked("D:/Backups/a.db".into());
    data.set_password_needed(true);
    fixture.show(TransferPage::Confirm);
    assert_eq!(fixture.focused(), "Password from that time");
    for letter in "horse".chars() {
        fixture.press(letter);
    }
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    let field = &fixture.all(AccessibleRole::TextInput)[0];
    assert_eq!(field.accessible_value().unwrap_or_default(), "");
    fixture.press(Key::Tab);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["restore D:/Backups/a.db [horse]"]);
    // The field is empty now, so nothing is sent and the field gets the focus.
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    assert_eq!(fixture.focused(), "Password from that time");

    // While it runs, nothing on the page does anything, Esc neither.
    data.set_restoring(true);
    for _ in 0..2 {
        fixture.press(Key::Tab);
        fixture.press(Key::Return);
    }
    fixture.press(Key::Escape);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    data.set_password_wrong("That is not the password.".into());
    data.set_restoring(false);
    wait(5);
    assert_eq!(fixture.focused(), "Password from that time");
}

#[test]
fn restore_is_locked_for_a_backup_that_cannot_be_and_the_mark_stays() {
    let fixture = Fixture::new();
    fixture.show(TransferPage::Restore);
    let button = |name: &str| {
        fixture
            .all(AccessibleRole::Button)
            .into_iter()
            .find(|button| button.accessible_label().is_some_and(|label| label == name))
            .unwrap()
    };
    fixture.press(Key::DownArrow);
    fixture.press(Key::DownArrow);
    assert_eq!(button("Restore\u{2026}").accessible_enabled(), Some(false));
    fixture.press(Key::UpArrow);
    // A held Enter asks nothing.
    let text: SharedString = Key::Return.into();
    send(&fixture.sheet, WindowEvent::KeyPressRepeated { text });
    wait(5);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("ask {}", fixture.id(1))]);
    // After "Cancel" the mark is where it was, and not on the proposed one.
    fixture.show(TransferPage::Confirm);
    fixture.show(TransferPage::Restore);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("ask {}", fixture.id(1))]);
}

#[test]
fn a_late_list_marks_the_proposed_backup_wherever_it_was_scrolled_to() {
    let fixture = Fixture::new();
    let first = fixture.lines.row_data(0).unwrap();
    while fixture.lines.row_count() > 0 {
        fixture.lines.remove(0);
    }
    let data = fixture.sheet.global::<Transfer>();
    data.set_proposed(150);
    fixture.show(TransferPage::Restore);
    for n in 0..200 {
        let mut line = first.clone();
        line.id = format!("D:/Backups/{n}.db").into();
        fixture.lines.push(line);
    }
    wait(5);
    wait(5);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["ask D:/Backups/150.db"]);
    // Scrolled out of view, and a newer one arrives: Enter still asks about the marked one.
    let position = LogicalPosition::new(300.0, 100.0);
    send(
        &fixture.sheet,
        WindowEvent::PointerScrolled {
            position,
            delta_x: 0.0,
            delta_y: 100_000.0,
        },
    );
    wait(1000);
    let mut newer = first.clone();
    newer.id = "D:/Backups/newer.db".into();
    fixture.lines.insert(0, newer);
    wait(5);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["ask D:/Backups/150.db"]);
}

fn turn() {
    wait(5);
    wait(5);
}

#[test]
fn a_running_import_can_be_cancelled_while_it_counts() {
    let fixture = Fixture::new();
    running(&fixture);
    fixture.show(TransferPage::Running);
    let data = fixture.sheet.global::<Transfer>();
    for done in 0..10 {
        data.set_lines(strings([format!("{done} clips read")]));
        wait(50);
    }
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["cancel"]);
}

#[test]
fn a_new_question_cannot_be_answered_at_once() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Transfer>();
    data.set_asked("D:/Backups/a.db".into());
    data.set_lines(strings(["Restore the first?".to_string()]));
    fixture.show(TransferPage::Confirm);
    let button = fixture.all(AccessibleRole::Button).remove(0);
    let description = button.accessible_description().unwrap();
    assert!(
        description.starts_with("Restore the first?"),
        "{description}"
    );
    data.set_lines(strings(["Restore the second?".to_string()]));
    turn();
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    wait(600);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["restore D:/Backups/a.db []"]);
}

#[test]
fn no_old_backup_can_be_restored() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Transfer>();
    data.set_asked("D:/Backups/a.db".into());
    fixture.show(TransferPage::Confirm);
    fixture.show(TransferPage::Restore);
    // The app forgot to say which one this question is about.
    fixture.show(TransferPage::Confirm);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert!(
        !fixture
            .calls()
            .iter()
            .any(|call| call.starts_with("restore")),
    );
}

#[test]
fn esc_does_not_answer_the_offer_that_just_came() {
    let fixture = Fixture::new();
    fixture.show(TransferPage::Home);
    fixture
        .sheet
        .global::<Transfer>()
        .set_page(TransferPage::Offer);
    turn();
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    wait(600);
    fixture.press(Key::Escape);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls().first().map(String::as_str), Some("no"));
}

#[test]
fn a_new_visit_of_the_backups_forgets_the_old_mark() {
    let fixture = Fixture::new();
    fixture.show(TransferPage::Home);
    let data = fixture.sheet.global::<Transfer>();
    data.set_marked("D:/Backups/old.db".into());
    for _ in 0..5 {
        fixture.press(Key::Tab);
    }
    assert_eq!(fixture.focused(), "Restore a backup");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open Restore"]);
    assert_eq!(data.get_marked(), "");
}

#[test]
fn what_stands_beside_the_proposed_backup_and_who_can_read_them_is_shown() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Transfer>();
    data.set_why("Files of others were left out.".into());
    data.set_open_warning("Anyone can read them.".into());
    fixture.show(TransferPage::Restore);
    assert!(fixture.reads("Files of others were left out."));
    fixture.show(TransferPage::Home);
    assert!(fixture.reads("Anyone can read them."));
    regular(&fixture, false);
    fixture.show(TransferPage::Regular);
    assert!(fixture.reads("Anyone can read them."));
}

#[test]
fn an_earlier_password_is_asked_about_without_a_number() {
    let lang = Lang::new("en", &[]);
    let now = SystemTime::now();
    let mut all = files(now);
    for file in &mut all {
        file.clips = None;
    }
    let restore = transfer_view::restore_list(&lang, all.clone(), now);
    let question = transfer_view::restore_question(&lang, &restore.rows[0], 7);
    assert!(!question[0].contains("cannot"), "{question:?}");
    let (_, _, why) = backups(&lang, all.clone(), now, |_| true, true);
    assert_eq!(why, "");
    // Nothing can be chosen: that is still said.
    let (_, _, why) = backups(&lang, all, now, |_| false, false);
    assert!(why.starts_with("None of these"), "{why}");
}

#[test]
fn two_backups_of_one_minute_show_their_files_and_a_narrow_row_grows() {
    let fixture = Fixture::new();
    let lang = &fixture.lang;
    let now = SystemTime::now();
    let mut all = files(now);
    all[1].made = all[0].made;
    let (lines, ..) = backups(lang, all, now, |_| false, false);
    assert_eq!(lines[0].file, "hoardling-3.db");
    assert_eq!(lines[2].file, "");
    let size = slint::LogicalSize::new(480.0, 260.0);
    fixture.sheet.window().set_size(size);
    fixture.show(TransferPage::Restore);
    let rows = fixture.all(AccessibleRole::ListItem);
    assert!(rows[0].size().height > rows[1].size().height);
}

#[test]
fn from_the_offer_to_the_question_the_focus_starts_again() {
    let fixture = Fixture::new();
    ask(&fixture, Source::Ditto, Some(3_412));
    fixture.show(TransferPage::Offer);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["yes"]);
    fixture
        .sheet
        .global::<Transfer>()
        .set_page(TransferPage::Ask);
    wait(5);
    wait(5);
    assert_eq!(fixture.focused(), "Cancel");
    // A second Enter answers nothing that was not read.
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
}

fn regular(fixture: &Fixture, missing: bool) {
    let lang = &fixture.lang;
    let data = fixture.sheet.global::<Transfer>();
    data.set_every(2);
    data.set_folder("E:\\Backups\\Hoardling".into());
    data.set_keep(5);
    let (lines, ..) = backups(
        lang,
        files(SystemTime::now()),
        SystemTime::now(),
        |_| false,
        false,
    );
    let values = [
        ("age", lines[0].age.as_str()),
        ("clips", &lang.count("clips", 2_140, &[])),
    ];
    data.set_last(lang.say("transfer.screen.last", &values).into());
    if missing {
        data.set_problem(lang.say("transfer.screen.folder-missing", &[]).into());
    }
}

#[test]
fn the_regular_backup_says_when_its_folder_is_missing() {
    let fixture = Fixture::new();
    regular(&fixture, true);
    fixture.show(TransferPage::Regular);
    assert!(fixture.reads("The backup folder was not found."));
    assert!(fixture.reads("Last backup: 3 hours ago"));
    assert_eq!(fixture.focused(), "How often");
    fixture.press(Key::LeftArrow);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["every 1", "folder"]);
}

#[test]
fn no_backups_says_what_to_do() {
    let fixture = Fixture::new();
    while fixture.lines.row_count() > 0 {
        fixture.lines.remove(0);
    }
    let restore = transfer_view::restore_list(&fixture.lang, Vec::new(), SystemTime::now());
    fixture
        .sheet
        .global::<Transfer>()
        .set_why(restore.why.into());
    fixture.sheet.global::<Transfer>().set_proposed(-1);
    fixture.show(TransferPage::Restore);
    assert!(fixture.reads("No backups were found."));
    assert_eq!(fixture.focused(), "Choose another file\u{2026}");
}

struct Screen(Rc<MinimalSoftwareWindow>);

impl Platform for Screen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

/// Without the testing backend, timers go by the real clock and run when a picture is drawn.
fn settle(screen: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    let size = screen.size();
    let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(5));
        slint::platform::update_timers_and_animations();
        screen.request_redraw();
        screen.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
    }
    pixels
}

fn save(screen: &MinimalSoftwareWindow, path: PathBuf) {
    let size = screen.size();
    let bytes: Vec<u8> = settle(screen)
        .iter()
        .flat_map(|p| [p.r, p.g, p.b])
        .collect();
    let file = std::fs::File::create(path).unwrap();
    let mut picture = png::Encoder::new(file, size.width, size.height);
    picture.set_color(png::ColorType::Rgb);
    let mut picture = picture.write_header().unwrap();
    picture.write_image_data(&bytes).unwrap();
}

/// Folders and notes as a right to left language writes them.
fn right_to_left(fixture: &Fixture) {
    let data = fixture.sheet.global::<Transfer>();
    data.set_folder("E:\\\u{5d2}\u{5d9}\u{5d1}\u{5d5}\u{5d9}\u{5d9}\u{5dd}\\Hoardling".into());
    for at in 0..fixture.lines.row_count() {
        let mut line = fixture.lines.row_data(at).unwrap();
        line.note = "\u{661}\u{662} \u{645}\u{642}\u{637}\u{639}\u{627} (14 MB)".into();
        fixture.lines.set_row_data(at, line);
    }
}

type Variant = (ColorScheme, &'static str, f32, (f32, f32), bool);

/// Theme, the end of the file name, the scale, the logical size and whether names are right to left.
const VARIANTS: [Variant; 7] = [
    (ColorScheme::Light, "light-100", 1.0, (720.0, 358.0), false),
    (ColorScheme::Light, "light-200", 2.0, (720.0, 358.0), false),
    (ColorScheme::Dark, "dark-100", 1.0, (720.0, 358.0), false),
    (ColorScheme::Dark, "dark-200", 2.0, (720.0, 358.0), false),
    (ColorScheme::Light, "light-150", 1.5, (720.0, 358.0), false),
    (
        ColorScheme::Light,
        "smallest-100",
        1.0,
        (480.0, 178.0),
        false,
    ),
    (ColorScheme::Light, "rtl-100", 1.0, (720.0, 358.0), true),
];

/// PICTURES=<folder> cargo test -p hoardling --test transfer_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();

    for (scheme, name, scale, (width, height), rtl) in VARIANTS {
        for (state, page) in [
            ("home", TransferPage::Home),
            ("offer", TransferPage::Offer),
            ("ask", TransferPage::Ask),
            ("running", TransferPage::Running),
            ("done", TransferPage::Message),
            ("failed", TransferPage::Message),
            ("export", TransferPage::Export),
            ("restore", TransferPage::Restore),
            ("restore-long", TransferPage::Restore),
            ("restore-keys", TransferPage::Restore),
            ("confirm", TransferPage::Confirm),
            ("confirm-password", TransferPage::Confirm),
            ("regular", TransferPage::Regular),
            ("german", TransferPage::Regular),
        ] {
            let code = if state == "german" { "de" } else { "en" };
            let fixture = Fixture::on_this_platform(code);
            screen.dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
            screen.set_size(PhysicalSize::new(
                (width * scale) as u32,
                (height * scale) as u32,
            ));
            fixture.sheet.global::<Theme>().set_wanted(scheme);
            let data = fixture.sheet.global::<Transfer>();
            let lang = &fixture.lang;
            match state {
                "home" => {
                    data.set_open_warning(lang.say("transfer.screen.readable", &[]).into());
                }
                "offer" => {
                    data.set_lines(strings([lang.say("transfer.offer-ditto", &[])]));
                    data.set_yes_help(words(lang, "import", ""));
                    data.set_no_help(words(lang, "not-now", ""));
                }
                "ask" => ask(&fixture, Source::Ditto, Some(3_412)),
                "running" => running(&fixture),
                "done" => {
                    data.set_lines(strings(done().lines(lang)));
                    data.set_back_help(words(lang, "done", ""));
                }
                "failed" => {
                    data.set_lines(strings(Import::Failed(Failure::DittoEncrypted).lines(lang)));
                    data.set_back_help(words(lang, "done", ""));
                }
                "export" => export(&fixture, Form::Hoard),
                // One with an earlier password, one that is not encrypted.
                "restore-keys" => {
                    let now = SystemTime::now();
                    let mut all = files(now);
                    all[1].clips = None;
                    // Two of one minute.
                    all[3].made = all[0].made;
                    let locked = |path: &Path| path.ends_with("hoardling-27.db");
                    let (lines, proposed, why) = backups(lang, all, now, locked, true);
                    fixture.lines.set_vec(lines);
                    data.set_proposed(proposed);
                    data.set_why(why.into());
                }
                "restore-long" => {
                    let first = fixture.lines.row_data(1).unwrap();
                    for days in 9..40 {
                        let mut line = first.clone();
                        line.id = format!("D:/Backups/day-{days}.db").into();
                        line.age = lang.count("transfer.age.days", days, &[]).into();
                        fixture.lines.push(line);
                    }
                }
                "confirm" | "confirm-password" => {
                    let mut all = files(SystemTime::now());
                    // A backup with an earlier password has no number of clips.
                    if state == "confirm-password" {
                        all[1].clips = None;
                    }
                    let restore = transfer_view::restore_list(lang, all, SystemTime::now());
                    data.set_lines(strings(transfer_view::restore_question(
                        lang,
                        &restore.rows[1],
                        2_203,
                    )));
                    data.set_password_needed(state == "confirm-password");
                }
                "regular" | "german" => {
                    regular(&fixture, true);
                    data.set_folder("\\\\nas\\family\\Mira\\computer backups\\Hoardling".into());
                    data.set_open_warning(lang.say("transfer.screen.readable", &[]).into());
                }
                _ => {}
            }
            if rtl {
                right_to_left(&fixture);
            }
            fixture.show(page);
            save(&screen, folder.join(format!("{state}-{name}.png")));
            fixture.sheet.hide().unwrap();
        }
    }
}

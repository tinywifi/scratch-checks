// As in parts.rs: the app is built without an edition of the Slint language.
#![allow(deprecated)]

use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use hoardling::help::{self, Cost};
use hoardling::lang::Lang;
use hoardling::peers::{Kinds, PeerId, Peers, Switches};
use hoardling::sync_net::{PairError, SendError};
use hoardling::sync_view::{self, PairStep, Reach, Selected, Typed};
use hoardling_core::{App, Kind};
use hoardling_sync::{Peer, SyncError};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time};
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, Model, ModelRc, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedString, VecModel,
};

slint::slint! {
    import { Theme } from "../../ui/ui/theme.slint";
    import { Describe, Descriptions, Help } from "../../ui/ui/describe.slint";
    import { SyncAddress, SyncComputer, SyncField, SyncPage, SyncRow, SyncScreen, SyncSwitch, Syncing } from "../../ui/ui/sync.slint";

    export { Describe, Help, SyncAddress, SyncComputer, SyncField, SyncPage, SyncRow, SyncSwitch, Syncing, Theme }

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
                        if !Syncing.escape() {
                            root.closed();
                        }
                        return accept;
                    }
                    return reject;
                }

                screen := SyncScreen { }
            }
        }
    }
}

// What the feature task can copy, one function for each struct.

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

/// `label` and `about` are keys under `sync.screen`, `about` may be empty.
fn words(lang: &Lang, label: &str, about: &str) -> Help {
    let say = |key: &str| lang.say(&format!("sync.screen.{key}"), &[]);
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

fn rows(lang: &Lang, peers: &Peers, reach: &Reach, now: SystemTime) -> Vec<SyncRow> {
    sync_view::machines(lang, peers, reach, now)
        .into_iter()
        .map(|row| SyncRow {
            id: row.id.to_string().into(),
            title: row.name.into(),
            note: row.reached.into(),
            off: false,
            below: format!("{} {}", row.sends, row.accepts).into(),
        })
        .collect()
}

fn computer(
    lang: &Lang,
    peers: &Peers,
    reach: &Reach,
    now: SystemTime,
    id: &PeerId,
) -> SyncComputer {
    let row = sync_view::machines(lang, peers, reach, now)
        .into_iter()
        .find(|row| row.id == *id)
        .unwrap();
    let switches = peers.switches(id);
    SyncComputer {
        id: id.to_string().into(),
        name: row.name.into(),
        reached: row.reached.into(),
        every_copy: row.every_copy.unwrap_or_default().into(),
        send_text: switches.send.text,
        send_images: switches.send.images,
        send_files: switches.send.files,
        every_copy_on: switches.every_copy,
        receive_text: switches.receive.text,
        receive_images: switches.receive.images,
        receive_files: switches.receive.files,
    }
}

fn targets(lang: &Lang, peers: &Peers, clips: &[Selected]) -> Vec<SyncRow> {
    sync_view::send_to(lang, peers, clips)
        .into_iter()
        .map(|target| SyncRow {
            id: target.id.to_string().into(),
            title: target.name.into(),
            note: SharedString::new(),
            off: target.blocked.is_some(),
            below: target
                .blocked
                .or(target.left_out)
                .unwrap_or_default()
                .into(),
        })
        .collect()
}

/// What the app answers to `computer-place` and `target-place`.
fn place(rows: &Rc<VecModel<SyncRow>>) -> impl Fn(SharedString) -> i32 + 'static {
    let rows = rows.clone();
    move |id| {
        let at = rows.iter().position(|row| row.id == id);
        at.map_or(-1, |at| at as i32)
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn texts(sheet: &Sheet, lang: &Lang) {
    let data = sheet.global::<Syncing>();
    let say = |key: &str| SharedString::from(lang.say(key, &[]));
    data.set_off_words(say("sync.screen.off-words"));
    data.set_sync_help(help_of(lang, "sync"));
    data.set_list_help(words(lang, "list", "list-about"));
    data.set_empty(sync_view::no_machines(lang).into());
    data.set_pair_help(help_of(lang, "pair"));
    data.set_name_help(words(lang, "name", ""));
    data.set_send_help(help_of(lang, "peer-send"));
    data.set_receive_help(help_of(lang, "peer-receive"));
    // The table has the description, which would stand there twice on its lines.
    let kinds = |about: &str| {
        model(
            ["text", "images", "files"]
                .map(|kind| words(lang, kind, about))
                .to_vec(),
        )
    };
    data.set_send_kinds(kinds(""));
    data.set_receive_kinds(kinds(""));
    data.set_every_copy_help(help_of(lang, "sync-every-copy"));
    data.set_forget_help(help_of(lang, "unpair"));
    data.set_forget_yes_help(words(lang, "forget-yes", ""));
    data.set_cancel_help(words(lang, "cancel", ""));
    data.set_back_help(words(lang, "back", ""));
    data.set_role_words(say("sync.screen.role"));
    data.set_show_help(words(lang, "show", ""));
    data.set_enter_help(words(lang, "enter", ""));
    data.set_address_help(words(lang, "address", "address-about"));
    data.set_port_help(words(lang, "port", "port-about"));
    data.set_code_help(words(lang, "code", "code-about"));
    data.set_join_help(words(lang, "join", ""));
    data.set_target_help(words(lang, "targets", ""));
    data.set_anyway_help(words(lang, "anyway", ""));
}

struct Home {
    lang: Lang,
    peers: Peers,
    reach: Reach,
    now: SystemTime,
    ids: Vec<PeerId>,
    _data: tempfile::TempDir,
}

/// Three computers as a family has them.
fn home(code: &str) -> Home {
    let data = tempfile::tempdir().unwrap();
    let lang = Lang::new(code, &[]);
    let peers = Peers::load(data.path(), Some(&[])).unwrap();
    let both = Kinds {
        text: true,
        images: true,
        files: false,
    };
    let everything = Kinds {
        text: true,
        images: true,
        files: true,
    };
    let ids: Vec<PeerId> = [
        ("Mira's MacBook Air", 12, both, everything, true),
        ("STUDY-PC", 20, everything, everything, false),
        (
            "Kitchen laptop",
            31,
            Kinds::default(),
            Kinds::default(),
            false,
        ),
    ]
    .into_iter()
    .map(|(name, key, send, receive, every_copy)| {
        let peer = Peer {
            name: name.into(),
            public: [key; 32],
        };
        let address = SocketAddr::from((Ipv4Addr::new(192, 168, 1, key), 47000));
        let id = peers.add(peer, address);
        let mut switches = Switches::default();
        (switches.send, switches.receive, switches.every_copy) = (send, receive, every_copy);
        peers.set_switches(&id, switches);
        id
    })
    .collect();
    let now = SystemTime::now();
    let mut reach = Reach::default();
    reach.paired(&ids[0], now - Duration::from_secs(4 * 60));
    reach.paired(&ids[1], now - Duration::from_secs(3 * 3600));
    Home {
        lang,
        peers,
        reach,
        now,
        ids,
        _data: data,
    }
}

struct Fixture {
    sheet: Sheet,
    rows: Rc<VecModel<SyncRow>>,
    calls: Rc<RefCell<Vec<String>>>,
    home: Home,
}

impl Fixture {
    fn new() -> Self {
        i_slint_backend_testing::init_no_event_loop();
        Self::on_this_platform("en")
    }

    fn on_this_platform(code: &str) -> Self {
        let home = home(code);
        let sheet = Sheet::new().unwrap();
        texts(&sheet, &home.lang);
        let data = sheet.global::<Syncing>();
        let rows = Rc::new(VecModel::from(rows(
            &home.lang,
            &home.peers,
            &home.reach,
            home.now,
        )));
        data.set_computers(rows.clone().into());
        data.on_computer_place(place(&rows));
        data.set_asked(home.ids[0].to_string().into());
        data.set_computer(computer(
            &home.lang,
            &home.peers,
            &home.reach,
            home.now,
            &home.ids[0],
        ));
        data.set_forget_question(
            sync_view::remove_question(&home.lang, &home.peers, &home.ids[0])
                .unwrap()
                .into(),
        );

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
        log!(on_turn, |on| format!("turn {on}"));
        log!(on_open_computer, |id| format!("open {id}"));
        log!(on_rename, |id, name| format!("rename {id} {name}"));
        log!(on_switched, |id, which, on| format!(
            "switch {id} {which:?} {on}"
        ));
        log!(on_ask_forget, |id| format!("ask-forget {id}"));
        log!(on_forget, |id| format!("forget {id}"));
        log!(on_pair, || "pair");
        log!(on_show_code, || "show-code");
        log!(on_enter_code, || "enter-code");
        log!(on_typed, |field, text| format!("typed {field:?} {text}"));
        log!(on_join, || "join");
        log!(on_again, || "again");
        log!(on_back, || "back");
        log!(on_pick, |id| format!("pick {id}"));
        log!(on_send_anyway, |id| format!("anyway {id}"));
        log!(on_cancel_send, || "cancel-send");
        let log = calls.clone();
        sheet.on_closed(move || log.borrow_mut().push("closed".into()));

        sheet.show().unwrap();
        send(&sheet, WindowEvent::WindowActiveChanged(true));
        Self {
            sheet,
            rows,
            calls,
            home,
        }
    }

    fn show(&self, page: SyncPage) {
        self.sheet.global::<Syncing>().set_page(page);
        wait(1);
        self.sheet.invoke_open();
        wait(5);
        wait(5);
        // Until the page can be answered.
        wait(600);
    }

    fn id(&self, at: usize) -> String {
        self.home.ids[at].to_string()
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        send(&self.sheet, WindowEvent::KeyPressed { text: text.clone() });
        send(&self.sheet, WindowEvent::KeyReleased { text });
        // What a button does, it does a moment later.
        wait(5);
    }

    fn type_text(&self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }

    fn click(&self, element: &ElementHandle) {
        let (at, size) = (element.absolute_position(), element.size());
        let position = LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        send(&self.sheet, WindowEvent::PointerMoved { position });
        send(
            &self.sheet,
            WindowEvent::PointerPressed { position, button },
        );
        send(
            &self.sheet,
            WindowEvent::PointerReleased { position, button },
        );
        wait(5);
    }

    fn all(&self, role: AccessibleRole) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.sheet)
            .match_accessible_role(role)
            .find_all()
    }

    fn part(&self, role: AccessibleRole, label: &str) -> ElementHandle {
        self.all(role)
            .into_iter()
            .find(|part| part.accessible_label().is_some_and(|name| name == label))
            .unwrap_or_else(|| panic!("no {role:?} {label}: {:?}", self.labels(role)))
    }

    fn labels(&self, role: AccessibleRole) -> Vec<String> {
        self.all(role)
            .iter()
            .filter_map(|part| part.accessible_label())
            .map(String::from)
            .collect()
    }

    fn reads(&self, start: &str) -> bool {
        self.labels(AccessibleRole::Text)
            .iter()
            .any(|text| text.starts_with(start))
    }

    fn focused(&self) -> String {
        let subject = self.sheet.global::<Describe>().get_subject();
        subject.help.label.into()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.take()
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
fn off_says_what_sync_does_and_starts_nothing() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::Off);
    assert!(fixture.reads("Sync sends clips"));
    assert_eq!(fixture.focused(), "Sync with your other computers");
    let switch = fixture.part(AccessibleRole::Switch, "Sync with your other computers");
    assert_eq!(switch.accessible_checked(), Some(false));
    let description = switch.accessible_description().unwrap();
    assert!(!description.contains("measured"), "{description}");
    assert_eq!(fixture.calls(), Vec::<String>::new());
    fixture.press(" ");
    assert_eq!(fixture.calls(), ["turn true"]);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["closed"]);
}

#[test]
fn the_list_works_with_the_keyboard_and_is_read_out() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::List);
    assert_eq!(fixture.focused(), "Paired computers");
    let list = fixture.part(AccessibleRole::List, "Paired computers");
    assert_eq!(list.accessible_item_count(), Some(3));
    let rows = fixture.all(AccessibleRole::ListItem);
    assert_eq!(rows[0].accessible_label().unwrap(), "Mira's MacBook Air");
    let description = rows[0].accessible_description().unwrap();
    assert!(description.contains("Sent to it: text and images."));
    assert!(description.contains("Reached 4 minutes ago."));
    assert_eq!(rows[0].accessible_item_selected(), Some(true));

    fixture.press(Key::DownArrow);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("open {}", fixture.id(1))]);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["pair"]);
    fixture.press(Key::Tab);
    fixture.press(" ");
    assert_eq!(fixture.calls(), ["turn false"]);

    fixture.click(&fixture.all(AccessibleRole::ListItem)[2]);
    assert_eq!(fixture.calls(), [format!("open {}", fixture.id(2))]);
}

#[test]
fn a_changed_list_keeps_the_focus_and_the_marked_computer() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::List);
    fixture.press(Key::DownArrow);
    let first = fixture.rows.row_data(0).unwrap();
    fixture.rows.remove(0);
    wait(5);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("open {}", fixture.id(1))]);
    fixture.rows.insert(0, first);
    wait(5);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("open {}", fixture.id(1))]);
}

#[test]
fn an_empty_list_says_how_to_begin() {
    let fixture = Fixture::new();
    while fixture.rows.row_count() > 0 {
        fixture.rows.remove(0);
    }
    fixture.show(SyncPage::List);
    assert!(fixture.reads("No computer is paired yet."));
    assert_eq!(fixture.focused(), "Pair a computer");
}

#[test]
fn a_computer_has_a_switch_for_each_kind_and_forgetting_is_not_easy() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::Computer);
    let id = fixture.id(0);
    assert_eq!(fixture.focused(), "Name");
    for (label, call) in [
        ("Text", "SendText false"),
        ("Images", "SendImages false"),
        ("Files", "SendFiles true"),
        ("Send every copy", "EveryCopy false"),
        ("Text", "ReceiveText false"),
        ("Images", "ReceiveImages false"),
        ("Files", "ReceiveFiles false"),
    ] {
        fixture.press(Key::Tab);
        assert_eq!(fixture.focused(), label);
        fixture.press(" ");
        assert_eq!(fixture.calls(), [format!("switch {id} {call}")]);
    }
    fixture.press(Key::Tab);
    assert_eq!(fixture.focused(), "Back");
    fixture.press(Key::Tab);
    assert_eq!(fixture.focused(), "Forget a computer");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("ask-forget {id}")]);

    fixture.show(SyncPage::Forget);
    assert!(fixture.reads("Forget Mira's MacBook Air? Nothing is sent"));
    assert_eq!(fixture.focused(), "Cancel");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["back"]);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("forget {id}")]);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["back"]);
}

#[test]
fn a_typed_name_is_handed_over_with_the_id() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::Computer);
    fixture.type_text("x");
    fixture.press(Key::Return);
    let calls = fixture.calls();
    assert!(
        calls[0].starts_with(&format!("rename {} ", fixture.id(0))),
        "{calls:?}"
    );
}

fn offer(fixture: &Fixture) {
    let addresses: Vec<IpAddr> = vec![
        "10.0.0.14".parse().unwrap(),
        "192.168.1.23".parse().unwrap(),
    ];
    let PairStep::Offering { offer, hint } =
        sync_view::offer_step(&fixture.home.lang, &addresses, 49731, "48271930")
    else {
        panic!("no offer");
    };
    let data = fixture.sheet.global::<Syncing>();
    data.set_addresses_label(fixture.home.lang.say("sync.screen.addresses", &[]).into());
    // The names come from a function of the system that is not there yet, so they are empty.
    let addresses = offer.addresses.into_iter().map(|address| SyncAddress {
        address: address.into(),
        connection: SharedString::new(),
    });
    data.set_addresses(model(addresses.collect()));
    data.set_offer_waiting(fixture.home.lang.say("sync.screen.waiting", &[]).into());
    data.set_port_shown(offer.port.into());
    data.set_code_shown(offer.code.into());
    data.set_offer_hint(hint.into());
}

#[test]
fn the_offer_is_large_and_read_out_with_its_name() {
    let fixture = Fixture::new();
    offer(&fixture);
    fixture.show(SyncPage::Offering);
    for text in ["Code 4827 1930", "Addresses 192.168.1.23", "Port 49731"] {
        assert!(fixture.reads(text), "{text}");
    }
    let code = ElementHandle::find_by_accessible_label(&fixture.sheet, "Code 4827 1930")
        .next()
        .unwrap();
    assert!(code.size().height > 28.0, "{:?}", code.size());
    assert_eq!(fixture.focused(), "Cancel");
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["back"]);
}

#[test]
fn typing_keeps_a_wrong_address_and_pairs_only_when_all_is_there() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Syncing>();
    data.set_join_locked(true);
    fixture.show(SyncPage::Typing);
    fixture.type_text("8.8.8.8");
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), ["typed Address 8.8.8.8"]);
    let Typed::Wrong(why) = sync_view::typed_address(&fixture.home.lang, "8.8.8.8", &[]) else {
        panic!("a public address passes");
    };
    data.set_address_wrong(why.clone().into());
    wait(5);
    assert!(fixture.reads(&why));
    let address = fixture.part(AccessibleRole::TextInput, "Address");
    assert_eq!(address.accessible_value().unwrap(), "8.8.8.8");

    fixture.type_text("49731");
    fixture.press(Key::Tab);
    fixture.type_text("48271930");
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), ["typed Port 49731", "typed Code 48271930"]);
    let pair = fixture.part(AccessibleRole::Button, "Pair");
    assert_eq!(pair.accessible_enabled(), Some(false));
    data.set_join_locked(false);
    wait(5);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["join"]);
}

#[test]
fn a_failed_pairing_makes_no_new_code_by_itself() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Syncing>();
    let failed = sync_view::offer_ended_step(
        &fixture.home.lang,
        &fixture.home.peers,
        &Err(PairError::Sync(SyncError::Closed)),
    );
    let PairStep::Failed(why) = failed else {
        panic!("not failed");
    };
    data.set_message(why.clone().into());
    data.set_again_help(words(&fixture.home.lang, "again", ""));
    fixture.show(SyncPage::Message);
    assert!(fixture.reads(&why));
    assert_eq!(fixture.focused(), "Back");
    wait(600_000);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["back"]);
}

fn selection() -> Vec<Selected> {
    let clip = |kind, picture| Selected {
        kind,
        apps: vec![App::default()],
        wipe: false,
        received: false,
        picture,
    };
    vec![clip(Kind::Text, false), clip(Kind::Files, false)]
}

#[test]
fn send_to_names_what_stays_and_esc_cancels_a_send() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Syncing>();
    data.set_targets(model(targets(
        &fixture.home.lang,
        &fixture.home.peers,
        &selection(),
    )));
    fixture.show(SyncPage::SendTo);
    assert_eq!(fixture.focused(), "Send to");
    let rows = fixture.all(AccessibleRole::ListItem);
    let description = rows[0].accessible_description().unwrap();
    assert!(description.contains("cannot go there"), "{description}");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("pick {}", fixture.id(0))]);
    assert_eq!(data.get_marked_target(), fixture.id(0).as_str());

    // The question is about one computer, wherever the mark is by now.
    data.set_asked(fixture.id(1).into());
    data.set_warning_to("Send to STUDY-PC".into());
    data.set_warning("Check this clip before you send it.".into());
    fixture.show(SyncPage::Warning);
    assert_eq!(fixture.focused(), "Cancel");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["back"]);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("anyway {}", fixture.id(1))]);

    let sending = sync_view::sending(
        &fixture.home.lang,
        &fixture.home.peers,
        &fixture.home.ids[0],
    )
    .unwrap();
    data.set_sending(sending.into());
    fixture.show(SyncPage::Sending);
    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), ["cancel-send"]);
}

/// Enter held down, as the system repeats it.
fn hold(fixture: &Fixture) {
    let text: SharedString = Key::Return.into();
    send(
        &fixture.sheet,
        WindowEvent::KeyPressRepeated { text: text.clone() },
    );
    wait(5);
}

#[test]
fn the_mark_belongs_to_its_computer_and_a_gone_one_holds_enter() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::List);
    fixture.press(Key::DownArrow);
    hold(&fixture);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    // Back from the page of a computer.
    fixture.show(SyncPage::Computer);
    fixture.show(SyncPage::List);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("open {}", fixture.id(1))]);

    // Another model with one more in front.
    let mut all: Vec<SyncRow> = fixture.rows.iter().collect();
    let mut new = all[0].clone();
    new.id = "new".into();
    all.insert(0, new);
    let rows = Rc::new(VecModel::from(all));
    let data = fixture.sheet.global::<Syncing>();
    data.on_computer_place(place(&rows));
    data.set_computers(rows.clone().into());
    wait(5);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("open {}", fixture.id(1))]);

    // The marked one goes: the mark takes its neighbour, and Enter waits.
    rows.remove(2);
    wait(5);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    wait(600);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("open {}", fixture.id(2))]);
}

#[test]
fn a_list_that_comes_late_gets_the_focus() {
    let fixture = Fixture::new();
    let rows: Vec<SyncRow> = fixture.rows.iter().collect();
    while fixture.rows.row_count() > 0 {
        fixture.rows.remove(0);
    }
    fixture.show(SyncPage::List);
    for row in rows {
        fixture.rows.push(row);
    }
    wait(5);
    wait(5);
    assert_eq!(fixture.focused(), "Paired computers");
    while fixture.rows.row_count() > 0 {
        fixture.rows.remove(0);
    }
    wait(5);
    wait(5);
    assert_eq!(fixture.focused(), "Pair a computer");
}

#[test]
fn the_page_follows_the_mark() {
    let fixture = Fixture::new();
    let row = fixture.rows.row_data(0).unwrap();
    for n in 0..20 {
        let mut row = row.clone();
        row.id = format!("{n}").into();
        row.title = format!("Computer {n}").into();
        fixture.rows.push(row);
    }
    fixture.show(SyncPage::List);
    let in_view = |name: &str| {
        let row = fixture.part(AccessibleRole::ListItem, name);
        let top = row.absolute_position().y;
        let height = fixture.sheet.window().size().height as f32;
        top >= 0.0 && top + row.size().height <= height
    };
    // The page holds its top for a moment after it appeared.
    wait(600);
    fixture.press(Key::End);
    wait(600);
    assert!(in_view("Computer 19"));
    fixture.press(Key::Home);
    wait(600);
    assert!(in_view("Mira's MacBook Air"));
}

#[test]
fn a_low_window_shows_the_offer_and_a_notice_from_the_top() {
    let fixture = Fixture::new();
    offer(&fixture);
    // Slint scrolls smoothly, so the time has to pass as it does for a person.
    let show_slowly = |page| {
        fixture.sheet.global::<Syncing>().set_page(page);
        wait(1);
        fixture.sheet.invoke_open();
        for _ in 0..80 {
            wait(10);
        }
    };
    fixture
        .sheet
        .window()
        .set_size(slint::LogicalSize::new(480.0, 178.0));
    show_slowly(SyncPage::Offering);
    let code = fixture.part(AccessibleRole::Text, "Code 4827 1930");
    assert!(
        code.absolute_position().y >= 0.0,
        "{:?}",
        code.absolute_position()
    );

    let notice = "STUDY-PC did not answer.";
    fixture.sheet.global::<Syncing>().set_notice(notice.into());
    show_slowly(SyncPage::List);
    let top = fixture.part(AccessibleRole::Switch, "Sync with your other computers");
    assert!(
        top.absolute_position().y >= 0.0,
        "{:?}",
        top.absolute_position()
    );
}

#[test]
fn a_second_enter_answers_nothing_that_was_not_read() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Syncing>();
    data.set_targets(model(targets(
        &fixture.home.lang,
        &fixture.home.peers,
        &selection(),
    )));
    // As the app does: a pick that needs a question opens it at once.
    let (sheet, calls) = (fixture.sheet.as_weak(), fixture.calls.clone());
    data.on_pick(move |id| {
        calls.borrow_mut().push(format!("pick {id}"));
        let sheet = sheet.unwrap();
        let data = sheet.global::<Syncing>();
        data.set_asked(id);
        data.set_warning("Check this clip before you send it.".into());
        data.set_page(SyncPage::Warning);
    });
    fixture.show(SyncPage::SendTo);
    fixture.press(Key::Return);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("pick {}", fixture.id(0))]);
    wait(600);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["back"]);
}

#[test]
fn the_page_follows_the_focus_down_and_up() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::Computer);
    let top = |role, name: &str| fixture.part(role, name).absolute_position().y;
    for _ in 0..9 {
        fixture.press(Key::Tab);
        wait(600);
    }
    assert_eq!(fixture.focused(), "Forget a computer");
    let forget = top(AccessibleRole::Button, "Forget a computer");
    assert!(forget < 360.0, "{forget}");
    for _ in 0..9 {
        fixture.press(Key::Backtab);
        wait(600);
    }
    let name = top(AccessibleRole::TextInput, "Name");
    assert!(name >= 0.0, "{name}");
}

/// A change of page or of text without the wait that `show` adds.
fn turn() {
    wait(5);
    wait(5);
}

#[test]
fn a_new_page_cannot_be_answered_at_once() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::List);
    let data = fixture.sheet.global::<Syncing>();
    // As after the first click of a double click on a computer.
    data.set_page(SyncPage::Computer);
    turn();
    fixture.press(Key::Tab);
    fixture.press(" ");
    assert_eq!(fixture.calls(), Vec::<String>::new());
    wait(600);
    fixture.press(" ");
    assert_eq!(fixture.calls().len(), 1);
}

#[test]
fn a_new_question_cannot_be_answered_at_once() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::Warning);
    let data = fixture.sheet.global::<Syncing>();
    data.set_asked(fixture.id(0).into());
    data.set_warning_to("Send to Kitchen laptop".into());
    turn();
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    wait(600);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("anyway {}", fixture.id(0))]);
}

#[test]
fn a_question_is_on_its_button_and_no_old_one_can_be_answered() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Syncing>();
    data.set_forget_question("Forget it?".into());
    data.set_role_words("Which is this one?".into());
    let description = |name: &str| {
        let button = fixture.part(AccessibleRole::Button, name);
        button.accessible_description().unwrap()
    };
    fixture.show(SyncPage::Forget);
    assert_eq!(description("Cancel"), "Forget it?");
    // "Forget" is about the computer of the page, whatever `asked` says.
    data.set_asked(fixture.id(2).into());
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("forget {}", fixture.id(0))]);
    fixture.show(SyncPage::Role);
    assert_eq!(description("Show a code"), "Which is this one?");
    // The app forgot to say what this warning is about.
    fixture.show(SyncPage::Warning);
    let anyway = fixture.part(AccessibleRole::Button, "Send anyway");
    assert_eq!(anyway.accessible_enabled(), Some(false));
}

fn send_to_twelve(fixture: &Fixture) -> Rc<VecModel<SyncRow>> {
    let row = targets(&fixture.home.lang, &fixture.home.peers, &selection()).remove(0);
    let all = (0..12).map(|n| SyncRow {
        id: format!("{n}").into(),
        title: format!("Computer {n}").into(),
        ..row.clone()
    });
    let rows = Rc::new(VecModel::from(all.collect::<Vec<_>>()));
    let data = fixture.sheet.global::<Syncing>();
    data.on_target_place(place(&rows));
    data.set_targets(rows.clone().into());
    rows
}

fn show_slowly(fixture: &Fixture, page: SyncPage) {
    fixture.sheet.global::<Syncing>().set_page(page);
    wait(1);
    fixture.sheet.invoke_open();
    for _ in 0..80 {
        wait(10);
    }
}

fn row_in_view(fixture: &Fixture, name: &str) -> bool {
    fixture
        .all(AccessibleRole::ListItem)
        .iter()
        .filter(|row| row.accessible_label().is_some_and(|label| label == name))
        .any(|row| {
            let top = row.absolute_position().y;
            top >= 0.0 && top + row.size().height <= 358.0
        })
}

#[test]
fn the_marked_computer_is_in_view_when_the_list_comes_back() {
    let fixture = Fixture::new();
    let size = slint::LogicalSize::new(720.0, 358.0);
    fixture.sheet.window().set_size(size);
    send_to_twelve(&fixture);
    show_slowly(&fixture, SyncPage::SendTo);
    fixture.press(Key::End);
    wait(600);
    show_slowly(&fixture, SyncPage::Warning);
    show_slowly(&fixture, SyncPage::SendTo);
    assert!(row_in_view(&fixture, "Computer 11"));
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["pick 11"]);
}

#[test]
fn a_list_that_comes_under_the_hand_cannot_be_picked_at_once() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Syncing>();
    data.set_targets(model(Vec::new()));
    fixture.show(SyncPage::SendTo);
    let rows = targets(&fixture.home.lang, &fixture.home.peers, &selection());
    data.set_targets(model(rows));
    turn();
    wait(100);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
}

#[test]
fn a_computer_that_cannot_take_the_clip_cannot_be_picked() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Syncing>();
    let rows = targets(&fixture.home.lang, &fixture.home.peers, &selection());
    assert!(rows[2].off);
    let rows = Rc::new(VecModel::from(rows));
    data.on_target_place(place(&rows));
    data.set_targets(rows.into());
    fixture.show(SyncPage::SendTo);
    fixture.press(Key::End);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
}

#[test]
fn a_wrong_answer_about_a_place_marks_nothing() {
    let fixture = Fixture::new();
    let data = fixture.sheet.global::<Syncing>();
    // As if `computer-place` were not connected.
    data.on_computer_place(|_| 0);
    fixture.show(SyncPage::List);
    fixture.press(Key::DownArrow);
    fixture.show(SyncPage::Computer);
    fixture.show(SyncPage::List);
    fixture.press(Key::Return);
    wait(600);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
    fixture.press(Key::DownArrow);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("open {}", fixture.id(0))]);
}

#[test]
fn a_second_gone_computer_starts_the_pause_again() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::List);
    fixture.rows.remove(0);
    turn();
    wait(450);
    fixture.rows.remove(0);
    turn();
    wait(80);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), Vec::<String>::new());
}

#[test]
fn a_typed_code_is_not_kept() {
    let fixture = Fixture::new();
    fixture.show(SyncPage::Typing);
    let data = fixture.sheet.global::<Syncing>();
    data.set_code("48271930".into());
    fixture.show(SyncPage::List);
    assert_eq!(data.get_code(), "");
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

#[test]
#[ignore = "draws pictures for a person to look at"]
fn narrow_picture() {
    let folder = std::path::PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    let fixture = Fixture::on_this_platform("de");
    screen.set_size(PhysicalSize::new(480, 260));
    let mut row = fixture.rows.row_data(0).unwrap();
    row.title = "Wohnzimmercomputer ".repeat(6).into();
    fixture.rows.set_row_data(0, row);
    fixture.show(SyncPage::List);
    settle(&screen);
    save(&screen, folder.join("narrow-german-light-100.png"));
}

/// Without the testing backend, timers go by the real clock and run when a picture is drawn.
fn settle(screen: &MinimalSoftwareWindow) {
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(5));
        draw(screen);
    }
}

#[test]
fn a_long_name_and_long_words_stay_inside_the_window() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    let fixture = Fixture::on_this_platform("de");
    screen.set_size(PhysicalSize::new(480, 260));
    let mut row = fixture.rows.row_data(0).unwrap();
    row.title = "Wohnzimmercomputer ".repeat(6).into();
    fixture.rows.set_row_data(0, row);
    fixture.show(SyncPage::List);
    // Without the testing backend, timers go by the real clock and run when a picture is drawn.
    settle(&screen);
    // The mark of the current row is as wide as the list, so leave the list first.
    fixture.press(Key::Tab);
    let pixels = draw(&screen);
    // Nothing is drawn in the outermost columns, so nothing runs out of the window.
    let paper = pixels[0];
    // Allows for the rounding where a rounded corner is blended onto the same colour.
    let is_paper = |p: Rgb8Pixel| {
        p.r.abs_diff(paper.r) < 8 && p.g.abs_diff(paper.g) < 8 && p.b.abs_diff(paper.b) < 8
    };
    for line in pixels.chunks(480) {
        assert!(is_paper(line[0]) && is_paper(line[479]));
    }
    for row in fixture.all(AccessibleRole::ListItem) {
        assert!(row.size().width <= 480.0);
    }
}

/// Names, notes and typed text as a right to left language writes them.
fn right_to_left(fixture: &Fixture) {
    for at in 0..fixture.rows.row_count() {
        let mut row = fixture.rows.row_data(at).unwrap();
        row.title = "\u{645}\u{643}\u{62a}\u{628} \u{645}\u{64a}\u{631}\u{627} (Mac 2)".into();
        fixture.rows.set_row_data(at, row);
    }
    let data = fixture.sheet.global::<Syncing>();
    let mut computer = data.get_computer();
    computer.name =
        "\u{5d4}\u{5de}\u{5d7}\u{5e9}\u{5d1} \u{5e9}\u{5dc} \u{5de}\u{5d9}\u{5e8}\u{5d4}".into();
    data.set_computer(computer);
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

/// PICTURES=<folder> cargo test -p hoardling --test sync_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = std::path::PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();

    for (scheme, name, scale, (width, height), rtl) in VARIANTS {
        for (state, page) in [
            ("off", SyncPage::Off),
            ("list", SyncPage::List),
            ("list-notice", SyncPage::List),
            ("list-empty", SyncPage::List),
            ("computer", SyncPage::Computer),
            ("computer-end", SyncPage::Computer),
            ("forget", SyncPage::Forget),
            ("role", SyncPage::Role),
            ("offering", SyncPage::Offering),
            ("typing", SyncPage::Typing),
            ("failed", SyncPage::Message),
            ("waiting", SyncPage::Message),
            ("send-to", SyncPage::SendTo),
            ("warning", SyncPage::Warning),
            ("sending", SyncPage::Sending),
            ("german", SyncPage::Computer),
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
            let data = fixture.sheet.global::<Syncing>();
            let (lang, peers) = (&fixture.home.lang, &fixture.home.peers);
            let id = &fixture.home.ids[0];
            match state {
                "list-notice" => {
                    let mut reach = Reach::default();
                    let notice = reach
                        .sent(
                            lang,
                            peers,
                            id,
                            Kind::Text,
                            &Err(SendError::NoAnswer),
                            fixture.home.now,
                        )
                        .unwrap();
                    data.set_notice(notice.into());
                }
                "list-empty" => {
                    while fixture.rows.row_count() > 0 {
                        fixture.rows.remove(0);
                    }
                }
                "offering" => offer(&fixture),
                "typing" => {
                    data.set_address("192.168.1".into());
                    data.set_port("49731".into());
                    data.set_code("4827".into());
                    data.set_join_locked(true);
                    if let Typed::Wrong(why) = sync_view::typed_address(lang, "192.168.1.300", &[])
                    {
                        data.set_address("192.168.1.300".into());
                        data.set_address_wrong(why.into());
                    }
                }
                "failed" => {
                    if let PairStep::Failed(why) = sync_view::ended_step(
                        lang,
                        peers,
                        &Err(PairError::Net(SendError::NoAnswer)),
                    ) {
                        data.set_message(why.into());
                    }
                    data.set_again_help(words(lang, "again", ""));
                }
                "waiting" => {
                    if let PairStep::Waiting(what) = sync_view::waiting_step(lang) {
                        data.set_message(what.into());
                    }
                    data.set_busy(true);
                }
                "send-to" => data.set_targets(model(targets(lang, peers, &selection()))),
                "warning" => {
                    let name = [("name", "Mira's MacBook Air")];
                    data.set_warning_to(lang.say("sync.screen.send-to", &name).into());
                    data.set_warning(lang.say("sync.target.unsure-clip", &[]).into());
                }
                "sending" => {
                    data.set_sending(sync_view::sending(lang, peers, id).unwrap().into());
                }
                _ => {}
            }
            if rtl {
                right_to_left(&fixture);
            }
            fixture.show(page);
            settle(&screen);
            if state == "computer-end" {
                let pass = || {
                    for _ in 0..12 {
                        std::thread::sleep(Duration::from_millis(60));
                        draw(&screen);
                    }
                };
                // The page holds its top for a moment after it appeared.
                pass();
                screen.dispatch_event(WindowEvent::PointerScrolled {
                    position: slint::LogicalPosition::new(width / 2.0, height / 2.0),
                    delta_x: 0.0,
                    delta_y: -5000.0,
                });
                pass();
            }
            save(&screen, folder.join(format!("{state}-{name}.png")));
            fixture.sheet.hide().unwrap();
        }
    }
}

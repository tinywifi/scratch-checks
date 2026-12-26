use hoardling_core::{
    Added, Capture, CleanUp, ClipId, Error, Format, GroupId, HotkeyTarget, Limits, Origin, Pin,
    Query, Row, Store,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

const DAY: i64 = 86_400_000;
const NOW: i64 = 1_800_000_000_000;

fn text(s: &str) -> Capture {
    Capture {
        formats: vec![Format {
            name: "text/plain".into(),
            data: s.as_bytes().to_vec(),
        }],
        source_app: Some("notes".into()),
        at: NOW,
        origin: Origin::default(),
    }
}

fn add(store: &mut Store, s: &str) -> ClipId {
    match store.add(&text(s)).unwrap() {
        Added::New(id) => id,
        other => panic!("expected a new clip, got {other:?}"),
    }
}

fn store_with<const N: usize>(texts: [&str; N]) -> (Store, [ClipId; N]) {
    let mut store = Store::in_memory().unwrap();
    let ids = texts.map(|t| add(&mut store, t));
    (store, ids)
}

fn previews(rows: Vec<Row>) -> Vec<String> {
    rows.into_iter().map(|r| r.preview).collect()
}

fn list(store: &Store) -> Vec<String> {
    previews(store.recent(1000, None).unwrap())
}

fn find(store: &Store, input: &str) -> Vec<String> {
    previews(store.search(&query(input), 1000).unwrap())
}

fn query(input: &str) -> Query {
    Query::parse(input, NOW, 0).unwrap()
}

fn row(store: &Store, id: ClipId) -> Row {
    let rows = store.recent(1000, None).unwrap();
    rows.into_iter().find(|r| r.id == id).unwrap()
}

fn expire(store: &mut Store, rule: &Limits, now: i64) {
    while store.expire(rule, now).unwrap() {}
}

// How many clips went.
fn expire_all(store: &mut Store) -> usize {
    let rule = Limits {
        max_clips: Some(0),
        max_age_days: Some(1),
        ..Limits::default()
    };
    let before = list(store).len();
    expire(store, &rule, NOW + 400 * DAY);
    before - list(store).len()
}

fn group_names(store: &Store) -> Vec<String> {
    let groups = store.groups().unwrap();
    groups.into_iter().map(|g| g.name).collect()
}

fn parent_of(store: &Store, id: GroupId) -> Option<GroupId> {
    let groups = store.groups().unwrap();
    groups.into_iter().find(|g| g.id == id).unwrap().parent
}

fn clips_in(store: &Store, id: GroupId) -> u32 {
    let groups = store.groups().unwrap();
    groups.into_iter().find(|g| g.id == id).unwrap().clips
}

#[test]
fn groups_list_parents_first_and_sort_by_name() {
    let mut store = Store::in_memory().unwrap();
    let work = store.add_group(None, "work").unwrap();
    let art = store.add_group(None, "Art").unwrap();
    store.add_group(Some(work), "zeta").unwrap();
    let alpha = store.add_group(Some(work), "Alpha").unwrap();
    store.add_group(Some(alpha), "deep").unwrap();
    store.add_group(Some(art), "ink").unwrap();
    let expected = ["Art", "ink", "work", "Alpha", "deep", "zeta"];
    assert_eq!(group_names(&store), expected);
    assert_eq!(parent_of(&store, alpha), Some(work));

    store.rename_group(alpha, "zz last").unwrap();
    let expected = ["Art", "ink", "work", "zeta", "zz last", "deep"];
    assert_eq!(group_names(&store), expected);
}

#[test]
fn moving_to_a_group_does_not_copy() {
    let (mut store, [a, b, _]) = store_with(["a", "b", "c"]);
    let one = store.add_group(None, "one").unwrap();
    let two = store.add_group(None, "two").unwrap();
    store.set_group(&[a, b], Some(one)).unwrap();
    store.set_group(&[a], Some(two)).unwrap();

    assert_eq!(list(&store), ["c", "b", "a"]);
    assert_eq!(row(&store, a).group, Some(two));
    assert_eq!((clips_in(&store, one), clips_in(&store, two)), (1, 1));
    assert_eq!(find(&store, "in:one"), ["b"]);
    assert_eq!(find(&store, "in:two"), ["a"]);

    store.set_group(&[a], None).unwrap();
    assert_eq!(row(&store, a).group, None);
    assert_eq!(list(&store), ["c", "b", "a"]);
    assert!(find(&store, "in:two").is_empty());
}

#[test]
fn copying_a_grouped_clip_again_leaves_it_in_its_group() {
    let (mut store, [a, _]) = store_with(["a", "b"]);
    let group = store.add_group(None, "one").unwrap();
    store.set_group(&[a], Some(group)).unwrap();
    assert_eq!(store.add(&text("a")).unwrap(), Added::Moved(a));
    assert_eq!(list(&store), ["a", "b"]);
    assert_eq!(row(&store, a).group, Some(group));
}

#[test]
fn group_cannot_move_into_its_child() {
    let mut store = Store::in_memory().unwrap();
    let a = store.add_group(None, "a").unwrap();
    let b = store.add_group(Some(a), "b").unwrap();
    let c = store.add_group(Some(b), "c").unwrap();
    for target in [a, b, c] {
        let err = store.move_group(a, Some(target)).unwrap_err();
        assert!(matches!(err, Error::GroupLoop), "{err}");
    }
    assert_eq!(parent_of(&store, a), None);
}

#[test]
fn two_moves_together_cannot_make_a_loop() {
    let mut store = Store::in_memory().unwrap();
    let a = store.add_group(None, "a").unwrap();
    let b = store.add_group(None, "b").unwrap();
    let c = store.add_group(None, "c").unwrap();
    store.move_group(a, Some(b)).unwrap();
    assert!(store.move_group(b, Some(a)).is_err());
    store.move_group(b, Some(c)).unwrap();
    assert!(store.move_group(c, Some(a)).is_err());
    assert_eq!(group_names(&store), ["c", "b", "a"]);

    store.move_group(a, None).unwrap();
    store.move_group(c, Some(a)).unwrap();
    assert_eq!(group_names(&store), ["a", "c", "b"]);
}

#[test]
fn group_order_does_not_drift() {
    let mut store = Store::in_memory().unwrap();
    let ids: Vec<GroupId> = ["b", "a", "d", "c", "a"]
        .iter()
        .map(|n| store.add_group(None, n).unwrap())
        .collect();
    let ids_in_order = |store: &Store| -> Vec<GroupId> {
        store.groups().unwrap().into_iter().map(|g| g.id).collect()
    };
    let before = ids_in_order(&store);
    for i in 0..200 {
        let (from, to) = (ids[i % 5], ids[(i * 3 + 1) % 5]);
        if from != to {
            store.move_group(from, Some(to)).unwrap();
            store.move_group(from, None).unwrap();
        }
    }
    assert_eq!(ids_in_order(&store), before);
}

#[test]
fn removing_a_group_keeps_its_clips() {
    let (mut store, [a, b, _]) = store_with(["a", "b", "c"]);
    let top = store.add_group(None, "top").unwrap();
    let inner = store.add_group(Some(top), "inner").unwrap();
    store.set_group(&[a], Some(top)).unwrap();
    store.set_group(&[b], Some(inner)).unwrap();

    store.remove_group(top, false).unwrap();
    assert!(store.groups().unwrap().is_empty());
    assert_eq!(list(&store), ["c", "b", "a"]);
    assert_eq!(row(&store, a).group, None);
    // Without its group a clip would be next in line for the usual limits.
    assert_eq!(expire_all(&mut store), 1);
    assert_eq!(list(&store), ["b", "a"]);
}

#[test]
fn removing_a_group_with_its_clips_spares_the_rest() {
    let (mut store, [a, b, _, d]) = store_with(["a", "b", "c", "d"]);
    let top = store.add_group(None, "top").unwrap();
    let inner = store.add_group(Some(top), "inner").unwrap();
    let other = store.add_group(None, "other").unwrap();
    store.set_group(&[a], Some(top)).unwrap();
    store.set_group(&[b], Some(inner)).unwrap();
    store.set_group(&[d], Some(other)).unwrap();

    store.remove_group(top, true).unwrap();
    assert_eq!(group_names(&store), ["other"]);
    assert_eq!(list(&store), ["d", "c"]);
}

#[test]
fn grouped_clips_never_expire() {
    let (mut store, [a, _]) = store_with(["a", "b"]);
    let group = store.add_group(None, "one").unwrap();
    store.set_group(&[a], Some(group)).unwrap();
    assert_eq!(expire_all(&mut store), 1);
    assert_eq!(list(&store), ["a"]);
}

#[test]
fn in_filter_covers_subgroups() {
    let (mut store, [a, b, c, _]) = store_with(["word a", "word b", "word c", "word d"]);
    let top = store.add_group(None, "Работа 1").unwrap();
    let inner = store.add_group(Some(top), "inner").unwrap();
    let deepest = store.add_group(Some(inner), "deepest").unwrap();
    store.set_group(&[a], Some(top)).unwrap();
    store.set_group(&[b], Some(inner)).unwrap();
    store.set_group(&[c], Some(deepest)).unwrap();

    let all = ["word c", "word b", "word a"];
    assert_eq!(find(&store, "in:\"РАБОТА 1\""), all);
    assert_eq!(find(&store, "word in:\"работа 1\""), all);
    assert_eq!(find(&store, "in:\"работа 1\" /word [ab]/"), all[1..]);
    assert_eq!(find(&store, "in:Inner"), all[..2]);
    assert!(find(&store, "in:nowhere").is_empty());
    // The second quote may still be missing.
    assert_eq!(find(&store, "in:\"inner"), all[..2]);
}

#[test]
fn group_path_is_created_once() {
    let mut store = Store::in_memory().unwrap();
    let path = |parts: &[&str]| parts.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    let first = store.group_at(&path(&["work", "notes"])).unwrap();
    assert!(first.is_some());
    assert_eq!(store.group_at(&path(&["work", "notes"])).unwrap(), first);
    let beside = store.group_at(&path(&["work", "Notes"])).unwrap();
    assert_ne!(beside, first);
    store.group_at(&path(&["notes"])).unwrap();
    let mut names = group_names(&store);
    names.sort();
    assert_eq!(names, ["Notes", "notes", "notes", "work"]);
    assert_eq!(store.group_at(&[]).unwrap(), None);
    assert_eq!(store.group_at(&path(&[" ", ""])).unwrap(), None);
}

#[test]
fn bad_group_requests_are_refused() {
    let (mut store, [a]) = store_with(["a"]);
    let group = store.add_group(None, "  one ").unwrap();
    assert_eq!(group_names(&store), ["one"]);
    let gone = GroupId(999);
    assert!(matches!(store.add_group(None, "  "), Err(Error::EmptyName)));
    assert!(matches!(
        store.rename_group(group, ""),
        Err(Error::EmptyName)
    ));
    assert!(matches!(
        store.add_group(Some(gone), "x"),
        Err(Error::Missing)
    ));
    assert!(matches!(store.rename_group(gone, "x"), Err(Error::Missing)));
    assert!(matches!(store.move_group(gone, None), Err(Error::Missing)));
    assert!(matches!(
        store.move_group(group, Some(gone)),
        Err(Error::Missing)
    ));
    assert!(matches!(
        store.set_group(&[a], Some(gone)),
        Err(Error::Missing)
    ));
    assert!(matches!(
        store.remove_group(gone, true),
        Err(Error::Missing)
    ));
    assert_eq!(list(&store), ["a"]);
}

#[test]
fn group_ids_are_never_reused() {
    let mut store = Store::in_memory().unwrap();
    let a = store.add_group(None, "a").unwrap();
    store.remove_group(a, false).unwrap();
    assert_ne!(store.add_group(None, "b").unwrap(), a);
}

fn pins(store: &Store) -> Vec<String> {
    let rows = store.pinned().unwrap();
    rows.into_iter()
        .map(|r| match r.pin.unwrap() {
            Pin::Top => format!("^{}", r.preview),
            Pin::Bottom => format!("_{}", r.preview),
        })
        .collect()
}

#[test]
fn pins_keep_the_order_they_were_given() {
    let (mut store, [a, b, c, d, _]) = store_with(["a", "b", "c", "d", "e"]);
    store.set_pin(&[d], Some(Pin::Bottom)).unwrap();
    store.set_pin(&[c, a], Some(Pin::Top)).unwrap();
    store.set_pin(&[b], Some(Pin::Top)).unwrap();
    assert_eq!(pins(&store), ["^c", "^a", "^b", "_d"]);

    // Pinning again changes nothing, and nor does using the clip.
    store.set_pin(&[c, b], Some(Pin::Top)).unwrap();
    store.touch(b, NOW + 1).unwrap();
    store.add(&text("a")).unwrap();
    assert_eq!(pins(&store), ["^c", "^a", "^b", "_d"]);

    store.set_pin(&[c], Some(Pin::Bottom)).unwrap();
    assert_eq!(pins(&store), ["^a", "^b", "_d", "_c"]);
    store.set_pin(&[a, d], None).unwrap();
    assert_eq!(pins(&store), ["^b", "_c"]);
    assert_eq!(row(&store, a).pin, None);
    assert_eq!(list(&store), ["a", "b", "e", "d", "c"]);
}

#[test]
fn a_pin_moves_to_the_chosen_place() {
    let (mut store, [a, b, c, d]) = store_with(["a", "b", "c", "d"]);
    store.set_pin(&[a, b, c], Some(Pin::Top)).unwrap();
    store.set_pin(&[d], Some(Pin::Bottom)).unwrap();
    store.move_pin(c, 0).unwrap();
    assert_eq!(pins(&store), ["^c", "^a", "^b", "_d"]);
    store.move_pin(c, 1).unwrap();
    assert_eq!(pins(&store), ["^a", "^c", "^b", "_d"]);
    store.move_pin(a, 99).unwrap();
    assert_eq!(pins(&store), ["^c", "^b", "^a", "_d"]);
    store.move_pin(d, 0).unwrap();
    assert_eq!(pins(&store), ["^c", "^b", "^a", "_d"]);
    assert!(matches!(
        store.move_pin(ClipId(999), 0),
        Err(Error::Missing)
    ));
}

#[test]
fn pin_order_does_not_drift() {
    let mut store = Store::in_memory().unwrap();
    let ids: Vec<ClipId> = (0..12).map(|i| add(&mut store, &format!("{i}"))).collect();
    store.set_pin(&ids, Some(Pin::Top)).unwrap();
    let mut expected: Vec<usize> = (0..12).collect();
    let mut n = 7usize;
    for step in 0..1000 {
        n = (n * 31 + 17) % 1009;
        let from = n % expected.len();
        let to = (n / 12) % 13;
        let clip = expected.remove(from);
        if step % 10 == 0 {
            store.set_pin(&[ids[clip]], None).unwrap();
            store.set_pin(&[ids[clip]], Some(Pin::Top)).unwrap();
            expected.push(clip);
        } else {
            store.move_pin(ids[clip], to as u32).unwrap();
            expected.insert(to.min(expected.len()), clip);
        }
        let shown: Vec<String> = expected.iter().map(|i| format!("^{i}")).collect();
        assert_eq!(pins(&store), shown, "after step {step}");
    }
}

#[test]
fn pinned_clips_never_expire() {
    let (mut store, [a, _, c]) = store_with(["a", "b", "c"]);
    store.set_pin(&[a], Some(Pin::Top)).unwrap();
    store.set_pin(&[c], Some(Pin::Bottom)).unwrap();
    assert_eq!(expire_all(&mut store), 1);
    assert_eq!(list(&store), ["c", "a"]);
}

#[test]
fn titles_are_shown_and_searched() {
    let mut store = Store::in_memory().unwrap();
    let image = Capture {
        formats: vec![Format {
            name: "image/png".into(),
            data: b"not really a png".to_vec(),
        }],
        source_app: None,
        at: NOW,
        origin: Origin::default(),
    };
    let Added::New(picture) = store.add(&image).unwrap() else {
        panic!("not new")
    };
    let note = add(&mut store, "some words");
    store.set_title(picture, Some(" Wiring plan ")).unwrap();
    store.set_title(note, Some("Größe")).unwrap();
    assert_eq!(row(&store, picture).title.as_deref(), Some("Wiring plan"));

    for query in [
        "wiring",
        "wi",
        "/^wiring plan$/",
        "wir*plan",
        "kind:image plan",
    ] {
        assert_eq!(find(&store, query), ["Image"], "{query}");
    }
    assert_eq!(find(&store, "GRÖß"), ["some words"]);
    assert_eq!(find(&store, "words"), ["some words"]);
    // The title and the text are two things, not one line.
    assert!(find(&store, "größe some").is_empty());

    store.set_title(picture, Some("Other")).unwrap();
    assert!(find(&store, "wiring").is_empty());
    assert_eq!(find(&store, "other"), ["Image"]);
    store.set_title(picture, Some("  ")).unwrap();
    assert_eq!(row(&store, picture).title, None);
    assert!(find(&store, "other").is_empty());
    assert!(matches!(
        store.set_title(ClipId(999), Some("x")),
        Err(Error::Missing)
    ));
}

#[test]
fn a_title_stays_when_the_clip_is_copied_again() {
    let mut store = Store::in_memory().unwrap();
    let files = |plain: &str| Capture {
        formats: vec![
            Format {
                name: "text/uri-list".into(),
                data: b"file:///home/me/budget.xlsx\r\n".to_vec(),
            },
            Format {
                name: "text/plain".into(),
                data: plain.as_bytes().to_vec(),
            },
        ],
        source_app: None,
        at: NOW,
        origin: Origin::default(),
    };
    let Added::New(id) = store.add(&files("first")).unwrap() else {
        panic!("not new")
    };
    store.set_title(id, Some("Yearly numbers")).unwrap();
    assert_eq!(store.add(&files("second")).unwrap(), Added::Moved(id));
    assert_eq!(row(&store, id).title.as_deref(), Some("Yearly numbers"));
    for query in ["yearly", "second", "budget"] {
        assert_eq!(find(&store, query), ["budget.xlsx"], "{query}");
    }
    assert!(find(&store, "first").is_empty());
}

#[test]
fn a_title_takes_no_room_from_the_text() {
    let mut store = Store::in_memory().unwrap();
    store.set_search_budget(Duration::from_secs(60));
    let end = 256 * 1024;
    let id = add(&mut store, &format!("{} last", "x".repeat(end - 5)));
    store.set_title(id, Some(&"title ".repeat(50))).unwrap();
    for query in ["last", "la", "/last/"] {
        assert_eq!(find(&store, query).len(), 1, "{query}");
    }
}

fn file_holds(path: &Path, needle: &str) -> bool {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let mut bytes = fs::read(path).unwrap();
    bytes.extend(fs::read(wal).unwrap_or_default());
    bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
}

// Removes everything that waits for an undo.
fn purge(store: &mut Store) {
    store.end_undo().unwrap();
    while store.purge_deleted(i64::MAX).unwrap() {}
}

fn clean_up(store: &mut Store) {
    while store.compact(1000).unwrap() != CleanUp::Done {}
}

#[test]
fn a_replaced_title_is_not_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let id = add(&mut store, "some words");
    store.set_title(id, Some("qjzxkwvq")).unwrap();
    assert!(file_holds(&path, "qjzxkwvq"));
    store.set_title(id, Some("fine")).unwrap();
    clean_up(&mut store);
    for part in ["qjzxkwvq", "qjz", "kwv"] {
        assert!(!file_holds(&path, part), "{part} is still in the file");
    }
    assert_eq!(find(&store, "fine"), ["some words"]);
}

#[test]
fn a_hotkey_belongs_to_one_clip_or_group() {
    let (mut store, [a, b]) = store_with(["a", "b"]);
    let group = store.add_group(None, "one").unwrap();
    let (clip, other) = (HotkeyTarget::Clip(a), HotkeyTarget::Clip(b));
    let in_group = HotkeyTarget::Group(group);
    store.set_hotkey(clip, Some("Ctrl+1")).unwrap();
    store.set_hotkey(in_group, Some("Ctrl+2")).unwrap();
    for (target, keys, owner) in [
        (other, "Ctrl+1", clip),
        (other, "Ctrl+2", in_group),
        (in_group, "Ctrl+1", clip),
    ] {
        let err = store.set_hotkey(target, Some(keys)).unwrap_err();
        assert!(matches!(err, Error::HotkeyTaken(o) if o == owner), "{err}");
    }
    let both = [("Ctrl+1".into(), clip), ("Ctrl+2".into(), in_group)];
    assert_eq!(store.hotkeys().unwrap(), both);
    assert_eq!(row(&store, a).hotkey.as_deref(), Some("Ctrl+1"));
    let groups = store.groups().unwrap();
    assert_eq!(groups[0].hotkey.as_deref(), Some("Ctrl+2"));

    store.set_hotkey(clip, Some("Ctrl+1")).unwrap();
    store.set_hotkey(clip, None).unwrap();
    store.set_hotkey(other, Some("Ctrl+1")).unwrap();
    store.remove_group(group, false).unwrap();
    assert_eq!(store.hotkeys().unwrap(), [("Ctrl+1".into(), other)]);
    assert!(matches!(
        store.set_hotkey(in_group, Some("Ctrl+3")),
        Err(Error::Missing)
    ));
}

#[test]
fn clips_with_a_hotkey_never_expire() {
    let (mut store, [a, _]) = store_with(["a", "b"]);
    store
        .set_hotkey(HotkeyTarget::Clip(a), Some("Ctrl+1"))
        .unwrap();
    assert_eq!(expire_all(&mut store), 1);
    assert_eq!(list(&store), ["a"]);
}

fn format(name: &str, data: &str) -> Format {
    Format {
        name: name.into(),
        data: data.as_bytes().to_vec(),
    }
}

#[test]
fn edited_text_replaces_every_format() {
    let mut store = Store::in_memory().unwrap();
    let mut rich = text("old words");
    rich.formats.push(format("text/html", "<b>old words</b>"));
    rich.formats.push(format("text/rtf", "{\\rtf1 old words}"));
    let Added::New(id) = store.add(&rich).unwrap() else {
        panic!("not new")
    };
    add(&mut store, "newer");
    store.set_title(id, Some("name")).unwrap();

    assert_eq!(store.set_text(id, "new words").unwrap(), id);
    assert_eq!(
        store.formats(id).unwrap(),
        [format("text/plain", "new words")]
    );
    assert_eq!(list(&store), ["newer", "new words"]);
    for query in ["new words", "/^new w/", "wo", "name"] {
        assert_eq!(find(&store, query), ["new words"], "{query}");
    }
    for query in ["old", "ol"] {
        assert!(find(&store, query).is_empty(), "{query}");
    }
    assert_eq!(row(&store, id).size, 9);
    // The text counts as copied, so the same copy finds the clip again.
    assert_eq!(store.add(&text("new words")).unwrap(), Added::Moved(id));
    assert!(matches!(
        store.set_text(ClipId(999), "x"),
        Err(Error::Missing)
    ));
}

#[test]
fn editing_into_an_existing_clip_merges() {
    let (mut store, [a, b, c, _]) = store_with(["a", "b", "c", "d"]);
    let group = store.add_group(None, "one").unwrap();
    store.set_pin(&[c, b], Some(Pin::Top)).unwrap();
    store.set_group(&[b], Some(group)).unwrap();
    store.set_title(a, Some("mine")).unwrap();
    store.set_title(b, Some("yours")).unwrap();
    store
        .set_hotkey(HotkeyTarget::Clip(b), Some("Ctrl+1"))
        .unwrap();
    store.set_keep(&[b], true).unwrap();

    assert_eq!(store.set_text(b, "a").unwrap(), a);
    assert_eq!(list(&store), ["d", "c", "a"]);
    assert_eq!(find(&store, "a"), ["a"]);
    assert_eq!(pins(&store), ["^c", "^a"]);
    let merged = row(&store, a);
    assert_eq!(merged.title.as_deref(), Some("mine"));
    assert_eq!(merged.hotkey.as_deref(), Some("Ctrl+1"));
    assert_eq!(merged.group, Some(group));
    assert!(merged.keep);
    assert_eq!(find(&store, "mine"), ["a"]);
    assert!(find(&store, "yours").is_empty());
    assert_eq!(clips_in(&store, group), 1);
}

#[test]
fn an_edit_over_the_size_limit_changes_nothing() {
    let (mut store, [a]) = store_with(["a"]);
    store.set_max_clip_bytes(5);
    assert!(matches!(
        store.set_text(a, "far too long"),
        Err(Error::TooLarge)
    ));
    assert_eq!(find(&store, "a"), ["a"]);
}

#[test]
fn an_edited_picture_replaces_every_format() {
    let mut store = Store::in_memory().unwrap();
    let mut old = text("");
    old.formats = vec![format("image/png", "old"), format("text/html", "<img>")];
    let Added::New(id) = store.add(&old).unwrap() else {
        panic!("not new")
    };
    let mut other = text("");
    other.formats = vec![format("image/png", "other")];
    let Added::New(twin) = store.add(&other).unwrap() else {
        panic!("not new")
    };
    assert_eq!(store.set_image(id, b"new").unwrap(), id);
    assert_eq!(store.formats(id).unwrap(), [format("image/png", "new")]);
    store.set_max_clip_bytes(5);
    assert!(matches!(
        store.set_image(id, b"far too large"),
        Err(Error::TooLarge)
    ));
    assert_eq!(store.formats(id).unwrap(), [format("image/png", "new")]);
    assert_eq!(store.set_image(id, b"other").unwrap(), twin);
    assert!(matches!(store.set_image(id, b"x"), Err(Error::Missing)));
}

#[test]
fn text_from_before_an_edit_is_not_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let id = add(&mut store, "qjzxkwvq");
    store.set_text(id, "fine").unwrap();
    clean_up(&mut store);
    for part in ["qjzxkwvq", "qjz", "kwv"] {
        assert!(!file_holds(&path, part), "{part} is still in the file");
    }
}

#[test]
fn deleted_clips_leave_every_list_at_once() {
    let (mut store, [a, b, c]) = store_with(["word a", "word b", "word c"]);
    let group = store.add_group(None, "one").unwrap();
    for id in [a, b] {
        store.set_group(&[id], Some(group)).unwrap();
        store.set_pin(&[id], Some(Pin::Top)).unwrap();
    }
    store
        .set_hotkey(HotkeyTarget::Clip(a), Some("Ctrl+1"))
        .unwrap();
    store.set_title(a, Some("titled")).unwrap();

    assert_eq!(store.delete(&[a, ClipId(999)]).unwrap(), 1);
    assert_eq!(list(&store), ["word c", "word b"]);
    for query in ["word", "wo", "/word/", "w*d", "kind:text", ""] {
        assert_eq!(find(&store, query), ["word c", "word b"], "{query}");
    }
    assert!(find(&store, "titled").is_empty());
    assert_eq!(find(&store, "in:one"), ["word b"]);
    assert_eq!(pins(&store), ["^word b"]);
    assert_eq!(clips_in(&store, group), 1);
    assert!(store.hotkeys().unwrap().is_empty());
    assert!(store.formats(a).unwrap().is_empty());

    // Nothing but an undo or a new copy may bring it back.
    store.touch(a, NOW + 5).unwrap();
    store.set_keep(&[a], true).unwrap();
    store.set_pin(&[a], Some(Pin::Bottom)).unwrap();
    store.set_group(&[a], None).unwrap();
    assert!(matches!(store.set_title(a, None), Err(Error::Missing)));
    assert!(matches!(store.set_text(a, "x"), Err(Error::Missing)));
    assert!(matches!(store.move_pin(a, 0), Err(Error::Missing)));
    assert!(matches!(
        store.set_hotkey(HotkeyTarget::Clip(a), Some("F1")),
        Err(Error::Missing)
    ));
    assert_eq!(store.delete(&[a]).unwrap(), 0);
    assert_eq!(list(&store), ["word c", "word b"]);
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(list(&store), ["word c", "word b", "word a"]);
    let back = row(&store, a);
    assert_eq!((back.keep, back.group), (false, Some(group)));
    assert_eq!(row(&store, c).group, None);
}

#[test]
fn undo_brings_back_everything_about_a_clip() {
    let (mut store, [a, b, c, d]) = store_with(["word a", "word b", "word c", "word d"]);
    let group = store.add_group(None, "one").unwrap();
    store.set_pin(&[a, b, c, d], Some(Pin::Top)).unwrap();
    store.set_group(&[b], Some(group)).unwrap();
    store.set_title(b, Some("titled")).unwrap();
    store
        .set_hotkey(HotkeyTarget::Clip(b), Some("Ctrl+1"))
        .unwrap();
    let before = store.recent(10, None).unwrap();

    assert_eq!(store.delete(&[b, c]).unwrap(), 2);
    assert_eq!(pins(&store), ["^word a", "^word d"]);
    assert_eq!(store.undo_delete().unwrap(), Some(2));
    assert_eq!(store.recent(10, None).unwrap(), before);
    assert_eq!(pins(&store), ["^word a", "^word b", "^word c", "^word d"]);
    assert_eq!(find(&store, "titled"), ["word b"]);
    assert_eq!(find(&store, "in:one"), ["word b"]);
    assert_eq!(store.hotkeys().unwrap().len(), 1);
    assert_eq!(store.formats(b).unwrap(), text("word b").formats);
}

#[test]
fn each_delete_is_one_undo_step() {
    let (mut store, [a, b, c, d]) = store_with(["a", "b", "c", "d"]);
    store.delete(&[a]).unwrap();
    store.delete(&[b, d]).unwrap();
    store.delete(&[c]).unwrap();
    assert!(list(&store).is_empty());
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(list(&store), ["c"]);
    assert_eq!(store.undo_delete().unwrap(), Some(2));
    assert_eq!(list(&store), ["d", "c", "b"]);
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(store.undo_delete().unwrap(), None);
    assert_eq!(list(&store), ["d", "c", "b", "a"]);
}

#[test]
fn a_clip_copied_after_a_delete_stays_on_top_after_the_undo() {
    let (mut store, [_, b]) = store_with(["a", "b"]);
    store.delete(&[b]).unwrap();
    add(&mut store, "c");
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(list(&store), ["c", "b", "a"]);
}

#[test]
fn pins_moved_while_a_clip_was_deleted_leave_it_its_place() {
    let (mut store, [a, b, c, d]) = store_with(["a", "b", "c", "d"]);
    store.set_pin(&[a, b, c, d], Some(Pin::Top)).unwrap();
    store.delete(&[b]).unwrap();
    store.move_pin(d, 1).unwrap();
    assert_eq!(pins(&store), ["^a", "^d", "^c"]);
    store.undo_delete().unwrap();
    assert_eq!(pins(&store), ["^a", "^b", "^d", "^c"]);
}

#[test]
fn copying_a_deleted_clip_again_brings_it_back() {
    let (mut store, [a, b, _]) = store_with(["a", "b", "c"]);
    store.set_title(a, Some("titled")).unwrap();
    store.delete(&[a, b]).unwrap();
    assert_eq!(store.add(&text("a")).unwrap(), Added::Restored(a));
    assert_eq!(list(&store), ["a", "c"]);
    assert_eq!(find(&store, "titled"), ["a"]);
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(list(&store), ["a", "c", "b"]);
    purge(&mut store);
    assert_eq!(list(&store), ["a", "c", "b"]);
}

#[test]
fn a_clip_copied_again_does_not_return_to_a_removed_group() {
    for arrives in [false, true] {
        let (mut store, [a]) = store_with(["a"]);
        let group = store.add_group(None, "one").unwrap();
        store.set_group(&[a], Some(group)).unwrap();
        store.remove_group(group, true).unwrap();
        if arrives {
            store.add_received(&received("a"), "desk").unwrap();
        } else {
            store.add(&text("a")).unwrap();
        }
        assert_eq!(row(&store, a).group, None);
        purge(&mut store);
        assert_eq!(list(&store), ["a"]);
    }
}

#[test]
fn a_clip_copied_again_out_of_a_removed_group_is_kept_instead() {
    for arrives in [false, true] {
        let (mut store, [a, b, c]) = store_with(["a", "b", "c"]);
        let [gone, there] = ["gone", "there"].map(|name| store.add_group(None, name).unwrap());
        store.set_group(&[a], Some(gone)).unwrap();
        store.set_group(&[b], Some(there)).unwrap();
        store.remove_group(gone, true).unwrap();
        store.delete(&[b, c]).unwrap();
        for name in ["a", "b", "c"] {
            if arrives {
                store.add_received(&received(name), "desk").unwrap();
            } else {
                store.add(&text(name)).unwrap();
            }
        }
        // As after a copy that is marked as private a moment later.
        store.delete(&[a]).unwrap();
        while store.undo_delete().unwrap().is_some() {}
        let of = |id| (row(&store, id).group, row(&store, id).keep);
        assert_eq!(of(a), (None, true));
        assert_eq!(of(b), (Some(there), false));
        assert_eq!(of(c), (None, false));
    }
}

#[test]
fn undo_brings_back_a_group_removed_with_its_clips() {
    let (mut store, [a, b, c]) = store_with(["a", "b", "c"]);
    let top = store.add_group(None, "top").unwrap();
    let inner = store.add_group(Some(top), "inner").unwrap();
    store.set_group(&[a, c], Some(top)).unwrap();
    store.set_group(&[b], Some(inner)).unwrap();
    store
        .set_hotkey(HotkeyTarget::Group(inner), Some("Ctrl+1"))
        .unwrap();
    let before = store.groups().unwrap();
    store.delete(&[c]).unwrap();
    store.remove_group(top, true).unwrap();

    assert!(store.groups().unwrap().is_empty());
    assert!(store.hotkeys().unwrap().is_empty());
    assert!(find(&store, "in:inner").is_empty());
    assert!(matches!(
        store.add_group(Some(top), "x"),
        Err(Error::Missing)
    ));
    let path = ["top".to_string()];
    let fresh = store.group_at(&path).unwrap().unwrap();
    assert_ne!(fresh, top);
    store.remove_group(fresh, false).unwrap();

    assert_eq!(store.undo_delete().unwrap(), Some(2));
    assert_eq!(find(&store, "in:top"), ["b", "a"]);
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(store.groups().unwrap(), before);
}

#[test]
fn a_hotkey_given_away_does_not_come_back_with_an_undo() {
    let (mut store, [a, b]) = store_with(["a", "b"]);
    let (first, second) = (HotkeyTarget::Clip(a), HotkeyTarget::Clip(b));
    store.set_hotkey(first, Some("Ctrl+1")).unwrap();
    store.delete(&[a]).unwrap();
    store.set_hotkey(second, Some("Ctrl+1")).unwrap();
    store.undo_delete().unwrap();
    assert_eq!(store.hotkeys().unwrap(), [("Ctrl+1".into(), second)]);
    assert_eq!(row(&store, a).hotkey, None);
}

#[test]
fn editing_into_a_deleted_clip_keeps_the_edited_one() {
    let (mut store, [a, b]) = store_with(["a", "b"]);
    store.delete(&[b]).unwrap();
    assert_eq!(store.set_text(a, "b").unwrap(), a);
    assert_eq!(list(&store), ["b"]);
    assert_eq!(store.undo_delete().unwrap(), None);
    assert_eq!(find(&store, "b"), ["b"]);
}

#[test]
fn deleted_now_cannot_be_undone() {
    let (mut store, [a, b, c]) = store_with(["a", "b", "c"]);
    store.delete(&[a, c]).unwrap();
    assert_eq!(store.delete_now(&[a, b]).unwrap(), 2);
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(list(&store), ["c"]);
}

#[test]
fn purged_text_is_not_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let mut copied = from_page(
        "the word is qjzxkwvq kzvwqyjx",
        "Vault zqvjwxky",
        "https://x.example/wqzjvkyx",
    );
    copied.formats.push(format("text/html", "<b>yxqkwzjv</b>"));
    let cleaned = "the word is qjzxkwvq";
    let Added::New(id) = store.add_cleaned(&copied, cleaned).unwrap() else {
        panic!("not new")
    };
    store.set_title(id, Some("bank vzqxjkyw")).unwrap();
    for i in 0..50 {
        add(&mut store, &format!("filler {i}"));
    }
    let secrets = [
        "qjzxkwvq", "vzqxjkyw", "zqvjwxky", "wqzjvkyx", "kzvwqyjx", "yxqkwzjv", "jzx", "qxj",
    ];
    for part in secrets {
        assert!(file_holds(&path, part), "{part}");
    }
    store.delete(&[id]).unwrap();
    purge(&mut store);
    clean_up(&mut store);
    for part in secrets {
        assert!(!file_holds(&path, part), "{part} is still in the file");
    }
}

// Every search has to find exactly the clips of the list that hold the word.
fn check_list_and_search_agree(store: &Store, words: &[&str]) {
    let rows = store.recent(1000, None).unwrap();
    assert_eq!(store.search(&query(""), 1000).unwrap(), rows);
    let content: Vec<(ClipId, String)> = rows
        .into_iter()
        .map(|r| {
            let body = store.formats(r.id).unwrap().remove(0).data;
            let title = r.title.unwrap_or_default();
            (r.id, format!("{title}\n{}", String::from_utf8_lossy(&body)))
        })
        .collect();
    for word in words {
        let holds = content.iter().filter(|(_, text)| text.contains(word));
        let expected: Vec<ClipId> = holds.map(|(id, _)| *id).collect();
        for input in [word.to_string(), word[..2].to_string(), format!("/{word}/")] {
            let found = store.search(&query(&input), 1000).unwrap();
            let found: Vec<ClipId> = found.iter().map(|r| r.id).collect();
            assert_eq!(found, expected, "{input}");
        }
    }
}

#[test]
fn list_and_search_agree_after_every_change() {
    let words = ["abab", "cdcd", "efef", "ghgh"];
    let mut store = Store::in_memory().unwrap();
    store.set_search_budget(Duration::from_secs(60));
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut pick = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for _ in 0..400 {
        let body = format!("{} {}", words[pick(4)], words[pick(4)]);
        let rows = store.recent(1000, None).unwrap();
        let some = (!rows.is_empty()).then(|| rows[pick(rows.len())].id);
        match (pick(10), some) {
            (0..=2, _) | (_, None) => {
                store.add(&text(&body)).unwrap();
            }
            (3, Some(id)) => assert_eq!(store.delete(&[id]).unwrap(), 1),
            (4, _) => {
                store.undo_delete().unwrap();
            }
            (5, Some(id)) => {
                let merged = store.set_text(id, &body).unwrap();
                assert_eq!(store.formats(merged).unwrap(), text(&body).formats);
            }
            (6, Some(id)) => store.set_title(id, Some(words[pick(4)])).unwrap(),
            (7, _) => {
                store.add_cleaned(&text(&body), words[pick(4)]).unwrap();
            }
            (8, Some(id)) => {
                store.restore_original(id).unwrap();
            }
            _ => purge(&mut store),
        }
        check_list_and_search_agree(&store, &words);
    }
}

#[test]
fn buffers_hold_every_format_apart_from_the_history() {
    let (mut store, [_]) = store_with(["a"]);
    let rich = [
        format("text/plain", "one"),
        format("text/html", "<b>one</b>"),
    ];
    assert!(store.buffer(1).unwrap().is_empty());
    store.set_buffer(1, &rich).unwrap();
    store
        .set_buffer(3, &[format("text/plain", "three")])
        .unwrap();
    assert_eq!(store.buffer(1).unwrap(), rich);
    assert!(store.buffer(2).unwrap().is_empty());
    assert_eq!(list(&store), ["a"]);
    assert!(find(&store, "three").is_empty());

    store.set_buffer(1, &rich[..1]).unwrap();
    assert_eq!(store.buffer(1).unwrap(), rich[..1]);
    store.set_buffer(1, &[]).unwrap();
    assert!(store.buffer(1).unwrap().is_empty());
    assert_eq!(store.buffer(3).unwrap().len(), 1);

    for slot in [0, 4, 255] {
        assert!(matches!(store.buffer(slot), Err(Error::NoSuchBuffer(s)) if s == slot));
        assert!(matches!(
            store.set_buffer(slot, &rich),
            Err(Error::NoSuchBuffer(_))
        ));
    }
    store.set_max_clip_bytes(4);
    assert!(matches!(store.set_buffer(3, &rich), Err(Error::TooLarge)));
    assert_eq!(store.buffer(3).unwrap().len(), 1);
}

#[test]
fn a_replaced_buffer_is_not_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    store
        .set_buffer(2, &[format("text/plain", "qjzxkwvq")])
        .unwrap();
    assert!(file_holds(&path, "qjzxkwvq"));
    store
        .set_buffer(2, &[format("text/plain", "fine")])
        .unwrap();
    clean_up(&mut store);
    assert!(!file_holds(&path, "qjzxkwvq"));
    drop(store);
    let store = Store::open(&path).unwrap().store;
    assert_eq!(store.buffer(2).unwrap(), [format("text/plain", "fine")]);
}

#[test]
fn around_shows_neighbours_in_order() {
    let (mut store, [a, b, c, d, e]) = store_with(["a", "b", "c", "d", "e"]);
    let around = |store: &Store, id, n| previews(store.around(id, n).unwrap());
    assert_eq!(around(&store, c, 1), ["d", "c", "b"]);
    assert_eq!(around(&store, c, 9), ["e", "d", "c", "b", "a"]);
    assert_eq!(around(&store, c, 0), ["c"]);
    assert_eq!(around(&store, e, 2), ["e", "d", "c"]);
    assert_eq!(around(&store, a, 2), ["c", "b", "a"]);

    store.delete(&[b, d]).unwrap();
    assert_eq!(around(&store, c, 1), ["e", "c", "a"]);
    assert!(store.around(b, 1).unwrap().is_empty());
    assert_eq!(store.row(b).unwrap(), None);
    assert_eq!(store.row(c).unwrap(), Some(row(&store, c)));
    store.undo_delete().unwrap();
    assert_eq!(around(&store, b, 1), ["c", "b", "a"]);
}

fn from_page(s: &str, window: &str, page: &str) -> Capture {
    Capture {
        origin: Origin {
            window_title: Some(window.into()),
            page_address: Some(page.into()),
        },
        ..text(s)
    }
}

#[test]
fn details_tell_where_a_clip_came_from() {
    let mut store = Store::in_memory().unwrap();
    let first = from_page("a", "Inbox", "https://mail.example/1");
    let Added::New(id) = store.add(&first).unwrap() else {
        panic!("not new")
    };
    let details = store.details(id).unwrap().unwrap();
    assert_eq!(details.origin, first.origin);
    assert_eq!(details.created_at, NOW);

    let mut again = from_page("a", "Drafts", "https://mail.example/2");
    again.at = NOW + 5;
    store.add(&again).unwrap();
    let details = store.details(id).unwrap().unwrap();
    assert_eq!(details.origin, again.origin);
    assert_eq!(details.created_at, NOW);

    // The newest copy counts, also when nothing is known about it.
    store.add(&text("a")).unwrap();
    let details = store.details(id).unwrap().unwrap();
    assert_eq!(details.origin, Origin::default());

    store.delete(&[id]).unwrap();
    assert_eq!(store.details(id).unwrap(), None);
    assert_eq!(store.details(ClipId(999)).unwrap(), None);
}

fn received(s: &str) -> Capture {
    Capture {
        source_app: None,
        ..text(s)
    }
}

#[test]
fn a_received_clip_tells_who_sent_it_until_it_is_copied_here() {
    let mut store = Store::in_memory().unwrap();
    let sender = |store: &Store, id| store.details(id).unwrap().unwrap().received_from;
    let Added::New(id) = store.add_received(&received("one a"), "desk").unwrap() else {
        panic!("not new")
    };
    assert_eq!(sender(&store, id).as_deref(), Some("desk"));
    assert_eq!(row(&store, id).source_app, None);
    assert_eq!(find(&store, "one"), ["one a"]);
    let again = store.add_received(&received("one a"), "laptop").unwrap();
    assert_eq!(again, Added::Moved(id));
    assert_eq!(sender(&store, id).as_deref(), Some("desk"));

    assert_eq!(store.add(&text("one a")).unwrap(), Added::Moved(id));
    assert_eq!(sender(&store, id), None);
    assert_eq!(row(&store, id).source_app.as_deref(), Some("notes"));

    let Added::New(id) = store.add_received(&received("two"), "desk").unwrap() else {
        panic!("not new")
    };
    let cleaned = store.add_cleaned(&text("two?spy=1"), "two").unwrap();
    assert_eq!(cleaned, Added::Moved(id));
    assert_eq!(sender(&store, id), None);
}

#[test]
fn a_clip_that_arrives_again_only_moves_to_the_top() {
    let mut store = Store::in_memory().unwrap();
    let Added::New(id) = store.add_cleaned(&rich_link(), "see x").unwrap() else {
        panic!("not new")
    };
    store.set_title(id, Some("titled")).unwrap();
    store.set_keep(&[id], true).unwrap();
    add(&mut store, "b");
    let before = row(&store, id);
    let rest = |store: &Store| {
        let original = store.original(id).unwrap();
        (
            store.details(id).unwrap(),
            store.formats(id).unwrap(),
            original,
        )
    };
    let rest_before = rest(&store);
    let mut arrived = received("see x");
    arrived.formats.push(format("text/html", "<b>see x</b>"));
    for (at, deleted) in [(NOW + 5, false), (NOW + 6, true)] {
        if deleted {
            store.delete(&[id]).unwrap();
        }
        arrived.at = at;
        let added = store.add_received(&arrived, "desk").unwrap();
        let as_what = if deleted {
            Added::Restored
        } else {
            Added::Moved
        };
        assert_eq!(added, as_what(id));
        assert_eq!(list(&store), ["see x", "b"]);
        let after = row(&store, id);
        let expected = Row {
            seq: after.seq,
            used_at: at,
            ..before.clone()
        };
        assert_eq!(after, expected);
        assert_eq!(rest(&store), rest_before);
        assert_eq!(store.undo_delete().unwrap(), None);
    }
}

const NO_LIMITS: Limits = Limits {
    max_clips: None,
    max_age_days: None,
    max_total_bytes: None,
    kind_age_days: Vec::new(),
};

#[test]
fn own_expiry_beats_keep() {
    let (mut store, ids) = store_with(["a", "b", "c", "d", "e", "f"]);
    let [a, b, c, d, e, _] = ids;
    let group = store.add_group(None, "one").unwrap();
    store.set_keep(&[a], true).unwrap();
    store.set_pin(&[b], Some(Pin::Top)).unwrap();
    store.set_group(&[c], Some(group)).unwrap();
    store
        .set_hotkey(HotkeyTarget::Clip(d), Some("Ctrl+1"))
        .unwrap();
    store.set_expires_at(&ids, Some(NOW + 10)).unwrap();
    store.set_expires_at(&[e], None).unwrap();
    store.delete(&[a]).unwrap();

    expire(&mut store, &NO_LIMITS, NOW + 9);
    assert_eq!(list(&store), ["f", "e", "d", "c", "b"]);
    expire(&mut store, &NO_LIMITS, NOW + 10);
    assert_eq!(list(&store), ["e"]);
    // Such a clip has to be gone, so an undo does not bring it back.
    assert_eq!(store.undo_delete().unwrap(), None);
}

#[test]
fn an_expired_clip_does_not_count_toward_the_limit() {
    let (mut store, [_, _, c]) = store_with(["a", "b", "c"]);
    store.set_expires_at(&[c], Some(NOW)).unwrap();
    let rule = Limits {
        max_clips: Some(2),
        max_age_days: None,
        ..Limits::default()
    };
    expire(&mut store, &rule, NOW);
    assert_eq!(list(&store), ["b", "a"]);
}

#[test]
fn next_expiry_is_none_without_one() {
    let (mut store, [a, b, _]) = store_with(["a", "b", "c"]);
    assert_eq!(store.next_expiry().unwrap(), None);
    store.set_expires_at(&[a], Some(NOW + 20)).unwrap();
    store.set_expires_at(&[b], Some(NOW + 10)).unwrap();
    assert_eq!(store.next_expiry().unwrap(), Some(NOW + 10));
    store.set_expires_at(&[b], None).unwrap();
    assert_eq!(store.next_expiry().unwrap(), Some(NOW + 20));
    expire(&mut store, &NO_LIMITS, NOW + 20);
    assert_eq!(store.next_expiry().unwrap(), None);
}

#[test]
fn marks_stay_when_the_clip_is_copied_again() {
    let (mut store, [a, b]) = store_with(["a", "b"]);
    let marks = |store: &Store, id| {
        let details = store.details(id).unwrap().unwrap();
        (details.expires_at, details.wipe_after_paste)
    };
    assert_eq!(marks(&store, a), (None, false));
    store.set_expires_at(&[a], Some(NOW + 10)).unwrap();
    store.set_wipe_after_paste(&[a], true).unwrap();
    store.add(&text("a")).unwrap();
    assert_eq!(marks(&store, a), (Some(NOW + 10), true));

    // The stricter mark wins when two clips become one.
    store.set_expires_at(&[b], Some(NOW + 20)).unwrap();
    assert_eq!(store.set_text(a, "b").unwrap(), b);
    assert_eq!(marks(&store, b), (Some(NOW + 10), true));
    store.set_wipe_after_paste(&[b], false).unwrap();
    assert_eq!(marks(&store, b), (Some(NOW + 10), false));
}

fn rich_link() -> Capture {
    let mut link = from_page("see x.example/?id=1&spy=qjzxkwvq", "Inbox", "https://a.b/");
    link.formats
        .push(format("text/html", "<a href='?spy=vzqxjkyw'>see x</a>"));
    link
}

const CLEAN: &str = "see x.example/?id=1";

#[test]
fn cleaned_clip_pastes_only_clean_text() {
    let mut store = Store::in_memory().unwrap();
    let Added::New(id) = store.add_cleaned(&rich_link(), CLEAN).unwrap() else {
        panic!("not new")
    };
    assert_eq!(store.formats(id).unwrap(), [format("text/plain", CLEAN)]);
    assert_eq!(store.original(id).unwrap(), rich_link().formats);
    let shown = row(&store, id);
    assert_eq!(shown.preview, CLEAN);
    assert_eq!(shown.source_app.as_deref(), Some("notes"));
    let details = store.details(id).unwrap().unwrap();
    assert!(details.has_original);
    assert_eq!(details.origin, rich_link().origin);

    store.delete(&[id]).unwrap();
    assert!(store.original(id).unwrap().is_empty());
}

#[test]
fn search_does_not_find_the_original_text() {
    let mut store = Store::in_memory().unwrap();
    store.add_cleaned(&rich_link(), CLEAN).unwrap();
    for query in ["spy=qjzxkwvq", "py", "/spy/", "s*py="] {
        assert!(find(&store, query).is_empty(), "{query}");
    }
    for query in ["see x", "se", "/id=1$/", "x*id"] {
        assert_eq!(find(&store, query), [CLEAN], "{query}");
    }
}

#[test]
fn original_comes_back_whole() {
    let mut store = Store::in_memory().unwrap();
    let Added::New(id) = store.add_cleaned(&rich_link(), CLEAN).unwrap() else {
        panic!("not new")
    };
    assert_eq!(store.restore_original(id).unwrap(), id);
    assert_eq!(store.formats(id).unwrap(), rich_link().formats);
    assert!(store.original(id).unwrap().is_empty());
    assert!(!store.details(id).unwrap().unwrap().has_original);
    let whole = "see x.example/?id=1&spy=qjzxkwvq";
    assert_eq!(list(&store), [whole]);
    assert_eq!(find(&store, "spy"), [whole]);
    assert_eq!(find(&store, "sp"), [whole]);

    // Nothing left to restore, so nothing changes.
    assert_eq!(store.restore_original(id).unwrap(), id);
    assert_eq!(store.formats(id).unwrap(), rich_link().formats);
    assert!(matches!(
        store.restore_original(ClipId(999)),
        Err(Error::Missing)
    ));
}

#[test]
fn an_original_restored_into_an_existing_clip_merges() {
    let mut store = Store::in_memory().unwrap();
    let plain = add(&mut store, "see x.example/?id=1&spy=qjzxkwvq");
    let Added::New(id) = store.add_cleaned(&rich_link(), CLEAN).unwrap() else {
        panic!("not new")
    };
    add(&mut store, "newer");
    assert_eq!(store.restore_original(id).unwrap(), plain);
    assert_eq!(store.formats(plain).unwrap(), rich_link().formats);
    assert_eq!(list(&store), ["newer", "see x.example/?id=1&spy=qjzxkwvq"]);
    assert_eq!(find(&store, "id=1").len(), 1);
}

#[test]
fn same_copy_cleaned_twice_is_one_clip() {
    let mut store = Store::in_memory().unwrap();
    let Added::New(id) = store.add_cleaned(&rich_link(), CLEAN).unwrap() else {
        panic!("not new")
    };
    add(&mut store, "newer");
    let again = store.add_cleaned(&rich_link(), CLEAN).unwrap();
    assert_eq!(again, Added::Moved(id));
    assert_eq!(list(&store), [CLEAN, "newer"]);
    assert_eq!(store.original(id).unwrap(), rich_link().formats);

    // The clean text copied as such has nothing to restore.
    assert_eq!(store.add(&text(CLEAN)).unwrap(), Added::Moved(id));
    assert!(store.original(id).unwrap().is_empty());
}

#[test]
fn an_edit_leaves_no_original_behind() {
    let mut store = Store::in_memory().unwrap();
    let Added::New(id) = store.add_cleaned(&rich_link(), CLEAN).unwrap() else {
        panic!("not new")
    };
    store.set_text(id, "edited").unwrap();
    assert!(store.original(id).unwrap().is_empty());
    assert_eq!(row(&store, id).size, 6);
}

#[test]
fn size_counts_both_sets() {
    let mut store = Store::in_memory().unwrap();
    let copied = text("12345678");
    let Added::New(id) = store.add_cleaned(&copied, "1234").unwrap() else {
        panic!("not new")
    };
    assert_eq!(row(&store, id).size, 12);
    store.restore_original(id).unwrap();
    assert_eq!(row(&store, id).size, 8);

    store.set_max_clip_bytes(10);
    let over = store.add_cleaned(&copied, "123").unwrap();
    assert_eq!(over, Added::TooLarge);
    let fits = store.add_cleaned(&copied, "12").unwrap();
    assert!(matches!(fits, Added::New(_)));
}

#[test]
fn a_copy_with_nothing_to_clean_is_stored_as_it_is() {
    let mut store = Store::in_memory().unwrap();
    let files = Capture {
        formats: vec![
            format("text/uri-list", "file:///home/me/a.txt\r\n"),
            format("text/plain", "/home/me/a.txt"),
        ],
        ..text("")
    };
    let raw = Capture {
        formats: vec![Format {
            name: "text/plain".into(),
            data: b"ab\xffcd".to_vec(),
        }],
        ..text("")
    };
    for (copied, cleaned) in [
        (text("same"), "same"),
        (text("only trackers"), " \n"),
        (files, "a.txt"),
        (raw, "abcd"),
    ] {
        let Added::New(id) = store.add_cleaned(&copied, cleaned).unwrap() else {
            panic!("not new")
        };
        assert_eq!(store.formats(id).unwrap(), copied.formats);
        assert!(store.original(id).unwrap().is_empty());
    }
}

#[test]
fn a_template_mark_stays_with_the_clip() {
    let (mut store, [a, b]) = store_with(["a", "b"]);
    let template = |store: &Store, id| store.details(id).unwrap().unwrap().template;
    assert!(!template(&store, a));
    store.set_template(a, true).unwrap();
    store.add(&text("a")).unwrap();
    assert!(template(&store, a));
    assert!(row(&store, a).template && !row(&store, b).template);
    assert_eq!(store.set_text(a, "Dear {name}").unwrap(), a);
    assert!(template(&store, a));
    assert_eq!(store.set_text(a, "b").unwrap(), b);
    assert!(template(&store, b));
    store.set_template(b, false).unwrap();
    assert!(!template(&store, b));
    assert!(matches!(store.set_template(a, true), Err(Error::Missing)));
}

#[test]
fn many_clips_are_kept_in_one_step() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|t| add(&mut store, t));
    store.delete(&[b]).unwrap();
    store.set_keep(&[a, b, ClipId(999), c], true).unwrap();
    assert_eq!(find(&store, "is:kept"), ["c", "a"]);
    store.undo_delete().unwrap();
    assert_eq!(find(&store, "is:kept"), ["c", "a"]);
    store.set_keep(&[], false).unwrap();
    store.set_keep(&[a, d], false).unwrap();
    assert_eq!(find(&store, "is:kept"), ["c"]);

    // All or nothing, so it is one transaction.
    let side = rusqlite::Connection::open(&path).unwrap();
    side.execute_batch(&format!(
        "CREATE TRIGGER stop BEFORE UPDATE OF keep ON clips WHEN NEW.id = {}
         BEGIN SELECT RAISE(ABORT, 'stop'); END",
        d.0
    ))
    .unwrap();
    store.set_keep(&[a, b, d], true).unwrap_err();
    assert_eq!(find(&store, "is:kept"), ["c"]);
}

fn store_with_protected_clips() -> Store {
    let (mut store, [a, b, c, d, e, _]) = store_with(["a", "b", "c", "d", "e", "f"]);
    let group = store.add_group(None, "one").unwrap();
    store.set_keep(&[a], true).unwrap();
    store.set_pin(&[b], Some(Pin::Bottom)).unwrap();
    store.set_group(&[c], Some(group)).unwrap();
    store
        .set_hotkey(HotkeyTarget::Clip(d), Some("Ctrl+1"))
        .unwrap();
    // Neither a title nor an expiry time of its own protects a clip.
    store.set_title(e, Some("titled")).unwrap();
    store.set_expires_at(&[e], Some(i64::MAX)).unwrap();
    store
}

#[test]
fn clear_spares_what_expiry_spares() {
    let mut cleared = store_with_protected_clips();
    let mut expired = store_with_protected_clips();
    assert_eq!(cleared.clear_history().unwrap(), 2);
    assert_eq!(expire_all(&mut expired), 2);
    assert_eq!(list(&cleared), ["d", "c", "b", "a"]);
    assert_eq!(list(&cleared), list(&expired));
}

#[test]
fn clear_is_one_undo_step() {
    let mut store = store_with_protected_clips();
    let before = store.recent(10, None).unwrap();
    store.delete(&[before[0].id]).unwrap();
    assert_eq!(store.clear_history().unwrap(), 1);
    assert_eq!(store.clear_history().unwrap(), 0);
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(find(&store, "titled"), ["e"]);
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(store.recent(10, None).unwrap(), before);
}

#[test]
fn the_numbers_for_the_questions_before_a_clear_match_what_goes() {
    let mut store = store_with_protected_clips();
    assert_eq!(store.clearable().unwrap(), 2);
    assert_eq!(store.deleted_waiting().unwrap(), 0);
    assert_eq!(store.clips().unwrap(), 6);
    let kept = store.pinned().unwrap()[0].id;
    store.delete(&[kept]).unwrap();
    assert_eq!(store.clear_history().unwrap(), 2);
    assert_eq!(store.clearable().unwrap(), 0);
    assert_eq!(store.deleted_waiting().unwrap(), 3);
    assert_eq!(store.clips().unwrap(), 3);

    store.undo_delete().unwrap();
    assert_eq!(store.clearable().unwrap(), 2);
    assert_eq!(store.deleted_waiting().unwrap(), 1);
    // Out of reach of an undo, but still in the file.
    store.end_undo().unwrap();
    assert_eq!(store.deleted_waiting().unwrap(), 1);
    purge(&mut store);
    assert_eq!(store.deleted_waiting().unwrap(), 0);
    assert_eq!(store.clips().unwrap(), 5);
}

#[test]
fn a_deleted_group_without_clips_is_still_in_the_file_too() {
    let mut store = Store::in_memory().unwrap();
    let group = store.add_group(None, "Divorce").unwrap();
    store.remove_group(group, true).unwrap();
    assert_eq!(store.deleted_waiting().unwrap(), 1);
    store.end_undo().unwrap();
    purge(&mut store);
    assert_eq!(store.deleted_waiting().unwrap(), 0);
}

// Marks look like ZQ00000042, so every one left in the file can be found.
fn marks_in(bytes: &[u8]) -> BTreeSet<String> {
    bytes
        .windows(10)
        .filter(|w| w.starts_with(b"ZQ") && w[2..].iter().all(u8::is_ascii_digit))
        .map(|w| String::from_utf8_lossy(w).into_owned())
        .collect()
}

#[test]
fn nothing_removed_is_left_in_the_file_after_many_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut pick = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let mut made = 0;
    let mut mark = |filler: usize| {
        made += 1;
        format!("ZQ{made:08} {}", "lorem ".repeat(filler))
    };
    for _ in 0..1500 {
        let rows = store.recent(1000, None).unwrap();
        let some = (!rows.is_empty()).then(|| rows[pick(rows.len())].id);
        match (pick(13), some) {
            (0..=3, _) | (_, None) => {
                let mut copied = from_page(&mark(pick(300)), &mark(pick(20)), &mark(pick(9)));
                copied.formats.push(format("text/html", &mark(pick(900))));
                store.add_cleaned(&copied, &mark(pick(100))).unwrap();
            }
            (4..=5, Some(id)) => store.set_title(id, Some(&mark(pick(30)))).unwrap(),
            (6, Some(id)) => {
                store.set_text(id, &mark(pick(400))).unwrap();
            }
            (7, Some(id)) => {
                store.restore_original(id).unwrap();
            }
            (8, Some(id)) => {
                let moved = Capture {
                    formats: store.formats(id).unwrap(),
                    ..from_page("", &mark(pick(40)), &mark(pick(40)))
                };
                assert_eq!(store.add(&moved).unwrap(), Added::Moved(id));
            }
            (9, Some(_)) => {
                let new = received(&mark(pick(300)));
                store.add_received(&new, &mark(0)).unwrap();
            }
            (_, Some(id)) => {
                store.delete(&[id]).unwrap();
            }
        }
    }
    purge(&mut store);
    clean_up(&mut store);

    let mut stored = BTreeSet::new();
    for row in store.recent(1000, None).unwrap() {
        let details = store.details(row.id).unwrap().unwrap();
        let Origin {
            window_title,
            page_address,
        } = details.origin;
        let texts = [row.title, window_title, page_address, details.received_from];
        for text in texts.into_iter().flatten() {
            stored.extend(marks_in(text.as_bytes()));
        }
        let mut formats = store.formats(row.id).unwrap();
        formats.extend(store.original(row.id).unwrap());
        for f in formats {
            stored.extend(marks_in(&f.data));
        }
    }
    assert!(stored.len() > 100);
    let mut file = fs::read(&path).unwrap();
    file.extend(fs::read(dir.path().join("clips.db-wal")).unwrap());
    let left: Vec<String> = marks_in(&file).difference(&stored).cloned().collect();
    assert!(
        left.is_empty(),
        "{} left, such as {:?}",
        left.len(),
        left[0]
    );
}

fn is_in_the_file(path: &Path, secrets: &[&str]) -> Vec<String> {
    let left = secrets.iter().filter(|part| file_holds(path, part));
    left.map(|part| part.to_string()).collect()
}

#[test]
fn what_a_new_copy_replaces_is_not_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let mut copied = from_page(
        "the word is kzvwqyjx",
        "Vault zqvjwxky",
        "https://x.example/wqzjvkyx",
    );
    copied.formats.push(format("text/html", "<b>yxqkwzjv</b>"));
    copied.source_app = Some("vxkqzwjy".into());
    store.add_cleaned(&copied, "the word").unwrap();
    let files = |plain: &str| Capture {
        formats: vec![
            format("text/uri-list", "file:///home/me/a.txt\r\n"),
            format("text/plain", plain),
        ],
        ..text("")
    };
    store.add(&files("jwqkxzvy")).unwrap();
    let secrets = [
        "kzvwqyjx", "zqvjwxky", "wqzjvkyx", "yxqkwzjv", "vxkqzwjy", "jwqkxzvy", "qkx",
    ];
    assert_eq!(is_in_the_file(&path, &secrets), secrets);

    // Nothing is deleted here, which would ask for the clean-up as well.
    let again = store.add(&text("the word")).unwrap();
    assert!(matches!(again, Added::Moved(_)));
    clean_up(&mut store);
    assert_eq!(is_in_the_file(&path, &secrets), ["jwqkxzvy", "qkx"]);
    let again = store.add(&files("other")).unwrap();
    assert!(matches!(again, Added::Moved(_)));
    clean_up(&mut store);
    assert_eq!(is_in_the_file(&path, &secrets), [""; 0]);
    assert_eq!(find(&store, "other"), ["a.txt"]);
}

#[test]
fn the_same_file_list_again_asks_for_no_clean_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let files = |formats: &[(&str, &str)]| Capture {
        formats: formats.iter().map(|(n, d)| format(n, d)).collect(),
        ..text("")
    };
    let list = ("text/uri-list", "file:///home/me/a.txt\r\n");
    let side = rusqlite::Connection::open(&path).unwrap();
    let asked = || -> bool {
        let work = "SELECT EXISTS (SELECT 1 FROM meta WHERE key <> 'marks')";
        side.query_row(work, [], |r| r.get(0)).unwrap()
    };
    store.add(&files(&[list, ("text/plain", "one")])).unwrap();
    store.add(&files(&[list, ("text/plain", "one")])).unwrap();
    assert!(!asked());
    assert_eq!(find(&store, "one"), ["a.txt"]);
    for formats in [
        &[list, ("text/plain", "two")][..],
        &[list],
        &[list, ("text/plain", "three")],
    ] {
        store.add(&files(formats)).unwrap();
        assert!(asked(), "{formats:?}");
        clean_up(&mut store);
        assert!(!asked());
    }
    assert_eq!(find(&store, "three"), ["a.txt"]);
    assert!(find(&store, "two").is_empty());
}

#[test]
fn old_group_names_are_not_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let renamed = store.add_group(None, "kzvwqyjx").unwrap();
    store.rename_group(renamed, "fine").unwrap();
    clean_up(&mut store);
    assert_eq!(is_in_the_file(&path, &["kzvwqyjx"]), [""; 0]);

    let removed = store.add_group(None, "zqvjwxky").unwrap();
    store.remove_group(removed, false).unwrap();
    clean_up(&mut store);
    assert_eq!(is_in_the_file(&path, &["zqvjwxky"]), [""; 0]);

    let purged = store.add_group(None, "wqzjvkyx").unwrap();
    store.remove_group(purged, true).unwrap();
    purge(&mut store);
    clean_up(&mut store);
    assert_eq!(is_in_the_file(&path, &["wqzjvkyx"]), [""; 0]);
}

fn marks(store: &Store, id: ClipId) -> (Option<i64>, bool) {
    let details = store.details(id).unwrap().unwrap();
    (details.expires_at, details.wipe_after_paste)
}

#[test]
fn an_edit_brings_no_expiry_to_a_protected_clip() {
    let (mut store, ids) = store_with(["a", "b", "c", "d", "e"]);
    let [kept, pinned, grouped, with_keys, own] = ids;
    let group = store.add_group(None, "one").unwrap();
    store.set_keep(&[kept], true).unwrap();
    store.set_pin(&[pinned], Some(Pin::Top)).unwrap();
    store.set_group(&[grouped], Some(group)).unwrap();
    store
        .set_hotkey(HotkeyTarget::Clip(with_keys), Some("Ctrl+1"))
        .unwrap();
    store.set_keep(&[own], true).unwrap();
    store.set_expires_at(&[own], Some(NOW + 50)).unwrap();
    for (id, name, expected) in [
        (kept, "a", None),
        (pinned, "b", None),
        (grouped, "c", None),
        (with_keys, "d", None),
        (own, "e", Some(NOW + 50)),
    ] {
        // The edited clip is protected as well, which does not count.
        let edited = add(&mut store, "edited");
        store.set_keep(&[edited], true).unwrap();
        store.set_expires_at(&[edited], Some(NOW + 10)).unwrap();
        store.set_wipe_after_paste(&[edited], true).unwrap();
        assert_eq!(store.set_text(edited, name).unwrap(), id);
        assert_eq!(marks(&store, id), (expected, false), "{name}");
    }
}

#[test]
fn an_expiry_that_only_one_clip_has_survives_a_merge() {
    for marked in [0, 1] {
        let (mut store, ids) = store_with(["a", "b"]);
        store
            .set_expires_at(&[ids[marked]], Some(NOW + 10))
            .unwrap();
        store.set_wipe_after_paste(&[ids[marked]], true).unwrap();
        store.set_text(ids[1], "a").unwrap();
        assert_eq!(marks(&store, ids[0]), (Some(NOW + 10), true), "{marked}");
    }
}

#[test]
fn a_merge_takes_the_newer_place_and_time() {
    for edited in [0, 2] {
        let mut store = Store::in_memory().unwrap();
        let mut ids = Vec::new();
        for (i, word) in ["a", "b", "c"].iter().enumerate() {
            let mut copied = text(word);
            copied.at = NOW + i as i64;
            let Added::New(id) = store.add(&copied).unwrap() else {
                panic!("not new")
            };
            ids.push(id);
        }
        let other = ["c", "b", "a"][edited];
        let merged = store.set_text(ids[edited], other).unwrap();
        assert_eq!(merged, ids[2 - edited]);
        assert_eq!(list(&store), [other, "b"], "{edited}");
        assert_eq!(row(&store, merged).used_at, NOW + 2, "{edited}");
    }
}

#[test]
fn an_edit_into_an_existing_clip_leaves_that_clip_its_formats() {
    let mut store = Store::in_memory().unwrap();
    let mut rich = text("rich words");
    rich.formats.push(format("text/html", "<b>rich words</b>"));
    let Added::New(first) = store.add(&rich).unwrap() else {
        panic!("not new")
    };
    let Added::New(cleaned) = store.add_cleaned(&rich_link(), CLEAN).unwrap() else {
        panic!("not new")
    };
    let sizes = [row(&store, first).size, row(&store, cleaned).size];
    let edited = add(&mut store, "edited");
    store.set_title(edited, Some("name")).unwrap();
    assert_eq!(store.set_text(edited, "rich words").unwrap(), first);
    assert_eq!(store.formats(first).unwrap(), rich.formats);
    assert_eq!(find(&store, "name"), ["rich words"]);

    let edited = add(&mut store, "edited");
    assert_eq!(store.set_text(edited, CLEAN).unwrap(), cleaned);
    assert_eq!(store.original(cleaned).unwrap(), rich_link().formats);
    assert_eq!([row(&store, first).size, row(&store, cleaned).size], sizes);
    assert!(find(&store, "edited").is_empty());

    // An original brings nothing new to a clip that has all of it and more.
    let Added::New(plain) = store.add_cleaned(&text("rich words"), "rich").unwrap() else {
        panic!("not new")
    };
    assert_eq!(store.restore_original(plain).unwrap(), first);
    assert_eq!(store.formats(first).unwrap(), rich.formats);
}

#[test]
fn a_clip_cannot_be_edited_down_to_nothing() {
    let (mut store, [a]) = store_with(["a"]);
    assert!(matches!(store.set_text(a, ""), Err(Error::EmptyText)));
    assert_eq!(list(&store), ["a"]);
    // Blanks can be meant, for example a tab to paste.
    assert_eq!(store.set_text(a, "\t").unwrap(), a);
}

#[test]
fn an_empty_hotkey_is_none() {
    let (mut store, [a, b]) = store_with(["a", "b"]);
    for (id, keys) in [(a, ""), (b, " ")] {
        let target = HotkeyTarget::Clip(id);
        store.set_hotkey(target, Some("Ctrl+1")).unwrap();
        store.set_hotkey(target, Some(keys)).unwrap();
        assert_eq!(row(&store, id).hotkey, None);
    }
    assert_eq!(expire_all(&mut store), 2);
}

#[test]
fn a_hotkey_of_a_deleted_group_is_free() {
    let (mut store, [a]) = store_with(["a"]);
    let group = store.add_group(None, "one").unwrap();
    store
        .set_hotkey(HotkeyTarget::Group(group), Some("Ctrl+1"))
        .unwrap();
    store.remove_group(group, true).unwrap();
    let clip = HotkeyTarget::Clip(a);
    store.set_hotkey(clip, Some("Ctrl+1")).unwrap();
    store.undo_delete().unwrap();
    assert_eq!(store.hotkeys().unwrap(), [("Ctrl+1".into(), clip)]);
    assert_eq!(store.groups().unwrap()[0].hotkey, None);
}

#[test]
fn a_deleted_clip_stays_protected_when_its_group_goes() {
    let (mut store, [a, _]) = store_with(["a", "b"]);
    let group = store.add_group(None, "one").unwrap();
    store.set_group(&[a], Some(group)).unwrap();
    store.delete(&[a]).unwrap();
    store.remove_group(group, false).unwrap();
    store.undo_delete().unwrap();
    assert_eq!(expire_all(&mut store), 1);
    assert_eq!(list(&store), ["a"]);
}

#[test]
fn a_group_that_waits_for_an_undo_outlives_the_one_around_it() {
    let (mut store, [a, b]) = store_with(["a", "b"]);
    let outer = store.add_group(None, "outer").unwrap();
    let inner = store.add_group(Some(outer), "inner").unwrap();
    let innermost = store.add_group(Some(inner), "innermost").unwrap();
    store.set_group(&[a], Some(inner)).unwrap();
    store.set_group(&[b], Some(outer)).unwrap();
    store.remove_group(inner, true).unwrap();
    store.remove_group(outer, false).unwrap();
    assert!(row(&store, b).keep && row(&store, b).group.is_none());

    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(row(&store, a).group, Some(inner));
    assert_eq!(group_names(&store), ["inner", "innermost"]);
    assert_eq!(parent_of(&store, inner), None);
    assert_eq!(parent_of(&store, innermost), Some(inner));
}

#[test]
fn an_undone_clip_that_has_lost_its_hotkey_is_kept_instead() {
    let (mut store, [a, b]) = store_with(["a", "b"]);
    store
        .set_hotkey(HotkeyTarget::Clip(a), Some("Ctrl+1"))
        .unwrap();
    store.delete(&[a]).unwrap();
    store
        .set_hotkey(HotkeyTarget::Clip(b), Some("Ctrl+1"))
        .unwrap();
    store.undo_delete().unwrap();
    assert_eq!(expire_all(&mut store), 0);
    assert_eq!(list(&store), ["b", "a"]);
}

#[test]
fn a_group_is_searched_by_its_id() {
    let (mut store, [a, b, _]) = store_with(["word a", "word b", "word c"]);
    let one = store.add_group(None, "same").unwrap();
    let two = store.add_group(None, "same").unwrap();
    let inner = store.add_group(Some(two), "inner").unwrap();
    store.set_group(&[a], Some(one)).unwrap();
    store.set_group(&[b], Some(inner)).unwrap();
    assert_eq!(find(&store, "in:same"), ["word b", "word a"]);
    for (group, input, expected) in [
        (one, "", &["word a"][..]),
        (two, "", &["word b"]),
        (inner, "wo", &["word b"]),
        (one, "word", &["word a"]),
        (one, "in:inner", &[]),
        (GroupId(999), "", &[]),
    ] {
        let mut q = query(input);
        q.group_id = Some(group);
        let found = previews(store.search(&q, 10).unwrap());
        assert_eq!(found, expected, "{group:?} {input}");
    }
}

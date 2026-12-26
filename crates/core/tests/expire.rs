use hoardling_core::{Capture, ClipId, Format, HotkeyTarget, Kind, Limits, Origin, Pin, Store};
use std::time::{Duration, Instant};

const DAY: i64 = 86_400_000;

fn text(s: &str, at: i64) -> Capture {
    Capture {
        formats: vec![Format {
            name: "text/plain".into(),
            data: s.as_bytes().to_vec(),
        }],
        source_app: None,
        at,
        origin: Origin::default(),
    }
}

fn add(store: &mut Store, s: &str, at: i64) -> ClipId {
    match store.add(&text(s, at)).unwrap() {
        hoardling_core::Added::New(id) => id,
        other => panic!("unexpected {other:?}"),
    }
}

fn image(store: &mut Store, data: &str, at: i64) -> ClipId {
    let mut clip = text(data, at);
    clip.formats[0].name = "image/png".into();
    match store.add(&clip).unwrap() {
        hoardling_core::Added::New(id) => id,
        other => panic!("unexpected {other:?}"),
    }
}

fn bytes(max: u64) -> Limits {
    Limits {
        max_total_bytes: Some(max),
        ..Limits::default()
    }
}

fn previews(store: &Store) -> Vec<String> {
    let rows = store.recent(100, None).unwrap();
    rows.into_iter().map(|r| r.preview).collect()
}

fn rule(max_clips: Option<u32>, max_age_days: Option<u32>) -> Limits {
    Limits {
        max_clips,
        max_age_days,
        ..Limits::default()
    }
}

// Returns how many clips went.
fn expire_all(store: &mut Store, rule: &Limits, now: i64) -> usize {
    let count = |store: &Store| store.recent(u32::MAX, None).unwrap().len();
    let before = count(store);
    let mut steps = 0;
    while store.expire(rule, now).unwrap() {
        steps += 1;
        assert!(steps < 5000, "expiry never ends");
    }
    before - count(store)
}

#[test]
fn count_limit_drops_oldest() {
    let mut store = Store::in_memory().unwrap();
    for i in 0..12 {
        add(&mut store, &format!("clip {i}"), i);
    }
    assert_eq!(expire_all(&mut store, &rule(Some(10), None), 100), 2);
    let left = previews(&store);
    assert_eq!(left.len(), 10);
    assert_eq!(left.last().unwrap(), "clip 2");
}

#[test]
fn age_limit_uses_last_use() {
    let mut store = Store::in_memory().unwrap();
    let old = add(&mut store, "old but used", 0);
    add(&mut store, "old", 1);
    add(&mut store, "recent", 29 * DAY);
    store.touch(old, 29 * DAY).unwrap();

    let now = 31 * DAY;
    assert_eq!(expire_all(&mut store, &rule(None, Some(30)), now), 1);
    assert_eq!(previews(&store), ["old but used", "recent"]);
}

#[test]
fn age_limit_is_exclusive_at_the_edge() {
    let mut store = Store::in_memory().unwrap();
    add(&mut store, "edge", 0);
    add(&mut store, "just over", -1);
    assert_eq!(expire_all(&mut store, &rule(None, Some(1)), DAY), 1);
    assert_eq!(previews(&store), ["edge"]);
}

#[test]
fn kept_clips_never_expire() {
    let mut store = Store::in_memory().unwrap();
    let mut ids = Vec::new();
    for i in 0..12 {
        ids.push(add(&mut store, &format!("clip {i}"), i));
    }
    for id in &ids[0..3] {
        store.set_keep(&[*id], true).unwrap();
    }
    // Nine clips are not kept; the three kept ones sit outside the limit.
    assert_eq!(
        expire_all(&mut store, &rule(Some(5), Some(1)), 400 * DAY),
        9
    );
    assert_eq!(previews(&store), ["clip 2", "clip 1", "clip 0"]);

    store.set_keep(&[ids[0]], false).unwrap();
    assert_eq!(expire_all(&mut store, &rule(None, Some(1)), 400 * DAY), 1);
}

#[test]
fn kept_clips_do_not_count_toward_the_limit() {
    let mut store = Store::in_memory().unwrap();
    let first = add(&mut store, "kept", 0);
    store.set_keep(&[first], true).unwrap();
    for i in 1..=5 {
        add(&mut store, &format!("clip {i}"), i);
    }
    assert_eq!(expire_all(&mut store, &rule(Some(5), None), 100), 0);
    assert_eq!(previews(&store).len(), 6);
}

#[test]
fn no_limits_removes_nothing() {
    let mut store = Store::in_memory().unwrap();
    for i in 0..5 {
        add(&mut store, &format!("clip {i}"), i);
    }
    assert_eq!(expire_all(&mut store, &rule(None, None), i64::MAX), 0);
    assert_eq!(previews(&store).len(), 5);
}

#[test]
fn a_zero_count_limit_removes_every_unkept_clip() {
    let mut store = Store::in_memory().unwrap();
    let a = add(&mut store, "a", 1);
    add(&mut store, "b", 2);
    store.set_keep(&[a], true).unwrap();
    assert_eq!(expire_all(&mut store, &rule(Some(0), None), 10), 1);
    assert_eq!(previews(&store), ["a"]);
}

#[test]
fn many_clips_expire_in_short_steps_from_the_oldest() {
    let mut store = Store::in_memory().unwrap();
    for i in 0..500 {
        add(&mut store, &format!("clip {i}"), i);
    }
    let limit = rule(Some(50), Some(30));
    assert!(store.expire(&limit, 1000).unwrap());
    let left = store.recent(u32::MAX, None).unwrap();
    let gone = 500 - left.len();
    // On a busy computer the time can be over before the first one.
    assert!(gone <= 100, "{gone} clips in one step");
    assert_eq!(left.last().unwrap().preview, format!("clip {gone}"));

    assert_eq!(expire_all(&mut store, &limit, 1000), 450 - gone);
    assert!(!store.expire(&limit, 1000).unwrap());
}

#[test]
fn expire_does_not_wait_for_a_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    add(&mut store, "a", 1);
    let side = rusqlite::Connection::open(&path).unwrap();
    side.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = Instant::now();
    assert!(store.expire(&rule(Some(0), None), 10).unwrap());
    assert!(started.elapsed() < Duration::from_millis(1000));
    side.execute_batch("COMMIT").unwrap();
    assert_eq!(expire_all(&mut store, &rule(Some(0), None), 10), 1);
}

#[test]
fn size_limit_drops_oldest() {
    let mut store = Store::in_memory().unwrap();
    for i in 0..10 {
        add(&mut store, &format!("clip {i}, ten"), i);
    }
    // Each has 11 bytes, so three fit exactly.
    assert_eq!(expire_all(&mut store, &bytes(110), 100), 0);
    assert_eq!(expire_all(&mut store, &bytes(33), 100), 7);
    assert_eq!(
        previews(&store),
        ["clip 9, ten", "clip 8, ten", "clip 7, ten"]
    );
    assert_eq!(expire_all(&mut store, &bytes(32), 100), 1);
}

#[test]
fn an_older_clip_does_not_fill_the_gap_that_a_larger_one_leaves() {
    let mut store = Store::in_memory().unwrap();
    add(&mut store, "tiny", 1);
    add(&mut store, "ten bytes!", 2);
    add(&mut store, "new", 3);
    assert_eq!(expire_all(&mut store, &bytes(12), 100), 2);
    assert_eq!(previews(&store), ["new"]);
}

#[test]
fn a_clip_that_can_never_fit_does_not_empty_the_history() {
    let mut store = Store::in_memory().unwrap();
    add(&mut store, "old", 1);
    image(&mut store, &"x".repeat(50), 2);
    add(&mut store, "new", 3);
    assert_eq!(expire_all(&mut store, &bytes(20), 100), 1);
    assert_eq!(previews(&store), ["new", "old"]);
}

#[test]
fn image_age_leaves_text_alone() {
    let filled = || {
        let mut store = Store::in_memory().unwrap();
        add(&mut store, "text of 60 days", 40 * DAY);
        image(&mut store, "image of 60 days", 40 * DAY);
        add(&mut store, "text of 5 days", 95 * DAY);
        image(&mut store, "image of 5 days", 95 * DAY);
        store
    };
    let kinds = |store: &Store| -> Vec<Kind> {
        let rows = store.recent(10, None).unwrap();
        rows.iter().map(|r| r.kind).collect()
    };
    let limits = |max_age_days, images| Limits {
        max_age_days,
        kind_age_days: vec![(Kind::Image, images)],
        ..Limits::default()
    };
    let mut longer = filled();
    assert_eq!(expire_all(&mut longer, &limits(Some(50), 90), 100 * DAY), 1);
    assert_eq!(kinds(&longer), [Kind::Image, Kind::Text, Kind::Image]);
    let mut shorter = filled();
    assert_eq!(expire_all(&mut shorter, &limits(None, 10), 100 * DAY), 1);
    assert_eq!(kinds(&shorter), [Kind::Image, Kind::Text, Kind::Text]);
}

#[test]
fn clips_that_are_too_old_take_no_room_from_others() {
    let mut store = Store::in_memory().unwrap();
    add(&mut store, "old text", 1);
    for i in 0..3 {
        image(&mut store, &format!("image {i}"), 2 + i);
    }
    let limits = Limits {
        max_clips: Some(2),
        max_total_bytes: Some(20),
        kind_age_days: vec![(Kind::Image, 1)],
        ..Limits::default()
    };
    assert_eq!(expire_all(&mut store, &limits, 2 * DAY), 3);
    assert_eq!(previews(&store), ["old text"]);
}

#[test]
fn no_limit_removes_or_counts_what_is_protected() {
    let mut store = Store::in_memory().unwrap();
    let [kept, pinned, grouped, with_hotkey] =
        ["kept", "pinned", "grouped", "hotkey"].map(|name| image(&mut store, name, 1));
    store.set_keep(&[kept], true).unwrap();
    store.set_pin(&[pinned], Some(Pin::Bottom)).unwrap();
    let group = store.add_group(None, "group").unwrap();
    store.set_group(&[grouped], Some(group)).unwrap();
    let target = HotkeyTarget::Clip(with_hotkey);
    store.set_hotkey(target, Some("Ctrl+Alt+1")).unwrap();
    store.set_buffer(1, &text("buffer", 1).formats).unwrap();
    add(&mut store, "fits", 100 * DAY);

    // The four alone have more than 6 bytes.
    let limits = Limits {
        max_clips: Some(1),
        max_age_days: Some(1),
        max_total_bytes: Some(6),
        kind_age_days: vec![(Kind::Image, 1)],
    };
    assert_eq!(store.over_limits(&limits, 100 * DAY).unwrap(), 0);
    assert_eq!(expire_all(&mut store, &limits, 100 * DAY), 0);
    let nothing_fits = Limits {
        max_total_bytes: Some(0),
        ..limits
    };
    assert_eq!(expire_all(&mut store, &nothing_fits, 101 * DAY), 1);
    assert_eq!(store.recent(10, None).unwrap().len(), 4);
    assert_eq!(store.buffer(1).unwrap().len(), 1);
}

#[test]
fn over_limit_matches_what_expire_removes() {
    let fill = || {
        let mut store = Store::in_memory().unwrap();
        for i in 0..400i64 {
            // Of all sizes, and not every clip is newer than the one before.
            let name = format!("{i} {}", "x".repeat((i * 37 % 90) as usize));
            let at = (i - i * 13 % 50) * DAY / 4;
            let id = if i % 3 == 0 {
                image(&mut store, &name, at)
            } else {
                add(&mut store, &name, at)
            };
            match i % 20 {
                4 => store.set_keep(&[id], true).unwrap(),
                9 => store.set_pin(&[id], Some(Pin::Top)).unwrap(),
                14 => store.set_expires_at(&[id], Some(50 * DAY)).unwrap(),
                19 => drop(store.delete(&[id]).unwrap()),
                _ => {}
            }
        }
        store
    };
    let now = 100 * DAY;
    let expired = expire_all(&mut fill(), &Limits::default(), now);
    assert_eq!(expired, 20);
    let mut seen = Vec::new();
    for max_clips in [None, Some(0), Some(150)] {
        for max_age_days in [None, Some(30)] {
            for max_total_bytes in [None, Some(60), Some(4000)] {
                for images in [None, Some(5), Some(80)] {
                    let limits = Limits {
                        max_clips,
                        max_age_days,
                        max_total_bytes,
                        kind_age_days: images.map(|days| (Kind::Image, days)).into_iter().collect(),
                    };
                    let mut store = fill();
                    let over = store.over_limits(&limits, now).unwrap();
                    let removed = expire_all(&mut store, &limits, now) - expired;
                    assert_eq!(over, removed as u64, "{limits:?}");
                    assert_eq!(store.over_limits(&limits, now).unwrap(), 0);
                    seen.push(over);
                }
            }
        }
    }
    seen.sort();
    seen.dedup();
    assert!(seen.len() > 8, "{seen:?}");
}

// It is a year ahead at the start, and is set right between two steps.
#[test]
fn clips_that_only_a_wrong_clock_calls_too_old_stay_once_it_is_right() {
    let mut store = Store::in_memory().unwrap();
    for i in 0..300 {
        add(&mut store, &format!("clip {i}"), 100 * DAY);
    }
    let limits = rule(None, Some(90));
    assert!(store.expire(&limits, 466 * DAY).unwrap());
    let left = store.recent(u32::MAX, None).unwrap().len();
    assert!(left >= 200, "{left}");
    assert_eq!(expire_all(&mut store, &limits, 101 * DAY), 0);
}

#[test]
fn what_changes_between_two_steps_counts_at_once() {
    for elsewhere in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        for i in 0..400 {
            add(&mut store, &format!("clip {i}"), i);
        }
        let limits = rule(Some(100), None);
        assert!(store.expire(&limits, 1000).unwrap());
        let newest = store.recent(50, None).unwrap();
        let newest: Vec<ClipId> = newest.iter().map(|r| r.id).collect();
        // These no longer count, so 50 others may stay.
        if elsewhere {
            let mut other = Store::open(&path).unwrap().store;
            other.set_keep(&newest, true).unwrap();
        } else {
            store.set_keep(&newest, true).unwrap();
        }
        expire_all(&mut store, &limits, 1000);
        assert_eq!(store.recent(u32::MAX, None).unwrap().len(), 150);
    }
}

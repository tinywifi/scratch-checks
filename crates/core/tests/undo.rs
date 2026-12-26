use hoardling_core::{
    Added, Capture, ClipId, Format, GroupId, Limits, Origin, Pin, Query, Store, UNDO_MS,
};
use rusqlite::Connection;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const YEAR: i64 = 365 * 86_400_000;

// A store with a second connection, which can change when things were deleted.
struct Bench {
    store: Store,
    side: Connection,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_millis() as i64
}

fn text(s: &str) -> Capture {
    Capture {
        formats: vec![Format {
            name: "text/plain".into(),
            data: s.as_bytes().to_vec(),
        }],
        source_app: None,
        at: 1,
        origin: Origin::default(),
    }
}

impl Bench {
    fn new() -> Bench {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        Bench {
            store: Store::open(&path).unwrap().store,
            side: Connection::open(&path).unwrap(),
            path,
            _dir: dir,
        }
    }

    fn with<const N: usize>(texts: [&str; N]) -> (Bench, [ClipId; N]) {
        let mut bench = Bench::new();
        let ids = texts.map(|t| bench.add(t));
        (bench, ids)
    }

    fn add(&mut self, s: &str) -> ClipId {
        match self.store.add(&text(s)).unwrap() {
            Added::New(id) => id,
            other => panic!("expected a new clip, got {other:?}"),
        }
    }

    fn reopen(&mut self) {
        self.store = Store::open(&self.path).unwrap().store;
    }

    // As if the clock had been off by this much at the last delete.
    fn shift_last_delete(&self, ms: i64) {
        // One that was shifted far ahead before is not the last.
        let last = self.number(&format!(
            "SELECT COALESCE(MAX(at), 0) FROM (SELECT deleted_at AS at FROM clips
             UNION ALL SELECT deleted_at FROM clip_groups) WHERE at <= {}",
            now() + UNDO_MS
        ));
        for table in ["clips", "clip_groups"] {
            let sql = format!("UPDATE {table} SET deleted_at = ?1 WHERE deleted_at = ?2");
            self.side.execute(&sql, [last + ms, last]).unwrap();
        }
    }

    fn number(&self, sql: &str) -> i64 {
        self.side.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    // Clips in the file, with those that wait for an undo.
    fn stored(&self) -> i64 {
        self.number("SELECT COUNT(*) FROM clips")
    }

    fn list(&self) -> Vec<String> {
        let rows = self.store.recent(1000, None).unwrap();
        rows.into_iter().map(|r| r.preview).collect()
    }

    fn purge(&mut self) {
        while self.store.purge_deleted(now()).unwrap() {}
    }
}

#[test]
fn an_old_delete_cannot_be_undone() {
    let (mut bench, [a, b]) = Bench::with(["a", "b"]);
    bench.store.delete(&[a]).unwrap();
    bench.shift_last_delete(-UNDO_MS / 2);
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));

    bench.store.delete(&[a]).unwrap();
    bench.shift_last_delete(-UNDO_MS - 1000);
    assert_eq!(bench.store.undo_delete().unwrap(), None);
    bench.store.delete(&[b]).unwrap();
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    assert_eq!(bench.store.undo_delete().unwrap(), None);
    assert_eq!(bench.list(), ["b"]);
    assert_eq!(bench.stored(), 2);
    bench.purge();
    assert_eq!(bench.stored(), 1);
}

#[test]
fn a_purge_spares_what_can_still_be_undone() {
    let (mut bench, [a, b, c]) = Bench::with(["a", "b", "c"]);
    let group = bench.store.add_group(None, "one").unwrap();
    bench.store.set_group(&[a], Some(group)).unwrap();
    bench.store.remove_group(group, true).unwrap();
    bench.shift_last_delete(-UNDO_MS - 1000);
    bench.store.delete(&[b]).unwrap();
    bench.shift_last_delete(-UNDO_MS + 60_000);
    bench.store.delete(&[c]).unwrap();

    bench.purge();
    assert_eq!(bench.stored(), 2);
    assert_eq!(bench.number("SELECT COUNT(*) FROM clip_groups"), 0);
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    assert_eq!(bench.list(), ["c", "b"]);

    bench.store.delete(&[c]).unwrap();
    while bench.store.purge_deleted(now() + 2 * UNDO_MS).unwrap() {}
    assert_eq!(bench.stored(), 1);
}

#[test]
fn a_wrong_clock_keeps_no_deleted_clip_for_long() {
    for off in [5 * YEAR, -5 * YEAR] {
        let (mut bench, [a, b, c]) = Bench::with(["a", "b", "c"]);
        bench.store.delete(&[a]).unwrap();
        bench.shift_last_delete(off);
        // The next delete has the right time, whatever the last one had.
        bench.store.delete(&[b]).unwrap();
        assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
        assert_eq!(bench.list(), ["c", "b"]);
        bench.store.delete(&[b]).unwrap();
        bench.purge();
        assert_eq!(bench.stored(), 2);
        bench.store.delete(&[c]).unwrap();
        while bench.store.purge_deleted(now() + 2 * UNDO_MS).unwrap() {}
        assert_eq!(bench.stored(), 0, "{off}");
    }
}

#[test]
fn an_undo_leaves_nothing_inside_a_deleted_group() {
    let (mut bench, [a, b]) = Bench::with(["a", "b"]);
    let top = bench.store.add_group(None, "top").unwrap();
    let inner = bench.store.add_group(Some(top), "inner").unwrap();
    bench.store.set_group(&[a, b], Some(inner)).unwrap();
    bench.store.delete(&[a]).unwrap();
    bench.store.remove_group(inner, true).unwrap();
    // The clock jumps ahead for one delete, so the ones before it come first.
    bench.store.remove_group(top, true).unwrap();
    bench.shift_last_delete(YEAR);

    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    let groups = bench.store.groups().unwrap();
    assert_eq!((groups.len(), groups[0].id), (1, inner));
    assert_eq!((groups[0].parent, groups[0].clips), (None, 1));

    bench.store.remove_group(inner, true).unwrap();
    bench.shift_last_delete(YEAR + 5);
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    let row = bench.store.row(a).unwrap().unwrap();
    assert_eq!((row.group, row.keep), (None, true));
}

#[test]
fn purging_a_group_leaves_its_waiting_clips_protected() {
    let (mut bench, [a, b]) = Bench::with(["a", "b"]);
    let top = bench.store.add_group(None, "top").unwrap();
    let inner = bench.store.add_group(Some(top), "inner").unwrap();
    bench.store.set_group(&[a], Some(top)).unwrap();
    bench.store.set_group(&[b], Some(inner)).unwrap();
    bench.store.remove_group(inner, true).unwrap();
    bench.store.delete(&[a]).unwrap();
    bench.store.remove_group(top, true).unwrap();
    bench.shift_last_delete(YEAR);

    bench.purge();
    assert_eq!(bench.number("SELECT COUNT(*) FROM clip_groups"), 1);
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    let rule = Limits {
        max_clips: Some(0),
        max_age_days: None,
        ..Limits::default()
    };
    while bench.store.expire(&rule, now()).unwrap() {}
    assert_eq!(bench.list(), ["b", "a"]);
    assert_eq!(bench.store.groups().unwrap()[0].parent, None);
}

#[test]
fn a_limit_neither_counts_nor_removes_a_clip_that_waits_for_an_undo() {
    let (mut bench, [a, _, _, _, e]) = Bench::with(["a", "b", "c", "d", "e"]);
    bench.store.delete(&[a, e]).unwrap();
    let rule = Limits {
        max_clips: Some(2),
        max_age_days: None,
        ..Limits::default()
    };
    while bench.store.expire(&rule, now()).unwrap() {}
    assert_eq!(bench.list(), ["d", "c"]);
    assert_eq!(bench.store.undo_delete().unwrap(), Some(2));
    assert_eq!(bench.list(), ["e", "d", "c", "a"]);
}

#[test]
fn opening_the_store_purges_nothing() {
    let (mut bench, [a, _]) = Bench::with(["a", "b"]);
    bench.store.delete(&[a]).unwrap();
    bench.reopen();
    assert_eq!(bench.list(), ["b"]);
    assert_eq!(bench.stored(), 2);
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    assert_eq!(bench.list(), ["b", "a"]);
}

#[test]
fn a_start_can_give_up_what_earlier_sessions_deleted() {
    let (mut bench, [a, b, c]) = Bench::with(["a", "b", "c"]);
    bench.store.delete(&[a]).unwrap();
    bench.shift_last_delete(UNDO_MS / 2);
    bench.reopen();
    bench.store.end_undo().unwrap();
    assert_eq!(bench.store.undo_delete().unwrap(), None);
    // What is deleted from now on belongs to this session.
    bench.store.delete(&[b]).unwrap();
    bench.store.delete(&[c]).unwrap();
    bench.purge();
    assert_eq!(bench.stored(), 2);
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    assert_eq!(bench.store.undo_delete().unwrap(), None);
    assert_eq!(bench.list(), ["c", "b"]);
}

#[test]
fn the_next_store_can_go_on_with_what_was_given_up() {
    let (mut bench, [first, second]) = Bench::with(["first", "second"]);
    bench.store.delete(&[first]).unwrap();
    bench.store.end_undo().unwrap();
    bench.store.delete(&[second]).unwrap();
    let ended = bench.store.undo_ended();
    bench.reopen();
    bench.store.end_undo_until(ended);
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    assert_eq!(bench.store.undo_delete().unwrap(), None);
}

#[test]
fn a_clock_set_back_does_not_end_the_undo() {
    let (mut bench, [a, b]) = Bench::with(["a", "b"]);
    bench.store.delete(&[a]).unwrap();
    bench.shift_last_delete(UNDO_MS - 1000);
    bench.store.end_undo().unwrap();
    bench.store.delete(&[b]).unwrap();
    bench.purge();
    assert_eq!(bench.store.undo_delete().unwrap(), Some(1));
    assert_eq!(bench.list(), ["b"]);
}

#[test]
fn an_undo_of_an_empty_group_is_told_from_no_undo() {
    let mut store = Store::in_memory().unwrap();
    let group = store.add_group(None, "one").unwrap();
    store.remove_group(group, true).unwrap();
    assert_eq!(store.undo_delete().unwrap(), Some(0));
    assert_eq!(store.groups().unwrap().len(), 1);
    assert_eq!(store.undo_delete().unwrap(), None);
}

// Three deletes of 150 clips, each with a group, that are all due.
fn bench_with_much_to_purge() -> (Bench, Vec<ClipId>) {
    let mut bench = Bench::new();
    let mut ids = Vec::new();
    for step in 0..3 {
        let group = bench.store.add_group(None, "one").unwrap();
        let some: Vec<ClipId> = (0..150)
            .map(|i| bench.add(&format!("clip {step} {i}")))
            .collect();
        bench.store.set_group(&some, Some(group)).unwrap();
        bench.store.remove_group(group, true).unwrap();
        ids.extend(some);
    }
    bench.add("stays");
    bench.store.end_undo().unwrap();
    (bench, ids)
}

#[test]
fn a_purge_takes_short_steps_and_the_oldest_first() {
    let (mut bench, _) = bench_with_much_to_purge();
    let begun_too_early = "SELECT COUNT(*) FROM (
            SELECT deleted_at FROM clips WHERE deleted_at IS NOT NULL
            GROUP BY deleted_at HAVING COUNT(*) < 150)
        WHERE deleted_at > (SELECT MIN(deleted_at) FROM clips)";
    let mut stored = bench.stored();
    let mut calls = 0;
    while bench.store.purge_deleted(now()).unwrap() {
        calls += 1;
        let now_stored = bench.stored();
        assert!((1..=100).contains(&(stored - now_stored)));
        stored = now_stored;
        assert_eq!(bench.number(begun_too_early), 0);
        // Groups go last, or a clip of theirs would lose its protection.
        assert_eq!(bench.number("SELECT COUNT(*) FROM clip_groups"), 3);
    }
    assert!(calls >= 4, "{calls}");
    assert_eq!(bench.stored(), 1);
    assert_eq!(bench.number("SELECT COUNT(*) FROM clip_groups"), 0);
    assert_eq!(bench.number("SELECT COUNT(*) FROM formats"), 1);
    assert_eq!(bench.number("SELECT COUNT(*) FROM clip_text_docsize"), 1);
    assert!(!bench.store.purge_deleted(now()).unwrap());
}

#[test]
fn an_undo_never_offers_a_delete_that_the_purge_has_begun() {
    let (mut bench, _) = bench_with_much_to_purge();
    let mut calls = 0;
    while bench.store.purge_deleted(now()).unwrap() {
        assert_eq!(bench.store.undo_delete().unwrap(), None);
        calls += 1;
    }
    assert!(calls >= 4, "{calls}");
    assert_eq!(bench.list(), ["stays"]);
}

#[test]
fn a_clip_copied_again_during_a_purge_stays() {
    let (mut bench, ids) = bench_with_much_to_purge();
    assert!(bench.store.purge_deleted(now()).unwrap());
    let last = ids[ids.len() - 1];
    assert_eq!(
        bench.store.add(&text("clip 2 149")).unwrap(),
        Added::Restored(last)
    );
    bench.purge();
    assert_eq!(bench.list(), ["clip 2 149", "stays"]);
}

// Deletes, undos and purges in any order while the clock jumps about.
#[test]
fn no_order_of_deletes_and_undos_loses_track_of_a_group() {
    let mut bench = Bench::new();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut pick = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let (mut undone, mut purged) = (0, 0);
    for i in 0..1000 {
        let groups: Vec<GroupId> = bench.store.groups().unwrap().iter().map(|g| g.id).collect();
        let clips: Vec<ClipId> = bench
            .store
            .recent(1000, None)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        let group = (!groups.is_empty()).then(|| groups[pick(groups.len())]);
        let clip = (!clips.is_empty()).then(|| clips[pick(clips.len())]);
        let mut deleted = false;
        match (pick(12), clip, group) {
            (0..=1, _, _) => {
                bench
                    .store
                    .add(&text(&format!("clip {}", pick(40))))
                    .unwrap();
            }
            (2..=3, _, _) => {
                bench.store.add_group(group, &format!("group {i}")).unwrap();
            }
            (4..=5, Some(clip), Some(_)) => bench.store.set_group(&[clip], group).unwrap(),
            (6, Some(clip), _) => {
                bench.store.delete(&[clip]).unwrap();
                deleted = true;
            }
            (7, _, Some(group)) => {
                bench.store.remove_group(group, pick(4) > 0).unwrap();
                deleted = true;
            }
            (8, Some(clip), _) => bench.store.set_pin(&[clip], Some(Pin::Top)).unwrap(),
            (9..=10, _, _) => {
                undone += i32::from(bench.store.undo_delete().unwrap().is_some());
            }
            (11, _, _) => {
                let before = bench.stored();
                bench.purge();
                purged += i32::from(bench.stored() < before);
            }
            _ => {}
        }
        if deleted && pick(3) == 0 {
            let off = [-YEAR, YEAR, -UNDO_MS / 2, UNDO_MS / 2][pick(4)];
            bench.shift_last_delete(off + pick(1000) as i64);
        }
        let lost = bench.number(
            "SELECT (SELECT COUNT(*) FROM clips c JOIN clip_groups g ON g.id = c.group_id
                     WHERE c.deleted_at IS NULL AND g.deleted_at IS NOT NULL)
                  + (SELECT COUNT(*) FROM clip_groups g JOIN clip_groups p ON p.id = g.parent
                     WHERE g.deleted_at IS NULL AND p.deleted_at IS NOT NULL)",
        );
        assert_eq!(lost, 0, "step {i}");
        let live = bench.number("SELECT COUNT(*) FROM clip_groups WHERE deleted_at IS NULL");
        assert_eq!(bench.store.groups().unwrap().len() as i64, live, "step {i}");
    }
    assert!(
        undone > 40 && purged > 10,
        "{undone} undone, {purged} purged"
    );
    let all = bench.store.recent(1000, None).unwrap();
    let found = bench.store.search(&Query::parse("", 0, 0).unwrap(), 1000);
    assert_eq!(found.unwrap(), all);
}

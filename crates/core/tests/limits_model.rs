//! `expire` against a second version of its rules, on histories that are made by chance.
use hoardling_core::{Capture, ClipId, Format, HotkeyTarget, Kind, Limits, Origin, Pin, Store};
use rusqlite::{Connection, params};
use std::collections::BTreeSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400_000;
const KINDS: [Kind; 4] = [Kind::Text, Kind::Image, Kind::Files, Kind::Other];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn day(&mut self) -> i64 {
        (self.below(40) as i64 - 20) * DAY
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u64) as usize]
    }
}

#[derive(Debug)]
struct Clip {
    id: i64,
    seq: i64,
    kind: i64,
    used_at: i64,
    size: i64,
    // Protected, or deleted and waiting for an undo.
    out_of_reach: bool,
    expires_at: Option<i64>,
}

fn clips(conn: &Connection) -> Vec<Clip> {
    let mut stmt = conn
        .prepare(
            "SELECT id, seq, kind, used_at, size, keep = 1 OR pin IS NOT NULL
                OR group_id IS NOT NULL OR hotkey IS NOT NULL OR deleted_at IS NOT NULL,
                expires_at FROM clips",
        )
        .unwrap();
    let clips = stmt.query_map([], |r| {
        Ok(Clip {
            id: r.get(0)?,
            seq: r.get(1)?,
            kind: r.get(2)?,
            used_at: r.get(3)?,
            size: r.get(4)?,
            out_of_reach: r.get(5)?,
            expires_at: r.get(6)?,
        })
    });
    clips.unwrap().collect::<Result<_, _>>().unwrap()
}

// Written from what the comments of `Limits` and `expire` say, not from the code.
fn over(clips: &[Clip], limits: &Limits, now: i64) -> BTreeSet<i64> {
    let mut left: Vec<&Clip> = clips
        .iter()
        .filter(|c| !c.out_of_reach && c.expires_at.is_none_or(|at| at > now))
        .collect();
    let mut over = BTreeSet::new();
    left.retain(|c| {
        let of_kind = limits
            .kind_age_days
            .iter()
            .find(|(kind, _)| *kind == KINDS[c.kind as usize]);
        let days = of_kind.map(|(_, days)| *days).or(limits.max_age_days);
        let goes = days.is_some_and(|days| now - c.used_at > i64::from(days) * DAY)
            || limits
                .max_total_bytes
                .is_some_and(|max| c.size as u64 > max);
        if goes {
            over.insert(c.id);
        }
        !goes
    });
    left.sort_by_key(|c| c.seq);
    let bytes = |left: &[&Clip]| left.iter().map(|c| c.size as u64).sum::<u64>();
    while limits
        .max_clips
        .is_some_and(|max| left.len() > max as usize)
        || limits.max_total_bytes.is_some_and(|max| bytes(&left) > max)
    {
        over.insert(left.remove(0).id);
    }
    over
}

fn fill(raw: &Connection, rng: &mut Rng, group: i64, clips: i64, now: i64) {
    raw.execute_batch("BEGIN").unwrap();
    for i in 1..=clips {
        let used_at = match rng.below(20) {
            0 => now + rng.below(50) as i64 * DAY,
            1 => 0,
            2..=5 => now - 30 * DAY,
            _ => now - rng.below(100 * DAY as u64) as i64,
        };
        raw.execute(
            "INSERT INTO clips (seq, hash, kind, preview, created_at, used_at, size, keep, pin,
                pin_order, group_id, hotkey, expires_at, deleted_at)
             VALUES (?1, ?1, ?2, 'p', ?3, ?3, ?4, ?5, ?6, ?6, ?7, ?8, ?9, ?10)",
            params![
                i,
                rng.below(4) as i64,
                used_at,
                rng.pick(&[0, 1, 100, 1000, 50_000]),
                rng.one_in(10),
                rng.one_in(10).then_some(0),
                rng.one_in(10).then_some(group),
                rng.one_in(15).then(|| format!("Ctrl+{i}")),
                rng.one_in(8).then(|| now + rng.day()),
                rng.one_in(10).then_some(now - 1000),
            ],
        )
        .unwrap();
    }
    raw.execute_batch("COMMIT").unwrap();
}

fn some_limits(rng: &mut Rng, clips: i64) -> Limits {
    let sizes = [0, 1, 99, 49_999, 50_000, 300_000, 1_500_000];
    let mut limits = Limits {
        max_clips: rng.one_in(2).then(|| rng.below(clips as u64 + 5) as u32),
        max_age_days: rng.one_in(2).then(|| rng.below(60) as u32),
        max_total_bytes: rng.one_in(2).then(|| rng.pick(&sizes)),
        kind_age_days: Vec::new(),
    };
    for kind in KINDS {
        if rng.one_in(4) {
            limits.kind_age_days.push((kind, rng.below(60) as u32));
        }
    }
    limits
}

fn change(store: &mut Store, rng: &mut Rng, id: ClipId, group: hoardling_core::GroupId, now: i64) {
    let on = rng.one_in(2);
    match rng.below(10) {
        0 => store.set_keep(&[id], on).unwrap(),
        1 => store.set_pin(&[id], on.then_some(Pin::Top)).unwrap(),
        2 => store.set_group(&[id], on.then_some(group)).unwrap(),
        3 => {
            let _ = store.set_hotkey(HotkeyTarget::Clip(id), Some(&format!("Alt+{}", id.0)));
        }
        4 | 5 => store.touch(id, now).unwrap(),
        6 => drop(store.delete(&[id]).unwrap()),
        7 => drop(store.undo_delete().unwrap()),
        8 => store
            .set_expires_at(&[id], on.then_some(now + DAY))
            .unwrap(),
        _ => {
            let formats = vec![Format {
                name: "text/plain".into(),
                data: format!("new {}", rng.below(100_000)).into(),
            }];
            let (source_app, origin) = (None, Origin::default());
            let clip = Capture {
                formats,
                source_app,
                at: now,
                origin,
            };
            store.add(&clip).unwrap();
        }
    }
}

#[test]
fn expire_does_what_a_second_version_of_its_rules_says() {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let start = now.as_millis() as i64;
    for seed in 1..=60u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut stores = [(); 2].map(|()| Store::open(&path).unwrap().store);
        let raw = Connection::open(&path).unwrap();
        raw.busy_timeout(Duration::from_secs(5)).unwrap();
        let group = stores[0].add_group(None, "group").unwrap();
        let count = 20 + rng.below(400) as i64;
        fill(&raw, &mut rng, group.0, count, start);
        let limits = some_limits(&mut rng, count);
        let what = format!("seed {seed} {limits:?}");

        let said = stores[0].over_limits(&limits, start).unwrap();
        assert_eq!(
            said,
            over(&clips(&raw), &limits, start).len() as u64,
            "{what}"
        );
        let usage = stores[0].usage(&limits, start).unwrap();
        assert_eq!(usage.over_limit, said, "{what}");

        // In some, the clock jumps. A clip can have been picked with an earlier time.
        let (jumps, changes) = (seed % 5 == 0, seed % 3 != 0);
        let mut times = vec![start];
        for step in 0.. {
            assert!(step < 5000, "{what} never ends");
            let at = if jumps { start + rng.day() } else { start };
            times.push(at);
            let before = clips(&raw);
            let more = stores[0].expire(&limits, at).unwrap();
            let left: BTreeSet<i64> = clips(&raw).iter().map(|c| c.id).collect();
            let may_go: BTreeSet<i64> = times
                .iter()
                .flat_map(|time| over(&before, &limits, *time))
                .collect();
            for clip in before.iter().filter(|c| !left.contains(&c.id)) {
                let own_time = clip.expires_at.is_some_and(|due| due <= at);
                assert!(own_time || may_go.contains(&clip.id), "{what} {clip:?}");
            }
            if !more {
                break;
            }
            let left: Vec<i64> = left.into_iter().collect();
            if changes && step < 200 && !left.is_empty() {
                let store = &mut stores[rng.below(2) as usize];
                for _ in 0..rng.below(4) {
                    let id = ClipId(rng.pick(&left));
                    change(store, &mut rng, id, group, start);
                }
            }
        }
        if !jumps {
            assert_eq!(
                over(&clips(&raw), &limits, start),
                BTreeSet::new(),
                "{what}"
            );
        }
    }
}

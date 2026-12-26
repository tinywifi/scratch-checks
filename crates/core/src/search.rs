use crate::clip::{file_path, uri_lines};
use crate::seen::{Seen, one_space};
use crate::store::{
    Error, INDEXED_TEXT_BYTES, ROW_COLUMNS, ROW_WIDTH, Row, Store, TITLE_COLUMN, is_damage,
    may_be_the_index, row_from,
};
use crate::{GroupId, Kind};
use regex::{Regex, RegexBuilder};
use regex_automata::{Input, meta, util::syntax};
use rusqlite::blob::Blob;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, ErrorCode, MAIN_DB, OptionalExtension, params, params_from_iter};
use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;

const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;
// Every search reads this much of a clip, the same as the trigram index, so a
// word is found or missed the same way whatever its length.
const SCAN_TEXT_BYTES: usize = INDEXED_TEXT_BYTES;
// With the longest character after it, so `$` and `\b` at the end of the searched
// part can see what follows.
pub(crate) const HEAD_BYTES: usize = SCAN_TEXT_BYTES + 4;
const FIRST_LOOK_BYTES: usize = 4 * 1024;
const LOOK_GROWTH: usize = 8;
const REGEX_SIZE_LIMIT: usize = 256 * 1024;
// Of a pasted page no more than this is searched for, or its regex would be huge.
const MOST_LETTERS: usize = 1000;
// More than the regex of so many letters takes in any alphabet.
const LETTERS_SIZE_LIMIT: usize = 8 * 1024 * 1024;
// FTS5 goes through a list of its own for every letter of a phrase. For a longer
// text it is asked for the beginning and the end, and the clips are read for the rest.
const PHRASE_LETTERS: usize = 32;
const REGEX_CACHE_LIMIT: usize = 2 * 1024 * 1024;
// SQLite runs this many of its own steps between two looks at the clock, which
// is some tens of clips.
const STEPS_PER_LOOK: i32 = 1000;
// Hits that fill fewer lists than this are all read. For a rare text that is
// quicker, because FTS5 goes down through its index more slowly than up.
const FEW_LISTS: u32 = 5;
// With fewer clips than this in a group or marked, looking at each of them is
// quicker than going through the hits of a word that very many other clips have.
const FEW_CLIPS: u32 = 1000;
const HITS: &str = "clip_text t CROSS JOIN clips c ON c.seq = t.rowid";
// The first and the last `seq` that a search looks at.
type Places = (i64, i64);
const ALL_PLACES: Places = (i64::MIN, i64::MAX);
pub(crate) const DEFAULT_SEARCH_BUDGET: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub enum Match {
    All,
    Plain(String),
    Wildcard(String),
    /// Always searched ignoring case, whatever the regex was built with.
    Regex(Regex),
}

#[derive(Debug, Clone)]
pub struct Found {
    pub rows: Vec<Row>,
    /// A match may be missing: the time budget ran out, a clip could not be
    /// read, or one that did not match has text past the 256 KiB that is
    /// searched.
    pub cut_short: bool,
}

#[derive(Debug, Clone)]
pub struct Query {
    pub matching: Match,
    pub kind: Option<Kind>,
    pub app: Option<String>,
    /// The name of a group. Clips in the groups inside it are found as well.
    pub group: Option<String>,
    /// The same for one group, whatever other groups are called.
    pub group_id: Option<GroupId>,
    /// Only clips that are marked "keep" or pinned.
    pub kept: bool,
    pub window: Option<String>,
    pub page: Option<String>,
    pub after: Option<i64>,
    pub before: Option<i64>,
}

#[derive(Debug)]
pub enum QueryError {
    Regex(regex::Error),
    Filter { name: String, value: String },
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::Regex(e) => write!(f, "bad pattern: {e}"),
            QueryError::Filter { name, value } => write!(f, "bad value for {name}: {value}"),
        }
    }
}

impl std::error::Error for QueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            QueryError::Regex(e) => Some(e),
            QueryError::Filter { .. } => None,
        }
    }
}

impl Query {
    /// `utc_offset_minutes` is the user's offset east of UTC; dates and `today`
    /// start at the user's midnight. It is applied to every date, so one on the
    /// other side of a clock change starts up to an hour off.
    pub fn parse(input: &str, now: i64, utc_offset_minutes: i32) -> Result<Query, QueryError> {
        let zone = Zone {
            now,
            offset_ms: i64::from(utc_offset_minutes) * 60_000,
        };
        let mut q = Query {
            matching: Match::All,
            kind: None,
            app: None,
            group: None,
            group_id: None,
            kept: false,
            window: None,
            page: None,
            after: None,
            before: None,
        };
        let input = &*Seen::new(input).text;
        // What looks like a filter between the slashes is part of the pattern.
        if pattern_in(input).is_some() {
            q.matching = parse_match(input)?;
            return Ok(q);
        }
        let mut rest = String::new();
        let mut prev_end = 0;
        for (start, end) in token_spans(input) {
            let token = &input[start..end];
            if !apply_filter(&mut q, token, zone)? {
                if !rest.is_empty() {
                    rest.push_str(&input[prev_end..start]);
                }
                rest.push_str(token);
            }
            prev_end = end;
        }
        q.matching = parse_match(&rest)?;
        Ok(q)
    }
}

impl Store {
    /// Newest first. Only the first 256 KiB of a clip's text is searched, and
    /// patterns stop after the search budget; `search_report` tells when either
    /// may have cost a match.
    pub fn search(&self, q: &Query, limit: u32) -> Result<Vec<Row>, Error> {
        Ok(self.search_report(q, limit)?.rows)
    }

    pub fn set_search_budget(&mut self, budget: Duration) {
        self.search_budget = budget;
    }

    /// The name that people know an app by, so that `app:` finds its clips by that as
    /// well. For macOS, where `source_app` holds the identifier.
    pub fn set_app_name(&mut self, source_app: &str, name: &str) -> Result<(), Error> {
        self.conn
            .prepare_cached(
                "INSERT INTO apps (id, name) VALUES (?1, ?2)
                 ON CONFLICT (id) DO UPDATE SET name = excluded.name WHERE name <> excluded.name",
            )?
            .execute([source_app, name])?;
        Ok(())
    }

    /// Like `search`, with the same 256 KiB limit on the text of each clip, but
    /// says when a match may be missing because of that limit or the budget. The
    /// budget is for searches that look at every clip: patterns, texts of one or
    /// two letters, and `app:`, `window:` or `page:` on their own.
    pub fn search_report(&self, q: &Query, limit: u32) -> Result<Found, Error> {
        let indexed = |rows| Found {
            rows,
            cut_short: false,
        };
        if limit == 0 {
            return Ok(indexed(Vec::new()));
        }
        match &q.matching {
            Match::All if q.app.is_some() || q.window.is_some() || q.page.is_some() => {
                self.scan(q, limit, None)
            }
            Match::All => {
                let mut rows = Vec::new();
                self.in_one_view(q, |places| {
                    let mut sql = Sql::new(q);
                    sql.within("c.seq", places);
                    self.list("clips c", "c.seq", sql, limit, &mut rows)
                })?;
                Ok(indexed(rows))
            }
            Match::Plain(text) => {
                let re = scan_regex(&words_pattern(text), true)?;
                let fits = text.chars().count() >= 3;
                if fits && self.index_is_whole()? && !self.leaves_few_clips(q)? {
                    let found = self
                        .in_one_view(q, |places| self.search_index(q, text, &re, limit, places));
                    if let Some(found) = self.past(may_be_the_index, found)? {
                        return Ok(found);
                    }
                    self.check_index(text);
                }
                self.scan(q, limit, Some(&re))
            }
            Match::Wildcard(pattern) => {
                let re = scan_regex(&wildcard_pattern(pattern), true)?;
                self.scan(q, limit, Some(&re))
            }
            Match::Regex(re) => {
                let re = scan_regex(re.as_str(), false)?;
                self.scan(q, limit, Some(&re))
            }
        }
    }

    #[doc(hidden)]
    pub fn explain_scan(&self, q: &Query) -> Result<Vec<String>, Error> {
        let (sql, values) = scan_sql(q, ALL_PLACES);
        let mut stmt = self.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let rows = stmt.query_map(params_from_iter(values), |r| r.get(3))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    // What was read before an error is in `rows` all the same.
    fn list(
        &self,
        from: &str,
        place: &str,
        sql: Sql,
        limit: u32,
        rows: &mut Vec<Row>,
    ) -> rusqlite::Result<()> {
        let mut stmt = self
            .conn
            .prepare_cached(&list_sql(from, place, &sql, limit))?;
        for row in stmt.query_map(params_from_iter(sql.values), row_from)? {
            rows.push(row?);
        }
        Ok(())
    }

    // Gives `work` the places of the asked time, and one view of the history for all
    // of its steps, or a clip that another connection moves in between is missed.
    fn in_one_view<T>(
        &self,
        q: &Query,
        work: impl FnOnce(Places) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let view = self.conn.unchecked_transaction()?;
        let e = match self.places(q) {
            Ok(places) => return work(places),
            Err(e) => e,
        };
        // Where damage hides the times, the clips at all places are asked for theirs.
        drop(view);
        self.past(is_damage, Err::<(), _>(e))?;
        let _view = self.conn.unchecked_transaction()?;
        work(ALL_PLACES)
    }

    // Where in the list the clips of the asked time are. Others can lie between
    // them, because the clock may have been set back.
    fn places(&self, q: &Query) -> rusqlite::Result<Places> {
        let edge = |last: &str, over: &str, time: Option<i64>, all: i64, none: i64| {
            let Some(time) = time else { return Ok(all) };
            let sql = format!(
                "SELECT {last}(+seq) FROM clips INDEXED BY clips_used
                 WHERE deleted_at IS NULL AND used_at {over} ?1"
            );
            let found: Option<i64> = self
                .conn
                .prepare_cached(&sql)?
                .query_row([time], |r| r.get(0))?;
            Ok::<_, rusqlite::Error>(found.unwrap_or(none))
        };
        Ok((
            edge("min", ">=", q.after, i64::MIN, i64::MAX)?,
            edge("max", "<", q.before, i64::MAX, i64::MIN)?,
        ))
    }

    // After a search by the index has failed on something damaged: finds out
    // whether that was the index, by asking for nothing but what is in it. The
    // caller scans the clips instead, so no error here may stop the search. The
    // file can be locked or read-only, or the disk full.
    fn check_index(&self, text: &str) {
        let alone = self.conn.query_row(
            "SELECT count(*) FROM clip_text WHERE clip_text MATCH ?1",
            [phrase(text)],
            |_| Ok(()),
        );
        if let Err(e) = alone {
            self.ignore(self.note_index_damage(e));
        }
    }

    // Asks only about filters that have an index of their own.
    fn leaves_few_clips(&self, q: &Query) -> rusqlite::Result<bool> {
        if !q.kept && q.group.is_none() && q.group_id.is_none() {
            return Ok(false);
        }
        let of_group = Query {
            matching: Match::All,
            kind: None,
            app: None,
            window: None,
            page: None,
            after: None,
            before: None,
            ..q.clone()
        };
        let sql = Sql::new(&of_group);
        let text = format!(
            "SELECT count(*) FROM (SELECT 1 FROM clips c {} LIMIT {FEW_CLIPS})",
            sql.where_clause()
        );
        let clips = self
            .conn
            .prepare_cached(&text)?
            .query_row(params_from_iter(sql.values), |r| r.get::<_, u32>(0));
        Ok(self.past(is_damage, clips)?.is_none_or(|n| n < FEW_CLIPS))
    }

    // The index gives its hits in the order of the list, so for a text that is in
    // very many clips only those that fill the list are read.
    fn search_index(
        &self,
        q: &Query,
        text: &str,
        re: &meta::Regex,
        limit: u32,
        places: Places,
    ) -> rusqlite::Result<Found> {
        let phrase = phrase(text);
        let is_whole = text.chars().count() <= PHRASE_LETTERS;
        let few = if is_whole {
            limit.saturating_mul(FEW_LISTS)
        } else {
            u32::MAX
        };
        let hits: Vec<i64> = self
            .conn
            .prepare_cached(
                "SELECT rowid FROM clip_text
                 WHERE clip_text MATCH ?1 AND rowid BETWEEN ?2 AND ?3 ORDER BY rowid LIMIT ?4",
            )?
            .query_map(params![phrase, places.0, places.1, few], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut rows = Vec::new();
        let mut cut_short = false;
        if !is_whole {
            let mut scan = Scan::new(Some(re), limit);
            for seq in hits.into_iter().rev() {
                if scan.found.rows.len() == scan.limit || scan.is_late(self) {
                    break;
                }
                self.scan_between(q, (seq, seq), &mut scan)?;
            }
            Found { rows, cut_short } = scan.found;
        } else if hits.len() < few as usize {
            rows = self.clips_at(q, &hits, limit)?;
        } else {
            // With a filter that hardly any clip passes this can go through all
            // of the hits.
            self.stop_at
                .set(Instant::now().checked_add(self.search_budget).map(Stop::At));
            let sql = hits_sql(q, phrase, places);
            let listed = self.list(HITS, "t.rowid", sql, limit, &mut rows);
            self.stop_at.set(None);
            cut_short = self.past(is_interrupted, listed)?.is_none();
        }
        cut_short = cut_short
            || self.index_has_gaps()?
            || self.long_text_missed(Sql::new(q), limit, &rows)?;
        Ok(Found { rows, cut_short })
    }

    // The clips at these places that pass the filters. `seqs` goes upwards.
    fn clips_at(&self, q: &Query, seqs: &[i64], limit: u32) -> rusqlite::Result<Vec<Row>> {
        let mut sql = Sql::new(q);
        let n = sql.bind(Value::Null);
        sql.conds.push(format!("c.seq = ?{n}"));
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ROW_COLUMNS} FROM clips c {}",
            sql.where_clause()
        ))?;
        let mut rows = Vec::new();
        for seq in seqs.iter().rev() {
            if rows.len() == limit as usize {
                break;
            }
            sql.values[n - 1] = (*seq).into();
            let row = stmt.query_row(params_from_iter(&sql.values), row_from);
            rows.extend(row.optional()?);
        }
        Ok(rows)
    }

    // Whether the search passed over a clip with more text than the index holds.
    fn long_text_missed(&self, mut sql: Sql, limit: u32, rows: &[Row]) -> rusqlite::Result<bool> {
        sql.conds.push(
            "length(f.data) > 262144 AND f.original = 0 AND f.name IN ('text/plain', 'text/uri-list')"
                .to_string(),
        );
        let text = format!(
            "SELECT c.seq FROM formats f INDEXED BY formats_long
             CROSS JOIN clips c ON c.id = f.clip_id {}",
            sql.where_clause()
        );
        // A full list stopped at its last row, so older clips do not count.
        let oldest = match rows.last() {
            Some(last) if rows.len() == limit as usize => last.seq,
            _ => i64::MIN,
        };
        let mut stmt = self.conn.prepare_cached(&text)?;
        let mut long = stmt.query(params_from_iter(sql.values))?;
        while let Some(r) = long.next()? {
            let seq: i64 = r.get(0)?;
            if seq > oldest && rows.iter().all(|row| row.seq != seq) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // Without a pattern every clip that passes the filters is a hit.
    fn scan(&self, q: &Query, limit: u32, re: Option<&meta::Regex>) -> Result<Found, Error> {
        let mut scan = Scan::new(re, limit);
        // SQLite passes over all clips that a filter leaves out before it comes
        // back here, so it has to be stopped from within.
        let end = scan.started.checked_add(self.search_budget);
        self.stop_at.set(end.map(Stop::At));
        let scanned = self.scan_all(q, &mut scan);
        self.stop_at.set(None);
        if self.past(is_interrupted, scanned)?.is_none() {
            scan.found.cut_short = true;
        }
        Ok(scan.found)
    }

    fn scan_all(&self, q: &Query, scan: &mut Scan<'_>) -> rusqlite::Result<()> {
        let all = self.in_one_view(q, |places| self.scan_between(q, places, scan));
        if self.past(is_damage, all)?.is_some() {
            return Ok(());
        }
        // A statement ends at a row that cannot be read, so from there on each
        // clip gets one of its own. The next `seq` comes from an index.
        // shortcut: that is slower, so fewer clips fit into the budget. Worth
        // more work if people keep using damaged histories.
        scan.found.cut_short = true;
        while scan.found.rows.len() < scan.limit && scan.started.elapsed() <= self.search_budget {
            let next = self
                .conn
                .prepare_cached("SELECT MAX(seq) FROM clips WHERE seq < ?1 AND deleted_at IS NULL")?
                .query_row([scan.below], |r| r.get::<_, Option<i64>>(0));
            let Some(Some(seq)) = self.past(is_damage, next)? else {
                break;
            };
            scan.below = seq;
            let one = self.scan_between(q, (seq, seq), scan);
            self.past(is_damage, one)?;
        }
        Ok(())
    }

    // Looks at the clips between two places, the newest first.
    fn scan_between(&self, q: &Query, places: Places, scan: &mut Scan<'_>) -> rusqlite::Result<()> {
        let (sql, values) = scan_sql(q, places);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        let mut head = Vec::new();
        let mut blob = None;
        while scan.found.rows.len() < scan.limit {
            let Some(r) = rows.next()? else { break };
            if scan.is_late(self) {
                break;
            }
            scan.below = r.get(1)?;
            let mut hit = scan.re.is_none();
            let mut unsure = false;
            if let Some(re) = scan.re {
                'texts: for column in [TITLE_COLUMN, ROW_WIDTH, ROW_WIDTH + 1] {
                    let text = match r.get_ref(column)? {
                        ValueRef::Text(title) => title,
                        ValueRef::Integer(id) => {
                            if read_head(&self.conn, &mut blob, id, HEAD_BYTES, &mut head).is_err()
                            {
                                unsure = true;
                                continue;
                            }
                            &head
                        }
                        _ => continue,
                    };
                    unsure |= text.len() > SCAN_TEXT_BYTES;
                    for (text, end) in searched_texts(text, column == ROW_WIDTH + 1) {
                        let time_left = self.search_budget.saturating_sub(scan.started.elapsed());
                        match matches_in(re, &text, end, time_left) {
                            Some(true) => {
                                hit = true;
                                break 'texts;
                            }
                            Some(false) => {}
                            None => unsure = true,
                        }
                    }
                }
            }
            match hit.then(|| row_from(r)) {
                Some(Ok(row)) => scan.found.rows.push(row),
                Some(Err(_)) => scan.found.cut_short = true,
                None => scan.found.cut_short |= unsure,
            }
        }
        Ok(())
    }
}

// The time was up while SQLite passed over clips, see `StopAt`.
fn is_interrupted(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(ErrorCode::OperationInterrupted)
}

struct Scan<'a> {
    re: Option<&'a meta::Regex>,
    started: Instant,
    limit: usize,
    // The `seq` of the last clip that was looked at.
    below: i64,
    found: Found,
}

impl<'a> Scan<'a> {
    fn new(re: Option<&'a meta::Regex>, limit: u32) -> Scan<'a> {
        Scan {
            re,
            started: Instant::now(),
            limit: limit as usize,
            below: i64::MAX,
            found: Found {
                rows: Vec::new(),
                cut_short: false,
            },
        }
    }

    fn is_late(&mut self, store: &Store) -> bool {
        let late = self.started.elapsed() > store.search_budget;
        self.found.cut_short |= late;
        late
    }
}

// Reads the first `most` bytes. Incremental blob reads touch only the pages of those, however large
// the clip is. Opening one compiles a statement, so the last one is used again if there is one and it
// did not fail.
pub(crate) fn read_head<'c>(
    conn: &'c Connection,
    last: &mut Option<Blob<'c>>,
    format_id: i64,
    most: usize,
    buf: &mut Vec<u8>,
) -> rusqlite::Result<()> {
    let blob = match last.take() {
        Some(mut blob) => {
            blob.reopen(format_id)?;
            blob
        }
        None => conn.blob_open(MAIN_DB, "formats", "data", format_id, true)?,
    };
    let n = blob.size().max(0) as usize;
    buf.resize(n.min(most), 0);
    blob.read_at_exact(buf, 0)?;
    *last = Some(blob);
    Ok(())
}

fn list_sql(from: &str, place: &str, sql: &Sql, limit: u32) -> String {
    format!(
        "SELECT {ROW_COLUMNS} FROM {from} {} ORDER BY {place} DESC LIMIT {limit}",
        sql.where_clause()
    )
}

fn hits_sql(q: &Query, phrase: String, places: Places) -> Sql {
    let mut sql = Sql::new(q);
    let n = sql.bind(phrase.into());
    sql.conds.push(format!("t.clip_text MATCH ?{n}"));
    sql.within("t.rowid", places);
    sql
}

fn scan_sql(q: &Query, places: Places) -> (String, Vec<Value>) {
    let mut sql = Sql::new(q);
    sql.within("c.seq", places);
    let text = format!(
        "SELECT {ROW_COLUMNS}, p.id, u.id FROM clips c
         LEFT JOIN formats p ON p.clip_id = c.id AND p.original = 0 AND p.name = 'text/plain'
         LEFT JOIN formats u ON u.clip_id = c.id AND u.original = 0 AND u.name = 'text/uri-list'
         {} ORDER BY c.seq DESC",
        sql.where_clause()
    );
    (text, sql.values)
}

// What a search looks at in the start of a title or a format, and where the
// searched part of each text ends. A list of files is the path of each.
pub(crate) fn searched_texts(head: &[u8], is_files: bool) -> Vec<(Cow<'_, str>, usize)> {
    let mut cut = head.len().min(SCAN_TEXT_BYTES);
    // Step back to the start of a character that lies across the cut.
    while cut < head.len() && cut > SCAN_TEXT_BYTES - 3 && head[cut] & 0xc0 == 0x80 {
        cut -= 1;
    }
    let (head, rest) = head.split_at(cut);
    if is_files {
        let list = String::from_utf8_lossy(head);
        let whole = match list.rsplit_once('\n') {
            Some((lines, _)) if !rest.is_empty() => lines,
            _ => &list,
        };
        let seen = |uri| {
            let path = Seen::new(&file_path(uri)).text.into_owned();
            let end = path.len();
            (path.into(), end)
        };
        return uri_lines(whole).map(seen).collect();
    }
    let mut text = seen_in(head);
    let end = text.len();
    if !rest.is_empty() {
        text.to_mut().push_str(&seen_in(rest));
    }
    vec![(text, end)]
}

fn seen_in(bytes: &[u8]) -> Cow<'_, str> {
    match String::from_utf8_lossy(bytes) {
        Cow::Borrowed(text) => Seen::new(text).text,
        Cow::Owned(text) => Seen::new(&text).text.into_owned().into(),
    }
}

// Whether there is a match in `text[..end]`, with anchors and word boundaries
// judged on all of `text`. None means that would take longer than `time_left`.
//
// A regex call cannot be interrupted, so the first ones look only at the start
// of the text and show how fast this pattern is before a call on all of it.
// shortcut: a clip that starts easy and turns hard can still overrun the budget.
// 40 KiB of spaces and then 216 KiB of random letters took 3.8 s for
// `[a-f]*a[a-f]{3000}z`. Worth fixing if a pattern people type does this.
fn matches_in(re: &meta::Regex, text: &str, end: usize, time_left: Duration) -> Option<bool> {
    let started = Instant::now();
    let mut look = FIRST_LOOK_BYTES;
    loop {
        let to = text.floor_char_boundary(look.min(end));
        let began = Instant::now();
        if re.is_match(Input::new(text).range(..to)) {
            return Some(true);
        }
        if to == end {
            return Some(false);
        }
        look *= LOOK_GROWTH;
        let next = began.elapsed().mul_f64(look.min(end) as f64 / to as f64);
        if started.elapsed() + next > time_left {
            return None;
        }
    }
}

struct Sql {
    conds: Vec<String>,
    values: Vec<Value>,
}

impl Sql {
    fn new(q: &Query) -> Sql {
        let mut sql = Sql {
            conds: vec!["c.deleted_at IS NULL".to_string()],
            values: Vec::new(),
        };
        if let Some(kind) = q.kind {
            let n = sql.bind((kind as u8).into());
            sql.conds.push(format!("c.kind = ?{n}"));
        }
        // LIKE would only ignore the case of ASCII letters.
        for (column, part) in [
            ("source_app", &q.app),
            ("window_title", &q.window),
            ("page_address", &q.page),
        ] {
            if let Some(part) = part {
                let n = sql.bind(fold(part).into());
                let mut cond = format!("holds(c.{column}, ?{n})");
                if column == "source_app" {
                    cond = format!(
                        "({cond} OR c.source_app IN (SELECT id FROM apps WHERE holds(name, ?{n})))"
                    );
                }
                sql.conds.push(cond);
            }
        }
        if q.kept {
            sql.conds
                .push("(c.keep = 1 OR c.pin IS NOT NULL)".to_string());
        }
        if let Some(name) = &q.group {
            let n = sql.bind(fold(name).into());
            sql.in_groups(&format!(
                "SELECT id FROM clip_groups WHERE fold(name) = ?{n} AND deleted_at IS NULL"
            ));
        }
        if let Some(group) = q.group_id {
            let n = sql.bind(group.0.into());
            sql.in_groups(&format!("SELECT ?{n}"));
        }
        if let Some(after) = q.after {
            let n = sql.bind(after.into());
            sql.conds.push(format!("c.used_at >= ?{n}"));
        }
        if let Some(before) = q.before {
            let n = sql.bind(before.into());
            sql.conds.push(format!("c.used_at < ?{n}"));
        }
        sql
    }

    fn bind(&mut self, v: Value) -> usize {
        self.values.push(v);
        self.values.len()
    }

    // The clips in the groups that a query selects, and in all groups below them.
    fn in_groups(&mut self, top: &str) {
        self.conds.push(format!(
            "c.group_id IN (WITH RECURSIVE tree(id) AS (
                 {top} UNION SELECT g.id FROM clip_groups g JOIN tree ON g.parent = tree.id
             ) SELECT id FROM tree)"
        ));
    }

    fn within(&mut self, place: &str, (first, last): Places) {
        let (first, last) = (self.bind(first.into()), self.bind(last.into()));
        self.conds
            .push(format!("{place} BETWEEN ?{first} AND ?{last}"));
    }

    fn where_clause(&self) -> String {
        format!("WHERE {}", self.conds.join(" AND "))
    }
}

// What the index is asked for. Many links or paths can have one beginning, so of a
// long text the end counts as well.
fn phrase(text: &str) -> String {
    let quoted = |part: String| format!("\"{}\"", one_i(&part).replace('"', "\"\""));
    let start = quoted(text.chars().take(PHRASE_LETTERS).collect());
    let rest = text.chars().count().saturating_sub(PHRASE_LETTERS);
    if rest == 0 {
        return start;
    }
    let end = quoted(text.chars().skip(rest).collect());
    format!("{start} AND {end}")
}

// When to stop the statement that is running, if at all.
#[derive(Clone, Default)]
pub(crate) struct StopAt(Arc<Mutex<Option<Stop>>>);

pub(crate) enum Stop {
    At(Instant),
    // Once another thread sets it.
    When(Arc<AtomicBool>),
}

impl StopAt {
    // A connection that is in use takes no new handler, so this one always stays.
    pub(crate) fn watch(&self, conn: &mut Connection) -> rusqlite::Result<()> {
        let at = self.0.clone();
        let passed = move || {
            at.lock().is_ok_and(|at| match &*at {
                Some(Stop::At(at)) => Instant::now() > *at,
                Some(Stop::When(set)) => set.load(Ordering::Relaxed),
                None => false,
            })
        };
        conn.progress_handler(STEPS_PER_LOOK, Some(passed))
    }

    pub(crate) fn set(&self, at: Option<Stop>) {
        if let Ok(mut current) = self.0.lock() {
            *current = at;
        }
    }
}

pub(crate) fn add_functions(conn: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    conn.create_scalar_function("fold", 1, flags, |ctx| {
        Ok(match ctx.get_raw(0) {
            ValueRef::Text(t) => Some(fold(&String::from_utf8_lossy(t))),
            _ => None,
        })
    })?;
    conn.create_scalar_function("holds", 2, flags, |ctx| {
        Ok(match (ctx.get_raw(0), ctx.get_raw(1)) {
            (ValueRef::Text(t), ValueRef::Text(part)) => holds(t, part),
            _ => false,
        })
    })
}

// Ignores the case of the text. The part has been through `fold`.
fn holds(text: &[u8], part: &[u8]) -> bool {
    if text.is_ascii() {
        let mut places = text.windows(part.len().max(1));
        return part.is_empty() || places.any(|w| w.eq_ignore_ascii_case(part));
    }
    fold(&String::from_utf8_lossy(text)).contains(&*String::from_utf8_lossy(part))
}

// Upper case comes first, so that letters with two lower-case forms, like σ and
// ς or i and ı, end up the same. İ on its own would keep a separate dot.
// Two rare cases are left: ẞ does not match ß in a filter, and an i with a
// separate dot (U+0307) does not match İ anywhere.
pub(crate) fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    s.nfc()
        .map(|c| if c == 'İ' { 'I' } else { c })
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

// Neither the index nor a regex takes the Turkish letters for a form of i.
pub(crate) fn one_i(text: &str) -> String {
    text.replace(['İ', 'ı'], "i")
}

// The same for a regex. No escape sequence in it may hold an i.
pub(crate) fn any_i(pattern: &str) -> String {
    pattern.replace(['i', 'I', 'İ', 'ı'], "[iİı]")
}

fn token_spans(input: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut at = 0;
    while let Some(blank) = input[at..].find(|c: char| !c.is_whitespace()) {
        let start = at + blank;
        let rest = &input[start..];
        let plain = || rest.find(char::is_whitespace).unwrap_or(rest.len());
        at = start + quoted_filter(rest).unwrap_or_else(plain);
        spans.push((start, at));
    }
    spans
}

// The length of a filter like in:"my group" at the start of the text. While the
// second quote is not typed yet, all that follows is the value.
fn quoted_filter(text: &str) -> Option<usize> {
    let (name, value) = text.split_once(":\"")?;
    let Some(len) = value.find('"') else {
        return is_filter(name).then_some(text.len());
    };
    let close = name.len() + 2 + len + 1;
    let one_word = !name.contains(char::is_whitespace);
    let ends = text[close..].chars().next().is_none_or(char::is_whitespace);
    (one_word && ends).then_some(close)
}

fn is_filter(name: &str) -> bool {
    FILTERS.iter().any(|f| f.eq_ignore_ascii_case(name))
}

const FILTERS: [&str; 8] = [
    "kind", "app", "in", "window", "page", "is", "since", "until",
];

// Returns false when the token is not a filter, so it is searched as text.
fn apply_filter(q: &mut Query, token: &str, zone: Zone) -> Result<bool, QueryError> {
    let Some((name, value)) = token.split_once(':') else {
        return Ok(false);
    };
    let quoted = value.strip_prefix('"');
    let value = quoted.map_or(value, |v| v.strip_suffix('"').unwrap_or(v));
    let value = &*one_space(value);
    if value.is_empty() {
        // Between quotes the value is still to come.
        return Ok(quoted.is_some() && is_filter(name));
    }
    let bad = || QueryError::Filter {
        name: name.to_string(),
        value: value.to_string(),
    };
    match name.to_ascii_lowercase().as_str() {
        "kind" => q.kind = Some(parse_kind(value).ok_or_else(bad)?),
        "app" => q.app = Some(value.to_string()),
        "in" => q.group = Some(value.to_string()),
        "window" => q.window = Some(value.to_string()),
        "page" => q.page = Some(value.to_string()),
        "is" if value.eq_ignore_ascii_case("kept") => q.kept = true,
        "since" => q.after = Some(parse_time(value, zone, false).ok_or_else(bad)?),
        "until" => q.before = Some(parse_time(value, zone, true).ok_or_else(bad)?),
        _ => return Ok(false),
    }
    Ok(true)
}

fn parse_kind(v: &str) -> Option<Kind> {
    match v.to_ascii_lowercase().as_str() {
        "text" => Some(Kind::Text),
        "image" => Some(Kind::Image),
        "files" | "file" => Some(Kind::Files),
        "other" => Some(Kind::Other),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Zone {
    now: i64,
    offset_ms: i64,
}

impl Zone {
    fn day_start(self, day: i64) -> i64 {
        day * DAY_MS - self.offset_ms
    }

    fn today(self) -> i64 {
        (self.now + self.offset_ms).div_euclid(DAY_MS)
    }
}

// A span like 3d counts back from now. A date or `today` is read in the user's
// zone; `until` includes the whole day, so it means the start of the next one.
// A date with a time means that moment for both.
fn parse_time(v: &str, zone: Zone, end_of_day: bool) -> Option<i64> {
    let v = &*v.to_ascii_lowercase();
    if let Some(ms) = parse_span(v) {
        return Some(zone.now.saturating_sub(ms));
    }
    let day = match v {
        "today" => zone.today(),
        "yesterday" => zone.today() - 1,
        _ => match v.split_once('t') {
            Some((date, clock)) => {
                return Some(zone.day_start(parse_date(date)?) + parse_clock(clock)?);
            }
            None => parse_date(v)?,
        },
    };
    Some(zone.day_start(day + i64::from(end_of_day)))
}

fn parse_span(v: &str) -> Option<i64> {
    let unit = match v.chars().last()? {
        'h' => HOUR_MS,
        'd' => DAY_MS,
        'w' => 7 * DAY_MS,
        _ => return None,
    };
    let n: i64 = v[..v.len() - 1].parse().ok()?;
    n.checked_mul(unit).filter(|ms| *ms >= 0)
}

fn parse_clock(v: &str) -> Option<i64> {
    let (hours, minutes) = v.split_once(':')?;
    let (h, m): (i64, i64) = (hours.parse().ok()?, minutes.parse().ok()?);
    let ok = (0..24).contains(&h) && (0..60).contains(&m);
    ok.then_some((h * 60 + m) * 60_000)
}

// Days since 1970-01-01.
fn parse_date(v: &str) -> Option<i64> {
    let mut parts = v.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    let year_ok = (1..=9999).contains(&y);
    if parts.next().is_some() || !year_ok || !(1..=12).contains(&m) {
        return None;
    }
    if d < 1 || d > days_in_month(y, m) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

fn days_in_month(y: i64, m: i64) -> i64 {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    match m {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_match(rest: &str) -> Result<Match, QueryError> {
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(Match::All);
    }
    if let Some(pattern) = pattern_in(rest) {
        let re = RegexBuilder::new(pattern)
            .case_insensitive(true)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_CACHE_LIMIT)
            .build()
            .map_err(QueryError::Regex)?;
        return Ok(Match::Regex(re));
    }
    let text: String = one_space(rest).chars().take(MOST_LETTERS).collect();
    let text = text.trim_end();
    let signs = signs(text);
    // A bare `*` or `?` has nothing around it to stand in for, so it stays literal.
    let has_wildcard = |word: &[Sign]| {
        let is_letter = |s: &Sign| matches!(s, Sign::Letter(_));
        word.iter().any(is_letter) && !word.iter().all(is_letter)
    };
    if signs.split(|s| *s == Sign::Letter(' ')).any(has_wildcard) {
        return Ok(Match::Wildcard(text.to_string()));
    }
    let letter = |s: &Sign| match s {
        Sign::Letter(c) => *c,
        Sign::Any => '*',
        Sign::One => '?',
    };
    Ok(Match::Plain(signs.iter().map(letter).collect()))
}

// The regex, if the whole input is one between slashes.
fn pattern_in(input: &str) -> Option<&str> {
    let inside = input.trim().strip_prefix('/')?.strip_suffix('/')?;
    (!inside.is_empty()).then_some(inside)
}

#[derive(Clone, Copy, PartialEq)]
enum Sign {
    Letter(char),
    Any,
    One,
}

// A backslash before a wildcard makes a letter of it, and of a backslash there. In
// a path it is no more than a backslash.
fn signs(text: &str) -> Vec<Sign> {
    let is_path = is_path(text);
    let mut signs = Vec::new();
    let mut slashes = 0usize;
    for c in text.chars() {
        let wildcard = match c {
            '*' => Some(Sign::Any),
            '?' => Some(Sign::One),
            _ => None,
        };
        let is_escaped = wildcard.is_some() && !is_path && slashes % 2 == 1;
        if wildcard.is_some() && !is_path {
            signs.truncate(signs.len() - slashes.div_ceil(2));
        }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
        signs.push(match wildcard {
            Some(wildcard) if !is_escaped => wildcard,
            _ => Sign::Letter(c),
        });
    }
    signs
}

// Whether it has a drive, or a name after a backslash.
fn is_path(text: &str) -> bool {
    let has_drive = |word: &str| {
        let mut chars = word.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.as_str().starts_with(":\\")
    };
    let is_name = |c: char| !c.is_whitespace() && !matches!(c, '*' | '?');
    text.split(' ').any(has_drive)
        || text
            .split('\\')
            .skip(1)
            .any(|name| name.starts_with(is_name))
}

// The words in that order, with any white space between them.
pub(crate) fn words_pattern(text: &str) -> String {
    any_i(&regex::escape(text).replace(' ', r"\s+"))
}

pub(crate) fn wildcard_pattern(pattern: &str) -> String {
    let part = |sign: &Sign| match sign {
        Sign::Letter(c) => words_pattern(c.encode_utf8(&mut [0; 4])),
        Sign::Any => ".*".to_string(),
        Sign::One => ".".to_string(),
    };
    signs(pattern).iter().map(part).collect()
}

// For a pattern that a person typed, or for one that was made of their words.
pub(crate) fn scan_regex(pattern: &str, is_words: bool) -> Result<meta::Regex, QueryError> {
    let syntax = syntax::Config::new()
        .case_insensitive(true)
        .dot_matches_new_line(is_words);
    let limits = meta::Config::new()
        .nfa_size_limit(Some(if is_words {
            LETTERS_SIZE_LIMIT
        } else {
            REGEX_SIZE_LIMIT
        }))
        .hybrid_cache_capacity(REGEX_CACHE_LIMIT);
    meta::Builder::new()
        .syntax(syntax)
        .configure(limits)
        .build(pattern)
        .map_err(|e| {
            QueryError::Regex(match e.size_limit() {
                Some(limit) => regex::Error::CompiledTooBig(limit),
                None => regex::Error::Syntax(e.to_string()),
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Added, Capture, Format, Origin};

    #[test]
    fn a_small_group_is_read_clip_by_clip() {
        let mut store = Store::in_memory().unwrap();
        let few = |store: &Store, input| {
            let q = Query::parse(input, 0, 0).unwrap();
            store.leaves_few_clips(&q).unwrap()
        };
        for i in 0..FEW_CLIPS {
            let word = Capture {
                formats: vec![Format {
                    name: "text/plain".into(),
                    data: format!("word {i}").into(),
                }],
                source_app: None,
                at: i.into(),
                origin: Origin::default(),
            };
            let Added::New(id) = store.add(&word).unwrap() else {
                panic!("not new");
            };
            assert!(few(&store, "word is:kept app:x") && few(&store, "word in:bills"));
            store.set_keep(&[id], true).unwrap();
        }
        assert!(!few(&store, "word is:kept app:x"));
        assert!(!few(&store, "word") && !few(&store, "word app:x"));
    }

    #[test]
    fn hits_come_out_of_the_index_newest_first() {
        let store = Store::in_memory().unwrap();
        for input in ["abc", "kind:text since:1d window:x abc"] {
            let q = Query::parse(input, 0, 0).unwrap();
            let sql = hits_sql(&q, "abc".into(), ALL_PLACES);
            let text = format!("EXPLAIN QUERY PLAN {}", list_sql(HITS, "t.rowid", &sql, 10));
            let mut stmt = store.conn.prepare(&text).unwrap();
            let rows = stmt.query_map(params_from_iter(sql.values), |r| r.get::<_, String>(3));
            let plan: Vec<String> = rows.unwrap().map(|r| r.unwrap()).collect();
            assert_eq!(plan.len(), 2, "{plan:?}");
            assert!(plan[0].starts_with("SCAN t VIRTUAL TABLE"), "{plan:?}");
            assert!(plan[1].contains("clips_seq (seq=?)"), "{plan:?}");
        }
    }
}

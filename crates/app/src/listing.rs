//! What the worker reads for the list of clips. The rows themselves are made in `rows`.

use crate::cues::{file_row, is_code};
use crate::history_view;
use crate::preview::{Content, Preview, file, uris};
use crate::worker::now_ms;
use hoardling_core::{ClipId, Group, GroupId, Kind, Marker, Match, Pin, Query, Row, Store};
use std::mem;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const MOST_ROWS: u32 = 1000;
/// Beside the newest clips of the first page.
const MOST_KEPT: usize = 3;
/// More rows than fit into a window. The list comes with the heads of these, unless that takes longer
/// than `HEADS_TIME`, and the others follow.
const FIRST_HEADS: usize = 40;
const HEADS_TIME: Duration = Duration::from_millis(5);
const HEAD_BYTES: usize = 1024;
const FILE_LIST_BYTES: usize = 4096;
/// As much as a search looks through.
const SEARCHED_BYTES: usize = 256 * 1024;
/// What a head keeps in front of a match, more than a row shows of it.
const BEFORE_MATCH: usize = 64;
const MOST_NAMES: usize = 5;
/// For one text. Only a pattern made for it takes that long.
const LOOK_TIME: Duration = Duration::from_millis(50);

/// The part of the history that is listed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    All,
    Kept,
    Text,
    Code,
    Link,
    Image,
    Files,
    Group(GroupId),
}

impl Place {
    /// Those that are always there, in the order of the window.
    pub const FIXED: [(&str, Place); 7] = [
        ("all", Place::All),
        ("kept", Place::Kept),
        ("text", Place::Text),
        ("code", Place::Code),
        ("link", Place::Link),
        ("image", Place::Image),
        ("files", Place::Files),
    ];

    /// `id` as in `Place` of the window.
    pub fn of(id: &str) -> Place {
        let fixed = Place::FIXED.iter().find(|(name, _)| *name == id);
        let group = || id.parse().ok().map(|id| Place::Group(GroupId(id)));
        fixed
            .map(|(_, place)| *place)
            .or_else(group)
            .unwrap_or_default()
    }

    /// `false` when the search asks for another kind, so that nothing can be in both.
    fn narrow(self, query: &mut Query) -> bool {
        let kind = match self {
            Place::All => return true,
            Place::Kept => {
                query.kept = true;
                return true;
            }
            Place::Group(id) => {
                query.group_id = Some(id);
                return true;
            }
            Place::Text | Place::Code | Place::Link => Kind::Text,
            Place::Image => Kind::Image,
            Place::Files => Kind::Files,
        };
        *query.kind.get_or_insert(kind) == kind
    }

    /// Of the clips that the store finds for this place.
    fn has(self, row: &Row) -> bool {
        match self {
            Place::Code => is_code(&row.preview),
            Place::Link => host(&row.preview).is_some(),
            _ => true,
        }
    }
}

/// What to list, and how much of it the look shows.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    pub input: String,
    pub limit: u32,
    pub place: Place,
    /// How many rows are on screen at once.
    pub page: usize,
    pub kept_first: bool,
    /// The person wants every kept clip above the others.
    pub all_kept_first: bool,
    /// A clip that the list without a search has to hold, however old it is.
    pub around: Option<ClipId>,
    /// More of a clip than fits into one line.
    pub heads: bool,
    pub groups: bool,
}

/// More of a clip than its `Row` has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The start of a text or the part around what the search found, without blank lines in front. Of
    /// files, their names, one in each line.
    pub text: String,
    /// `text` starts in the middle of the clip.
    pub cut: bool,
    /// `text` goes on to the end of the clip.
    pub whole: bool,
}

/// What the search looks for, to show it in the clips that it found.
pub struct Sought {
    text: Option<Marker>,
    app: Option<Marker>,
}

impl Sought {
    fn of(query: &Query) -> Option<Sought> {
        let looks = !matches!(query.matching, Match::All);
        let text = looks.then(|| Marker::new(query).ok()).flatten();
        let app = query.app.as_ref().and_then(|app| {
            let query = Query {
                matching: Match::Plain(app.clone()),
                ..query.clone()
            };
            Marker::new(&query).ok()
        });
        (text.is_some() || app.is_some()).then_some(Sought { text, app })
    }

    /// The first `most` matches in a text, and whether there may be others.
    pub fn in_text(&self, text: &str, most: usize) -> (Vec<Range<usize>>, bool) {
        find(self.text.as_ref(), text, most)
    }

    pub fn in_app(&self, name: &str) -> Vec<Range<usize>> {
        find(self.app.as_ref(), name, usize::MAX).0
    }

    /// Also when it looks for no text at all.
    fn shows_in(&self, text: &str) -> bool {
        self.text.is_none() || !self.in_text(text, 1).0.is_empty()
    }

    /// Fills in what the search found in the preview.
    pub fn mark(&self, preview: &mut Preview) {
        /// Every match has a mark of its own to draw.
        const MOST: usize = 1000;
        let mut left = MOST;
        let mut look = |text: &str| {
            let (found, more) = self.in_text(text, left);
            left -= found.len();
            preview.more_matches |= more;
            found
        };
        match &preview.content {
            Content::Text(text) | Content::Colour(text, _) => preview.matches = look(text),
            Content::Files(files) => {
                let found = files.iter().map(|f| (look(&f.name), look(&f.folder)));
                preview.file_matches = found.collect();
            }
            Content::Nothing | Content::Image(_) => {}
        }
    }
}

fn find(marker: Option<&Marker>, text: &str, most: usize) -> (Vec<Range<usize>>, bool) {
    let Some(marker) = marker else {
        return Default::default();
    };
    let found = marker.marks(text, most, Instant::now() + LOOK_TIME);
    (found.ranges, found.cut_short)
}

/// The answer to `Wanted`.
#[derive(Default)]
pub struct Listing {
    pub rows: Vec<Row>,
    /// Of the first rows, as far as they are read.
    pub heads: Vec<Option<Head>>,
    pub sought: Option<Arc<Sought>>,
    /// The search did not get to the end of every clip.
    pub cut_short: bool,
    /// There are more clips like these than `rows` has.
    pub more: bool,
    /// How many there are in the whole history.
    pub clips: u64,
    /// The same for the kept ones, and whether there are more. A search does not look for them.
    pub kept: (u64, bool),
    pub groups: Option<Vec<Group>>,
    /// Where the kept clips of the first page are in `rows`.
    pub section: Range<usize>,
    /// The last of them, if there are others that the first page does not show.
    pub more_kept: bool,
}

impl Listing {
    /// The first row that is in its usual place.
    pub fn newest(&self) -> usize {
        if self.section.start == 0 {
            self.section.end
        } else {
            0
        }
    }
}

/// The heads that a listing came without.
pub struct Rest {
    pub ticket: u64,
    /// The number of the first of `rows` in the listing.
    pub from: usize,
    rows: std::vec::IntoIter<Row>,
    sought: Option<Arc<Sought>>,
    heads: bool,
}

pub fn list(
    store: &Store,
    wanted: &Wanted,
    ticket: u64,
) -> Result<(Listing, Option<Rest>), String> {
    let now = now_ms();
    let query = Query::parse(&wanted.input, now, hoardling_sys::utc_offset_minutes(now));
    let mut query = query.map_err(|e| e.to_string())?;
    let sought = Sought::of(&query).map(Arc::new);
    let place = wanted.place;
    let mut listing = Listing {
        sought: sought.clone(),
        clips: store.clips().map_err(|e| e.to_string())?,
        ..Default::default()
    };
    if place.narrow(&mut query) {
        // shortcut: the store does not know these two apart, so only the newest texts are looked at.
        // Give them a column of their own if people miss older ones.
        let picky = matches!(place, Place::Code | Place::Link);
        let limit = wanted.limit * if picky { 10 } else { 1 };
        let found = store.search_report(&query, limit);
        let found = found.map_err(|e| e.to_string())?;
        listing.more = found.cut_short || found.rows.len() == limit as usize;
        listing.cut_short = found.cut_short;
        listing.rows = found.rows;
        listing.rows.retain(|row| place.has(row));
        listing.more |= listing.rows.len() > wanted.limit as usize;
        listing.rows.truncate(wanted.limit as usize);
    }
    if wanted.input.is_empty() {
        look_for_kept(store, wanted, &mut listing)?;
    }
    if wanted.groups {
        listing.groups = store.groups().ok();
    }

    let mut rest = None;
    if wanted.heads || sought.is_some() {
        let start = Instant::now();
        let first = listing.rows.iter().take(FIRST_HEADS);
        let first = first.take_while(|_| start.elapsed() < HEADS_TIME);
        let heads = first.map(|row| head(store, row, sought.as_deref(), wanted.heads));
        listing.heads = heads.collect();
        let from = listing.heads.len();
        let others = listing.rows[from..].to_vec();
        rest = (!others.is_empty()).then(|| Rest {
            ticket,
            from,
            rows: others.into_iter(),
            sought,
            heads: wanted.heads,
        });
    }
    Ok((listing, rest))
}

impl Rest {
    /// The next ones, up to the end or until `stop`.
    pub fn read(&mut self, store: &Store, mut stop: impl FnMut() -> bool) -> Vec<Option<Head>> {
        let mut heads = Vec::with_capacity(self.rows.len());
        while !stop()
            && let Some(row) = self.rows.next()
        {
            heads.push(head(store, &row, self.sought.as_deref(), self.heads));
        }
        self.from += heads.len();
        heads
    }

    pub fn is_done(&self) -> bool {
        self.rows.len() == 0
    }
}

pub fn is_kept(row: &Row) -> bool {
    row.keep || row.pin.is_some()
}

fn look_for_kept(store: &Store, wanted: &Wanted, listing: &mut Listing) -> Result<(), String> {
    let opens = wanted.place == Place::All;
    let all_here = opens && !listing.more;
    let kept = if all_here {
        let kept = listing.rows.iter().filter(|row| is_kept(row));
        listing.kept.0 = kept.clone().count() as u64;
        let kept = kept.filter(|row| row.pin.is_none());
        // More of them are never needed for the first page.
        kept.take(wanted.page + MOST_KEPT).cloned().collect()
    } else {
        let Ok(mut query) = Query::parse("", 0, 0) else {
            return Ok(());
        };
        query.kept = true;
        let kept = store.search(&query, wanted.limit).unwrap_or_default();
        listing.kept = (kept.len() as u64, kept.len() == wanted.limit as usize);
        kept
    };
    if opens {
        let page = mem::take(&mut listing.rows);
        let is_here = |id: ClipId| page.iter().any(|row| row.id == id);
        let is_far = wanted.around.is_some_and(|id| !is_here(id));
        let (limit, all_first) = (wanted.limit, wanted.all_kept_first);
        let rows = history_view::history(store, page, limit, all_first, wanted.around);
        listing.rows = rows.map_err(|e| e.to_string())?;
        if is_far || all_first {
            return Ok(());
        }
        listing.section = arrange(&mut listing.rows, &kept, wanted.page, wanted.kept_first);
        let shown = listing.rows.iter().take(wanted.page);
        let shown = shown.filter(|row| is_kept(row)).count() as u64;
        listing.more_kept = !listing.section.is_empty() && listing.kept.0 > shown;
    }
    Ok(())
}

/// Puts the newest kept clips that are not among the newest of all on the first page: below those, or
/// above them. Gives their new place. A page that is too small for both gets none. Pinned clips have
/// their own place at the ends.
fn arrange(rows: &mut Vec<Row>, kept: &[Row], page: usize, first: bool) -> Range<usize> {
    if rows.len() <= page {
        return 0..0;
    }
    for count in (1..=MOST_KEPT.min(page / 2)).rev() {
        let newest = page - count;
        let is_new = |row: &Row| rows[..newest].iter().any(|new| new.id == row.id);
        let older = kept.iter().filter(|row| row.pin.is_none() && !is_new(row));
        let older = older.take(count);
        let older: Vec<Row> = older.cloned().collect();
        if older.len() < count {
            continue;
        }
        rows.retain(|row| older.iter().all(|kept| kept.id != row.id));
        let on_top = |row: &&Row| row.pin == Some(Pin::Top);
        let at = if first {
            rows[..newest].iter().take_while(on_top).count()
        } else {
            newest
        };
        rows.splice(at..at, older);
        return at..at + count;
    }
    0..0
}

fn head(store: &Store, row: &Row, sought: Option<&Sought>, more: bool) -> Option<Head> {
    let line = match row.kind {
        Kind::Text => &row.preview,
        Kind::Files => file_row(&row.preview).0,
        Kind::Image | Kind::Other => return None,
    };
    let hidden = sought.filter(|sought| !sought.shows_in(line));
    if hidden.is_none() && !more {
        return None;
    }
    let most = match row.kind {
        _ if hidden.is_some() => SEARCHED_BYTES,
        Kind::Files => FILE_LIST_BYTES,
        _ => HEAD_BYTES,
    };
    let data = store.head(row.id, row.kind, most).ok()??;
    let whole = data.len() < most;
    let text = String::from_utf8_lossy(&data);
    if row.kind == Kind::Files {
        return names(&text, whole, hidden);
    }
    let found = hidden.and_then(|sought| sought.in_text(&text, 1).0.pop());
    if found.is_none() && !more {
        return None;
    }
    part(&text, whole, found.map(|found| found.start))
}

/// `None` when there is nothing in it that the line of the row does not say.
fn part(text: &str, whole: bool, found: Option<usize>) -> Option<Head> {
    let start = text.find(|c: char| !c.is_whitespace())?;
    let start = text[..start].rfind('\n').map_or(0, |end| end + 1);
    let near = found.map_or(0, |at| {
        text.floor_char_boundary(at.saturating_sub(BEFORE_MATCH))
    });
    let from = start.max(near);
    let end = text.floor_char_boundary(from + HEAD_BYTES);
    let head = Head {
        text: text[from..end].to_string(),
        cut: near > start,
        whole: whole && end == text.len(),
    };
    (head.cut || head.text.contains('\n')).then_some(head)
}

fn names(list: &str, whole: bool, hidden: Option<&Sought>) -> Option<Head> {
    // The last one may not be whole.
    let list = match list.rfind('\n') {
        Some(end) if !whole => &list[..end],
        _ => list,
    };
    let mut names: Vec<String> = uris(list).map(|uri| file(uri).name).collect();
    // A name with a line break in it would be two.
    names
        .iter_mut()
        .for_each(|name| *name = name.replace('\n', " "));
    let found = hidden.and_then(|sought| names.iter().position(|name| sought.shows_in(name)));
    if let Some(at) = found {
        names[..=at].rotate_right(1);
    }
    names.truncate(MOST_NAMES);
    (names.len() > 1).then(|| Head {
        text: names.join("\n"),
        cut: false,
        whole: false,
    })
}

/// Of a web address that is alone on its line. What stands before an `@` is not the host, however
/// much it looks like one.
pub fn host(line: &str) -> Option<&str> {
    let is_web = |scheme: &str| {
        ["http", "https"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
    };
    let rest = match line.split_once("://") {
        Some((scheme, rest)) if is_web(scheme) => rest,
        None if line.starts_with("www.") => line,
        _ => return None,
    };
    if line.contains(char::is_whitespace) {
        return None;
    }
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let host = rest[..end].rsplit('@').next()?;
    // The colons of an address in brackets are no port.
    let host = match host.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => host,
    };
    let host = host.strip_prefix("www.").unwrap_or(host);
    (!host.is_empty()).then_some(host)
}

#[cfg(test)]
// Many texts here have one match.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;
    use hoardling_core::{Added, Capture, ClipId, Format, Origin};

    fn add(store: &mut Store, at: i64, name: &str, data: &str) -> ClipId {
        let clip = Capture {
            formats: vec![Format {
                name: name.into(),
                data: data.into(),
            }],
            source_app: Some("notepad.exe".into()),
            at,
            origin: Origin::default(),
        };
        match store.add(&clip).unwrap() {
            Added::New(id) => id,
            _ => panic!("not new"),
        }
    }

    fn wanted(input: &str) -> Wanted {
        Wanted {
            input: input.into(),
            limit: MOST_ROWS,
            page: 5,
            ..Default::default()
        }
    }

    fn lines(listing: &Listing) -> Vec<&str> {
        listing
            .rows
            .iter()
            .map(|row| row.preview.as_str())
            .collect()
    }

    fn numbered(kept: &[usize], clips: usize) -> Store {
        let mut store = Store::in_memory().unwrap();
        for n in 1..=clips {
            let id = add(&mut store, n as i64, "text/plain", &n.to_string());
            if kept.contains(&n) {
                store.set_keep(&[id], true).unwrap();
            }
        }
        store
    }

    #[test]
    fn the_first_page_ends_with_kept_clips_that_are_not_new() {
        let store = numbered(&[1, 2, 3, 4, 8], 9);
        let (listing, _) = list(&store, &wanted(""), 0).unwrap();
        // Half of such a small page at most.
        assert_eq!(
            lines(&listing),
            ["9", "8", "7", "4", "3", "6", "5", "2", "1"]
        );
        assert_eq!((listing.section.clone(), listing.newest()), (3..5, 0));
        assert_eq!((listing.kept, listing.more_kept), ((5, false), true));

        let on_top = Wanted {
            kept_first: true,
            page: 6,
            ..wanted("")
        };
        let (listing, _) = list(&store, &on_top, 0).unwrap();
        assert_eq!(
            lines(&listing),
            ["4", "3", "2", "9", "8", "7", "6", "5", "1"]
        );
        assert_eq!((listing.section.clone(), listing.newest()), (0..3, 3));
    }

    #[test]
    fn kept_clips_that_are_new_or_fit_anyway_stay_where_they_are() {
        for (kept, clips) in [(&[8, 9][..], 9), (&[1][..], 5), (&[], 9)] {
            let store = numbered(kept, clips);
            let (listing, _) = list(&store, &wanted(""), 0).unwrap();
            let usual: Vec<String> = (1..=clips).rev().map(|n| n.to_string()).collect();
            assert_eq!(lines(&listing), usual, "{kept:?}");
            assert!(listing.section.is_empty() && !listing.more_kept);
            assert_eq!(listing.kept.0, kept.len() as u64);
        }
    }

    #[test]
    fn older_kept_clips_than_the_list_holds_are_found() {
        let store = numbered(&[1, 2], 9);
        let short = Wanted {
            limit: 6,
            ..wanted("")
        };
        let (listing, _) = list(&store, &short, 0).unwrap();
        assert_eq!(lines(&listing), ["9", "8", "7", "2", "1", "6", "5", "4"]);
        assert_eq!((listing.kept, listing.more), ((2, false), true));
    }

    #[test]
    fn a_search_keeps_the_usual_order() {
        let store = numbered(&[1, 10], 12);
        let (listing, _) = list(&store, &wanted("1"), 0).unwrap();
        assert_eq!(lines(&listing), ["12", "11", "10", "1"]);
        assert!(listing.section.is_empty());
    }

    #[test]
    fn a_place_has_only_its_clips_and_keeps_the_search() {
        let mut store = Store::in_memory().unwrap();
        add(
            &mut store,
            1,
            "text/plain",
            "let total = items.iter().sum();",
        );
        add(&mut store, 2, "text/plain", "https://example.org/total");
        add(&mut store, 3, "text/uri-list", "file:///home/total.txt");
        let kept = add(&mut store, 4, "text/plain", "in total");
        add(&mut store, 5, "text/plain", "other");
        store.set_keep(&[kept], true).unwrap();
        let group = store.add_group(None, "Work").unwrap();
        store.set_group(&[kept], Some(group)).unwrap();
        let group = group.0.to_string();
        for (id, all, found) in [
            ("all", 5, 4),
            ("kept", 1, 1),
            ("text", 4, 3),
            ("code", 1, 1),
            ("link", 1, 1),
            ("image", 0, 0),
            ("files", 1, 1),
            (group.as_str(), 1, 1),
            ("unknown", 5, 4),
        ] {
            for (input, rows) in [("", all), ("total", found), ("kind:image", 0)] {
                let wanted = Wanted {
                    place: Place::of(id),
                    ..wanted(input)
                };
                let (listing, _) = list(&store, &wanted, 0).unwrap();
                assert_eq!(listing.rows.len(), rows, "{input} in {id}");
                assert_eq!(listing.clips, 5);
            }
        }
    }

    #[test]
    fn a_match_far_inside_a_clip_comes_with_what_is_around_it() {
        let mut store = Store::in_memory().unwrap();
        let far = format!(
            "Hello,\n\n{}the needle is here\nand so on",
            "word ".repeat(200)
        );
        add(&mut store, 1, "text/plain", &far);
        add(&mut store, 2, "text/plain", "a needle\nin front");
        let list_of_files = "file:///a.txt\r\nfile:///b.txt\r\nfile:///needle.txt\r\n";
        add(&mut store, 3, "text/uri-list", list_of_files);
        let (listing, rest) = list(&store, &wanted("needle"), 0).unwrap();
        assert!(rest.is_none());
        let [Some(files), None, Some(text)] = &listing.heads[..] else {
            panic!("{:?}", listing.heads);
        };
        assert_eq!(files.text, "needle.txt\na.txt\nb.txt");
        assert!(text.cut && text.whole);
        let at = text.text.find("needle").unwrap();
        assert!(at <= BEFORE_MATCH, "{at}");
        assert!(text.text.ends_with("here\nand so on"));
    }

    #[test]
    fn a_look_with_one_line_reads_no_more_of_a_clip() {
        let mut store = Store::in_memory().unwrap();
        add(&mut store, 1, "text/plain", "\n\n  one\n    two\n");
        add(&mut store, 2, "text/plain", "\nsingle");
        let (listing, rest) = list(&store, &wanted(""), 0).unwrap();
        assert!(listing.heads.is_empty() && rest.is_none());
        let more = Wanted {
            heads: true,
            ..wanted("")
        };
        let (listing, _) = list(&store, &more, 0).unwrap();
        let head = Head {
            text: "  one\n    two\n".into(),
            cut: false,
            whole: true,
        };
        assert_eq!(listing.heads, [None, Some(head)]);
    }

    #[test]
    fn the_heads_of_later_rows_follow() {
        let mut store = Store::in_memory().unwrap();
        for n in 0..FIRST_HEADS as i64 + 3 {
            add(&mut store, n, "text/plain", &format!("{n}\nmore"));
        }
        let more = Wanted {
            heads: true,
            ..wanted("")
        };
        let (listing, rest) = list(&store, &more, 7).unwrap();
        let mut rest = rest.unwrap();
        assert_eq!((rest.ticket, rest.from), (7, listing.heads.len()));
        let from = rest.from;
        let mut asked = 0;
        let heads = rest.read(&store, || {
            asked += 1;
            asked > 2
        });
        assert_eq!((heads.len(), rest.from), (2, from + 2));
        assert!(!rest.is_done());
        rest.read(&store, || false);
        assert!(rest.is_done() && rest.from == listing.rows.len());
    }

    #[test]
    fn hosts_are_those_a_browser_would_open() {
        for (line, wanted) in [
            ("https://www.bahn.de/buchung?a=b", Some("bahn.de")),
            ("HTTP://example.org:8080", Some("example.org")),
            ("www.example.org/a", Some("example.org")),
            ("https://bank.example@evil.example/x", Some("evil.example")),
            ("https://evil.example\\@bank.example", Some("evil.example")),
            ("https://a:b@[fe80::1]:80/", Some("[fe80::1]")),
            ("https://", None),
            ("ftp://example.org", None),
            ("see https://example.org", None),
            ("https://example.org and more", None),
            ("example.org", None),
        ] {
            assert_eq!(host(line), wanted, "{line}");
        }
    }

    #[test]
    fn the_preview_shows_what_was_found() {
        let query = Query::parse("one app:pad", 0, 0).unwrap();
        let sought = Sought::of(&query).unwrap();
        assert_eq!(sought.in_app("notepad"), [4..7]);
        let format = |name: &str, data: &str| Format {
            name: name.into(),
            data: data.into(),
        };
        let marked = |format| {
            let mut preview = Preview::of(vec![format], (1, 1), || false).unwrap();
            sought.mark(&mut preview);
            preview
        };
        let text = marked(format("text/plain", "one, two, One"));
        assert_eq!(text.matches, [0..3, 10..13]);
        let files = marked(format("text/uri-list", "file:///one/a\r\nfile:///b/one"));
        let found = [(vec![], vec![1..4]), (vec![0..3], vec![])];
        assert_eq!(files.file_matches, found);
        assert!(Sought::of(&Query::parse("is:kept", 0, 0).unwrap()).is_none());
    }
}

//! The rows of the list of clips. Each is made when the window asks for it, from what the worker has
//! read for the whole list.

use crate::cues::{file_row, is_code, set_age, spans};
use crate::lang::Lang;
use crate::listing::{Head, Listing, Sought, host, is_kept};
use crate::pictures::Pictures;
use crate::preview::fit;
use crate::settings::Look;
use crate::worker::now_ms;
use crate::{ClipRow, PreviewKind, SlipLine};
use hoardling_core::transform::hex_colour;
use hoardling_core::{ClipId, Kind, Row};
use hoardling_sys::utc_offset_minutes;
use slint::{
    Color, Image, Model, ModelNotify, ModelRc, ModelTracker, SharedPixelBuffer, SharedString,
    VecModel,
};
use std::any::Any;
use std::borrow::Cow;
use std::cell::RefCell;
use std::mem;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// As many as the history keeps of the first line.
const LONGEST_LINE: usize = 200;
/// A narrow window shows this many letters. A match that ends behind them moves to the front.
const IN_SIGHT: usize = 32;
/// What stays in front of it then, at most.
const BEFORE_MATCH: usize = 16;
const MOST_MATCHES: usize = 50;
const SLIP_LINES: usize = 4;
/// Lines of a slip are not stretched to its whole width below this many letters.
const SLIP_WIDTH: usize = 32;

/// What a look shows of the clips in its list.
#[derive(Debug, Clone, Copy)]
pub struct Shows {
    /// The open row has a second line for more of the clip.
    pub next_line: bool,
    /// How many names it has after the first one of a clip of files.
    pub files: usize,
    pub kept_first: bool,
    /// When a clip was copied. It takes a third of the time for a row, so only a look that shows it
    /// gets it.
    pub time: bool,
    /// How many rows its first window has, for the time before that is there.
    pub page: usize,
}

impl Shows {
    pub fn of(look: Look) -> Shows {
        let one_line = |page| Shows {
            next_line: false,
            files: 0,
            kept_first: false,
            time: false,
            page,
        };
        let more = |files, page| Shows {
            next_line: true,
            files,
            ..one_line(page)
        };
        match look {
            Look::Sheet => Shows {
                kept_first: true,
                ..one_line(11)
            },
            Look::Menu => more(2, 9),
            Look::Workbench => Shows {
                time: true,
                ..one_line(16)
            },
            Look::Glide => more(4, 11),
            Look::Still => more(2, 9),
            Look::Inset => one_line(10),
        }
    }
}

/// How the rows are to look.
#[derive(Clone)]
pub struct Style {
    pub lang: Arc<Lang>,
    pub shows: Shows,
    /// Every text gets a small picture of its first lines.
    pub slips: bool,
    /// What is in the clips is not to be seen. Their text comes without it, and pictures are left out.
    pub hides: bool,
    pub pictures: Rc<Pictures>,
}

pub struct Rows {
    state: RefCell<State>,
    changed: ModelNotify,
}

struct State {
    style: Style,
    now: i64,
    sought: Option<Arc<Sought>>,
    rows: Vec<Row>,
    /// Of the first of them.
    heads: Vec<Option<Head>>,
    /// Those that the window has asked for.
    made: Vec<Option<ClipRow>>,
    section: Range<usize>,
    open: usize,
    /// In the order they were picked, and none while there is only the open one.
    picked: Vec<ClipId>,
}

impl Rows {
    pub fn new(listing: Listing, open: usize, style: Style) -> Rows {
        Rows {
            state: RefCell::new(State::new(listing, open, style)),
            changed: ModelNotify::default(),
        }
    }

    /// For the same search, so what is picked stays picked.
    pub fn replace(&self, listing: Listing, open: usize, style: Style) {
        let mut state = State::new(listing, open, style);
        let mut picked = mem::take(&mut self.state.borrow_mut().picked);
        picked.retain(|id| state.rows.iter().any(|row| row.id == *id));
        if picked.len() > 1 {
            state.picked = picked;
        }
        self.state.replace(state);
        self.changed.reset();
    }

    pub fn len(&self) -> usize {
        self.state.borrow().rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, at: usize) -> Option<Row> {
        self.state.borrow().rows.get(at).cloned()
    }

    pub fn all(&self) -> Vec<Row> {
        self.state.borrow().rows.clone()
    }

    /// Changes the rows of these clips.
    pub fn change(&self, ids: &[ClipId], change: impl Fn(&mut Row)) {
        for id in ids {
            let Some(at) = self.position(*id) else {
                continue;
            };
            change(&mut self.state.borrow_mut().rows[at]);
            self.make_again(vec![at]);
        }
    }

    pub fn id(&self, at: usize) -> Option<ClipId> {
        self.state.borrow().rows.get(at).map(|row| row.id)
    }

    pub fn position(&self, id: ClipId) -> Option<usize> {
        self.state.borrow().rows.iter().position(|row| row.id == id)
    }

    pub fn sought(&self) -> Option<Arc<Sought>> {
        self.state.borrow().sought.clone()
    }

    /// Where the row is that was open last.
    pub fn opened(&self) -> usize {
        self.state.borrow().open
    }

    /// The open row may show another part of its clip than the others.
    pub fn open(&self, at: usize) {
        let old = mem::replace(&mut self.state.borrow_mut().open, at);
        if old != at {
            let looks_other = |at: &usize| self.state.borrow().looks_other_when_open(*at);
            self.make_again([old, at].into_iter().filter(looks_other).collect());
        }
    }

    pub fn picked(&self) -> Vec<ClipId> {
        self.state.borrow().picked.clone()
    }

    /// In the order they were picked. One alone is not picked, but open.
    pub fn pick(&self, ids: Vec<ClipId>) {
        let ids = if ids.len() < 2 { Vec::new() } else { ids };
        let old = mem::replace(&mut self.state.borrow_mut().picked, ids);
        let state = self.state.borrow();
        if old != state.picked {
            let rows = state.rows.iter().enumerate();
            let is_one = |id: &ClipId| old.contains(id) || state.picked.contains(id);
            let changed = rows.filter(|(_, row)| is_one(&row.id));
            let changed = changed.map(|(at, _)| at).collect();
            drop(state);
            self.make_again(changed);
        }
    }

    /// Gives the place where it was.
    pub fn remove(&self, id: ClipId) -> Option<usize> {
        let at = self.position(id)?;
        let mut picked = self.picked();
        picked.retain(|other| *other != id);
        self.pick(picked);
        let mut state = self.state.borrow_mut();
        state.rows.remove(at);
        state.made.remove(at);
        if at < state.heads.len() {
            state.heads.remove(at);
        }
        // The next one at its place is not open yet.
        state.open = match state.open {
            open if at == open => usize::MAX,
            open if at < open => open - 1,
            open => open,
        };
        let Range { start, end } = state.section.clone();
        let borders = !state.section.is_empty();
        state.section = start - usize::from(at < start)..end - usize::from(at < end);
        let section = state.section.clone();
        drop(state);
        self.changed.row_removed(at, 1);
        if borders {
            self.make_again(vec![section.start, section.end]);
        }
        Some(at)
    }

    /// `from` is the number of the first row that they belong to.
    pub fn add_heads(&self, from: usize, heads: Vec<Option<Head>>) {
        let mut state = self.state.borrow_mut();
        if state.heads.len() != from {
            return;
        }
        let new = heads.iter().enumerate().filter(|(_, head)| head.is_some());
        let new = new.map(|(at, _)| from + at);
        let made = |at: &usize| state.made.get(*at).is_some_and(Option::is_some);
        let shown = new.filter(made).collect();
        state.heads.extend(heads);
        drop(state);
        self.make_again(shown);
    }

    /// The picture of this clip is there.
    pub fn has_picture(&self, id: ClipId) {
        self.make_again(self.position(id).into_iter().collect());
    }

    fn make_again(&self, rows: Vec<usize>) {
        for at in rows {
            let mut state = self.state.borrow_mut();
            let Some(made) = state.made.get_mut(at) else {
                continue;
            };
            *made = None;
            drop(state);
            self.changed.row_changed(at);
        }
    }
}

impl Model for Rows {
    type Data = ClipRow;

    fn row_count(&self) -> usize {
        self.len()
    }

    // The window asks for the same row again and again, also for a single field of it.
    fn row_data(&self, at: usize) -> Option<ClipRow> {
        let mut state = self.state.borrow_mut();
        if let Some(made) = state.made.get(at)? {
            return Some(made.clone());
        }
        let row = state.make(at)?;
        state.made[at] = Some(row.clone());
        Some(row)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.changed
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl State {
    fn new(listing: Listing, open: usize, style: Style) -> State {
        State {
            style,
            now: now_ms(),
            sought: listing.sought,
            made: vec![None; listing.rows.len()],
            rows: listing.rows,
            heads: listing.heads,
            section: listing.section,
            open,
            picked: Vec::new(),
        }
    }

    fn looks_other_when_open(&self, at: usize) -> bool {
        let is_image = |row: &Row| row.kind == Kind::Image;
        self.rows.get(at).is_some_and(is_image)
            || self.style.shows.next_line && self.heads.get(at).is_some_and(Option::is_some)
    }

    fn make(&self, at: usize) -> Option<ClipRow> {
        let row = self.rows.get(at)?;
        let lang = &*self.style.lang;
        let head = self.heads.get(at).and_then(Option::as_ref);
        let is_open = at == self.open;
        let shows_more = is_open && self.style.shows.next_line;
        let Range { start, end } = self.section;
        let picked = self.picked.iter().position(|id| *id == row.id);

        let mut shown = ClipRow {
            id: row.id.0.to_string().into(),
            source: source_name(row),
            size: crate::transfer_view::size(lang, row.size).into(),
            pinned: is_kept(row),
            starts_section: start < end && (at == start || at == end),
            marked: picked.is_some(),
            order: picked
                .map(|n| (n + 1).to_string())
                .unwrap_or_default()
                .into(),
            ..Default::default()
        };
        if self.style.shows.time {
            shown.time = when(lang, row.used_at, self.now, utc_offset_minutes).into();
        }
        let since = self.now.saturating_sub(row.used_at).max(0) as u64;
        set_age(&mut shown, Duration::from_millis(since), lang);
        match row.kind {
            Kind::Text => match hex_colour(&row.preview) {
                Some([r, g, b, a]) => {
                    shown.kind = PreviewKind::Colour;
                    shown.colour = Color::from_argb_u8(a, r, g, b);
                    shown.line = row.preview.as_str().into();
                    let [r, g, b] = [r, g, b].map(|part| part.to_string());
                    let parts = [("red", &*r), ("green", &*g), ("blue", &*b)];
                    shown.second = lang.say("list.rgb", &parts).into();
                }
                None => self.show_text(&mut shown, row, head, shows_more),
            },
            Kind::Files => {
                shown.kind = PreviewKind::Files;
                let (name, more) = file_row(&row.preview);
                let mut names = head.map_or(name, |head| &head.text).lines();
                shown.line = names.next().unwrap_or_default().into();
                shown.more = more.into();
                if shows_more {
                    let files: Vec<SharedString> = names
                        .take(self.style.shows.files)
                        .map(SharedString::from)
                        .collect();
                    shown.second = left_over(more, files.len()).into();
                    shown.files = ModelRc::new(VecModel::from(files));
                }
            }
            Kind::Image => {
                shown.kind = PreviewKind::Image;
                let size = row.preview.strip_prefix("Image ").and_then(|size| {
                    let (width, height) = size.split_once('x')?;
                    Some((width.parse().ok()?, height.parse().ok()?))
                });
                shown.line = size.map_or(row.preview.as_str().into(), |size| pixels(lang, size));
                let picture = (!self.style.hides)
                    .then(|| self.style.pictures.get(row.id, is_open))
                    .flatten();
                shown.thumbnail = picture.unwrap_or_else(|| empty_picture(size));
            }
            Kind::Other => shown.line = row.preview.as_str().into(),
        }
        if let Some(sought) = &self.sought {
            let mark = |text: &str, found: Vec<Range<usize>>| {
                if found.is_empty() {
                    ModelRc::default()
                } else {
                    spans(text, &found)
                }
            };
            shown.source_matches = mark(&shown.source, sought.in_app(&shown.source));
            shown.matches = mark(&shown.line, sought.in_text(&shown.line, MOST_MATCHES).0);
        }
        if shown.line.is_empty() {
            shown.line = lang.say("list.blank", &[]).into();
        }
        Some(shown)
    }

    fn show_text(&self, shown: &mut ClipRow, row: &Row, head: Option<&Head>, shows_more: bool) {
        shown.kind = if is_code(&row.preview) {
            PreviewKind::Code
        } else {
            PreviewKind::Prose
        };
        shown.host = host(&row.preview).unwrap_or_default().into();
        if self.style.slips && shown.host.is_empty() {
            let slips = slips(head.map_or(&row.preview, |head| &head.text));
            shown.slips = ModelRc::new(VecModel::from(slips));
        }

        let cut = head.is_some_and(|head| head.cut);
        let text = match head {
            Some(head) if shows_more => Cow::from(&head.text),
            Some(head) if cut => {
                Cow::from(head.text.split_whitespace().collect::<Vec<_>>().join(" "))
            }
            _ => Cow::from(&row.preview),
        };
        let found = self.sought.as_ref();
        let found = found.and_then(|sought| sought.in_text(&text, 1).0.pop());
        let (line, end) = line_with(&text, cut, found);
        shown.line = line.into();
        if let Some(head) = head.filter(|_| shows_more) {
            let next = text[end..].lines().find(|line| !line.trim().is_empty());
            shown.second = match next {
                Some(next) => {
                    let next = next.trim_end().replace('\t', "    ");
                    first_letters(&next, LONGEST_LINE).into()
                }
                None if head.whole && text.ends_with('\n') => {
                    self.style.lang.say("list.line-break", &[]).into()
                }
                None => SharedString::new(),
            };
        }
    }
}

/// The line of `text` to show, and where it ends: the first one that is not blank, or the one with
/// what the search found, from shortly before that if it would be out of sight. `cut` is for a text
/// that starts in the middle of a clip.
fn line_with(text: &str, cut: bool, found: Option<Range<usize>>) -> (String, usize) {
    let blank = |text: &str| text.len() - text.trim_start().len();
    let first = blank(text);
    let near = found.as_ref().map_or(first, |found| found.start.max(first));
    let line = text[..near].rfind('\n').map_or(0, |end| end + 1);
    let line = line + blank(&text[line..]);
    let end = text[line..].find('\n').map_or(text.len(), |end| line + end);

    let mut from = line;
    if let Some(found) = found {
        let start = found.start.clamp(line, end);
        let stop = found.end.clamp(start, end);
        if text[line..stop].chars().count() > IN_SIGHT {
            let before = text[line..start].char_indices().rev();
            let earliest = before.take(BEFORE_MATCH).last();
            from = earliest.map_or(start, |(at, _)| line + at);
            // At the start of a word, if there is one.
            let space = text[from..start].find(char::is_whitespace);
            if let Some(space) = space.filter(|_| from > line) {
                from += space + blank(&text[from + space..]);
            }
        }
    }
    let shown = first_letters(text[from..end].trim_end(), LONGEST_LINE);
    let before = if cut || from > first { "…" } else { "" };
    (format!("{before}{shown}"), end)
}

fn first_letters(text: &str, most: usize) -> &str {
    let end = text.char_indices().nth(most);
    end.map_or(text, |(end, _)| &text[..end])
}

/// "+2" when that many files are not shown, or "+18+" when nobody has counted them all.
fn left_over(more: &str, shown: usize) -> String {
    let (number, open_end) = match more.strip_suffix('+') {
        Some(number) => (number, "+"),
        None => (more, ""),
    };
    match number.parse::<usize>().unwrap_or(0).saturating_sub(shown) {
        0 => String::new(),
        left => format!("+{left}{open_end}"),
    }
}

pub(crate) fn slips(text: &str) -> Vec<SlipLine> {
    let measure = |line: &str| {
        let line = line.trim_end();
        let words = line.trim_start();
        let wide = |c: char| if c == '\t' { 4 } else { 1 };
        let indent = line[..line.len() - words.len()].chars().map(wide).sum();
        (indent, words.chars().count())
    };
    let lines: Vec<(usize, usize)> = text
        .trim_end()
        .lines()
        .take(SLIP_LINES)
        .map(measure)
        .collect();
    let widest = lines.iter().map(|(indent, length)| indent + length).max();
    let width = widest.unwrap_or(0).max(SLIP_WIDTH) as f32;
    let part = |(indent, length)| SlipLine {
        indent: indent as f32 / width,
        length: length as f32 / width,
    };
    lines.into_iter().map(part).collect()
}

pub(crate) fn pixels(lang: &Lang, (width, height): (u32, u32)) -> SharedString {
    let (width, height) = (width.to_string(), height.to_string());
    let sides = [("width", &*width), ("height", &*height)];
    lang.say("list.pixels", &sides).into()
}

/// In the shape of the image, so that its row keeps its height when the picture comes.
fn empty_picture(size: Option<(u32, u32)>) -> Image {
    let sides = size.filter(|(width, height)| *width > 0 && *height > 0);
    sides.map_or_else(Image::default, |size| {
        let (width, height) = fit(size, (16, 10));
        Image::from_rgba8(SharedPixelBuffer::new(width, height))
    })
}

pub(crate) fn source_name(row: &Row) -> SharedString {
    let source = row.source_app.as_deref();
    source.map(app_name).unwrap_or_default().into()
}

// "notepad.exe" on Windows, "com.apple.Notes" on macOS.
pub(crate) fn app_name(source: &str) -> &str {
    match source.strip_suffix(".exe") {
        Some(name) => name,
        None if source.matches('.').count() >= 2 => source.rsplit('.').next().unwrap_or(source),
        None => source,
    }
}

/// The time alone for today, otherwise with the date in front.
pub(crate) fn when(lang: &Lang, at: i64, now: i64, offset: impl Fn(i64) -> i32) -> String {
    let local = |ms: i64| ms.saturating_add(i64::from(offset(ms)) * 60_000);
    let day = |ms: i64| local(ms).div_euclid(86_400_000);
    if day(at) != day(now) {
        return lang.moment(at, offset(at));
    }
    let minutes = local(at).rem_euclid(86_400_000) / 60_000;
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listing::{MOST_ROWS, Wanted, list};
    use hoardling_core::{Capture, Format, Origin, Store};
    use std::sync::mpsc;

    const NOW: i64 = 1_800_000_000_000;

    fn style(look: Look, code: &str) -> Style {
        Style {
            lang: Arc::new(Lang::new(code, &[])),
            shows: Shows::of(look),
            slips: false,
            hides: false,
            pictures: Rc::new(Pictures::new(mpsc::channel().0)),
        }
    }

    fn store(clips: &[(&str, &str)]) -> Store {
        let mut store = Store::in_memory().unwrap();
        for (n, (name, data)) in clips.iter().enumerate() {
            let clip = Capture {
                formats: vec![Format {
                    name: name.to_string(),
                    data: data.as_bytes().to_vec(),
                }],
                source_app: Some("notepad.exe".into()),
                at: NOW + n as i64,
                origin: Origin::default(),
            };
            store.add(&clip).unwrap();
        }
        store
    }

    fn rows_of(store: &Store, input: &str, style: Style) -> Rows {
        let wanted = Wanted {
            input: input.into(),
            limit: MOST_ROWS,
            page: 6,
            heads: style.shows.next_line || style.slips,
            ..Default::default()
        };
        let (listing, _) = list(store, &wanted, 0).unwrap();
        Rows::new(listing, 0, style)
    }

    /// The only clip, as the open row and as another one.
    fn both(name: &str, data: &str, input: &str, look: Look) -> [ClipRow; 2] {
        let rows = rows_of(&store(&[(name, data)]), input, style(look, "en"));
        let open = rows.row_data(0).unwrap();
        rows.open(1);
        [open, rows.row_data(0).unwrap()]
    }

    fn found(row: &ClipRow) -> Vec<String> {
        let part = |s: crate::Span| row.line[s.start as usize..s.end as usize].to_string();
        row.matches.iter().map(part).collect()
    }

    #[test]
    fn the_open_row_goes_on_with_the_next_line() {
        for (text, line, second, closed) in [
            (
                "\n\n  one\n\n\ttwo\nthree",
                "one",
                "    two",
                "one two three",
            ),
            ("one\n", "one", "Ends with a line break", "one"),
            ("one two", "one two", "", "one two"),
            ("\n \n", "(blank)", "", "(blank)"),
        ] {
            let [open, other] = both("text/plain", text, "", Look::Glide);
            assert_eq!((&*open.line, &*open.second), (line, second), "{text:?}");
            assert_eq!((&*other.line, &*other.second), (closed, ""), "{text:?}");
            // This one has a single line for it.
            let [open, _] = both("text/plain", text, "", Look::Sheet);
            assert_eq!((&*open.line, &*open.second), (closed, ""), "{text:?}");
        }
    }

    #[test]
    fn a_long_start_is_not_taken_for_the_end() {
        let text = format!("{}\n{}\nend", "a".repeat(500), " ".repeat(523));
        let [open, _] = both("text/plain", &text, "", Look::Menu);
        assert_eq!((open.line.len(), &*open.second), (LONGEST_LINE, ""));
    }

    #[test]
    fn a_match_that_would_be_out_of_sight_moves_to_the_front() {
        let words = "word ".repeat(12);
        let far = "word ".repeat(300);
        for (text, open_line, second, closed_line) in [
            ("a needle\nnext".into(), "a needle", "next", "a needle next"),
            (
                "first\n  the needle is\nnext".into(),
                "…the needle is",
                "next",
                "first the needle is next",
            ),
            (
                format!("{words}needle end"),
                "…word word word needle end",
                "",
                "…word word word needle end",
            ),
            (
                format!("{far}\nand the needle\nnext"),
                "…and the needle",
                "next",
                "…word and the needle next",
            ),
        ] {
            let [open, closed] = both("text/plain", &text, "needle", Look::Still);
            assert_eq!((&*open.line, &*open.second), (open_line, second));
            assert_eq!(&*closed.line, closed_line);
            assert_eq!([found(&open), found(&closed)], [["needle"], ["needle"]]);
        }
        let text = format!("{}needle", "é".repeat(40));
        let [open, _] = both("text/plain", &text, "needle", Look::Still);
        let expected = format!("…{}needle", "é".repeat(BEFORE_MATCH));
        assert_eq!(open.line, expected);
    }

    #[test]
    fn a_match_over_several_lines_or_of_nothing_does_no_harm() {
        for input in ["/two\\s+three/", "/\\s+/", "/^/", "/three$/", "/(?s)o.*e/"] {
            for text in ["one\n\n two\n\nthree", "\n\n  one two\n", " two three "] {
                for look in [Look::Glide, Look::Inset] {
                    for row in both_if_found(text, input, look) {
                        assert!(!row.line.is_empty(), "{input} in {text:?}");
                    }
                }
            }
        }
    }

    fn both_if_found(text: &str, input: &str, look: Look) -> Vec<ClipRow> {
        let rows = rows_of(&store(&[("text/plain", text)]), input, style(look, "en"));
        rows.iter().collect()
    }

    #[test]
    fn files_show_as_many_names_as_the_look_has_room_for() {
        let list: String = (1..=7)
            .map(|n| format!("file:///a%20b/{n}.txt\r\n"))
            .collect();
        for (look, shown, left) in [
            (Look::Glide, 4, "+2"),
            (Look::Menu, 2, "+4"),
            (Look::Sheet, 0, ""),
        ] {
            let [open, closed] = both("text/uri-list", &list, "", look);
            let names: Vec<_> = open.files.iter().collect();
            assert_eq!(
                names,
                ["2.txt", "3.txt", "4.txt", "5.txt"][..shown],
                "{look:?}"
            );
            assert_eq!(
                (&*open.line, &*open.second, &*open.more),
                ("1.txt", left, "6")
            );
            assert_eq!((&*closed.line, &*closed.more), ("1.txt", "6"));
            assert_eq!((closed.files.row_count(), &*closed.second), (0, ""));
        }
        let [open, _] = both("text/uri-list", "file:///a\r\nfile:///b", "", Look::Menu);
        assert_eq!((open.files.row_count(), &*open.second), (1, ""));
        let [open, _] = both("text/uri-list", &list, "7.txt", Look::Menu);
        assert_eq!(
            (&*open.line, found(&open)),
            ("7.txt", vec!["7.txt".to_string()])
        );
        assert_eq!(left_over("20+", 2), "+18+");
    }

    #[test]
    fn a_row_says_what_kind_of_clip_it_is() {
        let rows = rows_of(
            &store(&[
                ("text/plain", "git push origin main"),
                ("text/plain", "https://www.bahn.de/a b"),
                ("text/plain", "https://www.bahn.de/a"),
                ("text/plain", "#2f6f62"),
                ("text/plain", "words"),
                ("win:Odd", "x"),
            ]),
            "",
            style(Look::Sheet, "de"),
        );
        let kinds: Vec<_> = rows.iter().map(|row| (row.kind, row.host)).collect();
        use PreviewKind::{Code, Colour, Nothing, Prose};
        let none = SharedString::new();
        let expected = [
            (Nothing, none.clone()),
            (Prose, none.clone()),
            (Colour, none.clone()),
            (Prose, "bahn.de".into()),
            (Prose, none.clone()),
            (Code, none),
        ];
        assert_eq!(kinds, expected);
        let colour = rows.row_data(2).unwrap();
        assert_eq!(colour.second, "RGB 47, 111, 98");
        assert_eq!(colour.colour, Color::from_rgb_u8(47, 111, 98));
        assert_eq!((&*colour.source, &*colour.size), ("notepad", "1 KB"));
    }

    #[test]
    fn only_a_look_that_shows_the_time_gets_it() {
        for look in Look::ALL {
            let shown = both("text/plain", "words", "", look).map(|row| !row.time.is_empty());
            assert_eq!(shown, [look == Look::Workbench; 2], "{look:?}");
        }
    }

    #[test]
    fn a_search_for_an_app_is_marked_in_its_name() {
        let [row, _] = both("text/plain", "pad", "app:pad", Look::Sheet);
        let marks: Vec<_> = row
            .source_matches
            .iter()
            .map(|s| (s.start, s.end))
            .collect();
        assert_eq!((marks, row.matches.row_count()), (vec![(4, 7)], 0));
    }

    #[test]
    fn a_picture_comes_later_and_its_row_has_the_right_shape_until_then() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([640u32, 400].iter().flat_map(|side| side.to_be_bytes()));
        png.resize(40, 0);
        let mut store = Store::in_memory().unwrap();
        let clip = Capture {
            formats: vec![Format {
                name: "image/png".into(),
                data: png,
            }],
            source_app: None,
            at: NOW,
            origin: Origin::default(),
        };
        store.add(&clip).unwrap();
        let style = style(Look::Sheet, "en");
        let pictures = style.pictures.clone();
        let rows = rows_of(&store, "", style);
        let row = rows.row_data(0).unwrap();
        assert_eq!(
            (row.line.as_str(), row.kind),
            ("640 × 400", PreviewKind::Image)
        );
        let sides = row.thumbnail.size();
        assert_eq!((sides.width, sides.height), (16, 10));
        let id = rows.id(0).unwrap();
        let picture = crate::preview::Picture {
            large: SharedPixelBuffer::new(256, 160),
            small: SharedPixelBuffer::new(45, 28),
        };
        pictures.put(id, Some(picture));
        rows.has_picture(id);
        let width = || rows.row_data(0).unwrap().thumbnail.size().width;
        assert_eq!(width(), 256);
        rows.open(1);
        assert_eq!(width(), 45);
    }

    #[test]
    fn a_slip_is_a_small_picture_of_the_first_lines() {
        let of = |text: &str| -> Vec<(f32, f32)> {
            let lines = slips(text);
            lines.iter().map(|l| (l.indent, l.length)).collect()
        };
        assert_eq!(of("words"), [(0.0, 5.0 / 32.0)]);
        let text = format!("{}\n\n\t{}\n  a\nb\n", "a".repeat(64), "b".repeat(12));
        let part = 1.0 / 64.0;
        let lines = [
            (0.0, 1.0),
            (0.0, 0.0),
            (4.0 * part, 12.0 * part),
            (2.0 * part, part),
        ];
        assert_eq!(of(&text), lines);
        let mut style = style(Look::Sheet, "en");
        style.slips = true;
        let rows = rows_of(&store(&[("text/plain", "\na\n b")]), "", style);
        assert_eq!(rows.row_data(0).unwrap().slips.row_count(), 2);
    }

    #[test]
    fn picked_clips_are_numbered_in_their_order() {
        let clips = ["a", "b", "c", "d"].map(|text| ("text/plain", text));
        let rows = rows_of(&store(&clips), "", style(Look::Menu, "en"));
        let orders = || -> Vec<(String, bool)> {
            let rows = rows.iter();
            rows.map(|row| (row.order.into(), row.marked)).collect()
        };
        let none = (String::new(), false);
        let is = |n: &str| (n.to_string(), true);
        let id = |at| rows.id(at).unwrap();
        rows.pick(vec![id(2), id(0), id(3)]);
        assert_eq!(orders(), [is("2"), none.clone(), is("1"), is("3")]);
        rows.remove(id(2));
        assert_eq!(orders(), [is("1"), none.clone(), is("2")]);
        // Nobody picks a single clip.
        rows.remove(id(0));
        assert_eq!(orders(), [none.clone(), none]);
    }

    #[test]
    fn only_what_looks_other_is_made_again() {
        let clips = [
            ("text/plain", "a"),
            ("text/plain", "b\nc"),
            ("text/plain", "d"),
        ];
        let rows = rows_of(&store(&clips), "", style(Look::Menu, "en"));
        let missing_after = |at| {
            assert_eq!(rows.iter().count(), 3);
            rows.open(at);
            let state = rows.state.borrow();
            state.made.iter().filter(|row| row.is_none()).count()
        };
        assert_eq!([1, 2, 0].map(missing_after), [1, 1, 0]);
    }

    #[test]
    fn the_first_row_of_a_section_stays_marked_when_one_goes() {
        let clips: Vec<String> = (0..9).map(|n| n.to_string()).collect();
        let clips: Vec<_> = clips.iter().map(|n| ("text/plain", n.as_str())).collect();
        let mut store = store(&clips);
        let kept = store.recent(9, None).unwrap()[6..].to_vec();
        let kept: Vec<ClipId> = kept.iter().map(|row| row.id).collect();
        store.set_keep(&kept, true).unwrap();
        let rows = rows_of(&store, "", style(Look::Menu, "en"));
        let starts = || -> Vec<usize> {
            let rows = rows.iter().enumerate();
            let starts = rows.filter(|(_, row)| row.starts_section);
            starts.map(|(at, _)| at).collect()
        };
        assert_eq!(starts(), [3, 6]);
        rows.remove(rows.id(0).unwrap());
        assert_eq!(starts(), [2, 5]);
        rows.remove(rows.id(2).unwrap());
        assert_eq!(starts(), [2, 4]);
    }

    #[test]
    fn times_are_local_and_written_as_in_the_language() {
        const NOON: i64 = 1_709_208_000_000; // 2024-02-29 12:00 UTC
        const HOUR: i64 = 3_600_000;
        let (en, de) = (Lang::new("en", &[]), Lang::new("de", &[]));
        assert_eq!(when(&en, NOON, NOON + HOUR, |_| 60), "13:00");
        assert_eq!(
            when(&en, NOON, NOON + 24 * HOUR, |_| 0),
            "29 Feb 2024, 12:00"
        );
        assert_eq!(
            when(&de, NOON, NOON + 11 * HOUR, |_| 60),
            "29.2.2024, 13:00"
        );
        assert_eq!(when(&en, -1, NOON, |_| 0), "31 Dec 1969, 23:59");
    }

    #[test]
    fn sources_read_like_names() {
        for (source, name) in [
            ("notepad.exe", "notepad"),
            ("com.apple.Notes", "Notes"),
            ("bash", "bash"),
        ] {
            assert_eq!(app_name(source), name);
        }
    }
}

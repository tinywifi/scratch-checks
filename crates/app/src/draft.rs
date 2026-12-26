//! A text that is edited in parts. Slint lays out a text field anew with every letter that is
//! typed, which takes most of a second for 1 MB. So the field holds a long text only near the
//! view, and this holds all of it, with the selection and its own steps to undo.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// A text up to this many bytes is in the field as a whole.
pub const WHOLE: usize = 32 * 1024;
/// How many bytes of a longer one are there on each side of the view, at least and at most. The
/// editor asks for a new part when typing made one much larger.
const REACH: (usize, usize) = (12 * 1024, 512 * 1024);
/// How far from there a part looks for the end of a line to stop at.
const LINE: usize = 4 * 1024;

#[derive(Default)]
pub struct Draft {
    /// Its lines end with "\n", unless the original had several kinds of ends.
    text: String,
    /// Every line of the original ended with "\r\n".
    returns: bool,
    part: Range<usize>,
    /// The two ends of the selection, which may lie outside of the part.
    anchor: usize,
    cursor: usize,
    done: Vec<Step>,
    undone: Vec<Step>,
}

struct Step {
    at: usize,
    old: String,
    new: String,
    /// Where the cursor was before it.
    before: usize,
    /// A letter was typed, or something was deleted.
    typed: bool,
    /// `Draft::returns` before it, or after it once it is undone.
    returns: bool,
}

impl Draft {
    pub fn new(original: &str) -> Draft {
        let count = |end: &str| original.matches(end).count();
        let both = count("\r\n");
        let returns = both > 0 && both == count("\n") && both == count("\r");
        let mut draft = Draft {
            text: if returns {
                original.replace("\r\n", "\n")
            } else {
                original.into()
            },
            returns,
            ..Draft::default()
        };
        draft.show(0, 0);
        draft
    }

    /// Another program has saved this, which is one step to undo. The selection stays where it
    /// was, as far as there is still text.
    pub fn reload(&mut self, original: &str) {
        let (anchor, cursor) = (self.anchor, self.cursor);
        let new = Draft::new(original);
        self.step(0..self.text.len(), &new.text, None, new.returns);
        self.select(anchor, cursor);
        self.show(0, 0);
    }

    /// For finding something in it. To save it, take `saved`.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text as the clip gets it. If nothing was changed, it is the original to the byte.
    pub fn saved(&self) -> String {
        self.copied(0..self.text.len())
    }

    /// A part of it for the clipboard, with the line ends of the original.
    pub fn copied(&self, range: Range<usize>) -> String {
        let text = &self.text[range];
        if self.returns {
            // A tool may have written "\r\n" into the field.
            text.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            text.into()
        }
    }

    /// What the field holds, in bytes of the whole text.
    pub fn part(&self) -> Range<usize> {
        self.part.clone()
    }

    pub fn anchor(&self) -> usize {
        self.anchor
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    /// The only way to set the selection, so that it always lies in the text and between two
    /// characters.
    pub fn select(&mut self, anchor: usize, cursor: usize) {
        self.anchor = self.text.floor_char_boundary(anchor);
        self.cursor = self.text.floor_char_boundary(cursor);
    }

    pub fn go(&mut self, to: usize, extend: bool) {
        self.select(if extend { self.anchor } else { to }, to);
    }

    /// The field has this selection now. One that reaches out of the part is there only up to
    /// the edge, and does not become shorter by that.
    pub fn select_in_part(&mut self, anchor: usize, cursor: usize) {
        let (near_anchor, near_cursor) = (self.near(self.anchor), self.near(self.cursor));
        if (anchor, cursor) == (near_anchor, near_cursor) {
            return;
        }
        // Somebody holds Shift, and the other end is still far away.
        let keeps = anchor == near_anchor && anchor != cursor;
        self.select(if keeps { self.anchor } else { anchor }, cursor);
    }

    /// Whether the field cannot show all of the selection, or not even the cursor.
    pub fn is_far(&self) -> bool {
        self.near(self.anchor) != self.anchor || self.near(self.cursor) != self.cursor
    }

    /// The place in the part that is next to it.
    fn near(&self, at: usize) -> usize {
        at.clamp(self.part.start, self.part.end)
    }

    /// Moves the part to `at`. `page` is about how many letters fit on the screen.
    pub fn show(&mut self, at: usize, page: usize) {
        self.part = if self.text.len() <= WHOLE {
            0..self.text.len()
        } else {
            let at = self.text.floor_char_boundary(at);
            // A joined emoji is one letter of up to 25 bytes and more.
            let from = self.text.floor_char_boundary(at.saturating_sub(REACH.0));
            let to = self.text.ceil_char_boundary(at.saturating_add(REACH.0));
            let near = &self.text[from..to];
            let letters = near.graphemes(true).count().max(1);
            // `page` takes them for narrow, and these are at least twice as wide. Slint also needs more
            // time to lay them out.
            let pages = if is_wide(near) { 1 } else { 2 };
            let reach = pages * page.saturating_mul(to - from) / letters;
            let reach = reach.clamp(REACH.0, REACH.1);
            self.stop_before(at.saturating_sub(reach))..self.stop_after(at.saturating_add(reach))
        };
    }

    // shortcut: a paragraph with neither a line end nor a space in 4 KB is cut between any two
    // characters, which may tear an emoji apart on screen. The text itself is never harmed.
    fn stop_before(&self, at: usize) -> usize {
        let at = self.text.floor_char_boundary(at);
        let from = self.text.floor_char_boundary(at.saturating_sub(LINE));
        let before = &self.text[from..at];
        if from == 0 && !before.contains('\n') {
            return 0;
        }
        let stop = before.rfind('\n').or_else(|| before.rfind(' '));
        stop.map_or(at, |stop| from + stop + 1)
    }

    fn stop_after(&self, at: usize) -> usize {
        let at = self.text.ceil_char_boundary(at);
        let to = self.text.ceil_char_boundary(at.saturating_add(LINE));
        let after = &self.text[at..to];
        if to == self.text.len() && !after.contains('\n') {
            return to;
        }
        let stop = after.find('\n').or_else(|| after.find(' '));
        stop.map_or(at, |stop| at + stop + 1)
    }

    /// A person changed the text in the field to this, and its cursor is at `cursor` of it now.
    pub fn typed(&mut self, field: &str, cursor: usize) {
        let part = self.part();
        let selection = self.selection();
        if self.is_far() {
            // The field could only change what it holds of the selection.
            let before = &self.text[part.start..self.near(selection.start)];
            let after = &self.text[self.near(selection.end)..part.end];
            let rest = field.strip_prefix(before);
            if let Some(new) = rest.and_then(|rest| rest.strip_suffix(after)) {
                self.step(selection, new, None, self.returns);
                return;
            }
        }
        let length = self.text.len();
        self.step(part.clone(), field, Some(cursor), self.returns);
        self.part = part.start..part.end + self.text.len() - length;
        let cursor = part.start.saturating_add(cursor);
        self.select(cursor, cursor);
    }

    /// Puts `new` in the place of a range of the whole text, with the cursor after it. Call
    /// `show` after it.
    pub fn change(&mut self, range: Range<usize>, new: &str) {
        self.step(range, new, None, self.returns);
    }

    /// Puts it in the place of the selection. Call `show` after it.
    pub fn paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n");
        self.step(self.selection(), &text, None, self.returns);
    }

    /// `typed` is the place of the cursor in `new` if a person typed it. `returns` holds after it.
    fn step(&mut self, range: Range<usize>, new: &str, typed: Option<usize>, returns: bool) {
        let old = &self.text[range.clone()];
        let alike = |(a, b): &(u8, u8)| a == b;
        // What stands after the cursor was there before. Among equal letters only that tells which
        // of them is the new one.
        let most = new.len() - typed.unwrap_or(0).min(new.len());
        let ends = old.bytes().rev().zip(new.bytes().rev()).take(most);
        let tail = ends.take_while(alike).count();
        let tail = old.len() - old.ceil_char_boundary(old.len() - tail);
        let (old, rest) = (&old[..old.len() - tail], &new[..new.len() - tail]);
        // The bytes before it are the same, so it is the start of a character in both or in none.
        let head = old.bytes().zip(rest.bytes()).take_while(alike).count();
        let head = old.floor_char_boundary(head);
        let (old, rest) = (&old[head..], &rest[head..]);
        let step = Step {
            at: range.start + head,
            old: old.to_string(),
            new: rest.to_string(),
            before: self.cursor,
            // More at once is pasted, which is a step of its own.
            typed: typed.is_some() && rest.chars().count() <= 1,
            returns: std::mem::replace(&mut self.returns, returns),
        };
        let end = range.start + new.len();
        if !step.old.is_empty() || !step.new.is_empty() || step.returns != returns {
            self.text
                .replace_range(step.at..step.at + step.old.len(), &step.new);
            self.undone.clear();
            if let Some(step) = self.join(step) {
                self.done.push(step);
            }
        }
        self.select(end, end);
    }

    /// Letters typed one after the other are one step, and so are letters deleted that way.
    fn join(&mut self, step: Step) -> Option<Step> {
        let Some(last) = self.done.last_mut().filter(|last| last.typed && step.typed) else {
            return Some(step);
        };
        let one_letter = step.new.chars().count() == 1 && step.new != "\n";
        if step.old.is_empty() && one_letter && !last.new.is_empty() {
            if last.at + last.new.len() == step.at && !last.new.ends_with('\n') {
                last.new += &step.new;
                return None;
            }
        } else if step.new.is_empty() && last.new.is_empty() {
            if step.at + step.old.len() == last.at {
                last.at = step.at;
                last.old.insert_str(0, &step.old);
                return None;
            }
            if step.at == last.at {
                last.old += &step.old;
                return None;
            }
        }
        Some(step)
    }

    /// Puts the cursor where it was before the last step. Call `show` after it.
    pub fn undo(&mut self) {
        if let Some(mut step) = self.done.pop() {
            self.text
                .replace_range(step.at..step.at + step.new.len(), &step.old);
            std::mem::swap(&mut self.returns, &mut step.returns);
            self.select(step.before, step.before);
            self.undone.push(step);
        }
    }

    /// Puts the cursor after what was undone last. Call `show` after it.
    pub fn redo(&mut self) {
        if let Some(mut step) = self.undone.pop() {
            self.text
                .replace_range(step.at..step.at + step.old.len(), &step.new);
            std::mem::swap(&mut self.returns, &mut step.returns);
            let end = step.at + step.new.len();
            self.select(end, end);
            self.done.push(step);
        }
    }
}

/// Whether most of it is Chinese, Japanese, Korean or emoji.
fn is_wide(text: &str) -> bool {
    let wide = text.chars().filter(|&letter| letter >= '\u{2e80}').count();
    wide * 2 > text.chars().count()
}

#[test]
fn any_changes_can_be_undone_and_done_again() {
    // Always the same numbers, so that a failure can be repeated.
    let mut seed = 7_u64;
    let mut any = move |below: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % below.max(1)
    };
    let words = [
        "",
        "a",
        "\n",
        "ä",
        "日本",
        "👩‍👩‍👧",
        " two words ",
        "\r\n",
        "aa",
    ];
    let start = "Grüße, 東京.\n\n".repeat(4_000);
    let (mut draft, mut texts) = (Draft::new(&start), vec![start]);
    let (mut undone, mut redone) = (0, 0);
    for _ in 0..800 {
        let was = draft.text().to_string();
        if any(4) == 0 {
            draft.undo();
            assert!(texts.iter().any(|text| text == draft.text()));
            if draft.text() != was {
                undone += 1;
                if any(2) == 0 {
                    draft.redo();
                    assert_eq!(draft.text(), was);
                    redone += 1;
                }
            }
            continue;
        }
        draft.show(any(draft.text().len()), any(9_000));
        let part = draft.part();
        assert!(part.len() < draft.text().len());
        let field = &draft.text()[part.clone()];
        let from = field.floor_char_boundary(any(field.len()));
        let to = field.ceil_char_boundary((from + any(12)).min(field.len()));
        let word = words[any(words.len())];
        let field = [&field[..from], word, &field[to..]].concat();
        let whole = [&was[..part.start], &field, &was[part.end..]].concat();
        if any(4) == 0 {
            draft.change(part.start + from..part.start + to, word);
        } else {
            draft.select(part.start + from, part.start + to);
            draft.typed(&field, from + word.len());
            assert_eq!(&draft.text()[draft.part()], field);
        }
        assert_eq!(draft.text(), whole);
        assert_eq!(draft.cursor(), part.start + from + word.len());
        if whole != was {
            texts.push(whole.clone());
            // What was undone before is gone, because its places are not right any more.
            draft.redo();
            assert_eq!(draft.text(), whole);
        }
    }
    assert!(undone > 50 && redone > 20, "{undone} {redone}");
    while !draft.undone.is_empty() {
        draft.redo();
    }
    let last = draft.text().to_string();
    while !draft.done.is_empty() {
        draft.undo();
        assert!(texts.iter().any(|text| text == draft.text()));
    }
    assert_eq!(draft.text(), texts[0]);
    while !draft.undone.is_empty() {
        draft.redo();
    }
    assert_eq!(draft.text(), last);
}

/// Undoes everything and lists the text and the cursor after each step.
#[cfg(test)]
fn undone(draft: &mut Draft) -> Vec<(String, usize)> {
    let mut steps = Vec::new();
    while !draft.done.is_empty() {
        draft.undo();
        steps.push((draft.text().to_string(), draft.cursor()));
    }
    steps
}

#[cfg(test)]
fn steps(steps: &[(&str, usize)]) -> Vec<(String, usize)> {
    let steps = steps.iter();
    steps.map(|(text, at)| (text.to_string(), *at)).collect()
}

#[test]
fn letters_typed_in_a_row_are_one_step() {
    let mut draft = Draft::new("ab");
    draft.go(1, false);
    for (text, cursor) in [
        ("axb", 2),
        ("axyb", 3),
        ("axy\nb", 4),
        ("axy\nzb", 5),
        ("axy\nb", 4),
        ("axyb", 3),
    ] {
        draft.typed(text, cursor);
    }
    assert_eq!(
        undone(&mut draft),
        steps(&[("axy\nzb", 5), ("axy\nb", 4), ("axyb", 3), ("ab", 1)])
    );
    // A replacement is a step of its own, and so are the letters after it.
    draft.change(0..1, "one");
    draft.typed("onesb", 4);
    assert_eq!(undone(&mut draft), steps(&[("oneb", 3), ("ab", 1)]));
}

#[test]
fn letters_deleted_in_a_row_come_back_in_their_order() {
    let mut draft = Draft::new("abcdef");
    draft.go(2, false);
    for text in ["abdef", "abef", "abf"] {
        draft.typed(text, 2);
    }
    assert_eq!(undone(&mut draft), steps(&[("abcdef", 2)]));
    draft.redo();
    assert_eq!((draft.text(), draft.cursor()), ("abf", 2));

    let mut draft = Draft::new("abcdef");
    draft.go(4, false);
    for (text, cursor) in [("abcef", 3), ("abef", 2), ("aef", 1)] {
        draft.typed(text, cursor);
    }
    assert_eq!(undone(&mut draft), steps(&[("abcdef", 4)]));
}

#[test]
fn a_step_among_equal_letters_is_where_the_cursor_was() {
    for (old, before, new, after) in [
        ("hello", 3, "helllo", 4),
        ("\n\n\n\n\n\n", 1, "\n\n\n\n\n\n\n", 2),
        ("aaaa", 2, "aaa", 1),
        ("aaaa", 2, "aaa", 2),
    ] {
        let mut draft = Draft::new(old);
        draft.go(before, false);
        draft.typed(new, after);
        draft.undo();
        assert_eq!((draft.text(), draft.cursor()), (old, before));
        draft.redo();
        assert_eq!((draft.text(), draft.cursor()), (new, after));
    }
}

#[test]
fn a_place_outside_of_the_text_or_in_a_letter_is_moved() {
    let mut draft = Draft::new("aé日b");
    draft.select(usize::MAX, 2);
    assert_eq!(draft.selection(), 1..7);
    draft.select_in_part(5, 90);
    assert_eq!(draft.selection(), 3..7);
    // A shorter text came from another program.
    draft.reload("日日");
    assert_eq!(draft.selection(), 3..6);
    draft.change(draft.selection(), "");
    assert_eq!(draft.text(), "日");
}

#[test]
fn a_selection_may_reach_out_of_the_part() {
    let text = "one line\n".repeat(10_000);
    let mut draft = Draft::new(&text);
    draft.select(0, text.len());
    draft.show(45_000, 100);
    let part = draft.part();
    assert!(draft.is_far());
    // The field has as much of it as it holds, and Shift moves only the end at the cursor.
    draft.select_in_part(part.start, part.end);
    assert_eq!(draft.selection(), 0..text.len());
    draft.select_in_part(part.start, part.end - 5);
    assert_eq!(draft.selection(), 0..part.end - 5);
    draft.select_in_part(part.start + 7, part.start + 7);
    assert_eq!(draft.selection(), part.start + 7..part.start + 7);
    assert!(!draft.is_far());

    // A letter that replaces what the field had of it replaces all of it.
    for (field, left) in [("x", "x"), ("", "")] {
        draft.select(0, text.len());
        draft.typed(field, field.len());
        assert_eq!((draft.text(), draft.cursor()), (left, left.len()));
        draft.undo();
        assert_eq!(draft.text(), text);
        draft.show(45_000, 100);
    }
    let (start, end) = (part.start - 100, part.start + 50);
    let kept = &text[end..part.end];
    draft.select(end, start);
    draft.typed(&format!("日{kept}"), 3);
    assert_eq!(draft.text(), [&text[..start], "日", &text[end..]].concat());
    assert_eq!(draft.cursor(), start + 3);
}

#[test]
fn line_ends_are_saved_as_they_came() {
    for original in [
        "one\r\ntwo\r\n",
        "one\ntwo",
        "one\r\ntwo\nthree",
        "one\rtwo\r\nthree",
        "\r\n",
        "one\r",
        "one",
        "",
    ] {
        assert_eq!(Draft::new(original).saved(), original);
    }
    let mut draft = Draft::new("one\r\ntwo");
    assert_eq!(draft.text(), "one\ntwo");
    draft.typed("onetwo", 3);
    assert_eq!(draft.saved(), "onetwo");
    draft.undo();
    draft.go(usize::MAX, false);
    draft.paste("\r\nthree\nfour");
    assert_eq!(draft.saved(), "one\r\ntwo\r\nthree\r\nfour");
    assert_eq!(draft.copied(3..7), "\r\ntwo");
    let mut draft = Draft::new("one\ntwo\n");
    draft.go(usize::MAX, false);
    draft.paste("three\r\n");
    assert_eq!(draft.saved(), "one\ntwo\nthree\n");
    // A tool writes the end of Windows into the field.
    let mut draft = Draft::new("one\r\n");
    draft.typed("one\r\ntwo\n", 8);
    assert_eq!(draft.saved(), "one\r\ntwo\r\n");
}

#[test]
fn a_save_from_another_program_is_one_step_with_its_line_ends() {
    let mut draft = Draft::new("one\r\ntwo");
    draft.typed("typed one\ntwo", 6);
    let saves = ["typed one\ntwo", "wrong", "", "a\r\nb"];
    for text in saves {
        draft.reload(text);
        assert_eq!(draft.saved(), text);
    }
    let texts = ["one\r\ntwo", "typed one\r\ntwo"];
    let texts: Vec<&str> = texts.into_iter().chain(saves).collect();
    for text in texts.iter().rev().skip(1) {
        draft.undo();
        assert_eq!(draft.saved(), *text);
    }
    assert!(draft.done.is_empty());
    for text in &texts[1..] {
        draft.redo();
        assert_eq!(draft.saved(), *text);
    }
    // The same text once more is nothing to undo.
    draft.reload("a\r\nb");
    assert_eq!(draft.done.len(), 5);
}

/// The view needs more than itself on each side to roll, however many bytes a letter has. A wide
/// letter takes the place of two.
#[test]
fn a_part_has_enough_letters() {
    for (letter, pages) in [
        ("a", 2),
        ("я", 2),
        ("ไ", 2),
        ("日", 1),
        ("🇯🇵", 1),
        ("👨‍👩‍👧‍👦", 1),
    ] {
        let text = format!("{}\n", letter.repeat(60)).repeat(1_500);
        let mut draft = Draft::new(&text);
        let middle = text.floor_char_boundary(text.len() / 2);
        for page in [1_500, 10_000] {
            draft.show(middle, page);
            let part = draft.part();
            for side in [part.start..middle, middle..part.end] {
                let letters = text[side].graphemes(true).count();
                assert!(letters > pages * page * 9 / 10, "{letter} {page} {letters}");
            }
            // Each letter more costs time with every key.
            let most = 2 * (pages * page * letter.len()).max(REACH.0) * 11 / 10;
            assert!(part.len() < most + 2 * LINE, "{letter} {page} {part:?}");
        }
    }
}

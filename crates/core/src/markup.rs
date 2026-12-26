//! Takes the text out of HTML and RTF, so that rules can look at copies without
//! plain text. A text that cannot be told for certain is refused, because a rule
//! that is there to keep it out has to know.
//!
//! A browser or Word can still show text that is missing here. In HTML that is the
//! value of an `<input>`, the `alt` of an `<img>`, what is in `<noscript>`, SVG and
//! MathML, and what comes after a script that holds another one. In RTF it is
//! `\header`, `\footer`, `\annotation`, `\listtext`, `\pntxta`, `\dptxbxtext` and
//! `\upr`. Text that a style sheet hides is read like any other, so it can split a
//! word that people see as one.

use std::collections::HashMap;

use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};

use crate::bounded::{Clock, Exceeded};

const MAX_DEPTH: usize = 1000;

/// Why there is no text to judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoText {
    /// It took too long to find it.
    Late,
    /// It cannot be told for certain.
    Unclear,
}

impl From<Exceeded> for NoText {
    fn from(_: Exceeded) -> NoText {
        NoText::Late
    }
}

/// Nobody can see these to type them into a rule. Most only say where a word may
/// be broken, or which way it is written.
pub(crate) fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{3164}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}')
}

/// A space that does not break, or of another width.
fn is_odd_space(c: char) -> bool {
    c.is_whitespace() && c > '\u{85}' && !matches!(c, '\u{2028}' | '\u{2029}')
}

fn push(out: &mut String, c: char) {
    if is_odd_space(c) {
        out.push(' ');
    } else if matches!(c, '\u{2010}' | '\u{2011}') {
        out.push('-');
    } else if !is_invisible(c) {
        out.push(c);
    }
}

/// The text as it looks to people, or `None` if it is that already. An accent can
/// be a letter of its own, and nobody can see that either.
pub(crate) fn as_seen(text: &str) -> Option<String> {
    if text.is_ascii() {
        return None;
    }
    let is_odd = |c| is_invisible(c) || is_odd_space(c) || matches!(c, '\u{2010}' | '\u{2011}');
    if !text.contains(is_odd) && is_nfc_quick(text.chars()) == IsNormalized::Yes {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    text.chars().for_each(|c| push(&mut out, c));
    let out: String = out.nfc().collect();
    (out != text).then_some(out)
}

fn end_line(out: &mut String) {
    out.truncate(out.trim_end_matches([' ', '\t']).len());
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn windows_1252(byte: u8) -> char {
    const HIGH: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";
    match byte {
        0x80..=0x9f => HIGH.chars().nth(byte as usize - 0x80).unwrap_or('\u{fffd}'),
        _ => byte as char,
    }
}

/// Stops after `limit` bytes of text, and tells if it had to. White space that comes from a style sheet
/// is not known, only that of `<pre>`.
pub(crate) fn from_html(
    html: &[u8],
    limit: usize,
    clock: &mut Clock,
) -> Result<(String, bool), NoText> {
    let html = std::str::from_utf8(html).map_err(|_| NoText::Unclear)?;
    clock.check()?;
    let mut rest = html.trim_end_matches('\0');
    if rest.contains('\0') {
        return Err(NoText::Unclear);
    }
    let mut out = String::new();
    let mut pre = 0usize;
    while let Some(c) = rest.chars().next() {
        if out.len() >= limit {
            break;
        }
        clock.tick()?;
        let (c, len) = match c {
            '<' => match tag_len(rest, clock)? {
                Some(len) => {
                    let (tag, after) = rest.split_at(len);
                    rest = after;
                    apply_tag(tag, &mut rest, &mut out, &mut pre, clock)?;
                    continue;
                }
                None => (c, 1),
            },
            '&' => reference(rest)?.unwrap_or((c, 1)),
            // Somebody has put it in place of a letter that could not be read.
            '\u{fffd}' => return Err(NoText::Unclear),
            _ => (c, c.len_utf8()),
        };
        rest = &rest[len..];
        let is_space = matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c');
        if pre > 0 {
            if c != '\r' {
                push(&mut out, c);
            }
        } else if !is_space {
            push(&mut out, c);
        } else if !out.is_empty() && !out.ends_with([' ', '\t', '\n']) {
            out.push(' ');
        }
    }
    Ok((out.trim().to_string(), out.len() >= limit))
}

fn apply_tag(
    tag: &str,
    rest: &mut &str,
    out: &mut String,
    pre: &mut usize,
    clock: &mut Clock,
) -> Result<(), NoText> {
    // Tags and comments can be long, and this has no clock. The longest name that
    // counts here has ten letters.
    let name = tag[1..].strip_prefix('/').unwrap_or(&tag[1..]);
    let end = name.bytes().take(11).position(|b| ends_name(b.into()));
    let Some(end) = end else { return Ok(()) };
    let name = name[..end].to_ascii_lowercase();
    let opens = !tag.starts_with("</");
    match name.as_str() {
        "td" | "th" if opens => {
            if !out.is_empty() && !out.ends_with(['\t', '\n']) {
                out.push('\t');
            }
        }
        "script" | "style" | "title" | "iframe" | "noembed" | "noframes" if opens => {
            *rest = &rest[end_of_raw(rest, &name, clock)?..];
        }
        // Tags are text in there.
        "textarea" if opens && rest[..end_of_raw(rest, &name, clock)?].contains('<') => {
            return Err(NoText::Unclear);
        }
        "xmp" | "plaintext" => return Err(NoText::Unclear),
        "pre" | "listing" | "textarea" => {
            *pre = if opens {
                *pre + 1
            } else {
                pre.saturating_sub(1)
            };
            end_line(out);
        }
        "address" | "article" | "aside" | "blockquote" | "body" | "br" | "caption" | "center"
        | "dd" | "details" | "dialog" | "dir" | "div" | "dl" | "dt" | "fieldset" | "figcaption"
        | "figure" | "footer" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header"
        | "hgroup" | "hr" | "legend" | "li" | "main" | "menu" | "nav" | "ol" | "optgroup"
        | "option" | "p" | "search" | "section" | "summary" | "table" | "tbody" | "tfoot"
        | "thead" | "tr" | "ul" => end_line(out),
        _ => {}
    }
    Ok(())
}

fn ends_name(c: char) -> bool {
    c.is_ascii_whitespace() || c == '/' || c == '>'
}

/// Where the end tag of an element is whose content is no markup.
fn end_of_raw(rest: &str, name: &str, clock: &mut Clock) -> Result<usize, NoText> {
    for (at, _) in rest.match_indices("</") {
        clock.tick()?;
        let found = rest.as_bytes().get(at + 2..at + 3 + name.len());
        if let Some((&last, found)) = found.and_then(<[u8]>::split_last)
            && found.eq_ignore_ascii_case(name.as_bytes())
            && ends_name(last.into())
        {
            return Ok(at);
        }
    }
    Err(NoText::Unclear)
}

/// The length of the tag or comment that `rest` begins with, if it is one.
fn tag_len(rest: &str, clock: &mut Clock) -> Result<Option<usize>, NoText> {
    let after = &rest[1..];
    let is_name = |text: &str| text.starts_with(|c: char| c.is_ascii_alphabetic());
    let len = if after.starts_with("!--") {
        end_of_comment(rest, clock)?
    } else if is_name(after.strip_prefix('/').unwrap_or(after)) {
        end_of_tag(rest, clock)?
    } else if after.starts_with(['!', '?', '/']) {
        rest.find('>').map(|at| at + 1)
    } else {
        return Ok(None);
    };
    len.map(Some).ok_or(NoText::Unclear)
}

fn end_of_comment(comment: &str, clock: &mut Clock) -> Result<Option<usize>, NoText> {
    for (at, _) in comment.match_indices('>') {
        clock.tick()?;
        // `<!-->` is a whole one, but `<!--!>` is not.
        let inside = &comment.as_bytes()[2..at];
        if inside.ends_with(b"--") || inside.len() > 4 && inside.ends_with(b"--!") {
            return Ok(Some(at + 1));
        }
    }
    Ok(None)
}

// Quotes count only at the beginning of a value, and there `>` does not end the
// tag. Anywhere else they are a part of a name.
fn end_of_tag(tag: &str, clock: &mut Clock) -> Result<Option<usize>, NoText> {
    enum At {
        Tag,
        Before,
        Name,
        Value,
        Bare,
        Quoted(u8),
    }
    let mut state = At::Tag;
    // Before that are `<` and a letter or a slash.
    for (at, b) in tag.bytes().enumerate().skip(2) {
        clock.tick()?;
        let is_space = b.is_ascii_whitespace();
        state = match state {
            At::Quoted(quote) if b == quote => At::Before,
            At::Quoted(quote) => At::Quoted(quote),
            _ if b == b'>' => return Ok(Some(at + 1)),
            At::Value if is_space => At::Value,
            At::Value if b == b'"' || b == b'\'' => At::Quoted(b),
            At::Value => At::Bare,
            At::Bare if !is_space => At::Bare,
            At::Name if b == b'=' => At::Value,
            At::Name if b != b'/' => At::Name,
            At::Tag if !is_space && b != b'/' => At::Tag,
            At::Before if !is_space && b != b'/' => At::Name,
            _ => At::Before,
        };
    }
    Ok(None)
}

/// The letter that a reference such as `&amp;` stands for, and its length. An
/// unknown name could be any letter, so the text cannot be told.
fn reference(rest: &str) -> Result<Option<(char, usize)>, NoText> {
    let body = &rest[1..];
    let (c, end) = if let Some(number) = body.strip_prefix('#') {
        let (digits, radix) = match number.strip_prefix(['x', 'X']) {
            Some(hex) => (hex, 16),
            None => (number, 10),
        };
        let len = digits.find(|c: char| !c.is_digit(radix));
        let (digits, after) = digits.split_at(len.unwrap_or(digits.len()));
        if digits.is_empty() {
            return Ok(None);
        }
        let c = match u32::from_str_radix(digits, radix) {
            Ok(code @ 0x80..=0x9f) => windows_1252(code as u8),
            Ok(code @ 1..) => char::from_u32(code).unwrap_or('\u{fffd}'),
            _ => '\u{fffd}',
        };
        (c, rest.len() - after.len())
    } else {
        let len = body.find(|c: char| !c.is_ascii_alphanumeric());
        let (name, after) = body.split_at(len.unwrap_or(body.len()));
        if !name.is_empty() && after.starts_with(';') {
            let c = named(name).ok_or(NoText::Unclear)?;
            return Ok(Some((c, name.len() + 2)));
        }
        // Old names work without the semicolon, even in the midst of a word.
        let starts = (2..=name.len().min(6)).rev().map(|len| &name[..len]);
        let mut known = starts.filter_map(|start| Some((old_name(start)?, start.len() + 1)));
        return Ok(known.next());
    };
    let closed = rest[end..].starts_with(';');
    Ok(Some((c, end + usize::from(closed))))
}

fn old_name(name: &str) -> Option<char> {
    const FIRST: [(&str, char); 10] = [
        ("amp", '&'),
        ("AMP", '&'),
        ("lt", '<'),
        ("LT", '<'),
        ("gt", '>'),
        ("GT", '>'),
        ("quot", '"'),
        ("QUOT", '"'),
        ("COPY", '©'),
        ("REG", '®'),
    ];
    // The letters from U+00A0 on.
    const LATIN: &str = "nbsp iexcl cent pound curren yen brvbar sect uml copy ordf laquo not shy \
        reg macr deg plusmn sup2 sup3 acute micro para middot cedil sup1 ordm raquo frac14 frac12 \
        frac34 iquest Agrave Aacute Acirc Atilde Auml Aring AElig Ccedil Egrave Eacute Ecirc Euml \
        Igrave Iacute Icirc Iuml ETH Ntilde Ograve Oacute Ocirc Otilde Ouml times Oslash Ugrave \
        Uacute Ucirc Uuml Yacute THORN szlig agrave aacute acirc atilde auml aring aelig ccedil \
        egrave eacute ecirc euml igrave iacute icirc iuml eth ntilde ograve oacute ocirc otilde \
        ouml divide oslash ugrave uacute ucirc uuml yacute thorn yuml";
    let latin = LATIN.split_whitespace().zip('\u{a0}'..);
    let mut all = FIRST.into_iter().chain(latin);
    all.find(|(known, _)| *known == name).map(|(_, c)| c)
}

fn named(name: &str) -> Option<char> {
    const OTHERS: &[(&str, char)] = &[
        ("apos", '\''),
        ("Tab", '\t'),
        ("NewLine", '\n'),
        ("excl", '!'),
        ("num", '#'),
        ("dollar", '$'),
        ("percnt", '%'),
        ("lpar", '('),
        ("rpar", ')'),
        ("ast", '*'),
        ("plus", '+'),
        ("comma", ','),
        ("period", '.'),
        ("sol", '/'),
        ("colon", ':'),
        ("semi", ';'),
        ("equals", '='),
        ("quest", '?'),
        ("commat", '@'),
        ("lsqb", '['),
        ("lbrack", '['),
        ("bsol", '\\'),
        ("rsqb", ']'),
        ("rbrack", ']'),
        ("Hat", '^'),
        ("lowbar", '_'),
        ("grave", '`'),
        ("lcub", '{'),
        ("lbrace", '{'),
        ("verbar", '|'),
        ("vert", '|'),
        ("rcub", '}'),
        ("rbrace", '}'),
        ("OElig", 'Œ'),
        ("oelig", 'œ'),
        ("Scaron", 'Š'),
        ("scaron", 'š'),
        ("Yuml", 'Ÿ'),
        ("ensp", '\u{2002}'),
        ("emsp", '\u{2003}'),
        ("thinsp", '\u{2009}'),
        ("zwnj", '\u{200c}'),
        ("zwj", '\u{200d}'),
        ("lrm", '\u{200e}'),
        ("rlm", '\u{200f}'),
        ("ndash", '–'),
        ("mdash", '—'),
        ("lsquo", '‘'),
        ("rsquo", '’'),
        ("sbquo", '‚'),
        ("ldquo", '“'),
        ("rdquo", '”'),
        ("bdquo", '„'),
        ("dagger", '†'),
        ("bull", '•'),
        ("hellip", '…'),
        ("permil", '‰'),
        ("lsaquo", '‹'),
        ("rsaquo", '›'),
        ("euro", '€'),
        ("trade", '™'),
        ("larr", '←'),
        ("rarr", '→'),
        ("minus", '−'),
        ("ne", '≠'),
        ("le", '≤'),
        ("ge", '≥'),
    ];
    let other = OTHERS.iter().find(|(known, _)| *known == name);
    old_name(name).or(other.map(|(_, c)| *c))
}

#[derive(Clone, Copy)]
struct Group {
    /// Not text, such as a list of colours.
    skip: bool,
    hidden: bool,
    font_table: bool,
    font: i32,
    /// How many letters follow a `\u` for programs that do not know it.
    fallback: usize,
}

struct Rtf {
    out: String,
    group: Group,
    /// Whether the bytes of a font stand for letters of another code page than 1252.
    foreign_fonts: HashMap<i32, bool>,
    foreign: bool,
    first_font: i32,
    defined_font: i32,
    to_skip: usize,
    high_half: Option<u16>,
}

/// Stops after `limit` bytes of text, and tells if it had to. Bytes that belong to another code page than
/// 1252 are refused, and so are those of an unknown one. Most programs write such
/// letters by their number as well.
pub(crate) fn from_rtf(
    rtf: &[u8],
    limit: usize,
    clock: &mut Clock,
) -> Result<(String, bool), NoText> {
    if !rtf.starts_with(br"{\rtf") {
        return Err(NoText::Unclear);
    }
    let mut groups = Vec::new();
    let mut starred = false;
    let mut state = Rtf {
        out: String::new(),
        group: Group {
            skip: false,
            hidden: false,
            font_table: false,
            font: 0,
            fallback: 1,
        },
        foreign_fonts: HashMap::new(),
        foreign: true,
        first_font: 0,
        defined_font: 0,
        to_skip: 0,
        high_half: None,
    };
    let mut rest = rtf;
    while state.out.len() < limit {
        clock.tick()?;
        let (&first, after) = rest.split_first().ok_or(NoText::Unclear)?;
        rest = after;
        let after_star = std::mem::take(&mut starred);
        match first {
            b'{' if groups.len() < MAX_DEPTH => {
                groups.push(state.group);
                state.to_skip = 0;
            }
            b'{' => return Err(NoText::Unclear),
            b'}' => {
                state.group = groups.pop().ok_or(NoText::Unclear)?;
                state.to_skip = 0;
                if groups.is_empty() {
                    break;
                }
            }
            b'\\' => {
                let (&symbol, after) = rest.split_first().ok_or(NoText::Unclear)?;
                if symbol.is_ascii_alphabetic() {
                    let (word, number, after) = control_word(rest);
                    rest = after;
                    if word == b"bin" {
                        let len = usize::try_from(number.unwrap_or(0)).unwrap_or(0);
                        rest = rest.get(len..).ok_or(NoText::Unclear)?;
                    } else {
                        // Word knows these, so the star does not hide them.
                        let is_known = matches!(word, b"cs" | b"moMath" | b"moMathPara");
                        state.group.skip |= after_star && !is_known;
                        state.apply(word, number);
                    }
                    continue;
                }
                rest = after;
                match symbol {
                    b'*' => starred = true,
                    b'\'' => {
                        let digits = rest.get(..2).and_then(|d| std::str::from_utf8(d).ok());
                        let byte = digits.and_then(|d| u8::from_str_radix(d, 16).ok());
                        state.byte(byte.ok_or(NoText::Unclear)?)?;
                        rest = &rest[2..];
                    }
                    b'\\' | b'{' | b'}' => state.byte(symbol)?,
                    b'~' => state.byte(b' ')?,
                    b'_' => state.byte(b'-')?,
                    b'\r' | b'\n' => state.push('\n'),
                    _ => {}
                }
            }
            b'\r' | b'\n' | 0 => starred = after_star,
            _ if state.group.skip => {
                let is_special = |b: &u8| matches!(b, b'\\' | b'{' | b'}');
                let len = rest.iter().position(is_special);
                rest = &rest[len.unwrap_or(rest.len())..];
            }
            byte => state.byte(byte)?,
        }
    }
    Ok((state.out.trim().to_string(), state.out.len() >= limit))
}

fn control_word(rest: &[u8]) -> (&[u8], Option<i32>, &[u8]) {
    let is_letter = |b: &&u8| b.is_ascii_alphabetic();
    let (word, rest) = rest.split_at(rest.iter().take_while(is_letter).count());
    let sign = usize::from(rest.starts_with(b"-"));
    let digits = rest[sign..].iter().take_while(|b| b.is_ascii_digit());
    let (number, after) = rest.split_at(match digits.count() {
        0 => 0,
        digits => sign + digits,
    });
    let number = std::str::from_utf8(number).ok().filter(|n| !n.is_empty());
    let number = number.map(|n| n.parse().unwrap_or(i32::MAX));
    (word, number, after.strip_prefix(b" ").unwrap_or(after))
}

impl Rtf {
    fn push(&mut self, c: char) {
        if !self.group.skip && !self.group.hidden {
            push(&mut self.out, c);
        }
    }

    fn byte(&mut self, byte: u8) -> Result<(), NoText> {
        if self.to_skip > 0 {
            self.to_skip -= 1;
            return Ok(());
        }
        let foreign = self.foreign_fonts.get(&self.group.font);
        let shown = !self.group.skip && !self.group.hidden;
        if shown && byte >= 0x80 && *foreign.unwrap_or(&self.foreign) {
            return Err(NoText::Unclear);
        }
        self.push(windows_1252(byte));
        Ok(())
    }

    fn utf16(&mut self, unit: u16) {
        let high = self.high_half.take();
        if (0xd800..0xdc00).contains(&unit) {
            self.high_half = Some(unit);
            return;
        }
        let units = high.into_iter().chain([unit]);
        for c in char::decode_utf16(units) {
            self.push(c.unwrap_or('\u{fffd}'));
        }
    }

    fn apply(&mut self, word: &[u8], number: Option<i32>) {
        self.to_skip = 0;
        let group = &mut self.group;
        match word {
            b"u" => {
                self.to_skip = group.fallback;
                self.utf16(number.unwrap_or(0) as u16);
            }
            b"uc" => group.fallback = usize::try_from(number.unwrap_or(1)).unwrap_or(0),
            b"par" | b"line" | b"sect" | b"page" | b"column" | b"softline" => self.push('\n'),
            b"row" | b"nestrow" if !group.skip => end_line(&mut self.out),
            b"tab" | b"cell" | b"nestcell" => self.push('\t'),
            b"emspace" | b"enspace" | b"qmspace" => self.push(' '),
            b"emdash" => self.push('—'),
            b"endash" => self.push('–'),
            b"bullet" => self.push('•'),
            b"lquote" => self.push('‘'),
            b"rquote" => self.push('’'),
            b"ldblquote" => self.push('“'),
            b"rdblquote" => self.push('”'),
            b"v" => group.hidden = number != Some(0),
            b"plain" => {
                group.hidden = false;
                group.font = self.first_font;
            }
            b"deff" => {
                self.first_font = number.unwrap_or(0);
                group.font = self.first_font;
            }
            b"f" if group.font_table => self.defined_font = number.unwrap_or(0),
            b"f" => group.font = number.unwrap_or(0),
            b"fcharset" => {
                let foreign = match number {
                    // Western letters, and the pictures of symbol fonts.
                    Some(0 | 2) => false,
                    Some(1) => self.foreign,
                    _ => true,
                };
                self.foreign_fonts.insert(self.defined_font, foreign);
            }
            b"ansicpg" => self.foreign = number != Some(1252),
            b"mac" | b"pc" | b"pca" => self.foreign = true,
            b"fonttbl" => {
                group.font_table = true;
                group.skip = true;
            }
            b"colortbl" | b"stylesheet" | b"info" | b"pict" | b"filetbl" | b"header"
            | b"headerl" | b"headerr" | b"headerf" | b"footer" | b"footerl" | b"footerr"
            | b"footerf" | b"listtext" | b"pntext" | b"nonesttables" | b"xe" | b"tc" => {
                group.skip = true;
            }
            // The text of a drawn box is inside of a part that is skipped.
            b"shptxt" => group.skip = false,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::NoText::*;
    use super::*;
    use std::time::{Duration, Instant};

    const LIMIT: usize = 1 << 18;

    fn clock() -> Clock {
        Clock::until(Instant::now() + Duration::from_secs(60))
    }

    fn html(text: &str) -> Result<String, NoText> {
        let (text, stopped) = from_html(text.as_bytes(), LIMIT, &mut clock())?;
        assert!(!stopped);
        Ok(text)
    }

    fn rtf(body: &str) -> Result<String, NoText> {
        let start = r"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0\fnil\fcharset0 Calibri;}{\f1\fnil\fcharset204 Arial;}{\f2 Symbol;}}{\colortbl ;\red0\green0\blue0;}{\*\generator Riched20;}\uc1 ";
        let file = format!("{start}{body}}}\r\n\0");
        let (text, stopped) = from_rtf(file.as_bytes(), LIMIT, &mut clock())?;
        assert!(!stopped);
        Ok(text)
    }

    #[test]
    fn html_gives_its_text() {
        for (markup, text) in [
            ("sk-<b>ab</b>c", "sk-abc"),
            ("pass<wbr>w&shy;o&#8203;rd", "password"),
            (
                "<p>one</p>\n  <p>two<br>three</p><div>four</div>",
                "one\ntwo\nthree\nfour",
            ),
            ("secret\n     key&nbsp;is&#160;x", "secret key is x"),
            ("<pre>a\r\n  b</pre> c\n d", "a\n  b\nc d"),
            (
                "<table><tr><td>a</td><td>b</td></tr><tr><td>c<td>d</table>",
                "a\tb\nc\td",
            ),
            (
                "&lt;b&gt; &amp;amp; &quot;&#x41;&#66;&quot; &euro;&uuml;&yuml;",
                "<b> &amp; \"AB\" €üÿ",
            ),
            ("&#146;&#0;&#xFFFFFFFFFF;", "’\u{fffd}\u{fffd}"),
            ("a < b && c &amp d", "a < b && c & d"),
            ("?a=1&b=2", "?a=1&b=2"),
            (
                "<html><head><title>T</title><STYLE>p > a {}</Style></head><body>x</body>",
                "x",
            ),
            ("<script>if (a</b/.test('</')) {}</script >x", "x"),
            ("a<!-- <b> > --><!-->b<!DOCTYPE html><?xml x?>c", "abc"),
            ("<a title=\"1>2\" href='>' data-x = \">\">x</a>", "x"),
            ("<a title=it's>x</a><a href=x=\"y>z</a>", "xz"),
            ("<o:p>x</o:p><br class=\"Apple-interchange-newline\">", "x"),
            ("Schl\u{fc}ssel \u{1f511}", "Schl\u{fc}ssel \u{1f511}"),
            ("", ""),
            ("<img src=x>", ""),
            ("a<!-- <b> --!>b<!--!>-->c<!---!>-->d", "abcd"),
            (
                "hun&shyter2 hun&zwnj;ter2 &ltb&gt &COPY; &notin &euro 5",
                "hunter2 hunter2 <b> © ¬in &euro 5",
            ),
            ("<a =\">x<b title=\"y\">y</b>", "xy"),
            ("<a\">x<b a = \">\" b\">y</ =\">z\"", "xyz\""),
            ("<script=\"\">x<script>a</scripts><b></script>y", "xy"),
            ("<iframe><script></iframe>x<noembed><b></noembed>", "x"),
            ("<textarea>a &amp;\nb</textarea>", "a &\nb"),
            ("<b title='\u{fffd}'>x", "x"),
        ] {
            assert_eq!(html(markup).as_deref(), Ok(text), "{markup}");
        }
    }

    #[test]
    fn html_that_cannot_be_told_is_refused() {
        for markup in [
            "a &unknown; b",
            "a <b",
            "a <b c=\"",
            "<!-- a",
            "<style>a",
            "a\0b",
            "a\u{fffd}b",
            "<xmp>a",
            "<plaintext>a",
            "<textarea><script></textarea>a<script></script>",
        ] {
            assert_eq!(html(markup), Err(Unclear), "{markup}");
        }
        let latin = from_html(b"Schl\xfcssel", LIMIT, &mut clock());
        assert_eq!(latin, Err(Unclear));
    }

    #[test]
    fn rtf_gives_its_text() {
        for (body, text) in [
            (r"\pard\f0\fs22 sk-{\b ab}\b0 c\par", "sk-abc"),
            (r"one\par two\line three\tab four", "one\ntwo\nthree\tfour"),
            (r"\{a\}\\b\~c\_d\-e", r"{a}\b c-de"),
            (r"Schl\'fcssel \'80\'93", "Schlüssel €“"),
            (r"\u252?\u-10179?\u-8943?\u8217\'92s", "ü\u{1f511}’s"),
            (r"\uc0\u8217 s \uc2\u252 xxy", "’s üy"),
            (r"{\uc3\u252 xx}y", "üy"),
            (r"{\f1\u1087\'ef}x", "пx"),
            ("sk-\r\nabc", "sk-abc"),
            ("a\\\nb", "a\nb"),
            (
                r"a{\pict\pngblip 89504e47}b{\*\unknown c{d}}e{\v hidden}f\v g\v0 h",
                "abefh",
            ),
            (r"{\pict\bin5 }}{{\ }x", "x"),
            (r"{\field{\*\fldinst HYPERLINK x}{\fldrslt link}}", "link"),
            (r"{\pntext\f2\'B7\tab}item", "item"),
            (r"{\shp{\*\shpinst{\sp{\sn a}{\sv b}}{\shptxt box}}}", "box"),
            (r"a\cell b\cell\row c\cell\row", "a\tb\nc"),
            (r"{\*\cs15 a}{\* b\b c}{\*}\b d", "a bcd"),
            (r"{\*\moMathPara{\*\moMath{\mr\mscr0 x}}}", "x"),
            ("{\\*\r\n\\unknown a}b", "b"),
            ("", ""),
        ] {
            assert_eq!(rtf(body).as_deref(), Ok(text), "{body}");
        }
    }

    #[test]
    fn rtf_that_cannot_be_told_is_refused() {
        for body in [r"{\f1 \'ef}", r"\'zz", "{", r"\bin99 x"] {
            let result = rtf(body);
            assert_eq!(result, Err(Unclear), "{body}");
        }
        for file in [
            r"plain",
            r"{\rtf1\ansi\ansicpg1251 \'ef}",
            r"{\rtf1\mac \'ef}",
            r"{\rtf1\ansi \'ef}",
            r"{\rtf1{\fonttbl{\f0\fcharset1 A;}}\f0 \'ef}",
        ] {
            let result = from_rtf(file.as_bytes(), LIMIT, &mut clock());
            assert_eq!(result, Err(Unclear), "{file}");
        }
        assert_eq!(rtf(&"{".repeat(MAX_DEPTH + 1)), Err(Unclear));
        for (file, text) in [
            (r"{\rtf1 a}", "a"),
            (r"{\rtf1{\fonttbl{\f0\fcharset0 A;}}\f0 \'ef}", "ï"),
        ] {
            let result = from_rtf(file.as_bytes(), LIMIT, &mut clock());
            assert_eq!(result, Ok((text.into(), false)), "{file}");
        }
    }

    #[test]
    fn both_stop_in_time_and_at_the_limit() {
        let mut late = Clock::until(Instant::now());
        let page = "<b>a</b>".repeat(5000);
        assert_eq!(from_html(page.as_bytes(), LIMIT, &mut late), Err(Late));
        let file = format!(r"{{\rtf1 {}", r"\b a".repeat(5000));
        assert_eq!(from_rtf(file.as_bytes(), LIMIT, &mut late), Err(Late));

        // Short enough to be read before the clock is looked at again.
        assert_eq!(from_html(b"a", LIMIT, &mut late), Err(Late));

        let mut clock = clock();
        let text = from_html(page.as_bytes(), 100, &mut clock).unwrap();
        assert_eq!(text, ("a".repeat(100), true));
        // The end of the file is missing, but was not needed.
        let text = from_rtf(file.as_bytes(), 100, &mut clock).unwrap();
        assert_eq!(text, ("a".repeat(100), true));
    }

    #[test]
    fn clock_runs_inside_of_long_parts() {
        let mut late = Clock::until(Instant::now());
        let many = |part: &str| part.repeat(5000);
        let tag = format!("<a {}>", many("b "));
        assert_eq!(tag_len(&tag, &mut late), Err(Late));
        let comment = format!("<!--a{}-->", many(">"));
        assert_eq!(tag_len(&comment, &mut late), Err(Late));
        let style = format!("{}</style>", many("</a>"));
        assert_eq!(end_of_raw(&style, "style", &mut late), Err(Late));

        // Nothing else may look at every letter of them. That would take seconds.
        for start in ["<!--", "</"] {
            let part = &start[start.len() - 1..];
            let page = format!("{start}{}-->x", part.repeat(32 << 20));
            let started = Instant::now();
            assert_eq!(html(&page).as_deref(), Ok("x"));
            assert!(started.elapsed() < Duration::from_millis(500), "{start}");
        }
    }
}

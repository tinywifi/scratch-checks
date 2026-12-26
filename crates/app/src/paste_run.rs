//! What happens between "paste this" and the finished paste. Everything that takes a `System` waits
//! for other programs, so it belongs on the thread that owns the clipboard.

use crate::settings::Settings;
use hoardling_core::template::{self, MAX_FILLED, TooLarge, Values};
use hoardling_core::transform::Transform;
use hoardling_core::{App, AppList, Capture, ClipId, Format, Kind, Origin};
use hoardling_sys::keystroke::{Keystroke, ParseError, SUGGESTIONS};
use hoardling_sys::type_text::{Typed, time_for};
use hoardling_sys::{Blocked, Error, Pasted};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::{fmt, iter};

const TEXT: &str = "text/plain";
const HTML: &str = "text/html";
const FILES: &str = "text/uri-list";

const USUAL_KEYS: &str = if cfg!(target_os = "macos") {
    "Cmd+V"
} else {
    "Ctrl+V"
};
// Some Windows programs show a lone line feed as nothing at all.
const LINE_END: &str = if cfg!(windows) { "\r\n" } else { "\n" };

// The system only tells that the keys were sent. The program takes the clip from the clipboard a
// moment later, and until then nothing may replace the clip or move the cursor.
const TAKING: Duration = Duration::from_millis(100);
const MODIFIERS_HELD: Duration = Duration::from_secs(1);
const MOST_LEFT: usize = 500;
const TYPED_UNASKED: Duration = Duration::from_secs(30);
// Browsers stop nesting elements at some depth and put the rest side by side.
const MOST_NESTED: usize = 100;

/// What the system does for a paste. The app fills this in with the functions of `hoardling_sys`.
pub trait System {
    /// `Target` in the `paste` module of the system.
    type Window: PartialEq;

    /// The window that was remembered last.
    fn target(&self) -> Option<Self::Window>;
    /// First waits as `keep_clip` says, and reads a change of the clipboard that nobody has read yet.
    /// The write would lose it.
    fn write_clipboard(&self, formats: &[Format]) -> Result<(), Error>;
    /// Whether the clipboard still holds what `write_clipboard` put there last. In doubt it says no.
    fn holds_own_copy(&self) -> bool;
    /// Returns once the window is in front.
    fn bring_forward(&self, window: &Self::Window) -> Result<(), Blocked>;
    /// Sends keys to the window if it is in front, and never brings it there.
    fn paste_if_in_front(&self, window: &Self::Window, keys: &[Keystroke])
    -> Result<Pasted, Error>;
    /// Types into the window if it is in front, and never brings it there. Copies that the person
    /// makes meanwhile are saved.
    fn type_text(&self, window: &Self::Window, text: &str, delay: Duration)
    -> Result<Typed, Error>;
    /// Waits until no modifier key is held any more, and says whether that happened in time.
    fn wait_for_modifiers_up(&self, limit: Duration) -> bool;
    /// Copies that the person makes meanwhile are saved.
    fn pause(&self, time: Duration);
    /// Returns at once. Whatever is written or typed next waits until this time is over, unless the
    /// clip is gone before.
    fn keep_clip(&self, time: Duration);
}

/// Where a paste goes and how, as it was when the person gave the command.
pub struct Target<W> {
    window: Option<W>,
    was_in_front: bool,
    keys: Result<Vec<Keystroke>, ParseError>,
    delay: Duration,
    type_delay: Duration,
}

impl<W: PartialEq> Target<W> {
    /// `window` and `app` are the answers of `target` and `target_app` at the moment of the
    /// command. `app` is empty when nobody can tell which it is. Without a window the clip is only
    /// copied, which is also right for a hotkey that found no window in front.
    ///
    /// `was_in_front` is true for a global hotkey, unless a window of Hoardling was in front. The
    /// person has then left the window if it is no longer there, so it is not brought back.
    ///
    /// `own_keys` is false for an administrator window while Hoardling is elevated. Any program of
    /// the account can change the settings, and keys from there would act with rights it lacks.
    pub fn new(
        window: Option<W>,
        was_in_front: bool,
        app: &App,
        settings: &Settings,
        own_keys: bool,
    ) -> Target<W> {
        Target {
            window,
            was_in_front,
            keys: paste_keys(app, settings, own_keys),
            delay: Duration::from_millis(settings.paste_delay.into()),
            type_delay: Duration::from_millis(settings.type_delay.into()),
        }
    }

    /// For the clips after the first one. Whoever has gone to another window by then stays there.
    pub fn is_in_front_now(&mut self) {
        self.was_in_front = true;
    }

    // The window, unless a hotkey was pressed in another one since.
    fn check(&self, system: &impl System<Window = W>) -> Result<&W, Why> {
        let no_target = Why::Blocked(Blocked::NoTarget);
        let window = self.window.as_ref().ok_or(no_target)?;
        if system.target().as_ref() != Some(window) {
            return Err(Why::TargetChanged);
        }
        Ok(window)
    }
}

fn paste_keys(
    app: &App,
    settings: &Settings,
    own_keys: bool,
) -> Result<Vec<Keystroke>, ParseError> {
    let is_for = |entry: &str| AppList::new(&[entry.to_string()]).0.has(app);
    let mut entries = settings.app_keystrokes.iter().filter(|_| own_keys);
    // Someone who only set the keys for copying still wants the suggested ones for pasting.
    let entry = entries.find(|entry| !entry.paste.is_empty() && is_for(&entry.app));
    if let Some(entry) = entry {
        return entry.paste.iter().map(|k| Keystroke::parse(k)).collect();
    }
    let known = SUGGESTIONS.iter().find(|known| is_for(known.app));
    Keystroke::parse(known.map_or(USUAL_KEYS, |known| known.paste)).map(|keys| vec![keys])
}

/// Keys to send after the paste.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Then {
    /// How often to press the left arrow key. It is not pressed if Enter follows, which would
    /// otherwise split the text.
    pub left: usize,
    pub enter: bool,
}

impl Then {
    fn keys(self) -> Result<Vec<Keystroke>, ParseError> {
        let left = if self.enter { 0 } else { self.left };
        let names = iter::repeat_n("Left", left).chain(self.enter.then_some("Enter"));
        names.map(Keystroke::parse).collect()
    }
}

#[derive(Debug)]
pub enum Outcome {
    Pasted,
    /// The clip was pasted, but the keys after it were not sent.
    Unfinished(Why),
    /// The clip is on the clipboard and was not pasted. Only after `Why::Partly` it may have been.
    OnlyCopied(Why),
    /// Another program changed the clipboard before the paste, and that change is still there.
    /// Nothing was pasted.
    Replaced,
    NotCopied(Error),
    /// There was nothing to paste, so the clipboard was left alone.
    Nothing,
}

#[derive(Debug)]
pub enum Why {
    Blocked(Blocked),
    /// Another window has become the target since the command.
    TargetChanged,
    /// Another program changed the clipboard, perhaps before the paste had taken the clip.
    Replaced,
    /// The queue was ended during the wait.
    Ended,
    /// The person did not let go of the hotkey.
    KeysHeld,
    /// These keys cannot be sent, and none was. The error says what to change.
    Keys(Error),
    /// The system took only some of the key events, or none. The program may have acted on them.
    Partly(Error),
}

/// Returns right after the last key. The next paste waits if the program still needs time to take the
/// clip.
pub fn paste<S: System>(
    clip: &[Format],
    then: Then,
    target: &Target<S::Window>,
    system: &S,
) -> Outcome {
    paste_unless(None, clip, then, target, system)
}

// `ended` is there for a press on the queue key.
fn paste_unless<S: System>(
    ended: Option<&AtomicBool>,
    clip: &[Format],
    then: Then,
    target: &Target<S::Window>,
    system: &S,
) -> Outcome {
    if let Err(outcome) = copy(clip, system) {
        return outcome;
    }
    match send(ended, target, system) {
        Ok(()) => (),
        Err(Why::Replaced) => return Outcome::Replaced,
        Err(why) => return Outcome::OnlyCopied(why),
    }
    let taking = target.delay.max(TAKING);
    if then == Then::default() {
        system.keep_clip(taking);
        return Outcome::Pasted;
    }
    system.pause(taking);
    let window = is_ready(target, system);
    match window.and_then(|window| press(&then.keys(), window, system)) {
        Ok(()) => Outcome::Pasted,
        Err(why) => Outcome::Unfinished(why),
    }
}

fn copy(clip: &[Format], system: &impl System) -> Result<(), Outcome> {
    if clip.is_empty() {
        return Err(Outcome::Nothing);
    }
    system.write_clipboard(clip).map_err(Outcome::NotCopied)
}

fn send<S: System>(
    ended: Option<&AtomicBool>,
    target: &Target<S::Window>,
    system: &S,
) -> Result<(), Why> {
    bring_forward(target, is_ready(target, system)?, system)?;
    // During the delay the person may have held them again for the next clip.
    let are_up = ended.is_none() || system.wait_for_modifiers_up(MODIFIERS_HELD);
    // The waits are long enough for a copy or a command somewhere else.
    let window = is_ready(target, system)?;
    if ended.is_some_and(|ended| ended.load(Ordering::Relaxed)) {
        return Err(Why::Ended);
    }
    if !are_up {
        return Err(Why::KeysHeld);
    }
    press(&target.keys, window, system)
}

// The window has to be checked again afterwards.
fn bring_forward<S: System>(
    target: &Target<S::Window>,
    window: &S::Window,
    system: &S,
) -> Result<(), Why> {
    if !target.was_in_front {
        system.bring_forward(window).map_err(Why::Blocked)?;
    }
    system.pause(target.delay);
    Ok(())
}

// A replaced clip comes first, because every other answer says that it is on the clipboard.
fn is_ready<'a, S: System>(
    target: &'a Target<S::Window>,
    system: &S,
) -> Result<&'a S::Window, Why> {
    let window = target.check(system);
    if !system.holds_own_copy() {
        return Err(Why::Replaced);
    }
    window
}

fn press<S: System>(
    keys: &Result<Vec<Keystroke>, ParseError>,
    window: &S::Window,
    system: &S,
) -> Result<(), Why> {
    let unknown = |problem: &ParseError| Why::Keys(Error::Keys(problem.to_string()));
    match system.paste_if_in_front(window, keys.as_ref().map_err(unknown)?) {
        Ok(Pasted::Sent) => Ok(()),
        Ok(Pasted::OnlyCopied(blocked)) => Err(Why::Blocked(blocked)),
        Err(error @ Error::Keys(_)) => Err(Why::Keys(error)),
        Err(error) => Err(Why::Partly(error)),
    }
}

/// What one of the two paste commands makes of a clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    AsCopied,
    PlainText,
    Paths,
}

/// `plain` tells which of the two commands it is. The setting swaps them, but only for text.
pub fn form_of(kind: Kind, plain: bool, settings: &Settings) -> Form {
    match kind {
        Kind::Text if plain != settings.plain_by_default => Form::PlainText,
        Kind::Files if plain => Form::Paths,
        _ => Form::AsCopied,
    }
}

/// The clip as it goes on the clipboard for one of the two paste commands, as `form_of` says.
pub fn as_chosen(clip: Vec<Format>, plain: bool, settings: &Settings) -> Combined {
    let mut clip = Capture {
        formats: clip,
        source_app: None,
        at: 0,
        origin: Origin::default(),
    };
    match form_of(clip.kind(), plain, settings) {
        Form::AsCopied => (),
        Form::PlainText => {
            let is_text = |format: &Format| format.name == TEXT && !format.data.is_empty();
            clip.formats.retain(is_text);
        }
        Form::Paths => {
            let Ok(paths) = file_paths([Ok::<_, Infallible>(clip.formats)]);
            return paths;
        }
    }
    Combined {
        formats: clip.formats,
        left_out: 0,
    }
}

/// What is pasted in place of the chosen clips.
pub struct Combined {
    /// Empty when nothing could be used.
    pub formats: Vec<Format>,
    pub left_out: usize,
}

/// Why clips could not be joined. Nothing may be pasted then.
#[derive(Debug, PartialEq, Eq)]
pub enum JoinError<E> {
    Read(E),
    /// The text would be larger than `template::MAX_FILLED`.
    TooLarge,
}

impl<E: fmt::Display> fmt::Display for JoinError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JoinError::Read(error) => write!(f, "{error}"),
            JoinError::TooLarge => write!(
                f,
                "together the clips are larger than {} MB",
                MAX_FILLED / (1024 * 1024)
            ),
        }
    }
}

impl<E: std::error::Error> std::error::Error for JoinError<E> {}

/// Clips without text are left out. HTML is kept if all the others have it, if each of them can
/// stand beside the rest, and if text and HTML together are not larger than `template::MAX_FILLED`.
pub fn join<E>(
    clips: impl IntoIterator<Item = Result<Vec<Format>, E>>,
    separator: &str,
) -> Result<Combined, JoinError<E>> {
    let separator = separator.replace("\r\n", "\n").replace('\r', "\n");
    let separator = separator.replace('\n', LINE_END);
    let between = markup(&separator);
    let mut text = String::new();
    let mut html = Some(String::new());
    let mut left_out = 0;
    for clip in clips {
        let clip = clip.map_err(JoinError::Read)?;
        let Some(part) = text_of(&clip) else {
            left_out += 1;
            continue;
        };
        html = html.and_then(|mut all| {
            let part = std::str::from_utf8(data(&clip, HTML)?).ok()?;
            if !text.is_empty() {
                all += &between;
            }
            is_complete(part).then(|| all + part)
        });
        if !text.is_empty() {
            text += &separator;
        }
        text += part;
        if text.len() > MAX_FILLED {
            return Err(JoinError::TooLarge);
        }
        html = html.filter(|html| text.len() + html.len() <= MAX_FILLED);
    }
    let html = html.filter(|_| !text.is_empty());
    let mut formats = only_text(text);
    formats.extend(html.map(|html| format(HTML, html)));
    Ok(Combined { formats, left_out })
}

fn markup(separator: &str) -> String {
    let escaped = separator
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let lines = escaped.replace(LINE_END, "<br>");
    // Otherwise a tab or a second space would not show.
    format!("<span style=\"white-space:pre-wrap\">{lines}</span>")
}

/// Whether a piece of HTML leaves its neighbours alone: it closes what it opens, in order, and has
/// only elements whose effect ends there. A whole page, a comment or anything unknown is refused,
/// since the text of a clip is always right. So is an empty piece, or its clip would be missing.
fn is_complete(html: &str) -> bool {
    // Chrome puts this before every copy on macOS.
    let html = html.strip_prefix("<meta charset='utf-8'>").unwrap_or(html);
    if html.trim().is_empty() {
        return false;
    }
    let html = html.to_ascii_lowercase();
    let mut open: Vec<&str> = Vec::new();
    for tag in html.split('<').skip(1) {
        let end = tag.strip_prefix('/');
        let Some(name) = read_tag(end.unwrap_or(tag)) else {
            return false;
        };
        if end.is_some() {
            if open.pop() != Some(name) {
                return false;
            }
            continue;
        }
        if !is_allowed(name, open.last().copied().unwrap_or_default()) {
            return false;
        }
        if matches!(name, "br" | "col" | "hr" | "img" | "wbr") {
            continue;
        }
        if open.len() == MOST_NESTED {
            return false;
        }
        open.push(name);
    }
    open.is_empty()
}

fn is_allowed(name: &str, parent: &str) -> bool {
    match name {
        "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => parent == "table",
        "col" => parent == "colgroup",
        "tr" => matches!(parent, "table" | "tbody" | "tfoot" | "thead"),
        "td" | "th" => parent == "tr",
        "a" | "abbr" | "article" | "aside" | "b" | "bdi" | "bdo" | "big" | "blockquote" | "br"
        | "center" | "cite" | "code" | "dd" | "del" | "dfn" | "div" | "dl" | "dt" | "em"
        | "figcaption" | "figure" | "font" | "footer" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
        | "header" | "hr" | "i" | "img" | "ins" | "kbd" | "li" | "main" | "mark" | "nav" | "ol"
        | "p" | "pre" | "q" | "s" | "samp" | "section" | "small" | "span" | "strike" | "strong"
        | "sub" | "sup" | "table" | "time" | "tt" | "u" | "ul" | "var" | "wbr" => !matches!(
            parent,
            "colgroup" | "table" | "tbody" | "tfoot" | "thead" | "tr"
        ),
        _ => false,
    }
}

// The name of a tag. `tag` begins after `<` or `</` and goes on after the tag. Nothing is given for
// a tag that programs could read in different ways.
fn read_tag(tag: &str) -> Option<&str> {
    let (name, mut rest) = tag.split_at(tag.find(|c: char| !c.is_ascii_alphanumeric())?);
    loop {
        let next = rest.trim_ascii_start();
        if next.starts_with('>') || next.starts_with("/>") {
            return Some(name);
        }
        let is_name = |c: char| c.is_ascii_alphanumeric() || "-_:.".contains(c);
        let length = next.find(|c| !is_name(c))?;
        if length == 0 || next.len() == rest.len() {
            return None;
        }
        rest = &next[length..];
        let Some(value) = rest.strip_prefix('=') else {
            continue;
        };
        rest = match value.chars().next()? {
            quote @ ('"' | '\'') => value[1..].split_once(quote)?.1,
            _ => {
                let ends = |c: char| c.is_ascii_whitespace() || "\"'`=>".contains(c);
                let length = value.find(ends).filter(|length| *length > 0)?;
                &value[length..]
            }
        };
    }
}

/// Clips to paste one after another. The clips are fixed when it is made.
pub struct Queue {
    left: VecDeque<ClipId>,
    progress: Progress,
    ended: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    pub total: usize,
    pub pasted: usize,
    /// Clips that had been deleted when their turn came.
    pub deleted: usize,
    pub left: usize,
}

#[derive(Debug)]
pub struct Turn {
    pub outcome: Outcome,
    /// Deleted clips that were passed over in this turn.
    pub skipped: usize,
    pub progress: Progress,
}

impl Queue {
    /// Setting `ended` ends the queue, also for presses that still wait for their turn and for a
    /// paste that waits for its window.
    pub fn new(clips: Vec<ClipId>, ended: Arc<AtomicBool>) -> Queue {
        let total = clips.len();
        Queue {
            left: clips.into(),
            progress: Progress {
                total,
                left: total,
                ..Default::default()
            },
            ended,
        }
    }

    /// Pastes the next clip in its own format. `None` when there is none or the queue was ended.
    /// `read` gives no formats for a clip that is gone. A clip that was not pasted has its turn
    /// again at the next press, unless it would fail in the same way.
    pub fn next<E, S: System>(
        &mut self,
        read: impl Fn(ClipId) -> Result<Vec<Format>, E>,
        target: &Target<S::Window>,
        system: &S,
    ) -> Result<Option<Turn>, E> {
        if self.left.is_empty() || self.ended.load(Ordering::Relaxed) {
            return Ok(None);
        }
        // The paste lets go of the modifiers. For someone who holds them and taps the hotkey again,
        // the second tap would then be a plain letter for the program.
        let are_up = system.wait_for_modifiers_up(MODIFIERS_HELD);
        let mut clip = Vec::new();
        let mut skipped = 0;
        while clip.is_empty()
            && let Some(&id) = self.left.front()
        {
            clip = read(id)?;
            if clip.is_empty() {
                self.left.pop_front();
                self.progress.deleted += 1;
                skipped += 1;
            }
        }
        if self.ended.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let outcome = if are_up {
            paste_unless(Some(&self.ended), &clip, Then::default(), target, system)
        } else {
            let copied = copy(&clip, system);
            copied.err().unwrap_or(Outcome::OnlyCopied(Why::KeysHeld))
        };
        if !comes_again(&outcome) {
            self.left.pop_front();
        }
        self.progress.pasted += usize::from(matches!(outcome, Outcome::Pasted));
        self.progress.left = self.left.len();
        Ok(Some(Turn {
            outcome,
            skipped,
            progress: self.progress,
        }))
    }
}

// In doubt it does, because a clip that comes twice is noticed and a missing one is not.
fn comes_again(outcome: &Outcome) -> bool {
    match outcome {
        Outcome::Pasted | Outcome::Unfinished(_) | Outcome::Nothing => false,
        Outcome::Replaced => true,
        Outcome::NotCopied(error) => matches!(error, Error::Busy),
        Outcome::OnlyCopied(why) => !matches!(
            why,
            Why::Keys(_) | Why::Blocked(Blocked::NeedsPermission | Blocked::ElevatedTarget)
        ),
    }
}

/// The full paths of copied files, one per line, in the way of the system they come from. Clips
/// without files and addresses that give no path are left out.
pub fn file_paths<E>(
    clips: impl IntoIterator<Item = Result<Vec<Format>, E>>,
) -> Result<Combined, E> {
    file_lines(clips, |path, _| path)
}

pub fn file_names<E>(
    clips: impl IntoIterator<Item = Result<Vec<Format>, E>>,
) -> Result<Combined, E> {
    file_lines(clips, |path, separator| {
        let name = path.trim_end_matches(separator).rsplit(separator).next();
        name.filter(|name| !name.is_empty()).unwrap_or(path)
    })
}

// `part` gets a path and the separator of its folders.
fn file_lines<E>(
    clips: impl IntoIterator<Item = Result<Vec<Format>, E>>,
    part: fn(&str, char) -> &str,
) -> Result<Combined, E> {
    let mut text = String::new();
    let mut left_out = 0;
    for clip in clips {
        let clip = clip?;
        let list = std::str::from_utf8(data(&clip, FILES).unwrap_or_default()).unwrap_or_default();
        let is_address = |line: &&str| !line.is_empty() && !line.starts_with('#');
        let mut addresses = list.lines().map(str::trim).filter(is_address).peekable();
        left_out += usize::from(addresses.peek().is_none());
        for address in addresses {
            let Some((path, separator)) = path_of(address) else {
                left_out += 1;
                continue;
            };
            if !text.is_empty() {
                text += LINE_END;
            }
            text += part(&path, separator);
        }
    }
    Ok(Combined {
        formats: only_text(text),
        left_out,
    })
}

fn path_of(address: &str) -> Option<(String, char)> {
    let rest = address.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    // Finder can give the number of a file, and only macOS knows the path that belongs to it.
    if rest.starts_with("/.file/id=") {
        return None;
    }
    // Only Windows has servers and drives in its addresses.
    let is_windows = !rest.starts_with('/') || rest.get(2..3) == Some(":");
    let (tool, separator) = if is_windows {
        (Transform::WindowsPath, '\\')
    } else {
        (Transform::PosixPath, '/')
    };
    let mut path = tool.apply(address).ok()?;
    if !is_windows && path.len() > 1 {
        path.truncate(path.trim_end_matches('/').len());
    }
    // A line break in a name would make two lines of it, and start a command in a terminal.
    (!path.contains(char::is_control)).then_some((path, separator))
}

/// What a template asks for, to be answered before the window hides.
pub fn questions(clip: &[Format]) -> Vec<String> {
    let text = text_of(clip).unwrap_or_default();
    let asks = template::parse(text).asks;
    asks.into_iter().map(str::to_string).collect()
}

/// Whether the text of the clipboard goes into the template.
pub fn takes_clipboard(clip: &[Format]) -> bool {
    template::parse(text_of(clip).unwrap_or_default()).takes_clipboard()
}

/// A template with everything filled in.
pub struct Filled {
    /// Empty when no text came out of it.
    pub formats: Vec<Format>,
    /// How often the left arrow key has to be pressed after the paste, for `Then`.
    pub left: usize,
    /// The left arrow key would not lead to the place for the cursor, so it stays at the end. The
    /// place is too far away, or the text has letters that are written from right to left.
    pub cursor_stays: bool,
}

/// Only the text of a template is pasted. The answers are in the order of `questions`.
pub fn fill(clip: Vec<Format>, values: &Values) -> Result<Filled, TooLarge> {
    let Some(text) = text_of(&clip) else {
        return Ok(Filled {
            formats: clip,
            left: 0,
            cursor_stays: false,
        });
    };
    let filled = template::parse(text).fill(values)?;
    let is_far = filled.back > MOST_LEFT;
    let cursor_stays = is_far || filled.back > 0 && filled.text.contains(is_right_to_left);
    Ok(Filled {
        formats: only_text(filled.text),
        left: if cursor_stays { 0 } else { filled.back },
        cursor_stays,
    })
}

// The blocks that Unicode sets aside for these scripts, such as Hebrew and Arabic.
fn is_right_to_left(c: char) -> bool {
    matches!(
        c,
        '\u{590}'..='\u{8FF}'
            | '\u{FB1D}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFE}'
            | '\u{10800}'..='\u{10FFF}'
            | '\u{1E800}'..='\u{1EFFF}'
    )
}

#[derive(Debug)]
pub enum Typing {
    Done,
    /// Nobody has agreed to it yet. Nothing was typed.
    Ask(TypingQuestion),
    Stopped {
        typed: usize,
        total: usize,
    },
    /// The error says why, and if a part had been typed before.
    Refused(Error),
    /// The window could not be reached or is no longer the target. Nothing was typed.
    NotTyped(Why),
    /// The clip has no text.
    Nothing,
}

/// Why the person has to agree before a clip is typed. Both reasons can hold at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypingQuestion {
    /// About how long it takes, if that is a while.
    pub long: Option<Duration>,
    /// How often Enter is pressed, once for every line break. It can send a message or start a
    /// command.
    pub enters: usize,
}

/// `delay` is the setting for the time between two characters.
pub fn typing_question(clip: &[Format], delay: Duration) -> Option<TypingQuestion> {
    let text = text_of(clip)?;
    let question = TypingQuestion {
        long: Some(time_for(text, delay)).filter(|time| *time > TYPED_UNASKED),
        enters: text.matches(['\r', '\n']).count() - text.matches("\r\n").count(),
    };
    (question.long.is_some() || question.enters > 0).then_some(question)
}

/// Types the text of a clip and leaves the clipboard alone.
pub fn type_out<S: System>(
    clip: &[Format],
    agreed: bool,
    target: &Target<S::Window>,
    system: &S,
) -> Typing {
    let Some(text) = text_of(clip) else {
        return Typing::Nothing;
    };
    if let Some(question) = typing_question(clip, target.type_delay).filter(|_| !agreed) {
        return Typing::Ask(question);
    }
    let window = target
        .check(system)
        .and_then(|window| bring_forward(target, window, system))
        .and_then(|()| target.check(system));
    let window = match window {
        Ok(window) => window,
        Err(why) => return Typing::NotTyped(why),
    };
    match system.type_text(window, text, target.type_delay) {
        Ok(Typed { finished: true, .. }) => Typing::Done,
        Ok(Typed { typed, .. }) => Typing::Stopped {
            typed,
            total: text.chars().count(),
        },
        Err(Error::Blocked(why)) => Typing::NotTyped(Why::Blocked(why)),
        Err(error) => Typing::Refused(error),
    }
}

fn format(name: &str, data: impl Into<Vec<u8>>) -> Format {
    Format {
        name: name.into(),
        data: data.into(),
    }
}

// An empty text would only wipe the clipboard.
fn only_text(text: String) -> Vec<Format> {
    if text.is_empty() {
        return Vec::new();
    }
    vec![format(TEXT, text)]
}

fn data<'a>(clip: &'a [Format], name: &str) -> Option<&'a [u8]> {
    let format = clip.iter().find(|format| format.name == name)?;
    Some(&format.data)
}

// Blank text beside an image is not what was copied, as in `Capture::kind`.
pub(crate) fn text_of(clip: &[Format]) -> Option<&str> {
    let text = std::str::from_utf8(data(clip, TEXT)?).ok()?;
    let has_image = data(clip, "image/png").is_some();
    let is_there = !text.is_empty() && !(has_image && text.trim().is_empty());
    is_there.then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &str = "image/png";
    // Not `LINE_END`, so that a wrong value there is noticed.
    const BREAK: &str = if cfg!(windows) { "\r\n" } else { "\n" };
    const NOW: Values = Values {
        now: 1_798_229_045_678,
        offset_minutes: 420,
        clipboard: "copied",
        answers: &[],
    };

    fn clip(formats: &[(&str, &str)]) -> Vec<Format> {
        formats.iter().map(|(n, d)| format(n, *d)).collect()
    }

    fn joined(clips: &[&[(&str, &str)]], separator: &str) -> Combined {
        let clips = clips.iter().map(|formats| Ok(clip(formats)));
        join::<Infallible>(clips, separator).unwrap()
    }

    fn paths(clips: &[&[(&str, &str)]]) -> Combined {
        let Ok(paths) = file_paths(clips.iter().map(|c| Ok::<_, Infallible>(clip(c))));
        paths
    }

    fn names(clips: &[&[(&str, &str)]]) -> Combined {
        let Ok(names) = file_names(clips.iter().map(|c| Ok::<_, Infallible>(clip(c))));
        names
    }

    fn lines(lines: &[&str]) -> Vec<Format> {
        clip(&[(TEXT, &lines.join(BREAK))])
    }

    fn swapped() -> Settings {
        Settings {
            plain_by_default: true,
            ..Default::default()
        }
    }

    #[test]
    fn plain_text_is_all_that_stays_when_chosen() {
        let copied = clip(&[(HTML, "<b>a</b>"), (TEXT, " a\r\n"), (PNG, "picture")]);
        let plain = clip(&[(TEXT, " a\r\n")]);
        for (settings, normal, other) in [
            (Settings::default(), &copied, &plain),
            (swapped(), &plain, &copied),
        ] {
            assert_eq!(as_chosen(copied.clone(), false, &settings).formats, *normal);
            assert_eq!(as_chosen(copied.clone(), true, &settings).formats, *other);
        }
    }

    #[test]
    fn an_empty_text_is_nothing_to_paste() {
        let copied = clip(&[(HTML, "<img src=a>"), (TEXT, "")]);
        let plain = as_chosen(copied, true, &Settings::default());
        assert!(plain.formats.is_empty());
        let nothing = Values {
            clipboard: "",
            ..NOW
        };
        let filled = fill(clip(&[(TEXT, "{=clipboard}{=cursor}")]), &nothing).unwrap();
        assert!(filled.formats.is_empty());
    }

    #[test]
    fn images_have_nothing_to_strip() {
        for formats in [
            &[(PNG, "picture")][..],
            &[(PNG, "picture"), (TEXT, " \n")],
            &[("win:Shapes", "shape")],
        ] {
            let copied = clip(formats);
            for settings in [Settings::default(), swapped()] {
                for plain in [false, true] {
                    let chosen = as_chosen(copied.clone(), plain, &settings);
                    assert_eq!(chosen.formats, copied);
                }
            }
        }
    }

    #[test]
    fn files_as_plain_text_are_their_paths() {
        let list = "file:///Users/ann/a.txt\nhttps://example.org/\nfile:///Users/ann/b";
        let formats = [(FILES, list), (TEXT, "a.txt b"), (HTML, "<b>a.txt</b>")];
        for settings in [Settings::default(), swapped()] {
            let normal = as_chosen(clip(&formats), false, &settings);
            assert_eq!(normal.formats, clip(&formats));
            assert_eq!(normal.left_out, 0);
            let plain = as_chosen(clip(&formats), true, &settings);
            assert_eq!(plain.formats, lines(&["/Users/ann/a.txt", "/Users/ann/b"]));
            assert_eq!(plain.left_out, 1);
        }
    }

    // The footer names the second command only where it differs from the first.
    #[test]
    fn the_footer_can_ask_what_a_command_pastes() {
        use Form::{AsCopied, Paths, PlainText};
        for (kind, settings, normal, plain) in [
            (Kind::Text, Settings::default(), AsCopied, PlainText),
            (Kind::Text, swapped(), PlainText, AsCopied),
            (Kind::Files, Settings::default(), AsCopied, Paths),
            (Kind::Files, swapped(), AsCopied, Paths),
            (Kind::Image, Settings::default(), AsCopied, AsCopied),
            (Kind::Image, swapped(), AsCopied, AsCopied),
            (Kind::Other, swapped(), AsCopied, AsCopied),
        ] {
            assert_eq!(form_of(kind, false, &settings), normal, "{kind:?}");
            assert_eq!(form_of(kind, true, &settings), plain, "{kind:?}");
        }
    }

    #[test]
    fn joined_uses_the_chosen_separator() {
        let two_breaks = format!(" |{BREAK}{BREAK}");
        for (separator, between) in [
            ("\n", BREAK),
            ("\r\n", BREAK),
            ("\r", BREAK),
            ("\t", "\t"),
            (", ", ", "),
            ("", ""),
            (" |\r\n\n", two_breaks.as_str()),
        ] {
            let all = joined(
                &[&[(TEXT, "a ")], &[(TEXT, "é\n")], &[(TEXT, "c\r\n")]],
                separator,
            );
            // The line breaks of the clips stay as they were copied.
            let expected = format!("a {between}é\n{between}c\r\n");
            assert_eq!(all.formats, clip(&[(TEXT, &expected)]));
            assert_eq!(all.left_out, 0);
        }
    }

    #[test]
    fn html_is_joined_when_every_clip_has_it() {
        let both = joined(
            &[
                &[(TEXT, "a"), (HTML, "<b>a</b>"), ("text/rtf", "{a}")],
                &[(HTML, "<i>b</i>"), (TEXT, "b")],
            ],
            " <&>\r\n",
        );
        let html = "<b>a</b><span style=\"white-space:pre-wrap\"> &lt;&amp;&gt;<br></span><i>b</i>";
        let text = format!("a <&>{BREAK}b");
        assert_eq!(both.formats, clip(&[(TEXT, &text), (HTML, html)]));
        let one = joined(&[&[(TEXT, "a"), (HTML, "<b>a</b>")], &[(TEXT, "b")]], ",");
        assert_eq!(one.formats, clip(&[(TEXT, "a,b")]));
        let other = joined(&[&[(TEXT, "a")], &[(TEXT, "b"), (HTML, "<b>b</b>")]], ",");
        assert_eq!(other.formats, clip(&[(TEXT, "a,b")]));
        // Its clip would be missing for a program that prefers HTML.
        for blank in ["", " \r\n", "<meta charset='utf-8'>"] {
            let both = [
                [(TEXT, "a"), (HTML, blank)],
                [(TEXT, "b"), (HTML, "<b>b</b>")],
            ];
            let text_only = joined(&both.each_ref().map(|c| &c[..]), ",");
            assert_eq!(text_only.formats, clip(&[(TEXT, "a,b")]), "{blank:?}");
        }
    }

    #[test]
    fn html_that_changes_its_neighbours_is_not_joined() {
        let deep = ["<b>", "</b>"]
            .map(|tag| tag.repeat(MOST_NESTED + 1))
            .concat();
        for piece in [
            "one<!-- x",
            "one<!-- x -->",
            "<!doctype html>one",
            "one<style>",
            "<style>b{color:red}</style>one",
            "one<textarea>",
            "<title>one</title>",
            "<script>one</script>",
            "<template>one</template>",
            "<html><head></head><body>one</body></html>",
            "<div style=\"display:none\">one",
            "<b>one",
            "<a href=\"https://example.org/\">one",
            "one</div>",
            "<b><i>one</b></i>",
            "<b/>one",
            "<tr><td>a1</td><td>b1</td></tr>",
            "<td>one</td>",
            "<table><tr><td>one</td></tr>",
            "<table><td>one</td></table>",
            "<table><b><tr><td>one</td></tr></b></table>",
            "<table><b>one</b></table>",
            "<select><option>one</select>",
            "<o:p>one</o:p>",
            "1 < 2",
            "one<b",
            "<b title=\"one>one</b>",
            "<b ='x>'>one</b>",
            "<b a= b='x>'>one</b>",
            "<b a=b='x>'>one</b>",
            "<b a='x'b='y'>one</b>",
            "<b title=it's>one</b>",
            &deep,
        ] {
            let pieces = [("one", piece), ("two", "<b>two</b>")];
            let [a, b] = pieces.map(|(text, html)| [(TEXT, text), (HTML, html)]);
            for order in [[&a[..], &b], [&b, &a]] {
                let all = joined(&order, " ");
                assert_eq!(all.formats.len(), 1, "{piece}");
                assert_eq!(all.formats[0].name, TEXT);
            }
        }
    }

    #[test]
    fn html_that_is_complete_is_joined() {
        for piece in [
            "one &amp; <br> two > one<BR/>",
            "<P CLASS=x>one</p>",
            "<div style=\"color: red\" data-x='a > b' hidden>one <b>two</b></div >",
            "<a href=https://example.org/>one</a>",
            "<ul>\n<li>one</li>\r\n<li><img src='a.png' alt=\"\"></li>\n</ul>",
            "<table border=0><colgroup><col width=10></colgroup>\n<tbody>\n<tr><td>a1</td>\
             <th><table><tr><td>b1</td></tr></table></th></tr></tbody></table>",
            "<meta charset='utf-8'><span>one</span>",
        ] {
            let all = joined(&[&[(TEXT, "a"), (HTML, piece)]], " ");
            assert_eq!(all.formats, clip(&[(TEXT, "a"), (HTML, piece)]));
        }
    }

    #[test]
    fn a_joined_paste_has_a_limit() {
        let half = "a".repeat(MAX_FILLED / 2);
        let text = [(TEXT, half.as_str())];
        let join =
            |separator: &str| join::<Infallible>([Ok(clip(&text)), Ok(clip(&text))], separator);
        assert_eq!(join("").unwrap().formats[0].data.len(), MAX_FILLED);
        let error = join("-").err().unwrap();
        assert_eq!(error, JoinError::TooLarge);
        assert_eq!(
            error.to_string(),
            "together the clips are larger than 16 MB"
        );
    }

    // It mostly holds pictures, and the text is right without it.
    #[test]
    fn html_that_grows_too_large_is_left_out_of_a_joined_paste() {
        let html = "a".repeat(MAX_FILLED);
        for (html, is_kept) in [(&html[2..], true), (&html[1..], false)] {
            let last = [(TEXT, "ab"), (HTML, html)];
            let mut expected = clip(&last);
            expected.truncate(if is_kept { 2 } else { 1 });
            assert!(joined(&[&last], "").formats == expected);
        }
        let half = [(TEXT, "a"), (HTML, &html[MAX_FILLED / 2..])];
        let small = [(TEXT, "b"), (HTML, "b")];
        let all = joined(&[&half, &half, &small], "-");
        assert!(all.formats == clip(&[(TEXT, "a-a-b")]));
        assert_eq!(all.left_out, 0);
    }

    #[test]
    fn clips_without_text_are_left_out_and_counted() {
        let all = joined(
            &[
                &[(PNG, "picture")],
                &[(TEXT, "a"), (HTML, "a")],
                &[],
                &[(TEXT, " "), (PNG, "picture")],
                &[(TEXT, "b"), (HTML, "b")],
                &[(TEXT, "")],
            ],
            "-",
        );
        assert_eq!(all.left_out, 4);
        let html = "a<span style=\"white-space:pre-wrap\">-</span>b";
        assert_eq!(all.formats, clip(&[(TEXT, "a-b"), (HTML, html)]));
        let none = joined(&[&[(PNG, "picture")]], "-");
        assert!(none.formats.is_empty());
        assert_eq!(none.left_out, 1);
    }

    #[test]
    fn a_clip_that_cannot_be_read_stops_the_join() {
        let clips = || [Ok(clip(&[(TEXT, "a")])), Err("broken")];
        let error = join(clips(), ",").err().unwrap();
        assert_eq!(error, JoinError::Read("broken"));
        assert_eq!(error.to_string(), "broken");
        assert_eq!(file_paths(clips()).err(), Some("broken"));
    }

    #[test]
    fn files_become_paths_and_names() {
        let windows =
            "file:///C:/a%20b/%C3%A9%23.txt\r\nfile:///D:/\r\nfile://server/share/c++.txt";
        let copied = [(FILES, windows)];
        assert_eq!(
            paths(&[&copied]).formats,
            lines(&[r"C:\a b\é#.txt", r"D:\", r"\\server\share\c++.txt"])
        );
        assert_eq!(
            names(&[&copied]).formats,
            lines(&["é#.txt", "D:", "c++.txt"])
        );
        let mac = "# list\r\nfile:///Users/ann/a%5Cb.txt\r\n\r\nfile:///Users/ann/My%20Docs/\r\n\
                   file://localhost/x\r\nfile:///";
        let copied = [(FILES, mac), (TEXT, "a")];
        assert_eq!(
            paths(&[&copied]).formats,
            lines(&[r"/Users/ann/a\b.txt", "/Users/ann/My Docs", "/x", "/"])
        );
        assert_eq!(
            names(&[&copied]).formats,
            lines(&[r"a\b.txt", "My Docs", "x", "/"])
        );
    }

    #[test]
    fn addresses_that_give_no_path_are_left_out_and_counted() {
        let list = "https://example.org/a\nfile:///Users/a%FF\nfile:///Users/a%0Arm%20b\n\
                    file:///C:/100%\nfile:///Users/ok\nfile:///.file/id=6571367.8623";
        let copied = [(FILES, list)];
        for combined in [paths(&[&copied]), names(&[&copied])] {
            assert_eq!(combined.left_out, 5);
        }
        assert_eq!(paths(&[&copied]).formats, lines(&["/Users/ok"]));
        let none = paths(&[&[(TEXT, "/Users/ann")]]);
        assert!(none.formats.is_empty());
        assert_eq!(none.left_out, 1);
    }

    #[test]
    fn several_clips_of_files_keep_their_count() {
        let clips: [&[_]; 3] = [
            &[(FILES, "file:///Users/a\nfile:///.file/id=1.2")],
            &[(TEXT, "a")],
            &[(FILES, "https://example.org/\r\nfile:///Users/b/c")],
        ];
        assert_eq!(paths(&clips).formats, lines(&["/Users/a", "/Users/b/c"]));
        assert_eq!(names(&clips).formats, lines(&["a", "c"]));
        assert_eq!(paths(&clips).left_out, 3);
    }

    #[test]
    fn a_template_asks_first_and_is_then_filled() {
        let copied = clip(&[
            (
                TEXT,
                "{=ask:Name}, {=date}{=cursor}: {=clipboard} {=ask:Day} {=ask:Name}",
            ),
            (HTML, "<b>{=ask:Name}</b>"),
        ]);
        assert_eq!(questions(&copied), ["Name", "Day"]);
        let answers = ["Ann".to_string(), "Monday".to_string()];
        let values = Values {
            answers: &answers,
            ..NOW
        };
        let filled = fill(copied, &values).unwrap();
        let text = "Ann, 2026-12-26: copied Monday Ann";
        assert_eq!(filled.formats, clip(&[(TEXT, text)]));
        assert_eq!(filled.left, ": copied Monday Ann".len());
        assert!(!filled.cursor_stays);
        let image = clip(&[(PNG, "picture")]);
        assert!(questions(&image).is_empty());
        assert_eq!(fill(image.clone(), &NOW).unwrap().formats, image);
    }

    #[test]
    fn a_cursor_far_from_the_end_stays_there() {
        for (after, left, cursor_stays) in [(500, 500, false), (501, 0, true)] {
            let text = format!("{{=cursor}}{}", "é".repeat(after));
            let filled = fill(clip(&[(TEXT, &text)]), &NOW).unwrap();
            assert_eq!((filled.left, filled.cursor_stays), (left, cursor_stays));
        }
    }

    #[test]
    fn a_cursor_is_not_moved_through_right_to_left_text() {
        for (text, left, cursor_stays) in [
            ("{=cursor} שלום", 0, true),
            ("{=cursor} سلام", 0, true),
            ("{=cursor} \u{FEB3}", 0, true),
            ("{=cursor} \u{1E900}", 0, true),
            // The line runs from right to left, also after its last Hebrew letter.
            ("שלום {=cursor}ab", 0, true),
            ("שלום", 0, false),
            ("{=cursor}привет ไทย 日本", 13, false),
        ] {
            let filled = fill(clip(&[(TEXT, text)]), &NOW).unwrap();
            assert_eq!(
                (filled.left, filled.cursor_stays),
                (left, cursor_stays),
                "{text}"
            );
        }
    }

    #[test]
    fn a_template_that_grows_too_large_is_not_pasted() {
        let clipboard = "c".repeat(MAX_FILLED);
        let values = Values {
            clipboard: &clipboard,
            ..NOW
        };
        assert!(fill(clip(&[(TEXT, "{=clipboard}.")]), &values).is_err());
    }

    #[test]
    fn typing_asks_for_long_text_and_for_line_breaks() {
        let ms = Duration::from_millis;
        let question = |text: &str| typing_question(&clip(&[(TEXT, text)]), ms(10));
        let asks = |long, enters| Some(TypingQuestion { long, enters });
        assert_eq!(question(&"é".repeat(3000)), None);
        assert_eq!(question("a\tb"), None);
        assert_eq!(question(&"é".repeat(3001)), asks(Some(ms(30_010)), 0));
        assert_eq!(question("secret\n"), asks(None, 1));
        assert_eq!(question("a\r\nb\rc\n\r\n"), asks(None, 4));
        let both = "a".repeat(3000) + "\r\n";
        assert_eq!(question(&both), asks(Some(ms(30_100)), 1));
        // It goes by the time and not by the length.
        let slowly = |text: &str| typing_question(&clip(&[(TEXT, text)]), ms(1000));
        assert_eq!(slowly(&"a".repeat(30)), None);
        assert_eq!(slowly(&"a".repeat(31)), asks(Some(ms(31_000)), 0));
    }
}

/// A paste on a desktop that is only pretended.
#[cfg(test)]
mod desktop_tests {
    use super::*;
    use crate::settings::AppKeystrokes;
    use hoardling_core::{Added, Store};
    use std::cell::{Cell, RefCell};

    const NOTEPAD: &str = "notepad.exe";
    const LONG_WAIT: Duration = Duration::from_millis(250);
    // The remembered window, and a second one of the same program.
    const WINDOW: u32 = 1;
    const SECOND: u32 = 2;

    #[derive(Debug, Clone, PartialEq)]
    enum Did {
        LetGo(Duration),
        Write,
        Check,
        Front,
        Wait(Duration),
        Keep(Duration),
        Press(Vec<Keystroke>),
    }

    type Event = Box<dyn Fn(&World)>;

    /// Its program takes a paste from the clipboard only once some time has gone by.
    #[derive(Default)]
    struct World {
        app: RefCell<App>,
        target: Cell<Option<u32>>,
        /// Empty while a window of Hoardling is in front.
        front: Cell<Option<u32>>,
        blocked: Cell<Option<Blocked>>,
        clipboard: RefCell<Vec<Format>>,
        /// Goes up with every change of the clipboard.
        number: Cell<u32>,
        own_number: Cell<Option<u32>>,
        refuses_writes: Cell<Option<fn() -> Error>>,
        /// Another program copies right after each write.
        is_overwritten: Cell<bool>,
        refuses_keys: RefCell<Option<Error>>,
        did: RefCell<Vec<Did>>,
        is_taking: Cell<bool>,
        pasted: RefCell<Vec<Vec<Format>>>,
        /// What happens during the coming waits and with each typed character, one after another.
        meanwhile: RefCell<VecDeque<Event>>,
        /// The person holds a modifier key.
        is_held: Cell<bool>,
        /// Keys were sent meanwhile, which lets go of the modifier for the system.
        next_tap_is_a_letter: Cell<bool>,
        typed: RefCell<Vec<(String, Duration)>>,
        refuses_typing: Cell<bool>,
        /// The typing has to end.
        is_stopped: Cell<bool>,
    }

    impl System for World {
        type Window = u32;

        fn target(&self) -> Option<u32> {
            self.target.get()
        }

        fn write_clipboard(&self, formats: &[Format]) -> Result<(), Error> {
            self.did(Did::Write);
            if let Some(error) = self.refuses_writes.get() {
                return Err(error());
            }
            self.copy(formats.to_vec());
            self.own_number.set(Some(self.number.get()));
            if self.is_overwritten.get() {
                self.copy(text("other"));
            }
            Ok(())
        }

        fn holds_own_copy(&self) -> bool {
            self.did(Did::Check);
            self.own_number.get() == Some(self.number.get())
        }

        fn bring_forward(&self, window: &u32) -> Result<(), Blocked> {
            self.did(Did::Front);
            self.find(None)?;
            self.front.set(Some(*window));
            Ok(())
        }

        fn paste_if_in_front(&self, window: &u32, keys: &[Keystroke]) -> Result<Pasted, Error> {
            if let Some(error) = self.refuses_keys.take() {
                return Err(error);
            }
            if let Err(blocked) = self.find(Some(*window)) {
                return Ok(Pasted::OnlyCopied(blocked));
            }
            if self.is_held.get() {
                self.next_tap_is_a_letter.set(true);
            }
            self.did(Did::Press(keys.to_vec()));
            self.is_taking.set(true);
            Ok(Pasted::Sent)
        }

        fn type_text(&self, window: &u32, text: &str, delay: Duration) -> Result<Typed, Error> {
            if self.refuses_typing.get() {
                return Err(Error::Os("let go".into()));
            }
            self.find(Some(*window)).map_err(Error::Blocked)?;
            let goes_on = |_: &char| !self.is_stopped.get();
            let typed: String = text
                .chars()
                .take_while(goes_on)
                .inspect(|_| self.time_goes_by())
                .collect();
            let result = Typed {
                typed: typed.chars().count(),
                finished: typed == text,
            };
            self.typed.borrow_mut().push((typed, delay));
            Ok(result)
        }

        fn wait_for_modifiers_up(&self, limit: Duration) -> bool {
            self.did(Did::LetGo(limit));
            if self.is_held.get() {
                self.time_goes_by();
            }
            !self.is_held.get()
        }

        fn pause(&self, time: Duration) {
            self.did(Did::Wait(time));
            self.stays(time);
            self.time_goes_by();
        }

        fn keep_clip(&self, time: Duration) {
            self.did(Did::Keep(time));
            self.stays(time);
        }
    }

    impl World {
        fn new() -> World {
            World {
                app: RefCell::new(app(NOTEPAD, r"C:\Windows\notepad.exe")),
                target: Cell::new(Some(WINDOW)),
                ..Default::default()
            }
        }

        fn did(&self, did: Did) {
            self.did.borrow_mut().push(did);
        }

        /// The clip is still there after this time.
        fn stays(&self, time: Duration) {
            if time >= TAKING && self.is_taking.replace(false) {
                self.pasted
                    .borrow_mut()
                    .push(self.clipboard.borrow().clone());
            }
        }

        fn time_goes_by(&self) {
            let event = self.meanwhile.borrow_mut().pop_front();
            if let Some(event) = event {
                event(self);
            }
        }

        fn find(&self, in_front: Option<u32>) -> Result<(), Blocked> {
            if let Some(blocked) = self.blocked.get() {
                return Err(blocked);
            }
            if in_front.is_some() && self.front.get() != in_front {
                return Err(Blocked::NotInFront);
            }
            Ok(())
        }

        /// Any program puts this on the clipboard. Without formats it empties it.
        fn copy(&self, formats: Vec<Format>) {
            self.clipboard.replace(formats);
            self.number.set(self.number.get() + 1);
        }

        /// The person presses a hotkey in this window.
        fn remember(&self, window: u32) {
            self.target.set(Some(window));
            self.front.set(Some(window));
        }

        fn command(&self, settings: &Settings) -> Target<u32> {
            let target = self.target.get();
            let was_in_front = target.is_some() && self.front.get() == target;
            Target::new(target, was_in_front, &self.app.borrow(), settings, true)
        }

        fn paste_clip(&self, clip: &[Format], settings: &Settings) -> Outcome {
            paste(clip, Then::default(), &self.command(settings), self)
        }

        fn then_during_waits(&self, events: Vec<Event>) {
            self.meanwhile.replace(events.into());
        }

        fn pressed(&self) -> Vec<Vec<Keystroke>> {
            let did = self.did.borrow();
            let pressed = did.iter().filter_map(|did| match did {
                Did::Press(keys) => Some(keys.clone()),
                _ => None,
            });
            pressed.collect()
        }

        fn fronts(&self) -> usize {
            let did = self.did.borrow();
            did.iter().filter(|did| **did == Did::Front).count()
        }
    }

    fn app(program: &str, path: &str) -> App {
        App {
            program: Some(program.into()),
            path: Some(path.into()),
        }
    }

    fn text(text: impl Into<Vec<u8>>) -> Vec<Format> {
        vec![format(TEXT, text)]
    }

    fn add(store: &mut Store, formats: Vec<Format>) -> ClipId {
        let capture = Capture {
            formats,
            source_app: None,
            at: 0,
            origin: Origin::default(),
        };
        match store.add(&capture).unwrap() {
            Added::New(id) | Added::Moved(id) | Added::Restored(id) => id,
            Added::TooLarge => panic!("too large"),
        }
    }

    fn keys(texts: &[&str]) -> Vec<Keystroke> {
        texts.iter().map(|t| Keystroke::parse(t).unwrap()).collect()
    }

    fn with_keys(app: &str, paste: &[&str]) -> Settings {
        Settings {
            app_keystrokes: vec![AppKeystrokes {
                app: app.into(),
                paste: paste.iter().map(|t| t.to_string()).collect(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn slow() -> Settings {
        Settings {
            paste_delay: 250,
            ..Default::default()
        }
    }

    /// What can happen to the clipboard while a paste waits.
    fn other_copies() -> Vec<Event> {
        vec![
            Box::new(|world| world.copy(text("other"))),
            // The marker keeps it out of every history.
            Box::new(|world| {
                let marker = "win:ExcludeClipboardContentFromMonitorProcessing";
                world.copy(vec![format(TEXT, "secret"), format(marker, "")]);
            }),
            Box::new(|world| world.copy(Vec::new())),
            // The same bytes again, as from a program that copies every format it finds.
            Box::new(|world| world.copy(text("a"))),
        ]
    }

    // It compares what is handed to the write. What a system makes of it is not seen here.
    #[test]
    fn stored_bytes_are_pasted_bytes() {
        let mut store = Store::in_memory().unwrap();
        let world = World::new();
        let clips = [
            text(" a\r\n\tb\u{a0}e\u{301}\u{1b}[31m\n\n"),
            vec![format(TEXT, b"\xFF\xFE bad"), format(HTML, b"<b>\xFF")],
            vec![
                format("image/png", [0, 159, 146, 150]),
                format("win:X", [0]),
            ],
            vec![format(FILES, b"file:///C:/a%20b\r\n# c")],
        ];
        for clip in &clips {
            let id = add(&mut store, clip.clone());
            let stored = store.formats(id).unwrap();
            assert!(matches!(
                world.paste_clip(&stored, &Settings::default()),
                Outcome::Pasted
            ));
        }
        assert_eq!(*world.pasted.borrow(), clips);
    }

    #[test]
    fn delay_is_used() {
        let world = World::new();
        assert!(matches!(
            world.paste_clip(&text("a"), &slow()),
            Outcome::Pasted
        ));
        assert_eq!(
            *world.did.borrow(),
            [
                Did::Write,
                Did::Check,
                Did::Front,
                Did::Wait(LONG_WAIT),
                Did::Check,
                Did::Press(keys(&[USUAL_KEYS])),
                Did::Keep(LONG_WAIT),
            ]
        );
    }

    fn pressed_in(app: &App, settings: &Settings) -> Vec<Keystroke> {
        let world = World::new();
        world.app.replace(app.clone());
        world.paste_clip(&text("a"), settings);
        world.pressed().concat()
    }

    #[test]
    fn terminal_gets_its_own_keystroke() {
        let usual = &[USUAL_KEYS][..];
        let notepad = app(NOTEPAD, r"C:\Windows\notepad.exe");
        let putty = app("PuTTY.exe", r"C:\Program Files\PuTTY\PuTTY.exe");
        for (app, settings, expected) in [
            (&notepad, Settings::default(), usual),
            (&putty, Settings::default(), &["Shift+Insert"]),
            (
                &putty,
                with_keys("putty.exe", &["Ctrl+B", "]"]),
                &["Ctrl+B", "]"],
            ),
            (&notepad, with_keys("putty.exe", &["F5"]), usual),
            // An empty list stands for keys that were never set.
            (&putty, with_keys("putty.exe", &[]), &["Shift+Insert"]),
            (&notepad, with_keys(NOTEPAD, &[]), usual),
        ] {
            assert_eq!(pressed_in(app, &settings), keys(expected));
        }
    }

    // As in every other list of apps.
    #[test]
    fn an_app_can_be_written_in_several_ways() {
        let putty = app("PuTTY.exe", r"C:\Program Files\PuTTY\PuTTY.exe");
        let notes = app("Notizen é", "com.example.notes");
        let only_identifier = App {
            path: Some("com.example.notes".into()),
            ..Default::default()
        };
        let mut entries = vec![
            (&putty, " putty "),
            (&putty, "*"),
            (&notes, "notizen e\u{301}"),
            (&notes, "com.example.notes"),
            (&notes, "com.example.*"),
            (&only_identifier, "com.example.notes"),
        ];
        // An app has no path there.
        if cfg!(not(target_os = "macos")) {
            entries.extend([
                (&putty, r"C:\Program Files\PuTTY\putty.exe"),
                (&putty, "\"C:/Program Files/PuTTY\""),
            ]);
        }
        for (app, entry) in entries {
            let pressed = pressed_in(app, &with_keys(entry, &["F5"]));
            assert_eq!(pressed, keys(&["F5"]), "{entry}");
        }
        for (app, entry) in [
            (&putty, r"D:\putty.exe"),
            (&putty, " "),
            (&notes, "com.example.mail"),
            (&App::default(), " "),
            (&App::default(), "*"),
        ] {
            let pressed = pressed_in(app, &with_keys(entry, &["F5"]));
            assert!(!pressed.is_empty() && pressed != keys(&["F5"]), "{entry}");
        }
    }

    #[test]
    fn an_administrator_window_gets_no_keys_from_the_settings() {
        for (program, expected) in [("putty.exe", "Shift+Insert"), (NOTEPAD, USUAL_KEYS)] {
            let world = World::new();
            let settings = with_keys(program, &["F5"]);
            for (own_keys, expected) in [(true, "F5"), (false, expected)] {
                let app = app(program, r"C:\app.exe");
                let target = Target::new(Some(WINDOW), false, &app, &settings, own_keys);
                paste(&text("a"), Then::default(), &target, &world);
                assert_eq!(world.pressed().pop(), Some(keys(&[expected])));
            }
        }
    }

    #[test]
    fn a_keystroke_that_cannot_be_read_only_copies() {
        let world = World::new();
        let outcome = world.paste_clip(&text("a"), &with_keys(NOTEPAD, &["Ctrl+Foo"]));
        let Outcome::OnlyCopied(Why::Keys(error)) = outcome else {
            panic!("{outcome:?}");
        };
        assert!(error.to_string().contains("Foo"));
        assert_eq!(*world.clipboard.borrow(), text("a"));
        assert!(world.pressed().is_empty());
    }

    #[test]
    fn a_target_that_is_gone_only_copies_and_says_so() {
        let never = World::new();
        never.target.set(None);
        let first = never.paste_clip(&text("a"), &slow());

        // The hotkey found no window, and the one that is remembered is from long ago.
        let old = World::new();
        let target = Target::new(None, true, &App::default(), &slow(), true);
        let second = paste(&text("a"), Then::default(), &target, &old);

        let closed = World::new();
        closed.then_during_waits(vec![Box::new(|world| {
            world.blocked.set(Some(Blocked::NoTarget));
        })]);
        let third = closed.paste_clip(&text("a"), &slow());

        for (outcome, world, fronts) in [(first, never, 0), (second, old, 0), (third, closed, 1)] {
            assert!(
                matches!(
                    outcome,
                    Outcome::OnlyCopied(Why::Blocked(Blocked::NoTarget))
                ),
                "{outcome:?}"
            );
            assert_eq!(*world.clipboard.borrow(), text("a"));
            assert_eq!(world.fronts(), fronts);
            assert!(world.pressed().is_empty());
        }
    }

    #[test]
    fn another_window_of_the_same_program_gets_nothing() {
        // The program may also have no name.
        for app in [app(NOTEPAD, "notepad.exe"), App::default()] {
            let before = World::new();
            before.app.replace(app.clone());
            let target = before.command(&slow());
            before.remember(SECOND);
            let first = paste(&text("a"), Then::default(), &target, &before);
            assert_eq!(before.fronts(), 0);

            let during = World::new();
            during.app.replace(app);
            during.then_during_waits(vec![Box::new(|world| world.remember(SECOND))]);
            let second = during.paste_clip(&text("a"), &slow());

            for (outcome, world) in [(first, before), (second, during)] {
                assert!(
                    matches!(outcome, Outcome::OnlyCopied(Why::TargetChanged)),
                    "{outcome:?}"
                );
                assert_eq!(*world.clipboard.borrow(), text("a"));
                assert!(world.pressed().is_empty());
            }
        }
    }

    #[test]
    fn a_lost_front_is_not_taken_back() {
        let world = World::new();
        world.then_during_waits(vec![Box::new(|world| world.front.set(Some(SECOND)))]);
        let outcome = world.paste_clip(&text("a"), &slow());
        assert!(
            matches!(
                outcome,
                Outcome::OnlyCopied(Why::Blocked(Blocked::NotInFront))
            ),
            "{outcome:?}"
        );
        assert_eq!(world.front.get(), Some(SECOND));
        assert!(world.pressed().is_empty());
    }

    #[test]
    fn what_another_program_copied_is_never_pasted() {
        for event in other_copies() {
            let world = World::new();
            world.then_during_waits(vec![event]);
            let outcome = world.paste_clip(&text("a"), &slow());
            assert!(matches!(outcome, Outcome::Replaced), "{outcome:?}");
            assert!(world.pressed().is_empty());
        }
        // The answer must not say that the clip is on the clipboard.
        let world = World::new();
        world.then_during_waits(vec![Box::new(|world| {
            world.copy(text("other"));
            world.remember(SECOND);
        })]);
        let outcome = world.paste_clip(&text("a"), &slow());
        assert!(matches!(outcome, Outcome::Replaced), "{outcome:?}");
    }

    #[test]
    fn a_write_is_confirmed_before_the_paste() {
        let world = World::new();
        world.is_overwritten.set(true);
        let outcome = world.paste_clip(&text("a"), &Settings::default());
        assert!(matches!(outcome, Outcome::Replaced));
        assert_eq!(world.fronts(), 0);
        assert!(world.pressed().is_empty());
    }

    #[test]
    fn without_a_write_nothing_is_pasted() {
        let world = World::new();
        world.refuses_writes.set(Some(|| Error::Busy));
        let outcome = world.paste_clip(&text("a"), &Settings::default());
        assert!(matches!(outcome, Outcome::NotCopied(Error::Busy)));
        assert_eq!(*world.did.borrow(), [Did::Write]);
        let world = World::new();
        let outcome = world.paste_clip(&[], &Settings::default());
        assert!(matches!(outcome, Outcome::Nothing));
        assert!(world.did.borrow().is_empty());
    }

    #[test]
    fn arrows_or_enter_follow_once_the_clip_was_taken() {
        // Both together would press Enter in the middle of the text.
        for (left, enter, expected) in [
            (2, false, &["Left", "Left"][..]),
            (0, true, &["Enter"]),
            (2, true, &["Enter"]),
        ] {
            let world = World::new();
            let target = world.command(&Settings::default());
            let outcome = paste(&text("a"), Then { left, enter }, &target, &world);
            assert!(matches!(outcome, Outcome::Pasted));
            let did = world.did.borrow();
            assert_eq!(
                did[did.len() - 4..],
                [
                    Did::Press(keys(&[USUAL_KEYS])),
                    Did::Wait(TAKING),
                    Did::Check,
                    Did::Press(keys(expected)),
                ]
            );
        }
    }

    fn paste_and_enter(world: &World) -> Outcome {
        let then = Then {
            left: 0,
            enter: true,
        };
        paste(&text("a"), then, &world.command(&slow()), world)
    }

    #[test]
    fn enter_is_never_pressed_without_the_paste() {
        let world = World::new();
        world.blocked.set(Some(Blocked::NeedsPermission));
        let outcome = paste_and_enter(&world);
        assert!(matches!(
            outcome,
            Outcome::OnlyCopied(Why::Blocked(Blocked::NeedsPermission))
        ));
        assert!(world.pressed().is_empty());

        // The program may have taken the other copy.
        for event in other_copies() {
            let world = World::new();
            world.then_during_waits(vec![Box::new(|_| ()), event]);
            let outcome = paste_and_enter(&world);
            assert!(
                matches!(outcome, Outcome::Unfinished(Why::Replaced)),
                "{outcome:?}"
            );
            assert_eq!(world.pressed(), [keys(&[USUAL_KEYS])]);
        }
    }

    #[test]
    fn enter_goes_to_the_window_of_the_paste_only() {
        let after_the_paste = |event: Event| {
            let world = World::new();
            world.then_during_waits(vec![Box::new(|_| ()), event]);
            let outcome = paste_and_enter(&world);
            assert_eq!(world.pressed(), [keys(&[USUAL_KEYS])]);
            assert_eq!(world.fronts(), 1);
            outcome
        };
        assert!(matches!(
            after_the_paste(Box::new(|world| world.remember(SECOND))),
            Outcome::Unfinished(Why::TargetChanged)
        ));
        assert!(matches!(
            after_the_paste(Box::new(|world| world.front.set(None))),
            Outcome::Unfinished(Why::Blocked(Blocked::NotInFront))
        ));
        assert!(matches!(
            after_the_paste(Box::new(|world| {
                world.blocked.set(Some(Blocked::NoTarget));
            })),
            Outcome::Unfinished(Why::Blocked(Blocked::NoTarget))
        ));
    }

    #[test]
    fn a_filled_template_is_pasted_and_the_cursor_goes_back() {
        let template = vec![
            format(TEXT, b"<{=clipboard}{=cursor}>"),
            format(HTML, b"<b>{=clipboard}</b>"),
        ];
        let values = Values {
            now: 0,
            offset_minutes: 0,
            clipboard: "copied",
            answers: &[],
        };
        let filled = fill(template, &values).unwrap();
        let world = World::new();
        let then = Then {
            left: filled.left,
            enter: false,
        };
        let target = world.command(&Settings::default());
        let outcome = paste(&filled.formats, then, &target, &world);
        assert!(matches!(outcome, Outcome::Pasted));
        assert_eq!(*world.pasted.borrow(), [text("<copied>")]);
        assert_eq!(world.pressed()[1], keys(&["Left"]));
    }

    struct Line {
        world: World,
        store: Store,
        clips: Vec<Vec<Format>>,
        ids: Vec<ClipId>,
        queue: Queue,
        ended: Arc<AtomicBool>,
    }

    impl Line {
        fn new() -> Line {
            let mut store = Store::in_memory().unwrap();
            let clips = vec![
                vec![format(TEXT, b"one"), format(HTML, b"<b>one</b>")],
                vec![format("image/png", b"picture")],
                text("https://example.org/"),
                vec![format(FILES, b"file:///Users/ann/a.txt")],
            ];
            let ids: Vec<_> = clips.iter().map(|c| add(&mut store, c.clone())).collect();
            let ended = Arc::new(AtomicBool::new(false));
            let world = World::new();
            world.front.set(Some(WINDOW));
            Line {
                world,
                store,
                clips,
                queue: Queue::new(ids.clone(), ended.clone()),
                ids,
                ended,
            }
        }

        fn press(&mut self) -> Option<Turn> {
            self.press_for(&self.world.command(&slow()))
        }

        fn press_for(&mut self, target: &Target<u32>) -> Option<Turn> {
            let read = |id| self.store.formats(id);
            self.queue.next(read, target, &self.world).unwrap()
        }

        /// The person presses Esc.
        fn end(&self) -> Event {
            let ended = self.ended.clone();
            Box::new(move |_| ended.store(true, Ordering::Relaxed))
        }
    }

    fn progress(total: usize, pasted: usize, deleted: usize, left: usize) -> Progress {
        Progress {
            total,
            pasted,
            deleted,
            left,
        }
    }

    // The program takes each clip late, so this also shows that each clip is kept for it.
    #[test]
    fn queue_pastes_in_order_and_own_format() {
        let mut line = Line::new();
        for pasted in 1..=4 {
            let turn = line.press().unwrap();
            assert!(matches!(turn.outcome, Outcome::Pasted));
            assert_eq!(turn.progress, progress(4, pasted, 0, 4 - pasted));
        }
        assert_eq!(*line.world.pasted.borrow(), line.clips);
        assert!(line.press().is_none());
    }

    #[test]
    fn short_queue_says_how_many() {
        let mut line = Line::new();
        line.store.delete(&line.ids[..2]).unwrap();
        let turn = line.press().unwrap();
        assert!(matches!(turn.outcome, Outcome::Pasted));
        assert_eq!(turn.skipped, 2);
        assert_eq!(turn.progress, progress(4, 1, 2, 1));
        line.store.delete(&line.ids[3..]).unwrap();
        let turn = line.press().unwrap();
        assert!(matches!(turn.outcome, Outcome::Nothing));
        assert_eq!(turn.skipped, 1);
        assert_eq!(turn.progress, progress(4, 1, 3, 0));
        assert_eq!(*line.world.pasted.borrow(), line.clips[2..3]);
        assert!(line.press().is_none());
    }

    #[test]
    fn queue_survives_new_copies() {
        let mut line = Line::new();
        for n in 0..4 {
            add(&mut line.store, text(format!("new {n}")));
            // Copied again, so that it moves to the top of the history.
            add(&mut line.store, line.clips[3].clone());
            line.world.copy(text("new"));
            line.press().unwrap();
        }
        assert_eq!(*line.world.pasted.borrow(), line.clips);
    }

    #[test]
    fn a_second_tap_on_the_queue_key_stays_a_hotkey() {
        let holds = |is_held| -> Event { Box::new(move |world| world.is_held.set(is_held)) };
        for (is_held, events, is_pasted) in [
            (true, vec![holds(false)], true),
            // Held again during the delay.
            (true, vec![holds(false), holds(true), holds(false)], true),
            (false, vec![holds(true), holds(false)], true),
            (false, vec![holds(true)], false),
        ] {
            let mut line = Line::new();
            line.world.is_held.set(is_held);
            line.world.then_during_waits(events);
            let turn = line.press().unwrap();
            let is_right = match turn.outcome {
                Outcome::Pasted => is_pasted,
                Outcome::OnlyCopied(Why::KeysHeld) => !is_pasted,
                _ => false,
            };
            assert!(is_right, "{:?}", turn.outcome);
            assert!(!line.world.next_tap_is_a_letter.get());
            let pasted = usize::from(is_pasted);
            assert_eq!(turn.progress, progress(4, pasted, 0, 4 - pasted));
            assert_eq!(*line.world.clipboard.borrow(), line.clips[0]);
        }
    }

    #[test]
    fn the_queue_key_does_not_take_the_front_back() {
        let mut line = Line::new();
        line.press().unwrap();
        assert_eq!(
            *line.world.did.borrow(),
            [
                Did::LetGo(MODIFIERS_HELD),
                Did::Write,
                Did::Check,
                Did::Wait(LONG_WAIT),
                Did::LetGo(MODIFIERS_HELD),
                Did::Check,
                Did::Press(keys(&[USUAL_KEYS])),
                Did::Keep(LONG_WAIT),
            ]
        );
        // The person goes to another window while letting go of the hotkey, or during the delay.
        for is_held in [true, false] {
            let mut line = Line::new();
            line.world.is_held.set(is_held);
            line.world.then_during_waits(vec![Box::new(|world| {
                world.is_held.set(false);
                world.front.set(Some(SECOND));
            })]);
            // The second press was already in line.
            for target in [(); 2].map(|()| line.world.command(&slow())) {
                let turn = line.press_for(&target).unwrap();
                assert!(
                    matches!(
                        turn.outcome,
                        Outcome::OnlyCopied(Why::Blocked(Blocked::NotInFront))
                    ),
                    "{:?}",
                    turn.outcome
                );
                assert_eq!(turn.progress, progress(4, 0, 0, 4));
            }
            assert_eq!(line.world.front.get(), Some(SECOND));
            assert!(line.world.pressed().is_empty());
        }
        // Hoardling's own window was in front at the command.
        let mut line = Line::new();
        line.world.front.set(None);
        assert!(matches!(line.press().unwrap().outcome, Outcome::Pasted));
        assert_eq!(line.world.fronts(), 1);
    }

    #[test]
    fn a_hotkey_that_is_held_only_copies() {
        let mut line = Line::new();
        line.world.is_held.set(true);
        let turn = line.press().unwrap();
        assert!(matches!(turn.outcome, Outcome::OnlyCopied(Why::KeysHeld)));
        assert_eq!(turn.progress, progress(4, 0, 0, 4));
        assert_eq!(*line.world.clipboard.borrow(), line.clips[0]);
        assert!(line.world.pressed().is_empty());
        line.world.is_held.set(false);
        line.press().unwrap();
        assert_eq!(*line.world.pasted.borrow(), line.clips[..1]);
    }

    #[test]
    fn an_ended_queue_pastes_nothing_more() {
        let mut line = Line::new();
        line.press().unwrap();
        line.ended.store(true, Ordering::Relaxed);
        assert!(line.press().is_none());
        assert_eq!(line.world.pressed().len(), 1);

        let mut line = Line::new();
        line.world.is_held.set(true);
        line.world.then_during_waits(vec![line.end()]);
        assert!(line.press().is_none());
        assert_eq!(*line.world.did.borrow(), [Did::LetGo(MODIFIERS_HELD)]);

        let mut line = Line::new();
        line.world.then_during_waits(vec![line.end()]);
        let turn = line.press().unwrap();
        assert!(matches!(turn.outcome, Outcome::OnlyCopied(Why::Ended)));
        assert_eq!(turn.progress, progress(4, 0, 0, 4));
        assert!(line.world.pressed().is_empty());
        assert!(line.press().is_none());
    }

    #[test]
    fn a_clip_that_was_not_pasted_has_its_turn_again() {
        let mut line = Line::new();
        let again = |line: &mut Line, is_right: fn(&Outcome) -> bool| {
            let turn = line.press().unwrap();
            assert!(is_right(&turn.outcome), "{:?}", turn.outcome);
            assert_eq!(turn.progress, progress(4, 0, 0, 4));
        };
        line.world.refuses_writes.set(Some(|| Error::Busy));
        again(&mut line, |o| matches!(o, Outcome::NotCopied(Error::Busy)));
        line.world.refuses_writes.set(None);

        line.world
            .then_during_waits(vec![Box::new(|world| world.copy(text("other")))]);
        again(&mut line, |o| matches!(o, Outcome::Replaced));

        // The next press comes from another window while this one still waits.
        line.world
            .then_during_waits(vec![Box::new(|world| world.remember(SECOND))]);
        again(&mut line, |o| {
            matches!(o, Outcome::OnlyCopied(Why::TargetChanged))
        });

        line.world
            .then_during_waits(vec![Box::new(|world| world.front.set(None))]);
        again(&mut line, |o| {
            matches!(o, Outcome::OnlyCopied(Why::Blocked(Blocked::NotInFront)))
        });

        line.world.blocked.set(Some(Blocked::NoTarget));
        again(&mut line, |o| {
            matches!(o, Outcome::OnlyCopied(Why::Blocked(Blocked::NoTarget)))
        });
        line.world.blocked.set(None);

        let partly = Error::Os("3 of 4".into());
        line.world.refuses_keys.replace(Some(partly));
        again(&mut line, |o| {
            matches!(o, Outcome::OnlyCopied(Why::Partly(_)))
        });

        for _ in 0..4 {
            line.press().unwrap();
        }
        assert_eq!(*line.world.pasted.borrow(), line.clips);
    }

    // On the clipboard it can be pasted by hand, so the next press goes on.
    #[test]
    fn a_clip_that_would_fail_again_makes_room_for_the_next() {
        let mut line = Line::new();
        for (left, blocked) in [(3, Blocked::NeedsPermission), (2, Blocked::ElevatedTarget)] {
            line.world.blocked.set(Some(blocked));
            let turn = line.press().unwrap();
            assert!(matches!(turn.outcome, Outcome::OnlyCopied(_)));
            assert_eq!(turn.progress, progress(4, 0, 0, left));
            assert_eq!(*line.world.clipboard.borrow(), line.clips[3 - left]);
        }
        line.world.blocked.set(None);
        let no_key = Error::Keys("no such key".into());
        line.world.refuses_keys.replace(Some(no_key));
        assert_eq!(line.press().unwrap().progress, progress(4, 0, 0, 1));
        let no_format = || Error::Os("nothing to put on the clipboard".into());
        line.world.refuses_writes.set(Some(no_format));
        assert_eq!(line.press().unwrap().progress, progress(4, 0, 0, 0));
    }

    #[test]
    fn an_unreadable_history_keeps_the_queue() {
        let mut line = Line::new();
        let target = line.world.command(&Settings::default());
        let failed = line.queue.next(|_| Err("broken"), &target, &line.world);
        assert_eq!(failed.err(), Some("broken"));
        assert_eq!(line.press().unwrap().progress, progress(4, 1, 0, 3));
    }

    fn type_clip(world: &World, clip: &[Format], agreed: bool) -> Typing {
        let target = world.command(&slow());
        type_out(clip, agreed, &target, world)
    }

    #[test]
    fn typing_asks_before_it_touches_anything() {
        let long = Duration::from_millis(30_010);
        for (text, question) in [
            (text("é".repeat(3001)), (Some(long), 0)),
            (text("secret\n"), (None, 1)),
        ] {
            let world = World::new();
            let (long, enters) = question;
            let typing = type_clip(&world, &text, false);
            assert!(
                matches!(typing, Typing::Ask(q) if q == TypingQuestion { long, enters }),
                "{typing:?}"
            );
            assert!(world.did.borrow().is_empty());
            assert!(matches!(type_clip(&world, &text, true), Typing::Done));
            let delay = Duration::from_millis(10);
            let typed = String::from_utf8(text[0].data.clone()).unwrap();
            assert_eq!(*world.typed.borrow(), [(typed, delay)]);
        }
    }

    // The clipboard is left alone.
    #[test]
    fn typing_waits_for_a_slow_window_too() {
        for (front, expected) in [
            (None, &[Did::Front, Did::Wait(LONG_WAIT)][..]),
            (Some(WINDOW), &[Did::Wait(LONG_WAIT)]),
        ] {
            let world = World::new();
            world.front.set(front);
            assert!(matches!(type_clip(&world, &text("a"), false), Typing::Done));
            assert_eq!(*world.did.borrow(), expected);
        }
    }

    #[test]
    fn stopped_typing_says_how_far_it_got() {
        for (waits, expected) in [(0, 0), (3, 3)] {
            let world = World::new();
            let mut events: Vec<Event> = Vec::new();
            events.resize_with(waits, || Box::new(|_| ()));
            events.push(Box::new(|world| world.is_stopped.set(true)));
            world.then_during_waits(events);
            let target = world.command(&slow());
            let typing = type_out(&text("a\r\nbé"), true, &target, &world);
            assert!(
                matches!(typing, Typing::Stopped { typed, total: 5 } if typed == expected),
                "{typing:?}"
            );
        }
    }

    #[test]
    fn refused_typing_gives_the_reason() {
        let world = World::new();
        world.refuses_typing.set(true);
        let Typing::Refused(error) = type_clip(&world, &text("a"), false) else {
            panic!("not refused");
        };
        assert_eq!(error.to_string(), "let go");
        let world = World::new();
        let image = [format("image/png", b"picture")];
        assert!(matches!(type_clip(&world, &image, false), Typing::Nothing));
        assert!(world.did.borrow().is_empty());
    }

    #[test]
    fn nothing_is_typed_into_another_window() {
        let before = World::new();
        let target = before.command(&slow());
        before.remember(SECOND);
        let typing = type_out(&text("a"), true, &target, &before);
        assert!(matches!(typing, Typing::NotTyped(Why::TargetChanged)));
        assert_eq!(before.fronts(), 0);

        let during = World::new();
        during.then_during_waits(vec![Box::new(|world| world.remember(SECOND))]);
        assert!(matches!(
            type_clip(&during, &text("a"), true),
            Typing::NotTyped(Why::TargetChanged)
        ));

        let lost = World::new();
        lost.then_during_waits(vec![Box::new(|world| world.front.set(Some(SECOND)))]);
        assert!(matches!(
            type_clip(&lost, &text("a"), true),
            Typing::NotTyped(Why::Blocked(Blocked::NotInFront))
        ));
        assert_eq!(lost.front.get(), Some(SECOND));

        let gone = World::new();
        gone.blocked.set(Some(Blocked::NoTarget));
        assert!(matches!(
            type_clip(&gone, &text("a"), true),
            Typing::NotTyped(Why::Blocked(Blocked::NoTarget))
        ));
        for world in [before, during, lost, gone] {
            assert!(world.typed.borrow().is_empty());
        }
    }
}

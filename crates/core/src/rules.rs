use std::borrow::Cow;
use std::fmt;
use std::ops::Range;
use std::time::{Duration, Instant};

use regex_automata::util::syntax;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::bounded::{self, Clock, Exceeded, Replacer};
use crate::markup::{self, NoText};
use crate::{Capture, Format, Origin, address, clip};

const SCAN_LIMIT: usize = 256 * 1024;
// Where patterns look for text. The others count only without plain text.
const TEXTS: [&str; 4] = ["text/plain", "text/html", "text/rtf", "text/uri-list"];
/// For all patterns together, however long the text is. Copies are judged on a
/// worker where nobody waits for them, and one that is not judged in time is lost.
const TIME_LIMIT: Duration = Duration::from_millis(250);

/// For all patterns together. A settings file from somebody else can hold a thousand,
/// and each may take 1 MiB. A hundred ordinary ones take less than half of this.
const MEMORY_LIMIT: usize = 16 << 20;

/// To find out which patterns fit every text, also for all of them together. Without
/// it a thousand slow ones would hold up every start for a minute. Those after it are
/// taken as they are, and one that does fit every text then lets nothing be saved.
const CHECK_LIMIT: Duration = Duration::from_secs(1);

/// An app, by what the system tells about it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct App {
    /// The file name on Windows, the name that people see on macOS.
    pub program: Option<String>,
    /// The full path on Windows, the bundle identifier on macOS.
    pub path: Option<String>,
}

/// A list of apps for other features, with entries written as in `RuleSpec::skip_apps`.
pub struct AppList(Vec<AppName>);

impl AppList {
    /// Tells the positions of entries that cannot be used, too.
    pub fn new(entries: &[String]) -> (AppList, Vec<(usize, Reason)>) {
        let mut problems = Vec::new();
        let list = RuleList::SkipApps;
        let apps = usable(list, entries, &mut problems, |entry| AppName::new(entry));
        let unusable = problems.into_iter().filter_map(|p| Some((p.at?, p.reason)));
        (AppList(apps), unusable.collect())
    }

    pub fn has(&self, app: &App) -> bool {
        let mut entries = self.0.iter();
        entries.any(|entry| entry.find_in(&app.program, &app.path).is_some())
    }

    /// An entry goes by something that is not known of the app, so the app may be on the
    /// list even if `has` says no.
    pub fn cannot_tell(&self, app: &App) -> bool {
        let mut entries = self.0.iter();
        entries.any(|entry| entry.cannot_tell(&app.program, &app.path))
    }
}

/// A title or an address, as far as it is known.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum Seen {
    /// There is none, or nobody asked for it.
    #[default]
    Missing,
    Text(String),
    /// It could not be read in time. Rules for it count as a match.
    Unreadable,
    /// The system wants a permission first. Rules for it do nothing, and
    /// `Rules::not_working` tells so.
    NotAllowed,
}

/// Where a copy came from.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Source {
    /// The program that owns the clipboard, with the same names as in `App`.
    pub program: Option<String>,
    pub path: Option<String>,
    /// The app that was in front at the time of the copy.
    pub front: App,
    pub window_title: Seen,
    pub page_address: Seen,
    /// The program or the title was taken from the window in front, because the
    /// owner of the clipboard could not tell it.
    pub guessed: bool,
    /// It was copied on another device of the person, which only macOS tells. The
    /// app in front has nothing to do with it then.
    pub remote: bool,
    /// The program marks the copy as private, so nothing of it is read whatever the
    /// rules say.
    pub private: bool,
}

/// Everywhere but in patterns, `*` and `?` stand for any letters, case does not matter
/// and `ß` counts as `ss`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleSpec {
    /// Names of apps, or full paths if they contain a slash. A folder stands for
    /// every app in it. On macOS an app also goes by its bundle identifier. The
    /// app in front counts as well as the one that owns the clipboard. If neither
    /// is known, every entry counts as a match, and so does a name if only the
    /// identifier of one is known. A copy from another device goes only by the app
    /// that it names, and is not left out if it names none.
    pub skip_apps: Vec<String>,
    /// The app in front counts only if the owner is unknown or a helper of it.
    /// Copies from another device are left out.
    pub only_apps: Vec<String>,
    /// Found anywhere in the title.
    pub skip_windows: Vec<String>,
    /// Found anywhere in the address, as it is copied or as browsers show it.
    pub skip_pages: Vec<String>,
    /// These look at the plain text. HTML and RTF that come with it are saved
    /// without being judged, even if they say something else. They are judged, like
    /// the names of copied files, only if the plain text is missing or blank.
    pub skip_patterns: Vec<PatternSpec>,
    /// The first one for an app is used.
    pub app_formats: Vec<AppFormats>,
    /// The first one that fits a copy is used.
    pub file_rules: Vec<FileRule>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternSpec {
    /// A regular expression. The line break at the end of a copy is not looked
    /// at, so that `$` fits in front of it. Letters that nobody sees, such as soft
    /// hyphens, count only for patterns that name them. `(?i)` does not take `ß` for
    /// `SS`, `i` for `İ` or `ı` for `I`, so a pattern has to name both.
    pub pattern: String,
    /// The pattern is also tried when nobody can tell which app it was, and on
    /// copies from another device.
    #[serde(default)]
    pub app: Option<String>,
}

/// Which formats to keep: `text`, `html`, `rtf`, `image`, `files`, or a name from
/// `Format` such as `win:*`. With both lists filled, a format has to be in `only`
/// and not in `without`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppFormats {
    pub app: String,
    pub only: Vec<String>,
    pub without: Vec<String>,
}

/// Puts copies into a group. With an app and a pattern, both have to fit.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileRule {
    pub app: Option<String>,
    pub pattern: Option<String>,
    /// The outermost group comes first.
    pub group: Vec<String>,
}

/// The lists of `RuleSpec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleList {
    SkipApps,
    OnlyApps,
    SkipWindows,
    SkipPages,
    SkipPatterns,
    AppFormats,
    FileRules,
}

/// A rule that cannot do what it was written for, and is not used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub list: RuleList,
    /// The position in the list, or `None` for the list as a whole.
    pub at: Option<usize>,
    pub reason: Reason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// Nothing but quotes where an app should be. With `only_apps` as a whole,
    /// no entry can be used, so that nothing is saved.
    NamesNoApp,
    /// In the words of the regex library, without the pattern.
    BadPattern(String),
    /// There is no text that the pattern fits.
    FitsNothing,
    /// The patterns up to this one take all of the memory that patterns may have.
    TooMuchMemory,
    /// It fits an empty piece of any text, such as `secret|`, so that no text at
    /// all would be saved.
    FitsEverything,
    /// A path that lacks its beginning, such as `Apps\notes.exe`.
    NotAFullPath,
    /// The short form of a name, such as `PROGRA~1`. Programs are known by the long one.
    ShortPath,
    /// More than the program, such as `notes.exe --hidden`.
    HasArguments,
    /// macOS gives the identifier of an app and not its path.
    NoPathsOnMac,
    /// Only `http` and `https` addresses are ever known, and never with the name of
    /// a user in front of the host.
    NotAWebAddress,
    /// Neither a name that `Format` has nor one of the short ones.
    UnknownFormat,
    /// A part is missing, such as the group of a file rule.
    Unfinished,
}

impl Problem {
    /// The rule is there to keep something out of the history. Copies that it
    /// was meant for can no longer be told apart, so nothing should be recorded
    /// until it is repaired or removed.
    pub fn is_privacy(&self) -> bool {
        !matches!(self.list, RuleList::AppFormats | RuleList::FileRules)
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.list {
            RuleList::SkipApps => "skip-apps",
            RuleList::OnlyApps => "only-apps",
            RuleList::SkipWindows => "skip-windows",
            RuleList::SkipPages => "skip-pages",
            RuleList::SkipPatterns => "skip-patterns",
            RuleList::AppFormats => "app-formats",
            RuleList::FileRules => "file-rules",
        })?;
        if let Some(at) = self.at {
            write!(f, ", rule {}", at + 1)?;
        }
        write!(f, ": {}", self.reason)
    }
}

impl Reason {
    pub(crate) fn bad_pattern(error: String) -> Reason {
        // The lines before it repeat the pattern, which can be a password.
        let last = error.rsplit("error: ").next();
        Reason::BadPattern(last.unwrap_or_default().trim().to_string())
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Reason::NamesNoApp => "it names no app",
            Reason::BadPattern(reason) => reason,
            Reason::FitsNothing => "no text fits the pattern",
            Reason::TooMuchMemory => {
                "all patterns together need too much memory. Remove some, or lower counts such \
                 as {1000}"
            }
            Reason::FitsEverything => "every text fits the pattern",
            Reason::NotAFullPath => "the path has to be a full one",
            Reason::ShortPath => {
                "short names such as PROGRA~1 never match, only long ones do. If the long one \
                 has a tilde, write ? for the ~"
            }
            Reason::HasArguments => "only a program can be named, and nothing that follows it",
            Reason::NoPathsOnMac => "apps have a name or an identifier here, but no path",
            Reason::NotAWebAddress => {
                "only http and https addresses are known, and those without a user name"
            }
            Reason::UnknownFormat => "there is no format with this name",
            Reason::Unfinished => "a part of it is missing",
        })
    }
}

/// What to do with the formats of a copy.
#[derive(Clone, PartialEq, Eq)]
pub enum Wanted {
    Nothing {
        rule: String,
    },
    All,
    /// Chosen by a formats rule. An empty `only` stands for every format.
    Chosen {
        only: Vec<String>,
        without: Vec<String>,
        /// A pattern has to see the text, even if it is not kept.
        judge: bool,
    },
}

impl Wanted {
    /// Which of the formats that a copy offers to read before `Rules::allows` is
    /// asked. After that, drop those that `keeps` does not want. The names are
    /// those that they would have in `Format`.
    ///
    /// For a pattern every text is among them. Those that `keeps` does not want are
    /// only needed if `is_blank_text` says yes to the plain one, or if there is none.
    pub fn reads<'a>(&self, offered: &[&'a str]) -> Vec<&'a str> {
        let judge = matches!(self, Wanted::Chosen { judge: true, .. });
        let offered = offered.iter().copied();
        offered
            .filter(|format| self.keeps(format) || judge && TEXTS.contains(&kind_of(format)))
            .collect()
    }

    pub fn keeps(&self, format: &str) -> bool {
        let format = letters(format);
        let listed = |list: &[String]| list.iter().any(|f| glob_match(&letters(f), &format));
        match self {
            Wanted::Nothing { .. } => false,
            Wanted::All => true,
            Wanted::Chosen { only, without, .. } => {
                (only.is_empty() || listed(only)) && !listed(without)
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Verdict {
    Yes,
    /// No rule keeps the copy out, but its text is longer than what patterns look
    /// at, or it holds only formats that nobody can read a text from. It can be saved,
    /// and the app should say that not all of it was checked.
    Partly,
    No {
        rule: String,
    },
    /// Time ran out, in the pattern or before it, while the text was taken out of
    /// HTML or RTF. The copy must not be saved, since it may be one that the pattern
    /// is there to keep out.
    Stopped {
        rule: String,
    },
    /// There was no telling what the text is, so the copy must not be saved either.
    /// The rule is the first of the patterns that had to look at it.
    Unreadable {
        rule: String,
    },
}

/// A rule that applies to a copy, and what it found there.
#[derive(Clone, PartialEq, Eq)]
pub struct Matched {
    /// As it was written. All of them, separated by commas, for `only_apps`.
    pub rule: String,
    pub effect: RuleEffect,
    pub part: RulePart,
    /// The program or title that the rule looked at may be the wrong one.
    pub guessed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleEffect {
    LeaveOut,
    ChooseFormats,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulePart {
    Program,
    Path,
    /// The app in front, and not the one that owns the clipboard.
    Front,
    /// The app is not one of those in `only_apps`.
    OtherApp,
    Title,
    Address,
    /// Bytes of the plain text, or of what is left of it after replacing invalid
    /// UTF-8. `None` if there is a match, but no place in the plain text to show.
    Text(Option<Range<usize>>),
    /// The app, the title, the address or the text of the copy could not be found
    /// out. That counts as a match.
    Unreadable,
    /// Time ran out, in the pattern or while the text was taken out of HTML or RTF.
    /// The rule leaves a copy out all the same, but files nothing.
    Stopped,
}

pub struct Rules {
    skip_apps: Vec<AppName>,
    only_apps: Option<OnlyApps>,
    skip_windows: Vec<Phrase>,
    skip_pages: Vec<Phrase>,
    patterns: Vec<Pattern>,
    app_formats: Vec<(AppName, Wanted)>,
    file_rules: Vec<(Test, Vec<String>)>,
    time: Duration,
}

/// People type passwords, titles and addresses into rules, and paths hold their
/// names. `Debug` therefore shows only how much there is and of what kind.
macro_rules! show_counts {
    ($($type:ident |$it:ident| { $($field:ident: $shown:expr),+ $(,)? })+) => {$(
        impl fmt::Debug for $type {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                let $it = self;
                f.debug_struct(stringify!($type))
                    $(.field(stringify!($field), &$shown))+
                    .finish()
            }
        }
    )+};
}

show_counts! {
    App |a| { program: a.program.is_some(), path: a.path.is_some() }
    Source |s| {
        program: s.program.is_some(),
        path: s.path.is_some(),
        front: s.front,
        window_title: s.window_title,
        page_address: s.page_address,
        guessed: s.guessed,
        remote: s.remote,
    }
    RuleSpec |s| {
        skip_apps: s.skip_apps.len(),
        only_apps: s.only_apps.len(),
        skip_windows: s.skip_windows.len(),
        skip_pages: s.skip_pages.len(),
        skip_patterns: s.skip_patterns.len(),
        app_formats: s.app_formats.len(),
        file_rules: s.file_rules.len(),
    }
    PatternSpec |p| { app: p.app.is_some() }
    AppFormats |a| { only: a.only.len(), without: a.without.len() }
    FileRule |r| {
        app: r.app.is_some(),
        pattern: r.pattern.is_some(),
        group: r.group.len(),
    }
    Matched |m| { effect: m.effect, part: m.part, guessed: m.guessed }
    Rules |r| {
        skip_apps: r.skip_apps.len(),
        only_apps: r.only_apps.as_ref().map(|only| only.apps.len()),
        skip_windows: r.skip_windows.len(),
        skip_pages: r.skip_pages.len(),
        patterns: r.patterns.len(),
        app_formats: r.app_formats.len(),
        file_rules: r.file_rules.len(),
    }
}

impl fmt::Debug for Seen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Seen::Missing => "Missing",
            Seen::Text(_) => "Text",
            Seen::Unreadable => "Unreadable",
            Seen::NotAllowed => "NotAllowed",
        })
    }
}

impl fmt::Debug for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Verdict::Yes => "Yes",
            Verdict::Partly => "Partly",
            Verdict::No { .. } => "No",
            Verdict::Stopped { .. } => "Stopped",
            Verdict::Unreadable { .. } => "Unreadable",
        })
    }
}

impl fmt::Debug for Wanted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Wanted::Nothing { .. } => f.write_str("Nothing"),
            Wanted::All => f.write_str("All"),
            Wanted::Chosen {
                only,
                without,
                judge,
            } => f
                .debug_struct("Chosen")
                .field("only", &only.len())
                .field("without", &without.len())
                .field("judge", judge)
                .finish(),
        }
    }
}

/// With entries of which none can be used, `apps` is empty and nothing is saved.
struct OnlyApps {
    rule: String,
    apps: Vec<AppName>,
}

/// What is left of the limits that all patterns share.
struct Left {
    room: usize,
    clock: Clock,
}

struct Pattern {
    rule: String,
    /// The rule as `regex` has it.
    used: String,
    regex: bounded::Pattern,
    /// It may be there to find letters that nobody sees.
    finds_hidden: bool,
    app: Option<AppName>,
}

impl Pattern {
    fn new(pattern: &str, app: Option<AppName>, left: &mut Left) -> Result<Pattern, Reason> {
        // `R` lets `^` and `$` see the line ends of Windows.
        let mut compile = |pattern: String| {
            let used = format!("(?R){pattern}");
            let regex = bounded::Pattern::within(&mut left.room, &used);
            regex.map(|regex| (used, regex))
        };
        let as_seen = markup::as_seen(pattern);
        let by_code = [r"\x", r"\u", r"\U", r"\p", r"\P", "[^", "[:^", "&&", "--"];
        let finds_hidden = as_seen.is_some() || by_code.iter().any(|part| pattern.contains(part));
        // Little is left of a pattern for hidden letters without them.
        let as_seen = as_seen.and_then(|seen| compile(seen).ok());
        let (used, regex) =
            match as_seen.filter(|(_, regex)| !fits_everything(regex, &mut left.clock)) {
                Some(usable) => usable,
                None => compile(pattern.to_string())
                    .map_err(|e| e.map_or(Reason::TooMuchMemory, Reason::bad_pattern))?,
            };
        if fits_nothing(pattern) {
            return Err(Reason::FitsNothing);
        }
        Ok(Pattern {
            rule: pattern.to_string(),
            used,
            regex,
            finds_hidden,
            app,
        })
    }

    fn is_for(&self, s: &Source) -> bool {
        self.app.as_ref().is_none_or(|app| app.find(s).is_some())
    }

    /// For patterns that keep something out, which have to be tried in doubt.
    fn may_be_for(&self, s: &Source) -> bool {
        let may_be = |a: &AppName| {
            s.remote || a.cannot_tell(&s.program, &s.path) || a.find_front(s).is_some()
        };
        self.is_for(s) || self.app.as_ref().is_some_and(may_be)
    }

    fn fits(&self, texts: &[Judged], clock: &mut Clock) -> Result<bool, Exceeded> {
        for text in texts {
            if (self.finds_hidden || !text.has_hidden) && self.regex.is_match(&text.text, clock)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn explain(
        &self,
        texts: &Result<Vec<Judged>, NoText>,
        s: &Source,
        effect: RuleEffect,
        time: Duration,
    ) -> Option<Matched> {
        let mut clock = Clock::until(Instant::now() + time);
        let part = match texts {
            Err(NoText::Unclear) => RulePart::Unreadable,
            Err(NoText::Late) => RulePart::Stopped,
            Ok(texts) => match self.fits(texts, &mut clock) {
                Ok(false) => return None,
                Ok(true) => {
                    let copied = texts.iter().find(|text| text.as_copied);
                    RulePart::Text(copied.and_then(|text| self.place(&text.text, time)))
                }
                Err(Exceeded) => RulePart::Stopped,
            },
        };
        Some(Matched {
            rule: self.rule.clone(),
            effect,
            part,
            guessed: s.guessed && self.app.is_some(),
        })
    }

    // The matcher tells only whether there is a match, but it can replace one, so
    // the place is found by putting a mark on either side.
    fn place(&self, text: &str, time: Duration) -> Option<Range<usize>> {
        let mark = ('\u{e000}'..='\u{f8ff}').find(|&c| !text.contains(c))?;
        let mut clock = Clock::until(Instant::now() + time);
        let marks = Replacer::new(&self.used, &format!("{mark}$0{mark}"));
        let marked = marks.ok()?.replace_all(text, usize::MAX, &mut clock).ok()?;
        let start = marked.find(mark)?;
        let len = marked[start + mark.len_utf8()..].find(mark)?;
        Some(start..start + len)
    }
}

/// What a file rule goes by.
enum Test {
    App(AppName),
    Pattern(Pattern),
}

impl Test {
    fn fits(&self, texts: &[Judged], s: &Source, clock: &mut Clock) -> bool {
        match self {
            Test::App(app) => app.find(s).is_some(),
            Test::Pattern(pattern) => pattern.is_for(s) && pattern.fits(texts, clock) == Ok(true),
        }
    }

    fn explain(
        &self,
        texts: &Result<Vec<Judged>, NoText>,
        s: &Source,
        time: Duration,
    ) -> Option<Matched> {
        match self {
            Test::App(app) => app.matched(s, RuleEffect::File),
            Test::Pattern(pattern) if !pattern.is_for(s) => None,
            Test::Pattern(pattern) => pattern.explain(texts, s, RuleEffect::File, time),
        }
    }
}

fn fits_nothing(pattern: &str) -> bool {
    syntax::parse(pattern).is_ok_and(|p| p.properties().minimum_len().is_none())
}

/// The pattern fits an empty text, a short one, one with every sign of a keyboard
/// and one without any of them. `^\s*$|\d{6}` and `^.{0,20}$` do not, and they are
/// there to leave out some copies.
fn fits_everything(pattern: &bounded::Pattern, clock: &mut Clock) -> bool {
    let every_letter: String = (' '..='~').chain('\u{e000}'..'\u{e400}').collect();
    let text = [&*every_letter; 3].join("\n");
    let mut fits = |text| pattern.is_match(text, clock) == Ok(true);
    fits("") && fits("a") && fits(&text) && fits(&"\u{e000}".repeat(text.len()))
}

struct AppName {
    rule: String,
    /// The ways to write it, of which one has to fit.
    globs: Vec<Vec<char>>,
    is_path: bool,
    /// It looks like `com.example.notes`.
    is_identifier: bool,
}

impl AppName {
    fn new(text: &str) -> Result<Option<AppName>, Reason> {
        let rule = text.trim();
        if rule.is_empty() {
            return Ok(None);
        }
        // Explorer's "Copy as path" puts quotes around it, and the properties of a
        // file have an invisible letter in front of the path.
        let name: String = rule.chars().filter(|c| !markup::is_invisible(*c)).collect();
        let name = name.trim().trim_matches('"').trim();
        if name.is_empty() {
            return Err(Reason::NamesNoApp);
        }
        if let Some(reason) = why_no_app_fits(name) {
            return Err(reason);
        }
        let is_path = name.contains(['\\', '/']);
        let mut base = letters(name);
        let mut endings = vec!["", ".exe"];
        if is_path {
            base = path_letters(name);
            if base.ends_with(&['\\']) {
                base.pop();
            }
            // A folder stands for everything in it.
            endings.push("\\*");
        }
        let with = |ending: &&str| base.iter().copied().chain(ending.chars()).collect();
        let mut globs: Vec<Vec<char>> = endings.iter().map(with).collect();
        let is_file =
            base.ends_with(&['.', 'a', 'p', 'p']) || base.ends_with(&['.', 'e', 'x', 'e']);
        let dots = base.iter().filter(|c| **c == '.').count();
        let is_identifier = !is_path && !is_file && dots >= 2 && !base.contains(&' ');
        // Finder shows apps with their ending, but macOS tells their names without
        // it. The other one is for rules that come from Windows.
        for ending in [['.', 'a', 'p', 'p'], ['.', 'e', 'x', 'e']] {
            let plain = base.strip_suffix(&ending).map(<[char]>::to_vec);
            globs.extend(
                plain
                    .clone()
                    .map(|name| [name, ".exe".chars().collect()].concat()),
            );
            globs.extend(plain);
        }
        Ok(Some(AppName {
            rule: rule.to_string(),
            globs,
            is_path,
            is_identifier,
        }))
    }

    fn find(&self, s: &Source) -> Option<RulePart> {
        self.find_in(&s.program, &s.path)
    }

    fn find_front(&self, s: &Source) -> Option<RulePart> {
        let found = self.find_in(&s.front.program, &s.front.path);
        found.map(|_| RulePart::Front)
    }

    /// What is known of an app is not what the rule goes by.
    fn cannot_tell(&self, program: &Option<String>, path: &Option<String>) -> bool {
        if self.is_path || self.is_identifier {
            path.is_none()
        } else {
            program.is_none()
        }
    }

    fn find_in(&self, program: &Option<String>, path: &Option<String>) -> Option<RulePart> {
        let program = program.as_deref().map(str::trim);
        let path = path.as_deref().map(str::trim);
        if self.is_path {
            return self.matches(&path_letters(path?)).then_some(RulePart::Path);
        }
        if program.is_some_and(|p| self.matches(&letters(p))) {
            return Some(RulePart::Program);
        }
        // A bundle identifier is a name too, and the last part of it has to do
        // when the app has no other.
        let identifier = letters(path.filter(|p| !p.contains(['\\', '/']))?);
        let last = identifier.rsplit(|&c| c == '.').next();
        let named = self.matches(&identifier)
            || program.is_none() && last.is_some_and(|last| self.matches(last));
        named.then_some(RulePart::Path)
    }

    fn matched(&self, s: &Source, effect: RuleEffect) -> Option<Matched> {
        Some(Matched {
            part: self.find(s)?,
            rule: self.rule.clone(),
            effect,
            guessed: s.guessed,
        })
    }

    fn matches(&self, name: &[char]) -> bool {
        self.globs.iter().any(|glob| glob_match(glob, name))
    }
}

fn owner_is_unknown(s: &Source) -> bool {
    s.program.is_none() && s.path.is_none()
}

/// Some apps leave the copying to a small program of their own. It lies next to
/// the app or below, or has an identifier that begins with that of the app. Only
/// under `Program Files` does a folder belong to one app alone. Programs in one
/// folder there count as one, so a copy by Excel passes as one by Word while Word
/// is in front.
fn is_helper_of_front(s: &Source) -> bool {
    let (Some(owner), Some(front)) = (&s.path, &s.front.path) else {
        return false;
    };
    let mut home = path_letters(front);
    if let Some(end) = home.iter().rposition(|&c| c == '\\') {
        home.truncate(end + 1);
        if !glob_match(&letters(r"?:\program files*\?*\"), &home) {
            return false;
        }
    } else {
        home.push('.');
    }
    path_letters(owner).starts_with(&home)
}

fn why_no_app_fits(name: &str) -> Option<Reason> {
    let on_mac = cfg!(target_os = "macos");
    let is_path = name.contains(['\\', '/']);
    if on_mac && is_path {
        return Some(Reason::NoPathsOnMac);
    }
    if name.to_ascii_lowercase().contains(".exe ") || !on_mac && name.contains('"') {
        return Some(Reason::HasArguments);
    }
    if on_mac {
        return None;
    }
    let mut after_tildes = name.split('~').skip(1);
    if after_tildes.any(|rest| rest.starts_with(|c: char| c.is_ascii_digit())) {
        return Some(Reason::ShortPath);
    }
    let path = plain_path(name);
    let is_slash = |c| c == '\\';
    let start_fits = |start: &[fn(char) -> bool]| {
        let known = path.chars().take_while(|&c| c != '*');
        known.zip(start).all(|(c, fits)| c == '?' || fits(c))
    };
    let is_full = start_fits(&[|c| c.is_ascii_alphabetic(), |c| c == ':', is_slash])
        || start_fits(&[is_slash, is_slash]);
    // The names of files have no colon, but `C:` does.
    let is_cut = if is_path {
        !is_full
    } else {
        name.contains(':')
    };
    is_cut.then_some(Reason::NotAFullPath)
}

/// Words that may stand anywhere in a title or an address.
struct Phrase {
    rule: String,
    /// The ways to write it, of which one has to fit.
    globs: Vec<Vec<char>>,
}

impl Phrase {
    fn new(text: &str) -> Option<Phrase> {
        let rule = text.trim();
        (!rule.is_empty()).then(|| Phrase {
            rule: rule.to_string(),
            globs: vec![letters(&format!("*{rule}*"))],
        })
    }
}

/// `forms` gives the ways in which the text can be written.
fn find_phrases<'a>(
    phrases: &'a [Phrase],
    seen: &Seen,
    part: RulePart,
    forms: fn(&str) -> Vec<Vec<char>>,
) -> impl Iterator<Item = (String, RulePart)> + use<'a> {
    let (text, part) = match seen {
        Seen::Text(text) => (Some(forms(text)), Some(part)),
        Seen::Unreadable => (None, Some(RulePart::Unreadable)),
        Seen::Missing | Seen::NotAllowed => (None, None),
    };
    phrases.iter().filter_map(move |phrase| {
        let part = part.clone()?;
        let fits = |form: &Vec<char>| phrase.globs.iter().any(|glob| glob_match(glob, form));
        let found = text.as_ref().is_none_or(|forms| forms.iter().any(fits));
        found.then(|| (phrase.rule.clone(), part))
    })
}

// Edge has a zero-width space in its window titles, some apps use spaces that do
// not break, and macOS can give an accent as a letter of its own. The dots of the
// Turkish `İ` and `ı` get lost between small and capital letters, and so does `ß`.
fn letters(text: &str) -> Vec<char> {
    let mut letters = Vec::with_capacity(text.len());
    for c in text.to_lowercase().nfc() {
        match c {
            '\u{307}' if letters.last() == Some(&'i') => {}
            'ı' => letters.push('i'),
            'ß' => letters.extend(['s', 's']),
            '\u{2010}' | '\u{2011}' => letters.push('-'),
            c if c.is_whitespace() => letters.push(' '),
            c if markup::is_invisible(c) => {}
            c => letters.push(c),
        }
    }
    letters
}

/// Without the start that Windows gives to long paths, or to any path of a device.
fn plain_path(path: &str) -> String {
    let path = path.replace('/', "\\");
    let starts = [r"\\?\", r"\\.\"];
    let Some(long) = starts.iter().find_map(|start| path.strip_prefix(start)) else {
        return path;
    };
    match long.split_at_checked(4) {
        Some((unc, share)) if unc.eq_ignore_ascii_case(r"UNC\") => format!(r"\\{share}"),
        _ => long.to_string(),
    }
}

fn path_letters(path: &str) -> Vec<char> {
    let mut letters = letters(&plain_path(path));
    letters.dedup_by(|a, b| (*a, *b) == ('\\', '\\'));
    letters
}

fn glob_match(glob: &[char], name: &[char]) -> bool {
    let (mut g, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match glob.get(g) {
            Some('*') => {
                star = Some((g, n));
                g += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                g += 1;
                n += 1;
            }
            _ => match star {
                Some((sg, sn)) => {
                    star = Some((sg, sn + 1));
                    g = sg + 1;
                    n = sn + 1;
                }
                None => return false,
            },
        }
    }
    glob[g..].iter().all(|&c| c == '*')
}

fn filled(list: &[String]) -> Vec<String> {
    let names = list.iter().map(|s| s.trim()).filter(|s| !s.is_empty());
    names.map(String::from).collect()
}

/// The formats a rule can name, with a short word for each. Any other one has the
/// name that the system uses, after `win:` or `mac:`.
const FORMATS: [(&str, &str); 5] = [
    ("text", "text/plain"),
    ("html", "text/html"),
    ("rtf", "text/rtf"),
    ("image", "image/png"),
    ("files", "text/uri-list"),
];

/// On macOS a copy can have several items. Their texts and files are joined, and
/// the others get a number from the second item on.
fn kind_of(format: &str) -> &str {
    match format.split_once('#') {
        Some(("mac:public.html", _)) => "text/html",
        Some(("mac:public.rtf", _)) => "text/rtf",
        _ => format,
    }
}

fn format_name(typed: String) -> Result<String, Reason> {
    let glob = letters(&typed);
    for (short, name) in FORMATS {
        if glob == letters(short) {
            return Ok(name.to_string());
        }
        if glob_match(&glob, &letters(name)) {
            return Ok(typed);
        }
    }
    let of_system = ["win:", "mac:"].iter().any(|start| {
        let head = glob.iter().take_while(|&&c| c != '*');
        let fits = |(&typed, c): (&char, char)| typed == '?' || typed == c;
        head.zip(start.chars()).all(fits) && (glob.contains(&'*') || glob.len() > start.len())
    });
    of_system.then_some(typed).ok_or(Reason::UnknownFormat)
}

fn page_phrase(text: &str) -> Result<Option<Phrase>, Reason> {
    // Pages of a wiki have names such as `Special:Search`, so a colon alone says little.
    const SCHEMES: [&str; 10] = [
        "about",
        "blob",
        "chrome",
        "data",
        "edge",
        "http",
        "https",
        "javascript",
        "mailto",
        "view-source",
    ];
    let is_part = |c: char| c.is_ascii_alphanumeric() || "+-.:?".contains(c);
    let rule = text.trim();
    let mut rest = rule;
    if let Some((scheme, after)) = rule.split_once("://") {
        rest = after;
        let end = letters(scheme.trim_start_matches('*'));
        let fits = |known: &str| glob_match(&[&['*'], &end[..]].concat(), &letters(known));
        if end.iter().all(|&c| is_part(c)) && !fits("http") && !fits("https") {
            return Err(Reason::NotAWebAddress);
        }
    }
    if let Some((word, after)) = rule.split_once(':') {
        let word = word.to_ascii_lowercase();
        let goes_on = after.is_empty() || after.starts_with(['/', '*', '?']);
        if SCHEMES.contains(&&*word) && !(word.starts_with("http") && goes_on) {
            return Err(Reason::NotAWebAddress);
        }
    }
    // `/@ann` is a usual page, and a `*` can stand for the slash before it.
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let user = host.split_once('@').map(|(user, _)| user);
    if user.is_some_and(|user| !user.is_empty() && !user.contains('*')) {
        return Err(Reason::NotAWebAddress);
    }
    // Browsers show `ü` and copy `%C3%BC` or `xn--`, and people type either.
    let mut phrase = Phrase::new(text);
    if let Some(phrase) = &mut phrase {
        let shown = address::decoded(&format!("*{}*", phrase.rule));
        phrase.globs.push(letters(&shown));
    }
    Ok(phrase)
}

fn skip_pattern(spec: &PatternSpec, left: &mut Left) -> Result<Option<Pattern>, Reason> {
    let app = spec.app.as_deref().map_or(Ok(None), AppName::new)?;
    if !spec.pattern.trim().is_empty() {
        let pattern = Pattern::new(&spec.pattern, app, left)?;
        if fits_everything(&pattern.regex, &mut left.clock) {
            return Err(Reason::FitsEverything);
        }
        return Ok(Some(pattern));
    }
    match app {
        Some(_) => Err(Reason::Unfinished),
        None => Ok(None),
    }
}

fn formats_rule(spec: &AppFormats) -> Result<Option<(AppName, Wanted)>, Reason> {
    let names = |list| -> Result<Vec<_>, _> {
        let names = filled(list).into_iter();
        names.map(format_name).collect()
    };
    let (only, without) = (names(&spec.only)?, names(&spec.without)?);
    let wanted = (!only.is_empty() || !without.is_empty()).then_some(Wanted::Chosen {
        only,
        without,
        judge: false,
    });
    both(AppName::new(&spec.app)?, wanted)
}

fn file_rule(spec: &FileRule, left: &mut Left) -> Result<Option<(Test, Vec<String>)>, Reason> {
    let app = spec.app.as_deref().map_or(Ok(None), AppName::new)?;
    let pattern = spec.pattern.as_deref().filter(|p| !p.trim().is_empty());
    let test = match (pattern, app) {
        (Some(pattern), app) => Some(Test::Pattern(Pattern::new(pattern, app, left)?)),
        (None, app) => app.map(Test::App),
    };
    let group = filled(&spec.group);
    both(test, (!group.is_empty()).then_some(group))
}

/// An empty row is no rule, but one with only a half of it is a mistake.
fn both<A, B>(a: Option<A>, b: Option<B>) -> Result<Option<(A, B)>, Reason> {
    match (a, b) {
        (Some(a), Some(b)) => Ok(Some((a, b))),
        (None, None) => Ok(None),
        _ => Err(Reason::Unfinished),
    }
}

impl OnlyApps {
    fn new(names: &[String], problems: &mut Vec<Problem>) -> Option<OnlyApps> {
        let list = RuleList::OnlyApps;
        let apps = usable(list, names, problems, |name| AppName::new(name));
        if !names.is_empty() && apps.is_empty() {
            problems.push(Problem {
                list,
                at: None,
                reason: Reason::NamesNoApp,
            });
        }
        let rule = match &filled(names)[..] {
            [] => "only-apps".to_string(),
            names => names.join(", "),
        };
        (!names.is_empty()).then_some(OnlyApps { rule, apps })
    }
}

/// The rules of a list that can be used. The others go to `problems`.
fn usable<S, T>(
    list: RuleList,
    specs: &[S],
    problems: &mut Vec<Problem>,
    mut new: impl FnMut(&S) -> Result<Option<T>, Reason>,
) -> Vec<T> {
    let mut rules = Vec::new();
    for (at, spec) in specs.iter().enumerate() {
        match new(spec) {
            Ok(rule) => rules.extend(rule),
            Err(reason) => problems.push(Problem {
                list,
                at: Some(at),
                reason,
            }),
        }
    }
    rules
}

/// A text of a copy for patterns to look at.
struct Judged<'a> {
    text: Cow<'a, str>,
    /// It is the plain text as it stands in the copy.
    as_copied: bool,
    /// It has letters that nobody sees. The next one is the same without them.
    has_hidden: bool,
    /// There is more of it.
    cut: bool,
}

/// There is nothing to see, even if a picture or an old program left a sign.
fn is_blank(text: &str) -> bool {
    let is_blank = |c: char| c.is_whitespace() || c.is_control() || c == '\u{fffc}';
    text.chars().all(is_blank)
}

/// Patterns go by the other texts of a copy if this says yes to its plain text.
pub fn is_blank_text(plain: &[u8]) -> bool {
    let text = String::from_utf8_lossy(&plain[..plain.len().min(SCAN_LIMIT)]);
    is_blank(markup::as_seen(&text).as_deref().unwrap_or(&text))
}

fn texts_of<'a>(c: &'a Capture, clock: &mut Clock) -> Result<Vec<Judged<'a>>, NoText> {
    let formats = c.formats.iter().filter(|f| !f.data.is_empty());
    let formats = formats.map(|f| (kind_of(&f.name), &f.data[..]));
    let start = |data: &'a [u8]| {
        let cut = data.len() > SCAN_LIMIT;
        (if cut { &data[..SCAN_LIMIT] } else { data }, cut)
    };
    let taken_out = |text: String, cut| Judged {
        text: text.into(),
        as_copied: false,
        has_hidden: false,
        cut,
    };
    let mut texts = Vec::new();
    if let Some((_, data)) = formats.clone().find(|(kind, _)| *kind == TEXTS[0]) {
        let (data, cut) = start(data);
        let data = data.strip_suffix(b"\n").unwrap_or(data);
        let data = data.strip_suffix(b"\r").unwrap_or(data);
        let text = String::from_utf8_lossy(data);
        let seen = markup::as_seen(&text);
        let is_blank = is_blank(seen.as_deref().unwrap_or(&text));
        texts.push(Judged {
            text,
            as_copied: true,
            has_hidden: seen.is_some(),
            cut,
        });
        texts.extend(seen.map(|seen| taken_out(seen, cut)));
        if !is_blank {
            return Ok(texts);
        }
    }
    for (kind, data) in formats {
        let (text, cut) = match kind {
            "text/html" => markup::from_html(data, SCAN_LIMIT, clock)?,
            "text/rtf" => markup::from_rtf(data, SCAN_LIMIT, clock)?,
            "text/uri-list" => {
                let (files, cut) = start(data);
                let files = String::from_utf8_lossy(files);
                (clip::percent_decode(&files), cut)
            }
            _ => continue,
        };
        if !text.is_empty() {
            texts.push(taken_out(markup::as_seen(&text).unwrap_or(text), cut));
        }
    }
    Ok(texts)
}

impl Rules {
    /// Leaves out the rules that cannot be used, and tells which they are.
    pub fn compile(spec: &RuleSpec) -> (Rules, Vec<Problem>) {
        let left = Left {
            room: MEMORY_LIMIT,
            clock: Clock::until(Instant::now() + CHECK_LIMIT),
        };
        Rules::compile_within(left, spec)
    }

    fn compile_within(mut left: Left, spec: &RuleSpec) -> (Rules, Vec<Problem>) {
        let mut problems = Vec::new();
        let p = &mut problems;
        let app = |text: &String| AppName::new(text);
        let phrase = |text: &String| Ok(Phrase::new(text));
        let page = |text: &String| page_phrase(text);
        let rules = Rules {
            skip_apps: usable(RuleList::SkipApps, &spec.skip_apps, p, app),
            only_apps: OnlyApps::new(&spec.only_apps, p),
            skip_windows: usable(RuleList::SkipWindows, &spec.skip_windows, p, phrase),
            skip_pages: usable(RuleList::SkipPages, &spec.skip_pages, p, page),
            patterns: usable(RuleList::SkipPatterns, &spec.skip_patterns, p, |spec| {
                skip_pattern(spec, &mut left)
            }),
            app_formats: usable(RuleList::AppFormats, &spec.app_formats, p, formats_rule),
            file_rules: usable(RuleList::FileRules, &spec.file_rules, p, |spec| {
                file_rule(spec, &mut left)
            }),
            time: TIME_LIMIT,
        };
        (rules, problems)
    }

    pub fn needs_title(&self) -> bool {
        !self.skip_windows.is_empty()
    }

    pub fn needs_address(&self) -> bool {
        !self.skip_pages.is_empty()
    }

    /// Rules that go by `Source::front`. Without one there is no need to watch
    /// which app is in front.
    pub fn needs_front(&self) -> bool {
        let mut patterns = self.patterns.iter();
        !self.skip_apps.is_empty() || self.only_apps.is_some() || patterns.any(|p| p.app.is_some())
    }

    /// Lists whose rules do nothing for this copy, because the system wants a
    /// permission first. Copies are saved all the same, so the app has to say it.
    pub fn not_working(&self, s: &Source) -> Vec<RuleList> {
        let mut lists = Vec::new();
        if self.needs_title() && s.window_title == Seen::NotAllowed {
            lists.push(RuleList::SkipWindows);
        }
        if self.needs_address() && s.page_address == Seen::NotAllowed {
            lists.push(RuleList::SkipPages);
        }
        lists
    }

    /// Decides by the source alone, so that nothing is read in vain. A title or
    /// an address that is not known yet is judged by `allows`.
    pub fn before_reading(&self, s: &Source) -> Wanted {
        match self.left_out_by(s).next() {
            Some(found) => Wanted::Nothing { rule: found.rule },
            None => {
                let mut wanted = self
                    .formats_for(s)
                    .map_or(Wanted::All, |(_, wanted)| wanted.clone());
                if let Wanted::Chosen { judge, .. } = &mut wanted {
                    *judge = self.patterns.iter().any(|p| p.may_be_for(s));
                }
                wanted
            }
        }
    }

    /// Goes by the program in `s`, not by `c.source_app`.
    pub fn allows(&self, c: &Capture, s: &Source) -> Verdict {
        if let Some(found) = self.left_out_by(s).next() {
            return Verdict::No { rule: found.rule };
        }
        self.patterns_allow(c, s)
    }

    /// Whether the patterns let a text pass that is no copy of its own, such as one
    /// read from a picture that `app` copied. Those for other apps are tried, too, if
    /// nobody can tell which app it was. No other rules are asked. A text that is not
    /// judged in time, or not to its end, does not pass.
    pub fn allows_text(&self, text: &str, app: &App) -> bool {
        let c = Capture {
            formats: vec![Format {
                name: TEXTS[0].into(),
                data: text.into(),
            }],
            source_app: None,
            at: 0,
            origin: Origin::default(),
        };
        let s = Source {
            program: app.program.clone(),
            path: app.path.clone(),
            ..Source::default()
        };
        self.patterns_allow(&c, &s) == Verdict::Yes
    }

    fn patterns_allow(&self, c: &Capture, s: &Source) -> Verdict {
        let patterns: Vec<_> = self.patterns.iter().filter(|p| p.may_be_for(s)).collect();
        let Some(first) = patterns.first() else {
            return Verdict::Yes;
        };
        // The rest of the time is for `group_for`.
        let mut clock = Clock::until(Instant::now() + self.time * 3 / 4);
        let rule = first.rule.clone();
        let texts = match texts_of(c, &mut clock) {
            Ok(texts) => texts,
            Err(NoText::Late) => return Verdict::Stopped { rule },
            Err(NoText::Unclear) => return Verdict::Unreadable { rule },
        };
        for pattern in patterns {
            let rule = || pattern.rule.clone();
            match pattern.fits(&texts, &mut clock) {
                Ok(false) => {}
                Ok(true) => return Verdict::No { rule: rule() },
                Err(Exceeded) => return Verdict::Stopped { rule: rule() },
            }
        }
        let mut formats = c.formats.iter().filter(|f| !f.data.is_empty()).peekable();
        let is_known = |f: &Format| FORMATS.iter().any(|(_, name)| *name == kind_of(&f.name));
        let only_unknown = formats.peek().is_some() && !formats.any(is_known);
        if only_unknown || texts.iter().any(|text| text.cut) {
            Verdict::Partly
        } else {
            Verdict::Yes
        }
    }

    /// The group for a copy, the outermost name first. A pattern that takes too
    /// long files nothing.
    pub fn group_for(&self, c: &Capture, s: &Source) -> Option<Vec<String>> {
        let mut clock = Clock::until(Instant::now() + self.time / 4);
        let texts = texts_of(c, &mut clock).unwrap_or_default();
        let mut rules = self.file_rules.iter();
        let (_, group) = rules.find(|(test, _)| test.fits(&texts, s, &mut clock))?;
        Some(group.clone())
    }

    /// Every rule that applies to a copy, for showing what the rules do. Each
    /// pattern gets all of the time here, so this can take longer than `allows`,
    /// whose patterns share it. Show what that one says first.
    pub fn explain(&self, c: &Capture, s: &Source) -> Vec<Matched> {
        let texts = texts_of(c, &mut Clock::until(Instant::now() + self.time));
        let effect = RuleEffect::LeaveOut;
        let mut found: Vec<Matched> = self.left_out_by(s).collect();
        let patterns = self.patterns.iter().filter(|p| p.may_be_for(s));
        found.extend(patterns.filter_map(|p| p.explain(&texts, s, effect, self.time)));
        found.extend(self.formats_for(s).map(|(rule, _)| rule));
        for (test, _) in &self.file_rules {
            let Some(rule) = test.explain(&texts, s, self.time) else {
                continue;
            };
            let files = !matches!(rule.part, RulePart::Stopped | RulePart::Unreadable);
            found.push(rule);
            if files {
                break;
            }
        }
        found
    }

    fn formats_for(&self, s: &Source) -> Option<(Matched, &Wanted)> {
        let mut rules = self.app_formats.iter();
        rules.find_map(|(app, wanted)| Some((app.matched(s, RuleEffect::ChooseFormats)?, wanted)))
    }

    fn left_out_by(&self, s: &Source) -> impl Iterator<Item = Matched> {
        // What is in front here says nothing about a copy from another device.
        let front = (!s.remote).then_some(&s.front);
        // Any app could be the one to leave out if nobody can tell which it was.
        let nowhere = owner_is_unknown(s) && front == Some(&App::default());
        let apps = self.skip_apps.iter().filter_map(move |a| {
            let part = a.find(s).or_else(|| front.and(a.find_front(s)));
            let is_nameless =
                |program, path: &Option<String>| path.is_some() && a.cannot_tell(program, path);
            let in_doubt = nowhere
                || is_nameless(&s.program, &s.path)
                || front.is_some_and(|f| is_nameless(&f.program, &f.path));
            let part = part.or(in_doubt.then_some(RulePart::Unreadable))?;
            Some((a.rule.clone(), part))
        });
        apps.chain(self.missing_from_only_apps(s))
            .chain(find_phrases(
                &self.skip_windows,
                &s.window_title,
                RulePart::Title,
                |title| vec![letters(title)],
            ))
            .chain(find_phrases(
                &self.skip_pages,
                &s.page_address,
                RulePart::Address,
                |address| vec![letters(address), letters(&address::decoded(address))],
            ))
            .map(|(rule, part)| Matched {
                rule,
                effect: RuleEffect::LeaveOut,
                guessed: s.guessed && part != RulePart::Address,
                part,
            })
    }

    fn missing_from_only_apps(&self, s: &Source) -> Option<(String, RulePart)> {
        let only = self.only_apps.as_ref()?;
        let front_counts = owner_is_unknown(s) || is_helper_of_front(s);
        let fits = |a: &AppName| a.find(s).is_some() || front_counts && a.find_front(s).is_some();
        let listed = !s.remote && only.apps.iter().any(fits);
        (!listed).then(|| (only.rule.clone(), RulePart::OtherApp))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(text: &str, app: Option<&str>) -> Capture {
        Capture {
            formats: vec![Format {
                name: "text/plain".into(),
                data: text.as_bytes().to_vec(),
            }],
            source_app: app.map(String::from),
            at: 0,
            origin: Origin::default(),
        }
    }

    fn from(program: &str, path: &str) -> Source {
        Source {
            program: Some(program.into()),
            path: Some(path.into()),
            ..Default::default()
        }
    }

    fn app(program: &str, path: &str) -> App {
        App {
            program: Some(program.into()),
            path: Some(path.into()),
        }
    }

    fn saved(r: &Rules, c: &Capture) -> bool {
        let source = Source {
            program: c.source_app.clone(),
            ..Default::default()
        };
        r.allows(c, &source) == Verdict::Yes
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn pat(p: &str, app: Option<&str>) -> PatternSpec {
        PatternSpec {
            pattern: p.into(),
            app: app.map(String::from),
        }
    }

    fn formats(app: &str, only: &[&str], without: &[&str]) -> AppFormats {
        AppFormats {
            app: app.into(),
            only: strs(only),
            without: strs(without),
        }
    }

    fn file(app: Option<&str>, pattern: Option<&str>, group: &[&str]) -> FileRule {
        FileRule {
            app: app.map(String::from),
            pattern: pattern.map(String::from),
            group: strs(group),
        }
    }

    // Far more time than any test needs, so that a busy machine can't fail them.
    fn rules(spec: RuleSpec) -> Rules {
        let (rules, problems) = compile(spec);
        assert_eq!(problems, []);
        rules
    }

    fn compile(spec: RuleSpec) -> (Rules, Vec<Problem>) {
        let (rules, problems) = Rules::compile(&spec);
        let time = Duration::from_secs(60);
        (Rules { time, ..rules }, problems)
    }

    fn problem(list: RuleList, at: usize, reason: Reason) -> Problem {
        Problem {
            list,
            at: Some(at),
            reason,
        }
    }

    #[test]
    fn skips_listed_app() {
        let r = rules(RuleSpec {
            skip_apps: strs(&["keepass*", " 1PASSWORD.exe "]),
            ..Default::default()
        });
        assert!(!saved(&r, &clip("x", Some("KeePass.exe"))));
        assert!(!saved(&r, &clip("x", Some("1password.exe"))));
        assert!(!saved(&r, &clip("x", Some("1Password"))));
        assert!(saved(&r, &clip("x", Some("notepad.exe"))));
    }

    #[test]
    fn rule_without_exe_matches_windows_name() {
        let r = rules(RuleSpec {
            skip_apps: strs(&["keepass"]),
            ..Default::default()
        });
        assert!(!saved(&r, &clip("x", Some("KeePass.exe"))));
        assert!(!saved(&r, &clip("x", Some("keepass"))));
        assert!(saved(&r, &clip("x", Some("keepassxc.exe"))));
    }

    #[test]
    fn bundle_ids_and_wildcards() {
        let r = rules(RuleSpec {
            skip_apps: strs(&["com.1password.*", "?ote.exe"]),
            ..Default::default()
        });
        assert!(!saved(&r, &clip("x", Some("com.1password.1password"))));
        assert!(!saved(&r, &clip("x", Some("Note.exe"))));
        assert!(saved(&r, &clip("x", Some("com.apple.Notes"))));
    }

    #[test]
    fn only_list_blocks_others() {
        let r = rules(RuleSpec {
            only_apps: strs(&["code.exe", "", "  "]),
            ..Default::default()
        });
        assert!(saved(&r, &clip("x", Some("Code.exe"))));
        assert!(!saved(&r, &clip("x", Some("chrome.exe"))));
    }

    #[test]
    fn blank_entries_are_ignored() {
        let r = rules(RuleSpec {
            skip_apps: strs(&["", " "]),
            skip_windows: strs(&[""]),
            skip_pages: strs(&[" "]),
            skip_patterns: vec![pat("  ", None)],
            app_formats: vec![formats(" ", &[], &[" "])],
            file_rules: vec![file(Some(""), Some(" "), &[" "])],
            ..Default::default()
        });
        assert!(saved(&r, &clip("x", Some("anything.exe"))));
        assert!(!r.needs_title() && !r.needs_address());
        assert_eq!(r.before_reading(&Source::default()), Wanted::All);
        let known = from("anything.exe", r"C:\anything.exe");
        assert_eq!(r.group_for(&clip("x", None), &known), None);
    }

    #[test]
    fn allow_list_without_a_usable_entry_saves_nothing() {
        let whole = Problem {
            list: RuleList::OnlyApps,
            at: None,
            reason: Reason::NamesNoApp,
        };
        let quotes = problem(RuleList::OnlyApps, 0, Reason::NamesNoApp);
        for (entry, problems) in [
            (" ", vec![whole.clone()]),
            ("\"\"", vec![quotes.clone(), whole.clone()]),
            ("\u{202a}", vec![quotes, whole.clone()]),
        ] {
            let (r, found) = compile(RuleSpec {
                only_apps: strs(&[entry]),
                ..Default::default()
            });
            assert_eq!(found, problems, "{entry}");
            assert!(found.iter().all(Problem::is_privacy));
            let chrome = from("chrome.exe", r"C:\chrome.exe");
            for s in [Source::default(), chrome] {
                let left_out = r.before_reading(&s);
                assert!(matches!(&left_out, Wanted::Nothing { rule } if !rule.is_empty()));
                assert_ne!(r.allows(&clip("x", None), &s), Verdict::Yes);
            }
        }
        assert!(whole.to_string().starts_with("only-apps: "));
    }

    #[test]
    fn copy_from_nowhere_is_refused_by_any_list_of_apps() {
        let nowhere = Source::default();
        let c = clip("x", None);
        for (skip_apps, only_apps) in [(strs(&["code.exe"]), vec![]), (vec![], strs(&["code.exe"]))]
        {
            let r = rules(RuleSpec {
                skip_apps,
                only_apps,
                ..Default::default()
            });
            let rule = "code.exe".to_string();
            let nothing = Wanted::Nothing { rule: rule.clone() };
            assert_eq!(r.before_reading(&nowhere), nothing);
            assert_eq!(r.allows(&c, &nowhere), Verdict::No { rule });
        }

        let skip = rules(RuleSpec {
            skip_apps: strs(&["", "code.exe"]),
            ..Default::default()
        });
        assert_eq!(skip.explain(&c, &nowhere)[0].part, RulePart::Unreadable);
        // One of the two is enough to go by.
        let other = || app("a.exe", r"C:\a.exe");
        let in_front = Source {
            front: other(),
            ..Default::default()
        };
        for s in [in_front, from("a.exe", r"C:\a.exe")] {
            assert_eq!(skip.allows(&c, &s), Verdict::Yes);
        }
        for skip_apps in [vec![], strs(&[" "])] {
            let r = rules(RuleSpec {
                skip_apps,
                skip_patterns: vec![pat("y", None)],
                ..Default::default()
            });
            assert_eq!(r.before_reading(&nowhere), Wanted::All);
            assert_eq!(r.allows(&c, &nowhere), Verdict::Yes);
        }
    }

    #[test]
    fn copy_from_another_device_goes_only_by_the_app_it_names() {
        let skip = rules(RuleSpec {
            skip_apps: strs(&["keepass"]),
            skip_patterns: vec![pat("hunter2", Some("chrome"))],
            ..Default::default()
        });
        let only = rules(RuleSpec {
            only_apps: strs(&["keepass"]),
            ..Default::default()
        });
        let keepass = || app("KeePass.exe", r"C:\KeePass.exe");
        let notes = || app("Notes", "com.apple.Notes");
        let nameless = App {
            program: None,
            path: Some("com.example.passwords".into()),
        };
        let left_out = |rule: &str| Wanted::Nothing { rule: rule.into() };
        for (owner, front, saved) in [
            (App::default(), App::default(), true),
            (App::default(), keepass(), true),
            (notes(), keepass(), true),
            (keepass(), App::default(), false),
            (keepass(), notes(), false),
            // The rule has a name and the copy an identifier, so it could be the one.
            (nameless, App::default(), false),
        ] {
            let s = Source {
                program: owner.program,
                path: owner.path,
                front,
                remote: true,
                ..Default::default()
            };
            assert_eq!(only.before_reading(&s), left_out("keepass"), "{s:?}");
            let no = |rule: &str| Verdict::No { rule: rule.into() };
            let (wanted, verdict, secret) = if saved {
                (Wanted::All, Verdict::Yes, no("hunter2"))
            } else {
                (left_out("keepass"), no("keepass"), no("keepass"))
            };
            assert_eq!(skip.before_reading(&s), wanted, "{s:?}");
            assert_eq!(skip.allows(&clip("x", None), &s), verdict, "{s:?}");
            assert_eq!(skip.allows(&clip("hunter2", None), &s), secret, "{s:?}");
        }
    }

    #[test]
    fn text_from_a_picture_is_judged_by_patterns_alone() {
        let r = rules(RuleSpec {
            skip_apps: strs(&["paint"]),
            only_apps: strs(&["word"]),
            skip_patterns: vec![
                pat("secret", None),
                pat("hunter2", Some("chrome")),
                pat("token", Some("com.google.Chrome")),
            ],
            ..Default::default()
        });
        let named = |program: &str| App {
            program: Some(program.into()),
            path: None,
        };
        for (text, from, passes) in [
            ("x", named("paint.exe"), true),
            ("x", App::default(), true),
            ("a secret", named("paint.exe"), false),
            ("hunter2", named("paint.exe"), true),
            ("hunter2", named("chrome.exe"), false),
            ("hunter2", App::default(), false),
            // A stored clip has the name of its app, but not the identifier.
            ("token", named("Google Chrome"), false),
            ("token", app("Notes", "com.apple.Notes"), true),
        ] {
            assert_eq!(r.allows_text(text, &from), passes, "{text} {from:?}");
        }
        let long = "x".repeat(SCAN_LIMIT + 1);
        assert!(!r.allows_text(&long, &App::default()));
        let late = Rules {
            time: Duration::ZERO,
            ..r
        };
        assert!(!late.allows_text("x", &App::default()));
    }

    #[test]
    fn name_is_a_match_if_only_the_identifier_is_known() {
        let nameless = |identifier: &str| App {
            program: None,
            path: Some(identifier.into()),
        };
        let part = |rule: &str, owner: App, front: App| {
            let r = rules(RuleSpec {
                skip_apps: strs(&[rule]),
                ..Default::default()
            });
            let s = Source {
                program: owner.program,
                path: owner.path,
                front,
                ..Default::default()
            };
            let found = r.explain(&clip("x", None), &s);
            assert_eq!(r.before_reading(&s) == Wanted::All, found.is_empty());
            found.into_iter().next().map(|m| m.part)
        };
        let notes = || app("Notes", "com.apple.Notes");
        for rule in ["Microsoft Remote Desktop", "Battle.net", "Foo.app"] {
            let desktop = || nameless("com.microsoft.rdc.macos");
            let unknown = Some(RulePart::Unreadable);
            assert_eq!(part(rule, desktop(), App::default()), unknown, "{rule}");
            assert_eq!(part(rule, notes(), desktop()), unknown, "{rule}");
            assert_eq!(part(rule, notes(), notes()), None, "{rule}");
        }
        for rule in ["org.keepassxc.keepassxc", "com.1password.*"] {
            let desktop = nameless("com.microsoft.rdc.macos");
            assert_eq!(part(rule, desktop, notes()), None, "{rule}");
        }
        let rule = "org.keepassxc.*";
        let keepass = nameless("org.keepassxc.keepassxc");
        assert_eq!(part(rule, keepass, notes()), Some(RulePart::Path));
    }

    #[test]
    fn pattern_limited_to_app() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat(r"^sk-[a-z0-9]+$", Some("chrome"))],
            ..Default::default()
        });
        assert!(!saved(&r, &clip("sk-abc123", Some("Chrome.exe"))));
        assert!(saved(&r, &clip("sk-abc123", Some("firefox.exe"))));
        assert!(saved(&r, &clip("hello", Some("chrome.exe"))));
    }

    #[test]
    fn pattern_for_an_app_is_tried_when_the_app_is_unknown() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat("hunter2", Some("chrome"))],
            file_rules: vec![file(Some("chrome"), Some("x"), &["Work"])],
            app_formats: vec![formats("*", &["image"], &[])],
            ..Default::default()
        });
        let unknown = Source::default();
        let secret = clip("hunter2", None);
        assert!(!saved(&r, &secret));
        assert_eq!(r.explain(&secret, &unknown).len(), 1);
        assert!(saved(&r, &clip("x", None)));
        // A wrong group is worse than none.
        assert_eq!(r.group_for(&clip("x", None), &unknown), None);

        // The name does not have to be a part of the identifier.
        let by_name = rules(RuleSpec {
            skip_patterns: vec![pat("hunter2", Some("Visual Studio Code"))],
            ..Default::default()
        });
        let only_identifier = Source {
            path: Some("com.microsoft.VSCode".into()),
            ..Default::default()
        };
        assert_ne!(by_name.allows(&secret, &only_identifier), Verdict::Yes);
        let by_identifier = rules(RuleSpec {
            skip_patterns: vec![pat("hunter2", Some("com.apple.Notes"))],
            ..Default::default()
        });
        let verdict = by_identifier.allows(&secret, &only_identifier);
        assert_eq!(verdict, Verdict::Yes);
        // A stored clip has the name of its app, but not the identifier.
        assert!(!saved(&by_identifier, &clip("hunter2", Some("Notes"))));

        let in_front = Source {
            front: app("chrome.exe", r"C:\chrome.exe"),
            ..from("clip.exe", r"C:\clip.exe")
        };
        let rule = "hunter2".to_string();
        assert_eq!(r.allows(&secret, &in_front), Verdict::No { rule });
        assert!(r.before_reading(&in_front).reads(&["text/plain"]) == ["text/plain"]);
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn pattern_for_a_path_is_tried_when_the_path_is_unknown() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat("hunter2", Some(r"C:\Apps\chrome.exe"))],
            ..Default::default()
        });
        let secret = clip("hunter2", None);
        assert!(!saved(&r, &clip("hunter2", Some("chrome.exe"))));
        let other = from("chrome.exe", r"D:\chrome.exe");
        assert_eq!(r.allows(&secret, &other), Verdict::Yes);
    }

    #[test]
    fn app_in_front_counts_for_skip_rules() {
        let r = rules(RuleSpec {
            skip_apps: strs(&["keepass", "org.keepassxc.*"]),
            app_formats: vec![formats("notes", &["text"], &[])],
            ..Default::default()
        });
        assert!(r.needs_front());
        let copied = |owner: App, front: App| {
            let s = Source {
                program: owner.program,
                path: owner.path,
                front,
                ..Default::default()
            };
            let found = r.explain(&clip("x", None), &s);
            let part = found.into_iter().next().map(|m| m.part);
            (r.before_reading(&s) != Wanted::All, part)
        };
        let helper = || app("helper.exe", r"C:\helper.exe");
        let keepass = || app("KeePass.exe", r"C:\KeePass.exe");
        let left_out = |part| (true, Some(part));
        assert_eq!(copied(helper(), keepass()), left_out(RulePart::Front));
        assert_eq!(copied(App::default(), keepass()), left_out(RulePart::Front));
        assert_eq!(copied(keepass(), helper()), left_out(RulePart::Program));
        let mac = app("KeePassXC", "org.keepassxc.keepassxc");
        assert_eq!(copied(helper(), mac), left_out(RulePart::Front));
        assert_eq!(copied(helper(), helper()), (false, None));
        // Formats go by the owner, who makes them.
        let notes = app("notes.exe", r"C:\notes.exe");
        assert_eq!(copied(helper(), notes), (false, None));

        assert!(!rules(RuleSpec::default()).needs_front());
        let by_pattern = RuleSpec {
            skip_patterns: vec![pat("a", Some("b"))],
            ..Default::default()
        };
        assert!(rules(by_pattern).needs_front());
    }

    #[test]
    fn allow_list_goes_by_the_front_only_for_unknown_owners_and_helpers() {
        let r = rules(RuleSpec {
            only_apps: strs(&["code", "Google Chrome"]),
            ..Default::default()
        });
        assert!(r.needs_front());
        let saved = |owner: App, front: App| {
            let s = Source {
                program: owner.program,
                path: owner.path,
                front,
                ..Default::default()
            };
            r.before_reading(&s) == Wanted::All
        };
        let code = || app("Code.exe", r"C:\Program Files\Code\Code.exe");
        let other = |path: &str| app("x.exe", path);
        assert!(saved(code(), other(r"C:\x.exe")));
        assert!(saved(App::default(), code()));
        assert!(saved(other(r"c:\program files\code\bin\x.exe"), code()));
        assert!(!saved(other(r"C:\Program Files\Codex\x.exe"), code()));
        assert!(!saved(other(r"C:\x.exe"), code()));
        assert!(!saved(App::default(), App::default()));
        assert!(!saved(App::default(), other(r"C:\x.exe")));
        // Programs that have nothing to do with each other share these folders.
        for folder in [
            r"C:\",
            r"C:\Windows\",
            r"C:\Program Files (x86)\",
            r"D:\Tools\",
        ] {
            let code = app("Code.exe", &format!("{folder}Code.exe"));
            assert!(!saved(other(&format!("{folder}x.exe")), code), "{folder}");
        }

        let chrome = || app("Google Chrome", "com.google.Chrome");
        assert!(saved(app("Helper", "com.google.Chrome.helper"), chrome()));
        assert!(!saved(app("Canary", "com.google.ChromeCanary"), chrome()));
        let nameless = App {
            path: None,
            ..other("")
        };
        assert!(!saved(nameless, chrome()));
    }

    #[test]
    fn title_or_address_that_could_not_be_read_counts_as_a_match() {
        let r = rules(RuleSpec {
            skip_windows: strs(&["private"]),
            skip_pages: strs(&["bank.example"]),
            ..Default::default()
        });
        let title = |window_title| Source {
            window_title,
            ..Default::default()
        };
        let address = |page_address| Source {
            page_address,
            ..Default::default()
        };
        for (s, rule) in [
            (title(Seen::Unreadable), "private"),
            (address(Seen::Unreadable), "bank.example"),
        ] {
            let rule = rule.to_string();
            assert_eq!(r.before_reading(&s), Wanted::Nothing { rule: rule.clone() });
            assert_eq!(r.allows(&clip("x", None), &s), Verdict::No { rule });
            let found = r.explain(&clip("x", None), &s);
            assert_eq!(found[0].part, RulePart::Unreadable);
            assert_eq!(rules(RuleSpec::default()).before_reading(&s), Wanted::All);
        }
        for s in [title(Seen::Missing), address(Seen::Missing)] {
            assert_eq!(r.before_reading(&s), Wanted::All);
            assert_eq!(r.not_working(&s), []);
        }
    }

    #[test]
    fn missing_permission_is_reported() {
        let r = rules(RuleSpec {
            skip_windows: strs(&["private"]),
            ..Default::default()
        });
        let s = Source {
            window_title: Seen::NotAllowed,
            page_address: Seen::NotAllowed,
            ..Default::default()
        };
        assert_eq!(r.before_reading(&s), Wanted::All);
        assert_eq!(r.not_working(&s), [RuleList::SkipWindows]);
        assert_eq!(rules(RuleSpec::default()).not_working(&s), []);
    }

    #[test]
    fn pattern_without_app_searches_anywhere() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat(r"\d{4}-\d{4}", None)],
            ..Default::default()
        });
        assert!(!saved(&r, &clip("card 1234-5678 ok", None)));
        assert!(saved(&r, &clip("card 1234 5678", None)));
    }

    #[test]
    fn broken_rule_leaves_the_others_working() {
        let (r, problems) = compile(RuleSpec {
            skip_apps: strs(&["keepass"]),
            skip_patterns: vec![pat("fine", None), pat("(typed", None), pat("sk-", None)],
            file_rules: vec![
                file(None, Some("[typed"), &["Work"]),
                file(None, Some("^x"), &["Work"]),
            ],
            ..Default::default()
        });
        assert!(!saved(&r, &clip("x", Some("KeePass.exe"))));
        let notes = Some("notes.exe");
        assert!(saved(&r, &clip("x", notes)));
        assert!(!saved(&r, &clip("a fine day", notes)));
        assert!(!saved(&r, &clip("sk-abc", notes)));
        let group = r.group_for(&clip("x", None), &Source::default());
        assert_eq!(group, Some(strs(&["Work"])));

        let places: Vec<_> = problems
            .iter()
            .map(|p| (p.list, p.at, p.is_privacy()))
            .collect();
        assert_eq!(
            places,
            [
                (RuleList::SkipPatterns, Some(1), true),
                (RuleList::FileRules, Some(0), false),
            ]
        );
        assert_eq!(
            problems[0].to_string(),
            "skip-patterns, rule 2: unclosed group"
        );
        assert!(!format!("{problems:?}").contains("typed"));
    }

    #[test]
    fn oversized_pattern_is_refused() {
        let (_, problems) = compile(RuleSpec {
            skip_patterns: vec![pat(r"(\w+\s*){1000}{1000}", None)],
            ..Default::default()
        });
        assert!(matches!(problems[..], [Problem { at: Some(0), .. }]));
    }

    #[test]
    fn unknown_format_names_are_reported() {
        let of_rule = |only: &[&str], without: &[&str]| {
            let (_, problems) = compile(RuleSpec {
                app_formats: vec![formats("excel", only, without)],
                ..Default::default()
            });
            problems.into_iter().next().map(|p| {
                assert_eq!((p.list, p.at), (RuleList::AppFormats, Some(0)));
                assert!(!p.is_privacy());
                p.reason
            })
        };
        let unknown = Some(Reason::UnknownFormat);
        assert_eq!(of_rule(&["texts"], &[]), unknown);
        assert_eq!(of_rule(&["text", "tiff"], &[]), unknown);
        assert_eq!(of_rule(&[], &["Embed Source"]), unknown);
        assert_eq!(of_rule(&["text/csv"], &[]), unknown);
        assert_eq!(of_rule(&[], &[" "]), Some(Reason::Unfinished));
        for known in [
            "text/*",
            "win:*",
            "Win:Embed Source",
            "mac:com.*",
            "*rtf",
            "*x",
            "w*",
        ] {
            assert_eq!(of_rule(&[], &[known]), None, "{known}");
        }
    }

    #[test]
    fn short_format_names_work() {
        let r = rules(RuleSpec {
            app_formats: vec![
                formats("excel", &["Text", "image"], &[]),
                formats("*", &[], &["rtf", "html", "files"]),
            ],
            ..Default::default()
        });
        let excel = r.before_reading(&from("excel.exe", r"C:\excel.exe"));
        let word = r.before_reading(&from("winword.exe", r"C:\winword.exe"));
        for (format, in_excel) in [
            ("text/plain", true),
            ("image/png", true),
            ("text/html", false),
            ("text/rtf", false),
            ("text/uri-list", false),
        ] {
            assert_eq!(excel.keeps(format), in_excel, "{format}");
            assert_eq!(word.keeps(format), in_excel, "{format}");
        }
        assert!(!excel.keeps("win:x") && word.keeps("win:x"));
    }

    #[test]
    fn unfinished_rules_are_reported() {
        let (_, problems) = compile(RuleSpec {
            skip_patterns: vec![pat("", Some("chrome"))],
            app_formats: vec![formats("", &["text"], &[])],
            file_rules: vec![
                file(None, None, &["Work"]),
                file(Some("code"), None, &[]),
                file(None, Some("x"), &[" "]),
            ],
            ..Default::default()
        });
        let at = |list, at| problem(list, at, Reason::Unfinished);
        assert_eq!(
            problems,
            [
                at(RuleList::SkipPatterns, 0),
                at(RuleList::AppFormats, 0),
                at(RuleList::FileRules, 0),
                at(RuleList::FileRules, 1),
                at(RuleList::FileRules, 2),
            ]
        );
    }

    #[test]
    fn images_ignore_patterns() {
        let image = Capture {
            formats: vec![Format {
                name: "image/png".into(),
                data: b"\x89PNG secret".to_vec(),
            }],
            source_app: None,
            at: 0,
            origin: Origin::default(),
        };
        let r = rules(RuleSpec {
            skip_patterns: vec![pat(".", None)],
            ..Default::default()
        });
        assert!(saved(&r, &image));
    }

    fn raw(data: Vec<u8>) -> Capture {
        Capture {
            formats: vec![Format {
                name: "text/plain".into(),
                data,
            }],
            source_app: None,
            at: 0,
            origin: Origin::default(),
        }
    }

    #[test]
    fn secret_before_invalid_byte_is_caught() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat("sk-abc", None)],
            ..Default::default()
        });
        assert!(!saved(&r, &raw(b"sk-abc\xfftail".to_vec())));
        assert!(saved(&r, &raw(b"nothing\xfftail".to_vec())));
    }

    #[test]
    fn invalid_byte_past_the_limit_does_not_disable_patterns() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat("sk-abc", None)],
            ..Default::default()
        });
        let mut data = b"sk-abc".to_vec();
        data.resize(SCAN_LIMIT, b'a');
        data.push(0xff);
        assert!(is_kept_out(&r, &raw(data)));
    }

    fn is_kept_out(r: &Rules, c: &Capture) -> bool {
        matches!(r.allows(c, &Source::default()), Verdict::No { .. })
    }

    #[test]
    fn character_split_by_the_cut_is_handled() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat("sk-abc", None)],
            ..Default::default()
        });
        let mut data = b"sk-abc".to_vec();
        data.resize(SCAN_LIMIT - 1, b'a');
        data.extend_from_slice("é tail".as_bytes());
        assert!(is_kept_out(&r, &raw(data.clone())));
        let only_tail = rules(RuleSpec {
            skip_patterns: vec![pat("tail", None)],
            ..Default::default()
        });
        assert!(!is_kept_out(&only_tail, &raw(data)));
    }

    #[test]
    fn pattern_keeps_its_spaces() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat(" b", None)],
            ..Default::default()
        });
        assert!(saved(&r, &clip("ab", None)));
        assert!(!saved(&r, &clip("a b", None)));
    }

    #[test]
    fn invalid_utf8_still_gets_app_rules() {
        let mut bad = raw(vec![0xff, 0xfe, b'a']);
        bad.source_app = Some("keepass.exe".into());
        let r = rules(RuleSpec {
            skip_apps: strs(&["keepass"]),
            ..Default::default()
        });
        assert!(!saved(&r, &bad));
    }

    #[test]
    fn only_first_256_kib_is_scanned() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat("needle", None), pat("x", Some("code"))],
            ..Default::default()
        });
        let verdict = |c: &Capture| r.allows(c, &from("a.exe", r"C:\a.exe"));
        let long = "a".repeat(SCAN_LIMIT);
        assert_eq!(verdict(&clip(&long, None)), Verdict::Yes);
        assert_eq!(
            verdict(&clip(&format!("{long}needle"), None)),
            Verdict::Partly
        );
        assert!(is_kept_out(&r, &clip(&format!("needle{long}"), None)));

        let html = format!("<p>{long}</p>needle");
        let rtf = format!(r"{{\rtf1 {long}\par needle}}");
        for long in [
            ("text/html", &*html),
            ("text/rtf", &rtf),
            ("text/uri-list", &html),
        ] {
            assert_eq!(verdict(&copy(&[long])), Verdict::Partly, "{}", long.0);
        }
        let other_app = rules(RuleSpec {
            skip_patterns: vec![pat("x", Some("code"))],
            ..Default::default()
        });
        let verdict = other_app.allows(&copy(&[("text/html", &html)]), &from("a.exe", r"C:\a.exe"));
        assert_eq!(verdict, Verdict::Yes);
    }

    #[test]
    fn a_copy_that_holds_only_unknown_formats_was_not_checked() {
        let patterns = rules(RuleSpec {
            skip_patterns: vec![pat("needle", None)],
            ..Default::default()
        });
        let verdict = |r: &Rules, formats: &[(&str, &str)]| {
            r.allows(&copy(formats), &from("a.exe", r"C:\a.exe"))
        };
        let other = ("win:Other", "needle");
        assert_eq!(verdict(&patterns, &[other]), Verdict::Partly);
        assert_eq!(verdict(&rules(RuleSpec::default()), &[other]), Verdict::Yes);
        // A picture has no text, and what comes beside a text is never checked.
        for known in [
            ("image/png", "1"),
            ("text/plain", "x"),
            ("text/html", "<img>"),
        ] {
            assert_eq!(verdict(&patterns, &[known, other]), Verdict::Yes);
        }
        assert_eq!(verdict(&patterns, &[("win:Other", "")]), Verdict::Yes);
    }

    #[test]
    fn accents_match_however_they_are_written() {
        let (one, two) = ("Schl\u{fc}ssel", "Schlu\u{308}ssel");
        for (rule, text) in [(one, two), (two, one)] {
            let r = rules(RuleSpec {
                skip_apps: strs(&[rule]),
                ..Default::default()
            });
            assert!(!saved(&r, &clip("x", Some(text))));
            let r = rules(RuleSpec {
                skip_windows: strs(&[rule]),
                skip_patterns: vec![pat(rule, None)],
                ..Default::default()
            });
            let title = Source {
                window_title: Seen::Text(text.into()),
                ..Default::default()
            };
            assert_ne!(r.before_reading(&title), Wanted::All);
            let c = clip(&format!("ein {text}"), None);
            assert!(is_kept_out(&r, &c));
            let html = format!("<p>{text}");
            assert!(is_kept_out(&r, &copy(&[("text/html", &html)])));
            // Places are those of the copy, which has the accent in one letter.
            let place = (text == one).then_some(4..4 + one.len());
            let found = r.explain(&c, &Source::default());
            assert_eq!(found[0].part, RulePart::Text(place));
        }
    }

    #[test]
    fn plain_text_and_html_are_judged_alike() {
        let kept_out = |pattern: &str, text: &str| {
            let r = rules(RuleSpec {
                skip_patterns: vec![pat(pattern, None)],
                ..Default::default()
            });
            let html = copy(&[("text/html", text)]);
            [clip(text, None), html].map(|c| is_kept_out(&r, &c))
        };
        for (pattern, text) in [
            ("hunter2", "hun\u{200b}ter2"),
            ("hunter2", "hun\u{ad}ter2"),
            ("hunter2", "\u{2068}hun\u{2060}ter2\u{2069}"),
            ("my key", "my\u{a0}key"),
            ("mot de passe :", "mot de\u{a0}passe\u{202f}: x"),
            ("mot de\u{a0}passe", "mot de passe"),
            ("123-45", "123\u{2011}45"),
            ("hunter2", "hun\u{fe0f}ter2"),
            ("mot de\u{a0}passe", "mot de\u{a0}passe"),
            ("hun\u{200b}ter2", "hunter2"),
            ("Schlu\u{308}ssel", "Schlu\u{200b}\u{308}ssel"),
        ] {
            assert_eq!(kept_out(pattern, text), [true; 2], "{pattern:?} {text:?}");
        }
        // Some look for the hidden letters themselves.
        for pattern in [
            r"\x{200B}",
            "[\u{200b}\u{feff}]",
            "(\u{200b}|\u{feff})",
            "[^ -~]",
            r"\u{200B}",
            r"\U{200B}",
            r"\p{Cf}",
            r"a\P{L}b",
            "[[:^ascii:]]",
            r"[\W&&\S]",
            r"[\W--\s]",
        ] {
            assert!(kept_out(pattern, "a\u{200b}b")[0], "{pattern:?}");
            assert!(!kept_out(pattern, "ab")[0], "{pattern:?}");
        }

        let r = rules(RuleSpec {
            skip_patterns: vec![pat("hun\u{ad}ter2", None)],
            ..Default::default()
        });
        let part = |text: &str| {
            let found = r.explain(&clip(text, None), &Source::default());
            found.into_iter().next().map(|m| m.part)
        };
        let place = Some(RulePart::Text(Some(3..10)));
        assert_eq!(part("a\u{a0}hunter2"), place);
        assert_eq!(part("hun\u{200b}ter2"), Some(RulePart::Text(None)));
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn path_rule_needs_the_whole_path() {
        let skips = |rule: &str, path: &str| {
            let r = rules(RuleSpec {
                skip_apps: strs(&[rule]),
                ..Default::default()
            });
            let s = from("KeePass.exe", path);
            r.before_reading(&s) != Wanted::All
        };
        let path = r"C:\Program Files\KeePass\KeePass.exe";
        assert!(skips(r"c:\program files\keepass\keepass.exe", path));
        assert!(skips("C:/Program Files/KeePass/KeePass", path));
        assert!(skips(r"C:\\Program Files\\KeePass\\*", path));
        assert!(skips(r"*\keepass.exe", path));
        assert!(skips(r"\\server\apps\*", r"\\server\apps\KeePass.exe"));
        assert!(skips(&format!("\"{path}\""), path));
        // As copied from the properties of a file.
        assert!(skips(&format!("\u{202a}{path}"), path));
        assert!(!skips(r"D:\Program Files\KeePass\KeePass.exe", path));
        assert!(!skips(r"C:\Program Files\KeePass\KeePas", path));
        assert!(skips("keepass", path));
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn folder_covers_what_is_inside() {
        let skips = |rule: &str, path: &str| {
            let r = rules(RuleSpec {
                skip_apps: strs(&[rule]),
                ..Default::default()
            });
            r.before_reading(&from("KeePass.exe", path)) != Wanted::All
        };
        let path = r"C:\Program Files\KeePass\KeePass.exe";
        for folder in [
            r"C:\Program Files\KeePass",
            r"C:\Program Files\KeePass\",
            "c:/program files/",
            r"C:\",
            r"*\keepass",
        ] {
            assert!(skips(folder, path), "{folder}");
        }
        assert!(!skips(r"C:\Program Files\KeeP", path));
        assert!(!skips(r"C:\Program", path));

        let long = r"\\?\C:\Program Files\KeePass\KeePass.exe";
        assert!(skips(long, path) && skips(path, long) && skips(long, long));
        let shared = r"\\server\apps\KeePass.exe";
        assert!(skips(r"\\?\UNC\server\apps", shared));
        assert!(skips(shared, r"\\?\unc\server\apps\KeePass.exe"));
    }

    #[test]
    fn mac_app_can_be_written_with_its_ending() {
        let skips = |rule: &str, s: &Source| {
            let r = rules(RuleSpec {
                skip_apps: strs(&[rule]),
                ..Default::default()
            });
            r.before_reading(s) != Wanted::All
        };
        let known = from("KeePassXC", "org.keepassxc.keepassxc");
        let only_identifier = Source {
            program: None,
            ..known.clone()
        };
        for rule in ["KeePassXC.app", "KeePassXC.exe", "KeePassXC", "keepass*"] {
            assert!(skips(rule, &known), "{rule}");
            assert!(skips(rule, &only_identifier), "{rule}");
        }
        assert!(skips(
            "notes.app",
            &from("Notes.app.exe", r"C:\Notes.app.exe")
        ));
        assert!(skips("Notes.app", &from("Notes.exe", r"C:\Notes.exe")));
        // The end of an identifier is no name when the app has another one.
        assert!(!skips("desktop", &from("Docker", "com.docker.desktop")));
    }

    #[test]
    fn path_rule_without_a_known_path_does_not_match() {
        let (r, problems) = compile(RuleSpec {
            skip_apps: strs(&[r"*\keepass.exe"]),
            ..Default::default()
        });
        let on_mac = cfg!(target_os = "macos");
        let expected = on_mac.then(|| problem(RuleList::SkipApps, 0, Reason::NoPathsOnMac));
        assert_eq!(problems, Vec::from_iter(expected));
        assert!(saved(&r, &clip("x", Some("keepass.exe"))));
        let mac = from("KeePassXC", "org.keepassxc.keepassxc");
        assert_eq!(r.before_reading(&mac), Wanted::All);
    }

    #[test]
    fn mac_app_goes_by_name_and_identifier() {
        let s = from("1Password", "com.1password.1password");
        for rule in ["1password", "com.1password.*"] {
            let r = rules(RuleSpec {
                skip_apps: strs(&[rule]),
                ..Default::default()
            });
            assert_eq!(r.before_reading(&s), Wanted::Nothing { rule: rule.into() });
        }
    }

    #[test]
    fn app_list_goes_by_name_and_identifier() {
        let desktop = app("Microsoft Remote Desktop", "com.microsoft.rdc.macos");
        for entry in ["microsoft remote desktop.app", "com.microsoft.rdc.*"] {
            let (list, unusable) = AppList::new(&strs(&["", entry]));
            assert!(unusable.is_empty() && list.has(&desktop), "{entry}");
            assert!(!list.has(&app("Notes", "com.apple.Notes")));
            assert!(!list.has(&App::default()));
        }
        let (list, unusable) = AppList::new(&strs(&["notes", "\"\""]));
        assert_eq!(unusable, [(1, Reason::NamesNoApp)]);
        assert!(list.has(&app("Notes", "com.apple.Notes")));
    }

    #[test]
    fn app_list_says_when_too_little_is_known() {
        let folder = if cfg!(target_os = "macos") {
            "com.example.notes"
        } else {
            r"C:\Apps\Notes"
        };
        let only_name = App {
            program: Some("other".into()),
            path: None,
        };
        let only_identifier = App {
            program: None,
            path: Some("org.whispersystems.signal-desktop".into()),
        };
        for (entry, app, unsure) in [
            ("signal", &only_identifier, true),
            ("signal", &only_name, false),
            ("org.whispersystems.*", &only_identifier, false),
            ("org.whispersystems.*", &only_name, true),
            (folder, &only_name, true),
            (folder, &app("other", r"D:\other.exe"), false),
            ("signal", &App::default(), true),
        ] {
            let (list, _) = AppList::new(&strs(&[entry]));
            assert_eq!(list.cannot_tell(app), unsure, "{entry}");
        }
        assert!(!AppList::new(&[]).0.cannot_tell(&App::default()));
    }

    #[test]
    fn title_is_asked_for_only_with_a_title_rule() {
        let r = rules(RuleSpec {
            skip_apps: strs(&["keepass"]),
            skip_patterns: vec![pat("secret", None)],
            ..Default::default()
        });
        assert!(!r.needs_title() && !r.needs_address());
        let title = rules(RuleSpec {
            skip_windows: strs(&["private"]),
            ..Default::default()
        });
        assert!(title.needs_title() && !title.needs_address());
        let page = rules(RuleSpec {
            skip_pages: strs(&["example.com"]),
            ..Default::default()
        });
        assert!(page.needs_address() && !page.needs_title());
    }

    #[test]
    fn title_rule_is_found_anywhere_in_the_title() {
        let skips = |rule: &str, title: &str| {
            let r = rules(RuleSpec {
                skip_windows: strs(&[rule]),
                ..Default::default()
            });
            let s = Source {
                window_title: Seen::Text(title.into()),
                ..Default::default()
            };
            r.before_reading(&s) != Wanted::All && r.allows(&clip("x", None), &s) != Verdict::Yes
        };
        assert!(skips("private browsing", "News - Private Browsing"));
        assert!(skips("Tresor*Übersicht", "Mein Tresor: übersicht (2)"));
        assert!(skips(
            "InPrivate - Microsoft Edge",
            "News - InPrivate - Microsoft\u{200b}\u{a0}Edge"
        ));
        assert!(skips("a - b", "\u{2068}a\u{2069} -\u{2060} b"));
        assert!(skips("e-mail", "My E\u{2011}Mail"));
        assert!(skips("Großbank", "GROSSBANK") && skips("GROSSBANK", "Großbank"));
        for rule in ["iş bankası", "İş Bankası", "İŞ BANKASI"] {
            assert!(skips(rule, "Giriş - İş Bankası"), "{rule}");
        }
        assert!(!skips("private browsing", "Private notes"));
    }

    #[test]
    fn address_rule_without_an_address_does_not_match() {
        let r = rules(RuleSpec {
            skip_pages: strs(&["bank.example/*", "*"]),
            ..Default::default()
        });
        let mut s = Source::default();
        assert_eq!(r.before_reading(&s), Wanted::All);
        assert_eq!(r.allows(&clip("bank.example/", None), &s), Verdict::Yes);
        s.page_address = Seen::Text("https://www.Bank.example/account?id=1".into());
        let rule = "bank.example/*".to_string();
        assert_eq!(r.before_reading(&s), Wanted::Nothing { rule: rule.clone() });
        assert_eq!(r.allows(&clip("x", None), &s), Verdict::No { rule });
    }

    #[test]
    fn address_rule_can_be_written_as_the_browser_shows_it() {
        let skips = |rule: &str, address: &str| {
            let r = rules(RuleSpec {
                skip_pages: strs(&[rule]),
                ..Default::default()
            });
            let s = Source {
                page_address: Seen::Text(address.into()),
                ..Default::default()
            };
            r.before_reading(&s) != Wanted::All
        };
        for (rule, address) in [
            ("bücher.example", "https://xn--bcher-kva.example/"),
            ("BÜCHER.example/*", "https://www.xn--bcher-kva.example/a"),
            ("xn--bcher-kva.example", "https://xn--bcher-kva.example/"),
            ("xn--bcher-kva.example", "https://bücher.example/"),
            ("wiki/Schlüssel", "https://a.example/wiki/Schl%C3%BCssel"),
            (
                "wiki/Schl%c3%bcssel",
                "https://a.example/wiki/Schl%C3%BCssel",
            ),
            ("wiki/Schl%C3%BCssel", "https://a.example/wiki/Schlüssel"),
            ("my bank", "https://a.example/my%20bank"),
            (
                "bücher.example/my%20bank",
                "https://xn--bcher-kva.example/my%20bank",
            ),
        ] {
            assert!(skips(rule, address), "{rule} {address}");
            assert!(!skips(rule, "https://bucher.example/wiki/mybank"), "{rule}");
        }
    }

    #[test]
    fn guessed_source_is_marked_in_explain() {
        let r = rules(RuleSpec {
            skip_apps: strs(&["chrome"]),
            only_apps: strs(&["code", "word"]),
            skip_windows: strs(&["inbox"]),
            skip_pages: strs(&["mail"]),
            skip_patterns: vec![pat("sk-", None), pat("-a", Some("chrome"))],
            app_formats: vec![formats("chr*", &["text/plain"], &[])],
            file_rules: vec![file(None, Some("abc"), &["Keys"])],
        });
        let mut s = Source {
            window_title: Seen::Text("Inbox".into()),
            page_address: Seen::Text("https://mail.example/".into()),
            guessed: true,
            ..from("chrome.exe", r"C:\chrome.exe")
        };
        let of = |rule: &str, part, guessed| Matched {
            rule: rule.into(),
            effect: RuleEffect::LeaveOut,
            part,
            guessed,
        };
        let c = clip("key sk-abc", None);
        assert_eq!(
            r.explain(&c, &s),
            [
                of("chrome", RulePart::Program, true),
                of("code, word", RulePart::OtherApp, true),
                of("inbox", RulePart::Title, true),
                of("mail", RulePart::Address, false),
                of("sk-", RulePart::Text(Some(4..7)), false),
                of("-a", RulePart::Text(Some(6..8)), true),
                Matched {
                    effect: RuleEffect::ChooseFormats,
                    ..of("chr*", RulePart::Program, true)
                },
                Matched {
                    effect: RuleEffect::File,
                    ..of("abc", RulePart::Text(Some(7..10)), false)
                },
            ]
        );
        s.guessed = false;
        assert!(r.explain(&c, &s).iter().all(|m| !m.guessed));
        assert_eq!(
            r.allows(&c, &s),
            Verdict::No {
                rule: "chrome".into()
            }
        );
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn rule_that_never_matches_says_so() {
        let (r, problems) = compile(RuleSpec {
            skip_apps: strs(&[r"KeePass\*.exe", "keepass"]),
            only_apps: strs(&["/Applications/Notes.app", r"%APPDATA%\x.exe", r"c*\x.exe"]),
            skip_windows: strs(&["*"]),
            skip_pages: strs(&[
                "chrome-extension://*",
                "*-extension://*",
                "view-source:http://a",
                " About:blank",
                "https://bank.example/*",
                "*://bank.example",
                "http*://bank.example",
                "archive.example/*/https://bank.example",
            ]),
            skip_patterns: vec![pat(r"a[^\s\S]", None), pat("a", Some(r"\a.exe"))],
            file_rules: vec![file(Some(r"a\b"), None, &["Work"])],
            ..Default::default()
        });
        assert_eq!(
            problems,
            [
                problem(RuleList::SkipApps, 0, Reason::NotAFullPath),
                problem(RuleList::OnlyApps, 0, Reason::NotAFullPath),
                problem(RuleList::OnlyApps, 1, Reason::NotAFullPath),
                problem(RuleList::SkipPages, 0, Reason::NotAWebAddress),
                problem(RuleList::SkipPages, 1, Reason::NotAWebAddress),
                problem(RuleList::SkipPages, 2, Reason::NotAWebAddress),
                problem(RuleList::SkipPages, 3, Reason::NotAWebAddress),
                problem(RuleList::SkipPatterns, 0, Reason::FitsNothing),
                problem(RuleList::SkipPatterns, 1, Reason::NotAFullPath),
                problem(RuleList::FileRules, 0, Reason::NotAFullPath),
            ]
        );
        assert!(!saved(&r, &clip("x", Some("keepass.exe"))));
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn app_that_no_program_can_be_says_so() {
        for (rule, reason) in [
            (r"C:\PROGRA~1\KeePass", Some(Reason::ShortPath)),
            ("KEEPAS~1.EXE", Some(Reason::ShortPath)),
            (r"C:\Program Files\Bitwarden_1.0~x\*", None),
            (r"C:\Apps\app-4.1.0\a.exe", None),
            ("C:", Some(Reason::NotAFullPath)),
            ("C:keepass.exe", Some(Reason::NotAFullPath)),
            (r"\\.\C:\Apps\a.exe", None),
            (r"\\.\pipe\a", Some(Reason::NotAFullPath)),
            (r"C:\Apps\a.exe --hidden", Some(Reason::HasArguments)),
            ("\"C:\\Apps\\a\" \"C:\\b.kdbx\"", Some(Reason::HasArguments)),
            ("keepass.EXE /x", Some(Reason::HasArguments)),
        ] {
            let (_, problems) = compile(RuleSpec {
                skip_apps: strs(&[rule]),
                ..Default::default()
            });
            let expected = reason.map(|reason| problem(RuleList::SkipApps, 0, reason));
            assert_eq!(problems, Vec::from_iter(expected), "{rule}");
        }
        let r = rules(RuleSpec {
            skip_apps: strs(&[r"\\.\C:\Apps\a.exe"]),
            ..Default::default()
        });
        assert_ne!(
            r.before_reading(&from("a.exe", r"C:\Apps\a.exe")),
            Wanted::All
        );
        // What the sentence offers for a name that has a tilde.
        assert!(Reason::ShortPath.to_string().contains("? for the ~"));
        let r = rules(RuleSpec {
            skip_apps: strs(&[r"C:\foo?2\a.exe"]),
            ..Default::default()
        });
        assert_ne!(
            r.before_reading(&from("a.exe", r"C:\foo~2\a.exe")),
            Wanted::All
        );
    }

    #[test]
    fn pattern_that_fits_every_text_says_so() {
        for (pattern, fits_all) in [
            ("hunter2|", true),
            (".*", true),
            ("x?", true),
            (r"(?s)^.*$", true),
            (r"^\s*$", false),
            ("(?m)^$", false),
            ("^.{0,20}$", false),
            (r"^\d*$", false),
            (r"^\s*$|\d{6}", false),
            (r"^\s*$|[^\x00-\x7f]", false),
            ("^$|.{500}", false),
            (".+", false),
        ] {
            let (_, problems) = compile(RuleSpec {
                skip_patterns: vec![pat(pattern, None)],
                file_rules: vec![file(None, Some(pattern), &["All"])],
                ..Default::default()
            });
            let expected =
                fits_all.then(|| problem(RuleList::SkipPatterns, 0, Reason::FitsEverything));
            assert_eq!(problems, Vec::from_iter(expected), "{pattern}");
        }
    }

    #[test]
    fn page_rule_says_that_it_never_matches() {
        let problems = |rule: &str| {
            let (_, problems) = compile(RuleSpec {
                skip_pages: strs(&[rule]),
                ..Default::default()
            });
            problems
        };
        for rule in [
            "ann@bank.example",
            "ann@bank.example/a",
            "https://ann@bank.example",
            "*://ann:x@bank.example/",
            "data:text/html",
            "Chrome:settings",
            "javascript:*",
            r"https:\\bank.example",
            "https:bank.example",
        ] {
            let expected = problem(RuleList::SkipPages, 0, Reason::NotAWebAddress);
            assert_eq!(problems(rule), [expected], "{rule}");
        }
        for rule in [
            "@ann",
            "*@ann",
            "social.example/@ann",
            "https://social.example/@ann",
            "https://a.example#a@b",
            "a.example?to=ann@b.example",
            "localhost:8080",
            "bank.example:8443/a",
            "Special:Search",
            "File:Keys.txt",
            "https:*",
            "http:",
        ] {
            assert_eq!(problems(rule), [], "{rule}");
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn path_rule_says_that_it_never_matches_on_macos() {
        let (_, problems) = compile(RuleSpec {
            skip_apps: strs(&["/Applications/Notes.app", "notes"]),
            ..Default::default()
        });
        let path = problem(RuleList::SkipApps, 0, Reason::NoPathsOnMac);
        assert_eq!(problems, [path]);
    }

    #[test]
    fn text_only_app_wants_only_text() {
        let r = rules(RuleSpec {
            skip_apps: strs(&["keepass"]),
            app_formats: vec![
                formats("excel", &["text/plain"], &[]),
                formats("excel", &[], &["text/html"]),
                formats("outlook", &["text/*", "win:*"], &["html", "win:Link*"]),
                formats("*", &[], &["Text/RTF ", "win:*"]),
            ],
            ..Default::default()
        });
        let wants = |app: &str| r.before_reading(&from(app, r"C:\app.exe"));
        let offered = [
            "text/html",
            "text/plain",
            "text/rtf",
            "win:Embed Source",
            "win:Link Source",
            "image/png",
        ];
        let reads = |app: &str| wants(app).reads(&offered);

        assert_eq!(reads("EXCEL.EXE"), ["text/plain"]);
        assert_eq!(
            reads("outlook.exe"),
            ["text/plain", "text/rtf", "win:Embed Source"]
        );
        assert_eq!(
            reads("winword.exe"),
            ["text/html", "text/plain", "image/png"]
        );
        assert!(wants("winword.exe").keeps("mac:com.example"));
        assert!(reads("keepass.exe").is_empty());
        assert_eq!(Wanted::All.reads(&offered), offered);
    }

    fn copy(formats: &[(&str, &str)]) -> Capture {
        let formats = formats.iter().map(|(name, data)| Format {
            name: name.to_string(),
            data: data.as_bytes().to_vec(),
        });
        Capture {
            formats: formats.collect(),
            source_app: None,
            at: 0,
            origin: Origin::default(),
        }
    }

    #[test]
    fn pattern_sees_text_that_a_formats_rule_leaves_out() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat("hunter2", None), pat("other", Some("word"))],
            app_formats: vec![
                formats("chrome", &["html"], &[]),
                formats("edge", &[], &["text"]),
                formats("excel", &["image"], &[]),
            ],
            ..Default::default()
        });
        // What the clipboard has, and what is left of it for `allows`.
        let judged = |app: &str, offered: &[(&str, &str)]| {
            let s = from(app, r"C:\app.exe");
            let wanted = r.before_reading(&s);
            let names: Vec<&str> = offered.iter().map(|(name, _)| *name).collect();
            let read = wanted.reads(&names);
            let mut c = copy(offered);
            c.formats.retain(|f| read.contains(&f.name.as_str()));
            let verdict = r.allows(&c, &s);
            c.formats.retain(|f| wanted.keeps(&f.name));
            let kept: Vec<String> = c.formats.into_iter().map(|f| f.name).collect();
            (verdict == Verdict::Yes, kept)
        };
        let secret = [
            ("text/plain", "hunter2"),
            ("text/html", "hunter<b>2</b>"),
            ("image/png", ""),
        ];
        let blank = [("text/plain", " \u{fffc}"), secret[1], secret[2]];
        let harmless = [("text/plain", "x"), ("text/html", "x"), ("image/png", "")];
        for (app, kept) in [
            ("chrome.exe", vec!["text/html"]),
            ("edge.exe", vec!["text/html", "image/png"]),
            ("excel.exe", vec!["image/png"]),
        ] {
            assert!(!judged(app, &secret).0, "{app}");
            assert!(!judged(app, &secret[1..]).0, "{app}");
            assert!(!judged(app, &blank).0, "{app}");
            assert_eq!(judged(app, &harmless), (true, strs(&kept)), "{app}");
        }

        let excel = r.before_reading(&from("excel.exe", r"C:\excel.exe"));
        let offered = ["text/plain", "text/html", "text/rtf", "image/png", "win:x"];
        assert_eq!(excel.reads(&offered), offered[..4]);
        let items = ["text/html", "mac:public.html#2", "image/png", "mac:x#2"];
        assert_eq!(excel.reads(&items), items[..3]);
        let word_only = rules(RuleSpec {
            skip_patterns: vec![pat("other", Some("word"))],
            app_formats: vec![formats("excel", &["image"], &[])],
            ..Default::default()
        });
        let excel = word_only.before_reading(&from("excel.exe", r"C:\excel.exe"));
        assert_eq!(excel.reads(&offered), ["image/png"]);
    }

    #[test]
    fn pattern_sees_copies_without_plain_text() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat("^hunter2$", None), pat(r"old key\.txt", None)],
            file_rules: vec![file(None, Some("^fine$"), &["Work"])],
            ..Default::default()
        });
        let verdict = |formats: &[(&str, &str)]| r.allows(&copy(formats), &Source::default());
        let html = ("text/html", "<p>hun<b>t</b>er&#50;</p>");
        let rtf = ("text/rtf", r"{\rtf1 hun{\b t}er\'32\par}");
        let rule = "^hunter2$".to_string();
        let no = Verdict::No { rule: rule.clone() };
        for secret in [
            &[html][..],
            &[rtf],
            &[("text/plain", ""), html],
            &[("text/plain", " \r\n"), rtf],
            &[("text/plain", "\u{fffc}"), html],
            &[("text/plain", "\u{200b}\u{a0}\u{feff}\n"), html],
            &[("text/plain", "\0"), html],
            &[("text/html", "<img>"), rtf],
            &[("text/html", "<p>x"), ("mac:public.html#2", html.1)],
            &[("text/rtf", r"{\rtf1 x}"), ("mac:public.rtf#3", rtf.1)],
            &[("image/png", ""), html],
        ] {
            assert_eq!(verdict(secret), no, "{secret:?}");
        }
        let files = (
            "text/uri-list",
            "file:///C:/a.txt\r\nfile:///C:/old%20key.txt\r\n",
        );
        assert_ne!(verdict(&[files]), Verdict::Yes);
        let hidden = ("text/uri-list", "file:///C:/old%C2%A0key.txt");
        assert_ne!(verdict(&[hidden]), Verdict::Yes);

        // The text is not known, so it could be the one to keep out.
        let unknown = Verdict::Unreadable { rule };
        assert_eq!(verdict(&[("text/html", "x &unheard; y")]), unknown);
        assert_eq!(verdict(&[("text/rtf", "x")]), unknown);

        let fine = [("text/html", "<i>fine</i>")];
        assert_eq!(verdict(&fine), Verdict::Yes);
        let group = r.group_for(&copy(&fine), &Source::default());
        assert_eq!(group, Some(strs(&["Work"])));
        for harmless in [
            &[("text/html", ""), ("image/png", "x")][..],
            &[("text/plain", "fine"), ("text/rtf", "x")],
            &[],
        ] {
            assert_eq!(verdict(harmless), Verdict::Yes, "{harmless:?}");
        }
        let unseen = [("win:x", "hunter2"), ("mac:public.url#2", "hunter2")];
        assert_eq!(verdict(&unseen), Verdict::Partly);
    }

    #[test]
    fn text_from_html_has_no_place_in_the_copy() {
        let r = rules(RuleSpec {
            skip_patterns: vec![pat("hunter2", None)],
            ..Default::default()
        });
        let parts = |formats: &[(&str, &str)]| -> Vec<RulePart> {
            let found = r.explain(&copy(formats), &Source::default());
            found.into_iter().map(|m| m.part).collect()
        };
        let html = ("text/html", "<p>hunter2</p>");
        assert_eq!(parts(&[html]), [RulePart::Text(None)]);
        assert_eq!(
            parts(&[("text/plain", "a hunter2"), html]),
            [RulePart::Text(Some(2..9))]
        );
        assert_eq!(parts(&[("text/html", "<p")]), [RulePart::Unreadable]);
    }

    #[test]
    fn file_rule_names_a_group() {
        let r = rules(RuleSpec {
            file_rules: vec![
                file(Some("code"), Some("^fn "), &["Work", " Snippets"]),
                file(Some("code"), None, &["Work"]),
                file(None, Some("^https://"), &["Links"]),
            ],
            ..Default::default()
        });
        let group = |text: &str, app: &str| {
            let c = clip(text, None);
            let s = from(app, r"C:\app.exe");
            assert_eq!(r.allows(&c, &s), Verdict::Yes);
            r.group_for(&c, &s)
        };
        let named = |names: &[&str]| Some(strs(names));
        assert_eq!(group("fn main", "Code.exe"), named(&["Work", "Snippets"]));
        assert_eq!(group("https://a", "Code.exe"), named(&["Work"]));
        assert_eq!(group("https://a", "chrome.exe"), named(&["Links"]));
        assert_eq!(group("fn main", "chrome.exe"), None);

        let image = Capture {
            formats: Vec::new(),
            ..clip("", None)
        };
        let code = from("Code.exe", r"C:\app.exe");
        assert_eq!(r.group_for(&image, &code), named(&["Work"]));
        assert_eq!(r.group_for(&image, &Source::default()), None);
    }

    const HOSTILE: &str = "(a|aa|aaa|aaaa){1,1000}b";
    const ORDINARY: [&str; 10] = [
        r"\b(?:\d[ -]?){13,16}\b",
        r"sk-[a-zA-Z0-9]{20,}",
        r"(?i)password\s*[:=]",
        r"^[A-Z]{2}\d{2}[A-Z0-9 ]{11,30}$",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
        r"[\w.+-]+@example\.com",
        r"eyJ[\w-]+\.[\w-]+\.[\w-]+",
        r"\b\d{3}-\d{2}-\d{4}\b",
        r"(?m)^secret",
        r"ghp_\w{36}",
    ];

    #[test]
    fn patterns_share_their_memory() {
        let many = |patterns: &[&str], count: usize| -> Vec<PatternSpec> {
            let patterns = patterns.iter().cycle().take(count);
            patterns.map(|p| pat(p, None)).collect()
        };
        let ordinary = RuleSpec {
            skip_patterns: many(&ORDINARY, 100),
            ..Default::default()
        };
        let within = |room: usize, spec: &RuleSpec| {
            let clock = Clock::until(Instant::now() + Duration::from_secs(60));
            Rules::compile_within(Left { room, clock }, spec)
        };
        assert_eq!(within(MEMORY_LIMIT / 2, &ordinary).1, []);

        let secret = "x".repeat(16_000);
        let (r, problems) = Rules::compile(&RuleSpec {
            skip_patterns: many(&["first", &secret], 200),
            file_rules: vec![file(None, Some("last"), &["Work"])],
            ..Default::default()
        });
        let beyond = |p: &&Problem| p.list == RuleList::SkipPatterns;
        let left_out: Vec<_> = problems.iter().filter(beyond).collect();
        assert_eq!(left_out.len() + r.patterns.len(), 200);
        assert!(r.patterns.len() > 20 && left_out.len() > 20);
        assert_eq!(left_out[0].at, Some(r.patterns.len()));
        assert!(left_out[0].is_privacy());
        // The rules after them get nothing, either.
        let last = problem(RuleList::FileRules, 0, Reason::TooMuchMemory);
        assert_eq!(problems.last(), Some(&last));
        assert!(problems.iter().all(|p| p.reason == Reason::TooMuchMemory));

        // Finding out that one is too large takes memory and time as well. One that
        // is only written wrong takes nothing.
        let reasons = |pattern: &str| -> Vec<bool> {
            let spec = RuleSpec {
                skip_patterns: many(&[pattern], 5),
                ..Default::default()
            };
            let (_, problems) = within(3 << 20, &spec);
            let reasons = problems.into_iter().map(|p| p.reason);
            reasons.map(|r| r == Reason::TooMuchMemory).collect()
        };
        assert_eq!(reasons(r"\w{1000}"), [false, false, false, true, true]);
        assert_eq!(reasons("("), [false; 5]);
    }

    #[test]
    fn patterns_share_the_time_to_find_out_what_they_fit() {
        let slow = pat(r"(?s)^(?:(?:.?){20})*$", None);
        let started = Instant::now();
        Rules::compile(&RuleSpec {
            skip_patterns: vec![slow; 60],
            ..Default::default()
        });
        assert!(started.elapsed() < Duration::from_secs(10));

        // Nobody is told about this one, but it still lets nothing through.
        let late = Left {
            room: MEMORY_LIMIT,
            clock: Clock::until(Instant::now()),
        };
        let spec = RuleSpec {
            skip_patterns: vec![pat(".*", None)],
            ..Default::default()
        };
        let (r, problems) = Rules::compile_within(late, &spec);
        assert_eq!(problems, []);
        assert!(!r.allows_text("a", &App::default()));
    }

    #[test]
    fn copy_that_cannot_be_judged_in_time_is_refused() {
        let spec = RuleSpec {
            skip_patterns: vec![pat("first", None), pat("second", None)],
            ..Default::default()
        };
        let limited = |time| Rules {
            time,
            ..Rules::compile(&spec).0
        };
        let s = Source::default();
        let page = "<p>x".repeat(5000);
        for c in [
            clip("x", None),
            copy(&[("text/html", "<p>x")]),
            copy(&[("text/html", &page)]),
        ] {
            let rule = "first".to_string();
            let verdict = limited(Duration::ZERO).allows(&c, &s);
            assert!(verdict == Verdict::Stopped { rule });
            let found = limited(Duration::ZERO).explain(&c, &s);
            assert!(found.iter().all(|m| m.part == RulePart::Stopped));
            assert_eq!(found.len(), 2);
            assert_eq!(
                limited(Duration::from_secs(60)).allows(&c, &s),
                Verdict::Yes
            );
        }
        assert_eq!(Rules::compile(&spec).0.time, Duration::from_millis(250));
    }

    #[test]
    fn slow_pattern_is_stopped_and_counts_as_a_match() {
        let c = clip(&"a".repeat(SCAN_LIMIT), None);
        let s = Source::default();
        let (r, _) = Rules::compile(&RuleSpec {
            skip_patterns: vec![pat(HOSTILE, None), pat("^a", None)],
            file_rules: vec![
                file(None, Some(HOSTILE), &["Slow"]),
                file(None, Some("^a"), &["Work"]),
            ],
            ..Default::default()
        });
        let time = Duration::from_millis(100);
        let r = Rules { time, ..r };
        let started = Instant::now();
        let rule = HOSTILE.to_string();
        assert_eq!(r.allows(&c, &s), Verdict::Stopped { rule });
        assert_eq!(r.group_for(&c, &s), None);
        // The limit is a tenth of this, but the machine may be busy.
        assert!(started.elapsed() < Duration::from_secs(1));

        let found = r.explain(&c, &s);
        let stopped = |m: &Matched| m.part == RulePart::Stopped;
        assert_eq!(
            found.iter().map(stopped).collect::<Vec<_>>(),
            [true, false, true, false]
        );
    }

    #[test]
    fn pattern_with_anchor_quote_and_umlaut_matches() {
        let place = |pattern: &str, text: &str| {
            let r = rules(RuleSpec {
                skip_patterns: vec![pat(pattern, None)],
                ..Default::default()
            });
            let c = clip(text, None);
            let found = r.explain(&c, &Source::default());
            assert_eq!(saved(&r, &c), found.is_empty());
            found.first().map(|m| match &m.part {
                RulePart::Text(Some(range)) => text[range.clone()].to_string(),
                part => panic!("{part:?}"),
            })
        };
        let found = |text: &str| Some(text.to_string());
        let quoted = "\"Schlüssel: geheim\"";
        for end in ["", "\n", "\r\n"] {
            let text = format!("{quoted}{end}");
            assert_eq!(place("^\"Schlüssel: .+\"$", &text), found(quoted));
        }
        assert_eq!(place("^\"Schlüssel", "ein \"Schlüssel"), None);
        assert_eq!(place("(?i)SCHLÜSSEL$", "ein Schlüssel"), found("Schlüssel"));
        assert_eq!(place("(?m)^geheim$", "ä\r\ngeheim\r\nö"), found("geheim"));
        assert_eq!(place("(?x) \\d+ # number", "nr 12"), found("12"));
        assert_eq!(place("(ü)(b)", "\u{e000}über üb"), found("üb"));
    }

    #[test]
    #[ignore = "timing, run it in release: cargo test --release -p hoardling-core -- --ignored --nocapture rule_time"]
    fn rule_time() {
        let prose = "Mail a.b@c.de or see https://a.com/p?id=1 on 25/12/2026, costs 12.50.\n";
        let prose = prose.repeat(SCAN_LIMIT / prose.len() + 1);
        let mut cases: Vec<(&str, &[&str], &str)> = vec![("all ten", &ORDINARY, &prose)];
        cases.extend(
            ORDINARY
                .iter()
                .map(|p| (*p, std::slice::from_ref(p), &prose[..])),
        );
        let long_run = "a".repeat(SCAN_LIMIT);
        cases.push(("hostile", &[HOSTILE], &long_run));
        let html = format!("<p>{}</p>", prose.replace(" on ", " <b>on</b>&nbsp;"));
        let rtf = format!(r"{{\rtf1 {}}}", prose.replace(" on ", r" {\b on}\'20"));
        let accents = "u\u{308}".repeat(SCAN_LIMIT / 3);
        let hard_spaces = prose.replace(" on ", "\u{a0}on ");
        let copies = cases
            .into_iter()
            .map(|(name, patterns, text)| (name, patterns, clip(text, None)));
        let others = [
            ("all ten, html", copy(&[("text/html", &html)])),
            ("all ten, rtf", copy(&[("text/rtf", &rtf)])),
            ("all ten, accents", clip(&accents, None)),
            ("all ten, hard spaces", clip(&hard_spaces, None)),
        ];
        let others = others.map(|(name, c)| (name, &ORDINARY[..], c));
        for (name, patterns, c) in copies.chain(others) {
            let (r, _) = Rules::compile(&RuleSpec {
                skip_patterns: patterns.iter().map(|p| pat(p, None)).collect(),
                ..Default::default()
            });
            let mut times: Vec<_> = (0..20)
                .map(|_| {
                    let started = Instant::now();
                    let verdict = r.allows(&c, &Source::default());
                    (
                        started.elapsed(),
                        !matches!(verdict, Verdict::Stopped { .. }),
                    )
                })
                .collect();
            times.sort();
            let worst = times[times.len() - 1];
            println!(
                "{name}: median {:?}, worst {:?}, finished {}",
                times[10].0, worst.0, worst.1
            );
            assert!(worst.0 < TIME_LIMIT);
        }
    }

    #[test]
    fn debug_output_shows_only_counts_and_kinds() {
        let typed = "Typed";
        let spec = RuleSpec {
            skip_apps: strs(&[typed]),
            only_apps: strs(&[typed, r"C:\Typed"]),
            skip_windows: strs(&[typed]),
            skip_pages: strs(&[typed]),
            skip_patterns: vec![pat(typed, Some(typed))],
            app_formats: vec![formats(typed, &["win:Typed"], &["win:Typed"])],
            file_rules: vec![file(Some(typed), Some(typed), &[typed])],
        };
        let (rules, _) = Rules::compile(&spec);
        let typed_app = || app(typed, r"C:\Users\Typed\a.exe");
        let s = Source {
            window_title: Seen::Text(typed.into()),
            page_address: Seen::Text(typed.into()),
            front: typed_app(),
            ..from(typed, r"C:\Users\Typed\a.exe")
        };
        let rule = || typed.to_string();
        let shown = [
            format!("{spec:?}"),
            format!("{:?}", spec.skip_patterns[0]),
            format!("{:?}", spec.app_formats[0]),
            format!("{:?}", spec.file_rules[0]),
            format!("{rules:?}"),
            format!("{s:?}"),
            format!("{:?}", typed_app()),
            format!("{:?}", s.window_title),
            format!("{:?}", rules.explain(&clip(typed, None), &s)),
            format!("{:?}", rules.before_reading(&s)),
            format!("{:?}", rules.app_formats[0].1),
            format!("{:?}", Verdict::No { rule: rule() }),
            format!("{:?}", Verdict::Stopped { rule: rule() }),
            format!("{:?}", Verdict::Unreadable { rule: rule() }),
        ];
        for text in &shown {
            assert!(!text.to_lowercase().contains("typed"), "{text}");
        }
        assert!(shown[0].contains("only_apps: 2"));
        assert!(shown[4].contains("only_apps: "));
        assert!(shown[5].contains("window_title: Text"));
        assert!(shown[8].contains("Program") && shown[11].starts_with("No"));
    }
}

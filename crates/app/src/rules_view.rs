//! Between the settings, the capture rules and the screens that show them.

use std::ops::Range;

use hoardling_core::clean::{Action, Cleaner, Rule};
use hoardling_core::{
    App, AppFormats, Capture, FileRule, Format, Kind, Origin, PatternSpec, Problem, Reason,
    RuleEffect, RuleList, RulePart, RuleSpec, Rules, Seen, Source, Verdict, Wanted,
};

use crate::lang::Lang;
use crate::settings::Loaded;

const PLAIN: &str = "text/plain";

/// A rule of the settings that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleProblem {
    /// The id of the setting.
    pub list: &'static str,
    /// The position in the list, or `None` for the setting as a whole.
    pub at: Option<usize>,
    pub sentence: String,
    /// Recording has to pause until it is corrected or removed.
    pub pauses: bool,
}

pub struct Compiled {
    pub rules: Rules,
    pub problems: Vec<RuleProblem>,
    spec: RuleSpec,
    /// The settings could not be read whole, so it is not known what to leave out.
    unread: bool,
    cleaner: Cleaner,
    clean_rules: Vec<Rule>,
    /// The setting and row of each of `clean_rules`.
    clean_places: Vec<(&'static str, Option<usize>)>,
}

/// What happens to a copy.
#[derive(Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The settings could not be read, or a rule that keeps things out cannot be used.
    Paused,
    LeftOut {
        rule: String,
    },
    /// A pattern could not check the copy.
    Stopped {
        rule: String,
    },
    /// The text of the copy could not be read for the patterns.
    Unreadable {
        rule: String,
    },
    /// A text of no copy of its own is longer than what patterns look at.
    TooLong,
    /// No format is left to save.
    Empty,
    Save {
        /// Only the formats that are kept, with the text as it was copied.
        capture: Capture,
        /// Only the start of the text was checked.
        partly: bool,
        group: Option<Vec<String>>,
        cleaned: Option<String>,
        /// The setting and row of a clean-up rule that was stopped.
        clean_stopped: Option<(&'static str, Option<usize>)>,
    },
}

/// One rule that does something to the tested copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub list: &'static str,
    pub at: Option<usize>,
    pub sentence: String,
    /// Bytes of `RuleTest::text` to mark.
    pub matched: Option<Range<usize>>,
}

pub struct RuleTest {
    pub outcome: Outcome,
    pub verdict: String,
    /// The plain text that was tested.
    pub text: Option<String>,
    /// In the order in which the rules run.
    pub steps: Vec<Step>,
    /// What could not be tried.
    pub notes: Vec<String>,
}

/// Called at start and after every change of the settings, the language among them.
pub fn compile(loaded: &Loaded, lang: &Lang) -> Compiled {
    let settings = &loaded.settings;
    // Every row is kept, also empty ones, so that positions are those of the settings.
    let spec = RuleSpec {
        skip_apps: settings.skip_apps.clone(),
        only_apps: settings.only_apps.clone(),
        skip_windows: settings.skip_windows.clone(),
        skip_pages: settings.skip_pages.clone(),
        skip_patterns: settings
            .skip_patterns
            .iter()
            .map(|r| PatternSpec {
                pattern: r.pattern.clone(),
                app: r.app.clone(),
            })
            .collect(),
        app_formats: settings
            .app_formats
            .iter()
            .map(|r| AppFormats {
                app: r.app.clone(),
                only: r.keep.clone(),
                without: r.skip.clone(),
            })
            .collect(),
        file_rules: settings
            .file_rules
            .iter()
            .map(|r| FileRule {
                app: r.app.clone(),
                pattern: r.pattern.clone(),
                group: r.group.clone(),
            })
            .collect(),
    };
    let (rules, found) = Rules::compile(&spec);
    let mut problems: Vec<RuleProblem> = found.iter().map(|p| problem(p, lang)).collect();

    let first_of_clean = problems.len();
    let mut clean_rules = Vec::new();
    let mut clean_places = Vec::new();
    let switches = [
        (settings.clean_links, "clean-links", Action::StripTrackers),
        (
            settings.clean_empty_lines,
            "clean-empty-lines",
            Action::DropEmptyLines,
        ),
        (
            settings.clean_line_ends,
            "clean-line-ends",
            Action::TrimLineEnds,
        ),
    ];
    for (on, list, action) in switches {
        if on {
            clean_rules.push(Rule { action, app: None });
            clean_places.push((list, None));
        }
    }
    for (at, row) in settings.clean_replace.iter().enumerate() {
        let has_app = row.app.as_ref().is_some_and(|a| !a.trim().is_empty());
        // The cleaner passes over a row without a pattern without a word.
        if row.pattern.is_empty() && (has_app || !row.replace.is_empty()) {
            let reason = Reason::Unfinished;
            problems.push(clean_problem("clean-replace", Some(at), &reason, lang));
        }
        clean_rules.push(Rule {
            action: Action::Replace {
                pattern: row.pattern.clone(),
                with: row.replace.clone(),
            },
            app: row.app.clone(),
        });
        clean_places.push(("clean-replace", Some(at)));
    }
    let (cleaner, unusable) = Cleaner::compile(&clean_rules);
    problems.extend(unusable.iter().map(|(index, reason)| {
        let (list, at) = clean_places[*index];
        clean_problem(list, at, reason, lang)
    }));
    problems[first_of_clean..].sort_by_key(|p| p.at);

    Compiled {
        rules,
        problems,
        spec,
        unread: loaded.pause_recording,
        cleaner,
        clean_rules,
        clean_places,
    }
}

/// Its id in `help`.
pub fn list_id(list: RuleList) -> &'static str {
    match list {
        RuleList::SkipApps => "skip-apps",
        RuleList::OnlyApps => "only-apps",
        RuleList::SkipWindows => "skip-windows",
        RuleList::SkipPages => "skip-pages",
        RuleList::SkipPatterns => "skip-patterns",
        RuleList::AppFormats => "app-formats",
        RuleList::FileRules => "file-rules",
    }
}

fn problem(p: &Problem, lang: &Lang) -> RuleProblem {
    let whole_list = p.list == RuleList::OnlyApps && p.at.is_none();
    // The settings treat formats as privacy, since HTML can hold what has to stay out.
    let formats = p.list == RuleList::AppFormats;
    let mut text = if whole_list {
        lang.say("rules.whole-list", &[])
    } else {
        sentence(&p.reason, lang)
    };
    let more = if formats {
        Some("rules.formats-pause")
    } else {
        // The sentence for memory already says it.
        (p.list == RuleList::FileRules && p.reason != Reason::TooMuchMemory)
            .then_some("rules.not-used")
    };
    if let Some(key) = more {
        text = format!("{text} {}", lang.say(key, &[]));
    }
    RuleProblem {
        list: list_id(p.list),
        at: p.at,
        sentence: text,
        pauses: p.is_privacy() || formats,
    }
}

fn clean_problem(
    list: &'static str,
    at: Option<usize>,
    reason: &Reason,
    lang: &Lang,
) -> RuleProblem {
    let mut text = sentence(reason, lang);
    if *reason != Reason::TooMuchMemory {
        text = format!("{text} {}", lang.say("rules.not-used", &[]));
    }
    RuleProblem {
        list,
        at,
        sentence: text,
        pauses: false,
    }
}

fn sentence(reason: &Reason, lang: &Lang) -> String {
    let key = match reason {
        // The regex library's words for it are English and come without the pattern.
        Reason::BadPattern(why) => return lang.say("rules.bad-pattern", &[("why", why)]),
        Reason::NamesNoApp => "rules.names-no-app",
        Reason::FitsNothing => "rules.fits-nothing",
        Reason::FitsEverything => "rules.fits-everything",
        Reason::NotAFullPath => "rules.not-a-full-path",
        Reason::ShortPath => "rules.short-path",
        Reason::HasArguments => "rules.has-arguments",
        Reason::TooMuchMemory => "rules.too-much-memory",
        Reason::NoPathsOnMac => "rules.no-paths-on-mac",
        Reason::NotAWebAddress => "rules.not-a-web-address",
        Reason::UnknownFormat => "rules.unknown-format",
        Reason::Unfinished => "rules.unfinished",
    };
    lang.say(key, &[])
}

/// Drops the formats that the recording would not have read.
fn read(mut capture: Capture, wanted: &Wanted) -> Capture {
    let offered: Vec<&str> = capture.formats.iter().map(|f| &f.name[..]).collect();
    let read: Vec<String> = wanted.reads(&offered).into_iter().map(Into::into).collect();
    capture.formats.retain(|f| read.contains(&f.name));
    capture
}

fn plain(capture: &Capture) -> Option<&[u8]> {
    let format = capture.formats.iter().find(|f| f.name == PLAIN);
    format.map(|f| &f.data[..])
}

/// Patterns see HTML and RTF only where there is no plain text to go by.
fn has_unjudged(read: &Capture, saved: &Capture) -> bool {
    // Blank as the core has it, which counts the sign left for a picture.
    let blank = |c: char| c.is_whitespace() || c.is_control() || c == '\u{fffc}';
    let plain = plain(read).map(String::from_utf8_lossy);
    plain.is_some_and(|text| !text.chars().all(blank))
        && saved.formats.iter().any(|f| {
            [
                "text/html",
                "text/rtf",
                "mac:public.html#",
                "mac:public.rtf#",
            ]
            .iter()
            .any(|name| f.name.starts_with(name))
        })
}

/// Makes one outcome of those for every app that can have made a copy, the one for
/// `Copied::source` first. It is saved only if all of them allow it, and only with
/// the formats that all of them keep.
pub fn combine(results: Vec<Outcome>) -> Outcome {
    let mut results = results.into_iter();
    let Some(mut all) = results.next() else {
        return Outcome::Empty;
    };
    for next in results {
        let Outcome::Save {
            capture: kept,
            partly,
            cleaned,
            ..
        } = &mut all
        else {
            break;
        };
        let Outcome::Save {
            capture,
            partly: more,
            ..
        } = next
        else {
            return next;
        };
        let also = |name: &str| capture.formats.iter().any(|f| f.name == name);
        kept.formats.retain(|f| also(&f.name));
        *partly |= more;
        if kept.text().is_none() {
            *cleaned = None;
        }
        if kept.formats.is_empty() {
            return Outcome::Empty;
        }
    }
    all
}

/// The app that clean-up rules go by.
fn app_of(source: &Source) -> App {
    // The apps of this device have nothing to do with a copy from another one.
    if source.remote {
        return App::default();
    }
    if source.program.is_none() && source.path.is_none() {
        return source.front.clone();
    }
    App {
        program: source.program.clone(),
        path: source.path.clone(),
    }
}

impl Compiled {
    /// Whether `Rules::before_reading` refused this source because of a list of
    /// apps. Only then is an unknown app the reason to show.
    pub fn refused_by_app_list(&self, source: &Source) -> bool {
        let nothing = Capture {
            formats: Vec::new(),
            source_app: None,
            at: 0,
            origin: Origin::default(),
        };
        let outcome = Outcome::LeftOut {
            rule: String::new(),
        };
        let steps = self.rule_steps(&nothing, source, &outcome, &Lang::new("en", &[]));
        let first = steps.first().map(|step| step.list);
        matches!(first, Some("skip-apps" | "only-apps"))
    }

    /// While this is so, nothing is read and nothing is recorded.
    pub fn paused(&self) -> bool {
        self.unread || self.problems.iter().any(|p| p.pauses)
    }

    /// Decides what happens to a copy. The recording and the rule test both go through this.
    /// The recording reads only what `Rules::before_reading` wants, then calls this.
    pub fn judge(&self, capture: Capture, source: &Source) -> Outcome {
        self.run(capture, source).0
    }

    // Also tells which of `clean_rules` changed the text.
    fn run(&self, capture: Capture, source: &Source) -> (Outcome, Vec<usize>) {
        let done = |outcome| (outcome, Vec::new());
        if self.paused() {
            return done(Outcome::Paused);
        }
        let wanted = self.rules.before_reading(source);
        if let Wanted::Nothing { rule } = wanted {
            return done(Outcome::LeftOut { rule });
        }
        let mut capture = read(capture, &wanted);
        let partly = match self.rules.allows(&capture, source) {
            Verdict::Yes => false,
            Verdict::Partly => true,
            Verdict::No { rule } => return done(Outcome::LeftOut { rule }),
            Verdict::Stopped { rule } => return done(Outcome::Stopped { rule }),
            Verdict::Unreadable { rule } => return done(Outcome::Unreadable { rule }),
        };
        let group = self.rules.group_for(&capture, source);
        capture.formats.retain(|f| wanted.keeps(&f.name));
        if capture.formats.is_empty() {
            return done(Outcome::Empty);
        }
        // The store keeps clean-up only for text, and never an empty one. Text that
        // is not UTF-8 stays as it is, because cleaning would damage it.
        let text = capture.text().filter(|_| capture.kind() == Kind::Text);
        let (mut cleaned, mut clean_stopped, mut changed) = (None, None, Vec::new());
        if let Some(text) = text {
            let (result, by) = self.cleaner.clean_reporting(text, &app_of(source));
            changed = by;
            match result {
                Ok(result) => cleaned = result,
                Err(stopped) => clean_stopped = Some(stopped.rule),
            }
        }
        cleaned = cleaned.filter(|c| !c.trim().is_empty());
        // Nothing changed for good if a later rule undid it, or was stopped.
        if cleaned.is_none() {
            changed.clear();
        }
        // The stopped rule goes last, after those that had changed the text.
        changed.extend(clean_stopped);
        let outcome = Outcome::Save {
            capture,
            partly,
            group,
            cleaned,
            clean_stopped: clean_stopped.map(|rule| self.clean_places[rule]),
        };
        (outcome, changed)
    }

    /// For a text that is no copy of its own: a clip received from another computer, or
    /// the text read from a picture that `app` copied. Only the text patterns count.
    /// The capture of `Save` holds just this text.
    pub fn judge_text(&self, text: &str, app: &App) -> Outcome {
        if self.paused() {
            return Outcome::Paused;
        }
        let capture = Capture {
            formats: vec![Format {
                name: PLAIN.into(),
                data: text.into(),
            }],
            source_app: app.program.clone(),
            at: 0,
            origin: Origin::default(),
        };
        if !self.rules.allows_text(text, app) {
            return self.held_back(&capture, app);
        }
        Outcome::Save {
            capture,
            partly: false,
            group: None,
            cleaned: None,
            clean_stopped: None,
        }
    }

    // The core says only no, so the pattern is found by asking each one alone.
    // shortcut: compiles the patterns again; let `allows_text` name the rule when this is slow.
    fn held_back(&self, capture: &Capture, app: &App) -> Outcome {
        let source = Source {
            program: app.program.clone(),
            path: app.path.clone(),
            ..Source::default()
        };
        let mut long = false;
        for row in &self.spec.skip_patterns {
            let one = RuleSpec {
                skip_patterns: vec![row.clone()],
                ..Default::default()
            };
            match Rules::compile(&one).0.allows(capture, &source) {
                Verdict::Yes => {}
                Verdict::Partly => long = true,
                Verdict::No { rule } => return Outcome::LeftOut { rule },
                Verdict::Stopped { rule } => return Outcome::Stopped { rule },
                Verdict::Unreadable { rule } => return Outcome::Unreadable { rule },
            }
        }
        if long {
            return Outcome::TooLong;
        }
        // Each passes alone, so their shared time ran out.
        let mut rows = self.spec.skip_patterns.iter();
        let first = rows.find(|row| !row.pattern.trim().is_empty());
        Outcome::Stopped {
            rule: first.map(|row| row.pattern.clone()).unwrap_or_default(),
        }
    }

    /// Each pattern gets the whole time limit again for its step, so call this off
    /// the window's thread.
    pub fn test(&self, capture: Capture, source: &Source, lang: &Lang) -> RuleTest {
        let text = plain(&capture).map(|data| String::from_utf8_lossy(data).into_owned());
        let (outcome, changed) = self.run(capture.clone(), source);
        let wanted = self.rules.before_reading(source);
        // A copy that is left out before reading is explained by all of it.
        let capture = match wanted {
            Wanted::Nothing { .. } => capture,
            _ => read(capture, &wanted),
        };
        let read = capture;
        let mut steps = self.rule_steps(&read, source, &outcome, lang);
        let mut notes = self.notes(source, lang);
        if let Outcome::Save {
            capture,
            clean_stopped,
            ..
        } = &outcome
        {
            let invalid = plain(capture).is_some() && capture.text().is_none();
            if invalid && !self.clean_rules.is_empty() {
                notes.push(lang.say("rules.note-not-utf8", &[]));
            }
            if self.has_patterns() && has_unjudged(&read, capture) {
                notes.push(lang.say("rules.note-unjudged", &[]));
            }
            steps.extend(changed.iter().map(|&rule| {
                let (list, at) = self.clean_places[rule];
                let key = if *clean_stopped == Some((list, at)) {
                    "rules.clean-stopped"
                } else {
                    "rules.clean-changes"
                };
                Step {
                    list,
                    at,
                    sentence: lang.say(key, &[]),
                    matched: None,
                }
            }));
        }
        let unread = self.unread && matches!(outcome, Outcome::Paused);
        let key = if unread {
            "rules.unread-settings"
        } else {
            verdict(&outcome)
        };
        RuleTest {
            verdict: lang.say(key, &[]),
            notes,
            outcome,
            text,
            steps,
        }
    }

    // Each row is compiled alone, so that a match is known by its place.
    // shortcut: every row reads the text again and no list has a size limit. When
    // tests get slow, let the core's `Matched` tell the list and the row.
    fn rule_steps(
        &self,
        capture: &Capture,
        source: &Source,
        outcome: &Outcome,
        lang: &Lang,
    ) -> Vec<Step> {
        let goes_on = matches!(outcome, Outcome::Save { .. } | Outcome::Empty);
        let saved_in = match outcome {
            Outcome::Save { group, .. } => Some(group),
            _ => None,
        };
        let text = plain(capture)
            .map(String::from_utf8_lossy)
            .unwrap_or_default();
        let spec = &self.spec;
        let mut rows = Vec::new();
        macro_rules! each {
            ($($field:ident: $list:literal),+) => {$(
                for (at, row) in spec.$field.iter().enumerate() {
                    let one = RuleSpec { $field: vec![row.clone()], ..Default::default() };
                    rows.push(($list, Some(at), one));
                }
            )+};
        }
        each!(skip_apps: "skip-apps");
        if !spec.only_apps.is_empty() {
            let one = RuleSpec {
                only_apps: spec.only_apps.clone(),
                ..Default::default()
            };
            rows.push(("only-apps", None, one));
        }
        each!(skip_windows: "skip-windows", skip_pages: "skip-pages");
        each!(skip_patterns: "skip-patterns", app_formats: "app-formats", file_rules: "file-rules");

        let mut steps = Vec::new();
        let (mut chosen, mut filed) = (false, false);
        for (list, at, one) in rows {
            // A row with a problem is not used, although it may work on its own.
            let unused = |p: &RuleProblem| p.list == list && p.at == at;
            if at.is_some() && self.problems.iter().any(unused) {
                continue;
            }
            let (rules, _) = Rules::compile(&one);
            for found in rules.explain(capture, source) {
                let unused = match found.effect {
                    RuleEffect::LeaveOut => false,
                    RuleEffect::ChooseFormats => !goes_on || std::mem::replace(&mut chosen, true),
                    RuleEffect::File => saved_in.is_none() || filed,
                };
                if unused {
                    continue;
                }
                // A rule that had too little time in the recording filed nothing there.
                let group: Vec<String> = one
                    .file_rules
                    .iter()
                    .flat_map(|rule| &rule.group)
                    .map(|name| name.trim().to_string())
                    .filter(|name| !name.is_empty())
                    .collect();
                let files = !matches!(found.part, RulePart::Stopped | RulePart::Unreadable)
                    && saved_in.and_then(Option::as_ref) == Some(&group);
                filed |= found.effect == RuleEffect::File && files;
                let mut sentence = match found.effect {
                    RuleEffect::LeaveOut => lang.say(left_out_because(&found.part), &[]),
                    RuleEffect::ChooseFormats => lang.say("rules.chooses-formats", &[]),
                    RuleEffect::File if files => {
                        lang.say("rules.files-into", &[("group", &group.join(" / "))])
                    }
                    RuleEffect::File if found.part == RulePart::Unreadable => {
                        lang.say("rules.files-unread", &[])
                    }
                    RuleEffect::File => lang.say("rules.files-slow", &[]),
                };
                if found.guessed {
                    sentence = format!("{sentence} {}", lang.say("rules.guessed", &[]));
                }
                let matched = match found.part {
                    RulePart::Text(range) => markable(range, &text),
                    _ => None,
                };
                steps.push(Step {
                    list,
                    at,
                    sentence,
                    matched,
                });
            }
        }
        if let Outcome::Stopped { rule } = outcome {
            let list = "skip-patterns";
            // Rows with the same pattern differ only by app. The first one is named,
            // which may not be the one that ran.
            let row = spec.skip_patterns.iter().position(|r| r.pattern == *rule);
            let named = steps.iter().any(|s| s.list == list && s.at == row);
            if row.is_some() && !named {
                let after = steps.iter().position(|s| s.list == list && s.at > row);
                let step = Step {
                    list,
                    at: row,
                    sentence: lang.say(left_out_because(&RulePart::Stopped), &[]),
                    matched: None,
                };
                steps.insert(after.unwrap_or(steps.len()), step);
            }
        }
        steps
    }

    /// Whether the reader has to fetch formats so that text patterns can see them.
    pub fn has_patterns(&self) -> bool {
        let mut patterns = self.spec.skip_patterns.iter();
        patterns.any(|rule| !rule.pattern.trim().is_empty())
    }

    fn notes(&self, source: &Source, lang: &Lang) -> Vec<String> {
        let mut keys = Vec::new();
        let off = self.rules.not_working(source);
        if off.contains(&RuleList::SkipWindows) {
            keys.push("rules.note-titles-not-allowed");
        } else if self.rules.needs_title() && source.window_title == Seen::Missing {
            keys.push("rules.note-no-title");
        }
        if off.contains(&RuleList::SkipPages) {
            keys.push("rules.note-addresses-not-allowed");
        } else if self.rules.needs_address() && source.page_address == Seen::Missing {
            keys.push("rules.note-no-address");
        }
        // A stored clip does not tell whether it came from another device.
        let app_only = !source.remote && source.path.is_none() && source.front == App::default();
        if app_only && self.rules.needs_front() {
            keys.push("rules.note-app-only");
        }
        keys.into_iter().map(|key| lang.say(key, &[])).collect()
    }
}

// The core looks at the start of the text, and a letter cut in two there shifts its end.
fn markable(range: Option<Range<usize>>, text: &str) -> Option<Range<usize>> {
    range.filter(|r| text.get(r.clone()).is_some())
}

// The key of the sentence.
fn left_out_because(part: &RulePart) -> &'static str {
    match part {
        RulePart::Program | RulePart::Path => "rules.left-app",
        RulePart::Front => "rules.left-front",
        RulePart::OtherApp => "rules.left-other-app",
        RulePart::Title => "rules.left-title",
        RulePart::Address => "rules.left-address",
        RulePart::Text(Some(_)) => "rules.left-text",
        RulePart::Text(None) => "rules.left-text-unshown",
        RulePart::Unreadable => "rules.left-unreadable",
        RulePart::Stopped => "rules.left-slow",
    }
}

// The key of the sentence.
fn verdict(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Paused => "rules.paused",
        Outcome::LeftOut { .. } => "rules.not-saved-rule",
        Outcome::Stopped { .. } => "rules.not-saved-slow",
        Outcome::Unreadable { .. } => "rules.not-saved-unreadable",
        Outcome::TooLong => "rules.not-saved-long",
        Outcome::Empty => "rules.not-saved-empty",
        Outcome::Save { partly: true, .. } => "rules.saved-partly",
        Outcome::Save { .. } => "rules.saved",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{self, Settings};

    fn en() -> Lang {
        Lang::new("en", &[])
    }

    fn loaded(settings: Settings) -> Loaded {
        let dir = tempfile::tempdir().unwrap();
        let mut loaded = Settings::load(dir.path());
        loaded.settings = settings;
        loaded
    }

    fn typed(text: &str) -> Capture {
        Capture {
            formats: vec![Format {
                name: PLAIN.into(),
                data: text.as_bytes().to_vec(),
            }],
            source_app: None,
            at: 0,
            origin: Origin::default(),
        }
    }

    fn from(program: &str) -> Source {
        Source {
            program: Some(program.into()),
            ..Default::default()
        }
    }

    fn pattern(pattern: &str) -> settings::PatternRule {
        settings::PatternRule {
            pattern: pattern.into(),
            app: None,
        }
    }

    #[test]
    fn rule_test_marks_the_match() {
        let compiled = compile(
            &loaded(Settings {
                skip_patterns: vec![pattern("x{3}"), pattern(r"pin \d+")],
                ..Default::default()
            }),
            &en(),
        );
        let found = compiled.test(typed("Grüße, pin 4711"), &from("notes.exe"), &en());
        assert!(matches!(found.outcome, Outcome::LeftOut { .. }));
        let [step] = &found.steps[..] else {
            panic!("{:?}", found.steps)
        };
        assert_eq!((step.list, step.at), ("skip-patterns", Some(1)));
        let range = step.matched.clone().unwrap();
        assert_eq!(&found.text.unwrap()[range], "pin 4711");
    }

    #[test]
    fn rule_that_can_never_match_is_pointed_out() {
        let compiled = compile(
            &loaded(Settings {
                skip_apps: vec!["keepass".into(), "secretapp.exe --hidden".into()],
                skip_pages: vec!["ftp://secretsite".into()],
                skip_patterns: vec![pattern("secretword(")],
                app_formats: vec![settings::AppFormats {
                    app: "word".into(),
                    keep: vec!["secretformat".into()],
                    skip: vec![],
                }],
                clean_replace: vec![
                    settings::CleanReplace {
                        pattern: "secretname(".into(),
                        ..Default::default()
                    },
                    settings::CleanReplace {
                        replace: "secretother".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }),
            &en(),
        );
        let places: Vec<_> = compiled
            .problems
            .iter()
            .map(|p| (p.list, p.at, p.pauses))
            .collect();
        assert_eq!(
            places,
            [
                ("skip-apps", Some(1), true),
                ("skip-pages", Some(0), true),
                ("skip-patterns", Some(0), true),
                ("app-formats", Some(0), true),
                ("clean-replace", Some(0), false),
                ("clean-replace", Some(1), false),
            ]
        );
        for problem in &compiled.problems {
            assert!(!problem.sentence.contains("secret"), "{}", problem.sentence);
        }
        // The others still work, but nothing is recorded until this is mended.
        let kept = compiled.rules.before_reading(&from("keepass.exe"));
        assert!(matches!(kept, Wanted::Nothing { .. }));
        let outcome = compiled.judge(typed("x"), &from("notes.exe"));
        assert!(outcome == Outcome::Paused);
    }

    #[test]
    fn every_clean_rule_starts_off() {
        let compiled = compile(&loaded(Settings::default()), &en());
        assert!(compiled.clean_rules.is_empty() && compiled.problems.is_empty());
        let messy = "https://a.example/?utm_source=x  \n\n";
        match compiled.judge(typed(messy), &from("notes.exe")) {
            Outcome::Save { cleaned, group, .. } => assert_eq!((cleaned, group), (None, None)),
            _ => panic!("not saved"),
        }
    }

    #[test]
    fn rule_test_and_recording_cannot_disagree() {
        let compiled = compile(
            &loaded(Settings {
                skip_patterns: vec![pattern("hunter2")],
                app_formats: vec![settings::AppFormats {
                    app: "word".into(),
                    keep: vec![],
                    skip: vec!["rtf".into()],
                }],
                file_rules: vec![
                    settings::FileRule {
                        app: Some("excel".into()),
                        pattern: None,
                        group: vec!["Sheets".into()],
                    },
                    settings::FileRule {
                        app: None,
                        pattern: Some("invoice".into()),
                        group: vec!["Work".into(), "Bills".into()],
                    },
                ],
                clean_line_ends: true,
                clean_replace: vec![settings::CleanReplace {
                    pattern: "invoice".into(),
                    replace: "bill".into(),
                    app: None,
                }],
                ..Default::default()
            }),
            &en(),
        );
        let mut copy = typed("invoice 7  \n");
        copy.formats.push(Format {
            name: "text/rtf".into(),
            data: b"{\\rtf1 invoice 7}".to_vec(),
        });
        let word = from("word.exe");

        // As the recording does it: it reads only what is wanted.
        let wanted = compiled.rules.before_reading(&word);
        let read = wanted.reads(&[PLAIN, "text/rtf"]);
        let mut as_recorded = copy.clone();
        as_recorded.formats.retain(|f| read.contains(&&f.name[..]));
        let recorded = compiled.judge(as_recorded, &word);

        let found = compiled.test(copy, &word, &en());
        assert!(found.outcome == recorded);
        let Outcome::Save {
            capture,
            group,
            cleaned,
            ..
        } = recorded
        else {
            panic!("not saved")
        };
        assert_eq!(capture.formats.len(), 1);
        assert_eq!(group.unwrap(), ["Work", "Bills"]);
        assert_eq!(cleaned.unwrap(), "bill 7\n");
        let places: Vec<_> = found.steps.iter().map(|s| (s.list, s.at)).collect();
        assert_eq!(
            places,
            [
                ("app-formats", Some(0)),
                ("file-rules", Some(1)),
                ("clean-line-ends", None),
                ("clean-replace", Some(0)),
            ]
        );
    }

    #[test]
    fn rule_test_does_not_see_what_the_recording_does_not_read() {
        let compiled = compile(
            &loaded(Settings {
                app_formats: vec![settings::AppFormats {
                    app: "word".into(),
                    keep: vec![],
                    skip: vec!["rtf".into()],
                }],
                file_rules: vec![settings::FileRule {
                    app: None,
                    pattern: Some("secret".into()),
                    group: vec!["Work".into()],
                }],
                ..Default::default()
            }),
            &en(),
        );
        let word = from("word.exe");
        let copy = with_format(typed("  "), "text/rtf", r"{\rtf1 secret}");
        let wanted = compiled.rules.before_reading(&word);
        let mut as_recorded = copy.clone();
        as_recorded
            .formats
            .retain(|f| wanted.reads(&[PLAIN, "text/rtf"]).contains(&&f.name[..]));
        let found = compiled.test(copy, &word, &en());
        assert!(found.outcome == compiled.judge(as_recorded, &word));
        assert!(matches!(found.outcome, Outcome::Save { group: None, .. }));
        assert!(found.steps.iter().all(|s| s.list != "file-rules"));
    }

    fn saved(compiled: &Compiled, copy: Capture, source: &Source) -> (Option<String>, RuleTest) {
        let found = compiled.test(copy, source, &en());
        match &found.outcome {
            Outcome::Save { cleaned, .. } => (cleaned.clone(), found),
            _ => panic!("not saved"),
        }
    }

    #[test]
    fn settings_that_could_not_be_read_pause_the_recording() {
        for damaged in [
            "skip_patterns = [{ pattern = 'x', ap = 'word' }]\n",
            "skip_apps = [\"KeePass\"\n",
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("settings.toml"), damaged).unwrap();
            let mut loaded = Settings::load(dir.path());
            let compiled = compile(&loaded, &en());
            assert!(compiled.judge(typed("x"), &from("a")) == Outcome::Paused);
            let found = compiled.test(typed("x"), &from("a"), &en());
            assert!(found.verdict.contains("settings"), "{}", found.verdict);
            assert!(!found.verdict.contains("rule"), "{}", found.verdict);

            loaded.pause_recording = false;
            let gone_on = compile(&loaded, &en()).judge(typed("x"), &from("a"));
            assert!(gone_on != Outcome::Paused);
        }
    }

    #[test]
    fn a_wrong_format_name_pauses_the_recording() {
        let compiled = compile(
            &loaded(Settings {
                app_formats: vec![settings::AppFormats {
                    app: "word".into(),
                    keep: vec![],
                    skip: vec!["htm".into()],
                }],
                file_rules: vec![settings::FileRule {
                    app: Some("word".into()),
                    pattern: None,
                    group: vec![],
                }],
                ..Default::default()
            }),
            &en(),
        );
        let [formats, file] = &compiled.problems[..] else {
            panic!("{:?}", compiled.problems)
        };
        assert!(formats.pauses && !file.pauses);
        assert!(formats.sentence.contains("paused"), "{}", formats.sentence);
        assert!(file.sentence.contains("not used"), "{}", file.sentence);
        let found = compiled.test(typed("x"), &from("a"), &en());
        assert!(found.outcome == Outcome::Paused);
        assert!(found.verdict.contains("rule"), "{}", found.verdict);
    }

    // A path in the list pauses the recording there.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn only_apps_leaves_others_out_and_says_what_is_unknown() {
        let compiled = compile(
            &loaded(Settings {
                only_apps: vec![r"C:\Tools\a.exe".into()],
                ..Default::default()
            }),
            &en(),
        );
        let found = compiled.test(typed("x"), &from("a.exe"), &en());
        assert!(matches!(found.outcome, Outcome::LeftOut { .. }));
        let [step] = &found.steps[..] else {
            panic!("{:?}", found.steps)
        };
        assert_eq!((step.list, step.at), ("only-apps", None));
        assert!(
            step.sentence.contains("not known to be"),
            "{}",
            step.sentence
        );
        assert!(
            found
                .notes
                .iter()
                .any(|n| n.contains("another device that names no app"))
        );
    }

    #[test]
    fn stopped_pattern_is_named() {
        let compiled = compile(
            &loaded(Settings {
                skip_patterns: vec![pattern("zzz"), pattern("(a|aa|aaa|aaaa){1,1000}b")],
                ..Default::default()
            }),
            &en(),
        );
        let found = compiled.test(typed(&"a".repeat(100_000)), &from("a"), &en());
        assert!(matches!(found.outcome, Outcome::Stopped { .. }));
        assert_eq!(found.steps.len(), 1);
        assert_eq!(found.steps[0].at, Some(1));
    }

    // What the recording did counts, not what a row does when it has all the time.
    #[test]
    fn steps_follow_the_outcome() {
        let compiled = compile(
            &loaded(Settings {
                skip_patterns: vec![pattern("zzz")],
                file_rules: vec![settings::FileRule {
                    app: None,
                    pattern: Some("x".into()),
                    group: vec!["Work".into()],
                }],
                ..Default::default()
            }),
            &en(),
        );
        let stopped = Outcome::Stopped { rule: "zzz".into() };
        let steps = compiled.rule_steps(&typed("x"), &from("a"), &stopped, &en());
        assert_eq!(steps.len(), 1);
        assert_eq!((steps[0].list, steps[0].at), ("skip-patterns", Some(0)));

        let not_filed = Outcome::Save {
            capture: typed("x"),
            partly: false,
            group: None,
            cleaned: None,
            clean_stopped: None,
        };
        let steps = compiled.rule_steps(&typed("x"), &from("a"), &not_filed, &en());
        assert!(
            steps[0].sentence.contains("files nothing"),
            "{}",
            steps[0].sentence
        );
        assert!(
            !steps[0].sentence.contains("its pattern"),
            "{}",
            steps[0].sentence
        );
    }

    #[test]
    fn clean_up_is_dropped_where_the_store_would_not_keep_it() {
        let compiled = compile(
            &loaded(Settings {
                clean_replace: vec![settings::CleanReplace {
                    pattern: "x".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            &en(),
        );
        let mut files = typed("x y");
        files.formats.push(Format {
            name: "text/uri-list".into(),
            data: b"file:///x".to_vec(),
        });
        for copy in [files, typed("x\n")] {
            let (cleaned, found) = saved(&compiled, copy, &from("a"));
            assert_eq!(cleaned, None);
            assert!(found.steps.is_empty(), "{:?}", found.steps);
        }
        let mut latin = typed("");
        latin.formats[0].data = b"x \xe4".to_vec();
        let (cleaned, found) = saved(&compiled, latin, &from("a"));
        assert_eq!(cleaned, None);
        assert!(found.notes.iter().any(|n| n.contains("UTF-8")));
    }

    #[test]
    fn a_copy_from_another_device_is_cleaned_as_from_no_app() {
        let compiled = compile(
            &loaded(Settings {
                clean_replace: vec![settings::CleanReplace {
                    pattern: "x".into(),
                    replace: "y".into(),
                    app: Some("Chess".into()),
                }],
                ..Default::default()
            }),
            &en(),
        );
        for (remote, expected) in [(false, Some("y".to_string())), (true, None)] {
            let source = Source {
                remote,
                ..from("Chess")
            };
            match compiled.judge(typed("x"), &source) {
                Outcome::Save { cleaned, .. } => assert_eq!(cleaned, expected),
                _ => panic!("not saved"),
            }
        }
    }

    #[test]
    fn a_range_off_the_boundaries_is_not_marked() {
        assert_eq!(markable(Some(0..2), "aä"), None);
        assert_eq!(markable(Some(0..3), "aä"), Some(0..3));
    }

    fn with_format(mut copy: Capture, name: &str, data: &str) -> Capture {
        copy.formats.push(Format {
            name: name.into(),
            data: data.as_bytes().to_vec(),
        });
        copy
    }

    #[test]
    fn formatted_text_that_no_pattern_saw_is_noted() {
        let compiled = compile(
            &loaded(Settings {
                skip_patterns: vec![pattern("hunter2")],
                ..Default::default()
            }),
            &en(),
        );
        for (plain, noted) in [("harmless", true), ("  ", false)] {
            let copy = with_format(typed(plain), "text/html", "<p>harmless</p>");
            let found = compiled.test(copy, &from("a"), &en());
            let note = found
                .notes
                .iter()
                .any(|n| n.contains("without being checked"));
            assert_eq!(note, noted, "{plain:?}");
        }
        let found = compiled.test(typed("harmless"), &from("a"), &en());
        assert!(found.notes.is_empty(), "{:?}", found.notes);
    }

    #[test]
    fn a_clip_without_a_known_app_says_what_was_not_tried() {
        let compiled = compile(
            &loaded(Settings {
                skip_apps: vec!["keepass".into()],
                ..Default::default()
            }),
            &en(),
        );
        let found = compiled.test(typed("x"), &Source::default(), &en());
        assert!(
            found
                .notes
                .iter()
                .any(|n| n.contains("another device that names no app"))
        );
        assert!(
            found
                .notes
                .iter()
                .any(|n| n.contains("could not be tried here"))
        );
        let remote = Source {
            remote: true,
            ..Default::default()
        };
        assert!(compiled.test(typed("x"), &remote, &en()).notes.is_empty());
    }

    #[test]
    fn a_text_that_cannot_be_read_is_not_called_slow() {
        let compiled = compile(
            &loaded(Settings {
                file_rules: vec![settings::FileRule {
                    app: None,
                    pattern: Some("x".into()),
                    group: vec!["Work".into()],
                }],
                ..Default::default()
            }),
            &en(),
        );
        let mut copy = typed("");
        copy.formats = vec![];
        let copy = with_format(copy, "text/rtf", r"{\rtf1\ansi\ansicpg932 \'82\'a0}");
        let found = compiled.test(copy, &from("a"), &en());
        let [step] = &found.steps[..] else {
            panic!("{:?}", found.steps)
        };
        assert!(
            step.sentence.starts_with("The text cannot be read"),
            "{}",
            step.sentence
        );
    }

    #[test]
    fn a_change_that_is_not_kept_is_not_claimed() {
        let replace = |pattern: &str, replace: &str| settings::CleanReplace {
            pattern: pattern.into(),
            replace: replace.into(),
            app: None,
        };
        let compiled = compile(
            &loaded(Settings {
                clean_replace: vec![replace("x", "y"), replace("y", "x")],
                ..Default::default()
            }),
            &en(),
        );
        let (cleaned, found) = saved(&compiled, typed("x"), &from("a"));
        assert_eq!(cleaned, None);
        assert!(found.steps.is_empty(), "{:?}", found.steps);

        let long = "z".repeat(4000);
        let compiled = compile(
            &loaded(Settings {
                clean_replace: vec![replace("a", "b"), replace("x", &long)],
                ..Default::default()
            }),
            &en(),
        );
        let copy = typed(&format!("a{}", "x".repeat(2000)));
        let (cleaned, found) = saved(&compiled, copy, &from("a"));
        assert_eq!(cleaned, None);
        let places: Vec<_> = found.steps.iter().map(|s| s.at).collect();
        assert_eq!(places, [Some(1)]);
    }

    #[test]
    fn paused_is_known_before_anything_is_read() {
        let mut loaded = loaded(Settings::default());
        assert!(!compile(&loaded, &en()).paused());
        loaded.pause_recording = true;
        assert!(compile(&loaded, &en()).paused());
    }

    #[test]
    fn an_app_list_is_told_from_other_refusals() {
        let titled = Source {
            window_title: Seen::Text("bank".into()),
            ..Default::default()
        };
        let windows = compile(
            &loaded(Settings {
                skip_windows: vec!["bank".into()],
                ..Default::default()
            }),
            &en(),
        );
        assert!(!windows.refused_by_app_list(&titled));
        let apps = compile(
            &loaded(Settings {
                skip_apps: vec!["keepass".into()],
                skip_windows: vec!["bank".into()],
                ..Default::default()
            }),
            &en(),
        );
        assert!(apps.refused_by_app_list(&titled));
    }

    #[test]
    fn a_dropped_text_that_patterns_saw_is_noted() {
        let compiled = compile(
            &loaded(Settings {
                skip_patterns: vec![pattern("hunter2")],
                app_formats: vec![settings::AppFormats {
                    app: "word".into(),
                    keep: vec![],
                    skip: vec!["text".into()],
                }],
                ..Default::default()
            }),
            &en(),
        );
        for (plain, noted) in [("harmless", true), ("\u{fffc}", false)] {
            let copy = with_format(typed(plain), "text/html", "<p>x</p>");
            let found = compiled.test(copy, &from("word"), &en());
            let note = found
                .notes
                .iter()
                .any(|n| n.contains("without being checked"));
            assert_eq!(note, noted, "{plain:?}");
        }
    }

    fn kept(names: &[&str], partly: bool) -> Outcome {
        let mut capture = typed("x ");
        capture.formats = vec![];
        for name in names {
            capture = with_format(capture, name, "x ");
        }
        Outcome::Save {
            capture,
            partly,
            group: Some(vec!["Work".into()]),
            cleaned: Some("x".into()),
            clean_stopped: None,
        }
    }

    #[test]
    fn a_copy_of_several_apps_keeps_only_what_all_of_them_allow() {
        let both = combine(vec![
            kept(&[PLAIN, "text/html"], false),
            kept(&[PLAIN], true),
        ]);
        assert!(both == kept(&[PLAIN], true));
        let Outcome::Save {
            capture, cleaned, ..
        } = combine(vec![
            kept(&[PLAIN, "text/html"], false),
            kept(&["text/html"], false),
        ])
        else {
            panic!("not saved")
        };
        assert_eq!((capture.formats.len(), cleaned), (1, None));
        let none = combine(vec![kept(&[PLAIN], false), kept(&["text/html"], false)]);
        assert!(none == Outcome::Empty);
        let refused = combine(vec![kept(&[PLAIN], false), Outcome::Paused]);
        assert!(refused == Outcome::Paused);
        assert!(combine(vec![]) == Outcome::Empty);
    }

    #[test]
    fn patterns_that_need_too_much_memory_are_left_out_and_said_in_both_languages() {
        let loaded = loaded(Settings {
            skip_patterns: vec![pattern(&"x".repeat(16_000)); 200],
            file_rules: vec![settings::FileRule {
                app: None,
                pattern: Some("last".into()),
                group: vec!["Work".into()],
            }],
            ..Default::default()
        });
        let compiled = compile(&loaded, &en());
        let german = compile(&loaded, &Lang::new("de", &[]));
        let [first, .., file] = &compiled.problems[..] else {
            panic!("{:?}", compiled.problems.len())
        };
        assert!(first.list == "skip-patterns" && first.pauses);
        assert!(file.list == "file-rules" && !file.pauses);
        for problem in [first, file] {
            assert!(problem.sentence.contains("{1000}"), "{}", problem.sentence);
            assert!(
                problem.sentence.ends_with("are not used."),
                "{}",
                problem.sentence
            );
        }
        let german_first = &german.problems[0].sentence;
        assert!(german_first.contains("Entfernen Sie"), "{german_first}");
        assert!(german_first.contains("{1000}"));
        // A row that is not used does nothing in the test, though it would on its own.
        let found = compiled.test(typed("last"), &from("a"), &en());
        assert!(
            found.steps.iter().all(|s| s.list != "file-rules"),
            "{:?}",
            found.steps
        );
    }

    #[test]
    fn a_text_of_no_copy_is_judged_by_patterns_alone() {
        let compiled = compile(
            &loaded(Settings {
                skip_apps: vec!["word".into()],
                only_apps: vec!["excel".into()],
                skip_patterns: vec![
                    pattern("zzz"),
                    pattern("hunter2"),
                    settings::PatternRule {
                        pattern: "banking".into(),
                        app: Some("bank".into()),
                    },
                ],
                clean_line_ends: true,
                ..Default::default()
            }),
            &en(),
        );
        let unknown = App::default();
        let word = App {
            program: Some("word".into()),
            path: None,
        };
        let Outcome::Save {
            capture,
            group,
            cleaned,
            ..
        } = compiled.judge_text("fine  ", &word)
        else {
            panic!("not saved")
        };
        assert_eq!(
            (capture.text(), group, cleaned),
            (Some("fine  "), None, None)
        );
        let left_out = |rule: &str| Outcome::LeftOut { rule: rule.into() };
        assert!(compiled.judge_text("my hunter2", &word) == left_out("hunter2"));
        assert!(compiled.judge_text("banking", &unknown) == left_out("banking"));
        assert!(compiled.judge_text("banking", &word) != left_out("banking"));
        let long = "a".repeat(300_000);
        assert!(compiled.judge_text(&long, &word) == Outcome::TooLong);
    }

    #[test]
    fn a_text_of_no_copy_is_held_back_in_doubt() {
        let slow = "(a|aa|aaa|aaaa){1,1000}b";
        let compiled = compile(
            &loaded(Settings {
                skip_patterns: vec![pattern(slow)],
                ..Default::default()
            }),
            &en(),
        );
        let found = compiled.judge_text(&"a".repeat(100_000), &App::default());
        assert!(found == Outcome::Stopped { rule: slow.into() });

        let mut unread = loaded(Settings::default());
        unread.pause_recording = true;
        assert!(compile(&unread, &en()).judge_text("x", &App::default()) == Outcome::Paused);
    }

    #[test]
    fn every_sentence_has_a_text_in_both_languages() {
        // Every key stands in this file as one literal.
        let source = include_str!("rules_view.rs");
        let keys: std::collections::BTreeSet<&str> = source
            .split('"')
            .filter(|part| {
                part.strip_prefix("rules.").is_some_and(|name| {
                    !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                })
            })
            .collect();
        assert!(keys.len() > 40, "{keys:?}");
        let (en, de) = (Lang::new("en", &[]), Lang::new("de", &[]));
        for key in keys {
            assert_ne!(en.say(key, &[]), key, "no English");
            assert_ne!(de.say(key, &[]), en.say(key, &[]), "{key}: no German");
        }
    }

    #[test]
    fn the_rule_test_speaks_the_language_it_is_given() {
        let loaded = loaded(Settings {
            skip_patterns: vec![pattern("x")],
            skip_windows: vec!["bank".into()],
            app_formats: vec![settings::AppFormats {
                app: "word".into(),
                keep: vec!["htm".into()],
                skip: vec![],
            }],
            ..Default::default()
        });
        let de = Lang::new("de", &[]);
        let german = compile(&loaded, &de);
        assert!(german.problems[0].sentence.contains("Aufzeichnung"));
        let found = german.test(typed("x"), &from("a"), &de);
        assert_eq!(found.verdict, de.say("rules.paused", &[]));
        assert_eq!(found.steps[0].sentence, de.say("rules.left-text", &[]));
        assert_eq!(found.notes[0], de.say("rules.note-no-title", &[]));
    }
}

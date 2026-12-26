// The rules between the settings and `rules.slint`. `rules.rs` includes it for the app, and
// `tests/rules_screen.rs` for its own frame, so it has no imports.

const KINDS: [(&str, &[&str]); 5] = [
    (
        "apps",
        &["skip-apps", "only-apps", "skip-windows", "skip-pages"],
    ),
    ("text", &["skip-patterns"]),
    ("formats", &["app-formats"]),
    ("groups", &["file-rules"]),
    ("clean", &["clean-replace"]),
];
const TEST: usize = KINDS.len();
const CLEAN_SWITCHES: [&str; 4] = [
    "clean-links",
    "clean-empty-lines",
    "clean-line-ends",
    "clean-clipboard",
];
const FORMATS: [(&str, &str); 5] = [
    ("text", "text/plain"),
    ("html", "text/html"),
    ("rtf", "text/rtf"),
    ("image", "image/png"),
    ("files", "text/uri-list"),
];

/// A rule that nobody has to write.
struct Ready {
    list: &'static str,
    key: &'static str,
    pattern: &'static str,
    /// Only for clean-up.
    replace: &'static str,
    sample: &'static str,
}

const fn leave_out(key: &'static str, pattern: &'static str, sample: &'static str) -> Ready {
    Ready {
        list: "skip-patterns",
        key,
        pattern,
        replace: "",
        sample,
    }
}

const fn clean(
    key: &'static str,
    pattern: &'static str,
    replace: &'static str,
    sample: &'static str,
) -> Ready {
    Ready {
        list: "clean-replace",
        key,
        pattern,
        replace,
        sample,
    }
}

/// Each knows common shapes and not all there are. `ready_made_rules_find_what_they_promise` has
/// examples of what they find and what they leave alone.
const READY: [Ready; 10] = [
    leave_out(
        "cards",
        // Only first digits that cards have, so that four years in a row are none.
        concat!(
            r"\b(?:62\d\d(?:[ .-]{0,2}\d{4}){3}[ .-]?\d{3}",
            r"|(?:2[2-7]|35|[4-6]\d)\d\d(?:[ .-]{0,2}\d{4}){3}",
            r"|3[47]\d\d[ -]?\d{6}[ -]?\d{5}",
            r"|3[0689]\d\d[ -]?\d{6}[ -]?\d{4})\b",
        ),
        "4111 1111 1111 1111",
    ),
    // Only a text that is nothing but the code. Six digits stand in many others.
    leave_out("codes", r"^\s*\d{3}[ -]?\d{3}\s*$", "492 817"),
    leave_out(
        "passwords",
        concat!(
            // The short ones are a part of other words, such as NOPASSWD in a list of rights.
            r"(?i)(?:password|passwort|kennwort|passphrase|passcode|(?:\b|_)(?:passwd|pwd|pw))",
            r#"["']?\s*[:=]\s*\S"#,
            // Pins of a circuit have numbers too, but short ones.
            r#"|\bpin["']?\s*[:=]\s*["']?\d{4}"#,
        ),
        "Password: tulip",
    ),
    leave_out(
        "keys",
        // The digit or capital sets them apart from names such as sk-estimator-html.
        concat!(
            r"\b(?:(?:sk-|[rs]k_live_|gh[pousr]_|github",
            r"_pat_|glpat-|xox[abprs]-|xapp-|npm_|hf_",
            r"|GOCSPX-|AIza)[0-9A-Za-z_-]*[0-9A-Z][0-9A-Za-z_-]{15}",
            r"|A[KS]IA[0-9A-Z]{16}\b|SG\.[0-9A-Za-z_-]{22}\.|eyJ[0-9A-Za-z_-]{8,}\.eyJ)",
        ),
        concat!("AKIA", "IOSFODNN7EXAMPLE"),
    ),
    leave_out(
        "private-keys",
        concat!(
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----",
            r"|PuTTY-User-Key-File-|---- BEGIN SSH2 ENCRYPTED PRIVATE KEY",
        ),
        concat!("-----BEGIN ", "PRIVATE KEY-----"),
    ),
    leave_out(
        "accounts",
        // The shortest one has 15 characters. Numbers of shares, parcels and taxes have fewer.
        concat!(
            r"\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2}",
            r"(?: ?[A-Z0-9]{3}|(?: ?[A-Z0-9]{4}){1,5}(?: ?[A-Z0-9]{1,3})?)\b",
        ),
        "DE02 1203 0000 0000 2020 51",
    ),
    Ready {
        list: "file-rules",
        key: "links",
        pattern: r"^\s*https?://\S+\s*$",
        replace: "",
        sample: "https://www.bahn.de/",
    },
    clean("prompts", r"(?m)^\$ ", "", "$ git status"),
    clean(
        "quotes",
        "[\u{201c}\u{201d}\u{201e}]",
        "\"",
        "\u{201c}Thursday\u{201d}",
    ),
    clean("spaces", "\u{a0}", " ", "10\u{a0}000\u{a0}\u{20ac}"),
];

/// Nobody would see the spaces at its ends.
fn quoted(text: &str) -> String {
    match text.trim() == text {
        true => text.into(),
        false => format!("\u{201c}{text}\u{201d}"),
    }
}

fn say(lang: &Lang, key: &str) -> SharedString {
    say_with(lang, key, &[])
}

fn say_with(lang: &Lang, key: &str, values: &[(&str, &str)]) -> SharedString {
    lang.say(&format!("rules-screen.{key}"), values).into()
}

fn describe(lang: &Lang, id: &str) -> Help {
    let entry = help::entry(id).expect("the ids of this file are in help.rs");
    let cost = match entry.cost {
        help::Cost::Measured(text) => text.into(),
        help::Cost::None | help::Cost::NotMeasured => "".into(),
    };
    Help {
        label: lang.label(entry).into(),
        description: lang.text(entry).into(),
        cost,
    }
}

/// The last place in a text to cut before `most` characters are over.
fn cut(text: &str, most: usize) -> usize {
    let Some((end, _)) = text.char_indices().nth(most) else {
        return text.len();
    };
    let space = text[..end].rfind(char::is_whitespace);
    space.filter(|at| *at > 0).unwrap_or(end)
}

/// The text around a match, and where the match is in it.
fn excerpt(text: &str, found: Range<usize>) -> (String, Range<usize>) {
    if text.chars().nth(180).is_none() {
        return (text.into(), found);
    }
    let before = &text[..found.start];
    let near = before.char_indices().rev().take(60).last();
    let mut from = near.map_or(found.start, |(at, _)| at);
    if from > 0 {
        let word = text[from..found.start].find(char::is_whitespace);
        from = word.map_or(from, |at| from + at);
    }
    let matched = &text[found.clone()];
    let end = found.start + cut(matched, 300);
    let to = match end == found.end {
        true => end + cut(&text[end..], 120),
        false => end,
    };
    let start = if from > 0 { "\u{2026}" } else { "" };
    let more = if to < text.len() { "\u{2026}" } else { "" };
    let shown = format!("{start}{}{more}", &text[from..to]);
    let place = start.len() + found.start - from;
    (shown, place..place + end - found.start)
}

/// Where a text begins to differ from the one it was made from.
fn first_change(before: &str, after: &str) -> usize {
    let same = before.chars().zip(after.chars());
    let same = same.take_while(|(before, after)| before == after);
    same.map(|(letter, _)| letter.len_utf8()).sum()
}

fn is_rtl(text: &str) -> bool {
    let first = text.chars().find(|c| c.is_alphabetic());
    first.is_some_and(|c| ('\u{590}'..'\u{900}').contains(&c))
}

/// The clip that was selected in the list.
#[derive(Clone)]
struct Tested {
    capture: Capture,
    source: Source,
}

/// A rule of any list.
#[derive(Clone, PartialEq)]
enum Rule {
    /// An app, a window title or a web page.
    Name(String),
    Pattern(PatternRule),
    Formats(AppFormats),
    File(FileRule),
    Clean(CleanReplace),
}

fn is_nothing(text: &Option<String>) -> bool {
    text.as_deref().is_none_or(|text| text.trim().is_empty())
}

impl Rule {
    fn new(list: &str) -> Rule {
        match list {
            "skip-patterns" => Rule::Pattern(PatternRule::default()),
            "app-formats" => Rule::Formats(AppFormats::default()),
            "file-rules" => Rule::File(FileRule::default()),
            "clean-replace" => Rule::Clean(CleanReplace::default()),
            _ => Rule::Name(String::new()),
        }
    }

    /// There is nothing in it.
    fn is_blank(&self) -> bool {
        self.lacks_something()
            && match self {
                Rule::Name(_) => true,
                Rule::Pattern(rule) => is_nothing(&rule.app),
                Rule::Formats(rule) => rule.keep.is_empty() && rule.skip.is_empty(),
                Rule::File(rule) => {
                    is_nothing(&rule.pattern) && is_nothing(&rule.app) && rule.group.is_empty()
                }
                Rule::Clean(rule) => rule.replace.is_empty() && is_nothing(&rule.app),
            }
    }

    /// It does nothing without a text that is missing.
    fn lacks_something(&self) -> bool {
        match self {
            Rule::Name(name) => name.trim().is_empty(),
            Rule::Pattern(rule) => rule.pattern.trim().is_empty(),
            Rule::Formats(rule) => rule.app.trim().is_empty(),
            Rule::File(rule) => {
                rule.group.is_empty() || is_nothing(&rule.pattern) && is_nothing(&rule.app)
            }
            Rule::Clean(rule) => rule.pattern.is_empty(),
        }
    }

    /// It writes something else into copies, and does not only take from them.
    fn rewrites(&self) -> bool {
        matches!(self, Rule::Clean(rule) if !rule.pattern.is_empty() && !rule.replace.is_empty())
    }

    fn write(&mut self, field: usize, text: &str) {
        let name = text.trim().to_string();
        let maybe = (!name.is_empty()).then(|| name.clone());
        match (self, field) {
            (Rule::Name(old), _) => *old = name,
            // The end of a line that was pasted would keep it from ever matching.
            (Rule::Pattern(rule), 0) => rule.pattern = name,
            (Rule::Pattern(rule), _) => rule.app = maybe,
            (Rule::Formats(rule), _) => rule.app = name,
            (Rule::File(rule), 0) => rule.pattern = maybe,
            (Rule::File(rule), 1) => rule.app = maybe,
            (Rule::File(rule), _) => {
                let names = name.split('/').map(str::trim).filter(|n| !n.is_empty());
                rule.group = names.map(String::from).collect();
            }
            // Here spaces can be what somebody wants to change.
            (Rule::Clean(rule), 0) => rule.pattern = text.into(),
            (Rule::Clean(rule), 1) => rule.replace = text.into(),
            (Rule::Clean(rule), _) => rule.app = maybe,
        }
    }
}

fn rules_of(settings: &Settings, list: &str) -> Vec<Rule> {
    let named = |names: &[String]| names.iter().cloned().map(Rule::Name).collect();
    match list {
        "only-apps" => named(&settings.only_apps),
        "skip-windows" => named(&settings.skip_windows),
        "skip-pages" => named(&settings.skip_pages),
        "skip-patterns" => {
            let rules = settings.skip_patterns.iter().cloned();
            rules.map(Rule::Pattern).collect()
        }
        "app-formats" => {
            let rules = settings.app_formats.iter().cloned();
            rules.map(Rule::Formats).collect()
        }
        "file-rules" => settings
            .file_rules
            .iter()
            .cloned()
            .map(Rule::File)
            .collect(),
        "clean-replace" => {
            let rules = settings.clean_replace.iter().cloned();
            rules.map(Rule::Clean).collect()
        }
        _ => named(&settings.skip_apps),
    }
}

fn set_rules(settings: &mut Settings, list: &str, rules: Vec<Rule>) {
    macro_rules! all {
        ($kind:ident) => {{
            let rules = rules.into_iter().filter_map(|rule| match rule {
                Rule::$kind(rule) => Some(rule),
                _ => None,
            });
            rules.collect()
        }};
    }
    match list {
        "only-apps" => settings.only_apps = all!(Name),
        "skip-windows" => settings.skip_windows = all!(Name),
        "skip-pages" => settings.skip_pages = all!(Name),
        "skip-patterns" => settings.skip_patterns = all!(Pattern),
        "app-formats" => settings.app_formats = all!(Formats),
        "file-rules" => settings.file_rules = all!(File),
        "clean-replace" => settings.clean_replace = all!(Clean),
        _ => settings.skip_apps = all!(Name),
    }
}

fn every_list() -> impl Iterator<Item = &'static str> {
    KINDS.iter().flat_map(|(_, lists)| *lists).copied()
}

#[derive(Clone)]
struct Kept {
    id: i32,
    rule: Rule,
    /// Somebody added it and has not closed it on purpose since.
    unfinished: bool,
    /// The rule with a text that stood in a field when the window went away. It does not count until
    /// it is handed over.
    typed: Option<Rule>,
}

impl Kept {
    /// It is on the screen but not in the settings. A new rule without a text is none yet. One for
    /// clean-up would remove what it finds until its replacement is written, so it waits for that or
    /// until somebody closes it and means it like this.
    fn waits(&self) -> bool {
        let removes = matches!(&self.rule, Rule::Clean(rule) if rule.replace.is_empty());
        self.unfinished && (removes || self.rule.is_blank())
    }

    /// The rule with another text in one of its fields, or the key of the sentence that says why the
    /// text is not taken.
    fn with(&self, field: usize, text: &str) -> Result<Rule, &'static str> {
        let mut rule = self.rule.clone();
        rule.write(field, text);
        // Only a new one may be without its text. What protected something would be gone otherwise.
        let loses = !self.rule.lacks_something() && rule.lacks_something()
            || !self.rule.is_blank() && rule.is_blank();
        match loses && text.trim().is_empty() {
            true => Err("rules.unfinished"),
            false => Ok(rule),
        }
    }
}

/// The rule that was removed last.
struct Gone {
    list: &'static str,
    at: usize,
    kept: Kept,
}

/// The id of a list with its rules and those that are ready-made.
type Shown = (&'static str, Rc<VecModel<RuleRow>>, Rc<VecModel<ReadyRule>>);

struct Desk {
    lang: Arc<Lang>,
    /// What is saved and in force.
    loaded: Loaded,
    compiled: Compiled,
    /// The rules of each list as the screen has them. `loaded` has the same in the same order, but
    /// not one that `waits`.
    rules: HashMap<&'static str, Vec<Kept>>,
    last_id: i32,
    /// What is wrong with those for clean-up that wait.
    wrong: HashMap<i32, SharedString>,
    gone: Option<Gone>,
    clip: Option<Tested>,
    /// The test takes longer than until the next key, so whoever holds this runs it and hands what
    /// it found to `show_found`.
    slow: bool,
    /// How often the test was started. An answer to an earlier one is too late.
    tests: u64,
    /// The clip for the test is on its way.
    loading: bool,

    kinds: Rc<VecModel<RuleKind>>,
    switches: Rc<VecModel<RuleSwitch>>,
    /// Of the kind that is shown.
    shown: Vec<Shown>,
    lists: Rc<VecModel<RuleList>>,
    fields: Rc<VecModel<RuleField>>,
    parts: Rc<VecModel<RuleSwitch>>,
    open: i32,
}

/// Changes only the rows that differ, so that the others keep the focus.
fn bring<T: Clone + PartialEq + 'static>(
    model: &VecModel<T>,
    rows: Vec<T>,
    same: impl Fn(&T, &T) -> bool,
) {
    let (mut at, count) = (0, rows.len());
    while let Some(old) = model.row_data(at) {
        if rows.iter().any(|row| same(row, &old)) {
            at += 1;
        } else {
            model.remove(at);
        }
    }
    for (at, row) in rows.into_iter().enumerate() {
        match model.row_data(at) {
            Some(old) if old == row => {}
            Some(old) if same(&old, &row) => model.set_row_data(at, row),
            _ => model.insert(at, row),
        }
    }
    // Left over from rows that changed places.
    while model.row_count() > count {
        model.remove(count);
    }
}

impl Desk {
    fn new(loaded: Loaded, lang: impl Into<Arc<Lang>>) -> Desk {
        let lang = lang.into();
        let settings = loaded.settings.clone();
        let mut desk = Desk {
            compiled: compile(&loaded, &lang),
            lang,
            loaded,
            rules: HashMap::new(),
            last_id: 0,
            wrong: HashMap::new(),
            gone: None,
            clip: None,
            slow: false,
            tests: 0,
            loading: false,
            kinds: Rc::default(),
            switches: Rc::default(),
            shown: Vec::new(),
            lists: Rc::default(),
            fields: Rc::default(),
            parts: Rc::default(),
            open: 0,
        };
        desk.take_settings(settings);
        desk
    }

    fn next_id(&mut self) -> i32 {
        self.last_id += 1;
        self.last_id
    }

    /// Before the screen opens, and after every change of the settings that was not made here. A
    /// rule that is still the same keeps its id. True if the one that somebody writes in is gone.
    /// Then the screen has to open again.
    fn take_settings(&mut self, settings: Settings) -> bool {
        self.loaded.settings = settings;
        for list in every_list() {
            let old = self.rules.remove(list).unwrap_or_default();
            let (waiting, mut old): (Vec<_>, Vec<_>) = old.into_iter().partition(Kept::waits);
            let mut rules = Vec::new();
            for rule in rules_of(&self.loaded.settings, list) {
                let same = old.iter().position(|kept| kept.rule == rule);
                rules.push(match same {
                    Some(at) => old.remove(at),
                    None => Kept {
                        id: self.next_id(),
                        rule,
                        unfinished: false,
                        typed: None,
                    },
                });
            }
            rules.extend(waiting);
            self.rules.insert(list, rules);
        }
        self.change();
        self.open != 0 && self.find(self.open).is_none()
    }

    fn all(&self, list: &str) -> &[Kept] {
        self.rules.get(list).map_or(&[], |rules| rules)
    }

    /// Those of the settings, at the places that `compiled` gives them.
    fn in_force(&self, list: &str) -> impl Iterator<Item = &Kept> {
        let all = self.all(list).iter();
        all.filter(|kept| !kept.waits())
    }

    /// The list and the row of a rule. It may be gone.
    fn find(&self, id: i32) -> Option<(&'static str, usize)> {
        self.rules.iter().find_map(|(list, rules)| {
            let at = rules.iter().position(|kept| kept.id == id)?;
            Some((*list, at))
        })
    }

    fn kept_mut(&mut self, id: i32) -> Option<&mut Kept> {
        self.rules.values_mut().flatten().find(|kept| kept.id == id)
    }

    /// Nothing that was removed before can be put back after it.
    fn change(&mut self) {
        self.gone = None;
        self.commit();
    }

    fn commit(&mut self) {
        for list in every_list() {
            let rules = self.in_force(list).map(|kept| kept.rule.clone());
            let rules = rules.collect();
            set_rules(&mut self.loaded.settings, list, rules);
        }
        let waiting = self.all("clean-replace").iter().filter(|kept| kept.waits());
        let waiting: Vec<_> = waiting
            .filter_map(|kept| match &kept.rule {
                Rule::Clean(rule) => Some((kept.id, rule.clone())),
                _ => None,
            })
            .collect();
        self.wrong.clear();
        if !waiting.is_empty() {
            let first = self.loaded.settings.clean_replace.len();
            let rules = waiting.iter().map(|(_, rule)| rule.clone());
            self.loaded.settings.clean_replace.extend(rules);
            let compiled = compile(&self.loaded, &self.lang);
            let wrong = |at| problem(&compiled, "clean-replace", Some(at));
            let places = waiting.iter().zip(first..);
            self.wrong = places.map(|((id, _), at)| (*id, wrong(at))).collect();
            self.loaded.settings.clean_replace.truncate(first);
        }
        self.compiled = compile(&self.loaded, &self.lang);
    }

    fn kind(&self, at: usize) -> RuleKind {
        let lang = &self.lang;
        let Some((id, lists)) = KINDS.get(at) else {
            return RuleKind {
                id: "test".into(),
                name: describe(lang, "rule-test").label,
                apart: true,
                ..Default::default()
            };
        };
        let settings = &self.loaded.settings;
        let mut rules: usize = lists.iter().map(|list| self.in_force(list).count()).sum();
        if *id == "clean" {
            let switches = [
                settings.clean_links,
                settings.clean_empty_lines,
                settings.clean_line_ends,
            ];
            rules += switches.iter().filter(|on| **on).count();
        }
        // A list without a rule that can be used is a problem of its own.
        let problems = self.compiled.problems.iter();
        let (single, whole): (Vec<_>, Vec<_>) = problems
            .filter(|p| lists.contains(&p.list))
            .partition(|p| p.at.is_some());
        let unused = single.len().max(whole.len());
        let note = match unused {
            0 => String::new(),
            _ => lang.count("rules-screen.unused", unused as u64, &[]),
        };
        let mut spoken = lang.count("rules-screen.rules", rules as u64, &[]);
        if unused > 0 {
            spoken = format!("{spoken}, {note}");
        }
        RuleKind {
            id: (*id).into(),
            name: say(lang, id),
            section: match *id {
                "apps" => say(lang, "not-saved"),
                "formats" => say(lang, "saved-otherwise"),
                _ => "".into(),
            },
            apart: false,
            count: match rules {
                0 => "".into(),
                _ => rules.to_string().into(),
            },
            note: note.into(),
            spoken: spoken.into(),
        }
    }

    fn format_names(&self, names: &[&str]) -> String {
        let names = names.iter().map(|name| {
            match FORMATS
                .iter()
                .any(|(short, _)| short.eq_ignore_ascii_case(name))
            {
                true => {
                    say(&self.lang, &format!("format.{}", name.to_ascii_lowercase())).to_string()
                }
                false => name.to_string(),
            }
        });
        names.collect::<Vec<_>>().join(", ")
    }

    /// What a person calls the rule, and whether that is a pattern.
    fn name(&self, rule: &Rule) -> (SharedString, bool) {
        let (list, pattern) = match rule {
            Rule::Name(name) => return (name.into(), false),
            Rule::Formats(rule) => return (rule.app.as_str().into(), false),
            Rule::Pattern(rule) => ("skip-patterns", &rule.pattern),
            Rule::Clean(rule) => ("clean-replace", &rule.pattern),
            Rule::File(rule) => match &rule.pattern {
                Some(pattern) => ("file-rules", pattern),
                None => return (rule.app.clone().unwrap_or_default().into(), false),
            },
        };
        let mut ready = READY.iter().filter(|ready| ready.list == list);
        match ready.find(|ready| ready.pattern == pattern) {
            Some(ready) => (say(&self.lang, &format!("ready-made.{}", ready.key)), false),
            None => (quoted(pattern).into(), true),
        }
    }

    /// What a ready-made rule takes beyond its name.
    fn also(&self, pattern: &str) -> Option<String> {
        let is_it = |ready: &Ready| ready.key == "passwords" && ready.pattern == pattern;
        let found = READY.iter().any(is_it);
        found.then(|| say(&self.lang, "ready-made.passwords-also").into())
    }

    fn detail(&self, rule: &Rule) -> String {
        let lang = &self.lang;
        let mut parts = Vec::new();
        let app = match rule {
            Rule::Name(_) => None,
            Rule::Pattern(rule) => {
                parts.extend(self.also(&rule.pattern));
                rule.app.as_ref()
            }
            Rule::Clean(rule) => {
                let text = rule.replace.as_str();
                if rule.pattern.is_empty() {
                } else if text.is_empty() {
                    parts.push(say(lang, "removed").to_string());
                } else if text.chars().all(|letter| letter == ' ') {
                    let spaces = text.chars().count() as u64;
                    parts.push(lang.count("rules-screen.spaces", spaces, &[]));
                } else {
                    let text = quoted(text);
                    parts.push(say_with(lang, "becomes", &[("text", &text)]).to_string());
                }
                rule.app.as_ref()
            }
            Rule::Formats(rule) => {
                let (formats, rest) = formats(rule);
                let named = |on| -> Vec<&str> {
                    let chosen = formats.iter().filter(|(_, is_on)| *is_on == on);
                    chosen.map(|(name, _)| *name).collect()
                };
                let (on, off) = (named(true), named(false));
                if !rest {
                    parts.push(self.format_names(&on));
                } else if !off.is_empty() {
                    let names = self.format_names(&off);
                    parts.push(say_with(lang, "without", &[("formats", &names)]).to_string());
                }
                None
            }
            Rule::File(rule) => {
                if !rule.group.is_empty() {
                    let group = rule.group.join(" / ");
                    parts.push(say_with(lang, "into", &[("group", &group)]).to_string());
                }
                rule.app.as_ref().filter(|_| rule.pattern.is_some())
            }
        };
        if let Some(app) = app {
            parts.push(say_with(lang, "only-in", &[("app", app)]).to_string());
        }
        parts.join(", ")
    }

    fn rows(&self, list: &'static str) -> Vec<RuleRow> {
        let mut places = 0..;
        let row = |kept: &Kept| {
            let (name, code) = self.name(&kept.rule);
            let waits = kept.waits();
            let wrong = match waits {
                true => self.wrong.get(&kept.id).cloned().unwrap_or_default(),
                false => problem(&self.compiled, list, places.next()),
            };
            RuleRow {
                id: kept.id,
                name,
                code,
                // One that waits removes nothing.
                detail: match waits {
                    true => "".into(),
                    false => self.detail(&kept.rule).into(),
                },
                problem: match waits && wrong.is_empty() && self.open != kept.id {
                    true => self.lang.say("rules.unfinished", &[]).into(),
                    false => wrong,
                },
                pending: match kept.typed.is_some() && !waits {
                    true => say(&self.lang, "pending"),
                    false => "".into(),
                },
            }
        };
        self.all(list).iter().map(row).collect()
    }

    fn ready(&self, list: &str) -> Vec<ReadyRule> {
        let has = |pattern: &str| {
            self.all(list).iter().any(|kept| match &kept.rule {
                Rule::Pattern(rule) => rule.pattern == pattern,
                Rule::Clean(rule) => rule.pattern == pattern,
                Rule::File(rule) => rule.pattern.as_deref() == Some(pattern),
                _ => false,
            })
        };
        let left = READY.iter().filter(|r| r.list == list && !has(r.pattern));
        left.map(|ready| ReadyRule {
            id: ready.key.into(),
            name: say(&self.lang, &format!("ready-made.{}", ready.key)),
            sample: match self.also(ready.pattern) {
                Some(also) => format!("{}, {also}", ready.sample).into(),
                None => ready.sample.into(),
            },
        })
        .collect()
    }

    fn list_row(&self, (list, rules, ready): &Shown) -> RuleList {
        let gone = self.gone.as_ref().filter(|gone| gone.list == *list);
        RuleList {
            id: (*list).into(),
            help: describe(&self.lang, list),
            problem: problem(&self.compiled, list, None),
            add: say(&self.lang, &format!("add.{list}")),
            rules: rules.clone().into(),
            ready: ready.clone().into(),
            gone: gone.map_or("".into(), |gone| {
                let name = match self.name(&gone.kept.rule).0 {
                    name if name.is_empty() => say(&self.lang, "unnamed"),
                    name => name,
                };
                let short = &name[..cut(&name, 60)];
                let more = if short.len() < name.len() {
                    "\u{2026}"
                } else {
                    ""
                };
                let short = format!("{short}{more}");
                say_with(&self.lang, "taken-out", &[("rule", &short)])
            }),
            gone_at: gone.map_or(-1, |gone| gone.at as i32),
        }
    }

    fn switch_rows(&self) -> Vec<RuleSwitch> {
        let settings = &self.loaded.settings;
        let state = settings_view::State::default();
        let sections = settings_view::sections(settings, state, &self.lang);
        let rows = CLEAN_SWITCHES.iter().map(|id| {
            let item = settings_view::item(&sections, id).expect("a setting");
            RuleSwitch {
                id: (*id).into(),
                help: describe(&self.lang, id),
                on: item.widget == settings_view::Widget::Switch(true),
                held: item.held.clone().unwrap_or_default().into(),
                locked: false,
            }
        });
        rows.collect()
    }

    fn field_rows(&self, list: &str, rule: &Rule) -> Vec<RuleField> {
        let lang = &self.lang;
        let field = |key: &str, value: &str| RuleField {
            help: Help {
                label: say(lang, &format!("field.{key}")),
                description: match key {
                    "only-app" => "".into(),
                    _ => say(lang, &format!("field.{key}-help")),
                },
                cost: "".into(),
            },
            value: value.into(),
            pending: false,
            hint: match key {
                "only-app" => say(lang, "every-app"),
                _ => "".into(),
            },
            code: key == "pattern" && matches!(rule, Rule::Pattern(_) | Rule::Clean(_)),
        };
        let app = |app: &Option<String>| field("only-app", app.as_deref().unwrap_or(""));
        match rule {
            Rule::Pattern(rule) => vec![field("pattern", &rule.pattern), app(&rule.app)],
            Rule::Formats(rule) => vec![field("app", &rule.app)],
            Rule::File(rule) => vec![
                field("pattern", rule.pattern.as_deref().unwrap_or("")),
                app(&rule.app),
                field("group", &rule.group.join(" / ")),
            ],
            Rule::Clean(rule) => vec![
                field("pattern", &rule.pattern),
                field("replace", &rule.replace),
                app(&rule.app),
            ],
            Rule::Name(name) => match list {
                "skip-windows" => vec![field("title", name)],
                "skip-pages" => vec![field("page", name)],
                _ => vec![field("app", name)],
            },
        }
    }

    /// Those of an open rule. What was typed before the window went away stands there again.
    fn open_fields(&self, list: &str, kept: &Kept) -> Vec<RuleField> {
        let mut rows = self.field_rows(list, kept.typed.as_ref().unwrap_or(&kept.rule));
        for (row, old) in rows.iter_mut().zip(self.field_rows(list, &kept.rule)) {
            row.pending = row.value != old.value;
        }
        rows
    }

    fn part_rows(&self, rule: &Rule) -> Vec<RuleSwitch> {
        let Rule::Formats(rule) = rule else {
            return Vec::new();
        };
        let (formats, rest) = formats(rule);
        let only = formats.iter().filter(|(_, on)| *on).count() + usize::from(rest) == 1;
        let row = |id: &str, name: SharedString, on: bool| RuleSwitch {
            id: id.into(),
            help: Help {
                label: name,
                ..Default::default()
            },
            on,
            held: match on && only {
                true => say(&self.lang, "last-format"),
                false => "".into(),
            },
            locked: on && only,
        };
        let named = formats.iter();
        let mut rows: Vec<_> = named
            .map(|(name, on)| row(name, self.format_names(&[*name]).into(), *on))
            .collect();
        rows.push(row("rest", say(&self.lang, "format.rest"), rest));
        rows
    }

    /// The key of the sentence that says why the text is not taken.
    fn edit(&mut self, id: i32, field: usize, text: &str) -> Result<(), &'static str> {
        let kept = self.kept_mut(id).ok_or("rules-screen.gone")?;
        let rule = kept.with(field, text)?;
        kept.typed = None;
        if rule != kept.rule {
            kept.rule = rule;
            self.commit();
        }
        Ok(())
    }

    /// The window went away while this text stands in a field. A new rule takes it, since the person
    /// may be gone for good. One that is in force goes on as it was, because a letter typed over its
    /// pattern can match nearly every copy. One for clean-up must not begin to change copies either.
    fn look_away(&mut self, id: i32, field: usize, text: &str) {
        let Some(kept) = self.kept_mut(id).filter(|kept| kept.unfinished) else {
            return;
        };
        if let Ok(rule) = kept.with(field, text)
            && !rule.rewrites()
        {
            kept.typed = None;
            kept.rule = rule;
            self.commit();
        }
    }

    /// Without Enter or Esc. What does not count yet stays with the rule.
    fn put_aside(&mut self, id: i32, field: Option<usize>, text: &str) {
        if let Some(field) = field {
            self.look_away(id, field, text);
        }
        self.open = 0;
        let Some(kept) = self.kept_mut(id) else {
            return;
        };
        let typed = field.and_then(|field| kept.with(field, text).ok());
        kept.typed = typed.filter(|rule| *rule != kept.rule);
        kept.unfinished = kept.waits();
        if kept.unfinished && kept.rule.is_blank() {
            self.remove(id);
        }
    }

    /// Back to the text that counts.
    fn drop_typed(&mut self, id: i32) {
        if let Some(kept) = self.kept_mut(id) {
            kept.typed = None;
        }
    }

    fn switch_part(&mut self, id: i32, part: &str, on: bool) {
        let Some(Rule::Formats(rule)) = self.kept_mut(id).map(|kept| &mut kept.rule) else {
            return;
        };
        let (named, mut rest) = formats(rule);
        let mut named: Vec<_> = named
            .into_iter()
            .map(|(name, on)| (name.to_string(), on))
            .collect();
        if part == "rest" {
            rest = on;
        }
        for (name, is_on) in &mut named {
            // `text/*` cannot stay off when HTML goes on.
            if name == part || covers(name, part) || covers(part, name) {
                *is_on = on;
            }
        }
        let of = |wanted: bool| {
            let chosen = named.iter().filter(move |(_, on)| *on == wanted);
            chosen.map(|(name, _)| name.clone()).collect()
        };
        (rule.keep, rule.skip) = match rest {
            true => (Vec::new(), of(false)),
            false => (of(true), Vec::new()),
        };
        self.change();
    }

    fn push(&mut self, list: &str, rule: Rule, unfinished: bool) -> i32 {
        let id = self.next_id();
        match self.rules.get_mut(list) {
            Some(rules) => rules.push(Kept {
                id,
                rule,
                unfinished,
                typed: None,
            }),
            None => return 0,
        }
        id
    }

    /// The screen opens it at once.
    fn add(&mut self, list: &str) -> i32 {
        self.open = self.push(list, Rule::new(list), true);
        self.open
    }

    fn take(&mut self, list: &str, key: &str) -> i32 {
        let Some(ready) = READY.iter().find(|r| r.list == list && r.key == key) else {
            return 0;
        };
        let pattern = ready.pattern.to_string();
        let rule = match list {
            "file-rules" => Rule::File(FileRule {
                app: None,
                pattern: Some(pattern),
                group: vec![say(&self.lang, &format!("ready-made.{key}-group")).into()],
            }),
            "clean-replace" => Rule::Clean(CleanReplace {
                pattern,
                replace: ready.replace.into(),
                app: None,
            }),
            _ => Rule::Pattern(PatternRule { pattern, app: None }),
        };
        let id = self.push(list, rule, false);
        self.change();
        id
    }

    fn remove(&mut self, id: i32) {
        let Some((list, at)) = self.find(id) else {
            return;
        };
        if self.open == id {
            self.open = 0;
        }
        let Some(rules) = self.rules.get_mut(list) else {
            return;
        };
        let kept = rules.remove(at);
        // Of a new one without a text there is nothing to put back.
        if !(kept.unfinished && kept.rule.is_blank()) {
            self.gone = Some(Gone { list, at, kept });
            self.commit();
        }
    }

    fn put_back(&mut self) {
        if let Some(gone) = self.gone.take()
            && let Some(rules) = self.rules.get_mut(gone.list)
        {
            rules.insert(gone.at.min(rules.len()), gone.kept);
            self.commit();
        }
    }

    /// On purpose.
    fn close(&mut self, id: i32) {
        self.open = 0;
        let Some(kept) = self.kept_mut(id) else {
            return;
        };
        kept.typed = None;
        if kept.unfinished && kept.rule.is_blank() {
            self.remove(id);
            return;
        }
        let waited = kept.waits();
        kept.unfinished = false;
        if waited {
            self.commit();
        }
    }

    /// The verdict with the rules by name. `RuleTest::verdict` only says "a rule".
    fn verdict(&self, tested: &Tested, found: &RuleTest) -> SharedString {
        let lang = &self.lang;
        let named = |lists: &[&str]| {
            let steps = found.steps.iter().filter(|s| lists.contains(&s.list));
            let names: Vec<_> = steps
                .map(|s| self.step_name(s.list, s.at).0.to_string())
                .collect();
            names.join(", ")
        };
        match &found.outcome {
            Outcome::LeftOut { .. } if !found.steps.is_empty() => {
                let step = &found.steps[0];
                let rule = self.step_name(step.list, step.at).0;
                say_with(lang, "test.left-out", &[("rule", &rule)])
            }
            Outcome::Save {
                capture,
                partly: false,
                group,
                cleaned,
                ..
            } => {
                let dropped: Vec<&str> = tested
                    .capture
                    .formats
                    .iter()
                    .filter(|f| !capture.formats.contains(f))
                    .map(|f| {
                        let short = FORMATS.iter().find(|(_, name)| *name == f.name);
                        short.map_or(f.name.as_str(), |(short, _)| short)
                    })
                    .collect();
                let formats = self.format_names(&dropped);
                match (dropped.is_empty(), cleaned, group) {
                    (false, Some(_), _) => {
                        say_with(lang, "test.fewer-changed", &[("formats", &formats)])
                    }
                    (false, None, _) => {
                        let rule = named(&["app-formats"]);
                        let values = [("formats", formats.as_str()), ("rule", &rule)];
                        say_with(lang, "test.fewer", &values)
                    }
                    (true, Some(_), _) => {
                        let mut lists = CLEAN_SWITCHES.to_vec();
                        lists.push("clean-replace");
                        say_with(lang, "test.changed", &[("rule", &named(&lists))])
                    }
                    (true, None, Some(group)) => {
                        let group = group.join(" / ");
                        say_with(lang, "test.saved-into", &[("group", &group)])
                    }
                    (true, None, None) => say(lang, "test.saved"),
                }
            }
            _ => found.verdict.as_str().into(),
        }
    }

    /// The name of what did something, the list it is in, and its id. A switch is in no list and has
    /// the id 0.
    fn step_name(&self, list: &str, at: Option<usize>) -> (SharedString, SharedString, i32) {
        let label = describe(&self.lang, list).label;
        match at {
            Some(at) => match self.in_force(list).nth(at) {
                Some(kept) => (self.name(&kept.rule).0, label, kept.id),
                None => ("".into(), label, 0),
            },
            None => (label, "".into(), 0),
        }
    }

    /// The test runs off the window's thread, since patterns can take a while.
    fn start_test(&mut self, rules: &Rules) {
        self.tests += 1;
        rules.set_steps(ModelRc::new(VecModel::<RuleStep>::default()));
        rules.set_notes(ModelRc::new(VecModel::<SharedString>::default()));
        rules.set_result("".into());
        rules.set_tested("".into());
        let key = match self.clip.is_some() || self.loading {
            true => "test.checking",
            false => "test.nothing",
        };
        rules.set_verdict(say(&self.lang, key));
        if !self.slow {
            self.show_test(rules);
        }
    }

    fn show_test(&self, rules: &Rules) {
        let Some(tested) = &self.clip else {
            return;
        };
        let found = self
            .compiled
            .test(tested.capture.clone(), &tested.source, &self.lang);
        self.show_found(rules, found);
    }

    fn show_found(&self, rules: &Rules, found: RuleTest) {
        let lang = &self.lang;
        let Some(tested) = &self.clip else {
            return;
        };
        let text = found.text.clone().unwrap_or_default();
        let steps = found.steps.iter().map(|step| {
            let kind = KINDS
                .iter()
                .position(|(_, lists)| lists.contains(&step.list));
            let (name, place, rule) = self.step_name(step.list, step.at);
            let (shown, marked) = match &step.matched {
                Some(range) => excerpt(&text, range.clone()),
                None => (String::new(), 0..0),
            };
            let matched = say_with(lang, "test.matched", &[("text", &shown[marked.clone()])]);
            RuleStep {
                kind: kind.unwrap_or(TEST - 1) as i32,
                rule,
                help: Help {
                    label: name,
                    description: step.sentence.as_str().into(),
                    cost: "".into(),
                },
                place,
                from: marked.start as i32,
                to: marked.end as i32,
                rtl: is_rtl(&text),
                excerpt: shown.into(),
                spoken: matched,
            }
        });
        rules.set_steps(ModelRc::new(steps.collect::<VecModel<_>>()));
        rules.set_verdict(self.verdict(tested, &found));
        let app = tested.source.program.clone().or(tested.source.path.clone());
        let line = text.lines().find(|line| !line.trim().is_empty());
        let about: Vec<String> = [app, line.map(|line| line.trim().to_string())]
            .into_iter()
            .flatten()
            .collect();
        rules.set_tested(about.join(": ").into());
        if let Outcome::Save {
            cleaned: Some(cleaned),
            ..
        } = &found.outcome
        {
            let change = first_change(&text, cleaned);
            rules.set_result(excerpt(cleaned, change..change).0.into());
            rules.set_result_rtl(is_rtl(cleaned));
        }
        let notes = found.notes.iter().map(SharedString::from);
        rules.set_notes(ModelRc::new(notes.collect::<VecModel<_>>()));
    }

    /// Everything that a change of the rules can change on the screen.
    fn draw(&self, rules: &Rules) {
        let kinds = (0..=TEST).map(|at| self.kind(at)).collect();
        bring(&self.kinds, kinds, |a, b| a.id == b.id);
        for (list, rows, ready) in &self.shown {
            bring(rows, self.rows(list), |a, b| a.id == b.id);
            bring(ready, self.ready(list), |a, b| a.id == b.id);
        }
        let lists = self.shown.iter().map(|shown| self.list_row(shown));
        bring(&self.lists, lists.collect(), |a, b| a.id == b.id);
        if self.switches.row_count() > 0 {
            bring(&self.switches, self.switch_rows(), |a, b| a.id == b.id);
        }
        if let Some((list, at)) = self.find(self.open) {
            let kept = &self.all(list)[at];
            let same = |a: &RuleField, b: &RuleField| a.help.label == b.help.label;
            bring(&self.fields, self.open_fields(list, kept), same);
            bring(&self.parts, self.part_rows(&kept.rule), |a, b| a.id == b.id);
        }
        // Without the settings it is not known what to leave out, and no rule is to blame for that.
        let (paused, go_on) = match (self.loaded.pause_recording, self.compiled.paused()) {
            (true, _) => (
                self.lang.say("rules.unread-settings", &[]).into(),
                say(&self.lang, "go-on"),
            ),
            (false, true) => (self.lang.say("rules.paused", &[]).into(), "".into()),
            (false, false) => ("".into(), "".into()),
        };
        rules.set_paused(paused);
        rules.set_go_on(go_on);
    }

    fn show_kind(&mut self, rules: &Rules, id: &str) {
        let of_kind = KINDS.iter().find(|(kind, _)| *kind == id);
        let shown = of_kind.map_or(&[][..], |(_, lists)| *lists);
        self.shown = shown
            .iter()
            .map(|list| (*list, Rc::default(), Rc::default()))
            .collect();
        self.lists = Rc::default();
        let switches = match id {
            "clean" => self.switch_rows(),
            _ => Vec::new(),
        };
        self.switches = Rc::new(VecModel::from(switches));
        rules.set_switches(self.switches.clone().into());
        self.draw(rules);
        rules.set_lists(self.lists.clone().into());
        if id == "test" {
            self.start_test(rules);
        }
    }

    fn show_rule(&mut self, rules: &Rules, id: i32) {
        self.open = id;
        // New ones, because the fields of another rule may have the same names.
        self.fields = Rc::default();
        self.parts = Rc::default();
        if let Some((list, at)) = self.find(id) {
            let kept = &self.all(list)[at];
            self.fields.extend(self.open_fields(list, kept));
            self.parts.extend(self.part_rows(&kept.rule));
        }
        rules.set_fields(self.fields.clone().into());
        rules.set_parts(self.parts.clone().into());
    }
}

/// The sentence for a rule at a place of its list, or for the list as a whole.
fn problem(compiled: &Compiled, list: &str, at: Option<usize>) -> SharedString {
    let mut problems = compiled.problems.iter();
    let found = problems.find(|p| p.list == list && p.at == at);
    found.map_or("".into(), |p| p.sentence.as_str().into())
}

/// Whether a name that somebody wrote by hand stands for one of the common formats too.
/// shortcut: knows one `*` and no `?`. Use `glob_match` of the core when it is public.
fn covers(name: &str, format: &str) -> bool {
    let Some((short, full)) = FORMATS.iter().find(|(short, _)| *short == format) else {
        return false;
    };
    let name = name.trim().to_ascii_lowercase();
    match name.split_once('*') {
        Some((start, end)) => {
            let fits = full.len() >= start.len() + end.len();
            fits && full.starts_with(start) && full.ends_with(end)
        }
        None => name == *short || name == *full,
    }
}

/// The formats a rule names and the five common ones, each with whether it is saved, and whether
/// all others are.
fn formats(rule: &AppFormats) -> (Vec<(&str, bool)>, bool) {
    let has = |list: &[String], name: &str| {
        let mut list = list.iter();
        list.any(|other| other.eq_ignore_ascii_case(name) || covers(other, name))
    };
    let mut names: Vec<&str> = FORMATS.iter().map(|(short, _)| *short).collect();
    for name in rule.keep.iter().chain(&rule.skip) {
        let mut known = names.iter();
        let is_known = |other: &&str| {
            other.eq_ignore_ascii_case(name) || !name.contains('*') && covers(name, other)
        };
        if !known.any(is_known) {
            names.push(name);
        }
    }
    let rest = rule.keep.is_empty();
    let named = names.into_iter().map(|name| {
        let on = (rest || has(&rule.keep, name)) && !has(&rule.skip, name);
        (name, on)
    });
    (named.collect(), rest)
}

/// `after` comes after every callback that can have changed the rules, when the desk is free again.
fn connect(frame: &Frame, desk: &Rc<RefCell<Desk>>, after: Rc<dyn Fn()>) {
    let rules = frame.global::<Rules>();
    {
        let desk = desk.borrow();
        let lang = &desk.lang;
        rules.set_title(lang.area(help::Area::Recording).into());
        rules.set_ready_label(say(lang, "ready"));
        rules.set_unnamed(say(lang, "unnamed"));
        rules.set_undo(say(lang, "undo"));
        rules.set_result_label(say(lang, "test.result"));
        rules.set_notes_label(say(lang, "test.notes"));
        rules.set_remove(Help {
            label: say(lang, "remove"),
            ..Default::default()
        });
        rules.set_kinds(desk.kinds.clone().into());
        desk.draw(&rules);
    }

    macro_rules! on {
        ($set:ident, |$desk:ident, $rules:ident $(, $arg:ident)*| $body:expr) => {{
            let (desk, frame, after) = (desk.clone(), frame.as_weak(), after.clone());
            rules.$set(move |$($arg),*| {
                let frame = frame.unwrap();
                let $rules = frame.global::<Rules>();
                // The desk has to be free for `after`, which saves and may come back here.
                let done = {
                    let $desk = &mut *desk.borrow_mut();
                    $body
                };
                after();
                done
            });
        }};
    }
    on!(on_chose, |desk, rules, kind| desk.show_kind(&rules, &kind));
    on!(on_switched, |desk, rules, id, on| {
        let set = desk.loaded.settings.set(&id, on.into());
        set.expect("a switch");
        desk.change();
        desk.draw(&rules);
    });
    on!(on_went_on, |desk, rules| {
        desk.loaded.pause_recording = false;
        desk.commit();
        desk.draw(&rules);
        if rules.get_kind() == TEST as i32 {
            desk.start_test(&rules);
        }
    });
    on!(on_added, |desk, rules, list| {
        let id = desk.add(&list);
        desk.draw(&rules);
        id
    });
    on!(on_took, |desk, rules, list, ready| {
        let id = desk.take(&list, &ready);
        desk.draw(&rules);
        id
    });
    on!(on_opened, |desk, rules, id| {
        desk.show_rule(&rules, id);
        desk.draw(&rules);
    });
    on!(on_edited, |desk, rules, id, field, text| {
        match desk.edit(id, field as usize, &text) {
            Ok(()) => {
                desk.draw(&rules);
                true
            }
            Err(why) => {
                rules.set_refusal(desk.lang.say(why, &[]).into());
                false
            }
        }
    });
    on!(on_part_switched, |desk, rules, id, part, on| {
        desk.switch_part(id, &part, on);
        desk.draw(&rules);
    });
    on!(on_looked_away, |desk, rules, id, field, text| {
        desk.look_away(id, field as usize, &text);
        desk.draw(&rules);
    });
    on!(on_dropped, |desk, rules, id| {
        desk.drop_typed(id);
        desk.draw(&rules);
    });
    on!(on_closed, |desk, rules, id| {
        desk.close(id);
        desk.draw(&rules);
    });
    on!(on_put_aside, |desk, rules, id, field, text| {
        desk.put_aside(id, usize::try_from(field).ok(), &text);
        desk.draw(&rules);
    });
    on!(on_removed, |desk, rules, id| {
        desk.remove(id);
        desk.draw(&rules);
    });
    on!(on_undone, |desk, rules| {
        desk.put_back();
        desk.draw(&rules);
    });
    on!(on_left, |desk, rules| {
        desk.gone = None;
        desk.draw(&rules);
    });
}

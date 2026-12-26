use std::fmt;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::bounded::{Clock, Exceeded, Replacer};
use crate::{App, AppList, Reason};

/// For all rules together, however long the text is.
const TIME_LIMIT: Duration = Duration::from_millis(80);
const MAX_GROWTH: usize = 4 * 1024 * 1024;

/// Names of the parameters that `StripTrackers` removes, in any case. A star at the
/// end stands for any ending. docs/cleaning.md lists them with their origin.
pub const TRACKERS: &[&str] = &[
    "utm_*",
    "_ga",
    "_gl",
    "gclid",
    "gclsrc",
    "dclid",
    "gbraid",
    "wbraid",
    "srsltid",
    "fbclid",
    "igsh",
    "igshid",
    "msclkid",
    "ttclid",
    "twclid",
    "li_fat_id",
    "epik",
    "sccid",
    "rdt_cid",
    "yclid",
    "ysclid",
    "_openstat",
    "mc_cid",
    "mc_eid",
    "mkt_tok",
    "_hsenc",
    "_hsmi",
    "__hssc",
    "__hstc",
    "__hsfp",
    "vero_id",
    "oly_anon_id",
    "oly_enc_id",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub action: Action,
    /// Only for copies from this app, matched like the apps in `RuleSpec`.
    #[serde(default)]
    pub app: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    StripTrackers,
    DropEmptyLines,
    TrimLineEnds,
    Replace { pattern: String, with: String },
}

/// A rule ran out of time, or made the text far too long. The text stays as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped {
    /// Position in the list given to `Cleaner::compile`.
    pub rule: usize,
}

impl fmt::Display for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "clean-up rule {} took too long or made the text too long",
            self.rule + 1
        )
    }
}

impl std::error::Error for Stopped {}

pub struct Cleaner {
    steps: Vec<Step>,
}

struct Step {
    rule: usize,
    /// `None` stands for every app.
    apps: Option<AppList>,
    work: Work,
}

enum Work {
    StripTrackers,
    DropEmptyLines,
    TrimLineEnds,
    Replace(Replacer),
}

impl Cleaner {
    /// Tells the positions of rules that cannot be used, too. They are left out, and
    /// so are replacements with an empty pattern.
    pub fn compile(rules: &[Rule]) -> (Cleaner, Vec<(usize, Reason)>) {
        let mut steps = Vec::new();
        let mut problems = Vec::new();
        for (index, rule) in rules.iter().enumerate() {
            match Step::new(index, rule) {
                Ok(step) => steps.extend(step),
                Err(reason) => problems.push((index, reason)),
            }
        }
        (Cleaner { steps }, problems)
    }

    /// Runs the rules in order. `None` means that nothing changed.
    ///
    /// Callers must run the capture rules first, on the text as it was copied. A
    /// replacement can take out just the part by which a rule knows a password.
    /// The cleaned text can be empty, and callers decide what to store then.
    pub fn clean(&self, text: &str, app: &App) -> Result<Option<String>, Stopped> {
        self.clean_until(text, app, Instant::now() + TIME_LIMIT)
    }

    /// Like `clean`, and tells which rules changed the text, by their positions in
    /// the list given to `compile`.
    pub fn clean_reporting(
        &self,
        text: &str,
        app: &App,
    ) -> (Result<Option<String>, Stopped>, Vec<usize>) {
        let mut changed = Vec::new();
        let end = Instant::now() + TIME_LIMIT;
        (self.run(text, app, end, &mut changed), changed)
    }

    fn clean_until(&self, text: &str, app: &App, end: Instant) -> Result<Option<String>, Stopped> {
        self.run(text, app, end, &mut Vec::new())
    }

    fn run(
        &self,
        text: &str,
        app: &App,
        end: Instant,
        changed: &mut Vec<usize>,
    ) -> Result<Option<String>, Stopped> {
        let room = text.len().saturating_add(MAX_GROWTH);
        let mut clock = Clock::until(end);
        let mut cleaned: Option<String> = None;
        for step in self.steps.iter().filter(|s| s.is_for(app)) {
            let input = cleaned.as_deref().unwrap_or(text);
            let output = step
                .work
                .run(input, room, &mut clock)
                .map_err(|Exceeded| Stopped { rule: step.rule })?;
            if output != input {
                changed.push(step.rule);
            }
            cleaned = Some(output);
        }
        Ok(cleaned.filter(|c| c != text))
    }
}

impl Step {
    fn new(index: usize, rule: &Rule) -> Result<Option<Step>, Reason> {
        let work = match &rule.action {
            Action::StripTrackers => Work::StripTrackers,
            Action::DropEmptyLines => Work::DropEmptyLines,
            Action::TrimLineEnds => Work::TrimLineEnds,
            Action::Replace { pattern, .. } if pattern.is_empty() => return Ok(None),
            Action::Replace { pattern, with } => {
                Work::Replace(Replacer::new(pattern, with).map_err(Reason::bad_pattern)?)
            }
        };
        let apps = match &rule.app {
            Some(app) if !app.trim().is_empty() => {
                let (apps, problems) = AppList::new(std::slice::from_ref(app));
                if let Some((_, reason)) = problems.into_iter().next() {
                    return Err(reason);
                }
                Some(apps)
            }
            _ => None,
        };
        Ok(Some(Step {
            rule: index,
            apps,
            work,
        }))
    }

    fn is_for(&self, app: &App) -> bool {
        self.apps.as_ref().is_none_or(|apps| apps.has(app))
    }
}

impl Work {
    fn run(&self, text: &str, room: usize, clock: &mut Clock) -> Result<String, Exceeded> {
        clock.check()?;
        match self {
            Work::StripTrackers => strip_trackers(text, clock),
            Work::DropEmptyLines => drop_empty_lines(text, clock),
            Work::TrimLineEnds => trim_line_ends(text, clock),
            Work::Replace(replacer) => replacer.replace_all(text, room, clock),
        }
    }
}

fn drop_empty_lines(text: &str, clock: &mut Clock) -> Result<String, Exceeded> {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        clock.tick()?;
        if !line.trim().is_empty() {
            out.push_str(line);
        }
    }
    Ok(out)
}

fn trim_line_ends(text: &str, clock: &mut Clock) -> Result<String, Exceeded> {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        clock.tick()?;
        out.push_str(line.trim_end());
        if line.ends_with("\r\n") {
            out.push_str("\r\n");
        } else if line.ends_with('\n') {
            out.push('\n');
        }
    }
    Ok(out)
}

fn strip_trackers(text: &str, clock: &mut Clock) -> Result<String, Exceeded> {
    let body = text.trim();
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (colon, _) in text.match_indices("://") {
        clock.tick()?;
        let Some(start) = scheme_start(text, colon).filter(|&s| s >= done) else {
            continue;
        };
        let end = address_end(text, start, clock)?;
        let address = &text[start..end];
        out.push_str(&text[done..start]);
        if is_cut(address, &text[end..]) {
            out.push_str(address);
        } else {
            push_without_trackers(address, address == body, &mut out, clock)?;
        }
        done = end;
    }
    out.push_str(&text[done..]);
    Ok(out)
}

fn scheme_start(text: &str, colon: usize) -> Option<usize> {
    ["https", "http"].iter().find_map(|scheme| {
        let start = colon.checked_sub(scheme.len())?;
        let found = text.get(start..colon)?;
        found.eq_ignore_ascii_case(scheme).then_some(start)
    })
}

// Ends the address early only where the text around it certainly goes on. In
// doubt the character stays in the address, for `is_in_doubt` to find.
fn address_end(text: &str, start: usize, clock: &mut Clock) -> Result<usize, Exceeded> {
    const ENTITIES: [&str; 5] = ["&quot;", "&lt;", "&gt;", "&apos;", "&nbsp;"];
    let before = text[..start].chars().next_back();
    let rest = &text[start..];
    let mut end = rest.len();
    let mut open = [0u32; 3];
    let mut chars = rest.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        clock.tick()?;
        let next = chars.peek().map(|&(_, c)| c);
        let ends = match c {
            '"' | '<' | '>' | '\\' | '`' => true,
            '(' | '[' | '{' => {
                open[bracket(c)] += 1;
                false
            }
            ')' | ']' | '}' => {
                let partner = &mut open[bracket(c)];
                let unpaired = *partner == 0;
                *partner = partner.saturating_sub(1);
                let wrapped = before.is_some_and(|b| "([{".contains(b) && bracket(b) == bracket(c));
                unpaired && (wrapped || ends_before(next))
            }
            '\'' | '|' | '\u{2019}' => before == Some(c) || ends_before(next),
            '&' => ENTITIES.iter().any(|e| rest[at..].starts_with(e)),
            _ => {
                c.is_whitespace()
                    || c.is_control()
                    || "“”‘«»。，、；：！？（）【】「」『』《》…".contains(c)
            }
        };
        if ends {
            end = at;
            break;
        }
    }
    let mark = before.filter(|c| "*_~".contains(*c));
    let address = rest[..end].trim_end_matches(|c| ".,;:!?".contains(c) || Some(c) == mark);
    Ok(start + address.len())
}

fn bracket(c: char) -> usize {
    match c {
        '(' | ')' => 0,
        '[' | ']' => 1,
        _ => 2,
    }
}

fn ends_before(next: Option<char>) -> bool {
    next.is_none_or(|c| c.is_whitespace() || "'\"*|)]}<>.,;:!?\\`".contains(c))
}

// Whether the address may go on behind its end, after an escaped character as in
// `x\u0026id=1`, or around a placeholder as in `utm_source=a<name>&id=1`.
fn is_cut(address: &str, after: &str) -> bool {
    let tag = ["</", "<br>", "<br/", "<br "];
    let mut chars = after.chars();
    let (first, second) = (chars.next(), chars.next());
    match first {
        Some('\\') => second.is_some_and(|c| !"\"\\nrt".contains(c)),
        Some('<') if !tag.iter().any(|t| after.starts_with(t)) => true,
        Some('"' | '`') if second.is_some_and(|c| c.is_alphanumeric() || c == '&') => true,
        Some(c) if !c.is_whitespace() => {
            let last = address.rsplit(['?', '&']).next().unwrap_or_default();
            last.split_once('=')
                .is_some_and(|(_, value)| value.is_empty())
        }
        _ => false,
    }
}

// An address with a tracker in doubt is left as it was copied.
fn push_without_trackers(
    address: &str,
    alone: bool,
    out: &mut String,
    clock: &mut Clock,
) -> Result<(), Exceeded> {
    let fragment = address.find('#').unwrap_or(address.len());
    let query = match address[..fragment].find('?') {
        // `&#` is a separator or a quote written as a number in HTML.
        Some(query) if !address.contains("&#") => query,
        _ => {
            out.push_str(address);
            return Ok(());
        }
    };
    let begin = out.len();
    out.push_str(&address[..query]);
    let mut kept = false;
    for (i, piece) in address[query + 1..fragment].split('&').enumerate() {
        clock.tick()?;
        let (own, parameter) = match piece.strip_prefix("amp;") {
            Some(parameter) if i > 0 => ("&amp;", parameter),
            _ => ("&", piece),
        };
        if is_tracker(parameter) {
            if is_in_doubt(parameter, alone) {
                out.truncate(begin);
                out.push_str(address);
                return Ok(());
            }
            continue;
        }
        out.push_str(if kept { own } else { "?" });
        out.push_str(parameter);
        kept = true;
    }
    out.push_str(&address[fragment..]);
    Ok(())
}

fn is_tracker(parameter: &str) -> bool {
    let name = parameter.split('=').next().unwrap_or_default();
    TRACKERS.iter().any(|t| match t.strip_suffix('*') {
        Some(start) => name
            .get(..start.len())
            .is_some_and(|n| n.eq_ignore_ascii_case(start)),
        None => name.eq_ignore_ascii_case(t),
    })
}

fn is_in_doubt(parameter: &str, alone: bool) -> bool {
    // A second address after a comma, or an old `;` in place of `&`.
    if parameter.contains("://") || parameter.contains(';') {
        return true;
    }
    let next_sentence = |s: &str| s.starts_with(|c: char| c.is_ascii_uppercase());
    !alone
        && (parameter.contains(|c: char| !c.is_ascii() || "'|*()[]{},:!?".contains(c))
            || parameter.ends_with(['_', '~'])
            || parameter.split('.').skip(1).any(next_sentence))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &str = "(a|aa|aaa|aaaa){1,1000}b";

    fn rule(action: Action) -> Rule {
        Rule { action, app: None }
    }

    fn replace(pattern: &str, with: &str) -> Action {
        Action::Replace {
            pattern: pattern.into(),
            with: with.into(),
        }
    }

    fn cleaner(actions: &[Action]) -> Cleaner {
        let rules: Vec<Rule> = actions.iter().cloned().map(rule).collect();
        let (cleaner, problems) = Cleaner::compile(&rules);
        assert_eq!(problems, []);
        cleaner
    }

    // Far more time than any of these needs, so a busy machine can't fail them.
    fn run(actions: &[Action], text: &str) -> Option<String> {
        let end = Instant::now() + Duration::from_secs(60);
        cleaner(actions)
            .clean_until(text, &App::default(), end)
            .unwrap()
    }

    fn links(text: &str) -> String {
        run(&[Action::StripTrackers], text).unwrap_or_else(|| text.to_owned())
    }

    fn untouched(text: &str) {
        assert_eq!(run(&[Action::StripTrackers], text), None, "{text}");
    }

    #[test]
    fn no_rules_change_nothing() {
        assert_eq!(run(&[], "a\n\n b "), None);
    }

    #[test]
    fn trackers_go_and_the_rest_keeps_its_order() {
        for (from, to) in [
            ("https://a.com/?utm_source=x", "https://a.com/"),
            ("https://a.com?fbclid=x#top", "https://a.com#top"),
            (
                "https://a.com/p?b=2&utm_medium=x&a=1&gclid=y&b=3#s?utm_source=z",
                "https://a.com/p?b=2&a=1&b=3#s?utm_source=z",
            ),
            (
                "HTTP://A.com/?UTM_Source=x&ScCid=1&Q=%20+",
                "HTTP://A.com/?Q=%20+",
            ),
            ("https://a.com/?utm_source&x", "https://a.com/?x"),
            ("https://a.com/?utm_source=x&", "https://a.com/?"),
            (
                "https://user:pw@a.com:80/?msclkid=1&&b",
                "https://user:pw@a.com:80/?&b",
            ),
            (
                "https://[::1]:8080/?igsh=1&b=[2]",
                "https://[::1]:8080/?b=[2]",
            ),
        ] {
            assert_eq!(links(from), to, "{from}");
        }
    }

    #[test]
    fn other_addresses_stay_as_they_are() {
        for text in [
            "https://a.com/",
            "https://a.com/?",
            "https://a.com/?&&b=&=c",
            "https://a.com/?utm=1&xutm_source=2&gclid2=3&my_gclid=4&ref=5",
            "https://a.com/?next=https://b.com/?utm_source=x",
            "https://a.com/?q=utm_source=x",
            "https://a.com/#/page?utm_source=x",
            "https://a.com/utm_source=x&gclid=1",
            "ftp://a.com/?utm_source=x",
            "a.com/?utm_source=x",
            "://?utm_source=x",
            "utm_source=x&gclid=1",
        ] {
            untouched(text);
        }
    }

    #[test]
    fn text_around_an_address_stays_byte_for_byte() {
        for (before, after) in [
            ("see ", " now"),
            ("see ", ". Then"),
            ("a\r\n\t", "\r\n\r\n b "),
            ("(", ")"),
            ("(see ", ")."),
            ("[text](", ")text"),
            ("[", "](x)"),
            ("<a href=\"", "\">"),
            ("<b>", "</b>"),
            ("<b>", "<br>next"),
            ("<", ">"),
            ("url('", "')"),
            ("'see ", "',"),
            ("**", "**"),
            ("_", "_ x"),
            ("~~", "~~,"),
            ("|", "|text|"),
            ("| a | ", "|\n"),
            ("\\\"", "\\\", x"),
            ("`", "`"),
            ("{", "}{text}"),
            ("“", "”"),
            ("「", "」と"),
            ("ดู ", " ครับ"),
            ("见", "。然后"),
            ("&quot;", "&quot;&gt;"),
            ("\0", "\0"),
            ("🙂", " 🙂"),
        ] {
            for (address, cleaned) in [
                ("https://a.com/?utm_source=x-1", "https://a.com/"),
                ("https://a.com/?id=1&utm_source=x", "https://a.com/?id=1"),
                (
                    "https://a.com/b_(c)?gclid=1&id=(2)",
                    "https://a.com/b_(c)?id=(2)",
                ),
            ] {
                let text = format!("{before}{address}{after}");
                assert_eq!(links(&text), format!("{before}{cleaned}{after}"), "{text}");
            }
        }
    }

    #[test]
    fn an_address_with_an_unclear_end_stays_as_copied() {
        for text in [
            "| https://a.com/?utm_source=x|next|",
            "name,https://a.com/?utm_source=x,42 left",
            "see https://a.com/?utm_source=xครับ",
            "see https://a.com/?utm_source=x)and",
            "*see https://a.com/?utm_source=x*",
            "_see https://a.com/?utm_source=x_",
            "see https://a.com/?utm_source=x&#38;id=1",
            "see https://a.com/?gclid=1&utm_source=x|next",
            r#"{"u":"https://a.com/?utm_source=x\u0026id=1"}"#,
            r#"{"u":"https://a.com/?gclid=1&id=1\u0026utm_source=x"}"#,
            r"https://a.com/?utm_term=a\b&id=1",
            "https://a.com/?utm_source=<source>&id=1",
            "https://a.com/?id=1&utm_source=`name`",
            "https://a.com/?utm_source=a<b>&id=1",
            "https://a.com/?utm_source=a<brand>",
            "https://a.com/?utm_source=a\"b\"&id=1",
            "https://a.com/?utm_source=a`b`&id=1",
            "\"https://a.com/?utm_source=\" + name",
            "see https://a.com/?gclid=1&utm_source={name}&id=1",
            "see https://a.com/?utm_source=x.Next",
            "https://a.com/?gclid=1,https://b.com/?x=1&gclid=2",
            "https://a.com/?utm_source=x;id=1",
        ] {
            untouched(text);
        }
        assert_eq!(
            links(r#""https://a.com/?utm_source=x\nhttps://b.com/?sig=a==&gclid=1\\""#),
            r#""https://a.com/\nhttps://b.com/?sig=a==\\""#
        );
        assert_eq!(
            links("\"https://a.com/?utm_source=news.example.com&sig=a==\""),
            "\"https://a.com/?sig=a==\""
        );
    }

    #[test]
    fn an_address_on_its_own_loses_every_tracker() {
        assert_eq!(
            links(" https://a.com/?utm_campaign=A|B's&utm_term=ก_&id=1&utm_id={{x}}_\n"),
            " https://a.com/?id=1\n"
        );
    }

    #[test]
    fn several_addresses_and_html_separators() {
        assert_eq!(
            links("https://b.com/?x=1&amp;gclid=2 https://c.com/?gclid=3&amp;y=1&amp;z=2"),
            "https://b.com/?x=1 https://c.com/?y=1&amp;z=2"
        );
    }

    #[test]
    fn cleaning_links_twice_changes_nothing_more() {
        let once = links("(https://a.com/?utm_source=x&b=1) https://b.com?gclid=1.");
        assert_eq!(once, "(https://a.com/?b=1) https://b.com.");
        untouched(&once);
    }

    #[test]
    fn every_tracker_is_documented() {
        let page = include_str!("../../../docs/cleaning.md");
        for name in TRACKERS {
            assert!(page.contains(&format!("`{name}`")), "{name}");
            let name = name.replace('*', "any");
            assert_eq!(links(&format!("https://a.com/?{name}=1")), "https://a.com/");
        }
    }

    #[test]
    fn empty_lines_go() {
        let drop = |text: &str| run(&[Action::DropEmptyLines], text);
        assert_eq!(
            drop("a\r\n\r\n  b \n \t\n\u{a0}\nc").as_deref(),
            Some("a\r\n  b \nc")
        );
        assert_eq!(drop("\n\na\n\n").as_deref(), Some("a\n"));
        assert_eq!(drop("a\n  ").as_deref(), Some("a\n"));
        assert_eq!(drop("\n").as_deref(), Some(""));
        assert_eq!(drop("a\r\nb\n"), None);
        assert_eq!(drop(""), None);
    }

    #[test]
    fn line_ends_are_trimmed() {
        let trim = |text: &str| run(&[Action::TrimLineEnds], text);
        assert_eq!(
            trim(" a \t\r\n\r\n b\u{a0}\nc  ").as_deref(),
            Some(" a\r\n\r\n b\nc")
        );
        assert_eq!(trim(" a\r\n\r\n b\n"), None);
    }

    #[test]
    fn replacements_run_in_order() {
        let actions = [replace("a", "b"), replace("b+", "<$0>"), replace("x", "y")];
        assert_eq!(run(&actions, "aab").as_deref(), Some("<bbb>"));
        assert_eq!(run(&[replace("a", "b"), replace("b", "a")], "a"), None);
    }

    #[test]
    fn replacement_uses_groups() {
        let date = replace(r"(?<d>\d+)/(\d+)/(\d{4})", "$3-$2-${d} $$ $9");
        assert_eq!(
            run(&[date], "on 25/12/2026.").as_deref(),
            Some("on 2026-12-25 $ .")
        );
    }

    #[test]
    fn an_empty_pattern_is_not_used_but_a_space_is() {
        assert_eq!(run(&[replace("", "x")], "a b"), None);
        assert_eq!(run(&[replace(" ", "")], "a b").as_deref(), Some("ab"));
    }

    #[test]
    fn a_rule_can_be_for_one_app() {
        let only = |app: &str| Rule {
            action: Action::TrimLineEnds,
            app: Some(app.into()),
        };
        let clean = |app: &str, from: &App| {
            let (cleaner, problems) = Cleaner::compile(&[only(app)]);
            assert_eq!(problems, []);
            cleaner.clean("a ", from).unwrap().is_some()
        };
        let app = |program: &str, path: Option<&str>| App {
            program: Some(program.into()),
            path: path.map(str::to_owned),
        };
        assert!(clean("chrome", &app("Chrome.exe", None)));
        assert!(clean("com.apple.*", &app("Notes", Some("com.apple.Notes"))));
        assert!(!clean("chrome", &app("firefox.exe", None)));
        assert!(!clean("chrome", &App::default()));
        assert!(clean(" ", &App::default()));
    }

    #[test]
    fn a_rule_that_cannot_be_used_is_told_and_the_others_run() {
        let mut nameless = rule(Action::TrimLineEnds);
        nameless.app = Some("\"\"".into());
        let rules = [
            rule(replace("(unclosed,", "")),
            rule(replace(r"(\w+\s*){1000}{1000}", "")),
            rule(replace("a+", &"${".repeat(50_000))),
            nameless,
            rule(replace("a", "b")),
        ];
        let (cleaner, problems) = Cleaner::compile(&rules);
        let found: Vec<usize> = problems.iter().map(|(at, _)| *at).collect();
        assert_eq!(found, [0, 1, 2, 3]);
        let reason = |at: usize| problems[at].1.to_string();
        assert!((0..4).all(|at| !reason(at).is_empty()));
        // The pattern can be a password.
        assert!(!reason(0).contains("unclosed,"), "{}", reason(0));
        assert!(reason(2).contains("replacement"), "{}", reason(2));
        let cleaned = cleaner.clean("a ", &App::default()).unwrap();
        assert_eq!(cleaned.as_deref(), Some("b "));
    }

    #[test]
    fn an_email_address_can_be_replaced() {
        let email = r"[\w.+-]+@[\w-]+\.[\w.-]+";
        assert_eq!(
            run(&[replace(email, "x")], "to a.b@c.de").as_deref(),
            Some("to x")
        );
    }

    #[test]
    fn a_hostile_pattern_is_stopped_and_named() {
        let actions = [Action::TrimLineEnds, replace(HOSTILE, ""), replace("a", "")];
        let started = Instant::now();
        let result = cleaner(&actions).clean(&"a".repeat(256 * 1024), &App::default());
        assert_eq!(result, Err(Stopped { rule: 1 }));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_rule_without_time_left_does_not_run() {
        let text = "a ".repeat(2000);
        for action in [
            Action::StripTrackers,
            Action::TrimLineEnds,
            replace("a", "b"),
        ] {
            let result = cleaner(&[action]).clean_until(&text, &App::default(), Instant::now());
            assert_eq!(result, Err(Stopped { rule: 0 }));
        }
    }

    #[test]
    fn a_result_that_grows_too_much_is_stopped() {
        let end = Instant::now() + Duration::from_secs(60);
        let grow = cleaner(&[replace("a", &"b".repeat(1000))]);
        let result = grow.clean_until(&"a".repeat(100_000), &App::default(), end);
        assert_eq!(result, Err(Stopped { rule: 0 }));
    }

    #[test]
    #[ignore = "timing, run it in release: cargo test --release -p hoardling-core -- --ignored --nocapture cleaning_time"]
    fn cleaning_time() {
        let prose = "See https://a.com/p?id=1&utm_source=x and mail a.b@c.de now.  \n\n";
        let prose = prose.repeat(256 * 1024 / prose.len() + 1);
        let run_of_a = "a".repeat(256 * 1024);
        let email = r"[\w.+-]+@[\w-]+\.[\w.-]+";
        let every = [
            Action::StripTrackers,
            Action::DropEmptyLines,
            Action::TrimLineEnds,
            replace(email, "<$0>"),
        ];
        let ten = vec![replace(email, "<$0>"); 10];
        let cases: &[(&str, &[Action], &str)] = &[
            ("trackers", &every[..1], &prose),
            ("empty lines", &every[1..2], &prose),
            ("line ends", &every[2..3], &prose),
            ("e-mail", &every[3..], &prose),
            ("all four", &every, &prose),
            ("ten e-mail rules on 1 KiB", &ten, &prose[..1024]),
            ("ten e-mail rules", &ten, &prose),
            ("plain word", &[replace("mail", "post")], &prose),
            ("word pairs", &[replace(r"(\w+)\s+(\w+)", "$2 $1")], &prose),
            ("hostile", &[replace(HOSTILE, "")], &run_of_a),
            ("hostile with groups", &[replace(HOSTILE, "$1")], &run_of_a),
            ("searches again", &[replace("a*b|a", "x")], &run_of_a),
            (
                "long replacement",
                &[replace("a", &"${".repeat(2048))],
                &run_of_a[..2000],
            ),
            (
                "long replacement, once",
                &[replace("a", &"${".repeat(2048))],
                &run_of_a[..1],
            ),
            (
                "wide class",
                &[replace(r"(\w|\d|\s|a){1,10}b", "$1")],
                &run_of_a,
            ),
        ];
        for (name, actions, text) in cases {
            let cleaner = cleaner(actions);
            let mut times: Vec<_> = (0..20)
                .map(|_| {
                    let started = Instant::now();
                    let result = cleaner.clean(text, &App::default());
                    (started.elapsed(), result.is_ok())
                })
                .collect();
            times.sort();
            let worst = times[times.len() - 1];
            println!(
                "{name}: median {:?}, worst {:?}, finished {}",
                times[10].0, worst.0, worst.1
            );
            assert!(worst.0 < Duration::from_millis(100));
        }
    }

    #[test]
    fn reports_the_rules_that_changed_the_text() {
        let replace = |pattern: &str| Rule {
            action: Action::Replace {
                pattern: pattern.into(),
                with: "y".into(),
            },
            app: None,
        };
        let (cleaner, _) = Cleaner::compile(&[replace("x"), replace("zzz"), replace("y")]);
        let (cleaned, changed) = cleaner.clean_reporting("x", &App::default());
        assert_eq!((cleaned, changed), (Ok(Some("y".into())), vec![0]));
    }
}

//! Regular expressions whose search can be stopped at any point. The regex crate
//! can't be interrupted, and one call may take a minute on a hostile pattern.

use std::time::Instant;

use regex_automata::nfa::thompson::{NFA, State, WhichCaptures};
use regex_automata::util::captures::Captures;
use regex_automata::util::primitives::{NonMaxUsize, PatternID, StateID};
use regex_automata::util::syntax;

const PATTERN_SIZE_LIMIT: usize = 1 << 20;
// Reading a pattern takes far more memory than its text, before its size is known.
const PATTERN_LENGTH_LIMIT: usize = 16 * 1024;
// It is read once for every match, and the clock can't be checked while it is. The
// time grows with the square of the length when it has many `${` without a `}`.
const REPLACEMENT_SIZE_LIMIT: usize = 4 * 1024;
// Pattern states times group positions, which is what a search may have to hold.
const SLOT_LIMIT: usize = 1 << 18;

/// The time, or the room for a result, was used up. This is not a "no match": the
/// text may well hold what was looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exceeded;

/// One clock can be shared by several searches, which then have to finish together.
#[derive(Debug)]
pub struct Clock {
    end: Instant,
    ticks: u32,
}

impl Clock {
    pub fn until(end: Instant) -> Clock {
        Clock { end, ticks: 0 }
    }

    pub fn check(&self) -> Result<(), Exceeded> {
        if Instant::now() < self.end {
            Ok(())
        } else {
            Err(Exceeded)
        }
    }

    /// For every small piece of work. Reading the time takes longer than most of
    /// them, so it is read once in 1,024 calls.
    pub fn tick(&mut self) -> Result<(), Exceeded> {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(1024) {
            self.check()
        } else {
            Ok(())
        }
    }
}

#[derive(Debug)]
pub struct Pattern {
    nfa: NFA,
    /// Bytes a match can begin with, unless it can be empty.
    first: Option<Box<[bool; 256]>>,
}

impl Pattern {
    /// The error is a reason to show to the person who wrote the pattern. Callers must
    /// show it: a rule that is left out in silence protects nothing.
    pub fn new(pattern: &str) -> Result<Pattern, String> {
        Pattern::alone(pattern, WhichCaptures::Implicit)
    }

    /// Takes the memory for the pattern from `room`, which others can share. `None` says
    /// that too little is left. Those that come after get nothing either, so that it does
    /// not depend on their size which of them work.
    pub(crate) fn within(room: &mut usize, pattern: &str) -> Result<Pattern, Option<String>> {
        Pattern::build(pattern, WhichCaptures::Implicit, room)
    }

    fn alone(pattern: &str, groups: WhichCaptures) -> Result<Pattern, String> {
        let mut room = PATTERN_SIZE_LIMIT;
        Pattern::build(pattern, groups, &mut room).map_err(Option::unwrap_or_default)
    }

    fn build(
        pattern: &str,
        groups: WhichCaptures,
        room: &mut usize,
    ) -> Result<Pattern, Option<String>> {
        if *room == 0 {
            return Err(None);
        }
        if pattern.len() > PATTERN_LENGTH_LIMIT {
            return Err(Some("it is longer than 16 KiB".to_owned()));
        }
        let limit = PATTERN_SIZE_LIMIT.min(*room);
        let config = NFA::config()
            .nfa_size_limit(Some(limit))
            .which_captures(groups);
        let parsed = syntax::parse(pattern).map_err(|e| Some(e.to_string()))?;
        let nfa = NFA::compiler().configure(config).build_from_hir(&parsed);
        // One that is too large was built up to the limit, which takes its time.
        let used = match &nfa {
            Ok(nfa) => nfa.memory_usage(),
            Err(e) => e.size_limit().unwrap_or(0),
        };
        *room = room.saturating_sub(used);
        let nfa = nfa.map_err(|e| {
            let is_its_own_fault = e.size_limit().is_none_or(|size| size == PATTERN_SIZE_LIMIT);
            is_its_own_fault.then(|| e.to_string())
        })?;
        if nfa.states().len() * nfa.group_info().slot_len() > SLOT_LIMIT {
            return Err(Some("it is too large for its number of groups".to_owned()));
        }
        let first = first_bytes(&nfa);
        Ok(Pattern { nfa, first })
    }

    /// If `Regex::find` would find a match, or `Exceeded` when time runs out.
    ///
    /// Rules that keep clips out of the history must treat `Exceeded` as a match, and
    /// must run on the text as it was copied, before `clean::Cleaner` changes it.
    pub fn is_match(&self, text: &str, clock: &mut Clock) -> Result<bool, Exceeded> {
        clock.check()?;
        Search::new(self, text, 0).find(0, &mut [], clock)
    }

    /// Gives the start and end of every match, the same ones as `Regex::find_iter`,
    /// until `each` returns false.
    pub fn each_match(
        &self,
        text: &str,
        clock: &mut Clock,
        mut each: impl FnMut(usize, usize) -> bool,
    ) -> Result<(), Exceeded> {
        clock.check()?;
        let mut slots = [None; 2];
        let mut search = Search::new(self, text, slots.len());
        let mut from = 0;
        let mut last_end = None;
        while search.find(from, &mut slots, clock)? {
            let [Some(start), Some(end)] = slots.map(|slot| slot.map(NonMaxUsize::get)) else {
                break;
            };
            if start == end && last_end == Some(end) {
                from = end + 1;
                continue;
            }
            if !each(start, end) {
                break;
            }
            from = end;
            last_end = Some(end);
        }
        Ok(())
    }
}

/// A pattern and the text that takes the place of its matches.
#[derive(Debug)]
pub struct Replacer {
    pattern: Pattern,
    with: String,
}

impl Replacer {
    pub fn new(pattern: &str, with: &str) -> Result<Replacer, String> {
        if with.len() > REPLACEMENT_SIZE_LIMIT {
            return Err("its replacement is longer than 4 KiB".to_owned());
        }
        let groups = if with.contains('$') {
            WhichCaptures::All
        } else {
            WhichCaptures::Implicit
        };
        Ok(Replacer {
            pattern: Pattern::alone(pattern, groups)?,
            with: with.to_owned(),
        })
    }

    /// The same result as `Regex::replace_all`, or `Exceeded` when time runs out or
    /// the result would need more than `room` bytes. Callers then keep the text as it is.
    pub fn replace_all(
        &self,
        text: &str,
        room: usize,
        clock: &mut Clock,
    ) -> Result<String, Exceeded> {
        clock.check()?;
        let Replacer { pattern, with } = self;
        let mut groups = Captures::all(pattern.nfa.group_info().clone());
        groups.set_pattern(Some(PatternID::ZERO));
        let mut search = Search::new(pattern, text, groups.slots().len());
        let references = with.matches('$').count();
        let mut out = String::with_capacity(text.len());
        let mut from = 0;
        let mut last_end = None;
        while search.find(from, groups.slots_mut(), clock)? {
            clock.check()?;
            let Some(found) = groups.get_match() else {
                break;
            };
            if found.is_empty() && last_end == Some(found.end()) {
                from = found.end() + 1;
                continue;
            }
            out.push_str(&text[last_end.unwrap_or(0)..found.start()]);
            // The most this match can add, counted before it is written.
            let added = references.saturating_mul(found.len()) + with.len();
            if added.saturating_add(out.len() + text.len() - found.end()) > room {
                return Err(Exceeded);
            }
            groups.interpolate_string_into(text, with, &mut out);
            from = found.end();
            last_end = Some(from);
        }
        out.push_str(&text[last_end.unwrap_or(0)..]);
        Ok(out)
    }
}

fn first_bytes(nfa: &NFA) -> Option<Box<[bool; 256]>> {
    let mut first = Box::new([false; 256]);
    let mut seen = vec![false; nfa.states().len()];
    let mut stack = vec![nfa.start_anchored()];
    while let Some(id) = stack.pop() {
        if std::mem::replace(&mut seen[id.as_usize()], true) {
            continue;
        }
        let ranges = match nfa.state(id) {
            State::ByteRange { trans } => std::slice::from_ref(trans),
            State::Sparse(sparse) => &sparse.transitions[..],
            State::Look { next, .. } | State::Capture { next, .. } => {
                stack.push(*next);
                &[]
            }
            State::Union { alternates } => {
                stack.extend(alternates.iter());
                &[]
            }
            State::BinaryUnion { alt1, alt2 } => {
                stack.extend([alt1, alt2]);
                &[]
            }
            State::Fail => &[],
            State::Dense(_) | State::Match { .. } => return None,
        };
        for range in ranges {
            first[usize::from(range.start)..=usize::from(range.end)].fill(true);
        }
    }
    Some(first)
}

type Slot = Option<NonMaxUsize>;

/// The states a search is in at one position, in order of preference, each with
/// the group positions it got there with.
struct Threads {
    states: Vec<StateID>,
    slots: Vec<Slot>,
    // The round in which a state was last added.
    added: Vec<usize>,
    round: usize,
}

impl Threads {
    fn new(states: usize) -> Threads {
        Threads {
            states: Vec::new(),
            slots: Vec::new(),
            added: vec![0; states],
            round: 1,
        }
    }

    fn clear(&mut self) {
        self.states.clear();
        self.slots.clear();
        self.round += 1;
    }
}

enum Visit {
    State(StateID),
    Restore(usize, Slot),
}

struct Search<'a> {
    pattern: &'a Pattern,
    text: &'a str,
    current: Threads,
    adding: Threads,
    slots: Vec<Slot>,
    stack: Vec<Visit>,
}

impl<'a> Search<'a> {
    fn new(pattern: &'a Pattern, text: &'a str, slots: usize) -> Search<'a> {
        let states = pattern.nfa.states().len();
        Search {
            pattern,
            text,
            current: Threads::new(states),
            adding: Threads::new(states),
            slots: vec![None; slots],
            stack: Vec::new(),
        }
    }

    // Follows all alternatives side by side, so the time per byte is bounded by
    // the size of the pattern. Without slots to fill, any match will do.
    fn find(
        &mut self,
        from: usize,
        found: &mut [Slot],
        clock: &mut Clock,
    ) -> Result<bool, Exceeded> {
        let Pattern { nfa, first } = self.pattern;
        let bytes = self.text.as_bytes();
        let mut matched = false;
        self.adding.clear();
        for at in from..=bytes.len() {
            clock.tick()?;
            let begins =
                |first: &[bool; 256]| bytes.get(at).is_some_and(|&b| first[usize::from(b)]);
            if !matched && self.text.is_char_boundary(at) && first.as_deref().is_none_or(begins) {
                self.slots.fill(None);
                self.enter(nfa.start_anchored(), at, clock)?;
            } else if self.adding.states.is_empty() {
                if matched {
                    break;
                }
                // A look-around that failed here may hold at a later position, so
                // the states it was tried in must not count as visited there.
                self.adding.clear();
                continue;
            }
            std::mem::swap(&mut self.current, &mut self.adding);
            self.adding.clear();
            for i in 0..self.current.states.len() {
                clock.tick()?;
                let slots = i * found.len()..(i + 1) * found.len();
                let to = match nfa.state(self.current.states[i]) {
                    State::ByteRange { trans } => trans.matches(bytes, at).then_some(trans.next),
                    State::Sparse(sparse) => sparse.matches(bytes, at),
                    State::Dense(dense) => dense.matches(bytes, at),
                    State::Match { .. } if found.is_empty() => return Ok(true),
                    State::Match { .. } => {
                        found.copy_from_slice(&self.current.slots[slots]);
                        matched = true;
                        break;
                    }
                    _ => None,
                };
                if let Some(to) = to {
                    self.slots.copy_from_slice(&self.current.slots[slots]);
                    self.enter(to, at + 1, clock)?;
                }
            }
        }
        Ok(matched)
    }

    // Adds a state to `adding`, and every state it leads to without reading a byte.
    fn enter(&mut self, id: StateID, at: usize, clock: &mut Clock) -> Result<(), Exceeded> {
        let nfa = &self.pattern.nfa;
        self.stack.push(Visit::State(id));
        while let Some(visit) = self.stack.pop() {
            clock.tick()?;
            let id = match visit {
                Visit::State(id) => id,
                Visit::Restore(slot, old) => {
                    self.slots[slot] = old;
                    continue;
                }
            };
            let added = &mut self.adding.added[id.as_usize()];
            if *added == self.adding.round {
                continue;
            }
            *added = self.adding.round;
            match nfa.state(id) {
                State::Look { look, next } => {
                    if nfa.look_matcher().matches(*look, self.text.as_bytes(), at) {
                        self.stack.push(Visit::State(*next));
                    }
                }
                State::Union { alternates } => {
                    let alternates = alternates.iter().rev();
                    self.stack.extend(alternates.map(|&id| Visit::State(id)));
                }
                State::BinaryUnion { alt1, alt2 } => {
                    self.stack.push(Visit::State(*alt2));
                    self.stack.push(Visit::State(*alt1));
                }
                State::Capture { next, slot, .. } => {
                    let slot = slot.as_usize();
                    if let Some(position) = self.slots.get_mut(slot) {
                        let old = std::mem::replace(position, NonMaxUsize::new(at));
                        self.stack.push(Visit::Restore(slot, old));
                    }
                    self.stack.push(Visit::State(*next));
                }
                _ => {
                    self.adding.states.push(id);
                    self.adding.slots.extend_from_slice(&self.slots);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const HOSTILE: &str = "(a|aa|aaa|aaaa){1,1000}b";

    // Far more time than any test needs, so a busy machine can't fail them.
    fn minute() -> Clock {
        Clock::until(Instant::now() + Duration::from_secs(60))
    }

    #[test]
    fn unusable_patterns_give_a_reason() {
        for pattern in ["(unclosed", r"(\w+\s*){1000}{1000}"] {
            assert!(!Pattern::new(pattern).unwrap_err().is_empty());
        }
        let groups = "(a)".repeat(2000);
        assert!(Pattern::new(&groups).is_ok());
        assert!(Replacer::new(&groups, "x").is_ok());
        assert!(Replacer::new(&groups, "$1").is_err());
        assert!(Replacer::new("a", &"${".repeat(2049)).is_err());
        // Each `\w` takes several kilobytes before its size is known.
        let long = r"\w".repeat(1 << 13);
        assert!(!Pattern::new(&long).unwrap_err().contains("longer"));
        assert!(Pattern::new(&(long + "a")).unwrap_err().contains("longer"));
        assert!(Replacer::new(r"([\w.+-]+)@([\w-]+)\.([\w.-]+)", "$1").is_ok());
    }

    #[test]
    fn a_hostile_pattern_is_stopped() {
        let text = "a".repeat(256 * 1024);
        let started = Instant::now();
        let mut clock = Clock::until(started + Duration::from_millis(50));
        let pattern = Pattern::new(HOSTILE).unwrap();
        assert_eq!(pattern.is_match(&text, &mut clock), Err(Exceeded));
        let mut clock = Clock::until(Instant::now() + Duration::from_millis(50));
        let replacer = Replacer::new("a*b|a", "$0").unwrap();
        let replaced = replacer.replace_all(&text, usize::MAX, &mut clock);
        assert_eq!(replaced, Err(Exceeded));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_used_up_clock_stops_even_a_short_search() {
        let pattern = Pattern::new("a").unwrap();
        let mut clock = Clock::until(Instant::now());
        assert_eq!(pattern.is_match("a", &mut clock), Err(Exceeded));
    }

    #[test]
    fn matches_end_when_asked_or_when_time_is_up() {
        let pattern = Pattern::new("a").unwrap();
        let mut ends = Vec::new();
        let first_two = |_, end| {
            ends.push(end);
            ends.len() < 2
        };
        assert_eq!(pattern.each_match("aaaa", &mut minute(), first_two), Ok(()));
        assert_eq!(ends, [1, 2]);
        let mut clock = Clock::until(Instant::now());
        let stopped = pattern.each_match("a", &mut clock, |_, _| true);
        assert_eq!(stopped, Err(Exceeded));
    }

    #[test]
    fn a_long_replacement_is_stopped() {
        let started = Instant::now();
        let replacer = Replacer::new("a", &"${".repeat(2048)).unwrap();
        let mut clock = Clock::until(Instant::now() + Duration::from_millis(50));
        let replaced = replacer.replace_all(&"a".repeat(2000), usize::MAX, &mut clock);
        assert_eq!(replaced, Err(Exceeded));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_result_has_to_fit_the_room() {
        let text = "a".repeat(1000);
        let fits = |pattern: &str, with: &str, room| {
            let replacer = Replacer::new(pattern, with).unwrap();
            replacer.replace_all(&text, room, &mut minute()).is_ok()
        };
        assert!(fits("a", "bb", 2000));
        assert!(!fits("a", "bb", 1999));
        assert!(!fits("a+", &"$0".repeat(1000), 500_000));
        assert!(fits("x", "bb", 1000));
    }

    #[test]
    fn matches_like_the_regex_crate() {
        let texts = [
            "",
            "a",
            "abab baab  ba\nab\r\n\nb a",
            "éa ébé\nbaé aéb",
            "ก่าa ab-ab 🙂b\n",
        ];
        for (pattern, with) in [
            ("()", "-"),
            (r"\b", "|"),
            (r"\B", "|"),
            ("a*", "<$0>"),
            ("a*?", "<$0>"),
            ("a*b|a", "<$0>"),
            ("a|ab", "<$0>"),
            ("(a|ab)(b?)", "$2,$1"),
            (r"(\w+)\s+(\w+)", "$2 $1"),
            (r"(?m)^\s+|[ \t]+$", ""),
            (r"\n{2,}", "\n"),
            (r"(?s)a.*?b", "<$0>"),
            ("(?i)A[^b]", "<$0>"),
            (r"\p{Thai}+|\x{1F642}", "T"),
            (r"(?-u:\b)a", "x"),
            ("(a)|(b)|é", "[$1$2]"),
            ("[^a]", "."),
        ] {
            compare(pattern, with, &texts);
        }
        for (pattern, text) in [
            (r"(?:\bpass)+\b", "passx pass"),
            (r"(?m)(?:^a)+$", "ab\na"),
            (r"(?:\bkey=\w)+\b", "key=ab key=c"),
        ] {
            assert!(regex::Regex::new(pattern).unwrap().is_match(text));
            compare(pattern, "<$0>", &[text]);
        }
    }

    #[test]
    fn generated_patterns_match_like_the_regex_crate() {
        compare_generated(600, 50, 3_000);
    }

    #[test]
    #[ignore = "takes minutes, run it in release after a change to the search"]
    fn many_generated_patterns_match_like_the_regex_crate() {
        compare_generated(300_000, 1_000, 70_000);
    }

    // Everything comes from one seed, so a failure can be repeated.
    fn compare_generated(patterns: u32, long_every: u32, long: usize) {
        let mut seed = 1;
        let (mut refused, mut texts, mut matched, mut long_texts, mut stopped) = (0, 0, 0, 0, 0);
        for i in 0..patterns {
            let pattern = random_pattern(&mut seed, 4);
            let Ok(expected) = regex::Regex::new(&pattern) else {
                assert!(Pattern::new(&pattern).is_err(), "{pattern}");
                refused += 1;
                continue;
            };
            let bounded = Pattern::new(&pattern).unwrap();
            let with = ["<$0>", "$1|$2", "[$3$1${2}$$]", "", "-"][pick(&mut seed, 5)];
            let replacer = Replacer::new(&pattern, with).unwrap();
            for n in 0..30 {
                let mut text = random_text(&mut seed, 14);
                if n == 0 && i % long_every == 0 && !text.is_empty() {
                    text = text.repeat(long / text.len() + 1);
                    text.push_str(&random_text(&mut seed, 14));
                    long_texts += 1;
                }
                // Its `is_match` misses what its own `find` finds for patterns like
                // `(?-u:\B)|é`, where an empty match could be inside a letter.
                let found = expected.find(&text).is_some();
                let mut clock = Clock::until(Instant::now() + Duration::from_secs(2));
                assert_eq!(
                    bounded.is_match(&text, &mut clock),
                    Ok(found),
                    "{pattern} on {text:?}"
                );
                texts += 1;
                matched += u32::from(found);
                // Some patterns search a long text again after every match. The regex
                // crate takes as long on those and can't be stopped.
                let Ok(replaced) = replacer.replace_all(&text, usize::MAX, &mut clock) else {
                    assert!(text.len() > 1000, "{pattern} on {text:?}");
                    stopped += 1;
                    continue;
                };
                assert_eq!(
                    replaced,
                    expected.replace_all(&text, with),
                    "{pattern} with {with} on {text:?}"
                );
            }
        }
        println!(
            "{patterns} patterns ({refused} refused by both), {texts} texts ({matched} with a \
             match, {long_texts} long, {stopped} of those stopped while replacing)"
        );
    }

    fn compare(pattern: &str, with: &str, texts: &[&str]) {
        let expected = regex::Regex::new(pattern).unwrap();
        let bounded = Pattern::new(pattern).unwrap();
        let replacer = Replacer::new(pattern, with).unwrap();
        for text in texts {
            let found = bounded.is_match(text, &mut minute()).unwrap();
            assert_eq!(found, expected.is_match(text), "{pattern} on {text:?}");
            let mut matches = Vec::new();
            let mut keep = |start, end| {
                matches.push(start..end);
                true
            };
            bounded.each_match(text, &mut minute(), &mut keep).unwrap();
            let expected_matches: Vec<_> = expected.find_iter(text).map(|m| m.range()).collect();
            assert_eq!(matches, expected_matches, "{pattern} on {text:?}");
            let replaced = replacer.replace_all(text, usize::MAX, &mut minute());
            assert_eq!(
                replaced.unwrap(),
                expected.replace_all(text, with),
                "{pattern} on {text:?}"
            );
        }
    }

    fn pick(seed: &mut u64, n: usize) -> usize {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (*seed >> 33) as usize % n
    }

    fn random_text(seed: &mut u64, longest: usize) -> String {
        const LETTERS: &[char] = &[
            'a', 'a', 'a', 'a', 'b', 'b', 'b', ' ', ' ', '\n', '\n', '\r', 'é', 'ก', '\u{e48}',
            '🙂',
        ];
        (0..pick(seed, longest + 1))
            .map(|_| LETTERS[pick(seed, LETTERS.len())])
            .collect()
    }

    fn random_pattern(seed: &mut u64, depth: u32) -> String {
        const LETTERS: &[&str] = &[
            "a", "a", "a", "b", "b", "é", "ก", " ", r"\n", "[ab]", "[^a]", "[é🙂]", ".", r"\w",
            r"\s",
        ];
        const LOOKS: &[&str] = &[
            r"\b",
            r"\b",
            r"\b",
            r"\B",
            "^",
            "$",
            "(?m:^)",
            "(?m:^)",
            "(?m:$)",
            "(?mR:^)",
            "(?mR:$)",
            r"\b{start}",
            r"\b{end}",
            r"\b{start-half}",
            r"\b{end-half}",
            r"(?-u:\b)",
            r"(?-u:\B)",
        ];
        const REPEATS: &[&str] = &[
            "*", "+", "+", "+", "?", "*?", "+?", "??", "{2}", "{1,3}", "{0,2}?", "{2,}",
        ];
        if depth == 0 || pick(seed, 5) == 0 {
            return match pick(seed, 20) {
                0 => String::new(),
                1..=7 => LOOKS[pick(seed, LOOKS.len())].to_owned(),
                _ => LETTERS[pick(seed, LETTERS.len())].to_owned(),
            };
        }
        let one = random_pattern(seed, depth - 1);
        let mut look = || LOOKS[pick(seed, LOOKS.len())];
        let (before, after) = (look(), look());
        match pick(seed, 18) {
            0..=5 => format!("{one}{}", random_pattern(seed, depth - 1)),
            6..=9 => format!("(?:{one}){}", REPEATS[pick(seed, REPEATS.len())]),
            10 | 11 => format!("(?:{one}|{})", random_pattern(seed, depth - 1)),
            12 | 13 => format!("({one})"),
            14 => format!("({one}){}", REPEATS[pick(seed, REPEATS.len())]),
            15 => format!("(?{}:{one})", ["m", "s", "i", "U"][pick(seed, 4)]),
            _ => format!("(?:{before}{one})+{after}"),
        }
    }
}

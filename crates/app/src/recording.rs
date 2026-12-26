//! What becomes of a copy, and what the person is told about it.

use crate::health;
use crate::help;
use crate::lang::Lang;
use crate::preview::beginning;
use crate::rules_view::{Compiled, Outcome, combine, compile, list_id};
use crate::settings::Loaded;
use hoardling_core::{App, Capture, Source};
use hoardling_sys::{Copied, Fields, TooLarge};
use std::sync::Arc;

/// Every picture with too many pixels is larger than this, and refused whatever the limit is.
const TOO_MANY_PIXELS: usize = 128 << 20;

/// The rules and the words for them. Whoever handles a copy takes one of these for all of it, since
/// the settings can change in between.
pub struct Recording {
    rules: Compiled,
    fields: Fields,
    lang: Arc<Lang>,
    hides_text: bool,
}

pub enum Judged {
    /// With what to say once it is saved.
    Save(Capture, Vec<String>),
    /// With the reason, if there is something to say.
    LeftOut(Option<String>),
}

impl Recording {
    pub fn new(loaded: &Loaded, lang: Arc<Lang>) -> Recording {
        let rules = compile(loaded, &lang);
        let fields = Fields {
            // shortcut: `record-origin` asks for both as well, once the store has a place for them.
            title: rules.rules.needs_title(),
            address: rules.rules.needs_address(),
            judged: rules.has_patterns(),
            max_bytes: (loaded.settings.max_clip_mb as usize) << 20,
            private: false,
        };
        Recording {
            rules,
            fields,
            lang,
            hides_text: loaded.settings.hide_text,
        }
    }

    /// While this is so, no copy may be saved.
    pub fn is_paused(&self) -> bool {
        self.rules.paused()
    }

    /// The first of the rules that keep things out and cannot be used.
    pub fn problem(&self) -> Option<String> {
        let problem = self.rules.problems.iter().find(|p| p.pauses)?;
        let place = self.place(problem.list, problem.at);
        let values = [("place", &*place), ("why", &*problem.sentence)];
        Some(self.lang.say("copy.rule-pauses", &values))
    }

    /// What `health` says about the recording with these rules, see `health::Recording::now`.
    pub(crate) fn now(
        &self,
        paused: bool,
        unread: Option<&[String]>,
        anyway: bool,
    ) -> health::Recording {
        health::Recording::now(paused, &self.rules, unread, anyway)
    }

    /// The lists whose rules did nothing for this copy, for want of a permission.
    pub(crate) fn not_working(&self, source: &Source) -> Vec<&'static str> {
        let lists = self.rules.rules.not_working(source).into_iter();
        lists.map(list_id).collect()
    }

    pub(crate) fn rules(&self) -> &hoardling_core::Rules {
        &self.rules.rules
    }

    pub(crate) fn fields(&self) -> Fields {
        self.fields
    }

    /// Why a copy was left out before it was read. The rule can be a password, so this never goes
    /// into the log.
    pub(crate) fn left_out(&self, rule: &str, source: &Source) -> String {
        let is_unknown = source.program.is_none()
            && source.path.is_none()
            && source.front.program.is_none()
            && source.front.path.is_none();
        if is_unknown && self.rules.refused_by_app_list(source) {
            return self.lang.say("copy.unknown-app", &[]);
        }
        self.because("copy.left-out", rule)
    }

    fn because(&self, key: &str, rule: &str) -> String {
        if self.hides_text {
            return self.lang.say(key, &[("rule", &beginning(rule))]);
        }
        self.lang.say(key, &[("rule", rule)])
    }

    /// Can take a quarter of a second for every app that can have made the copy.
    pub fn judge(&self, copied: Copied) -> Judged {
        let others: Vec<Outcome> = copied
            .others
            .iter()
            .map(|source| self.rules.judge(copied.capture.clone(), source))
            .collect();
        let mut outcomes = vec![self.rules.judge(copied.capture, &copied.source)];
        outcomes.extend(others);
        let why = |key, rule: &str| Judged::LeftOut(Some(self.because(key, rule)));
        match combine(outcomes) {
            // shortcut: `group` and `cleaned` wait for a store that can keep them.
            Outcome::Save {
                capture,
                partly,
                clean_stopped,
                ..
            } => {
                let mut remarks = self.without(&copied.too_large);
                if partly {
                    remarks.push(self.lang.say("copy.partly", &[]));
                }
                if let Some((list, at)) = clean_stopped {
                    let place = self.place(list, at);
                    remarks.push(self.lang.say("copy.not-cleaned", &[("place", &place)]));
                }
                Judged::Save(capture, remarks)
            }
            Outcome::LeftOut { rule } => why("copy.left-out", &rule),
            Outcome::Stopped { rule } => why("copy.slow", &rule),
            Outcome::Unreadable { rule } => why("copy.unreadable", &rule),
            Outcome::Paused | Outcome::Empty | Outcome::TooLong => Judged::LeftOut(None),
        }
    }

    /// For text that was not copied: a tool made it, a picture was read, or it came from another
    /// computer. Only the patterns for text count. With the reason if it must not be saved.
    pub fn judge_text(&self, text: &str) -> Result<(), Option<String>> {
        let why = |key, rule: &str| Some(self.lang.say(key, &[("rule", rule)]));
        match self.rules.judge_text(text, &App::default()) {
            Outcome::Save { .. } => Ok(()),
            Outcome::LeftOut { rule } => Err(why("copy.left-out", &rule)),
            Outcome::Stopped { rule } => Err(why("copy.slow", &rule)),
            Outcome::Unreadable { rule } => Err(why("copy.unreadable", &rule)),
            Outcome::Paused => Err(self.problem()),
            Outcome::Empty | Outcome::TooLong => Err(None),
        }
    }

    pub(crate) fn not_saved(&self, why: &str) -> String {
        self.lang.say("text-tools.not-saved", &[("why", why)])
    }

    /// Only of what the person knows. Programs add much under names of their own.
    fn without(&self, too_large: &[TooLarge]) -> Vec<String> {
        let max = self.fields.max_bytes;
        let limit = (max >> 20).to_string();
        let mut remarks: Vec<String> = Vec::new();
        for large in too_large {
            let has_too_many_pixels = |bytes| bytes > TOO_MANY_PIXELS && bytes < max;
            let key = match &*large.format {
                "text/html" | "text/rtf" => "copy.without-formatting",
                "text/uri-list" => "copy.without-files",
                "image/png" if large.bytes.is_some_and(has_too_many_pixels) => {
                    "copy.too-many-pixels"
                }
                "image/png" => "copy.without-picture",
                _ => continue,
            };
            let remark = self.lang.say(key, &[("limit", &limit)]);
            if !remarks.contains(&remark) {
                remarks.push(remark);
            }
        }
        remarks
    }

    fn place(&self, list: &str, at: Option<usize>) -> String {
        let label = help::entry(list).map_or(list, |entry| self.lang.label(entry));
        match at {
            Some(at) => {
                let row = (at + 1).to_string();
                self.lang
                    .say("copy.entry", &[("setting", label), ("row", &row)])
            }
            None => self.lang.say("copy.setting", &[("setting", label)]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{PatternRule, Settings};
    use hoardling_core::{Format, Origin};
    use std::path::Path;

    fn recording(settings: Settings) -> Recording {
        let mut loaded = Settings::load(Path::new("no such folder"));
        loaded.settings = settings;
        Recording::new(&loaded, Arc::new(Lang::new("en", &[])))
    }

    fn from(program: &str) -> Source {
        Source {
            program: Some(program.into()),
            ..Source::default()
        }
    }

    fn copied(text: &str, sources: [&str; 2]) -> Copied {
        let format = |name: &str| Format {
            name: name.into(),
            data: text.into(),
        };
        let [source, other] = sources.map(from);
        Copied {
            capture: Capture {
                formats: vec![format("text/plain"), format("text/html")],
                source_app: None,
                at: 0,
                origin: Origin::default(),
            },
            source,
            others: vec![other],
            number: 1,
            too_large: Vec::new(),
            missing: Vec::new(),
        }
    }

    fn patterns(pattern: &str) -> Settings {
        Settings {
            skip_patterns: vec![PatternRule {
                pattern: pattern.into(),
                app: Some("Vault".into()),
            }],
            ..Settings::default()
        }
    }

    #[test]
    fn a_rule_for_any_of_the_apps_leaves_the_copy_out() {
        let recording = recording(patterns("secret"));
        assert!(recording.fields().judged);
        let judge = |text, sources| recording.judge(copied(text, sources));
        for sources in [["Mail", "Vault"], ["Vault", "Mail"]] {
            let Judged::LeftOut(Some(why)) = judge("a secret", sources) else {
                panic!("it is saved");
            };
            assert_eq!(why, "A copy was left out by the rule \"secret\".");
        }
        let saved = judge("a secret", ["Mail", "Notes"]);
        let Judged::Save(capture, remarks) = saved else {
            panic!("it is left out");
        };
        assert_eq!(capture.formats.len(), 2);
        assert_eq!(remarks, Vec::<String>::new());
        assert!(matches!(judge("open", ["Mail", "Vault"]), Judged::Save(..)));
    }

    #[test]
    fn a_rule_is_not_named_in_full_while_text_is_hidden() {
        let recording = recording(Settings {
            hide_text: true,
            ..patterns("secret")
        });
        let Judged::LeftOut(Some(why)) = recording.judge(copied("a secret", ["Vault"; 2])) else {
            panic!("it is saved");
        };
        assert_eq!(why, "A copy was left out by the rule \"s…\".");
        assert_eq!(recording.left_out("secret", &from("Vault")), why);
    }

    #[test]
    fn what_was_too_large_is_told_once_and_in_words_that_people_know() {
        let remarks = |max_clip_mb, too_large: &[(&str, usize)]| {
            let recording = recording(Settings {
                max_clip_mb,
                ..Settings::default()
            });
            let mut copied = copied("hi", ["Mail", "Mail"]);
            copied.too_large = too_large
                .iter()
                .map(|(format, mb)| TooLarge {
                    format: format.to_string(),
                    bytes: Some(mb << 20),
                })
                .collect();
            match recording.judge(copied) {
                Judged::Save(_, remarks) => remarks,
                Judged::LeftOut(_) => panic!("it is left out"),
            }
        };
        let texts = [("text/html", 70), ("text/rtf", 80), ("win:Cells", 90)];
        let formatting =
            "A copy was saved without its formatting, because the whole copy is larger than 64 MB.";
        assert_eq!(remarks(64, &texts), [formatting]);
        let picture =
            "A copy was saved without its picture, because the whole copy is larger than 64 MB.";
        assert_eq!(remarks(64, &[("image/png", 60)]), [picture]);
        assert_eq!(remarks(64, &[("image/png", 200)]), [picture]);
        let pixels =
            "A copy was saved without its picture, because the picture has too many pixels.";
        assert_eq!(remarks(1000, &[("image/png", 200)]), [pixels]);
    }

    #[test]
    fn a_rule_that_cannot_be_used_is_named_with_its_place() {
        assert_eq!(recording(patterns("secret")).problem(), None);
        let broken = recording(patterns("("));
        assert!(broken.is_paused());
        let problem = broken.problem().unwrap();
        let start = "Nothing is recorded because of \"Text to leave out\", entry 1. This pattern";
        assert!(problem.starts_with(start), "{problem}");
        assert!(
            problem.ends_with("settings.toml, start Hoardling again."),
            "{problem}"
        );
    }

    #[test]
    fn a_pattern_for_text_keeps_a_made_text_out() {
        let skip = |app: Option<&str>| {
            recording(Settings {
                skip_patterns: vec![PatternRule {
                    pattern: "secret".into(),
                    app: app.map(Into::into),
                }],
                ..Settings::default()
            })
        };
        let why = "A copy was left out by the rule \"secret\".";
        assert_eq!(skip(None).judge_text("a secret"), Err(Some(why.into())));
        assert_eq!(skip(None).judge_text("open"), Ok(()));
        // Nobody knows the app of a made text, so in doubt a rule for one app keeps it out too.
        assert_eq!(
            skip(Some("Vault")).judge_text("a secret"),
            Err(Some(why.into()))
        );
    }

    #[test]
    fn an_unknown_app_is_only_the_reason_if_a_list_of_apps_refused_it() {
        let only = recording(Settings {
            only_apps: vec!["Mail".into()],
            ..Settings::default()
        });
        let unknown = "A copy was left out, because the app it came from could not be found out.";
        assert_eq!(only.left_out("Mail", &Source::default()), unknown);
        let by_rule = "A copy was left out by the rule \"Mail\".";
        assert_eq!(only.left_out("Mail", &from("Notes")), by_rule);
        let in_front = Source {
            front: App {
                program: Some("Notes".into()),
                path: None,
            },
            ..Source::default()
        };
        assert_eq!(only.left_out("Mail", &in_front), by_rule);
    }
}

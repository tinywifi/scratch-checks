//! The person's scripts: files in the `scripts` folder inside the data folder.
//!
//! Nothing here starts a thread or a timer. The caller gives the time, and runs
//! every call on one thread that does not own the database.

use std::cell::RefCell;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use hoardling_core::script::{Outcome, Runner, Script, ScriptClip, ScriptError};

use crate::lang::Lang;

pub const MAX_FILE_BYTES: usize = 64 * 1024;
pub const MAX_SCRIPTS: usize = 32;
/// For all the scripts of one copy or paste. A script that has started is not
/// stopped, so the last one can go past this by its own limits.
pub const TOTAL_TIME: Duration = Duration::from_secs(10);
pub const IDLE: Duration = Duration::from_secs(2 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Copy,
    Paste,
    Demand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// The file name without `.rhai`.
    pub name: String,
    /// The file itself, for whoever edits it. The name alone does not tell it.
    pub path: PathBuf,
    /// `None` if the first line does not say it.
    pub used: Option<Use>,
    pub problem: Option<Fault>,
    /// Its own switch. A script that is off is neither run nor offered.
    pub on: bool,
}

/// Why a file cannot run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Its name ends in `.rhai.txt`.
    Rename,
    /// With what the system says.
    Unreadable(String),
    TooMany,
    TooLarge,
    NotUtf8,
    NoUse,
    Mistake {
        line: Option<usize>,
        /// The engine's own words. They quote the script, which may hold a
        /// secret, so only the list has them.
        engine: Option<String>,
    },
}

/// Why a script stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// What the runner said, as it said it.
    Program(String),
    Elevated,
    ProgramsOff,
    OutOfTime,
    Operations,
    Milliseconds(String),
    OperationLimit(String),
    ClipTooLarge,
    TextTooLong,
    PatternTooLong,
    TooManyGroups,
    ReplacementTooLong,
    ResultTooLong,
    AnswerTooLong,
    BadPattern,
    ProgramsSlow,
    NoFunction,
    NoVariable,
    WrongType,
    DivisionByZero,
    PastList,
    PastText,
    Unknown,
}

/// One thing to tell about a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    Off,
    NoneToRun,
    /// With what the system says.
    Folder(String),
    DidNotRun {
        name: String,
        fault: Fault,
    },
    /// The time was up before this one.
    Late(String),
    Failed {
        name: String,
        line: Option<usize>,
        why: Why,
    },
    Left,
}

/// What a run has to tell, for the log and the person. It never holds clip text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report(pub Vec<Said>);

impl Report {
    pub fn sentence(&self, lang: &Lang) -> String {
        let all: Vec<String> = self.0.iter().map(|said| said.sentence(lang)).collect();
        all.join(" ")
    }
}

impl Fault {
    pub fn sentence(&self, lang: &Lang) -> String {
        let say =
            |key: &str, values: &[(&str, &str)]| lang.say(&format!("scripts.fault.{key}"), values);
        match self {
            Fault::Rename => say("rename", &[]),
            Fault::Unreadable(error) => say("unreadable", &[("error", error)]),
            Fault::TooMany => say("too-many", &[("most", &MAX_SCRIPTS.to_string())]),
            Fault::TooLarge => say(
                "too-large",
                &[("most", &(MAX_FILE_BYTES / 1024).to_string())],
            ),
            Fault::NotUtf8 => say("not-utf8", &[]),
            Fault::NoUse => say("no-use", &[]),
            Fault::Mistake {
                engine: Some(error),
                ..
            } => say("mistake-quoted", &[("error", error)]),
            Fault::Mistake {
                line: Some(line), ..
            } => say("mistake-at", &[("line", &line.to_string())]),
            Fault::Mistake { .. } => say("mistake", &[]),
        }
    }
}

impl Why {
    pub fn sentence(&self, lang: &Lang) -> String {
        let say = |key: &str| lang.say(&format!("scripts.why.{key}"), &[]);
        let count = |key: &str, number: &str| {
            lang.say(&format!("scripts.why.{key}"), &[("number", number)])
        };
        match self {
            Why::Program(said) => said.clone(),
            Why::Elevated => say("elevated"),
            Why::ProgramsOff => say("programs-off"),
            Why::OutOfTime => say("out-of-time"),
            Why::Operations => say("operations"),
            Why::Milliseconds(number) => count("time-limit", number),
            Why::OperationLimit(number) => count("operation-limit", number),
            Why::ClipTooLarge => say("clip-too-large"),
            Why::TextTooLong => say("text-too-long"),
            Why::PatternTooLong => say("pattern-too-long"),
            Why::TooManyGroups => say("too-many-groups"),
            Why::ReplacementTooLong => say("replacement-too-long"),
            Why::ResultTooLong => say("result-too-long"),
            Why::AnswerTooLong => say("answer-too-long"),
            Why::BadPattern => say("bad-pattern"),
            Why::ProgramsSlow => say("programs-slow"),
            Why::NoFunction => say("no-function"),
            Why::NoVariable => say("no-variable"),
            Why::WrongType => say("wrong-type"),
            Why::DivisionByZero => say("division-by-zero"),
            Why::PastList => say("past-list"),
            Why::PastText => say("past-text"),
            Why::Unknown => say("unknown"),
        }
    }
}

impl Said {
    pub fn sentence(&self, lang: &Lang) -> String {
        let say =
            |key: &str, values: &[(&str, &str)]| lang.say(&format!("scripts.said.{key}"), values);
        match self {
            Said::Off => say("off", &[]),
            Said::NoneToRun => say("none-to-run", &[]),
            Said::Folder(error) => say("folder", &[("error", error)]),
            Said::DidNotRun { name, fault } => say(
                "did-not-run",
                &[("name", name), ("why", &fault.sentence(lang))],
            ),
            Said::Late(name) => say(
                "late",
                &[
                    ("name", name),
                    ("seconds", &TOTAL_TIME.as_secs().to_string()),
                ],
            ),
            Said::Failed {
                name,
                line: Some(line),
                why,
            } => say(
                "failed-at",
                &[
                    ("name", name),
                    ("line", &line.to_string()),
                    ("why", &why.sentence(lang)),
                ],
            ),
            Said::Failed {
                name,
                line: None,
                why,
            } => say("failed", &[("name", name), ("why", &why.sentence(lang))]),
            Said::Left => say("left", &[]),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switches<'a> {
    pub scripts: bool,
    pub outside_programs: bool,
    /// Whether this process runs as administrator, not what the setting says.
    pub elevated: bool,
    /// The names of the scripts that are switched off, from the settings.
    pub off: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub outcome: Outcome,
    pub error: Option<Report>,
    /// A script for this use failed or could not run, so no change was kept.
    pub failed: bool,
}

pub struct Scripts {
    folder: PathBuf,
    loaded: Option<Loaded>,
    last_used: Option<Instant>,
}

struct Loaded {
    seen: Vec<Seen>,
    /// The names that were off, which do not count towards the limit.
    off: Vec<String>,
    items: Vec<Item>,
}

/// What a look at the folder tells about one entry, without opening it.
#[derive(PartialEq, Eq)]
struct Seen {
    name: String,
    path: PathBuf,
    file: bool,
    len: u64,
    modified: Option<SystemTime>,
}

struct Item {
    name: String,
    path: PathBuf,
    used: Option<Use>,
    script: Result<Script, Fault>,
    /// Whether the log was told that this one has no use.
    told: bool,
    /// The file was there and could not be read, so it is read again next time.
    unread: bool,
    /// Whether it is one of the first `MAX_SCRIPTS`.
    within: bool,
}

impl Item {
    fn fault(&self) -> Option<&Fault> {
        self.script.as_ref().err()
    }
}

impl Scripts {
    /// Reads nothing yet.
    pub fn new(data_folder: &Path) -> Scripts {
        Scripts {
            folder: data_folder.join("scripts"),
            loaded: None,
            last_used: None,
        }
    }

    /// Reads the files now and gives them in the order in which they run.
    pub fn list(&mut self, now: Instant, off: &[String]) -> Result<Vec<Listed>, Said> {
        self.loaded = None;
        self.last_used = Some(now);
        Ok(self
            .load(off)?
            .iter()
            .map(|s| Listed {
                name: s.name.clone(),
                path: s.path.clone(),
                used: s.used,
                problem: s.fault().cloned(),
                on: !off.contains(&s.name),
            })
            .collect())
    }

    pub fn on_copy(
        &mut self,
        clip: ScriptClip,
        switches: Switches<'_>,
        runner: Runner<'_>,
        clock: &dyn Fn() -> Instant,
    ) -> Ran {
        self.run(Use::Copy, None, clip, switches, runner, clock)
    }

    pub fn on_paste(
        &mut self,
        clip: ScriptClip,
        switches: Switches<'_>,
        runner: Runner<'_>,
        clock: &dyn Fn() -> Instant,
    ) -> Ran {
        self.run(Use::Paste, None, clip, switches, runner, clock)
    }

    pub fn on_demand(
        &mut self,
        name: &str,
        clip: ScriptClip,
        switches: Switches<'_>,
        runner: Runner<'_>,
        clock: &dyn Fn() -> Instant,
    ) -> Ran {
        self.run(Use::Demand, Some(name), clip, switches, runner, clock)
    }

    /// When the caller should call [`Scripts::expire`], if at all.
    pub fn expiry(&self) -> Option<Instant> {
        self.loaded.as_ref()?;
        Some(self.last_used? + IDLE)
    }

    pub fn expire(&mut self, now: Instant) {
        if self.expiry().is_some_and(|at| now >= at) {
            self.loaded = None;
        }
    }

    fn run(
        &mut self,
        used: Use,
        only: Option<&str>,
        clip: ScriptClip,
        switches: Switches<'_>,
        runner: Runner<'_>,
        clock: &dyn Fn() -> Instant,
    ) -> Ran {
        if !switches.scripts {
            self.loaded = None;
            let error = only.map(|_| Report(vec![Said::Off]));
            return unchanged(clip, error);
        }
        let start = clock();
        self.last_used = Some(start);
        let items = match self.load(switches.off) {
            Ok(items) => items,
            Err(e) => {
                let ran = unchanged(clip, Some(Report(vec![e, Said::Left])));
                return Ran {
                    failed: true,
                    ..ran
                };
            }
        };

        let allowed = switches.outside_programs && !switches.elevated;
        let late = || clock().saturating_duration_since(start) >= TOTAL_TIME;
        let mut current = clip.clone();
        let mut said = Vec::new();
        let (mut failed, mut found, mut was_late) = (false, false, false);
        for item in items {
            let name = &item.name;
            if switches.off.contains(name) {
                continue;
            }
            // It may be meant for this copy or paste, so it is named. It is not
            // known to be, so it does not undo what the others change.
            if item.used.is_none() && used != Use::Demand {
                if let (false, Err(fault)) = (item.told, &item.script) {
                    item.told = true;
                    said.push(Said::DidNotRun {
                        name: name.clone(),
                        fault: fault.unquoted(),
                    });
                }
                continue;
            }
            if item.used != Some(used) || only.is_some_and(|only| only != name) {
                continue;
            }
            found = true;
            if !was_late && late() {
                (failed, was_late) = (true, true);
                said.push(Said::Late(name.clone()));
            }
            let script = match &item.script {
                Ok(script) => script,
                Err(fault) => {
                    failed = true;
                    said.push(Said::DidNotRun {
                        name: name.clone(),
                        fault: fault.unquoted(),
                    });
                    continue;
                }
            };
            // What the runner said is safe to show; what a script throws is not.
            let refused = RefCell::new(None);
            let watched = |program: &str, input: &str| {
                let answer = if late() {
                    Err(OUT_OF_TIME.to_owned())
                } else {
                    runner(program, input)
                };
                if let Err(e) = &answer {
                    *refused.borrow_mut() = Some(e.clone());
                }
                answer
            };
            let watched: Option<Runner<'_>> = if allowed { Some(&watched) } else { None };
            // After a failure no change is kept, but the later scripts still
            // run, so that one which drops private copies can still do so.
            let input = if failed {
                clip.clone()
            } else {
                current.clone()
            };
            match script.run_with(input, watched) {
                Ok(Outcome::Keep(changed)) => current = changed,
                Ok(Outcome::Skip) => {
                    return Ran {
                        outcome: Outcome::Skip,
                        error: (!said.is_empty()).then_some(Report(said)),
                        failed,
                    };
                }
                Err(e) => {
                    failed = true;
                    said.push(describe(
                        name,
                        &e,
                        refused.into_inner().as_deref(),
                        switches,
                    ));
                }
            }
        }
        self.last_used = Some(clock());
        if only.is_some() && !found {
            return unchanged(clip, Some(Report(vec![Said::NoneToRun])));
        }
        if failed {
            if !said.is_empty() {
                said.push(Said::Left);
            }
            current = clip;
        }
        let error = (!said.is_empty()).then_some(Report(said));
        Ran {
            outcome: Outcome::Keep(current),
            error,
            failed,
        }
    }

    /// Looks at the folder, and reads the files again if anything in it differs.
    fn load(&mut self, off: &[String]) -> Result<&mut [Item], Said> {
        let seen = look(&self.folder).map_err(|e| Said::Folder(e.to_string()))?;
        if self
            .loaded
            .as_ref()
            .is_none_or(|l| l.seen != seen || l.off != off)
        {
            let mut counted = 0;
            let items = seen
                .iter()
                .map(|entry| {
                    let within = off.contains(&entry.name) || {
                        counted += 1;
                        counted <= MAX_SCRIPTS
                    };
                    read_script(entry, within)
                })
                .collect();
            let off = off.to_vec();
            self.loaded = Some(Loaded { seen, off, items });
        } else if let Some(loaded) = &mut self.loaded {
            // Whoever held a file can let go of it without changing size or time.
            for (entry, item) in loaded.seen.iter().zip(&mut loaded.items) {
                if item.unread {
                    let mut again = read_script(entry, item.within);
                    again.told = item.told && again.fault() == item.fault();
                    *item = again;
                }
            }
        }
        Ok(self.loaded.as_mut().map_or(&mut [], |l| &mut l.items))
    }
}

fn unchanged(clip: ScriptClip, error: Option<Report>) -> Ran {
    Ran {
        outcome: Outcome::Keep(clip),
        error,
        failed: false,
    }
}

fn look(folder: &Path) -> io::Result<Vec<Seen>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut seen = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        // Notepad can add .txt, and such a script must not be left out unsaid.
        let file_name = entry.file_name().to_string_lossy().to_lowercase();
        let is_script = file_name.ends_with(".rhai") || file_name.ends_with(".rhai.txt");
        let hidden = entry.file_name().as_encoded_bytes().starts_with(b".");
        if !is_script || hidden || entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        // Through a link, to what it points at.
        let metadata = fs::metadata(&path).ok();
        seen.push(Seen {
            name: path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            file: metadata.as_ref().is_some_and(fs::Metadata::is_file),
            len: metadata.as_ref().map_or(0, fs::Metadata::len),
            modified: metadata.and_then(|m| m.modified().ok()),
            path,
        });
    }
    seen.sort_by_cached_key(|s| (s.name.to_lowercase(), s.path.clone()));
    Ok(seen)
}

fn read_script(entry: &Seen, within_count: bool) -> Item {
    if entry
        .path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("txt"))
    {
        return Item {
            name: entry.name.clone(),
            path: entry.path.clone(),
            within: within_count,
            used: None,
            script: Err(Fault::Rename),
            told: false,
            unread: false,
        };
    }
    let mut bytes = Vec::new();
    // Anything but a file, a pipe for one, could block the read.
    let read = if entry.file {
        fs::File::open(&entry.path).and_then(|f| {
            f.take(MAX_FILE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map(drop)
        })
    } else {
        Err(io::Error::other(
            "it is not a file, or a link that leads nowhere",
        ))
    };
    // The use is read even from a file that cannot run, so that a copy or a
    // paste can say that it did not.
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let used = use_of(text);
    let unread = entry.file && read.is_err();
    let script = if let Err(e) = read {
        Err(Fault::Unreadable(e.to_string()))
    } else if !within_count {
        Err(Fault::TooMany)
    } else if bytes.len() > MAX_FILE_BYTES {
        Err(Fault::TooLarge)
    } else if std::str::from_utf8(&bytes).is_err() {
        Err(Fault::NotUtf8)
    } else if used.is_none() {
        Err(Fault::NoUse)
    } else {
        Script::compile(text).map_err(|e| Fault::Mistake {
            line: e.line,
            engine: Some(e.to_string()),
        })
    };
    Item {
        name: entry.name.clone(),
        path: entry.path.clone(),
        within: within_count,
        used,
        script,
        told: false,
        unread,
    }
}

fn use_of(text: &str) -> Option<Use> {
    let comment = text.lines().next()?.trim().strip_prefix("//")?;
    match comment.trim().strip_prefix("use:")?.trim() {
        "copy" => Some(Use::Copy),
        "paste" => Some(Use::Paste),
        "demand" => Some(Use::Demand),
        _ => None,
    }
}

impl Fault {
    /// Without the engine's words, for what goes to the log.
    fn unquoted(&self) -> Fault {
        match self {
            Fault::Mistake { line, .. } => Fault::Mistake {
                line: *line,
                engine: None,
            },
            other => other.clone(),
        }
    }
}

const OUT_OF_TIME: &str = "the scripts ran out of time";

/// The engine's messages can quote values from the clip, so none is passed on.
/// Each known one becomes a reason of our own.
fn describe(
    name: &str,
    error: &ScriptError,
    program_failed: Option<&str>,
    switches: Switches<'_>,
) -> Said {
    let message = error.message.as_str();
    let runtime = message.strip_prefix("Runtime error: ").unwrap_or(message);
    // From inside a function of the script, rhai adds where it was.
    let runtime = match runtime.split_once("\nin ") {
        Some((inner, _)) => inner.rfind(" (line ").map_or(inner, |at| &inner[..at]),
        None => runtime,
    };
    // Core's two limits come with their number.
    let number = || runtime.chars().filter(char::is_ascii_digit).collect();
    let why = if let Some(failed) = program_failed.filter(|f| *f == runtime) {
        if failed == OUT_OF_TIME {
            Why::OutOfTime
        } else {
            Why::Program(failed.to_owned())
        }
    } else if runtime == "scripts may not start programs" {
        if switches.elevated {
            Why::Elevated
        } else {
            Why::ProgramsOff
        }
    } else if message.starts_with("time limit") {
        Why::Milliseconds(number())
    } else if message.starts_with("limit of") {
        Why::OperationLimit(number())
    } else {
        [
            ("clip is too large for scripts", Why::ClipTooLarge),
            ("text is too long for a pattern search", Why::TextTooLong),
            ("pattern is too long", Why::PatternTooLong),
            ("pattern has too many groups", Why::TooManyGroups),
            ("replacement is too long", Why::ReplacementTooLong),
            ("result is too long", Why::ResultTooLong),
            ("the program's answer is too long", Why::AnswerTooLong),
            ("bad pattern", Why::BadPattern),
            ("programs took more than", Why::ProgramsSlow),
            ("Too many operations", Why::Operations),
            ("Function not found", Why::NoFunction),
            ("Variable not found", Why::NoVariable),
            ("Data type incorrect", Why::WrongType),
            ("Division by zero", Why::DivisionByZero),
            ("Array index", Why::PastList),
            ("String index", Why::PastText),
        ]
        .into_iter()
        .find(|(start, _)| runtime.starts_with(start))
        .map_or(Why::Unknown, |(_, why)| why)
    };
    Said::Failed {
        name: name.to_owned(),
        line: error.line,
        why,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    const ON: Switches = Switches {
        scripts: true,
        outside_programs: true,
        elevated: false,
        off: &[],
    };

    fn folder(files: &[(&str, &str)]) -> (tempfile::TempDir, Scripts) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("scripts")).unwrap();
        for (file, body) in files {
            fs::write(dir.path().join("scripts").join(file), body).unwrap();
        }
        let scripts = Scripts::new(dir.path());
        (dir, scripts)
    }

    fn clip(text: &str) -> ScriptClip {
        ScriptClip {
            text: Some(text.to_owned()),
            app: None,
            title: None,
            group: None,
        }
    }

    fn no_programs(_: &str, _: &str) -> Result<String, String> {
        panic!("no program was expected")
    }

    fn en() -> Lang {
        Lang::new("en", &[])
    }

    fn told(ran: Ran) -> Option<String> {
        ran.error.map(|report| report.sentence(&en()))
    }

    fn problem(listed: &Listed) -> String {
        listed.problem.as_ref().unwrap().sentence(&en())
    }

    fn text(ran: &Ran) -> &str {
        match &ran.outcome {
            Outcome::Keep(clip) => clip.text.as_deref().unwrap(),
            Outcome::Skip => panic!("skipped"),
        }
    }

    fn copy(scripts: &mut Scripts, input: &str) -> Ran {
        scripts.on_copy(clip(input), ON, &no_programs, &Instant::now)
    }

    #[test]
    fn scripts_run_in_name_order_for_their_use_only() {
        let (_dir, mut s) = folder(&[
            ("20-b.rhai", "// use: copy\nclip.text += \"b\";"),
            ("10-A.rhai", "// use: copy\nclip.text += \"a\";"),
            ("15-p.rhai", "// use: paste\nclip.text += \"p\";"),
            ("30-d.RHAI", "\u{feff}//use:demand\r\nclip.text += \"d\";"),
            ("notes.txt", "// use: copy\nskip();"),
        ]);
        assert_eq!(text(&copy(&mut s, "")), "ab");
        let pasted = s.on_paste(clip(""), ON, &no_programs, &Instant::now);
        assert_eq!(text(&pasted), "p");
        let asked = s.on_demand("30-d", clip(""), ON, &no_programs, &Instant::now);
        assert_eq!((text(&asked), asked.error.as_ref()), ("d", None));
        let asked = s.on_demand("10-A", clip(""), ON, &no_programs, &Instant::now);
        assert!(told(asked).unwrap().contains("no script with this name"));
        let names: Vec<String> = s
            .list(Instant::now(), &[])
            .unwrap()
            .into_iter()
            .map(|l| l.name)
            .collect();
        assert_eq!(names, ["10-A", "15-p", "20-b", "30-d"]);
    }

    #[test]
    fn switched_off_reads_nothing_and_changes_nothing() {
        let (_dir, mut s) = folder(&[("a.rhai", "// use: copy\nclip.text = \"x\";")]);
        let off = Switches {
            scripts: false,
            ..ON
        };
        let ran = s.on_copy(clip("kept"), off, &no_programs, &Instant::now);
        assert_eq!((text(&ran), ran.error.as_ref()), ("kept", None));
        assert!(s.loaded.is_none());
        let ran = s.on_demand("a", clip("kept"), off, &no_programs, &Instant::now);
        assert!(told(ran).unwrap().contains("Scripts are off"));
    }

    #[test]
    fn no_folder_is_no_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Scripts::new(dir.path());
        assert_eq!(s.list(Instant::now(), &[]), Ok(Vec::new()));
        assert_eq!(copy(&mut s, "a").error, None);
        assert!(!dir.path().join("scripts").exists());
    }

    #[test]
    fn failed_script_leaves_the_clip_unchanged_and_names_the_line() {
        let (_dir, mut s) = folder(&[
            ("1.rhai", "// use: copy\nclip.text = \"changed\";"),
            ("2 bad.rhai", "// use: copy\nlet a = 1;\nthrow clip.text;"),
            ("3.rhai", "// use: copy\nclip.text += \"!\";"),
        ]);
        let ran = copy(&mut s, "secret");
        assert_eq!(text(&ran), "secret");
        let error = told(ran).unwrap();
        assert!(error.contains("“2 bad” failed at line 3"), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    #[test]
    fn no_message_quotes_the_clip() {
        for body in [
            "throw clip.text;",
            "throw \"the program failed with exit code \" + clip.text;",
            "throw \"time\" + clip.text;",
            "Fn(clip.text).call();",
            "matches(\"a\", clip.text + \"(\");",
            "let m = #{}; m[clip.text] += 1;",
            "parse_int(clip.text);",
            "let a = []; a[parse_int(\"9\")]; clip.text",
            "run(clip.text, clip.text); throw clip.text;",
        ] {
            let (_dir, mut s) = folder(&[("a.rhai", &format!("// use: copy\n{body}"))]);
            let fails = |_: &str, _: &str| Ok(String::new());
            let ran = s.on_copy(clip("hunter2"), ON, &fails, &Instant::now);
            let error = told(ran).expect(body);
            assert!(!error.contains("hunter2"), "{body}: {error}");
        }
    }

    #[test]
    fn known_failures_say_why() {
        for (body, why) in [
            // Which of the two limits comes first depends on the machine.
            ("loop { }", "limit"),
            ("fn inner() { loop { } }\ninner();", "limit"),
            ("nothing();", "function that does not exist"),
            ("x = 1;", "never set"),
            ("clip.text = 1;", "wrong type"),
            ("1 / 0;", "divides by zero"),
            ("matches(\"a\", \"(\");", "pattern is not valid"),
        ] {
            let (_dir, mut s) = folder(&[("a.rhai", &format!("// use: copy\n{body}"))]);
            let error = told(copy(&mut s, "a")).expect(body);
            assert!(error.contains(why), "{body}: {error}");
        }
    }

    #[test]
    fn a_later_script_can_still_drop_the_clip_after_an_error() {
        let (_dir, mut s) = folder(&[
            ("1.rhai", "// use: copy\nnothing();"),
            (
                "2.rhai",
                "// use: copy\nif clip.text == \"secret\" { skip(); }",
            ),
        ]);
        let ran = copy(&mut s, "secret");
        assert_eq!(ran.outcome, Outcome::Skip);
        assert!(told(ran).unwrap().contains("“1”"));
    }

    #[test]
    fn bad_files_are_listed_and_said_at_their_use() {
        let large = format!("// use: copy\n//{}", "x".repeat(MAX_FILE_BYTES));
        let (dir, mut s) = folder(&[
            ("large.rhai", &large),
            ("broken.rhai", "// use: paste\nlet = ;"),
            ("unsaid.rhai", "skip();"),
        ]);
        fs::write(
            dir.path().join("scripts/latin.rhai"),
            b"// use: demand\n\xe9",
        )
        .unwrap();
        fs::create_dir(dir.path().join("scripts/folder.rhai")).unwrap();
        let listed = s.list(Instant::now(), &[]).unwrap();
        let problems: Vec<(&str, Option<Use>, String)> = listed
            .iter()
            .map(|l| (l.name.as_str(), l.used, problem(l)))
            .collect();
        assert_eq!(problems.len(), 4);
        assert!(problems[0].2.contains("line 2"), "{problems:?}");
        assert_eq!(problems[0].1, Some(Use::Paste));
        assert!(problems[1].2.contains("larger than 64 KiB"));
        assert!(problems[2].2.contains("UTF-8"));
        assert!(problems[3].2.contains("first line"));
        assert_eq!(problems[3].1, None);
        assert!(told(copy(&mut s, "a")).unwrap().contains("“large”"));
    }

    #[test]
    fn only_so_many_scripts_run() {
        let names: Vec<String> = (0..=MAX_SCRIPTS).map(|i| format!("{i:03}.rhai")).collect();
        let files: Vec<(&str, &str)> = names
            .iter()
            .map(|n| (n.as_str(), "// use: copy\n"))
            .collect();
        let (_dir, mut s) = folder(&files);
        let listed = s.list(Instant::now(), &[]).unwrap();
        assert_eq!(listed.iter().filter(|l| l.problem.is_none()).count(), 32);
        assert!(problem(&listed[32]).contains("first 32"));
        assert!(copy(&mut s, "a").error.is_some());
    }

    #[test]
    fn a_script_that_is_off_does_not_use_up_the_limit() {
        let names: Vec<String> = (0..=MAX_SCRIPTS).map(|i| format!("{i:03}.rhai")).collect();
        let files: Vec<(&str, &str)> = names
            .iter()
            .map(|n| (n.as_str(), "// use: copy\n"))
            .collect();
        let (_dir, mut s) = folder(&files);
        assert!(s.list(Instant::now(), &[]).unwrap()[32].problem.is_some());
        let off = ["000".to_string()];
        let listed = s.list(Instant::now(), &off).unwrap();
        assert_eq!(listed[32].problem, None);
        let switches = Switches { off: &off, ..ON };
        assert_eq!(
            s.on_copy(clip("a"), switches, &no_programs, &Instant::now)
                .error,
            None
        );
        assert!(copy(&mut s, "a").error.is_some());
    }

    #[test]
    fn no_runner_when_switched_off_or_elevated() {
        let (_dir, mut s) = folder(&[("a.rhai", "// use: copy\nclip.text = run(\"x\", \"\");")]);
        let off = Switches {
            outside_programs: false,
            ..ON
        };
        let elevated = Switches {
            elevated: true,
            ..ON
        };
        for (switches, why) in [(off, "is off"), (elevated, "as administrator")] {
            let ran = s.on_copy(clip("a"), switches, &no_programs, &Instant::now);
            assert_eq!(text(&ran), "a");
            let error = told(ran).unwrap();
            assert!(error.contains(why), "{error}");
        }
    }

    #[test]
    fn a_program_failure_says_what_the_runner_said() {
        let (_dir, mut s) = folder(&[("a.rhai", "// use: copy\nrun(\"x\", clip.text);")]);
        let fails = |_: &str, _: &str| Err("the program failed with exit code 3".to_owned());
        let ran = s.on_copy(clip("a"), ON, &fails, &Instant::now);
        assert!(told(ran).unwrap().contains("exit code 3"));
    }

    #[test]
    fn engine_is_gone_after_two_minutes() {
        let (_dir, mut s) = folder(&[("a.rhai", "// use: copy\n")]);
        assert_eq!(s.expiry(), None);
        let start = Instant::now();
        s.on_copy(clip("a"), ON, &no_programs, &|| start);
        let at = s.expiry().unwrap();
        s.expire(at - Duration::from_secs(1));
        assert!(s.loaded.is_some());
        s.expire(at);
        assert!(s.loaded.is_none() && s.expiry().is_none());
    }

    #[test]
    fn a_new_edited_or_removed_script_counts_at_the_next_copy() {
        let (dir, mut s) = folder(&[("a.rhai", "// use: copy\nclip.text += \"1\";")]);
        let file = |name: &str| dir.path().join("scripts").join(name);
        assert_eq!(text(&copy(&mut s, "")), "1");
        fs::write(file("a.rhai"), "// use: copy\nclip.text += \"22\";").unwrap();
        assert_eq!(text(&copy(&mut s, "")), "22");
        fs::write(file("b.rhai"), "// use: copy\nskip();").unwrap();
        assert_eq!(copy(&mut s, "").outcome, Outcome::Skip);
        fs::remove_file(file("b.rhai")).unwrap();
        assert_eq!(text(&copy(&mut s, "")), "22");
    }

    #[test]
    fn a_script_without_a_use_is_said_once_and_undoes_nothing() {
        let (dir, mut s) = folder(&[
            ("a.rhai", "// use: copy\nclip.text = \"changed\";"),
            ("typo.rhai", "// use: cpoy\nskip();"),
            (".hidden.rhai", "skip();"),
        ]);
        let utf16: Vec<u8> = std::iter::once(0xfeff)
            .chain("// use: copy\nskip();".encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        fs::write(dir.path().join("scripts/wide.rhai"), utf16).unwrap();
        fs::create_dir(dir.path().join("scripts/folder.rhai")).unwrap();
        let first = copy(&mut s, "a");
        assert_eq!(text(&first), "changed");
        let error = told(first).unwrap();
        assert!(error.contains("“typo” did not run"), "{error}");
        assert!(!error.contains("unchanged"), "{error}");
        assert!(error.contains("“wide” did not run"), "{error}");
        assert!(
            !error.contains("hidden") && !error.contains("folder"),
            "{error}"
        );
        // The log keeps every line, so each sentence is given once.
        let pasted = s.on_paste(clip("a"), ON, &no_programs, &Instant::now);
        assert_eq!((text(&pasted), pasted.error.as_ref()), ("a", None));
        let second = copy(&mut s, "a");
        assert_eq!((text(&second), second.error.as_ref()), ("changed", None));
        fs::write(dir.path().join("scripts/typo.rhai"), "// use: cpy\n").unwrap();
        assert!(told(copy(&mut s, "a")).unwrap().contains("“typo”"));
    }

    #[cfg(unix)]
    #[test]
    fn links_and_other_things_that_are_no_files() {
        let (dir, mut s) = folder(&[]);
        let target = dir.path().join("elsewhere");
        fs::write(&target, "// use: copy\nclip.text = \"linked\";").unwrap();
        let link = |to: &Path, name: &str| {
            std::os::unix::fs::symlink(to, dir.path().join("scripts").join(name)).unwrap();
        };
        link(&target, "good.rhai");
        assert_eq!(text(&copy(&mut s, "a")), "linked");
        link(&dir.path().join("gone"), "dead.rhai");
        let _socket =
            std::os::unix::net::UnixListener::bind(dir.path().join("scripts/socket.rhai")).unwrap();
        let error = told(copy(&mut s, "a")).unwrap();
        assert!(error.contains("“dead” did not run"), "{error}");
        assert!(error.contains("“socket” did not run"), "{error}");
    }

    #[test]
    fn every_failure_of_a_copy_is_said() {
        let (_dir, mut s) = folder(&[
            ("1.rhai", "// use: copy\nnothing();"),
            ("2.rhai", "// use: copy\nlet = ;"),
            ("3.rhai", "// use: copy\n1 / 0;"),
        ]);
        let error = told(copy(&mut s, "a")).unwrap();
        for name in ["“1”", "“2”", "“3”"] {
            assert!(error.contains(name), "{error}");
        }
        assert_eq!(error.matches("The clip was left unchanged.").count(), 1);
    }

    #[test]
    fn a_mistake_in_a_script_is_quoted_only_in_the_list() {
        let (_dir, mut s) = folder(&[(
            "a.rhai",
            "// use: copy\nlet x = #{ hunter2: 1, hunter2: 2 };",
        )]);
        let error = told(copy(&mut s, "a")).unwrap();
        assert!(error.contains("It has a mistake at line 2."), "{error}");
        assert!(!error.contains("hunter2"), "{error}");
        let listed = s.list(Instant::now(), &[]).unwrap();
        assert!(problem(&listed[0]).contains("hunter2"));
    }

    #[test]
    fn after_the_time_is_up_scripts_still_run_without_programs() {
        let (_dir, mut s) = folder(&[
            (
                "1.rhai",
                "// use: copy\nrun(\"x\", \"\");\ntry { run(\"x\", \"\"); } catch { }",
            ),
            ("2.rhai", "// use: copy\n"),
            ("3.rhai", "// use: copy\nskip();"),
        ]);
        let now = std::cell::Cell::new(Instant::now());
        let asked = std::cell::Cell::new(0);
        let slow = |_: &str, _: &str| {
            asked.set(asked.get() + 1);
            now.set(now.get() + TOTAL_TIME);
            Ok(String::new())
        };
        let ran = s.on_copy(clip("a"), ON, &slow, &|| now.get());
        assert_eq!(ran.outcome, Outcome::Skip);
        assert_eq!(asked.get(), 1);
        let error = told(ran).unwrap();
        assert_eq!(error.matches("10 seconds").count(), 1, "{error}");
    }

    #[test]
    fn a_failure_inside_a_function_says_why() {
        let (_dir, mut s) = folder(&[(
            "a.rhai",
            "// use: copy\nfn inner() { run(\"x\", \"\") }\nfn twice() { inner() }\ntwice();",
        )]);
        let fails = |_: &str, _: &str| Err("the program failed with exit code 3".to_owned());
        let error = told(s.on_copy(clip("a"), ON, &fails, &Instant::now)).unwrap();
        assert!(error.contains("exit code 3"), "{error}");
        let off = Switches {
            outside_programs: false,
            ..ON
        };
        let error = told(s.on_copy(clip("a"), off, &fails, &Instant::now)).unwrap();
        assert!(error.contains("is off"), "{error}");
    }

    /// Core gives only a message. A text that core words differently fails here.
    #[test]
    fn each_text_of_core_and_of_the_engine_is_known() {
        let grow = "let w = \"w\"; for i in 0..11 { w += w; }";
        for (body, why) in [
            (
                "matches(clip.text + clip.text, \"a\");".to_owned(),
                "text is too long for a pattern search",
            ),
            (
                format!("matches(\"a\", \"{}\");", "a".repeat(1001)),
                "pattern is too long",
            ),
            (
                format!("replace(\"a\", \"{}\", \"\");", "(a)".repeat(17)),
                "pattern has too many groups",
            ),
            (
                format!("{grow} replace(\"a\", \"a\", w);"),
                "replacement is too long",
            ),
            (
                "let w = \"w\"; for i in 0..10 { w += w; } replace(clip.text, \"\", w);".to_owned(),
                "result is too long",
            ),
            (
                "run(\"long\", \"\");".to_owned(),
                "the program's answer is too long",
            ),
            (
                "loop { run(\"slow\", \"\"); }".to_owned(),
                "its programs took too long",
            ),
            (
                "matches(\"a\", \"(\");".to_owned(),
                "a pattern is not valid",
            ),
            ("let a = []; a[5];".to_owned(), "past the end of a list"),
            ("let t = \"a\"; t[5];".to_owned(), "past the end of a text"),
        ] {
            let (_dir, mut s) = folder(&[("a.rhai", &format!("// use: copy\n{body}"))]);
            let runner = |name: &str, _: &str| {
                if name == "slow" {
                    thread::sleep(Duration::from_secs(5));
                    Ok(String::new())
                } else {
                    Ok("a".repeat(4 * 1024 * 1024 + 1))
                }
            };
            let input = "a".repeat(40 * 1024);
            let error = told(s.on_copy(clip(&input), ON, &runner, &Instant::now)).expect(why);
            assert!(error.contains(why), "{why}: {error}");
        }
        let (_dir, mut s) = folder(&[("a.rhai", "// use: copy\n")]);
        let error = told(copy(&mut s, &"a".repeat(4 * 1024 * 1024 + 1))).unwrap();
        assert!(error.contains("clip is too large for scripts"), "{error}");
    }

    #[test]
    fn a_folder_that_cannot_be_read_says_what_happens_to_the_clip() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("scripts"), "").unwrap();
        let mut s = Scripts::new(dir.path());
        let error = told(copy(&mut s, "a")).unwrap();
        assert!(error.contains("The clip was left unchanged."), "{error}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_that_could_not_be_read_is_tried_again_and_named_once() {
        let (dir, mut s) = folder(&[]);
        let file = dir.path().join("scripts/skip.rhai");
        // Opens, but cannot be read, and root cannot either.
        std::os::unix::fs::symlink("/proc/self/mem", &file).unwrap();
        assert!(
            told(copy(&mut s, "a"))
                .unwrap()
                .contains("could not be read")
        );
        assert_eq!(copy(&mut s, "a").error, None);
        fs::remove_file(&file).unwrap();
        fs::write(&file, "// use: copy\nskip();").unwrap();
        // As when another program lets go of a file: no size or time differs.
        s.loaded.as_mut().unwrap().seen = look(&s.folder).unwrap();
        assert_eq!(copy(&mut s, "a").outcome, Outcome::Skip);
    }

    #[test]
    fn a_name_that_ends_in_txt_is_listed_and_named() {
        let (_dir, mut s) = folder(&[
            ("a.rhai", "// use: copy\nclip.text = \"changed\";"),
            ("skip.RHAI.txt", "// use: copy\nskip();"),
            ("notes.txt", ""),
        ]);
        let ran = copy(&mut s, "a");
        assert_eq!(text(&ran), "changed");
        assert!(told(ran).unwrap().contains("ends in .rhai, not .rhai.txt"));
        let listed = s.list(Instant::now(), &[]).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!((listed[1].used, listed[1].problem.is_some()), (None, true));
    }

    #[test]
    fn an_edit_of_the_same_length_counts_by_its_time() {
        let (dir, mut s) = folder(&[("a.rhai", "// use: copy\nclip.text += \"1\";")]);
        let file = dir.path().join("scripts/a.rhai");
        assert_eq!(text(&copy(&mut s, "")), "1");
        let before = fs::metadata(&file).unwrap().modified().unwrap();
        fs::write(&file, "// use: copy\nclip.text += \"2\";").unwrap();
        let edited = fs::File::options().write(true).open(&file).unwrap();
        edited
            .set_modified(before + Duration::from_secs(1))
            .unwrap();
        assert_eq!(text(&copy(&mut s, "")), "2");
    }

    #[test]
    fn a_value_thrown_inside_a_function_is_not_quoted() {
        let (_dir, mut s) = folder(&[(
            "a.rhai",
            "// use: copy\nfn inner(t) { throw t; }\nfn outer(t) { inner(t) }\nouter(clip.text);",
        )]);
        let error = told(copy(&mut s, "hunter2")).unwrap();
        assert!(!error.contains("hunter2"), "{error}");
    }

    #[test]
    fn the_answer_says_whether_a_script_failed() {
        let stray = ("z.rhai", "no use");
        for (body, failed) in [("clip.text += \"b\";", false), ("nothing();", true)] {
            let script = format!("// use: copy\n{body}");
            let (_dir, mut s) = folder(&[("a.rhai", &script), stray]);
            assert_eq!(copy(&mut s, "a").failed, failed, "{body}");
        }
        let (_dir, mut s) = folder(&[
            ("a.rhai", "// use: copy\nnothing();"),
            ("b.rhai", "// use: copy\nskip();"),
        ]);
        assert!(copy(&mut s, "a").failed);
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("scripts"), "").unwrap();
        assert!(copy(&mut Scripts::new(dir.path()), "a").failed);
    }

    #[test]
    fn examples_in_the_docs_run() {
        let docs = include_str!("scripts-doc.md").replace("\r\n", "\n");
        let (_, examples) = docs.split_once("\n## Examples\n").unwrap();
        let examples: Vec<&str> = examples
            .split("```rust\n")
            .skip(1)
            .map(|rest| rest.split_once("```").unwrap().0)
            .collect();
        let uses: Vec<Use> = examples.iter().map(|e| use_of(e).unwrap()).collect();
        for used in [Use::Copy, Use::Paste, Use::Demand] {
            assert!(uses.contains(&used), "{used:?}");
        }
        let sorts = |name: &str, input: &str| {
            assert_eq!(name, "sort");
            let mut lines: Vec<&str> = input.lines().collect();
            lines.sort_unstable();
            Ok(lines.join("\n"))
        };
        let mut results = Vec::new();
        for (example, used) in examples.iter().zip(uses) {
            let (_dir, mut s) = folder(&[("e.rhai", example)]);
            let input = match used {
                Use::Copy => "https://example.org/a?utm_source=y&b=1#c",
                Use::Paste => "done  \n\n",
                Use::Demand => "b\na",
            };
            let ran = match used {
                Use::Copy => s.on_copy(clip(input), ON, &sorts, &Instant::now),
                Use::Paste => s.on_paste(clip(input), ON, &sorts, &Instant::now),
                Use::Demand => s.on_demand("e", clip(input), ON, &sorts, &Instant::now),
            };
            assert_eq!(ran.error, None, "{example}");
            results.push(text(&ran).to_owned());
            // An image has no text, and no example may fail on it.
            let image = ScriptClip {
                text: None,
                ..clip("")
            };
            let ran = match used {
                Use::Copy => s.on_copy(image, ON, &sorts, &Instant::now),
                Use::Paste => s.on_paste(image, ON, &sorts, &Instant::now),
                Use::Demand => s.on_demand("e", image, ON, &sorts, &Instant::now),
            };
            assert_eq!(ran.error, None, "{example}");
            // Nor on a long one.
            let long = clip(&"a".repeat(70 * 1024));
            let ran = match used {
                Use::Copy => s.on_copy(long, ON, &sorts, &Instant::now),
                Use::Paste => s.on_paste(long, ON, &sorts, &Instant::now),
                Use::Demand => s.on_demand("e", long, ON, &sorts, &Instant::now),
            };
            assert_eq!(ran.error, None, "{example}");
        }
        for (link, want) in [
            ("https://x/a?utm_source=x", "https://x/a"),
            ("https://x/a?b=1&utm_source_platform=x", "https://x/a?b=1"),
            ("https://x/a?utm_a=1&utm_b=2#c", "https://x/a#c"),
        ] {
            let (_dir, mut s) = folder(&[("e.rhai", examples[1])]);
            assert_eq!(text(&copy(&mut s, link)), want);
        }
        for app in [
            "KeePassXC.exe",
            "1Password.exe",
            "org.keepassxc.keepassxc",
            "com.1password.1password",
        ] {
            let (_dir, mut s) = folder(&[("e.rhai", examples[0])]);
            let input = ScriptClip {
                app: Some(app.to_owned()),
                ..clip("a")
            };
            let ran = s.on_copy(input, ON, &no_programs, &Instant::now);
            assert_eq!(ran.outcome, Outcome::Skip, "{app}");
        }
        assert_eq!(
            results,
            [
                "https://example.org/a?utm_source=y&b=1#c",
                "https://example.org/a?b=1#c",
                "done",
                "a\nb",
            ]
        );
    }

    #[test]
    fn a_script_that_is_off_is_neither_run_nor_offered() {
        let (dir, mut s) = folder(&[
            ("a.rhai", "// use: copy\nclip.text = \"changed\";"),
            ("broken.rhai", "clip.text = ;"),
            ("d.rhai", "// use: demand\nclip.text = \"changed\";"),
        ]);
        let off = ["a".to_string(), "broken".into(), "d".into()];
        let switches = Switches { off: &off, ..ON };

        let listed = s.list(Instant::now(), &off).unwrap();
        assert!(listed.iter().all(|l| !l.on));
        let copied = s.on_copy(clip("kept"), switches, &no_programs, &Instant::now);
        assert_eq!((text(&copied), copied.error.as_ref()), ("kept", None));
        let asked = s.on_demand("d", clip("kept"), switches, &no_programs, &Instant::now);
        assert_eq!(asked.error, Some(Report(vec![Said::NoneToRun])));

        // A new name is a new script, and that is on.
        let at = dir.path().join("scripts");
        fs::rename(at.join("a.rhai"), at.join("b.rhai")).unwrap();
        let copied = s.on_copy(clip("kept"), switches, &no_programs, &Instant::now);
        assert_eq!(text(&copied), "changed");
    }

    #[test]
    fn every_reason_has_a_sentence_in_both_languages() {
        let line = Some(3);
        let faults = [
            Fault::Rename,
            Fault::Unreadable("denied".into()),
            Fault::TooMany,
            Fault::TooLarge,
            Fault::NotUtf8,
            Fault::NoUse,
            Fault::Mistake {
                line: None,
                engine: None,
            },
            Fault::Mistake { line, engine: None },
            Fault::Mistake {
                line,
                engine: Some("Expecting ';'".into()),
            },
        ];
        let whys = [
            Why::Elevated,
            Why::ProgramsOff,
            Why::OutOfTime,
            Why::Operations,
            Why::Milliseconds("250".into()),
            Why::OperationLimit("1000".into()),
            Why::ClipTooLarge,
            Why::TextTooLong,
            Why::PatternTooLong,
            Why::TooManyGroups,
            Why::ReplacementTooLong,
            Why::ResultTooLong,
            Why::AnswerTooLong,
            Why::BadPattern,
            Why::ProgramsSlow,
            Why::NoFunction,
            Why::NoVariable,
            Why::WrongType,
            Why::DivisionByZero,
            Why::PastList,
            Why::PastText,
            Why::Unknown,
        ];
        let name = || String::from("a");
        let failed = |line| Said::Failed {
            name: name(),
            line,
            why: Why::Unknown,
        };
        let said = [
            Said::Off,
            Said::NoneToRun,
            Said::Folder("denied".into()),
            Said::DidNotRun {
                name: name(),
                fault: Fault::NoUse,
            },
            Said::Late(name()),
            failed(None),
            failed(line),
            Said::Left,
        ];
        // A new reason does not compile here until it has been put in a list above.
        for fault in &faults {
            match fault {
                Fault::Rename
                | Fault::Unreadable(_)
                | Fault::TooMany
                | Fault::TooLarge
                | Fault::NotUtf8
                | Fault::NoUse
                | Fault::Mistake { .. } => {}
            }
        }
        for why in &whys {
            match why {
                Why::Program(_)
                | Why::Elevated
                | Why::ProgramsOff
                | Why::OutOfTime
                | Why::Operations
                | Why::Milliseconds(_)
                | Why::OperationLimit(_)
                | Why::ClipTooLarge
                | Why::TextTooLong
                | Why::PatternTooLong
                | Why::TooManyGroups
                | Why::ReplacementTooLong
                | Why::ResultTooLong
                | Why::AnswerTooLong
                | Why::BadPattern
                | Why::ProgramsSlow
                | Why::NoFunction
                | Why::NoVariable
                | Why::WrongType
                | Why::DivisionByZero
                | Why::PastList
                | Why::PastText
                | Why::Unknown => {}
            }
        }
        for said in &said {
            match said {
                Said::Off
                | Said::NoneToRun
                | Said::Folder(_)
                | Said::DidNotRun { .. }
                | Said::Late(_)
                | Said::Failed { .. }
                | Said::Left => {}
            }
        }
        let german = Lang::new("de", &[]);
        let in_both = |say: &dyn Fn(&Lang) -> String| {
            let (english, german) = (say(&en()), say(&german));
            for sentence in [&english, &german] {
                assert!(!sentence.contains(['{', '}']), "{sentence}");
                assert!(!sentence.contains("scripts."), "{sentence}");
            }
            // A German key that is missing gives the English sentence.
            assert_ne!(english, german);
        };
        for fault in &faults {
            in_both(&|lang| fault.sentence(lang));
        }
        for why in &whys {
            in_both(&|lang| why.sentence(lang));
        }
        for said in &said {
            in_both(&|lang| said.sentence(lang));
        }
        // What the engine says is quoted as it is.
        let quoted = faults[8].sentence(&german);
        assert!(quoted.contains("Expecting ';'"), "{quoted}");
    }
}

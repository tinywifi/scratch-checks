use crate::help;
use hoardling_core::ClipId;
use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub const VERSION: &str = concat!("hoardling ", env!("CARGO_PKG_VERSION"));

const HELP: &str = "\
Hoardling keeps a history of what you copy.

Usage: hoardling [command]

Without a command it starts, or shows the window if it is already running.

  show            Show the window
  hide            Hide the window
  pause           Stop recording what you copy
  resume          Record what you copy again
  copy <n>        Put clip n on the clipboard, 1 being the top of the list
  paste <n>       Paste clip n into the app in front
  add [text]      Add text as a clip, read from standard input if not given
  search <words>  List the clips that match
  list            List the newest clips with their ids
  print <id>      Print a clip, or write an image to a file or a pipe
  compact         Give the space of deleted clips back to the disk
  export <file>   Write the clips to a file, or one clip with --id <id>
  import <file>   Add the clips from a file
  backup <file>   Write a copy of the whole history
  quit            Close Hoardling

  --hidden        Start without showing the window
  --help          Show this help
  --version       Show the version
";

const HELP_ON_SECRETS: &str = "
Other programs can see the words of a command, so give a secret to add as input.
";

const NAMES: [&str; 15] = [
    "show", "hide", "pause", "resume", "copy", "paste", "add", "search", "list", "print",
    "compact", "export", "import", "backup", "quit",
];

const FOR_UPDATE: &str = "quit-for-update";

/// The longest text that `add` takes.
pub(crate) const MAX_TEXT: usize = 64 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub enum Command {
    /// A start without a command. A copy that is already running shows its
    /// window, unless the start was a hidden one at login.
    Start {
        hidden: bool,
    },
    /// The visible start of a copy that Hoardling restarted as administrator,
    /// with the data folder and the process id of the old one. A running copy
    /// does not take it.
    Elevated(PathBuf, u32),
    Show,
    Hide,
    Pause,
    Resume,
    /// Clips are numbered from 1 at the top of the list.
    Copy(u32),
    Paste(u32),
    Add(String),
    Search(String),
    List,
    Print(ClipId),
    Compact,
    /// One clip to a file.
    ExportClip(ClipId, PathBuf),
    Export(PathBuf),
    Import(PathBuf),
    Backup(PathBuf),
    Quit,
    /// From an installer, which puts another version in the place of this one or removes it. Not in the
    /// help. The history is not cleared for it.
    QuitForUpdate,
    Help,
    Version,
}

impl Command {
    /// The reverse of `name` and `argument`.
    pub(crate) fn from_parts(name: &str, argument: String) -> Result<Command, String> {
        Ok(match name {
            "start" => Command::Start {
                hidden: argument == "hidden",
            },
            "show" => Command::Show,
            "hide" => Command::Hide,
            "pause" => Command::Pause,
            "resume" => Command::Resume,
            "copy" => Command::Copy(clip_number(name, &argument)?),
            "paste" => Command::Paste(clip_number(name, &argument)?),
            "add" if argument.is_empty() => return Err("there is no text to add".into()),
            "add" => Command::Add(argument),
            "search" if argument.trim().is_empty() => {
                return Err("search needs the words to look for".into());
            }
            "search" => Command::Search(argument),
            "list" => Command::List,
            "print" => Command::Print(clip_id(name, &argument)?),
            "compact" => Command::Compact,
            "export-id" => {
                let (id, path) = argument.split_once(' ').unwrap_or_default();
                Command::ExportClip(clip_id("export --id", id)?, file("export", path.into())?)
            }
            "export" => Command::Export(file(name, argument)?),
            "import" => Command::Import(file(name, argument)?),
            "backup" => Command::Backup(file(name, argument)?),
            "quit" => Command::Quit,
            FOR_UPDATE => Command::QuitForUpdate,
            _ => return Err("the Hoardling that is running does not know this command".into()),
        })
    }

    pub(crate) fn name(&self) -> &'static str {
        match self {
            Command::Start { .. } => "start",
            Command::Elevated(..) => "--elevated",
            Command::Show => "show",
            Command::Hide => "hide",
            Command::Pause => "pause",
            Command::Resume => "resume",
            Command::Copy(_) => "copy",
            Command::Paste(_) => "paste",
            Command::Add(_) => "add",
            Command::Search(_) => "search",
            Command::List => "list",
            Command::Print(_) => "print",
            Command::Compact => "compact",
            Command::ExportClip(..) => "export-id",
            Command::Export(_) => "export",
            Command::Import(_) => "import",
            Command::Backup(_) => "backup",
            Command::Quit => "quit",
            Command::QuitForUpdate => FOR_UPDATE,
            Command::Help => "--help",
            Command::Version => "--version",
        }
    }

    /// Whether the Hoardling that gets it ends.
    pub fn quits(&self) -> bool {
        matches!(self, Command::Quit | Command::QuitForUpdate)
    }

    /// None if a file name is not valid text.
    pub(crate) fn argument(&self) -> Option<Cow<'_, str>> {
        Some(match self {
            Command::Start { hidden: true } => "hidden".into(),
            Command::Copy(n) | Command::Paste(n) => n.to_string().into(),
            Command::Add(text) | Command::Search(text) => text.into(),
            Command::Print(id) => id.0.to_string().into(),
            Command::ExportClip(id, path) => format!("{} {}", id.0, path.to_str()?).into(),
            Command::Export(path) | Command::Import(path) | Command::Backup(path) => {
                path.to_str()?.into()
            }
            _ => "".into(),
        })
    }
}

fn clip_number(name: &str, text: &str) -> Result<u32, String> {
    text.parse()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("{name} needs the number of a clip, starting at 1"))
}

fn clip_id(name: &str, text: &str) -> Result<ClipId, String> {
    text.parse()
        .ok()
        .filter(|&id| id > 0)
        .map(ClipId)
        .ok_or_else(|| format!("{name} needs the id of a clip, as hoardling list shows it"))
}

fn file(name: &str, path: String) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("{name} needs the full path of a file"))
    }
}

fn export_clip(words: &[String]) -> Result<Command, String> {
    let (id, path) = match words {
        [option, id, path] | [path, option, id] if option == "--id" => (id, path),
        _ => return Err("export --id needs the id of a clip and a file".into()),
    };
    // A space in it would become a part of the path.
    clip_id("export --id", id)?;
    let path = full_path("export", path)?;
    Command::from_parts("export-id", format!("{id} {path}"))
}

impl fmt::Debug for Command {
    // Clips and searches are private, so only their length is shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())?;
        match self {
            Command::Add(text) | Command::Search(text) => write!(f, " ({} bytes)", text.len()),
            _ => match self.argument() {
                Some(argument) if argument.is_empty() => Ok(()),
                Some(argument) => write!(f, " {argument}"),
                None => f.write_str(" (file name is not valid text)"),
            },
        }
    }
}

/// Takes the arguments after the program name. `add` without text reads it
/// from standard input.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let args: Vec<OsString> = args.into_iter().collect();
    if let Some(name) = args.first().and_then(|name| name.to_str())
        && is_later(name)
    {
        return Err(unknown(name));
    }
    parse_with(args, &mut io::stdin().lock())
}

fn is_later(name: &str) -> bool {
    help::is_later(&format!("cli-{name}"))
}

/// What `--help` prints.
pub fn help() -> String {
    let is_offered = |line: &&str| !line.split_whitespace().next().is_some_and(is_later);
    let mut help: String = HELP.split_inclusive('\n').filter(is_offered).collect();
    if !is_later("add") {
        help += HELP_ON_SECRETS;
    }
    help
}

/// Lets a program without a console of its own print to the one it was started
/// from. Output that goes to a file or a pipe is left alone.
///
/// Call it after `parse` and only to print something and end: closing that
/// console would end Hoardling too.
#[cfg(windows)]
pub fn attach_console() {
    use std::fs::File;
    use std::os::windows::io::IntoRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };

    // SAFETY: only asks about handles, and a wrong one has no type.
    let given = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|stream| unsafe {
        let handle = GetStdHandle(stream).ok();
        let usable = handle.filter(|&handle| GetFileType(handle) != FILE_TYPE_UNKNOWN);
        (stream, usable)
    });
    if given.iter().all(|(_, handle)| handle.is_some()) {
        return;
    }
    // SAFETY: takes no pointers. It fails if there is no console to print to.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err() {
        return;
    }
    for (stream, handle) in given {
        let screen = || File::options().read(true).write(true).open("CONOUT$").ok();
        // Attaching may have replaced a handle that was given to us.
        if let Some(handle) = handle.or_else(|| Some(HANDLE(screen()?.into_raw_handle()))) {
            // SAFETY: the handle stays open until the process ends.
            let _ = unsafe { SetStdHandle(stream, handle) };
        }
    }
}

fn parse_with(
    args: impl IntoIterator<Item = OsString>,
    input: &mut impl Read,
) -> Result<Command, String> {
    let args = args
        .into_iter()
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "the arguments are not valid text")?;
    let Some((name, rest)) = args.split_first() else {
        return Ok(Command::Start { hidden: false });
    };
    match name.as_str() {
        "--hidden" => return Ok(Command::Start { hidden: true }),
        "--help" | "-h" | "help" => return Ok(Command::Help),
        "--version" | "-V" => return Ok(Command::Version),
        "--elevated" => return elevated(rest),
        FOR_UPDATE => {}
        name if !NAMES.contains(&name) => return Err(unknown(name)),
        _ => {}
    }
    if let [only] = rest
        && (only == "--help" || only == "-h")
    {
        return Ok(Command::Help);
    }
    let argument = match (name.as_str(), rest) {
        ("add", []) => read_text(input)?,
        ("add" | "search", words) => words.join(" "),
        ("export", words) if words.iter().any(|word| word == "--id") => return export_clip(words),
        ("export" | "import" | "backup", []) => return Err(format!("{name} needs a file")),
        ("export" | "import" | "backup", [path]) => full_path(name, path)?,
        ("copy" | "paste" | "print", [number]) => number.clone(),
        (_, []) => String::new(),
        _ => return Err(format!("there are too many words after {name}")),
    };
    Command::from_parts(name, argument)
}

// A restart as administrator begins in another working folder, so only the
// full path names the same data.
fn elevated(rest: &[String]) -> Result<Command, String> {
    if let [folder, starter] = rest
        && Path::new(folder).is_absolute()
        && let Ok(starter @ 1..) = starter.parse()
    {
        return Ok(Command::Elevated(folder.into(), starter));
    }
    Err(
        "--elevated needs the full path of the data folder and the number of the process \
         that started it"
            .into(),
    )
}

fn read_text(input: &mut impl Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    input
        .take(MAX_TEXT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read standard input: {e}"))?;
    if bytes.len() > MAX_TEXT {
        return Err("the text is longer than 64 MB".into());
    }
    String::from_utf8(bytes).map_err(|_| "standard input is not UTF-8 text".into())
}

// The running copy has another working folder, so it needs the full path.
fn full_path(name: &str, path: &str) -> Result<String, String> {
    std::path::absolute(path)
        .map_err(|e| format!("{name} cannot use the file \"{path}\": {e}"))?
        .into_os_string()
        .into_string()
        .map_err(|_| format!("{name} cannot use a folder whose name is not valid text"))
}

fn unknown(typed: &str) -> String {
    let word = typed.trim_start_matches('-').to_lowercase();
    let mut names = NAMES.to_vec();
    names.retain(|name| !is_later(name));
    names.sort_by_key(|name| (!name.starts_with(&word), distance(&word, name)));
    format!(
        "unknown command \"{typed}\", the closest is \"{}\" (see hoardling --help)",
        names[0]
    )
}

/// How many letters have to be added, removed or replaced.
fn distance(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.chars().enumerate() {
            let replaced = diagonal + usize::from(x != y);
            diagonal = row[j + 1];
            row[j + 1] = replaced.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Untouched;

    impl Read for Untouched {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("standard input was read");
        }
    }

    fn parsed(args: &[&str]) -> Result<Command, String> {
        parse_with(args.iter().map(OsString::from), &mut Untouched)
    }

    fn here(name: &str) -> PathBuf {
        std::env::current_dir().unwrap().join(name)
    }

    #[test]
    fn every_command_parses() {
        let cases: [(&[&str], Command); 18] = [
            (&["list"], Command::List),
            (&["print", "42"], Command::Print(ClipId(42))),
            (&["compact"], Command::Compact),
            (
                &["export", "--id", "7", "a.png"],
                Command::ExportClip(ClipId(7), here("a.png")),
            ),
            (
                &["export", "a.png", "--id", "7"],
                Command::ExportClip(ClipId(7), here("a.png")),
            ),
            (&["show"], Command::Show),
            (&["hide"], Command::Hide),
            (&["pause"], Command::Pause),
            (&["resume"], Command::Resume),
            (&["copy", "3"], Command::Copy(3)),
            (&["paste", "1"], Command::Paste(1)),
            (&["add", "two", "words"], Command::Add("two words".into())),
            (&["search", "red", "car"], Command::Search("red car".into())),
            (&["export", "a.zip"], Command::Export(here("a.zip"))),
            (&["import", "b c.db"], Command::Import(here("b c.db"))),
            (&["backup", "d.db"], Command::Backup(here("d.db"))),
            (&["quit"], Command::Quit),
            (&["quit-for-update"], Command::QuitForUpdate),
        ];
        for (args, want) in cases {
            assert_eq!(parsed(args), Ok(want), "{args:?}");
        }
    }

    #[test]
    fn no_command_starts_the_app() {
        assert_eq!(parsed(&[]), Ok(Command::Start { hidden: false }));
        // What the login entries on both systems pass.
        assert_eq!(parsed(&["--hidden"]), Ok(Command::Start { hidden: true }));
    }

    #[test]
    fn a_restart_names_the_data_folder_and_the_starter() {
        let folder = here("data");
        let restarted = parsed(&["--elevated", folder.to_str().unwrap(), "4312"]);
        assert_eq!(restarted, Ok(Command::Elevated(folder, 4312)));
        assert!(!HELP.contains("--elevated"));
    }

    #[test]
    fn a_restart_with_a_part_missing_or_wrong_is_refused() {
        let data = here("data");
        let data = data.to_str().unwrap();
        for args in [
            &["--elevated"][..],
            &["--elevated", data],
            &["--elevated", "", "4312"],
            &["--elevated", "relative", "4312"],
            &["--elevated", "4312"],
            &["--elevated", data, ""],
            &["--elevated", data, "0"],
            &["--elevated", data, "-4"],
            &["--elevated", data, "quit"],
            &["--elevated", data, "99999999999"],
            &["--elevated", data, "4312", "quit"],
        ] {
            let message = parsed(args).unwrap_err();
            assert!(message.contains("folder"), "{args:?}: {message}");
        }
    }

    // A running copy builds every command it is sent with `from_parts`.
    #[test]
    fn a_running_copy_takes_no_restart() {
        let command = Command::Elevated(here("data"), 4312);
        let argument = command.argument().unwrap().into_owned();
        assert!(Command::from_parts(command.name(), argument).is_err());
        let folder = here("data").to_str().unwrap().to_owned();
        for name in ["--elevated", "elevated"] {
            assert!(Command::from_parts(name, folder.clone()).is_err());
        }
    }

    #[test]
    fn help_and_version_are_recognised() {
        for args in [
            &["--help"][..],
            &["-h"],
            &["help"],
            &["export", "--help"],
            &["show", "-h"],
        ] {
            assert_eq!(parsed(args), Ok(Command::Help), "{args:?}");
        }
        assert_eq!(parsed(&["--version"]), Ok(Command::Version));
        assert!(VERSION.ends_with(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn help_has_one_line_for_every_command() {
        for name in NAMES.into_iter().chain(["--hidden", "--help", "--version"]) {
            let lines = HELP
                .lines()
                .filter(|line| line.split_whitespace().next() == Some(name))
                .count();
            assert_eq!(lines, 1, "{name}");
        }
        assert!(HELP.lines().all(|line| line.len() <= 80));
    }

    #[test]
    fn a_command_of_a_later_version_is_neither_taken_nor_in_the_help() {
        let help = help();
        for name in NAMES {
            let listed = help.contains(&format!("\n  {name} "));
            assert_eq!(listed, !is_later(name), "{name}");
            let taken = parse([name.into()]);
            assert_eq!(taken.is_err_and(|why| why.contains("unknown")), !listed);
        }
        assert!(
            ["show", "hide", "quit"]
                .into_iter()
                .all(|name| !is_later(name))
        );
        assert!(help.contains("--version"));
    }

    #[test]
    fn unknown_commands_name_the_closest() {
        for (typed, want) in [
            ("shwo", "show"),
            ("hid", "hide"),
            ("qiut", "quit"),
            ("SHOW", "show"),
            ("--quit", "quit"),
        ] {
            let message = parsed(&[typed, "extra"]).unwrap_err();
            assert!(message.contains(&format!("\"{typed}\"")), "{message}");
            assert!(message.contains(&format!("\"{want}\"")), "{message}");
        }
    }

    #[test]
    fn wrong_arguments_are_refused() {
        for args in [
            &["copy"][..],
            &["copy", "0"],
            &["copy", "-1"],
            &["copy", "two"],
            &["copy", "99999999999"],
            &["paste", "1", "2"],
            &["search"],
            &["search", " "],
            &["add", ""],
            &["export"],
            &["export", ""],
            &["import", "one", "two"],
            &["show", "now"],
            &["list", "3"],
            &["compact", "now"],
            &["print"],
            &["print", "0"],
            &["print", "-2"],
            &["print", "two"],
            &["print", "1", "2"],
            &["export", "--id"],
            &["export", "--id", "3"],
            &["export", "--id", "x", "a"],
            &["export", "--id", "5 /x", "a"],
            &["export", "--id", "3", ""],
            &["export", "a", "--id"],
        ] {
            let message = parsed(args).unwrap_err();
            assert!(message.contains(args[0]), "{args:?}: {message}");
        }
    }

    #[test]
    fn add_reads_standard_input_when_no_text_is_given() {
        let add = |input: &[u8]| parse_with(["add".into()], &mut &*input);
        assert_eq!(
            add("caf\u{e9}\nline\n".as_bytes()),
            Ok(Command::Add("caf\u{e9}\nline\n".into()))
        );
        assert!(add(b"").is_err());
        assert!(add(b"\xff\xfe").unwrap_err().contains("UTF-8"));
    }

    #[test]
    fn endless_standard_input_is_refused() {
        let message = parse_with(["add".into()], &mut io::repeat(b'a')).unwrap_err();
        assert!(message.contains("64 MB"), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn arguments_that_are_not_text_are_refused() {
        use std::os::unix::ffi::OsStringExt;
        let args = ["export".into(), OsString::from_vec(vec![b'a', 0xff])];
        let message = parse_with(args, &mut Untouched).unwrap_err();
        assert!(message.contains("not valid text"), "{message}");
    }

    #[test]
    fn debug_output_shows_no_clip_text() {
        let add = format!("{:?}", Command::Add("hunter2".into()));
        assert_eq!(add, "add (7 bytes)");
        let search = format!("{:?}", Command::Search("hunter2".into()));
        assert_eq!(search, "search (7 bytes)");
        assert_eq!(format!("{:?}", Command::Copy(4)), "copy 4");
        assert_eq!(format!("{:?}", Command::Pause), "pause");
    }

    #[test]
    fn commands_survive_being_taken_apart() {
        for command in [
            Command::Start { hidden: false },
            Command::Start { hidden: true },
            Command::Show,
            Command::Hide,
            Command::Pause,
            Command::Resume,
            Command::Copy(7),
            Command::Paste(u32::MAX),
            Command::Add("a\nb\0c \u{1f980}".into()),
            Command::Search(" x ".into()),
            Command::List,
            Command::Print(ClipId(i64::MAX)),
            Command::Compact,
            Command::ExportClip(ClipId(3), here("x y")),
            Command::Export(here("x y")),
            Command::Import(here("x")),
            Command::Backup(here("x")),
            Command::Quit,
            Command::QuitForUpdate,
        ] {
            let argument = command.argument().unwrap().into_owned();
            let back = Command::from_parts(command.name(), argument);
            assert_eq!(back, Ok(command));
        }
        assert!(Command::from_parts("export", "relative".into()).is_err());
        assert!(Command::from_parts("later", String::new()).is_err());
    }
}

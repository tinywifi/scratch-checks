use hoardling::cli::Command;
use hoardling::cli_output::{list, report};
use hoardling::instance::{Answer, Claim, Client, claim};
use hoardling_core::{ClipId, Kind, Row};
use std::io::{self, Write};
use std::path::Path;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x1b[2J\xff";
const NOW: i64 = 1_000_000_000;

fn row(id: i64, kind: Kind, preview: &str, age_in_seconds: i64) -> Row {
    Row {
        id: ClipId(id),
        seq: id,
        kind,
        preview: preview.into(),
        source_app: None,
        used_at: NOW - age_in_seconds * 1000,
        size: preview.len() as u64,
        keep: false,
        group: None,
        pin: None,
        title: None,
        hotkey: None,
        template: false,
    }
}

// Stands in for the running app, behind the real channel.
fn app(dir: &Path, control_on: bool) -> Client {
    let (Claim::First(server), ..) = claim(dir).unwrap() else {
        panic!("somebody else was first");
    };
    server
        .listen(
            move || control_on,
            |command| match command {
                Command::List => Ok(list(
                    &[
                        row(2, Kind::Image, "", 5),
                        row(1, Kind::Text, " one\ttwo\r\nthree\u{2028}four ", 3 * 3600),
                    ],
                    NOW,
                )),
                Command::Print(ClipId(2)) => Ok(PNG.to_vec()),
                Command::Print(ClipId(id)) => Err(format!("there is no clip {id}")),
                _ => Ok(Vec::new()),
            },
        )
        .unwrap();
    match claim(dir).unwrap().0 {
        Claim::First(_) => panic!("nobody was first"),
        Claim::Running(client) => client,
    }
}

fn written(answer: Answer, terminal: bool) -> (u8, Vec<u8>, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = report(answer, terminal, &mut out, &mut err);
    (code, out, String::from_utf8(err).unwrap())
}

// An elevated Hoardling refuses these commands, and the Windows runner is one.
fn controlled(answer: &Answer) -> bool {
    !matches!(answer, Err(message) if message.contains("administrator"))
}

#[test]
fn list_prints_one_line_per_clip() {
    let dir = tempfile::tempdir().unwrap();
    let answer = app(dir.path(), true).send(&Command::List).unwrap();
    if !controlled(&answer) {
        return;
    }
    let (code, out, _) = written(answer, false);
    assert_eq!(code, 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "2\t5s\timage\t\n1\t3h\ttext\tone two three four\n"
    );
}

#[test]
fn a_long_clip_is_cut_and_ages_are_short() {
    let long = "\u{e9}".repeat(1000);
    let rows = [
        row(1, Kind::Files, &long, 59),
        row(2, Kind::Other, "x", 60),
        row(3, Kind::Text, "x", 3599),
        row(4, Kind::Text, "x", 86_400),
        row(5, Kind::Text, "x", -5),
    ];
    let text = String::from_utf8(list(&rows, NOW)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], format!("1\t59s\tfiles\t{}", "\u{e9}".repeat(80)));
    assert_eq!(
        lines[1..],
        [
            "2\t1m\tother\tx",
            "3\t59m\ttext\tx",
            "4\t1d\ttext\tx",
            "5\t0s\ttext\tx"
        ]
    );
}

#[test]
fn print_writes_an_image_to_a_pipe() {
    let dir = tempfile::tempdir().unwrap();
    let answer = app(dir.path(), true)
        .send(&Command::Print(ClipId(2)))
        .unwrap();
    if !controlled(&answer) {
        return;
    }
    assert_eq!(written(answer, false), (0, PNG.to_vec(), String::new()));
}

#[test]
fn an_image_is_not_written_to_a_terminal() {
    let (code, out, err) = written(Ok(PNG.to_vec()), true);
    assert_eq!((code, out.len()), (1, 0));
    assert!(err.contains("hoardling export --id"), "{err}");
}

#[test]
fn terminal_gets_no_control_characters() {
    let clip = "a\tb\r\nc\n\x1b]0;title\x07\rd\x08\x7f\u{9b}2J\0\u{202e}\u{2067}\u{200f}\u{61c} \u{e9}\u{200d}";
    let (code, out, _) = written(Ok(clip.into()), true);
    assert_eq!(code, 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "a\tb\r\nc\n\\u{1b}]0;title\\u{7}\\rd\\u{8}\\u{7f}\\u{9b}2J\\u{0}\\u{202e}\\u{2067}\\u{200f}\\u{61c} \u{e9}\u{200d}"
    );
    assert_eq!(written(Ok(clip.into()), false).1, clip.as_bytes());
    // A lone carriage return at the very end still moves the cursor.
    assert_eq!(written(Ok("a\r".into()), true).1, b"a\\r");
}

#[test]
fn unknown_id_is_an_error_code() {
    let dir = tempfile::tempdir().unwrap();
    let answer = app(dir.path(), true)
        .send(&Command::Print(ClipId(9)))
        .unwrap();
    if !controlled(&answer) {
        return;
    }
    let (code, out, err) = written(answer, false);
    assert_eq!((code, out.len()), (1, 0));
    assert_eq!(err, "there is no clip 9\n");
}

#[test]
fn off_allows_only_show_hide_and_quit() {
    let dir = tempfile::tempdir().unwrap();
    let client = app(dir.path(), false);
    let file = dir.path().join("clip");
    for command in [
        Command::List,
        Command::Print(ClipId(2)),
        Command::Compact,
        Command::ExportClip(ClipId(2), file),
    ] {
        let message = client.send(&command).unwrap().unwrap_err();
        assert!(
            message.contains("Command line control") || message.contains("administrator"),
            "{command:?}: {message}"
        );
    }
    for command in [Command::Show, Command::Hide, Command::Quit] {
        assert!(client.send(&command).unwrap().is_ok(), "{command:?}");
    }
}

struct Failing(io::ErrorKind);

impl Write for Failing {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(self.0.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_reader_that_stops_early_is_no_error() {
    let mut err = Vec::new();
    let mut closed = Failing(io::ErrorKind::BrokenPipe);
    assert_eq!(report(Ok("x".into()), false, &mut closed, &mut err), 0);
    assert!(err.is_empty());
    let mut full = Failing(io::ErrorKind::StorageFull);
    assert_eq!(report(Ok("x".into()), false, &mut full, &mut err), 1);
    assert!(!err.is_empty());
}

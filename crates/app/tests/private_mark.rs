//! The program itself and another one that says only in a second step that its copy is private.
//! Overwrites the clipboard.
#![cfg(any(windows, target_os = "macos"))]

// Brings the encryption that SQLite is linked with.
use hoardling_core as _;
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const HOARDLING: &str = env!("CARGO_BIN_EXE_hoardling");

/// Copies a text, waits until the file with its name is gone from the folder and adds the mark, or
/// empties the clipboard and puts both there again. It answers others as long as it runs, like any
/// program with a window.
#[cfg(windows)]
const OTHER_PROGRAM: &str = r#"
param([string]$Folder, [string]$Mark, [string]$Text, [switch]$Again)
$ErrorActionPreference = 'Stop'
$Signal = Join-Path $Folder $Text
Add-Type -ReferencedAssemblies System.Windows.Forms -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;
public static class Other {
    [DllImport("user32.dll")] static extern bool OpenClipboard(IntPtr owner);
    [DllImport("user32.dll")] static extern bool EmptyClipboard();
    [DllImport("user32.dll")] static extern bool CloseClipboard();
    [DllImport("user32.dll")] static extern IntPtr SetClipboardData(uint format, IntPtr memory);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern uint RegisterClipboardFormatW(string name);
    [DllImport("kernel32.dll")] static extern IntPtr GlobalAlloc(uint flags, UIntPtr bytes);
    [DllImport("kernel32.dll")] static extern IntPtr GlobalLock(IntPtr memory);
    [DllImport("kernel32.dll")] static extern bool GlobalUnlock(IntPtr memory);
    static readonly Form form = new Form();
    public static void Open(bool empty) {
        for (int left = 100; !OpenClipboard(form.Handle); left--) {
            if (left == 0) throw new Exception("the clipboard is busy");
            Wait();
        }
        if (empty) EmptyClipboard();
    }
    static void Put(uint format, byte[] data) {
        IntPtr memory = GlobalAlloc(2, (UIntPtr)(uint)data.Length);
        Marshal.Copy(data, 0, GlobalLock(memory), data.Length);
        GlobalUnlock(memory);
        if (SetClipboardData(format, memory) == IntPtr.Zero) throw new Exception("not put there");
    }
    public static void Text(string text) { Put(13, Encoding.Unicode.GetBytes(text + "\0")); }
    public static void Mark(string name) { Put(RegisterClipboardFormatW(name), new byte[4]); }
    public static void Close() { CloseClipboard(); }
    public static void Wait() { Application.DoEvents(); Thread.Sleep(5); }
}
'@
[Other]::Open($true)
[Other]::Text($Text)
[Other]::Close()
$end = (Get-Date).AddSeconds(20)
while ((Test-Path $Signal) -and (Get-Date) -lt $end) { [Other]::Wait() }
[Other]::Open([bool]$Again)
if ($Again) { [Other]::Text($Text) }
[Other]::Mark($Mark)
[Other]::Close()
$end = (Get-Date).AddSeconds(2)
while ((Get-Date) -lt $end) { [Other]::Wait() }
"#;
/// The same, but it can copy other texts before that one.
#[cfg(target_os = "macos")]
const OTHER_PROGRAM: &str = r#"
ObjC.import('AppKit');
function run([folder, mark, how, ...texts]) {
    const board = $.NSPasteboard.generalPasteboard;
    const put = (value, type) => {
        if (!board.setStringForType(value, type)) throw new Error('not put there');
    };
    const copy = (text) => {
        board.clearContents;
        put(text, 'public.utf8-plain-text');
    };
    const files = $.NSFileManager.defaultManager;
    const end = Date.now() + 20000;
    for (const text of texts) {
        copy(text);
        while (files.fileExistsAtPath(`${folder}/${text}`) && Date.now() < end) {
            $.NSThread.sleepForTimeInterval(0.005);
        }
    }
    if (how === 'again') copy(texts.at(-1));
    put('', mark);
}
"#;

/// A mark, whether the clipboard is emptied before it, and how many milliseconds after the copy is
/// listed it comes.
#[cfg(windows)]
const MARKS: [(&str, bool, u64); 3] = [
    ("ExcludeClipboardContentFromMonitorProcessing", false, 0),
    ("ExcludeClipboardContentFromMonitorProcessing", false, 300),
    ("Clipboard Viewer Ignore", true, 0),
];
/// macOS does not report that a mark was added. It is looked for at the next four polls, the last of
/// which comes 1.0 to 1.4 s after the copy.
#[cfg(target_os = "macos")]
const MARKS: [(&str, bool, u64); 5] = [
    ("org.nspasteboard.ConcealedType", false, 0),
    ("org.nspasteboard.TransientType", false, 300),
    ("org.nspasteboard.ConcealedType", false, 380),
    ("org.nspasteboard.ConcealedType", false, 700),
    ("org.nspasteboard.ConcealedType", true, 100),
];

#[cfg(windows)]
const SCRIPT: &str = "other.ps1";
#[cfg(target_os = "macos")]
const SCRIPT: &str = "other.js";

#[cfg(windows)]
fn other_program(folder: &Path, texts: &[&str], mark: &str, again: bool) -> Command {
    let mut other = Command::new("powershell");
    other
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-STA", "-File"])
        .arg(folder.join(SCRIPT))
        .arg(folder)
        .arg(mark)
        .args(texts)
        .args(again.then_some("-Again"));
    other
}

#[cfg(target_os = "macos")]
fn other_program(folder: &Path, texts: &[&str], mark: &str, again: bool) -> Command {
    let mut other = Command::new("osascript");
    other
        .args(["-l", "JavaScript"])
        .arg(folder.join(SCRIPT))
        .arg(folder)
        .args([mark, if again { "again" } else { "once" }])
        .args(texts);
    other
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn is_soon(seconds: u64, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < end {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    done()
}

fn is_listed(data: &Path, text: &str) -> bool {
    let only_read = OpenFlags::SQLITE_OPEN_READ_ONLY;
    let count = Connection::open_with_flags(data.join("hoardling.db"), only_read).and_then(|db| {
        let sql = "SELECT count(*) FROM clips WHERE preview = ?1";
        db.query_row(sql, [text], |row| row.get::<_, u32>(0))
    });
    // It may not be there yet, or be locked at this moment.
    count.is_ok_and(|count| count == 1)
}

/// With a program of the system that has no window and ends at once.
fn copy(text: &str) {
    let clip = if cfg!(windows) { "clip" } else { "pbcopy" };
    let clip = Command::new(clip).stdin(Stdio::piped()).spawn();
    let mut clip = clip.unwrap();
    let mut input = clip.stdin.take().unwrap();
    input.write_all(text.as_bytes()).unwrap();
    drop(input);
    clip.wait().unwrap();
}

#[test]
fn a_copy_that_is_marked_private_in_a_second_step_is_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let hoardling = Command::new(HOARDLING)
        .arg("--hidden")
        .env("HOARDLING_DATA", &data)
        .spawn();
    let mut hoardling = Running(hoardling.unwrap());
    let listed = |text: &str| is_listed(&data, text);
    // What was there before it listens is not saved.
    let control = (0..40).map(|number| format!("control {number}"));
    let control = control.into_iter().find(|text| {
        copy(text);
        is_soon(1, || listed(text))
    });
    let control = control.expect("it saves nothing");
    // Its program has no name for us, so a mark right after it would take it along.
    thread::sleep(Duration::from_secs(1));

    fs::write(dir.path().join(SCRIPT), OTHER_PROGRAM).unwrap();
    let is_forgotten = |text: &str, (mark, again, after): (&str, bool, u64)| {
        // An ordinary copy of the same program right before that has to stay. It can go as well where
        // the number rises with the mark, as on Windows or if the clipboard is emptied for it.
        let before = format!("before {text}");
        let has_ordinary = cfg!(target_os = "macos") && !again;
        let texts = [before.as_str(), text];
        let texts = &texts[usize::from(!has_ordinary)..];
        let signal = |text: &str| dir.path().join(text);
        for text in texts {
            fs::write(signal(text), "").unwrap();
        }
        let other = other_program(dir.path(), texts, mark, again).spawn();
        let mut other = Running(other.unwrap());
        let mut copied_at = Instant::now();
        if has_ordinary {
            assert!(is_soon(30, || listed(&before)), "{before} was not saved");
            copied_at = Instant::now();
            fs::remove_file(signal(&before)).unwrap();
        }
        assert!(is_soon(30, || listed(text)), "{text} was not saved");
        thread::sleep(Duration::from_millis(after));
        let start = Instant::now();
        fs::remove_file(signal(text)).unwrap();
        let is_gone = is_soon(3, || !listed(text));
        println!("{text}: gone {is_gone} after {:?}", start.elapsed());
        if has_ordinary {
            println!("the copy before it was {:?} old", start - copied_at);
            assert!(listed(&before), "{before} is gone, too");
        }
        assert!(other.0.wait().unwrap().success());
        is_gone
    };
    for case in MARKS {
        // The machine can be too busy for the time that a program has.
        let (mark, again, after) = case;
        let mut tries = (0..4).map(|number| format!("secret {number} {again} {after} {mark}"));
        assert!(tries.any(|text| is_forgotten(&text, case)), "{case:?}");
    }
    assert!(listed(&control));

    let quit = Command::new(HOARDLING)
        .arg("quit")
        .env("HOARDLING_DATA", &data)
        .status();
    assert!(quit.unwrap().success());
    assert!(hoardling.0.wait().unwrap().success());
}

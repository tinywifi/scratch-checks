use std::fs;
use std::io::{BufRead, BufReader};
use std::process::Stdio;

use hoardling_core::Source;
use hoardling_sys::keep::{self, Content};
use windows::Win32::Graphics::Gdi::CreateBitmap;
use windows::Win32::System::DataExchange::{GetClipboardFormatNameW, IsClipboardFormatAvailable};

use super::*;

const CF_BITMAP: u32 = 2;
const CF_HDROP: u32 = 15;
const CF_OWNERDISPLAY: u32 = 0x80;
const CF_PRIVATEFIRST: u32 = 0x200;
const LIMIT: usize = 128 << 20;
const HISTORY: &str = "CanIncludeInClipboardHistory";

/// Every format with its bytes, in the order of their numbers. Our mark is left out,
/// and of the pictures that are only a handle there are no bytes.
fn everything() -> Items {
    open_clipboard(None);
    let mut out = Vec::new();
    let mut id = 0;
    unsafe {
        loop {
            id = EnumClipboardFormats(id);
            if id == 0 {
                break;
            }
            if id == format_id("Hoardling Own") {
                continue;
            }
            let mut bytes = Vec::new();
            if ![CF_BITMAP, 3, 9, 14].contains(&id) {
                let global = HGLOBAL(GetClipboardData(id).unwrap().0);
                let ptr = GlobalLock(global);
                if !ptr.is_null() {
                    bytes =
                        std::slice::from_raw_parts(ptr as *const u8, GlobalSize(global)).to_vec();
                    let _ = GlobalUnlock(global);
                }
            }
            out.push((id, bytes));
        }
        CloseClipboard().unwrap();
    }
    out.sort();
    out
}

/// Without the mark that `put_back` always sets.
fn but_history(mut items: Items) -> Items {
    let history = format_id(HISTORY);
    items.retain(|(id, _)| *id != history);
    items
}

fn is_kept_out_of_history() -> bool {
    let history = format_id(HISTORY);
    data_of(history).is_some_and(|data| data.starts_with(&[0; 4]))
}

/// The bytes of this format alone. The others are not asked for.
fn data_of(id: u32) -> Option<Vec<u8>> {
    open_clipboard(None);
    let mut data = None;
    unsafe {
        if let Ok(handle) = GetClipboardData(id) {
            let global = HGLOBAL(handle.0);
            let ptr = GlobalLock(global);
            if !ptr.is_null() {
                let bytes = std::slice::from_raw_parts(ptr as *const u8, GlobalSize(global));
                data = Some(bytes.to_vec());
                let _ = GlobalUnlock(global);
            }
        }
        CloseClipboard().unwrap();
    }
    data
}

fn is_there(id: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(id) }.is_ok()
}

fn name_of(id: u32) -> String {
    let mut name = [0; 256];
    let length = unsafe { GetClipboardFormatNameW(id, &mut name) };
    match length {
        0 => id.to_string(),
        length => String::from_utf16_lossy(&name[..length as usize]),
    }
}

/// A file list of one file.
fn drop_list(path: &str) -> Vec<u8> {
    let mut list = Vec::new();
    for value in [20u32, 0, 0, 0, 1] {
        list.extend(value.to_le_bytes());
    }
    list.extend(utf16z(path));
    list.extend([0, 0]);
    list
}

/// One blue pixel.
fn dib() -> Vec<u8> {
    let mut dib = vec![0; 40];
    for (at, value) in [(0, 40u32), (4, 1), (8, 1), (12, 1 | 32 << 16)] {
        dib[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    dib.extend([255, 0, 0, 0]);
    dib
}

fn something_else() {
    raw_set(&[(CF_UNICODETEXT, utf16z("something else"))]);
}

#[test]
fn every_format_comes_back_with_the_same_bytes() {
    let _turn = serial();
    let effect = format_id("Preferred DropEffect");
    let copies: [&[(u32, Vec<u8>)]; 4] = [
        &[(CF_UNICODETEXT, utf16z("caf\u{e9} \u{1F600}\r\nsecond"))],
        &[
            (format_id("Hoardling Test Short"), vec![5]),
            (format_id("HTML Format"), page("<b>hi</b>")),
            (CF_UNICODETEXT, utf16z("hi")),
            (format_id("Rich Text Format"), b"{\\rtf1 hi}\0".to_vec()),
            (format_id("Hoardling Test"), vec![0, 1, 2, 0, 255, 0, 0]),
            // What `read` never takes has to be there again as well.
            (format_id("Object Descriptor"), vec![7; 60]),
            (format_id("JFIF"), vec![9; 33]),
            (CF_DIB, dib()),
        ],
        // Cut in the file manager: without the effect a paste would copy.
        &[
            (CF_HDROP, drop_list("C:\\a b\\c.txt")),
            (effect, vec![2, 0, 0, 0]),
        ],
        // An older program, with a text of its own for each form.
        &[
            (CF_TEXT, b"old\0".to_vec()),
            (CF_UNICODETEXT, utf16z("new")),
        ],
    ];
    for copy in copies {
        raw_set(copy);
        let before = everything();
        let kept = keep::keep().unwrap().expect("nothing in it is refused");
        something_else();
        let number = keep::put_back(&kept).unwrap();
        assert_eq!(number, clipboard::change_number());
        assert!(clipboard::holds_own_copy());
        assert_eq!(but_history(everything()), before);
        assert!(is_kept_out_of_history());
        // It is ours now, and can be kept once more.
        let kept = keep::keep().unwrap().expect("our own copy is not refused");
        something_else();
        assert!(!keep::same(number));
        keep::put_back(&kept).unwrap();
        assert_eq!(but_history(everything()), before);
    }
}

/// As Print Screen leaves it: the system makes the rest of the bitmap.
#[test]
fn a_picture_that_is_only_a_bitmap_comes_back() {
    let _turn = serial();
    let pixels = [[10u8, 20, 30, 255]; 4];
    unsafe {
        let bitmap = CreateBitmap(2, 2, 1, 32, Some(pixels.as_ptr().cast()));
        assert!(!bitmap.is_invalid());
        let owner = owner_window();
        open_clipboard(Some(owner));
        EmptyClipboard().unwrap();
        SetClipboardData(CF_BITMAP, Some(HANDLE(bitmap.0))).unwrap();
        CloseClipboard().unwrap();
        DestroyWindow(owner).unwrap();
    }
    let before = data_of(CF_DIB).expect("the system makes a DIB");
    let number = |at: usize| u32::from_le_bytes(*before[at..].first_chunk().unwrap());
    assert_eq!((number(4), number(8)), (2, 2));
    let kept = keep::keep().unwrap().expect("a picture with a DIB");
    something_else();
    keep::put_back(&kept).unwrap();
    assert_eq!(data_of(CF_DIB), Some(before));
    assert!(is_there(CF_BITMAP) && is_there(CF_DIBV5));
}

/// Windows need not take memory without any bytes, or give it out again.
#[test]
fn a_format_without_any_bytes_is_kept_if_it_can_be_read() {
    let _turn = serial();
    let empty = format_id("Hoardling Test Empty");
    let (is_set, is_readable) = unsafe {
        let owner = owner_window();
        open_clipboard(Some(owner));
        EmptyClipboard().unwrap();
        set_data(CF_UNICODETEXT, &utf16z("hi"));
        let global = GlobalAlloc(GMEM_MOVEABLE, 0).unwrap();
        let is_set = SetClipboardData(empty, Some(HANDLE(global.0))).is_ok();
        if !is_set {
            let _ = GlobalFree(Some(global));
        }
        CloseClipboard().unwrap();
        DestroyWindow(owner).unwrap();
        open_clipboard(None);
        let is_readable = GetClipboardData(empty).is_ok();
        CloseClipboard().unwrap();
        (is_set, is_readable)
    };
    let kept = keep::keep().unwrap();
    report(&format!(
        "a format of size 0: set {is_set}, readable {is_readable}, kept {kept:?}"
    ));
    assert_eq!(kept.is_some(), is_readable || !is_there(empty));
    if let Some(kept) = kept {
        something_else();
        keep::put_back(&kept).unwrap();
        assert_eq!(is_there(empty), is_readable);
        assert!(data_of(CF_UNICODETEXT).is_some_and(|text| text.starts_with(&utf16z("hi"))));
    }
}

/// The program that was copied from loses the clipboard when something is put back,
/// and Windows waits until it has taken note of that.
#[test]
fn what_is_put_back_comes_also_if_the_last_owner_is_slow() {
    let _turn = serial();
    raw_set(&[(CF_UNICODETEXT, utf16z("theirs"))]);
    let before = everything();
    let kept = keep::keep().unwrap().unwrap();
    let selection = vec![(CF_UNICODETEXT, utf16z("selection"))];
    let owner = Owner::slow(selection, Duration::from_secs(4), |_| Duration::ZERO);
    let started = Instant::now();
    let put_back = keep::put_back(&kept);
    report(&format!(
        "put_back with a busy owner gives {put_back:?} after {:?}",
        started.elapsed()
    ));
    assert!(!matches!(put_back, Err(Error::Busy)), "it had begun");
    // The copy that is there will be gone, which is no fault of its program.
    let read_meanwhile = read();
    while !clipboard::holds_own_copy() && started.elapsed() < Duration::from_secs(8) {
        thread::sleep(Duration::from_millis(20));
    }
    drop(owner);
    assert!(clipboard::holds_own_copy());
    assert_eq!(but_history(everything()), before);
    assert!(matches!(read_meanwhile, Ok(None)), "{read_meanwhile:?}");
}

#[test]
fn a_copy_made_while_we_wait_for_the_clipboard_is_not_replaced() {
    let _turn = serial();
    raw_set(&[(CF_UNICODETEXT, utf16z("theirs"))]);
    let kept = keep::keep().unwrap().unwrap();
    something_else();
    let (held, is_held) = mpsc::channel();
    let copying = thread::spawn(move || {
        let owner = owner_window();
        open_clipboard(Some(owner));
        held.send(()).unwrap();
        // Long enough for `put_back` to wait, and short enough for it not to give up.
        thread::sleep(Duration::from_millis(90));
        unsafe {
            EmptyClipboard().unwrap();
            set_data(CF_UNICODETEXT, &utf16z("newest"));
            CloseClipboard().unwrap();
            DestroyWindow(owner).unwrap();
        }
    });
    is_held.recv().unwrap();
    let put_back = keep::put_back(&kept);
    copying.join().unwrap();
    assert!(matches!(put_back, Err(Error::Busy)), "{put_back:?}");
    assert_eq!(read_capture().text(), Some("newest"));
}

#[test]
fn a_file_list_is_kept_without_the_virtual_files_beside_it() {
    let _turn = serial();
    let [descriptor, contents] = ["FileGroupDescriptorW", "FileContents"].map(format_id);
    let list = drop_list("C:\\a b\\c.txt");
    let items = vec![
        (descriptor, vec![1; 596]),
        (contents, vec![1]),
        (CF_HDROP, list.clone()),
    ];
    let owner = Owner::promise(items);
    let kept = keep::keep().unwrap().expect("the files are there");
    assert!(!owner.asked().contains(&contents), "it can be of any size");
    drop(owner);
    something_else();
    keep::put_back(&kept).unwrap();
    assert!(data_of(CF_HDROP).is_some_and(|data| data.starts_with(&list)));
    assert!(!is_there(descriptor) && !is_there(contents));
}

#[test]
fn an_empty_clipboard_comes_back_empty() {
    let _turn = serial();
    raw_set(&[]);
    let kept = keep::keep().unwrap().unwrap();
    something_else();
    let number = keep::put_back(&kept).unwrap();
    assert_eq!(unsafe { CountClipboardFormats() }, 0);
    assert!(keep::same(number));
}

#[test]
fn promised_data_is_asked_for_and_outlives_its_program() {
    let _turn = serial();
    let html = format_id("HTML Format");
    let items = vec![
        (CF_UNICODETEXT, utf16z("promised")),
        (html, page("promised")),
    ];
    let owner = Owner::promise(items);
    let before = clipboard::change_number();
    let kept = keep::keep().unwrap().unwrap();
    let asked = owner.asked();
    assert!(asked.contains(&CF_UNICODETEXT) && asked.contains(&html));
    assert!(keep::same(before));
    // Nothing is left that could raise the number when somebody pastes.
    let after = clipboard::change_number();
    let there = everything();
    assert_eq!(clipboard::change_number(), after);
    assert_eq!(owner.asked(), asked);
    drop(owner);

    something_else();
    keep::put_back(&kept).unwrap();
    assert_eq!(but_history(everything()), there);
}

#[test]
fn what_cannot_be_put_back_is_refused_and_stays() {
    let _turn = serial();
    let text = (CF_UNICODETEXT, utf16z("secret"));
    let mark = |name, data: &[u8]| (format_id(name), data.to_vec());
    for refused in [
        mark("ExcludeClipboardContentFromMonitorProcessing", &[1]),
        mark("Clipboard Viewer Ignore", &[1]),
        mark(HISTORY, &[0; 4]),
        mark("FileGroupDescriptorW", &[1; 596]),
        mark("FileContents", &[1]),
        (CF_PRIVATEFIRST, vec![1; 8]),
        (CF_OWNERDISPLAY, vec![1]),
    ] {
        let id = refused.0;
        let owner = Owner::promise(vec![text.clone(), refused]);
        assert!(keep::keep().unwrap().is_none(), "{id:#x}");
        // Of a mark at most its own bytes were asked for, and never the text.
        assert!(!owner.asked().contains(&CF_UNICODETEXT), "{id:#x}");
        assert!(is_there(CF_UNICODETEXT) && is_there(id), "{id:#x}");
    }

    // The same mark says the opposite with a 1, but only for a new copy.
    raw_set(&[text.clone(), mark(HISTORY, &[1, 0, 0, 0])]);
    let before = but_history(everything());
    let kept = keep::keep()
        .unwrap()
        .expect("a copy that is meant to be saved");
    something_else();
    keep::put_back(&kept).unwrap();
    assert_eq!(but_history(everything()), before);
    assert!(is_kept_out_of_history());

    // Something that never comes.
    let other = format_id("Hoardling Test");
    let owner = Owner::promise(vec![text, (other, Vec::new())]);
    assert!(keep::keep().unwrap().is_none());
    assert!(owner.asked().contains(&other));
}

#[test]
fn a_large_copy_is_kept_up_to_the_limit() {
    let _turn = serial();
    let [one, two] = ["Hoardling Test One", "Hoardling Test Two"].map(format_id);
    const PAGE: usize = 4096;
    let half = |seed: u8| {
        let bytes = (0..LIMIT / 2 - PAGE).map(|at| (at / PAGE) as u8 ^ seed);
        bytes.collect::<Vec<u8>>()
    };
    raw_set(&[(one, half(1)), (two, half(2))]);
    let before = everything();
    let started = Instant::now();
    let kept = keep::keep().unwrap().expect("under the limit");
    something_else();
    keep::put_back(&kept).unwrap();
    report(&format!(
        "keep and put_back of 128 MiB: {:?}",
        started.elapsed()
    ));
    let after = but_history(everything());
    assert!(after == before, "the bytes are others");

    let more = format_id("Hoardling Test");
    raw_set(&[(one, half(1)), (two, half(2)), (more, vec![1; 3 * PAGE])]);
    assert!(keep::keep().unwrap().is_none());
}

#[test]
fn a_private_write_has_the_marks_and_keeps_them() {
    let _turn = serial();
    let [exclude, history, cloud] = [
        "ExcludeClipboardContentFromMonitorProcessing",
        HISTORY,
        "CanUploadToCloudClipboard",
    ]
    .map(format_id);
    let allows = Format {
        name: "win:canuploadtocloudclipboard".into(),
        data: vec![1, 0, 0, 0],
    };
    let clip = [text_format("wiped"), allows];
    keep::write_private(&clip).unwrap();
    let before = everything();
    let has = |id, start: &[u8]| {
        let mut items = before.iter();
        items.any(|item| item.0 == id && item.1.starts_with(start))
    };
    assert!(has(exclude, &[]));
    assert!(has(history, &[0; 4]) && has(cloud, &[0; 4]));
    assert!(has(CF_UNICODETEXT, &utf16z("wiped")));
    assert!(clipboard::holds_own_copy());
    let of_ours = |_: &Source| panic!("it is private, but it is ours");
    let read = clipboard::read(&of_ours, Fields::default());
    assert!(read.unwrap().is_none());

    // It is ours, so it is not refused, and it is as private as before.
    let kept = keep::keep().unwrap().unwrap();
    something_else();
    keep::put_back(&kept).unwrap();
    assert_eq!(everything(), before);

    keep::write(&clip[..1]).unwrap();
    for id in [exclude, history, cloud] {
        assert!(!is_there(id), "{id:#x}");
    }
    keep::write_private(&[]).unwrap();
    assert_eq!(unsafe { CountClipboardFormats() }, 0);
}

#[test]
fn while_the_clipboard_is_busy_nothing_is_touched() {
    let _turn = serial();
    raw_set(&[(CF_UNICODETEXT, utf16z("theirs"))]);
    let kept = keep::keep().unwrap().unwrap();
    something_else();
    let before = clipboard::change_number();
    let (release, holder) = hold_clipboard(Duration::from_secs(20));
    let clip = [text_format("ours")];
    let writes = [
        keep::write(&clip),
        keep::write_private(&clip),
        keep::put_back(&kept),
    ];
    let keeping = keep::keep();
    drop(release);
    holder.join().unwrap();
    for write in writes {
        assert!(matches!(write, Err(Error::Busy)), "{write:?}");
    }
    assert!(matches!(keeping, Err(Error::Busy)), "{keeping:?}");
    assert_eq!(clipboard::change_number(), before);
    assert_eq!(read_capture().text(), Some("something else"));
}

#[test]
fn a_number_stands_for_one_copy() {
    let _turn = serial();
    assert!(keep::same(0));
    raw_set(&[(CF_UNICODETEXT, utf16z("one"))]);
    let one = clipboard::change_number();
    assert!(keep::same(one));
    something_else();
    for number in [one, -1, i64::MAX] {
        assert!(!keep::same(number), "{number}");
    }
}

fn take_with(want: &dyn Fn(&Source) -> Wanted, max_bytes: usize) -> Result<keep::Taken, Error> {
    let with = Fields {
        max_bytes,
        ..Fields::default()
    };
    keep::take(want, with)
}

#[test]
fn what_was_taken_says_why_there_is_no_content() {
    let _turn = serial();
    let own = env::current_exe().unwrap();
    let own = own.file_name().unwrap().to_string_lossy().into_owned();
    let private = format_id("ExcludeClipboardContentFromMonitorProcessing");
    let png = format_id("PNG");
    let text = (CF_UNICODETEXT, utf16z("hi"));
    let take = |items: &[(u32, Vec<u8>)], wanted: Wanted| {
        let owner = Owner::promise(items.to_vec());
        let before = clipboard::change_number();
        let taken = take_with(&|_| wanted.clone(), 100).unwrap();
        // The program is known in each of the cases.
        assert_eq!(taken.program.as_deref(), Some(&*own));
        assert!(keep::same(before));
        (owner.asked(), taken.content)
    };
    let rule = String::new();
    let nothing = Wanted::Nothing { rule };

    let file = format_id("FileContents");
    let items = [text.clone(), (png, vec![0; 50]), (file, vec![1])];
    let (asked, content) = take(&items, Wanted::All);
    let Content::Copied(copied) = content else {
        panic!("{content:?}");
    };
    assert_eq!(copied.capture.text(), Some("hi"));
    assert!(asked.contains(&png));
    assert!(!asked.contains(&file), "it can be a file of any size");

    // All of it, so that nothing raises the number later. That goes for what a rule
    // refuses too, but nobody touches what is marked private.
    let (asked, content) = take(
        &[text.clone(), (png, vec![0; 50])],
        chosen(&["text/plain"], &[]),
    );
    assert!(matches!(content, Content::Copied(_)), "{content:?}");
    assert!(asked.contains(&png));

    let (asked, content) = take(&[text.clone(), (private, vec![1])], Wanted::All);
    assert!(matches!(content, Content::Private), "{content:?}");
    assert_eq!(asked, []);
    let (asked, content) = take(std::slice::from_ref(&text), nothing);
    assert!(matches!(content, Content::Private), "{content:?}");
    assert_eq!(asked, [CF_UNICODETEXT]);

    let (_, content) = take(&[(CF_DIBV5, noise())], Wanted::All);
    assert!(matches!(content, Content::TooLarge), "{content:?}");
    let (_, content) = take(&[], Wanted::All);
    assert!(matches!(content, Content::Nothing), "{content:?}");
}

#[test]
fn a_copy_that_changes_while_it_is_taken_is_busy() {
    let _turn = serial();
    raw_set(&[(CF_UNICODETEXT, utf16z("first"))]);
    let want = |_: &Source| {
        something_else();
        Wanted::All
    };
    let taken = take_with(&want, 100);
    assert!(matches!(taken, Err(Error::Busy)), "{taken:?}");
}

// Only the real file manager can tell which formats it offers. On the runners of
// GitHub it copies nothing.
#[test]
#[ignore = "needs a desktop with a file manager"]
fn files_copied_in_the_file_manager() {
    let _turn = serial();
    let folder = env::temp_dir().join("hoardling-keep-test");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("a.txt"), "a").unwrap();
    raw_set(&[]);
    // It has to go on running, since the data is only promised.
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms
         $folder = (New-Object -ComObject Shell.Application).Namespace('{}')
         $folder.ParseName('a.txt').InvokeVerb('copy')
         'copied'
         while ($true) {{ [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -m 10 }}",
        folder.display()
    );
    let mut shell = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", &script])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut output = BufReader::new(shell.stdout.take().unwrap());
    output.read_line(&mut line).unwrap();
    pump_until(|| is_there(CF_HDROP));

    let offered = is_there(CF_HDROP);
    let virtual_too = is_there(format_id("FileGroupDescriptorW"));
    open_clipboard(None);
    let next = |id: &u32| match unsafe { EnumClipboardFormats(*id) } {
        0 => None,
        id => Some(id),
    };
    let ids = std::iter::successors(next(&0), next);
    let names: Vec<String> = ids.map(name_of).collect();
    unsafe { CloseClipboard() }.unwrap();
    let kept = keep::keep();
    let before = data_of(CF_HDROP);
    shell.kill().unwrap();
    shell.wait().unwrap();
    fs::remove_dir_all(&folder).unwrap();

    report(&format!(
        "files of the shell: offered {offered}, also as virtual files {virtual_too}, \
         kept {kept:?}, formats {names:?}"
    ));
    assert!(offered, "the shell did not copy the file");
    let kept = kept.unwrap().expect("there is a list of real files");
    something_else();
    keep::put_back(&kept).unwrap();
    assert!(before.is_some());
    assert_eq!(data_of(CF_HDROP), before);
}

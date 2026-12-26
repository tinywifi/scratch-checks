#![cfg(windows)]

use std::cell::{Cell, RefCell};
use std::env;
use std::io::Write;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hoardling_core::{Capture, Format, Seen, Source, Wanted};
use hoardling_sys::windows::clipboard::{self, Listener};
use hoardling_sys::{Copied, Error, Event, Fields, TooLarge, may_be_same_program};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Globalization::{CP_ACP, WideCharToMultiByte};
use windows::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, GetClipboardOwner, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClassNameW,
    GetWindowThreadProcessId, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    WM_RENDERFORMAT, WNDCLASSW,
};
use windows::core::{PCSTR, PCWSTR, w};

#[path = "windows_clipboard/keep.rs"]
mod keep;
#[path = "windows_clipboard/ole.rs"]
mod ole;

const CF_TEXT: u32 = 1;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;

// The clipboard belongs to the whole desktop session, so tests take turns.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn format_id(name: &str) -> u32 {
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) }
}

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn text_format(text: &str) -> Format {
    Format {
        name: "text/plain".into(),
        data: text.as_bytes().to_vec(),
    }
}

fn open_clipboard(owner: Option<HWND>) {
    for _ in 0..100 {
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("the test could not open the clipboard");
}

fn owner_window() -> HWND {
    window_of(w!("STATIC"))
}

fn window_of(class: PCWSTR) -> HWND {
    unsafe {
        CreateWindowExW(
            Default::default(),
            class,
            PCWSTR::null(),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
        .unwrap()
    }
}

// Replaces the clipboard contents without going through the code under test.
fn raw_set(items: &[(u32, Vec<u8>)]) {
    unsafe {
        let owner = owner_window();
        open_clipboard(Some(owner));
        EmptyClipboard().unwrap();
        for (id, data) in items {
            set_data(*id, data);
        }
        CloseClipboard().unwrap();
        DestroyWindow(owner).unwrap();
    }
}

fn set_data(id: u32, data: &[u8]) {
    unsafe {
        let global = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)).unwrap();
        let ptr = GlobalLock(global);
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        let _ = GlobalUnlock(global);
        if SetClipboardData(id, Some(HANDLE(global.0))).is_err() {
            let _ = GlobalFree(Some(global));
            panic!("SetClipboardData failed for format {id}");
        }
    }
}

type Items = Vec<(u32, Vec<u8>)>;

/// Another program that only promises its data and delivers it when it is asked.
struct Owner {
    asked: Arc<Mutex<Vec<u32>>>,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

struct Promise {
    items: Items,
    takes: Box<dyn Fn(u32) -> Duration + Send>,
    asked: Arc<Mutex<Vec<u32>>>,
}

thread_local! {
    static PROMISE: RefCell<Option<Promise>> = const { RefCell::new(None) };
}

impl Owner {
    /// Promised data that is empty is never delivered.
    fn promise(items: Items) -> Owner {
        Owner::slow(items, Duration::ZERO, |_| Duration::ZERO)
    }

    /// Answers nobody for the time `busy`, and then `takes` that long to deliver a
    /// format.
    fn slow(
        items: Items,
        busy: Duration,
        takes: impl Fn(u32) -> Duration + Send + 'static,
    ) -> Owner {
        const CLASS: PCWSTR = w!("HoardlingTestOwner");
        static REGISTERED: Once = Once::new();
        REGISTERED.call_once(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(owner_proc),
                lpszClassName: CLASS,
                ..Default::default()
            };
            assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        });

        let asked = Arc::new(Mutex::new(Vec::new()));
        let promise = Promise {
            items,
            takes: Box::new(takes),
            asked: Arc::clone(&asked),
        };
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop, stopped) = mpsc::channel();
        let thread = thread::spawn(move || {
            let window = window_of(CLASS);
            open_clipboard(Some(window));
            unsafe {
                EmptyClipboard().unwrap();
                for (id, _) in &promise.items {
                    let _ = SetClipboardData(*id, None);
                }
                CloseClipboard().unwrap();
            }
            PROMISE.set(Some(promise));
            ready_tx.send(()).unwrap();
            thread::sleep(busy);
            let mut msg = MSG::default();
            while stopped.recv_timeout(Duration::from_millis(5)) == Err(RecvTimeoutError::Timeout) {
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&msg) };
                }
            }
            unsafe { DestroyWindow(window) }.unwrap();
        });
        ready_rx.recv().unwrap();
        Owner {
            asked,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    /// The formats that somebody has asked for.
    fn asked(&self) -> Vec<u32> {
        self.asked.lock().unwrap().clone()
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        drop(self.stop.take());
        let _ = self.thread.take().unwrap().join();
    }
}

unsafe extern "system" fn owner_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message != WM_RENDERFORMAT {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let wanted = wparam.0 as u32;
    PROMISE.with_borrow(|promise| {
        let promise = promise.as_ref().unwrap();
        promise.asked.lock().unwrap().push(wanted);
        thread::sleep((promise.takes)(wanted));
        for (id, data) in &promise.items {
            if *id == wanted && !data.is_empty() {
                set_data(*id, data);
            }
        }
    });
    LRESULT(0)
}

/// The HTML format of a page.
fn page(fragment: &str) -> Vec<u8> {
    format!(
        "Version:0.9\r\nSourceURL:https://user:secret@example.com/page\r\n<html><body>\
         <!--StartFragment-->{fragment}<!--EndFragment--></body></html>\0"
    )
    .into_bytes()
}

/// Of the clipboard that is open. Nothing if there is no memory behind the format.
fn raw_data(id: u32) -> Option<Vec<u8>> {
    unsafe {
        let global = HGLOBAL(GetClipboardData(id).ok()?.0);
        let ptr = GlobalLock(global);
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr as *const u8, GlobalSize(global)).to_vec();
        let _ = GlobalUnlock(global);
        Some(bytes)
    }
}

// Reads back the memory formats that tests care about.
fn raw_formats() -> Vec<(u32, Vec<u8>)> {
    open_clipboard(None);
    let mut out = Vec::new();
    let mut id = 0;
    unsafe {
        loop {
            id = EnumClipboardFormats(id);
            if id == 0 {
                break;
            }
            let memory = matches!(id, CF_UNICODETEXT | 15 | 8 | CF_DIBV5) || id >= 0xC000;
            if memory && let Some(data) = raw_data(id) {
                out.push((id, data));
            }
        }
        CloseClipboard().unwrap();
    }
    out
}

// Re-publishes what we wrote without the marker that makes read() ignore it.
fn strip_own_marker(keep: impl Fn(u32) -> bool) {
    let own = format_id("Hoardling Own");
    let kept: Vec<_> = raw_formats()
        .into_iter()
        .filter(|(id, _)| *id != own && keep(*id))
        .collect();
    raw_set(&kept);
}

fn read() -> Result<Option<Copied>, Error> {
    clipboard::read(&|_| Wanted::All, Fields::default())
}

fn read_capture() -> Capture {
    let copied = read().expect("read failed");
    copied.expect("the clipboard should have a capture").capture
}

/// Wants what a formats rule with these two lists chooses.
fn chosen(only: &[&str], without: &[&str]) -> Wanted {
    let list = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
    Wanted::Chosen {
        only: list(only),
        without: list(without),
        judge: false,
    }
}

fn names(capture: &Capture) -> Vec<&str> {
    let formats = capture.formats.iter();
    formats.map(|format| format.name.as_str()).collect()
}

fn data<'a>(capture: &'a Capture, name: &str) -> Option<&'a [u8]> {
    capture
        .formats
        .iter()
        .find(|f| f.name == name)
        .map(|f| f.data.as_slice())
}

fn rgba_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgba).unwrap();
    writer.finish().unwrap();
    out
}

fn decode_rgba(png_bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png_bytes))
        .read_info()
        .unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    (info.width, info.height, buf[..info.buffer_size()].to_vec())
}

/// A bitmap with 32 bits for a pixel.
fn bitmap(wide: u32, high: u32, pixel: impl Fn(u32) -> u32) -> Vec<u8> {
    let mut bitmap = vec![0; 124];
    for (at, value) in [(0, 124), (4, wide), (8, high), (12, 1 | 32 << 16)] {
        bitmap[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    bitmap.extend((0..wide * high).flat_map(|at| pixel(at).to_le_bytes()));
    bitmap
}

/// Its PNG has more than 1000 bytes.
fn noise() -> Vec<u8> {
    bitmap(20, 20, |at| at.wrapping_mul(0x9E37_79B9))
}

const PIXELS: [u8; 16] = [
    255, 0, 0, 255, 0, 255, 0, 128, //
    0, 0, 255, 255, 10, 20, 30, 0,
];

#[test]
fn text_round_trip() {
    let _turn = serial();
    for text in [
        "caf\u{e9} \u{1F600} line\r\nsecond",
        "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}",
        "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}, \u{457}\u{436}\u{430}\u{43a}",
        "5 \u{3bc}m and 5 \u{b5}m",
        "\u{feff}a\u{200b}b\u{200d}c\u{200e}d\u{2060}e\u{ad}f",
    ] {
        clipboard::write(&[text_format(text)]).unwrap();
        let raw = raw_formats();
        let stored = raw.iter().find(|(id, _)| *id == CF_UNICODETEXT).unwrap();
        assert!(stored.1.starts_with(&utf16z(text)));

        strip_own_marker(|_| true);
        let capture = read_capture();
        assert_eq!(capture.text(), Some(text));
        assert_eq!(data(&capture, "text/plain"), Some(text.as_bytes()));
    }

    let units: [u16; 4] = [0x61, 0xD800, 0x62, 0];
    let lone: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
    raw_set(&[(CF_UNICODETEXT, lone)]);
    let capture = read_capture();
    assert_eq!(data(&capture, "text/plain"), Some("a\u{FFFD}b".as_bytes()));
    assert!(capture.at > 1_600_000_000_000);
}

#[test]
fn image_round_trip() {
    let _turn = serial();
    let png_bytes = rgba_png(2, 2, &PIXELS);
    let image = Format {
        name: "image/png".into(),
        data: png_bytes.clone(),
    };
    clipboard::write(&[image]).unwrap();
    assert!(
        raw_formats()
            .iter()
            .any(|(id, d)| *id == CF_DIBV5 && d.len() >= 124 + 16)
    );

    strip_own_marker(|_| true);
    assert_eq!(
        data(&read_capture(), "image/png"),
        Some(png_bytes.as_slice())
    );

    // The memory can be larger than the picture in it.
    let mut roomy = png_bytes.clone();
    roomy.extend([7; 9]);
    raw_set(&[(format_id("PNG"), roomy)]);
    assert_eq!(data(&read_capture(), "image/png"), Some(&*png_bytes));
}

#[test]
fn dibv5_alone_is_read_as_png_with_alpha() {
    let _turn = serial();
    let image = Format {
        name: "image/png".into(),
        data: rgba_png(2, 2, &PIXELS),
    };
    clipboard::write(&[image]).unwrap();
    strip_own_marker(|id| id == CF_DIBV5);

    let capture = read_capture();
    let (w, h, pixels) = decode_rgba(data(&capture, "image/png").unwrap());
    assert_eq!((w, h), (2, 2));
    assert_eq!(pixels, PIXELS);
}

#[test]
fn files_round_trip() {
    let _turn = serial();
    let list = "file:///C:/Users/a%20b/%C3%A9.txt\r\nfile://server/share/d.txt";
    let files = Format {
        name: "text/uri-list".into(),
        data: list.as_bytes().to_vec(),
    };
    clipboard::write(&[files]).unwrap();
    strip_own_marker(|_| true);
    assert_eq!(
        data(&read_capture(), "text/uri-list"),
        Some(list.as_bytes())
    );
}

#[test]
fn a_file_list_in_the_code_page_of_the_system_is_read() {
    let _turn = serial();
    let paths = "C:\\a b\\one.txt\0C:\\caf\u{e9}.txt\0\0";
    let paths: Vec<u16> = paths.encode_utf16().collect();
    let mut ansi = [0; 64];
    let len =
        unsafe { WideCharToMultiByte(CP_ACP, 0, &paths, Some(&mut ansi), PCSTR::null(), None) };
    // Its header says where the names begin, and that they are not Unicode.
    let mut list = vec![0; 20];
    list[0] = 20;
    list.extend(&ansi[..len as usize]);
    raw_set(&[(CF_HDROP, list)]);
    let capture = read_capture();
    let list = data(&capture, "text/uri-list").unwrap();
    let expected = "file:///C:/a%20b/one.txt\r\nfile:///C:/caf%C3%A9.txt";
    assert_eq!(String::from_utf8_lossy(list), expected);
}

#[test]
fn other_formats_round_trip() {
    let _turn = serial();
    let formats = [
        Format {
            name: "text/html".into(),
            data: b"<p>hi <b>there</b></p>".to_vec(),
        },
        Format {
            name: "text/rtf".into(),
            data: b"{\\rtf1 hi}".to_vec(),
        },
        Format {
            name: "win:Hoardling Test Format".into(),
            data: vec![1, 2, 3, 0, 4],
        },
    ];
    clipboard::write(&formats).unwrap();
    strip_own_marker(|_| true);
    let capture = read_capture();
    for format in &formats {
        assert_eq!(
            data(&capture, &format.name),
            Some(format.data.as_slice()),
            "{}",
            format.name
        );
    }
}

/// A clip can come from an imported file or from another computer.
#[test]
fn formats_that_are_never_read_are_not_written_either() {
    let _turn = serial();
    let format = |name: &str, data: &[u8]| Format {
        name: name.into(),
        data: data.to_vec(),
    };
    let unwanted = [
        "win:Preferred DropEffect",
        "win:preferred dropeffect",
        "win:FileGroupDescriptorW",
        "win:FileContents",
        "win:Embed Source",
        "win:DataObject",
        "win:Shell IDList Array",
        "win:FileName",
        "win:FileNameW",
        // Only its 0 is, which keeps something out of the cloud.
        "win:CanUploadToCloudClipboard",
        "win:Hoardling Own",
        "win:ExcludeClipboardContentFromMonitorProcessing",
        "win:CLIPBOARD VIEWER IGNORE",
        "win:CanIncludeInClipboardHistory",
        "win:Chromium internal source URL",
        // The number of a file list, which nobody has checked here.
        "win:#15",
        "win:#Hoardling Test",
    ];
    let mut clip = vec![text_format("hi")];
    clip.extend(unwanted.map(|name| format(name, &[2, 0, 0, 0])));
    clip.push(format("win:Hoardling Test", b"other"));
    clipboard::write(&clip).unwrap();

    let raw = raw_formats();
    let mut ids: Vec<u32> = raw.iter().map(|(id, _)| *id).collect();
    ids.sort();
    let [other, own] = ["Hoardling Test", "Hoardling Own"].map(format_id);
    let mut expected = [CF_UNICODETEXT, other, own];
    expected.sort();
    assert_eq!(ids, expected);
    // The mark is ours and not the one of the clip.
    let mark = raw.iter().find(|(id, _)| *id == own);
    assert_eq!(mark.and_then(|(_, data)| data.first()), Some(&1));

    let keeps_out = format("win:CanUploadToCloudClipboard", &[0; 4]);
    clipboard::write(&[text_format("hi"), keeps_out]).unwrap();
    let cloud = format_id("CanUploadToCloudClipboard");
    assert!(raw_formats().iter().any(|(id, _)| *id == cloud));

    raw_set(&[(CF_UNICODETEXT, utf16z("theirs"))]);
    for name in unwanted {
        assert!(clipboard::write(&[format(name, &[1])]).is_err(), "{name}");
    }
    assert_eq!(read_capture().text(), Some("theirs"));
}

/// The text for somebody who asks for it whatever its marks are.
fn read_on_request() -> Option<String> {
    let with = Fields {
        private: true,
        ..Fields::default()
    };
    let copied = clipboard::read(&|_| Wanted::All, with).unwrap()?;
    copied.capture.text().map(str::to_string)
}

#[test]
fn a_field_of_ours_gets_our_own_and_private_texts() {
    let _turn = serial();
    clipboard::write(&[text_format("line\r\nours")]).unwrap();
    assert!(read().unwrap().is_none());
    assert_eq!(
        clipboard::text(10).unwrap().as_deref(),
        Some("line\r\nours")
    );
    let marker = format_id("ExcludeClipboardContentFromMonitorProcessing");
    raw_set(&[
        (CF_UNICODETEXT, utf16z("secret")),
        (marker, vec![1, 0, 0, 0]),
    ]);
    assert_eq!(clipboard::text(6).unwrap().as_deref(), Some("secret"));
    assert!(clipboard::text(3).is_err());
    raw_set(&[(marker, vec![1, 0, 0, 0])]);
    assert_eq!(clipboard::text(10).unwrap(), None);
}

#[test]
fn private_marker_is_skipped() {
    let _turn = serial();
    let secret = (CF_UNICODETEXT, utf16z("secret"));
    raw_set(std::slice::from_ref(&secret));
    assert!(
        read().unwrap().is_some(),
        "control read should see the text"
    );
    // It only hears which program it was, and its answer does not count.
    let read = || {
        let with = Fields {
            title: true,
            address: true,
            ..Fields::default()
        };
        let heard = Cell::new(false);
        let want = |source: &Source| {
            assert!(source.private, "nobody is asked about a private copy");
            assert_eq!(source.window_title, Seen::Missing);
            assert_eq!(source.page_address, Seen::Missing);
            heard.set(true);
            Wanted::All
        };
        let read = clipboard::read(&want, with).unwrap();
        assert!(heard.get(), "nobody hears of it");
        read
    };

    for marker in [
        "ExcludeClipboardContentFromMonitorProcessing",
        "Clipboard Viewer Ignore",
    ] {
        raw_set(&[secret.clone(), (format_id(marker), vec![1, 0, 0, 0])]);
        assert_eq!(read(), None, "{marker}");
        assert_eq!(read_on_request().as_deref(), Some("secret"), "{marker}");
    }

    let history = format_id("CanIncludeInClipboardHistory");
    raw_set(&[secret.clone(), (history, 0u32.to_le_bytes().to_vec())]);
    assert_eq!(read(), None);
    raw_set(&[secret.clone(), (history, 1u32.to_le_bytes().to_vec())]);
    let capture = read_capture();
    assert_eq!(data(&capture, "text/plain"), Some(b"secret".as_slice()));
    assert!(
        capture
            .formats
            .iter()
            .all(|f| !f.name.starts_with("win:CanInclude"))
    );
}

#[test]
fn a_mark_that_is_added_to_a_copy_is_a_change_by_the_same_program() {
    let _turn = serial();
    let owner = owner_window();
    let add = |id, data: &[u8]| {
        set_data(id, data);
        unsafe { CloseClipboard() }.unwrap();
    };
    for marker in [
        "ExcludeClipboardContentFromMonitorProcessing",
        "Clipboard Viewer Ignore",
        "CanIncludeInClipboardHistory",
    ] {
        open_clipboard(Some(owner));
        unsafe { EmptyClipboard() }.unwrap();
        add(CF_UNICODETEXT, &utf16z("secret"));
        let first = read()
            .unwrap()
            .expect("nothing says yet that it is private");
        let number = clipboard::change_number();
        open_clipboard(Some(owner));
        add(format_id(marker), &[0; 4]);
        assert_ne!(clipboard::change_number(), number, "{marker}");

        let heard = RefCell::new(Vec::new());
        let want = |source: &Source| {
            heard.borrow_mut().push(source.clone());
            Wanted::All
        };
        assert_eq!(clipboard::read(&want, Fields::default()).unwrap(), None);
        let heard = heard.into_inner();
        let [marked] = &heard[..] else {
            panic!("{marker}: {heard:?}");
        };
        assert!(marked.private && marked.program.is_some());
        assert!(may_be_same_program(marked, &first.source), "{marker}");
    }
    unsafe { DestroyWindow(owner) }.unwrap();
}

#[test]
fn unread_formats_are_never_requested() {
    let _turn = serial();
    let [html, rtf, png, other] =
        ["HTML Format", "Rich Text Format", "PNG", "Hoardling Test"].map(format_id);
    // Whole documents and the like, which are of no use later.
    let objects = [
        "Embed Source",
        "Embedded Object",
        "Object Descriptor",
        "Link Source Descriptor",
        "Custom Link Source",
        "Native",
    ];
    let promise = || {
        let mut items = vec![
            (CF_DIBV5, vec![0; 124]),
            (other, b"other".to_vec()),
            (rtf, b"{\\rtf1 hi}".to_vec()),
            (png, rgba_png(2, 2, &PIXELS)),
            (html, page("<b>hi</b>")),
            (CF_UNICODETEXT, utf16z("hi")),
        ];
        items.extend(objects.map(|name| (format_id(name), vec![1; 16])));
        Owner::promise(items)
    };
    let read = |wanted: Wanted, address| {
        let owner = promise();
        let with = Fields {
            address,
            ..Fields::default()
        };
        let copied = clipboard::read(&|_| wanted.clone(), with).unwrap();
        (owner.asked(), copied)
    };

    let rule = String::new();
    let (asked, copied) = read(Wanted::Nothing { rule }, true);
    assert_eq!(asked, []);
    assert!(copied.is_none());

    let (asked, copied) = read(chosen(&["text/plain"], &[]), false);
    assert_eq!(asked, [CF_UNICODETEXT]);
    let copied = copied.unwrap();
    assert_eq!(names(&copied.capture), ["text/plain"]);
    assert_eq!(copied.source.page_address, Seen::Missing);

    let (asked, copied) = read(chosen(&[], &["image/*", "text/rtf"]), false);
    assert_eq!(asked, [CF_UNICODETEXT, html, other]);
    let kept = ["text/plain", "text/html", "win:Hoardling Test"];
    assert_eq!(names(&copied.unwrap().capture), kept);

    // The address stands in the HTML, which is not kept for that.
    let (asked, copied) = read(chosen(&["text/plain"], &[]), true);
    assert_eq!(asked, [CF_UNICODETEXT, html]);
    let copied = copied.unwrap();
    assert_eq!(names(&copied.capture), ["text/plain"]);
    let address = "https://example.com/page".to_string();
    assert!(copied.source.page_address == Seen::Text(address));

    // Of the two pictures only the better one.
    let (asked, _) = read(Wanted::All, false);
    assert_eq!(asked, [CF_UNICODETEXT, html, rtf, png, other]);
}

#[test]
fn a_pattern_sees_the_other_texts_only_if_the_plain_one_shows_nothing() {
    let _turn = serial();
    let html = format_id("HTML Format");
    let read = |text: &str| {
        let items = vec![(CF_UNICODETEXT, utf16z(text)), (html, page("<b>hi</b>"))];
        let owner = Owner::promise(items);
        let want = |_: &_| Wanted::Chosen {
            only: vec!["text/plain".into()],
            without: Vec::new(),
            judge: true,
        };
        let with = Fields {
            judged: true,
            ..Fields::default()
        };
        let copied = clipboard::read(&want, with).unwrap().unwrap();
        assert_eq!(copied.missing, [""; 0]);
        (owner.asked(), copied.capture)
    };
    let (asked, capture) = read("hi");
    assert_eq!(asked, [CF_UNICODETEXT]);
    assert_eq!(names(&capture), ["text/plain"]);
    let (asked, capture) = read("\u{fffc}");
    assert_eq!(asked, [CF_UNICODETEXT, html]);
    assert_eq!(names(&capture), ["text/plain", "text/html"]);
}

#[test]
fn the_address_that_chromium_leaves_is_no_format() {
    let _turn = serial();
    let [html, address] = ["HTML Format", "Chromium internal source URL"].map(format_id);
    let read = |wanted: Wanted, with| {
        let owner = Owner::promise(vec![
            (html, page("<b>hi</b>")),
            (address, b"https://ann:secret@example.com/chrome\0".to_vec()),
            (CF_UNICODETEXT, utf16z("hi")),
        ]);
        let copied = clipboard::read(&|_| wanted.clone(), with);
        (owner.asked(), copied.unwrap().unwrap())
    };
    let (asked, copied) = read(Wanted::All, Fields::default());
    assert_eq!(asked, [CF_UNICODETEXT, html]);
    assert_eq!(names(&copied.capture), ["text/plain", "text/html"]);
    assert_eq!(copied.source.page_address, Seen::Missing);

    let with = Fields {
        address: true,
        ..Fields::default()
    };
    // Nobody needs the HTML for it then.
    let (asked, copied) = read(chosen(&["text/plain"], &[]), with);
    assert_eq!(asked, [address, CF_UNICODETEXT]);
    assert_eq!(names(&copied.capture), ["text/plain"]);
    let page = "https://example.com/chrome".to_string();
    assert!(copied.source.page_address == Seen::Text(page));
}

#[test]
fn a_text_that_is_not_delivered_is_not_left_out_silently() {
    let _turn = serial();
    let html = format_id("HTML Format");
    let owner = Owner::promise(vec![
        (CF_UNICODETEXT, Vec::new()),
        (format_id("PNG"), rgba_png(2, 2, &PIXELS)),
    ]);
    assert!(matches!(read(), Err(Error::Os(_))));
    drop(owner);

    // The plain text is enough to judge a copy by, but the address is not known.
    let owner = Owner::promise(vec![(CF_UNICODETEXT, utf16z("hi")), (html, Vec::new())]);
    let with = Fields {
        address: true,
        judged: true,
        ..Fields::default()
    };
    let copied = clipboard::read(&|_| Wanted::All, with).unwrap().unwrap();
    assert_eq!(names(&copied.capture), ["text/plain"]);
    assert_eq!(copied.source.page_address, Seen::Unreadable);
    drop(owner);
}

#[test]
fn slow_owner_does_not_block_the_next_copy() {
    let _turn = serial();
    let items = vec![(CF_UNICODETEXT, utf16z("slow"))];
    let busy = Duration::from_millis(1500);
    let owner = Owner::slow(items, busy, |_| Duration::ZERO);
    let reader = thread::spawn(read_capture);
    let started = Instant::now();
    let mut longest = Duration::ZERO;
    while started.elapsed() < Duration::from_secs(1) {
        // As the next program that wants to copy does.
        let opening = Instant::now();
        open_clipboard(None);
        unsafe { CloseClipboard() }.unwrap();
        longest = longest.max(opening.elapsed());
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(owner.asked(), []);
    assert!(longest < Duration::from_millis(300), "took {longest:?}");
    // It is asked once it answers again.
    assert_eq!(reader.join().unwrap().text(), Some("slow"));
}

#[test]
fn owner_that_delivers_too_late_is_asked_again() {
    let _turn = serial();
    let items = vec![(CF_UNICODETEXT, utf16z("late"))];
    let takes = |_| Duration::from_millis(3300);
    let _owner = Owner::slow(items, Duration::ZERO, takes);
    assert_eq!(read_capture().text(), Some("late"));
}

#[test]
fn a_text_that_came_too_late_is_saved_although_the_clipboard_is_busy() {
    let _turn = serial();
    let items = vec![(CF_UNICODETEXT, utf16z("late"))];
    let takes = |_| Duration::from_millis(3500);
    let _owner = Owner::slow(items, Duration::ZERO, takes);
    let reader = thread::spawn(read_capture);
    // It gives up after 3 seconds and looks again one second later. Until the text
    // is there nobody else can open the clipboard.
    thread::sleep(Duration::from_millis(3200));
    let (release, holder) = hold_clipboard(Duration::from_secs(20));
    let text = reader.join();
    drop(release);
    holder.join().unwrap();
    assert_eq!(text.unwrap().text(), Some("late"));
}

#[test]
fn a_large_text_that_comes_after_both_tries_is_saved() {
    let _turn = serial();
    let items = vec![(CF_UNICODETEXT, utf16z(&"x".repeat(20 << 20)))];
    let _owner = Owner::slow(items, Duration::ZERO, |_| Duration::from_millis(4500));
    let started = Instant::now();
    let is_saved = matches!(read(), Ok(Some(_)));
    let took = started.elapsed();
    report(&format!(
        "text after 4.5 s: saved {is_saved}, took {took:?}"
    ));
    assert!(is_saved);
}

#[test]
fn files_are_saved_without_a_picture_that_never_ends() {
    let _turn = serial();
    let mut files = [20, 0, 0, 0, 1].map(u32::to_le_bytes).concat();
    files.extend(utf16z("C:\\a.txt\0"));
    let png = format_id("PNG");
    let items = vec![(png, rgba_png(2, 2, &PIXELS)), (CF_HDROP, files)];
    let takes = move |id| Duration::from_secs(if id == png { 4 } else { 0 });
    let owner = Owner::slow(items, Duration::ZERO, takes);
    let with = Fields {
        judged: true,
        ..Fields::default()
    };
    let copied = clipboard::read(&|_| Wanted::All, with).unwrap().unwrap();
    let list = data(&copied.capture, "text/uri-list");
    assert_eq!(list, Some(b"file:///C:/a.txt".as_slice()));
    assert_eq!(copied.missing, ["image/png"]);
    assert_eq!(owner.asked(), [CF_HDROP, png]);
}

#[test]
fn a_text_that_shows_nothing_does_not_cost_the_picture() {
    let _turn = serial();
    let png = format_id("PNG");
    let items = vec![
        (CF_UNICODETEXT, utf16z("\u{fffc}")),
        (png, rgba_png(2, 2, &PIXELS)),
    ];
    let takes = |id| Duration::from_millis(if id == CF_UNICODETEXT { 1200 } else { 0 });
    let owner = Owner::slow(items, Duration::ZERO, takes);
    assert_eq!(names(&read_capture()), ["text/plain", "image/png"]);
    assert_eq!(owner.asked(), [CF_UNICODETEXT, png]);
}

#[test]
fn a_text_that_has_arrived_is_saved_without_a_format_that_never_ends() {
    let _turn = serial();
    let rtf = format_id("Rich Text Format");
    let items = vec![
        (CF_UNICODETEXT, utf16z("cells")),
        (rtf, b"{\\rtf1 cells}".to_vec()),
    ];
    let takes = move |id| Duration::from_secs(if id == rtf { 4 } else { 0 });
    let owner = Owner::slow(items, Duration::ZERO, takes);
    let started = Instant::now();
    let copied = read().unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_millis(3800));
    assert_eq!(names(&copied.capture), ["text/plain"]);
    assert_eq!(copied.missing, ["text/rtf"]);
    assert_eq!(owner.asked(), [CF_UNICODETEXT, rtf]);
}

#[test]
fn after_a_second_nothing_more_is_asked_of_a_copy_with_a_text() {
    let _turn = serial();
    let [html, rtf] = ["HTML Format", "Rich Text Format"].map(format_id);
    let items = vec![
        (CF_UNICODETEXT, utf16z("cells")),
        (html, page("cells")),
        (rtf, b"{\\rtf1 cells}".to_vec()),
    ];
    let takes = move |id| Duration::from_millis(if id == html { 1200 } else { 0 });
    let owner = Owner::slow(items, Duration::ZERO, takes);
    let copied = read().unwrap().unwrap();
    assert_eq!(names(&copied.capture), ["text/plain", "text/html"]);
    assert_eq!(copied.missing, ["text/rtf"]);
    assert_eq!(owner.asked(), [CF_UNICODETEXT, html]);
}

#[test]
fn a_slow_text_does_not_hide_that_there_is_no_address() {
    let _turn = serial();
    let [html, rtf] = ["HTML Format", "Rich Text Format"].map(format_id);
    let cells = b"Version:0.9\r\n<!--StartFragment-->cells<!--EndFragment-->\0";
    let items = vec![
        (CF_UNICODETEXT, utf16z("cells")),
        (html, cells.to_vec()),
        (rtf, b"{\\rtf1 cells}".to_vec()),
    ];
    let takes = |id| Duration::from_millis(if id == CF_UNICODETEXT { 1200 } else { 0 });
    let owner = Owner::slow(items, Duration::ZERO, takes);
    let with = Fields {
        address: true,
        ..Fields::default()
    };
    let copied = clipboard::read(&|_| Wanted::All, with).unwrap().unwrap();
    assert_eq!(copied.source.page_address, Seen::Missing);
    assert_eq!(names(&copied.capture), ["text/plain", "text/html"]);
    assert_eq!(copied.missing, ["text/rtf"]);
    assert_eq!(owner.asked(), [CF_UNICODETEXT, html]);
}

#[test]
fn a_program_that_does_not_answer_is_named_as_the_reason() {
    let _turn = serial();
    let items = vec![(CF_UNICODETEXT, utf16z("never"))];
    let _owner = Owner::slow(items, Duration::from_secs(9), |_| Duration::ZERO);
    match read() {
        Err(Error::Os(message)) => assert!(message.contains("did not answer"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn placeholder_copy_is_not_saved() {
    let _turn = serial();
    let placeholder = "Retrieving data. Wait a few seconds and try to cut or copy again.";
    raw_set(&[(CF_UNICODETEXT, utf16z(placeholder))]);
    assert_eq!(read().unwrap(), None);
    raw_set(&[(CF_UNICODETEXT, utf16z("A1"))]);
    assert_eq!(read_capture().text(), Some("A1"));
}

#[test]
fn a_private_copy_that_comes_while_the_rules_are_asked_is_not_read() {
    let _turn = serial();
    let private = format_id("ExcludeClipboardContentFromMonitorProcessing");
    raw_set(&[(CF_UNICODETEXT, utf16z("first"))]);
    let asked = RefCell::new(Vec::new());
    let want = |source: &Source| {
        asked.borrow_mut().push(source.private);
        if !source.private {
            raw_set(&[(CF_UNICODETEXT, utf16z("secret")), (private, vec![1])]);
        }
        Wanted::All
    };
    assert_eq!(clipboard::read(&want, Fields::default()).unwrap(), None);
    assert_eq!(asked.into_inner(), [false, true]);
}

#[test]
fn a_copy_that_is_gone_does_not_open_the_clipboard() {
    let _turn = serial();
    raw_set(&[(CF_UNICODETEXT, utf16z("first"))]);
    let held = RefCell::new(None);
    let between = Cell::new(None);
    let want = |_: &_| {
        match held.take() {
            None => {
                raw_set(&[(CF_UNICODETEXT, utf16z("second"))]);
                let (release, _) = hold_clipboard(Duration::from_secs(20));
                held.replace(Some((release, Instant::now())));
            }
            Some((_release, since)) => between.set(Some(since.elapsed())),
        }
        Wanted::All
    };
    let copied = clipboard::read(&want, Fields::default()).unwrap().unwrap();
    assert_eq!(copied.capture.text(), Some("second"));
    // Trying to open it takes 180 ms.
    let between = between.get().expect("it asks about both");
    assert!(between < Duration::from_millis(150), "took {between:?}");
}

#[test]
fn a_copy_is_unfinished_until_its_text_or_picture_is_there() {
    let _turn = serial();
    let html = || (format_id("HTML Format"), page("hi"));
    raw_set(&[html()]);
    assert!(clipboard::may_be_unfinished());
    raw_set(&[html(), (CF_UNICODETEXT, utf16z("hi"))]);
    assert!(!clipboard::may_be_unfinished());
    raw_set(&[(CF_DIB, vec![0; 44])]);
    assert!(!clipboard::may_be_unfinished());
}

/// OLE tells whether the data is there in a way that nobody promises to keep.
#[test]
fn a_copy_is_unfinished_until_ole_has_delivered_it() {
    let _turn = serial();
    raw_set(&[(CF_UNICODETEXT, utf16z("before"))]);
    assert!(!clipboard::may_be_unfinished());
    // It goes on when one of these is deleted.
    let (promised, delivered) = (
        tempfile::NamedTempFile::new().unwrap(),
        tempfile::NamedTempFile::new().unwrap(),
    );
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms; \
         Add-Type -Namespace Test -Name Ole -MemberDefinition \
         '[DllImport(\"ole32.dll\")] public static extern int OleFlushClipboard();'; \
         [Windows.Forms.Clipboard]::SetDataObject('late', $false); \
         while (Test-Path '{}') {{ Start-Sleep -Milliseconds 20 }}; \
         [Test.Ole]::OleFlushClipboard(); \
         while (Test-Path '{}') {{ Start-Sleep -Milliseconds 20 }}",
        promised.path().display(),
        delivered.path().display(),
    );
    let program = thread::spawn(move || powershell(&script));
    let wait_until = |is_unfinished: bool| {
        let start = Instant::now();
        while clipboard::may_be_unfinished() != is_unfinished {
            let took = start.elapsed();
            assert!(took < Duration::from_secs(60), "not {is_unfinished}");
            thread::sleep(Duration::from_millis(5));
        }
        // Long enough for the clipboard not to be in the middle of a change.
        thread::sleep(Duration::from_millis(100));
        assert_eq!(clipboard::may_be_unfinished(), is_unfinished);
        assert!(unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_ok());
    };
    wait_until(true);
    promised.close().unwrap();
    wait_until(false);
    delivered.close().unwrap();
    assert_eq!(program.join().unwrap(), "0");
    assert_eq!(read_capture().text(), Some("late"));
}

#[test]
fn source_is_the_one_at_the_moment_of_the_copy() {
    let _turn = serial();
    let count = Rc::new(Cell::new(0u32));
    let seen = Rc::clone(&count);
    let listener = Listener::new(Box::new(move || seen.set(seen.get() + 1))).unwrap();
    let owner = Owner::promise(vec![(CF_UNICODETEXT, utf16z("hi"))]);
    pump_until(|| count.get() > 0);
    assert_eq!(read_capture().text(), Some("hi"));
    // Its window is gone when the copy is read.
    drop(owner);

    let own = env::current_exe().unwrap();
    let own = own.file_name().unwrap().to_string_lossy().into_owned();
    let copied = read().unwrap().unwrap();
    assert_eq!(copied.source.program.as_deref(), Some(&*own));
    assert_eq!(copied.capture.source_app, copied.source.program);
    assert!(!copied.source.guessed);

    drop(listener);
    assert_ne!(read().unwrap().unwrap().source.program, Some(own));
}

#[test]
fn broken_bitmap_and_html_header_are_skipped() {
    let _turn = serial();
    let mut lying = vec![0; 124];
    for (at, value) in [(0, 124u32), (4, 1000), (8, 1000), (12, 1 | 32 << 16)] {
        lying[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    let header = b"Version:0.9\r\nStartFragment:0000009999\r\nEndFragment:0000000001\r\n";
    raw_set(&[
        (CF_DIBV5, lying.clone()),
        (CF_DIB, vec![0; 40]),
        (format_id("PNG"), b"not a picture".to_vec()),
        (format_id("HTML Format"), header.to_vec()),
        (CF_UNICODETEXT, utf16z("hi")),
    ]);
    let copied = read().unwrap().unwrap();
    assert_eq!(names(&copied.capture), ["text/plain"]);
    assert_eq!(copied.missing, ["text/html", "image/png"]);

    // Nothing is left, and the person has to hear about it.
    raw_set(&[(CF_DIBV5, lying.clone()), (CF_DIB, vec![0; 40])]);
    assert!(matches!(read(), Err(Error::Os(_))));

    // A broken one makes room for its older form: one blue pixel.
    let mut older = vec![0; 40];
    for (at, value) in [(0, 40u32), (4, 1), (8, 1), (12, 1 | 32 << 16)] {
        older[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    older.extend([255, 0, 0, 0]);
    raw_set(&[(CF_DIBV5, lying), (CF_DIB, older)]);
    let capture = read_capture();
    assert_eq!(names(&capture), ["image/png"]);
    let png_bytes = data(&capture, "image/png").unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(png_bytes))
        .read_info()
        .unwrap();
    let mut pixel = [0; 3];
    reader.next_frame(&mut pixel).unwrap();
    assert_eq!(pixel, [0, 0, 255]);
}

#[test]
fn a_picture_over_the_limit_is_asked_for_once() {
    let _turn = serial();
    let read = |mut items: Items| {
        items.extend([(CF_DIBV5, noise()), (CF_DIB, noise())]);
        let owner = Owner::promise(items);
        let with = Fields {
            max_bytes: 100,
            ..Fields::default()
        };
        let read = clipboard::read(&|_| Wanted::All, with);
        (owner.asked(), read)
    };
    let (asked, copied) = read(Vec::new());
    assert_eq!(asked, [CF_DIBV5]);
    match copied {
        Err(Error::Os(message)) => assert!(message.contains("larger than"), "{message}"),
        other => panic!("{other:?}"),
    }

    let (asked, copied) = read(vec![(CF_UNICODETEXT, utf16z("hi"))]);
    assert_eq!(asked, [CF_UNICODETEXT, CF_DIBV5]);
    let copied = copied.unwrap().unwrap();
    assert_eq!(names(&copied.capture), ["text/plain"]);
    // Nobody waits for the end of a PNG that is too large already.
    let too_large = TooLarge {
        format: "image/png".into(),
        bytes: None,
    };
    assert_eq!(copied.too_large, [too_large]);
}

#[test]
fn a_bitmap_counts_as_the_png_that_is_made_of_it() {
    let _turn = serial();
    let other = format_id("Hoardling Test Other");
    let screen = bitmap(2000, 1000, |_| 0x00FF_FFFF);
    let with = Fields {
        max_bytes: 1 << 20,
        ..Fields::default()
    };
    assert!(screen.len() > 4 * with.max_bytes);
    let read = |rest: usize| {
        raw_set(&[
            (CF_DIBV5, screen.clone()),
            (CF_UNICODETEXT, utf16z("hi")),
            (other, vec![7; rest]),
        ]);
        let copied = clipboard::read(&|_| Wanted::All, with);
        copied.unwrap().unwrap()
    };
    let small = read(100);
    let all = ["text/plain", "image/png", "win:Hoardling Test Other"];
    assert_eq!(names(&small.capture), all);
    assert_eq!(small.too_large, []);

    // The picture goes before what comes after it.
    let large = read((1 << 20) - 100);
    assert_eq!(names(&large.capture), all[..2]);
    let [TooLarge { format, bytes }] = &large.too_large[..] else {
        panic!("{:?}", large.too_large);
    };
    assert_eq!(format, all[2]);
    // The system can round it up.
    assert!(*bytes >= Some((1 << 20) - 100), "{bytes:?}");
}

/// Needs an optimised build to tell how long it takes.
#[test]
#[ignore = "takes long, and needs 400 MB"]
fn a_picture_of_three_4k_screens_is_saved() {
    let _turn = serial();
    let in_use = || {
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of_val(&counters) as u32;
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) }.unwrap();
        counters.WorkingSetSize >> 20
    };
    // A window with lines on it in each of them.
    let line = |at: u32| {
        if at / 11520 % 24 < 14 && at % 7 < 2 {
            0
        } else {
            0x00F0_F0F0
        }
    };
    raw_set(&[(CF_DIBV5, bitmap(3 * 3840, 2160, line))]);
    let before = in_use();
    let is_done = AtomicBool::new(false);
    let started = Instant::now();
    let (copied, took, most) = thread::scope(|scope| {
        let watch = scope.spawn(|| {
            let looks = std::iter::repeat_with(|| {
                thread::sleep(Duration::from_millis(2));
                in_use()
            });
            let looks = looks.take_while(|_| !is_done.load(Ordering::SeqCst));
            looks.max().unwrap_or_default()
        });
        let copied = read();
        let took = started.elapsed().as_millis();
        is_done.store(true, Ordering::SeqCst);
        (copied.unwrap().unwrap(), took, watch.join().unwrap())
    });
    assert_eq!(copied.too_large, []);
    let png = data(&copied.capture, "image/png").unwrap();
    report(&format!(
        "three 4K screens: a PNG of {} KB in {took} ms, {before} MB in memory before and {most} MB \
         at most",
        png.len() >> 10,
    ));
    let info = png::Decoder::new(std::io::Cursor::new(png)).read_info();
    assert_eq!(info.unwrap().info().size(), (3 * 3840, 2160));
}

#[test]
fn a_picture_with_too_many_pixels_is_too_large() {
    let _turn = serial();
    // Black and white, so the data itself is far below the limit.
    let mut picture = vec![0; 124 + 8 + 8192 / 8 * 4097];
    for (at, value) in [(0, 124u32), (4, 8192), (8, 4097), (12, 1 | 1 << 16)] {
        picture[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    let read = |mut items: Items| {
        items.extend([(CF_DIBV5, picture.clone()), (CF_DIB, picture.clone())]);
        let owner = Owner::promise(items);
        let copied = read();
        (owner.asked(), copied)
    };
    let (asked, copied) = read(vec![(CF_UNICODETEXT, utf16z("hi"))]);
    // The older form is the same picture.
    assert_eq!(asked, [CF_UNICODETEXT, CF_DIBV5]);
    let copied = copied.unwrap().unwrap();
    assert_eq!(names(&copied.capture), ["text/plain"]);
    let too_large = TooLarge {
        format: "image/png".into(),
        bytes: Some(8192 * 4097 * 4),
    };
    assert_eq!(copied.too_large, [too_large]);
    assert_eq!(copied.missing, [""; 0]);

    match read(Vec::new()).1 {
        Err(Error::Os(message)) => assert!(message.contains("larger than"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn one_image_format_is_stored() {
    let _turn = serial();
    let png_bytes = rgba_png(2, 2, &PIXELS);
    let image = Format {
        name: "image/png".into(),
        data: png_bytes.clone(),
    };
    clipboard::write(&[image]).unwrap();
    let own = format_id("Hoardling Own");
    let mut items = raw_formats();
    items.retain(|(id, _)| *id != own);
    let [jfif, gif, jpeg] = ["JFIF", "GIF", "image/jpeg"].map(format_id);
    for id in [jfif, gif, jpeg] {
        items.push((id, vec![1; 16]));
    }
    raw_set(&items);
    let capture = read_capture();
    assert_eq!(names(&capture), ["image/png"]);
    assert_eq!(data(&capture, "image/png"), Some(&*png_bytes));

    // A broken one makes room for the next best, which has its alpha too.
    items
        .iter_mut()
        .find(|(id, _)| *id == format_id("PNG"))
        .unwrap()
        .1 = vec![0; 16];
    raw_set(&items);
    let capture = read_capture();
    assert_eq!(names(&capture), ["image/png"]);
    let (_, _, pixels) = decode_rgba(data(&capture, "image/png").unwrap());
    assert_eq!(pixels, PIXELS);

    raw_set(&[(jfif, vec![1; 16]), (gif, vec![1; 16])]);
    assert_eq!(names(&read_capture()), ["win:JFIF"]);
}

#[test]
fn own_write_is_ignored() {
    let _turn = serial();
    clipboard::write(&[text_format("from hoardling")]).unwrap();
    assert!(read().unwrap().is_none());
}

#[test]
fn own_copy_is_known_from_a_private_one() {
    let _turn = serial();
    let own = format_id("Hoardling Own");
    clipboard::write(&[text_format("ours")]).unwrap();
    let number = clipboard::change_number();
    assert!(clipboard::holds_own_copy());

    // Another program pastes it, also as formats that the system derives.
    raw_formats();
    open_clipboard(None);
    unsafe {
        GetClipboardData(CF_TEXT).unwrap();
        CloseClipboard().unwrap();
    }
    let formats = powershell(
        "Add-Type -AssemblyName System.Windows.Forms
         $data = [System.Windows.Forms.Clipboard]::GetDataObject()
         $data.GetFormats() | ForEach-Object { $null = $data.GetData($_); $_ }",
    );
    assert!(formats.contains("UnicodeText"), "{formats}");
    report(&format!(
        "number {number} after our write, {} after others read it",
        clipboard::change_number()
    ));
    assert!(clipboard::holds_own_copy());
    let of_ours = |_: &Source| panic!("our own copy is not a private one");
    let read_ours = clipboard::read(&of_ours, Fields::default());
    assert!(read_ours.unwrap().is_none());
    assert!(clipboard::holds_own_copy());

    let private = format_id("ExcludeClipboardContentFromMonitorProcessing");
    raw_set(&[(CF_UNICODETEXT, utf16z("secret")), (private, vec![1])]);
    assert!(read().unwrap().is_none());
    assert!(!clipboard::holds_own_copy());

    // Our mark alone, on what another program has put back.
    raw_set(&[(CF_UNICODETEXT, utf16z("ours")), (own, vec![1])]);
    assert!(!clipboard::holds_own_copy());
    raw_set(&[]);
    assert!(!clipboard::holds_own_copy());
}

fn powershell(script: &str) -> String {
    let args = ["-NoProfile", "-STA", "-Command", script];
    let output = Command::new("powershell").args(args).output().unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Past the test harness's capture, for what only a real system can tell.
fn report(line: &str) {
    let _ = writeln!(std::io::stderr(), "clipboard {line}");
}

#[test]
fn empty_write_empties_the_clipboard() {
    let _turn = serial();
    let unknown = Format {
        name: "mac:com.example".into(),
        data: b"x".to_vec(),
    };
    raw_set(&[(CF_UNICODETEXT, utf16z("theirs"))]);
    assert!(clipboard::write(&[unknown]).is_err());
    assert_eq!(read_capture().text(), Some("theirs"));

    clipboard::write(&[]).unwrap();
    assert_eq!(unsafe { CountClipboardFormats() }, 0);
    assert!(read().unwrap().is_none());
    assert!(!clipboard::holds_own_copy());
}

#[test]
fn only_the_copy_with_that_number_is_cleared() {
    let _turn = serial();
    raw_set(&[(CF_UNICODETEXT, utf16z("one"))]);
    let one = clipboard::change_number();
    raw_set(&[(CF_UNICODETEXT, utf16z("two"))]);
    for number in [one, 0, -1, i64::MAX] {
        assert!(!clipboard::clear_if_unchanged(number).unwrap(), "{number}");
    }
    assert_eq!(read_capture().text(), Some("two"));
    let two = clipboard::change_number();
    assert!(clipboard::clear_if_unchanged(two).unwrap());
    assert_eq!(unsafe { CountClipboardFormats() }, 0);
    assert_ne!(clipboard::change_number(), two);

    // The number that comes with a copy stays its own.
    raw_set(&[(CF_UNICODETEXT, utf16z("three"))]);
    let three = read().unwrap().unwrap().number;
    raw_set(&[(CF_UNICODETEXT, utf16z("four"))]);
    assert!(!clipboard::clear_if_unchanged(three).unwrap());
    let four = read().unwrap().unwrap().number;
    assert!(clipboard::clear_if_unchanged(four).unwrap());

    // What is delivered to us does not make it another copy.
    let _owner = Owner::promise(vec![(CF_UNICODETEXT, utf16z("promised"))]);
    let before = clipboard::change_number();
    assert_eq!(read_capture().text(), Some("promised"));
    assert!(clipboard::clear_if_unchanged(before).unwrap());
    assert_eq!(unsafe { CountClipboardFormats() }, 0);
}

#[test]
fn empty_clipboard_reads_as_none() {
    let _turn = serial();
    raw_set(&[]);
    assert!(read().unwrap().is_none());
}

#[test]
fn huge_format_is_kept_only_if_the_limit_allows_it() {
    let _turn = serial();
    let big = format_id("Hoardling Test Huge");
    raw_set(&[
        (CF_UNICODETEXT, utf16z("small")),
        (big, vec![7; (64 << 20) + 1]),
    ]);
    let copied = read().unwrap().unwrap();
    assert_eq!(names(&copied.capture), ["text/plain"]);
    assert_eq!(copied.too_large.len(), 1);
    assert_eq!(copied.too_large[0].format, "win:Hoardling Test Huge");
    assert!(copied.too_large[0].bytes > Some(64 << 20));

    let with = Fields {
        max_bytes: 65 << 20,
        ..Fields::default()
    };
    let copied = clipboard::read(&|_| Wanted::All, with).unwrap().unwrap();
    assert_eq!(copied.too_large, []);
    let huge = data(&copied.capture, "win:Hoardling Test Huge");
    assert!(huge.is_some_and(|huge| huge.len() > 64 << 20));
}

/// Another program that keeps the clipboard open for that long, or until the sender
/// is dropped.
fn hold_clipboard(time: Duration) -> (Sender<()>, JoinHandle<()>) {
    let (held_tx, held_rx) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let holder = thread::spawn(move || {
        let owner = owner_window();
        open_clipboard(Some(owner));
        held_tx.send(()).unwrap();
        let _ = released.recv_timeout(time);
        unsafe {
            CloseClipboard().unwrap();
            DestroyWindow(owner).unwrap();
        }
    });
    held_rx.recv().unwrap();
    (release, holder)
}

#[test]
fn a_clipboard_that_is_busy_for_a_moment_does_not_cost_the_copy() {
    let _turn = serial();
    raw_set(&[(CF_UNICODETEXT, utf16z("held"))]);
    let (_release, holder) = hold_clipboard(Duration::from_millis(600));
    assert_eq!(read_capture().text(), Some("held"));
    holder.join().unwrap();
}

#[test]
fn busy_clipboard_gives_up() {
    let _turn = serial();
    raw_set(&[(CF_UNICODETEXT, utf16z("held"))]);
    let (release, holder) = hold_clipboard(Duration::from_secs(20));

    let started = Instant::now();
    let result = read();
    let elapsed = started.elapsed();
    drop(release);
    holder.join().unwrap();

    assert!(matches!(result, Err(Error::Busy)), "got {result:?}");
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");

    // Giving up must not leave the reader stuck.
    assert!(read().unwrap().is_some());
}

#[test]
fn listener_reports_changes_until_dropped() {
    let _turn = serial();
    let count = Rc::new(Cell::new(0u32));
    let seen = Rc::clone(&count);
    let listener = Listener::new(Box::new(move || seen.set(seen.get() + 1))).unwrap();

    raw_set(&[(CF_UNICODETEXT, utf16z("one"))]);
    pump_until(|| count.get() > 0);
    assert!(count.get() > 0, "no change was reported");

    drop(listener);
    let before = count.get();
    raw_set(&[(CF_UNICODETEXT, utf16z("two"))]);
    pump_until(|| false);
    assert_eq!(count.get(), before);
}

#[test]
fn a_change_during_a_pause_is_not_reported_after_it() {
    let _turn = serial();
    let count = Rc::new(Cell::new(0u32));
    let seen = Rc::clone(&count);
    let platform = hoardling_sys::start(move |event| {
        if event == Event::ClipboardChanged {
            seen.set(seen.get() + 1);
        }
    })
    .unwrap();

    platform.set_paused(true).unwrap();
    raw_set(&[(CF_UNICODETEXT, utf16z("secret"))]);
    platform.set_paused(false).unwrap();
    pump_until(|| false);
    assert_eq!(count.get(), 0);

    raw_set(&[(CF_UNICODETEXT, utf16z("later"))]);
    pump_until(|| count.get() > 0);
    assert!(count.get() > 0, "no change was reported");
}

#[test]
fn a_callback_may_drop_the_listener() {
    struct Captured(Rc<Cell<bool>>);
    impl Drop for Captured {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    let _turn = serial();
    let dropped = Rc::new(Cell::new(false));
    let while_running = Rc::new(Cell::new(None));
    let slot = Rc::new(RefCell::new(None));
    let captured = (
        Captured(Rc::clone(&dropped)),
        Rc::clone(&while_running),
        Rc::clone(&slot),
    );
    let listener = Listener::new(Box::new(move || {
        let (captured, while_running, slot) = &captured;
        // Copies, so that a mistake does not make this test read freed memory.
        let (dropped, while_running) = (Rc::clone(&captured.0), Rc::clone(while_running));
        drop::<Option<Listener>>(slot.take());
        while_running.set(Some(dropped.get()));
    }));
    *slot.borrow_mut() = Some(listener.unwrap());

    raw_set(&[(CF_UNICODETEXT, utf16z("one"))]);
    pump_until(|| while_running.get().is_some());
    assert_eq!(while_running.get(), Some(false), "it was still running");
    assert!(dropped.get(), "nobody let go of it");
}

#[test]
fn copy_by_another_program_after_our_write_is_reported() {
    let _turn = serial();
    let count = Rc::new(Cell::new(0u32));
    let seen = Rc::clone(&count);
    let listener = Listener::new(Box::new(move || seen.set(seen.get() + 1))).unwrap();

    clipboard::write(&[text_format("ours")]).unwrap();
    raw_set(&[(CF_UNICODETEXT, utf16z("theirs"))]);
    pump_until(|| count.get() > 0);
    assert!(count.get() > 0, "no change was reported");
    drop(listener);

    assert_eq!(
        data(&read_capture(), "text/plain"),
        Some(b"theirs".as_slice())
    );
}

const TAKE: &str = "HOARDLING_TEST_TAKE";

/// Not a test of its own: the next one starts it as the program that pastes.
#[test]
fn taker() {
    if env::var_os(TAKE).is_none() {
        return;
    }
    open_clipboard(None);
    unsafe {
        GetClipboardData(CF_UNICODETEXT).unwrap();
        CloseClipboard().unwrap();
    }
}

/// The app takes every new number for a new copy.
#[test]
fn a_delivery_to_another_program_does_not_look_like_a_new_copy() {
    let _turn = serial();
    let count = Rc::new(Cell::new(0u32));
    let seen = Rc::clone(&count);
    let _listener = Listener::new(Box::new(move || seen.set(seen.get() + 1))).unwrap();
    // With the events since the last look.
    let look = || {
        let start = Instant::now();
        pump_until(|| start.elapsed() > Duration::from_millis(500));
        (clipboard::change_number(), count.take())
    };
    let mut is_the_same = true;
    for (promises_with_ole, takes_with_ole) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        raw_set(&[]);
        let goes_on = tempfile::NamedTempFile::new().unwrap();
        let (owner, program) = if promises_with_ole {
            let script = format!(
                "Add-Type -AssemblyName System.Windows.Forms; \
                 Add-Type -Namespace Test -Name Ole -MemberDefinition \
                 '[DllImport(\"ole32.dll\")] public static extern int OleFlushClipboard();'; \
                 [Windows.Forms.Clipboard]::SetDataObject('promised', $false); \
                 while (Test-Path '{}') {{ \
                 [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 10 }}; \
                 [Test.Ole]::OleFlushClipboard()",
                goes_on.path().display(),
            );
            (None, Some(thread::spawn(move || powershell(&script))))
        } else {
            let items = vec![(CF_UNICODETEXT, utf16z("promised"))];
            (Some(Owner::promise(items)), None)
        };
        let start = Instant::now();
        while unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
            assert!(start.elapsed() < Duration::from_secs(60), "no promise");
            thread::sleep(Duration::from_millis(10));
        }
        let (promised, _) = look();
        // Something else on this system could have taken it by now. OLE does not tell.
        let too_early = owner.as_ref().map(Owner::asked);

        if takes_with_ole {
            let text = powershell(
                "Add-Type -AssemblyName System.Windows.Forms; [Windows.Forms.Clipboard]::GetText()",
            );
            assert_eq!(text, "promised");
        } else {
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", "taker"])
                .env(TAKE, "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        let (taken, events) = look();

        // A program that wants its copy to outlive it delivers everything at its end.
        goes_on.close().unwrap();
        drop(owner);
        if let Some(program) = program {
            program.join().unwrap();
        }
        let (ended, last_events) = look();
        let left = read().map(|copied| copied.and_then(|c| c.capture.text().map(str::to_string)));
        let name = |is_ole| if is_ole { "OLE" } else { "Win32" };
        report(&format!(
            "number, promised with {} and taken with {}: {promised} promised (taken \
             before us: {too_early:?}), {taken} taken ({events} events), {ended} after the end ({last_events} events), \
             left: {left:?}",
            name(promises_with_ole),
            name(takes_with_ole),
        ));
        is_the_same &= (taken, events) == (promised, 0);
    }
    assert!(is_the_same, "a delivery changes the number or is told");
}

/// The owner and the formats, without asking for a text that is only promised.
fn describe(program: u32) -> String {
    let owner = unsafe { GetClipboardOwner() }.ok().map(|window| {
        let (mut class, mut process) = ([0; 64], 0);
        let len = unsafe { GetClassNameW(window, &mut class) } as usize;
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        let whose = match process {
            0 => "of nobody",
            id if id == program => "of the program",
            _ => "of another program",
        };
        format!("{} {whose}", String::from_utf16_lossy(&class[..len]))
    });
    let is_unfinished = clipboard::may_be_unfinished();
    open_clipboard(None);
    let mut formats = Vec::new();
    let mut id = 0;
    loop {
        id = unsafe { EnumClipboardFormats(id) };
        if id == 0 {
            break;
        }
        let mut name = [0; 64];
        let len = unsafe { GetClipboardFormatNameW(id, &mut name) } as usize;
        let name = String::from_utf16_lossy(&name[..len]);
        formats.push(match &*name {
            "" => id.to_string(),
            "DataObject" | "Ole Private Data" => match raw_data(id) {
                None => format!("{name} (no handle)"),
                Some(data) if data.iter().all(|byte| *byte == 0) => {
                    format!("{name} ({} bytes, all 0)", data.len())
                }
                Some(data) => format!("{name} ({} bytes)", data.len()),
            },
            _ => name,
        });
    }
    unsafe { CloseClipboard() }.unwrap();
    format!(
        "owner {}, unfinished {is_unfinished}, formats {}",
        owner.as_deref().unwrap_or("none"),
        formats.join(", ")
    )
}

/// `clipboard::delivered` goes by how far the number rises.
#[test]
fn a_delivery_can_be_told_from_a_new_copy() {
    let _turn = serial();
    let count = Rc::new(Cell::new(0u32));
    let seen = Rc::clone(&count);
    let _listener = Listener::new(Box::new(move || seen.set(seen.get() + 1))).unwrap();
    let pump_for = |time: Duration| {
        let start = Instant::now();
        pump_until(|| start.elapsed() > time);
    };
    let wait_for = |what: &str, done: &mut dyn FnMut() -> bool| {
        let start = Instant::now();
        while !done() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "still waiting: {what}"
            );
            pump_for(Duration::from_millis(20));
        }
        // For the events, and for the number of a program that has just ended.
        pump_for(Duration::from_millis(500));
    };
    let look = |case: &str, stage: &str, id: u32| {
        let number = clipboard::change_number();
        let delivered = clipboard::delivered();
        report(&format!(
            "OLE copy, {case}, {stage}: number {number}, delivered {delivered:?}, {} events, {}",
            count.take(),
            describe(id)
        ));
        (number, delivered)
    };
    let take = || {
        // A program that wants the text, and we ourselves, who want everything.
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "taker"])
            .env(TAKE, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        read().unwrap().unwrap();
    };
    let mut wrong = Vec::new();

    let copies = [
        ("a text", ole::text("promised", false)),
        ("all kinds", ole::all_kinds("promised", false)),
    ];
    for (kinds, copy) in &copies {
        for is_taken in [false, true] {
            for delivers in [true, false] {
                let case = format!("{kinds}, taken {is_taken}, delivers {delivers}");
                raw_set(&[]);
                let steps: &[&str] = if delivers {
                    &[copy, ole::DELIVER]
                } else {
                    &[copy]
                };
                let mut program = ole::Program::start(steps);
                let id = program.child.id();
                wait_for(&case, &mut || program.has_done_it());
                let (promised, _) = look(&case, "promised", id);
                if is_taken {
                    take();
                }
                let mut check = |stage: &str| {
                    let (number, delivered) = look(&case, stage, id);
                    if number != promised && delivered != Some((promised, number)) {
                        wrong.push(format!("{case}, {stage}"));
                    }
                };
                check("taken");
                if delivers {
                    program.go_on();
                    wait_for(&case, &mut || program.has_done_it());
                    check("delivered");
                }
                program.go_on();
                wait_for(&case, &mut || program.has_ended());
                check("ended");
            }
        }
    }

    // The same program copies once more.
    for (kinds, copy) in &copies {
        for is_first_delivered in [false, true] {
            for is_second_delivered in [false, true] {
                let case = format!(
                    "{kinds}, then one format, {is_first_delivered}, {is_second_delivered}"
                );
                raw_set(&[]);
                let second = ole::one_format(is_second_delivered);
                let first: &[&str] = if is_first_delivered {
                    &[copy, ole::DELIVER]
                } else {
                    &[copy]
                };
                let mut program = ole::Program::start(&[first, &[&*second, ole::DELIVER]].concat());
                let id = program.child.id();
                wait_for(&case, &mut || program.has_done_it());
                let (promised, _) = look(&case, "first", id);
                if is_first_delivered {
                    program.go_on();
                    wait_for(&case, &mut || program.has_done_it());
                }
                program.go_on();
                wait_for(&case, &mut || program.has_done_it());
                let (second, delivered) = look(&case, "second", id);
                if delivered.is_some_and(|(before, _)| before == promised)
                    || clipboard::same_since() <= promised
                {
                    wrong.push(case.clone());
                }
                program.go_on();
                wait_for(&case, &mut || program.has_done_it());
                let (number, delivered) = look(&case, "delivers at the end", id);
                if !is_second_delivered && delivered != Some((second, number)) {
                    wrong.push(format!("{case}, at the end"));
                }
            }
        }
    }

    // With nothing left to deliver.
    for (kinds, copy) in [
        ("a text", ole::text("at once", true)),
        ("all kinds", ole::all_kinds("at once", true)),
    ] {
        let case = format!("{kinds} at once");
        raw_set(&[]);
        let mut program = ole::Program::start(&[&copy, ole::DELIVER, ole::DELIVER]);
        let id = program.child.id();
        wait_for(&case, &mut || program.has_done_it());
        let (copied, _) = look(&case, "copied", id);
        let mut check = |stage: &str| {
            look(&case, stage, id);
            if clipboard::same_since() > copied {
                wrong.push(format!("{case}, {stage}"));
            }
        };
        for stage in ["delivers again", "and again"] {
            program.go_on();
            wait_for(&case, &mut || program.has_done_it());
            check(stage);
        }
        program.go_on();
        wait_for(&case, &mut || program.has_ended());
        check("ended");
    }

    // And another one without OLE, which has no window any more.
    raw_set(&[]);
    let mut program = ole::Program::start(&[&copies[0].1, ole::DELIVER]);
    let id = program.child.id();
    wait_for("the last one", &mut || program.has_done_it());
    raw_set(&[(CF_UNICODETEXT, utf16z("other"))]);
    if look("then another program", "copied", id).1.is_some() {
        wrong.push("another program".into());
    }
    program.go_on();
    wait_for("the last one", &mut || program.has_done_it());
    look("then another program", "the first one delivers", id);
    assert_eq!(wrong, [""; 0]);
}

#[test]
fn a_mark_that_is_added_later_is_not_the_same_copy() {
    let _turn = serial();
    let owner = owner_window();
    let add = |id| {
        open_clipboard(Some(owner));
        set_data(id, &utf16z("one"));
        unsafe { CloseClipboard() }.unwrap();
        clipboard::change_number()
    };
    let copy = || {
        open_clipboard(Some(owner));
        unsafe { EmptyClipboard() }.unwrap();
        set_data(CF_UNICODETEXT, &utf16z("one"));
        unsafe { CloseClipboard() }.unwrap();
        clipboard::change_number()
    };
    for mark in [
        "ExcludeClipboardContentFromMonitorProcessing",
        "Clipboard Viewer Ignore",
        "CanIncludeInClipboardHistory",
    ] {
        let copied = copy();
        let changed = add(format_id("Hoardling.Test"));
        assert_ne!(changed, copied);
        assert!(clipboard::same_since() <= copied, "{mark}");
        add(format_id(mark));
        assert!(clipboard::same_since() > changed, "{mark}");
    }
    let copied = copy();
    copy();
    assert!(clipboard::same_since() > copied, "copied again");
    let copied = copy();
    raw_set(&[]);
    assert!(clipboard::same_since() > copied, "emptied");
    unsafe { DestroyWindow(owner) }.unwrap();
}

// The previous owner gets a message when we empty the clipboard. Here it owns
// the clipboard but does not pump messages for a while.
#[test]
fn write_gives_up_on_an_owner_that_does_not_answer() {
    let _turn = serial();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let owner = thread::spawn(move || {
        let window = owner_window();
        open_clipboard(Some(window));
        unsafe {
            EmptyClipboard().unwrap();
            let _ = SetClipboardData(CF_UNICODETEXT, None);
            CloseClipboard().unwrap();
        }
        ready_tx.send(()).unwrap();
        let _ = release_rx.recv();
        pump_until(|| false);
        unsafe { DestroyWindow(window).unwrap() };
    });
    ready_rx.recv().unwrap();

    let started = Instant::now();
    let result = clipboard::write(&[text_format("late")]);
    let elapsed = started.elapsed();
    let is_untouched = unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_ok();
    release_tx.send(()).unwrap();
    owner.join().unwrap();

    match &result {
        Ok(()) => {}
        Err(Error::Busy) => assert!(is_untouched, "that is what this error says"),
        Err(Error::Os(message)) => assert!(message.contains("emptied"), "{message}"),
        other => panic!("{other:?}"),
    }
    report(&format!("a write that the owner holds up gives {result:?}"));
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    if result.is_err() {
        // The abandoned write must not put anything on the clipboard later.
        thread::sleep(Duration::from_millis(500));
        let own = format_id("Hoardling Own");
        assert!(raw_formats().iter().all(|(id, _)| *id != own));
    }
    // The slot is free again.
    clipboard::write(&[text_format("after")]).unwrap();
}

fn pump_until(done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut msg = MSG::default();
    while Instant::now() < deadline && !done() {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
}

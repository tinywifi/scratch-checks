#![cfg(target_os = "macos")]

// The pasteboard is shared by the whole login session, so run these with
// --test-threads=1 and do not copy anything while they run.

use hoardling_core::{App, Capture, Format, Seen, Source, Wanted};
use hoardling_sys::macos::clipboard::{self, Listener};
use hoardling_sys::{Copied, Error, Fields, TooLarge};
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardItem, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSDate, NSDictionary, NSRunLoop, NSString};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[path = "macos_clipboard/keep.rs"]
mod keep;

static SERIAL: Mutex<()> = Mutex::new(());

const PNG_2X2: [u8; 73] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72, 0xb6, 0x0d,
    0x24, 0x00, 0x00, 0x00, 0x10, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x0a, 0x21, 0x14, 0x00, 0x45, 0xcc, 0x07, 0xf9, 0x66, 0xcb, 0xff, 0x39, 0x00, 0x00, 0x00,
    0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn lock() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Puts items on the pasteboard the way another program would: no marker of ours.
fn copy_elsewhere(items: &[&[(&str, &[u8])]]) {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    let writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
        .iter()
        .map(|types| {
            let item = NSPasteboardItem::new();
            for (ty, data) in *types {
                item.setData_forType(&NSData::with_bytes(data), &NSString::from_str(ty));
            }
            ProtocolObject::from_retained(item)
        })
        .collect();
    assert!(pb.writeObjects(&NSArray::from_retained_slice(&writers)));
}

fn first_item_types() -> Vec<String> {
    let pb = NSPasteboard::generalPasteboard();
    let items = pb.pasteboardItems().expect("items");
    let first = items.firstObject().expect("first item");
    first.types().iter().map(|t| t.to_string()).collect()
}

fn read() -> Result<Option<Copied>, Error> {
    clipboard::read(&|_| Wanted::All, Fields::default())
}

fn read_capture() -> Capture {
    read().expect("read").expect("a capture").capture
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

fn spin(seconds: f64) {
    let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
    NSRunLoop::currentRunLoop().runUntilDate(&until);
}

fn png_to(file_type: NSBitmapImageFileType) -> Vec<u8> {
    let png = NSData::with_bytes(&PNG_2X2);
    let rep = NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &png).expect("decode png");
    let props = NSDictionary::<NSString, AnyObject>::new();
    // SAFETY: an empty property dictionary is valid for every file type.
    let out = unsafe { rep.representationUsingType_properties(file_type, &props) };
    out.expect("encode").to_vec()
}

#[test]
fn text_round_trip() {
    let _guard = lock();
    for text in [
        "caf\u{e9} \u{1f600} \u{65e5}\u{672c}\n\ttabs and lines",
        "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}",
        "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}, \u{457}\u{436}\u{430}\u{43a}",
        "5 \u{3bc}m and 5 \u{b5}m",
        "\u{feff}a\u{200b}b\u{200d}c\u{200e}d\u{2060}e\u{ad}f",
    ] {
        copy_elsewhere(&[&[("public.utf8-plain-text", text.as_bytes())]]);
        let capture = read_capture();
        assert_eq!(capture.text(), Some(text));
        assert_eq!(capture.formats.len(), 1);

        // What we write ourselves is not read back.
        clipboard::write(&capture.formats).expect("write");
        let ty = NSString::from_str("public.utf8-plain-text");
        let written = NSPasteboard::generalPasteboard().dataForType(&ty);
        assert_eq!(written.expect("text").to_vec(), text.as_bytes());
    }
}

#[test]
fn html_and_rtf_keep_their_names() {
    let _guard = lock();
    copy_elsewhere(&[&[
        ("public.utf8-plain-text", b"hi"),
        ("public.html", b"<b>hi</b>"),
        ("public.rtf", b"{\\rtf1 hi}"),
    ]]);
    let capture = read_capture();
    assert_eq!(data(&capture, "text/html"), Some(&b"<b>hi</b>"[..]));
    assert_eq!(data(&capture, "text/rtf"), Some(&b"{\\rtf1 hi}"[..]));
}

#[test]
fn image_round_trip() {
    let _guard = lock();
    copy_elsewhere(&[&[("public.png", &PNG_2X2)]]);
    let capture = read_capture();
    assert_eq!(data(&capture, "image/png"), Some(&PNG_2X2[..]));
}

#[test]
fn tiff_is_stored_as_png() {
    let _guard = lock();
    let tiff = png_to(NSBitmapImageFileType::TIFF);
    copy_elsewhere(&[&[("public.tiff", &tiff)]]);
    let capture = read_capture();
    let png = data(&capture, "image/png").expect("a png");
    assert_eq!(&png[..8], &PNG_2X2[..8]);
    assert!(data(&capture, "mac:public.tiff").is_none());
}

#[test]
fn one_image_format_is_stored() {
    let _guard = lock();
    let tiff = png_to(NSBitmapImageFileType::TIFF);
    let jpeg = png_to(NSBitmapImageFileType::JPEG);
    copy_elsewhere(&[&[
        ("public.jpeg", &jpeg),
        ("public.tiff", &tiff),
        ("public.png", &PNG_2X2),
    ]]);
    let capture = read_capture();
    assert_eq!(names(&capture), ["image/png"]);
    assert_eq!(data(&capture, "image/png"), Some(&PNG_2X2[..]));

    // A broken one makes room for the next best.
    copy_elsewhere(&[&[("public.png", b"broken"), ("public.tiff", &tiff)]]);
    let capture = read_capture();
    assert_eq!(names(&capture), ["image/png"]);
    let png = data(&capture, "image/png").expect("a png");
    assert_eq!(&png[..8], &PNG_2X2[..8]);

    copy_elsewhere(&[&[("public.jpeg", &jpeg)]]);
    assert_eq!(names(&read_capture()), ["mac:public.jpeg"]);
}

#[test]
fn broken_bitmap_is_skipped() {
    let _guard = lock();
    copy_elsewhere(&[&[
        ("public.png", b"broken"),
        ("public.tiff", b"broken too"),
        ("public.utf8-plain-text", b"hi"),
    ]]);
    let copied = read().expect("read").expect("a capture");
    assert_eq!(names(&copied.capture), ["text/plain"]);
    assert_eq!(copied.missing, ["image/png"]);

    // Nothing is left, and the person has to hear about it.
    copy_elsewhere(&[&[("public.png", b"broken")]]);
    assert!(matches!(read(), Err(Error::Os(_))));
}

#[test]
fn a_text_that_cannot_be_read_is_not_left_out_silently() {
    let _guard = lock();
    let big = vec![b'x'; (64 << 20) + 1];
    copy_elsewhere(&[
        &[("public.utf8-plain-text", b"one")],
        &[("public.utf8-plain-text", &big)],
    ]);
    assert!(matches!(read(), Err(Error::Os(_))));
}

#[test]
fn a_pattern_sees_the_other_texts_only_if_the_plain_one_shows_nothing() {
    let _guard = lock();
    let read = |text: &str| {
        copy_elsewhere(&[&[
            ("public.html", b"<b>hi</b>"),
            ("public.utf8-plain-text", text.as_bytes()),
        ]]);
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
        copied.capture
    };
    assert_eq!(names(&read("hi")), ["text/plain"]);
    let mut both = read("\u{fffc}");
    both.formats.sort_by(|a, b| b.name.cmp(&a.name));
    assert_eq!(names(&both), ["text/plain", "text/html"]);
}

#[test]
fn placeholder_copy_is_not_saved() {
    let _guard = lock();
    let placeholder = b"Retrieving data. Wait a few seconds and try to cut or copy again.";
    copy_elsewhere(&[&[("public.utf8-plain-text", placeholder)]]);
    assert_eq!(read().expect("read"), None);
    copy_elsewhere(&[&[("public.utf8-plain-text", b"A1")]]);
    assert_eq!(read_capture().text(), Some("A1"));
}

#[test]
fn a_private_copy_that_comes_while_the_rules_are_asked_is_not_read() {
    let _guard = lock();
    copy_elsewhere(&[&[("public.utf8-plain-text", b"first")]]);
    let asked = Cell::new(0);
    let want = |_: &_| {
        asked.set(asked.get() + 1);
        copy_elsewhere(&[&[
            ("public.utf8-plain-text", b"secret"),
            ("org.nspasteboard.ConcealedType", b""),
        ]]);
        Wanted::All
    };
    let read = clipboard::read(&want, Fields::default());
    assert_eq!(read.expect("read"), None);
    assert_eq!(asked.get(), 1);
}

#[test]
fn an_address_is_only_read_if_it_is_needed() {
    let _guard = lock();
    copy_elsewhere(&[&[
        ("public.utf8-plain-text", b"hi"),
        (
            "org.chromium.source-url",
            b"https://ann:secret@example.com/page",
        ),
    ]]);
    // It is no format either.
    assert_eq!(names(&read_capture()), ["text/plain"]);
    let address = |address| {
        // The address is not among the formats that are wanted here.
        let text_only = |_: &_| Wanted::Chosen {
            only: vec!["text/plain".to_string()],
            without: Vec::new(),
            judge: false,
        };
        let with = Fields {
            address,
            ..Fields::default()
        };
        let copied = clipboard::read(&text_only, with);
        let copied = copied.expect("read").expect("a capture");
        assert_eq!(names(&copied.capture), ["text/plain"]);
        copied.source.page_address
    };
    assert_eq!(address(false), Seen::Missing);
    assert!(address(true) == Seen::Text("https://example.com/page".to_string()));
}

#[test]
fn a_copy_from_another_device_has_no_app_of_this_one() {
    let _guard = lock();
    copy_elsewhere(&[&[
        ("public.utf8-plain-text", b"hi"),
        ("com.apple.is-remote-clipboard", b""),
    ]]);
    let copied = read().expect("read").expect("a capture");
    assert!(copied.source.remote);
    assert_eq!(copied.source.program, None);
    assert_eq!(copied.source.front, App::default());
    assert_eq!(names(&copied.capture), ["text/plain"]);
    assert!(copied.others.is_empty());
}

#[test]
fn files_round_trip() {
    let _guard = lock();
    copy_elsewhere(&[
        &[("public.file-url", b"file:///tmp/one.txt")],
        &[("public.file-url", b"file:///tmp/two%20words.txt")],
    ]);
    let capture = read_capture();
    let list = String::from_utf8(data(&capture, "text/uri-list").expect("uri list").to_vec())
        .expect("utf8");
    let urls: Vec<&str> = list.lines().collect();
    assert_eq!(urls, ["file:///tmp/one.txt", "file:///tmp/two%20words.txt"]);
}

#[test]
fn files_are_written_one_item_each() {
    let _guard = lock();
    let list = b"file:///tmp/one.txt\r\nfile:///tmp/two.txt\r\n";
    clipboard::write(&[Format {
        name: "text/uri-list".to_string(),
        data: list.to_vec(),
    }])
    .expect("write");
    let pb = NSPasteboard::generalPasteboard();
    assert_eq!(pb.pasteboardItems().expect("items").len(), 2);
}

#[test]
fn private_marker_is_skipped() {
    let _guard = lock();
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
    let text: (&str, &[u8]) = ("public.utf8-plain-text", b"secret");
    for marker in [
        "org.nspasteboard.ConcealedType",
        "org.nspasteboard.TransientType",
        "org.nspasteboard.AutoGeneratedType",
    ] {
        copy_elsewhere(&[&[text, (marker, b"")]]);
        assert_eq!(read(), None, "{marker}");
        let with = Fields {
            private: true,
            ..Fields::default()
        };
        let on_request = clipboard::read(&|_| Wanted::All, with).unwrap();
        let on_request = on_request.expect("the copy").capture;
        assert_eq!(on_request.text(), Some("secret"), "{marker}");
        for name in ["org.nspasteboard.source", "com.apple.is-remote-clipboard"] {
            copy_elsewhere(&[&[text, (marker, b""), (name, b"com.example.editor")]]);
            assert_eq!(read(), None, "{marker} with {name}");
        }
    }
}

#[test]
fn own_write_is_ignored() {
    let _guard = lock();
    clipboard::write(&[Format {
        name: "text/plain".to_string(),
        data: b"from us".to_vec(),
    }])
    .expect("write");
    let of_ours = |_: &Source| panic!("our own copy is not a private one");
    let read = clipboard::read(&of_ours, Fields::default());
    assert_eq!(read.expect("read"), None);
    assert!(first_item_types().contains(&"cc.tinywifi.hoardling.own".to_string()));
}

#[test]
fn a_field_of_ours_gets_our_own_and_private_texts() {
    let _guard = lock();
    clipboard::write(&[Format {
        name: "text/plain".to_string(),
        data: b"ours".to_vec(),
    }])
    .expect("write");
    assert_eq!(read().expect("read"), None);
    assert_eq!(clipboard::text(4).expect("text").as_deref(), Some("ours"));
    copy_elsewhere(&[&[
        ("public.utf8-plain-text", b"secret"),
        ("org.nspasteboard.ConcealedType", b""),
    ]]);
    assert_eq!(clipboard::text(6).expect("text").as_deref(), Some("secret"));
    assert!(clipboard::text(5).is_err());
    copy_elsewhere(&[&[("public.png", b"no text")]]);
    assert_eq!(clipboard::text(10).expect("text"), None);
}

#[test]
fn own_copy_is_known_from_a_private_one() {
    let _guard = lock();
    let text = Format {
        name: "text/plain".to_string(),
        data: b"ours".to_vec(),
    };
    clipboard::write(std::slice::from_ref(&text)).expect("write");
    assert!(clipboard::holds_own_copy());
    assert_eq!(read().expect("read"), None);
    assert!(clipboard::holds_own_copy());

    copy_elsewhere(&[&[
        ("public.utf8-plain-text", b"secret"),
        ("org.nspasteboard.ConcealedType", b""),
    ]]);
    assert_eq!(read().expect("read"), None);
    assert!(!clipboard::holds_own_copy());

    // Our mark alone, on what another app has put back.
    let marked: &[(&str, &[u8])] = &[("cc.tinywifi.hoardling.own", b"1")];
    copy_elsewhere(&[marked]);
    assert!(!clipboard::holds_own_copy());
}

#[test]
fn empty_write_empties_the_clipboard() {
    let _guard = lock();
    copy_elsewhere(&[&[("public.utf8-plain-text", b"theirs")]]);
    clipboard::write(&[]).expect("write");
    let types = NSPasteboard::generalPasteboard().types();
    assert!(types.is_none_or(|types| types.is_empty()));
    assert_eq!(read().expect("read"), None);
    assert!(!clipboard::holds_own_copy());
}

#[test]
fn only_the_copy_with_that_number_is_cleared() {
    let _guard = lock();
    copy_elsewhere(&[&[("public.utf8-plain-text", b"one")]]);
    let one = clipboard::change_number();
    copy_elsewhere(&[&[("public.utf8-plain-text", b"two")]]);
    assert!(!clipboard::clear_if_unchanged(one).expect("clear"));
    assert_eq!(read_capture().text(), Some("two"));

    // The number that comes with a copy stays its own.
    let copied = read().expect("read").expect("a capture");
    copy_elsewhere(&[&[("public.utf8-plain-text", b"three")]]);
    assert!(!clipboard::clear_if_unchanged(copied.number).expect("clear"));

    let two = read().expect("read").expect("a capture").number;
    assert!(clipboard::clear_if_unchanged(two).expect("clear"));
    let types = NSPasteboard::generalPasteboard().types();
    assert!(types.is_none_or(|types| types.is_empty()));
    assert_eq!(clipboard::change_number(), two + 1);
    assert!(!clipboard::holds_own_copy());
}

#[test]
fn written_formats_use_pasteboard_types() {
    let _guard = lock();
    let formats = [
        ("text/plain", &b"plain"[..]),
        ("text/html", b"<i>x</i>"),
        ("mac:com.example.custom", b"custom"),
        ("win:Something", b"not ours to write"),
    ]
    .map(|(name, data)| Format {
        name: name.to_string(),
        data: data.to_vec(),
    });
    clipboard::write(&formats).expect("write");
    let types = first_item_types();
    for want in [
        "public.utf8-plain-text",
        "public.html",
        "com.example.custom",
    ] {
        assert!(types.iter().any(|t| t == want), "{want} in {types:?}");
    }
    assert!(!types.iter().any(|t| t.contains("Something")));
}

#[test]
fn types_made_up_by_the_system_are_left_out() {
    let _guard = lock();
    copy_elsewhere(&[&[
        ("public.utf8-plain-text", b"hello"),
        ("NSStringPboardType", b"hello"),
        ("public.utf16-external-plain-text", b"h\0e\0"),
        ("com.example.mine", b"kept"),
    ]]);
    let capture = read_capture();
    let mut names: Vec<&str> = capture.formats.iter().map(|f| f.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["mac:com.example.mine", "text/plain"]);
}

#[test]
fn declared_source_app_is_used() {
    let _guard = lock();
    copy_elsewhere(&[&[
        ("public.utf8-plain-text", b"hello"),
        ("org.nspasteboard.source", b"com.example.editor"),
    ]]);
    let copied = read().expect("read").expect("a capture");
    assert_eq!(copied.source.path.as_deref(), Some("com.example.editor"));
    assert_eq!(copied.source.program, None);
    assert!(!copied.source.guessed);
    let capture = copied.capture;
    assert_eq!(capture.source_app.as_deref(), Some("com.example.editor"));
    assert!(capture.formats.iter().all(|f| !f.name.contains("source")));
}

#[test]
fn oversized_format_is_kept_only_if_the_limit_allows_it() {
    let _guard = lock();
    let big = vec![7u8; (64 << 20) + 1];
    copy_elsewhere(&[&[
        ("com.example.big", &big),
        ("public.utf8-plain-text", b"small"),
    ]]);
    let copied = read().expect("read").expect("a capture");
    assert_eq!(names(&copied.capture), ["text/plain"]);
    let too_large = |bytes| TooLarge {
        format: "mac:com.example.big".to_string(),
        bytes,
    };
    assert_eq!(copied.too_large, [too_large(Some(big.len()))]);

    let limited = |max_bytes| {
        let with = Fields {
            max_bytes,
            ..Fields::default()
        };
        let copied = clipboard::read(&|_| Wanted::All, with);
        copied.expect("read").expect("a capture")
    };
    // The text goes first and leaves no room.
    let copied = limited("small".len());
    assert_eq!(copied.capture.text(), Some("small"));
    assert_eq!(copied.too_large, [too_large(None)]);
    let copied = limited(65 << 20);
    assert_eq!(copied.too_large, []);
    let kept = data(&copied.capture, "mac:com.example.big");
    assert_eq!(kept.map(<[u8]>::len), Some(big.len()));
}

#[test]
fn listener_reports_foreign_changes_only() {
    let _guard = lock();
    let hits = Rc::new(Cell::new(0));
    let counter = hits.clone();
    let listener =
        Listener::new(Box::new(move || counter.set(counter.get() + 1))).expect("listener");

    copy_elsewhere(&[&[("public.utf8-plain-text", b"one")]]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while hits.get() == 0 && Instant::now() < deadline {
        spin(0.05);
    }
    assert_eq!(hits.get(), 1);

    clipboard::write(&[Format {
        name: "text/plain".to_string(),
        data: b"ours".to_vec(),
    }])
    .expect("write");
    spin(1.0);
    clipboard::write(&[]).expect("write");
    spin(1.0);
    assert_eq!(hits.get(), 1, "own write was reported");

    drop(listener);
    copy_elsewhere(&[&[("public.utf8-plain-text", b"two")]]);
    spin(1.0);
    assert_eq!(hits.get(), 1, "stopped listener still fired");
}

#[test]
fn a_callback_may_drop_the_listener() {
    struct Captured(Rc<Cell<bool>>);
    impl Drop for Captured {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    let _guard = lock();
    let dropped = Rc::new(Cell::new(false));
    let while_running = Rc::new(Cell::new(None));
    let slot = Rc::new(RefCell::new(None));
    let captured = (
        Captured(dropped.clone()),
        while_running.clone(),
        slot.clone(),
    );
    let listener = Listener::new(Box::new(move || {
        let (captured, while_running, slot) = &captured;
        // Copies, so that a mistake does not make this test read freed memory.
        let (dropped, while_running) = (captured.0.clone(), while_running.clone());
        drop::<Option<Listener>>(slot.take());
        while_running.set(Some(dropped.get()));
    }));
    *slot.borrow_mut() = Some(listener.expect("listener"));

    copy_elsewhere(&[&[("public.utf8-plain-text", b"one")]]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while while_running.get().is_none() && Instant::now() < deadline {
        spin(0.05);
    }
    assert_eq!(while_running.get(), Some(false), "it was still running");
}

#[test]
fn marker_on_a_later_item_skips_the_whole_clip() {
    let _guard = lock();
    copy_elsewhere(&[
        &[("public.file-url", b"file:///tmp/one.txt")],
        &[
            ("public.file-url", b"file:///tmp/two.txt"),
            ("org.nspasteboard.ConcealedType", b""),
        ],
    ]);
    assert_eq!(read().expect("read"), None);
}

#[test]
fn several_text_items_become_one_text() {
    let _guard = lock();
    copy_elsewhere(&[
        &[("public.utf8-plain-text", b"alpha")],
        &[("public.utf8-plain-text", b"beta")],
    ]);
    assert_eq!(read_capture().text(), Some("alpha\nbeta"));
}

#[test]
fn several_images_survive_a_write_back() {
    let _guard = lock();
    let mut second = PNG_2X2.to_vec();
    second.extend_from_slice(b"second");
    copy_elsewhere(&[&[("public.png", &PNG_2X2)], &[("public.png", &second)]]);
    let capture = read_capture();
    assert_eq!(data(&capture, "image/png"), Some(&PNG_2X2[..]));
    assert_eq!(data(&capture, "mac:public.png#2"), Some(&second[..]));

    clipboard::write(&capture.formats).expect("write");
    let pb = NSPasteboard::generalPasteboard();
    let items = pb.pasteboardItems().expect("items");
    assert_eq!(items.len(), 2);
    let png = NSString::from_str("public.png");
    let stored = items.iter().nth(1).and_then(|i| i.dataForType(&png));
    assert_eq!(stored.map(|d| d.to_vec()), Some(second));
}

#[test]
fn a_type_that_ends_like_an_item_number_is_not_taken_for_a_second_item() {
    let _guard = lock();
    // An item takes no such name, but the clipboard as a whole does.
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    for ty in ["public.utf8-plain-text", "com.example.page#2"] {
        let data = NSData::with_bytes(b"hi");
        assert!(pb.setData_forType(Some(&data), &NSString::from_str(ty)));
    }
    let capture = read_capture();
    let names = names(&capture);
    assert!(!names.contains(&"mac:com.example.page#2"), "{names:?}");
}

#[test]
fn gaps_between_the_items_of_a_clip_are_closed() {
    let _guard = lock();
    let formats = ["mac:com.example.a", "mac:com.example.a#3"].map(|name| Format {
        name: name.to_string(),
        data: name.as_bytes().to_vec(),
    });
    let ty = NSString::from_str("com.example.a");
    for formats in [&formats[..], &formats[1..]] {
        clipboard::write(formats).expect("write");
        let items = NSPasteboard::generalPasteboard().pasteboardItems();
        let items = items.expect("items");
        let data = items
            .iter()
            .map(|item| item.dataForType(&ty).expect("data").to_vec());
        let expected = formats.iter().map(|format| format.data.clone());
        assert!(data.eq(expected), "{} items", items.len());
    }
}

#[test]
fn a_copy_with_too_many_items_is_refused_aloud() {
    let _guard = lock();
    let file: &[(&str, &[u8])] = &[("public.file-url", b"file:///tmp/one.txt")];
    copy_elsewhere(&vec![file; 1025]);
    match read() {
        Err(Error::Os(message)) => assert!(message.contains("1024 items"), "{message}"),
        other => panic!("{other:?}"),
    }
    copy_elsewhere(&vec![file; 1024]);
    let capture = read_capture();
    assert_eq!(names(&capture), ["text/uri-list"]);
    assert_eq!(capture.formats[0].data.split(|b| *b == b'\n').count(), 1024);
}

#[test]
fn a_copy_right_after_our_write_is_reported() {
    let _guard = lock();
    let hits = Rc::new(Cell::new(0));
    let counter = hits.clone();
    let _listener =
        Listener::new(Box::new(move || counter.set(counter.get() + 1))).expect("listener");
    clipboard::write(&[Format {
        name: "text/plain".to_string(),
        data: b"ours".to_vec(),
    }])
    .expect("write");
    copy_elsewhere(&[&[("public.utf8-plain-text", b"theirs")]]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while hits.get() == 0 && Instant::now() < deadline {
        spin(0.05);
    }
    assert_eq!(hits.get(), 1);
}

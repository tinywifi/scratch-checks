use super::*;
use hoardling_core::Source;
use hoardling_sys::keep::{self, Content};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSURL;
use std::io::Write;

const TEXT: &str = "public.utf8-plain-text";
const OWN: &str = "cc.tinywifi.hoardling.own";
const CONCEALED: &str = "org.nspasteboard.ConcealedType";
const TRANSIENT: &str = "org.nspasteboard.TransientType";
const LIMIT: usize = 128 << 20;

type Items = Vec<Vec<(String, Vec<u8>)>>;

/// Every type of every item in its order, but for our mark.
fn everything() -> Items {
    let items = NSPasteboard::generalPasteboard().pasteboardItems();
    let items = items.expect("items");
    let parts = |item: &NSPasteboardItem| {
        let types = item.types().to_vec().into_iter();
        let types = types.filter(|ty| ty.to_string() != OWN);
        let part = |ty: Retained<NSString>| {
            let data = item.dataForType(&ty).map(|data| data.to_vec());
            (ty.to_string(), data.unwrap_or_default())
        };
        types.map(part).collect()
    };
    items.iter().map(|item| parts(&item)).collect()
}

/// The names as older programs see them.
fn all_names() -> Vec<String> {
    let types = NSPasteboard::generalPasteboard().types().expect("types");
    let names = types.iter().map(|ty| ty.to_string());
    names.filter(|name| name != OWN).collect()
}

fn text(text: &str) -> Format {
    Format {
        name: "text/plain".to_string(),
        data: text.as_bytes().to_vec(),
    }
}

fn something_else() {
    copy_elsewhere(&[&[(TEXT, b"something else")]]);
}

/// Names types without items, as older programs do.
fn declare(types: &[&str]) -> Retained<NSPasteboard> {
    let pb = NSPasteboard::generalPasteboard();
    let types: Vec<_> = types.iter().map(|ty| NSString::from_str(ty)).collect();
    // SAFETY: there is no owner, so nobody has to answer for it.
    unsafe { pb.declareTypes_owner(&NSArray::from_retained_slice(&types), None) };
    pb
}

fn report(line: &str) {
    let _ = writeln!(std::io::stderr(), "clipboard {line}");
}

/// Keeps what is there, replaces it and puts it back.
fn there_and_back() {
    let (before, names) = (everything(), all_names());
    let kept = keep::keep().expect("keep");
    let kept = kept.expect("nothing in it is refused");
    something_else();
    let number = keep::put_back(&kept).expect("put back");
    assert_eq!(number, clipboard::change_number());
    assert!(clipboard::holds_own_copy());
    assert_eq!(everything(), before);
    assert_eq!(all_names(), names);
}

#[test]
fn every_type_of_every_item_comes_back_with_the_same_bytes() {
    let _guard = lock();
    copy_elsewhere(&[&[(TEXT, "caf\u{e9} \u{1f600}\nsecond".as_bytes())]]);
    there_and_back();
    // It is ours now, and can be kept once more.
    there_and_back();

    copy_elsewhere(&[
        &[
            ("public.html", b"<b>hi</b>"),
            ("com.example.custom", &[0, 1, 2, 0, 255, 0]),
            (TEXT, b"hi"),
            ("public.rtf", b"{\\rtf1 hi}"),
            ("com.example.empty", b""),
            // What `read` never takes has to be there again as well.
            ("org.nspasteboard.source", b"com.example.editor"),
            ("org.chromium.source-url", b"https://example.com/"),
        ],
        &[("public.png", &PNG_2X2), ("public.tiff", b"II*\0")],
        &[("public.file-url", b"file:///tmp/two%20words.txt")],
    ]);
    there_and_back();
}

#[test]
fn files_and_old_types_come_back_under_all_their_names() {
    let _guard = lock();
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    let files = ["/tmp", "/usr"].map(|path| {
        let file = NSURL::fileURLWithPath(&NSString::from_str(path));
        ProtocolObject::<dyn NSPasteboardWriting>::from_retained(file)
    });
    assert!(pb.writeObjects(&NSArray::from_retained_slice(&files)));
    report(&format!("files have the types {:?}", all_names()));
    there_and_back();

    let old = "Hoardling Old Type";
    let pb = declare(&["NSStringPboardType", old]);
    let string = NSString::from_str("NSStringPboardType");
    assert!(pb.setString_forType(&NSString::from_str("old"), &string));
    let old = NSString::from_str(old);
    assert!(pb.setData_forType(Some(&NSData::with_bytes(b"\x01\x02")), &old));
    report(&format!("old types are {:?}", all_names()));
    there_and_back();
    let data = pb.dataForType(&old).map(|data| data.to_vec());
    assert_eq!(data.as_deref(), Some(&b"\x01\x02"[..]));
}

#[test]
fn an_empty_clipboard_comes_back_empty() {
    let _guard = lock();
    NSPasteboard::generalPasteboard().clearContents();
    let kept = keep::keep().expect("keep").expect("nothing to refuse");
    something_else();
    let number = keep::put_back(&kept).expect("put back");
    let types = NSPasteboard::generalPasteboard().types();
    assert!(types.is_none_or(|types| types.is_empty()));
    assert!(keep::same(number));
}

#[test]
fn what_cannot_be_put_back_is_refused_and_stays() {
    let _guard = lock();
    let refused = || {
        let number = clipboard::change_number();
        let kept = keep::keep().expect("keep");
        assert_eq!(clipboard::change_number(), number);
        kept.is_none()
    };
    for ty in [
        CONCEALED,
        TRANSIENT,
        "org.nspasteboard.AutoGeneratedType",
        "com.apple.pasteboard.promised-file-url",
        "com.apple.pasteboard.promised-file-content-type",
    ] {
        copy_elsewhere(&[&[(TEXT, b"secret"), (ty, b"public.png")]]);
        assert!(refused(), "{ty}");
        // On a later item it counts for all.
        copy_elsewhere(&[&[(TEXT, b"secret")], &[(TEXT, b"x"), (ty, b"public.png")]]);
        assert!(refused(), "{ty}");
    }
    let promise = "NSFilesPromisePboardType";
    let pb = declare(&[TEXT, promise]);
    let ty = NSString::from_str(TEXT);
    assert!(pb.setData_forType(Some(&NSData::with_bytes(b"hi")), &ty));
    report(&format!("a promised file has the types {:?}", all_names()));
    assert!(refused(), "{promise}");

    // Named, but the data never comes.
    let pb = declare(&[TEXT, "com.example.never"]);
    assert!(pb.setData_forType(Some(&NSData::with_bytes(b"hi")), &ty));
    assert!(refused());
}

#[test]
fn a_large_copy_is_kept_up_to_the_limit() {
    let _guard = lock();
    const PAGE: usize = 4096;
    let half = |seed: u8| -> Vec<u8> {
        let bytes = (0..LIMIT / 2 - PAGE).map(|at| (at / PAGE) as u8 ^ seed);
        bytes.collect()
    };
    let (one, two) = (half(1), half(2));
    copy_elsewhere(&[&[("com.example.one", &one)], &[("com.example.two", &two)]]);
    let started = Instant::now();
    let kept = keep::keep().expect("keep").expect("under the limit");
    something_else();
    keep::put_back(&kept).expect("put back");
    report(&format!(
        "keep and put_back of 128 MiB: {:?}",
        started.elapsed()
    ));
    let part = |ty: &str, data: &[u8]| vec![(ty.to_string(), data.to_vec())];
    let expected = vec![part("com.example.one", &one), part("com.example.two", &two)];
    assert!(everything() == expected, "the bytes are others");

    copy_elsewhere(&[
        &[("com.example.one", &one)],
        &[
            ("com.example.two", &two),
            ("com.example.more", &[1; 3 * PAGE]),
        ],
    ]);
    assert!(keep::keep().expect("keep").is_none());
}

#[test]
fn a_private_write_has_the_marks_and_keeps_them() {
    let _guard = lock();
    let marked = Format {
        name: "mac:org.nspasteboard.source".to_string(),
        data: b"com.example.editor".to_vec(),
    };
    let clip = [text("wiped"), marked];
    let number = keep::write_private(&clip).expect("write");
    assert_eq!(number, clipboard::change_number());
    let types = first_item_types();
    for mark in [CONCEALED, TRANSIENT, OWN] {
        assert!(types.iter().any(|ty| ty == mark), "{mark} in {types:?}");
    }
    assert!(!types.iter().any(|ty| ty.contains("source")), "{types:?}");
    assert!(clipboard::holds_own_copy());
    assert_eq!(read().expect("read"), None);
    // It is ours, so it is not refused, and it is as private as before.
    there_and_back();

    keep::write(&clip[..1]).expect("write");
    let types = first_item_types();
    let is_mark = |ty: &String| [CONCEALED, TRANSIENT].contains(&ty.as_str());
    assert!(!types.iter().any(is_mark), "{types:?}");
    keep::write_private(&[]).expect("write");
    let types = NSPasteboard::generalPasteboard().types();
    assert!(types.is_none_or(|types| types.is_empty()));
}

/// A clip can come from an imported file or from another computer.
#[test]
fn a_clip_of_types_that_are_never_read_is_not_written() {
    let _guard = lock();
    something_else();
    let number = clipboard::change_number();
    let unwanted = [
        "mac:org.nspasteboard.TransientType",
        "mac:cc.tinywifi.hoardling.own",
        "mac:public.file-url",
        "mac:NSFilenamesPboardType#2",
        "win:Something",
    ]
    .map(|name| Format {
        name: name.to_string(),
        data: b"file:///tmp/one.txt".to_vec(),
    });
    let write = clipboard::write(&unwanted);
    assert!(matches!(write, Err(Error::Os(_))), "{write:?}");
    assert!(keep::write(&unwanted).is_err());
    assert_eq!(clipboard::change_number(), number);

    let mut clip = unwanted.to_vec();
    clip.push(text("hi"));
    clipboard::write(&clip).expect("write");
    let items = everything();
    assert_eq!(items.len(), 1);
    let not_text = |(ty, _): &&(String, Vec<u8>)| !ty.contains("text");
    assert_eq!(items[0].iter().find(not_text), None);
}

#[test]
fn a_number_stands_for_one_copy() {
    let _guard = lock();
    assert!(keep::same(0));
    copy_elsewhere(&[&[(TEXT, b"one")]]);
    let one = clipboard::change_number();
    assert!(keep::same(one));
    something_else();
    for number in [one, -1, i64::MAX] {
        assert!(!keep::same(number), "{number}");
    }
}

/// As `paste::app_of` spells it.
fn front_app() -> Option<String> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    Some(app.bundleIdentifier()?.to_string())
}

fn take(want: &dyn Fn(&Source) -> Wanted) -> Result<keep::Taken, Error> {
    let with = Fields {
        max_bytes: 100,
        ..Fields::default()
    };
    keep::take(want, with)
}

#[test]
fn what_was_taken_says_why_there_is_no_content() {
    let _guard = lock();
    let front = front_app();
    report(&format!("the app in front is {front:?}"));
    let take = |wanted: Wanted| {
        let taken = take(&|_| wanted.clone()).expect("take");
        // The program is known in each of the cases.
        assert_eq!(taken.program, front);
        taken.content
    };
    copy_elsewhere(&[&[(TEXT, b"hi")]]);
    match take(Wanted::All) {
        Content::Copied(copied) => assert_eq!(copied.capture.text(), Some("hi")),
        other => panic!("{other:?}"),
    }
    let rule = String::new();
    let content = take(Wanted::Nothing { rule });
    assert!(matches!(content, Content::Private), "{content:?}");

    copy_elsewhere(&[&[(TEXT, b"secret"), (CONCEALED, b"")]]);
    let content = take(Wanted::All);
    assert!(matches!(content, Content::Private), "{content:?}");
    copy_elsewhere(&[&[("com.example.big", &[7; 200])]]);
    let content = take(Wanted::All);
    assert!(matches!(content, Content::TooLarge), "{content:?}");
    NSPasteboard::generalPasteboard().clearContents();
    let content = take(Wanted::All);
    assert!(matches!(content, Content::Nothing), "{content:?}");
}

#[test]
fn a_copy_that_changes_while_it_is_taken_is_busy() {
    let _guard = lock();
    copy_elsewhere(&[&[(TEXT, b"first")]]);
    let want = |_: &Source| {
        something_else();
        Wanted::All
    };
    let taken = take(&want);
    assert!(matches!(taken, Err(Error::Busy)), "{taken:?}");
}

#[test]
fn a_copy_is_taken_before_the_listener_has_seen_it() {
    let _guard = lock();
    let hits = Rc::new(Cell::new(0));
    let counter = hits.clone();
    let _listener =
        Listener::new(Box::new(move || counter.set(counter.get() + 1))).expect("listener");
    copy_elsewhere(&[&[(TEXT, b"seen")]]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while hits.get() == 0 && Instant::now() < deadline {
        spin(0.05);
    }
    copy_elsewhere(&[&[(TEXT, b"not seen yet")]]);
    assert_eq!(read().expect("read"), None);
    let taken = take(&|_| Wanted::All).expect("take");
    assert_eq!(taken.program, front_app());
    match taken.content {
        Content::Copied(copied) => assert_eq!(copied.capture.text(), Some("not seen yet")),
        other => panic!("{other:?}"),
    }
}

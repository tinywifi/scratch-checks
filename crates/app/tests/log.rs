//! In a program of its own, because the panic hook belongs to the whole process.

use hoardling::log;
use std::panic::catch_unwind;

#[test]
fn panic_entry_holds_no_clip_text() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: this is the only test in the program and nothing else runs yet.
    unsafe { std::env::set_var("HOARDLING_DATA", dir.path()) };
    log::watch_panics();
    assert!(log::recent().is_empty());
    log::note("start", "before the folder is known");
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    log::keep_in(&dir.path().join("kept"));

    let clip = String::from("correct horse battery staple");
    let copy = clip.clone();
    catch_unwind(move || panic!("cannot store {copy}")).unwrap_err();
    let copy = clip.clone();
    // The standard library quotes the text all by itself.
    catch_unwind(move || copy[..100].len()).unwrap_err();

    let file = std::fs::read_to_string(dir.path().join("kept").join("log.txt")).unwrap();
    let entries = log::recent();
    assert_eq!(file.lines().collect::<Vec<_>>(), entries);
    assert_eq!(entries.len(), 3);
    for entry in &entries[1..] {
        assert!(entry.contains("panic: "), "{entry}");
        assert!(entry.contains(file!()), "{entry}");
        for word in clip.split(' ') {
            assert!(!entry.contains(word), "{entry}");
        }
    }

    #[cfg(windows)]
    {
        use windows::Win32::System::ErrorReporting::{
            WER_FAULT_REPORTING_FLAG_NOHEAP, WerGetFlags,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let flags = unsafe { WerGetFlags(GetCurrentProcess()) }.unwrap();
        assert_ne!(flags.0 & WER_FAULT_REPORTING_FLAG_NOHEAP.0, 0);
    }
}

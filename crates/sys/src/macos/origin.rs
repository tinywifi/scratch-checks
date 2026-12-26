// Which app a copy came from, the title of its window, and the address of a page.

use hoardling_core::{App, Seen, Source};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSPasteboard, NSRunningApplication, NSWorkspace};
use objc2_application_services::{AXError, AXIsProcessTrusted, AXUIElement};
use objc2_core_foundation::{CFRetained, CFString, CFType};
use objc2_foundation::{
    NSData, NSDictionary, NSPropertyListReadOptions, NSPropertyListSerialization, NSString,
};
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::clipboard::change_count;
use super::front::{Watch, watch};
use crate::clipboard::wait;
use crate::origin::{Front, clean_title, page_address, settle};

/// Chrome and the browsers built on it.
pub(super) const CHROMIUM_ADDRESS: &str = "org.chromium.source-url";
/// Safari. The archive holds the copied part and the address of its page.
const WEB_ARCHIVE: &str = "com.apple.webarchive";
/// How long a hung app can hold us up.
const TITLE_WAIT: Duration = Duration::from_millis(100);
/// How long after the look a title can still pass for that of the copy.
const TITLE_AGE: Duration = Duration::from_millis(500);
/// Longer than the listener can take to notice a copy.
const NOTICE_WAIT: Duration = Duration::from_millis(400);

/// The app in front at the last poll of the clipboard, and those that came to the
/// front after it.
static FRONTS: Mutex<Vec<App>> = Mutex::new(Vec::new());
/// What the listener saw at the last change, for a read that gets to it later.
static LAST: Mutex<Option<Look>> = Mutex::new(None);

fn locked<T>(slot: &'static Mutex<T>) -> MutexGuard<'static, T> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the system tells about a copy when it is noticed.
#[derive(Clone)]
struct Look {
    count: isize,
    at: Instant,
    front: Option<Running>,
    /// macOS says nothing at the moment of a copy, so these can have made it too.
    earlier: Vec<App>,
}

#[derive(Clone)]
struct Running {
    pid: i32,
    app: App,
}

/// Remembers every app that comes to the front between two polls. Only the main
/// thread can do that.
pub(super) fn watch_fronts() -> Option<Watch> {
    watch(Box::new(|app| locked(&FRONTS).push(app))).ok()
}

/// Call this at every poll that finds no copy.
pub(super) fn forget_earlier_fronts() {
    let mut fronts = locked(&FRONTS);
    let earlier = fronts.len().saturating_sub(1);
    fronts.drain(..earlier);
}

/// Call this on the main thread as soon as the clipboard changes, before focus
/// moves on. It never waits for another app.
pub(super) fn remember_source() {
    let look = autoreleasepool(|_| look(NSPasteboard::generalPasteboard().changeCount()));
    forget_earlier_fronts();
    *locked(&LAST) = Some(look);
}

fn look(count: isize) -> Look {
    Look {
        count,
        at: Instant::now(),
        front: NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|app| describe(&app)),
        earlier: locked(&FRONTS).clone(),
    }
}

pub(super) fn forget_source() {
    locked(&FRONTS).clear();
    *locked(&LAST) = None;
}

/// Where the copy with this change count can have come from, the likeliest first
/// and without the address of a page. `declared` is the identifier that the app
/// itself left with the copy, and without one all of these are guesses.
///
/// Meant for the worker thread: it waits up to 100 ms for the apps to give their
/// titles, and only asks for them if we already have the Accessibility permission.
///
/// Somebody who reads without an event can be faster than the listener, and so can
/// be the notice that another app has come to the front. So this waits for the
/// listener, and gives `None` if it does not see this copy.
pub(super) fn sources(count: isize, declared: Option<String>, title: bool) -> Option<Vec<Source>> {
    let is_unseen = |last: &Option<Look>| last.as_ref().is_some_and(|look| look.count != count);
    wait(NOTICE_WAIT, || {
        is_unseen(&locked(&LAST)) && change_count() == count
    });
    let last = locked(&LAST).clone();
    if is_unseen(&last) {
        return None;
    }
    let look = last.unwrap_or_else(|| Look {
        count,
        at: Instant::now(),
        front: None,
        earlier: locked(&FRONTS).clone(),
    });
    Some(look.sources(declared, title))
}

/// `sources` for a copy that was made a moment ago. If the listener has not seen it
/// yet, the app that is in front by now stands in.
pub(super) fn sources_now(count: isize, declared: Option<String>, title: bool) -> Vec<Source> {
    let last = locked(&LAST).clone().filter(|look| look.count == count);
    last.unwrap_or_else(|| look(count)).sources(declared, title)
}

impl Look {
    fn sources(self, declared: Option<String>, title: bool) -> Vec<Source> {
        // By now the window can show another page or be closed.
        let is_late = self.at.elapsed() > TITLE_AGE;
        let until = Instant::now() + if is_late { Duration::ZERO } else { TITLE_WAIT };
        let title_of = |pid: Option<i32>| match pid {
            _ if !title => Seen::Missing,
            Some(pid) => title_of(pid, until),
            None => Seen::Unreadable,
        };
        let own = describe(&NSRunningApplication::currentApplication());
        let mut fronts: Vec<(Option<i32>, App)> = Vec::new();
        let earlier = self.earlier.into_iter().rev().map(|app| (None, app));
        let now = self.front.map(|front| (Some(front.pid), front.app));
        for (pid, app) in now.into_iter().chain(earlier) {
            if fronts.iter().all(|(_, known)| *known != app) {
                let pid = pid.or_else(|| Some(running(app.path.as_deref()?)?.pid));
                fronts.push((pid, app));
            }
        }
        // We mark what we write, so it was another one if there was any.
        let is_own = |pid: Option<i32>| pid == Some(own.pid);
        if fronts.iter().any(|(pid, _)| !is_own(*pid)) {
            fronts.retain(|(pid, _)| !is_own(*pid));
        }

        let owner = declared.map(|id| {
            let in_front = fronts
                .iter()
                .find(|(_, app)| app.path.as_ref() == Some(&id));
            let in_front = in_front.cloned();
            let running = || running(&id).map(|found| (Some(found.pid), found.app));
            match in_front.or_else(running) {
                Some((pid, app)) => (app, title_of(pid)),
                None => (installed(id), Seen::Missing),
            }
        });
        let is_titled = owner
            .as_ref()
            .is_some_and(|(_, title)| *title != Seen::Missing);
        if fronts.is_empty() {
            return vec![settle(owner, Front::Unknown, title)];
        }
        let sources = fronts.into_iter().map(|(pid, app)| {
            let front = if is_own(pid) {
                Front::Own(app)
            } else {
                let title = if is_titled {
                    Seen::Missing
                } else {
                    title_of(pid)
                };
                Front::Other(app, title)
            };
            settle(owner.clone(), front, title)
        });
        sources.collect()
    }
}

/// The source of what was copied on the user's iPhone, iPad or another Mac. The
/// apps and windows of this one have nothing to do with it.
pub(super) fn remote_source(declared: Option<String>) -> Source {
    let app = declared.map(installed).unwrap_or_default();
    Source {
        remote: true,
        ..settle(Some((app, Seen::Missing)), Front::Unknown, false)
    }
}

fn describe(app: &NSRunningApplication) -> Running {
    Running {
        pid: app.processIdentifier(),
        app: App {
            program: app.localizedName().map(|name| name.to_string()),
            path: app.bundleIdentifier().map(|id| id.to_string()),
        },
    }
}

fn running(id: &str) -> Option<Running> {
    let apps =
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(id));
    apps.firstObject().map(|app| describe(&app))
}

/// An app that is not running, under the name of its file if it is installed.
fn installed(id: String) -> App {
    let workspace = NSWorkspace::sharedWorkspace();
    let file = workspace.URLForApplicationWithBundleIdentifier(&NSString::from_str(&id));
    let name = file.and_then(|file| file.URLByDeletingPathExtension()?.lastPathComponent());
    App {
        program: name.map(|name| name.to_string()),
        path: Some(id),
    }
}

/// Title of the app's window that has the keyboard. The app itself has to
/// answer, so this gives up at `until`.
fn title_of(pid: i32, until: Instant) -> Seen {
    // SAFETY: a plain query, which never makes the system ask the user.
    if !unsafe { AXIsProcessTrusted() } {
        return Seen::NotAllowed;
    }
    // SAFETY: any process id is allowed.
    let app = unsafe { AXUIElement::new_application(pid) };
    let title = attribute(&app, "AXFocusedWindow", until).and_then(|window| {
        let window = window.downcast::<AXUIElement>();
        attribute(&*window.map_err(|_| Seen::Unreadable)?, "AXTitle", until)
    });
    match title {
        Ok(title) => title
            .downcast_ref::<CFString>()
            .map_or(Seen::Unreadable, |title| clean_title(&title.to_string())),
        Err(seen) => seen,
    }
}

fn attribute(
    element: &AXUIElement,
    name: &'static str,
    until: Instant,
) -> Result<CFRetained<CFType>, Seen> {
    // A limit of zero would bring back the system's own, which is seconds long.
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(Seen::Unreadable);
    }
    let mut value: *const CFType = null();
    // SAFETY: `value` outlives the call, and a value that was copied for us is
    // ours to release.
    unsafe {
        let mut got = element.set_messaging_timeout(left.as_secs_f32());
        if got == AXError::Success {
            let name = CFString::from_static_str(name);
            got = element.copy_attribute_value(&name, NonNull::from(&mut value));
        }
        if got != AXError::Success {
            return Err(meaning(got));
        }
        let value = NonNull::new(value.cast_mut()).ok_or(Seen::Unreadable)?;
        Ok(CFRetained::from_raw(value))
    }
}

/// Only two of the errors say that there is no such window or title. The others
/// tell of an app that did not answer in time, that has quit or that answers no
/// such questions, and it may well show a title.
fn meaning(error: AXError) -> Seen {
    match error {
        AXError::NoValue | AXError::AttributeUnsupported => Seen::Missing,
        AXError::APIDisabled => Seen::NotAllowed,
        _ => Seen::Unreadable,
    }
}

/// The address of the page that was copied from. `data` gives `None` for a type
/// that the copy does not have, and `Some(None)` for one that cannot be read.
pub(super) fn address(mut data: impl FnMut(&str) -> Option<Option<Vec<u8>>>) -> Seen {
    let mut read = |ty: &str, address_in: fn(&[u8]) -> Seen| match data(ty) {
        Some(Some(data)) => address_in(&data),
        Some(None) => Seen::Unreadable,
        None => Seen::Missing,
    };
    let told = read(CHROMIUM_ADDRESS, |data| {
        page_address(&String::from_utf8_lossy(data))
    });
    if told != Seen::Missing {
        return told;
    }
    read(WEB_ARCHIVE, archive_address)
}

fn archive_address(archive: &[u8]) -> Seen {
    let resource = |key: &str, of: &NSDictionary| of.objectForKey(&NSString::from_str(key));
    // SAFETY: the format is not asked for, so its pointer may be null.
    let archive = unsafe {
        NSPropertyListSerialization::propertyListWithData_options_format_error(
            &NSData::with_bytes(archive),
            NSPropertyListReadOptions::Immutable,
            null_mut(),
        )
    };
    let Some(archive) = archive
        .ok()
        .and_then(|it| it.downcast::<NSDictionary>().ok())
    else {
        return Seen::Unreadable;
    };
    let Some(page) = resource("WebMainResource", &archive) else {
        return Seen::Missing;
    };
    let Ok(page) = page.downcast::<NSDictionary>() else {
        return Seen::Unreadable;
    };
    let Some(address) = resource("WebResourceURL", &page) else {
        return Seen::Missing;
    };
    let address = address.downcast::<NSString>();
    address.map_or(Seen::Unreadable, |address| {
        page_address(&address.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::Command;

    const FINDER: &str = "com.apple.finder";

    fn archive(address: &str) -> Vec<u8> {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <plist version=\"1.0\"><dict><key>WebMainResource</key><dict>\
             <key>WebResourceData</key><data>aGk=</data>\
             <key>WebResourceURL</key><string>{address}</string>\
             </dict></dict></plist>"
        )
        .into_bytes()
    }

    fn app(name: &str) -> App {
        App {
            program: Some(name.to_string()),
            path: Some(format!("com.example.{}", name.to_lowercase())),
        }
    }

    /// As if the editor was in front when the clipboard changed.
    fn editor(earlier: &[&str]) -> Look {
        Look {
            count: 0,
            at: Instant::now(),
            front: Some(Running {
                // Process 1 always runs and never has a window.
                pid: 1,
                app: app("Editor"),
            }),
            earlier: earlier.iter().map(|name| app(name)).collect(),
        }
    }

    fn only(sources: Vec<Source>) -> Source {
        assert_eq!(sources.len(), 1);
        sources.into_iter().next().unwrap()
    }

    #[test]
    fn without_a_declared_owner_the_app_in_front_is_a_guess() {
        let source = only(editor(&["Editor"]).sources(None, false));
        assert_eq!(source.program.as_deref(), Some("Editor"));
        assert_eq!(source.path.as_deref(), Some("com.example.editor"));
        assert_eq!(source.front, app("Editor"));
        assert!(source.guessed);
    }

    #[test]
    fn owner_wins_over_the_window_in_front() {
        let source = only(editor(&[]).sources(Some(FINDER.to_string()), false));
        assert_eq!(source.program.as_deref(), Some("Finder"));
        assert_eq!(source.path.as_deref(), Some(FINDER));
        assert_eq!(source.front, app("Editor"));
        assert!(!source.guessed);

        let id = "com.example.editor".to_string();
        let source = only(editor(&[]).sources(Some(id), false));
        assert_eq!(source.program.as_deref(), Some("Editor"));
        assert!(!source.guessed);
    }

    #[test]
    fn an_owner_that_is_not_running_is_looked_up() {
        for (id, name) in [
            ("com.apple.Chess", Some("Chess")),
            ("com.example.dictation", None),
        ] {
            let source = only(editor(&[]).sources(Some(id.to_string()), false));
            assert_eq!(source.program.as_deref(), name);
            assert_eq!(source.path.as_deref(), Some(id));
            assert!(!source.guessed);
        }
    }

    #[test]
    fn every_app_in_front_since_the_last_poll_can_be_the_source() {
        let earlier = ["Mail", "Vault", "Mail", "Editor"];
        let sources = editor(&earlier).sources(None, false);
        let names = |sources: &[Source]| -> Vec<Option<String>> {
            sources
                .iter()
                .map(|source| source.program.clone())
                .collect()
        };
        let all = ["Editor", "Mail", "Vault"].map(|name| Some(name.to_string()));
        assert_eq!(names(&sources), all);
        assert!(sources.iter().all(|source| source.guessed));

        // With an owner it is only the app in front that is not certain.
        let sources = editor(&["Mail"]).sources(Some(FINDER.to_string()), false);
        assert_eq!(
            names(&sources),
            [Some("Finder".to_string()), Some("Finder".to_string())]
        );
        assert_eq!(sources[1].front, app("Mail"));
    }

    #[test]
    fn hoardling_in_front_does_not_tell_who_made_the_copy() {
        let own = describe(&NSRunningApplication::currentApplication());
        let look = |earlier| Look {
            front: Some(own.clone()),
            ..editor(earlier)
        };
        let source = only(look(&[]).sources(None, true));
        assert_eq!((source.program, source.path), (None, None));
        assert_eq!(source.front, App::default());
        assert_eq!(source.window_title, Seen::Unreadable);
        assert!(!source.guessed);

        let source = only(look(&["Mail"]).sources(None, false));
        assert_eq!(source.program.as_deref(), Some("Mail"));
        assert!(source.guessed);
    }

    #[test]
    fn a_copy_that_the_listener_has_not_seen_is_left_for_its_event() {
        *locked(&LAST) = Some(editor(&[]));
        let editor = only(sources(0, None, false).unwrap());
        assert_eq!(editor.front, app("Editor"));
        assert!(sources(1, None, true).is_none());

        // Nobody listens, so there is no event to wait for.
        forget_source();
        let unknown = only(sources(1, None, true).unwrap());
        assert_eq!((unknown.program, unknown.front), (None, App::default()));
        assert_eq!(unknown.window_title, Seen::Unreadable);
    }

    #[test]
    fn a_copy_from_another_device_is_not_given_to_the_app_in_front() {
        let source = remote_source(None);
        assert_eq!((source.program, source.path), (None, None));
        assert_eq!(source.front, App::default());
        assert_eq!(source.window_title, Seen::Missing);
        assert!(source.remote && !source.guessed);
        let source = remote_source(Some("com.apple.Chess".to_string()));
        assert_eq!(source.program.as_deref(), Some("Chess"));
    }

    #[test]
    fn title_is_not_read_without_a_need() {
        // Process 1 gives none, whether we are allowed to ask it or not.
        let title = |wanted| only(editor(&[]).sources(None, wanted)).window_title;
        assert_eq!(title(false), Seen::Missing);
        assert_ne!(title(true), Seen::Missing);
    }

    #[test]
    fn only_an_app_that_says_so_has_no_title() {
        for (error, seen) in [
            (AXError::NoValue, Seen::Missing),
            (AXError::AttributeUnsupported, Seen::Missing),
            (AXError::APIDisabled, Seen::NotAllowed),
            (AXError::CannotComplete, Seen::Unreadable),
            (AXError::NotImplemented, Seen::Unreadable),
            (AXError::InvalidUIElement, Seen::Unreadable),
            (AXError::Failure, Seen::Unreadable),
        ] {
            assert_eq!(meaning(error), seen, "{error:?}");
        }
    }

    #[test]
    fn the_address_comes_from_chrome_or_from_a_web_archive() {
        let of = |ty: &'static str, data: Option<&[u8]>| {
            address(|asked| (asked == ty).then(|| data.map(<[u8]>::to_vec)))
        };
        let page = Seen::Text("https://example.com/page".to_string());
        let secret = "https://ann:secret@example.com/page";
        assert!(of(CHROMIUM_ADDRESS, Some(secret.as_bytes())) == page);
        assert!(of(WEB_ARCHIVE, Some(&archive(secret))) == page);
        assert_eq!(
            of(WEB_ARCHIVE, Some(&archive("about:blank"))),
            Seen::Missing
        );
        assert_eq!(
            of("public.url", Some(b"https://example.com/link")),
            Seen::Missing
        );
        for ty in [CHROMIUM_ADDRESS, WEB_ARCHIVE] {
            assert_eq!(of(ty, None), Seen::Unreadable);
        }
    }

    #[test]
    fn a_broken_web_archive_does_not_pass_for_one_without_an_address() {
        for (bytes, seen) in [
            (&b""[..], Seen::Unreadable),
            (b"bplist00\xff\xff", Seen::Unreadable),
            (b"<plist version=\"1.0\"><array/></plist>", Seen::Unreadable),
            (b"<plist version=\"1.0\"><dict/></plist>", Seen::Missing),
            (
                b"<plist version=\"1.0\"><dict><key>WebMainResource</key><string>x</string></dict></plist>",
                Seen::Unreadable,
            ),
        ] {
            assert_eq!(archive_address(bytes), seen);
        }
    }

    #[test]
    fn the_title_is_that_of_the_right_app_and_a_hung_app_costs_a_moment() {
        // Past the test harness's capture, since what this can check depends on
        // whether the machine gives it the permission.
        let report = |line: String| {
            let _ = writeln!(std::io::stderr(), "window titles: {line}");
        };
        let ask = |pid| title_of(pid, Instant::now() + TITLE_WAIT);
        let title_after = |pid, age| {
            let look = Look {
                at: Instant::now().checked_sub(age).unwrap(),
                front: Some(Running {
                    pid,
                    app: app("TextEdit"),
                }),
                ..editor(&[])
            };
            only(look.sources(None, true)).window_title
        };
        let late = 2 * TITLE_AGE;
        if !unsafe { AXIsProcessTrusted() } {
            report("no permission".to_string());
            let finder = running(FINDER).unwrap().pid;
            assert_eq!(ask(finder), Seen::NotAllowed);
            assert_eq!(title_after(finder, late), Seen::NotAllowed);
            return;
        }

        let newest = || {
            let found = Command::new("pgrep").args(["-nx", "TextEdit"]).output();
            let found = String::from_utf8(found.unwrap().stdout).unwrap();
            found.trim().parse::<i32>().ok()
        };
        let before = newest();
        let file = std::env::temp_dir().join("hoardling-origin.txt");
        std::fs::write(&file, "hi").unwrap();
        let opened = Command::new("open")
            .args(["-nF", "-a", "TextEdit"])
            .arg(&file)
            .status();
        assert!(opened.unwrap().success());

        let deadline = Instant::now() + Duration::from_secs(30);
        let mut found = None;
        while found.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            found = newest()
                .filter(|pid| Some(*pid) != before)
                .and_then(|pid| match ask(pid) {
                    Seen::Text(title) => Some((pid, title)),
                    _ => None,
                });
        }
        let Some((pid, title)) = found else {
            panic!("TextEdit showed no title, process {:?}", newest());
        };
        let in_time = title_after(pid, Duration::ZERO);
        let too_late = title_after(pid, late);
        unsafe { libc::kill(pid, libc::SIGSTOP) };
        let start = Instant::now();
        let hung = ask(pid);
        let took = start.elapsed();
        unsafe { libc::kill(pid, libc::SIGKILL) };
        let _ = std::fs::remove_file(&file);
        report(format!("{title:?}, and {took:?} for a stopped app"));
        assert!(title.starts_with("hoardling-origin"), "{title}");
        assert!(matches!(in_time, Seen::Text(_)));
        assert_eq!(too_late, Seen::Unreadable);
        assert_eq!(hung, Seen::Unreadable);
        assert!(took < Duration::from_millis(300), "took {took:?}");
    }
}

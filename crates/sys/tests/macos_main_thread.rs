//! Hotkeys, the notice, the watch for waking and promised clipboard data only work
//! on the main thread, which the test harness never gives to a test. So this is a
//! program of its own.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    macos::main();
}

#[cfg(target_os = "macos")]
mod macos {
    use hoardling_core::{Format, Source, Wanted};
    use hoardling_sys::macos::clipboard::{self, Listener};
    use hoardling_sys::shell::Shell;
    use hoardling_sys::{
        Copied, Error, Event, Fields, HotkeyProblem, contrast, keep, notice, session_end, wake,
    };
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{AnyThread, MainThreadMarker, define_class, msg_send};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSApplicationWillTerminateNotification,
        NSEventMask, NSEventTrackingRunLoopMode, NSPasteboard, NSPasteboardItem,
        NSPasteboardItemDataProvider, NSPasteboardType, NSPasteboardTypeString,
        NSPasteboardWriting, NSRunningApplication, NSStatusWindowLevel, NSWorkspace,
        NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification, NSWorkspaceApplicationKey,
        NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidWakeNotification,
    };
    use objc2_foundation::{
        NSArray, NSData, NSDate, NSDefaultRunLoopMode, NSDictionary, NSNotificationCenter,
        NSRunLoopMode, NSString,
    };
    use std::cell::{Cell, RefCell};
    use std::io::{self, BufRead, BufReader, Write};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    const PROMISE: &str = "HOARDLING_TEST_PROMISE";
    /// Instead of keeping the promise.
    const NEVER: &str = "never";
    const HANGS: &str = "hangs";
    const COPY_ALWAYS: &str = "HOARDLING_TEST_COPY_ALWAYS";
    const COPY_SLOWLY: &str = "HOARDLING_TEST_COPY_SLOWLY";
    const TEXT: &str = "public.utf8-plain-text";
    const MARK: &str = "org.nspasteboard.ConcealedType";
    const OTHER_TYPES: [&str; 3] = ["public.html", "public.png", "org.chromium.source-url"];

    type Test = fn(&NSApplication);

    pub fn main() {
        if std::env::var_os(PROMISE).is_some() {
            promise();
        }
        if std::env::var_os(COPY_ALWAYS).is_some() {
            copy_always();
        }
        if let Ok(pause) = std::env::var(COPY_SLOWLY) {
            copy_slowly(pause.parse().unwrap());
        }
        let mtm = MainThreadMarker::new().unwrap();
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();
        run(&app, Duration::from_millis(200));

        let tests: [(&str, Test); 16] = [
            ("hotkeys_are_registered_again", hotkeys_are_registered_again),
            (
                "notice_leaves_the_focus_alone",
                notice_leaves_the_focus_alone,
            ),
            (
                "waking_is_reported_until_the_watch_is_dropped",
                waking_is_reported_until_the_watch_is_dropped,
            ),
            (
                "unread_formats_are_never_requested",
                unread_formats_are_never_requested,
            ),
            (
                "a_promise_that_is_not_kept_is_waited_for_once",
                a_promise_that_is_not_kept_is_waited_for_once,
            ),
            (
                "a_write_that_somebody_gets_in_the_way_of_is_busy",
                a_write_that_somebody_gets_in_the_way_of_is_busy,
            ),
            (
                "a_program_that_never_delivers_is_given_up",
                a_program_that_never_delivers_is_given_up,
            ),
            (
                "a_copy_that_is_still_being_written_is_waited_for",
                a_copy_that_is_still_being_written_is_waited_for,
            ),
            (
                "a_mark_that_comes_during_the_read_counts",
                a_mark_that_comes_during_the_read_counts,
            ),
            (
                "a_mark_that_comes_right_after_the_read_is_reported",
                a_mark_that_comes_right_after_the_read_is_reported,
            ),
            (
                "every_app_in_front_since_the_last_poll_is_judged",
                every_app_in_front_since_the_last_poll_is_judged,
            ),
            (
                "a_copy_is_seen_while_a_menu_is_open",
                a_copy_is_seen_while_a_menu_is_open,
            ),
            (
                "a_copy_that_is_read_before_its_event_is_waited_for",
                a_copy_that_is_read_before_its_event_is_waited_for,
            ),
            (
                "the_end_is_reported_until_the_watch_is_dropped",
                the_end_is_reported_until_the_watch_is_dropped,
            ),
            (
                "contrast_that_stayed_the_same_is_not_reported",
                contrast_that_stayed_the_same_is_not_reported,
            ),
            (
                "a_change_during_a_pause_is_not_reported_after_it",
                a_change_during_a_pause_is_not_reported_after_it,
            ),
        ];
        let mut failed = false;
        for (name, test) in tests {
            let passed = catch_unwind(AssertUnwindSafe(|| test(&app))).is_ok();
            println!("test {name} ... {}", if passed { "ok" } else { "FAILED" });
            failed |= !passed;
        }
        std::process::exit(failed.into());
    }

    fn a_change_during_a_pause_is_not_reported_after_it(app: &NSApplication) {
        let count = Rc::new(Cell::new(0u32));
        let seen = count.clone();
        let platform = hoardling_sys::start(move |event| {
            if event == Event::ClipboardChanged {
                seen.set(seen.get() + 1);
            }
        })
        .unwrap();
        let copy = |text: &str| {
            let board = NSPasteboard::generalPasteboard();
            board.clearContents();
            // SAFETY: the type is a constant.
            let kind = unsafe { NSPasteboardTypeString };
            assert!(board.setString_forType(&NSString::from_str(text), kind));
        };

        platform.set_paused(true).unwrap();
        copy("secret");
        platform.set_paused(false).unwrap();
        run(app, Duration::from_secs(1));
        assert_eq!(count.get(), 0);

        copy("later");
        run(app, Duration::from_secs(1));
        assert!(count.get() > 0, "no change was reported");
    }

    fn run(app: &NSApplication, time: Duration) {
        // SAFETY: the mode is a constant.
        run_in(unsafe { NSDefaultRunLoopMode }, app, time);
    }

    fn run_in(mode: &NSRunLoopMode, app: &NSApplication, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            autoreleasepool(|_| {
                let soon = NSDate::dateWithTimeIntervalSinceNow(0.02);
                let event = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&soon),
                    mode,
                    true,
                );
                if let Some(event) = event {
                    app.sendEvent(&event);
                }
            });
        }
    }

    fn hotkeys_are_registered_again(_: &NSApplication) {
        let shell = Shell::new(Rc::new(|_| {})).unwrap();
        shell.set_hotkey(1, "Cmd+Ctrl+Alt+Shift+F9").unwrap();
        shell.set_hotkey(2, "Cmd+Ctrl+Alt+Shift+K").unwrap();
        assert!(shell.register_again().is_empty());
        match shell.set_hotkey(3, "Cmd+Ctrl+Alt+Shift+K") {
            Err(Error::Hotkey(_, HotkeyProblem::Taken)) => {}
            other => panic!("{other:?}"),
        }
        match shell.set_hotkey(3, "Ctrl+MediaPlayPause") {
            Err(Error::Hotkey(_, HotkeyProblem::NotAKey)) => {}
            other => panic!("{other:?}"),
        }
        shell.clear_hotkey(2).unwrap();
        shell.set_hotkey(3, "Cmd+Ctrl+Alt+Shift+K").unwrap();
    }

    fn notice_leaves_the_focus_alone(app: &NSApplication) {
        let shown = || {
            let windows = app.windows();
            let on_top = windows
                .iter()
                .filter(|window| window.isVisible() && window.level() == NSStatusWindowLevel);
            on_top.count()
        };
        run(app, Duration::from_millis(200));
        let before = shown();
        let number = || {
            let windows = app.windows();
            let mut on_top = windows
                .iter()
                .filter(|window| window.isVisible() && window.level() == NSStatusWindowLevel);
            on_top.next().map(|window| window.windowNumber())
        };
        notice::show("1 clip saved").unwrap();
        run(app, Duration::from_millis(100));
        let first = number();
        notice::show(&"wide ".repeat(200)).unwrap();
        assert_eq!(number(), first, "the second notice has a window of its own");
        run(app, Duration::from_millis(300));
        assert_eq!(shown(), before + 1);
        assert!(!app.isActive());
        assert!(app.keyWindow().is_none());
        run(app, Duration::from_secs(3));
        assert_eq!(shown(), before);
        notice::sound();
    }

    fn waking_is_reported_until_the_watch_is_dropped(_: &NSApplication) {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the name is a constant and nothing is passed along.
        let wake = || unsafe {
            center.postNotificationName_object(NSWorkspaceDidWakeNotification, None);
        };
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let watch = wake::watch(Box::new(move || counter.set(counter.get() + 1))).unwrap();
        wake();
        wake();
        assert_eq!(count.get(), 2);
        drop(watch);
        wake();
        assert_eq!(count.get(), 2);
    }

    define_class!(
        // SAFETY: NSObject asks nothing of its subclasses, and there is no Drop.
        #[unsafe(super(NSObject))]
        struct Provider;

        // SAFETY: nothing to uphold.
        unsafe impl NSObjectProtocol for Provider {}

        // SAFETY: the signature is that of the protocol.
        unsafe impl NSPasteboardItemDataProvider for Provider {
            #[unsafe(method(pasteboard:item:provideDataForType:))]
            fn provide(
                &self,
                _: Option<&NSPasteboard>,
                item: &NSPasteboardItem,
                ty: &NSPasteboardType,
            ) {
                println!("asked {ty}");
                let how = std::env::var(PROMISE).unwrap_or_default();
                if how == HANGS {
                    thread::sleep(Duration::from_secs(120));
                }
                if how == NEVER {
                    // A program that hangs, without the wait for macOS to give up on it.
                    thread::sleep(Duration::from_secs(3));
                    return;
                }
                item.setData_forType(&NSData::with_bytes(b"hi"), ty);
            }
        }
    );

    /// Another program that only promises its data, and says what it was asked for.
    fn promise() -> ! {
        let mtm = MainThreadMarker::new().unwrap();
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();
        // SAFETY: the plain initialiser of NSObject.
        let provider: Retained<Provider> = unsafe { msg_send![Provider::alloc(), init] };
        let types = [TEXT]
            .into_iter()
            .chain(OTHER_TYPES)
            .map(NSString::from_str);
        let types: Vec<_> = types.collect();
        let item = NSPasteboardItem::new();
        assert!(item.setDataProvider_forTypes(
            ProtocolObject::from_ref(&*provider),
            &NSArray::from_retained_slice(&types),
        ));
        write(item);
        println!("ready");
        // Longer than the test waits, in case it ends without stopping this.
        run(&app, Duration::from_secs(60));
        std::process::exit(0);
    }

    fn write(item: Retained<NSPasteboardItem>) {
        assert!(try_write(item));
    }

    fn try_write(item: Retained<NSPasteboardItem>) -> bool {
        let clipboard = NSPasteboard::generalPasteboard();
        clipboard.clearContents();
        let writers = [ProtocolObject::<dyn NSPasteboardWriting>::from_retained(
            item,
        )];
        clipboard.writeObjects(&NSArray::from_retained_slice(&writers))
    }

    fn text_item() -> Retained<NSPasteboardItem> {
        let item = NSPasteboardItem::new();
        item.setData_forType(&NSData::with_bytes(b"hi"), &NSString::from_str(TEXT));
        item
    }

    /// Another program that copies without a break.
    fn copy_always() -> ! {
        println!("ready");
        let until = Instant::now() + Duration::from_secs(60);
        while Instant::now() < until {
            autoreleasepool(|_| try_write(text_item()));
        }
        std::process::exit(0);
    }

    fn a_write_that_somebody_gets_in_the_way_of_is_busy(_: &NSApplication) {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env(COPY_ALWAYS, "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        stdout.read_line(&mut ready).unwrap();
        let text = Format {
            name: "text/plain".to_string(),
            data: b"ours".to_vec(),
        };
        let (mut written, mut busy) = (0, 0);
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            match clipboard::write(std::slice::from_ref(&text)) {
                Ok(()) => written += 1,
                Err(_) => busy += 1,
            }
        }
        // It goes on copying, so what is there after a moment is not ours.
        thread::sleep(Duration::from_millis(300));
        let is_ours = clipboard::holds_own_copy();
        let _ = child.kill();
        let _ = child.wait();
        println!("writes against another program: {written} done, {busy} busy");
        assert!(busy > 0);
        assert!(!is_ours);
    }

    /// Another program that empties the clipboard so many milliseconds before it has the
    /// data, and only says that the text is private once it is told to.
    fn copy_slowly(pause: u64) -> ! {
        let clipboard = NSPasteboard::generalPasteboard();
        let set = |text: &str, ty: &str| {
            let [text, ty] = [text, ty].map(NSString::from_str);
            assert!(clipboard.setString_forType(&text, &ty));
        };
        clipboard.clearContents();
        println!("cleared");
        thread::sleep(Duration::from_millis(pause));
        set("late", TEXT);
        io::stdin().read_line(&mut String::new()).unwrap();
        set("", MARK);
        println!("marked");
        std::process::exit(0);
    }

    fn next_line(from: &mut impl BufRead) -> String {
        let mut line = String::new();
        from.read_line(&mut line).unwrap();
        line.trim().to_string()
    }

    fn a_program_that_never_delivers_is_given_up(_: &NSApplication) {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env(PROMISE, HANGS)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        assert_eq!(next_line(&mut stdout), "ready");
        let read = || clipboard::read(&|_| Wanted::All, Fields::default());
        let start = Instant::now();
        let result = read();
        println!("given up after {:?}: {result:?}", start.elapsed());
        let taken = keep::take(&|_| Wanted::All, Fields::default());
        println!("for a buffer after {:?}: {taken:?}", start.elapsed());

        // The next copy is not held up by it.
        let format = NSString::from_str(TEXT);
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        assert!(pasteboard.setString_forType(&NSString::from_str("next"), &format));
        let next = read();
        println!("the next one after {:?}", start.elapsed());
        let _ = child.kill();
        let _ = child.wait();
        // macOS may give up sooner than we do when it could be asking the person.
        assert!(matches!(result, Err(Error::Os(_))));
        assert!(matches!(taken, Err(Error::Os(_))));
        assert!(start.elapsed() < Duration::from_secs(80));
        let next = next.unwrap().expect("the next copy");
        assert_eq!(next.capture.text(), Some("next"));
    }

    /// The program of `copy_slowly`, which has just emptied the clipboard.
    fn slow_copy(pause: u64) -> (Child, ChildStdin, BufReader<ChildStdout>) {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env(COPY_SLOWLY, pause.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        assert_eq!(next_line(&mut stdout), "cleared");
        (child, stdin, stdout)
    }

    fn a_copy_that_is_still_being_written_is_waited_for(_: &NSApplication) {
        let (mut child, stdin, _stdout) = slow_copy(250);
        let late = clipboard::read(&|_| Wanted::All, Fields::default());
        let number = clipboard::change_number();
        drop(stdin);
        let _ = child.wait();

        let late = late.unwrap().expect("the text that came late");
        assert_eq!(late.capture.text(), Some("late"));
        assert_eq!(late.number, number);
    }

    fn a_mark_that_comes_during_the_read_counts(_: &NSApplication) {
        let is_left_out = || {
            let (mut child, stdin, stdout) = slow_copy(250);
            let pipes = Cell::new(Some((stdin, stdout)));
            // Asked after the names were looked at and before any data is.
            let want = |_: &Source| {
                if let Some((mut stdin, mut stdout)) = pipes.take() {
                    stdin.write_all(b"\n").unwrap();
                    assert_eq!(next_line(&mut stdout), "marked");
                }
                Wanted::All
            };
            let read = clipboard::read(&want, Fields::default());
            let _ = child.wait();
            assert!(pipes.take().is_none(), "it was private from the start");
            read.unwrap().is_none()
        };
        // macOS answered with old names in 1 of 200 tries.
        let left_out = (0..5).filter(|_| is_left_out()).count();
        assert!(left_out >= 4, "{left_out} of 5 were left out");
    }

    fn a_mark_that_comes_right_after_the_read_is_reported(app: &NSApplication) {
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let _listener = Listener::new(Box::new(move || counter.set(counter.get() + 1))).unwrap();
        let is_reported = |times| {
            let until = Instant::now() + Duration::from_secs(3);
            while count.get() < times && Instant::now() < until {
                run(app, Duration::from_millis(20));
            }
            count.get() == times
        };
        let mut heard_after = Vec::new();
        // The last look for it comes 1.0 to 1.4 s after the copy.
        for wait in [0, 700].repeat(5) {
            count.set(0);
            let (mut child, mut stdin, mut stdout) = slow_copy(0);
            assert!(is_reported(1));
            let read = clipboard::read(&|_| Wanted::All, Fields::default()).unwrap();
            assert_eq!(read.expect("the text").capture.text(), Some("late"));

            let start = Instant::now();
            run(app, Duration::from_millis(wait));
            stdin.write_all(b"\n").unwrap();
            assert_eq!(next_line(&mut stdout), "marked");
            let _ = child.wait();
            let again = is_reported(2);
            let is_private = Cell::new(false);
            let want = |source: &Source| {
                is_private.set(source.private);
                Wanted::All
            };
            let read = clipboard::read(&want, Fields::default()).unwrap();
            if again && read.is_none() && is_private.get() {
                heard_after.push(start.elapsed());
            }
        }
        println!("marks were heard of this long after the copy: {heard_after:?}");
        assert!(heard_after.len() >= 7);
    }

    /// What is read of a copy that is only promised, and what was asked of its app.
    fn read_promised(wanted: Wanted, address: bool) -> (Option<Copied>, Vec<String>) {
        let (read, asked) = read_from(wanted, address, "1");
        (read.unwrap(), asked)
    }

    fn read_from(
        wanted: Wanted,
        address: bool,
        how: &str,
    ) -> (Result<Option<Copied>, Error>, Vec<String>) {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env(PROMISE, how)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, lines) = mpsc::channel();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let ready = lines.recv_timeout(Duration::from_secs(20));
        let number = clipboard::change_number();

        let (tx, read) = mpsc::channel();
        thread::spawn(move || {
            let with = Fields {
                address,
                ..Fields::default()
            };
            let _ = tx.send(clipboard::read(&|_| wanted.clone(), with));
        });
        let read = read.recv_timeout(Duration::from_secs(20));
        // What it says arrives a moment later.
        thread::sleep(Duration::from_millis(300));
        let number_after = clipboard::change_number();
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(ready.as_deref(), Ok("ready"));
        assert_eq!(number_after, number, "delivering counted as a change");
        let asked = lines.iter().map(|line| line.replace("asked ", ""));
        (read.unwrap(), asked.collect())
    }

    fn unread_formats_are_never_requested(_: &NSApplication) {
        let rule = String::new();
        let (copied, asked) = read_promised(Wanted::Nothing { rule }, true);
        assert_eq!(copied, None);
        assert_eq!(asked, [""; 0]);

        let text_only = || Wanted::Chosen {
            only: vec!["text/plain".to_string()],
            without: Vec::new(),
            judge: false,
        };
        let (copied, asked) = read_promised(text_only(), false);
        assert_eq!(copied.unwrap().capture.text(), Some("hi"));
        assert_eq!(asked, [TEXT]);
        let (_, asked) = read_promised(text_only(), true);
        assert_eq!(asked, [TEXT, OTHER_TYPES[2]]);
        // The address is not even asked for as a format.
        let (_, asked) = read_promised(Wanted::All, false);
        assert_eq!(asked.len(), 3, "{asked:?}");
        assert!(!asked.iter().any(|ty| ty == OTHER_TYPES[2]));
    }

    fn a_promise_that_is_not_kept_is_waited_for_once(_: &NSApplication) {
        let (read, asked) = read_from(Wanted::All, true, NEVER);
        let Err(Error::Os(why)) = read else {
            panic!("{read:?}");
        };
        // The app is to blame, and not only the settings of macOS.
        assert!(!why.contains("not letting"), "{why}");
        assert_eq!(asked, [TEXT]);
    }

    /// As when a copy goes into a buffer, or is pasted over at once.
    fn a_copy_that_is_read_before_its_event_is_waited_for(app: &NSApplication) {
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let _listener = Listener::new(Box::new(move || counter.set(counter.get() + 1))).unwrap();
        write(text_item());
        let until = Instant::now() + Duration::from_secs(3);
        while count.get() == 0 && Instant::now() < until {
            run(app, Duration::from_millis(50));
        }
        assert_eq!(count.get(), 1);

        // The listener only looks while this thread runs its loop.
        let read = || clipboard::read(&|_| Wanted::All, Fields::default()).unwrap();
        write(text_item());
        assert_eq!(read(), None);
        assert_eq!(count.get(), 1);

        // At the end of the session this thread waits, and the rules about apps still count.
        let asked = RefCell::new(Vec::new());
        let all = |source: &Source| {
            asked.borrow_mut().push(source.clone());
            Wanted::All
        };
        let last = clipboard::read_last(&all, Fields::default()).unwrap();
        println!("at the end these were asked about: {asked:?}");
        assert_eq!(last.expect("the last copy").capture.text(), Some("hi"));
        assert!(!asked.borrow().is_empty());
        let rule = String::new();
        let none = |_: &Source| Wanted::Nothing { rule: rule.clone() };
        assert_eq!(
            clipboard::read_last(&none, Fields::default()).unwrap(),
            None
        );
        assert_eq!(count.get(), 1);

        write(text_item());
        let reader = thread::spawn(read);
        // By now it has asked for the first time.
        thread::sleep(Duration::from_millis(100));
        while !reader.is_finished() {
            run(app, Duration::from_millis(50));
        }
        let copied = reader.join().unwrap().expect("the copy");
        assert_eq!(copied.capture.text(), Some("hi"));
        assert_eq!(copied.number, clipboard::change_number());
        assert_eq!(count.get(), 2);
    }

    fn a_copy_is_seen_while_a_menu_is_open(app: &NSApplication) {
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let _listener = Listener::new(Box::new(move || counter.set(counter.get() + 1))).unwrap();
        write(text_item());
        // SAFETY: the mode is a constant. An open menu runs the loop in it.
        let mode = unsafe { NSEventTrackingRunLoopMode };
        let until = Instant::now() + Duration::from_secs(3);
        while count.get() == 0 && Instant::now() < until {
            run_in(mode, app, Duration::from_millis(50));
        }
        assert_eq!(count.get(), 1);
    }

    fn every_app_in_front_since_the_last_poll_is_judged(app: &NSApplication) {
        const FINDER: &str = "com.apple.finder";
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let _listener = Listener::new(Box::new(move || counter.set(counter.get() + 1))).unwrap();
        run(app, Duration::from_millis(600));

        let finder = NSRunningApplication::runningApplicationsWithBundleIdentifier(
            &NSString::from_str(FINDER),
        );
        let finder = finder.firstObject().expect("Finder is always running");
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: constants of the framework, and the user info that it documents.
        unsafe {
            let info = NSDictionary::from_slices(&[NSWorkspaceApplicationKey], &[&*finder]);
            center.postNotificationName_object_userInfo(
                NSWorkspaceDidActivateApplicationNotification,
                None,
                Some(info.cast_unchecked()),
            );
        }
        let before = count.get();
        write(text_item());
        let until = Instant::now() + Duration::from_secs(3);
        while count.get() == before && Instant::now() < until {
            run(app, Duration::from_millis(50));
        }
        assert_eq!(count.get(), before + 1);

        let is_finder = |source: &Source| source.path.as_deref() == Some(FINDER);
        let asked = RefCell::new(Vec::new());
        let all = |source: &Source| {
            asked.borrow_mut().push(source.clone());
            Wanted::All
        };
        let copied = clipboard::read(&all, Fields::default()).unwrap().unwrap();
        let sources: Vec<Source> = copied.sources().cloned().collect();
        assert!(*asked.borrow() == sources);
        assert!(sources.iter().any(is_finder), "{sources:?}");
        let but_finder = |source: &Source| match is_finder(source) {
            true => Wanted::Nothing {
                rule: String::new(),
            },
            false => Wanted::All,
        };
        assert_eq!(
            clipboard::read(&but_finder, Fields::default()).unwrap(),
            None
        );
    }

    // The setting itself cannot be changed on a runner.
    fn contrast_that_stayed_the_same_is_not_reported(_: &NSApplication) {
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let _watch = contrast::watch(Box::new(move |_| counter.set(counter.get() + 1))).unwrap();
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let name = unsafe { NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification };
        // SAFETY: nothing is passed along.
        unsafe { center.postNotificationName_object(name, None) };
        assert_eq!(count.get(), 0);
    }

    fn the_end_is_reported_until_the_watch_is_dropped(_app: &NSApplication) {
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let wake = wake::watch(Box::new(|| {})).unwrap();
        let on_end = move |end| {
            assert_eq!(end, session_end::End::ForGood);
            counter.set(counter.get() + 1);
        };
        let watch = session_end::watch(&wake, Box::new(on_end)).unwrap();
        // SAFETY: a notification of AppKit, posted without an object.
        let post = || unsafe {
            NSNotificationCenter::defaultCenter()
                .postNotificationName_object(NSApplicationWillTerminateNotification, None)
        };
        post();
        assert_eq!(count.get(), 1);
        drop(watch);
        post();
        assert_eq!(count.get(), 1);
    }
}

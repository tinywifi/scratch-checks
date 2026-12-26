//! Opens a window over another app. That app is this program, started a second
//! time, with a window that covers the whole monitor. On macOS it also takes the keys
//! of a paste.

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {}

#[cfg(any(windows, target_os = "macos"))]
fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("cover") => system::cover(&std::env::args().nth(2).unwrap()),
        #[cfg(windows)]
        Some("first") => system::first(&std::env::args().nth(2).unwrap()),
        _ => system::tests(),
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod cover {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    pub struct Cover {
        process: Child,
        /// The number of its window.
        pub window: isize,
    }

    impl Cover {
        /// Returns once the window is there.
        pub fn start(kind: &str) -> Cover {
            let mut process = Command::new(std::env::current_exe().unwrap())
                .args(["cover", kind])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            // Only that one process may come to the front.
            #[cfg(windows)]
            // SAFETY: takes no pointers.
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(process.id())
            };
            let mut line = String::new();
            BufReader::new(process.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            let window = line.trim().parse();
            let cover = Cover {
                process,
                window: *window.as_ref().unwrap_or(&0),
            };
            assert!(window.is_ok(), "the {kind} cover said {line:?}");
            cover
        }

        #[cfg(target_os = "macos")]
        pub fn pid(&self) -> u32 {
            self.process.id()
        }

        /// Enter ends the ones that wait for keys.
        #[cfg(target_os = "macos")]
        pub fn got_enter(&mut self) -> bool {
            self.process.try_wait().unwrap().is_some()
        }
    }

    impl Drop for Cover {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn run_all(tests: &[(&str, &dyn Fn())]) {
    let mut failed = false;
    for (name, test) in tests {
        let passed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test)).is_ok();
        println!("test {name} ... {}", if passed { "ok" } else { "FAILED" });
        failed |= !passed;
    }
    std::process::exit(failed.into());
}

#[cfg(windows)]
mod system {
    use super::cover::Cover;
    use hoardling_sys::window::{prepare, raise};
    use raw_window_handle::{RawWindowHandle, Win32WindowHandle, WindowHandle};
    use std::num::NonZeroIsize;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCWSTR, w};

    const CLASS: PCWSTR = w!("HoardlingWindowTest");
    const IN_OURS: POINT = POINT { x: 300, y: 250 };

    pub fn tests() {
        super::run_all(&[
            (
                "the_first_opening_gets_the_keyboard",
                &the_first_opening_gets_the_keyboard,
            ),
            (
                "shows_over_an_app_that_covers_the_monitor",
                &shows_over_an_app_that_covers_the_monitor,
            ),
            (
                "flags_survive_what_the_toolkit_writes",
                &flags_survive_what_the_toolkit_writes,
            ),
            (
                "without_on_top_it_opens_above_and_can_be_covered",
                &without_on_top_it_opens_above_and_can_be_covered,
            ),
            (
                "comes_to_the_front_only_when_asked",
                &comes_to_the_front_only_when_asked,
            ),
            (
                "a_window_of_another_thread_is_refused",
                &a_window_of_another_thread_is_refused,
            ),
        ]);
    }

    /// The other app. It is in front and got the latest key, like one that
    /// somebody is typing in, so Windows protects it from others.
    pub fn cover(kind: &str) {
        let above = if kind == "topmost" {
            WS_EX_TOPMOST
        } else {
            WINDOW_EX_STYLE::default()
        };
        // Mapped to nothing.
        let key = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0xE8),
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        // SAFETY: the window stays on this thread, and the events are plain values.
        unsafe {
            let size = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let hwnd = create(above, WS_POPUP | WS_VISIBLE, (0, 0), size);
            let comes_to_the_front = || {
                let nothing = INPUT {
                    r#type: INPUT_MOUSE,
                    ..Default::default()
                };
                SendInput(&[nothing], size_of::<INPUT>() as i32);
                let _ = SetForegroundWindow(hwnd);
                GetForegroundWindow() == hwnd
            };
            if !wait_for(comes_to_the_front) {
                println!("it did not come to the front");
                return;
            }
            let keys = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
            SendInput(&keys, size_of::<INPUT>() as i32);
            pump(Duration::from_millis(200));
            println!("{}", hwnd.0 as isize);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }

    /// Hoardling after a start at login. It was never in front, and Windows
    /// treats such a program differently from one that was.
    pub fn first(way: &str) {
        // Until the other app is in front.
        let _ = std::io::stdin().read_line(&mut String::new());
        let ours = Ours::new();
        prepare(ours.handle()).unwrap();
        ours.show();
        let raised = if way == "asks" {
            // SAFETY: the window is ours.
            let _ = unsafe { SetForegroundWindow(ours.0) };
            Ok(())
        } else {
            raise(ours.handle(), true, way == "opens")
        };
        pump(Duration::from_millis(200));
        let ours = ours.0.0 as isize;
        println!(
            "{raised:?}, in front {}, on top {}",
            in_front() == ours,
            on_top_at(IN_OURS) == ours
        );
    }

    unsafe fn create(
        above: WINDOW_EX_STYLE,
        style: WINDOW_STYLE,
        at: (i32, i32),
        size: (i32, i32),
    ) -> HWND {
        // SAFETY: the strings are static.
        unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(plain),
                lpszClassName: CLASS,
                ..Default::default()
            });
            CreateWindowExW(
                above,
                CLASS,
                w!("test"),
                style,
                at.0,
                at.1,
                size.0,
                size.1,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        }
    }

    unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: passes on what the system sent.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    /// A window that is changed with the calls winit 0.30 makes.
    struct Ours(HWND);

    impl Ours {
        fn new() -> Ours {
            // SAFETY: the window stays on this thread.
            Ours(unsafe { create(WINIT_EX, WINIT, (100, 100), (400, 300)) })
        }

        /// Was open before, as in the app. Without that, Windows did not always
        /// lift a window that leaves the keyboard to the app in front.
        fn opened() -> Ours {
            let ours = Ours::new();
            prepare(ours.handle()).unwrap();
            ours.show();
            raise(ours.handle(), true, true).unwrap();
            ours.hide();
            ours
        }

        fn handle(&self) -> WindowHandle<'_> {
            handle(self.0.0 as isize)
        }

        /// `show` with `with_active(false)`, then the styles.
        fn show(&self) {
            // SAFETY: the window is ours.
            unsafe {
                let _ = ShowWindow(self.0, SW_SHOWNOACTIVATE);
            }
            self.write_styles(WINIT | WS_VISIBLE);
        }

        fn hide(&self) {
            // SAFETY: the window is ours.
            unsafe {
                let _ = ShowWindow(self.0, SW_HIDE);
            }
            self.write_styles(WINIT);
        }

        fn write_styles(&self, style: WINDOW_STYLE) {
            let flags = SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE;
            // SAFETY: the window is ours.
            unsafe {
                SetWindowLongW(self.0, GWL_STYLE, style.0 as i32);
                SetWindowLongW(self.0, GWL_EXSTYLE, WINIT_EX.0 as i32);
                SetWindowPos(self.0, None, 0, 0, 0, 0, flags).unwrap();
            }
        }

        fn has(&self, style: WINDOW_EX_STYLE) -> bool {
            // SAFETY: plain query.
            unsafe { GetWindowLongW(self.0, GWL_EXSTYLE) as u32 & style.0 != 0 }
        }

        fn is_out_of_the_taskbar(&self) -> bool {
            self.has(WS_EX_TOOLWINDOW) && !self.has(WS_EX_APPWINDOW)
        }
    }

    impl Drop for Ours {
        fn drop(&mut self) {
            // SAFETY: the window is ours.
            unsafe { DestroyWindow(self.0) }.unwrap();
        }
    }

    const WINIT: WINDOW_STYLE = WINDOW_STYLE(
        WS_CAPTION.0
            | WS_BORDER.0
            | WS_CLIPSIBLINGS.0
            | WS_SYSMENU.0
            | WS_SIZEBOX.0
            | WS_MAXIMIZEBOX.0
            | WS_MINIMIZEBOX.0,
    );
    const WINIT_EX: WINDOW_EX_STYLE =
        WINDOW_EX_STYLE(WS_EX_WINDOWEDGE.0 | WS_EX_ACCEPTFILES.0 | WS_EX_APPWINDOW.0);

    fn handle<'a>(window: isize) -> WindowHandle<'a> {
        let raw = Win32WindowHandle::new(NonZeroIsize::new(window).unwrap());
        // SAFETY: a window that is gone only makes the calls fail.
        unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(raw)) }
    }

    /// Handles messages until `done`, for at most three seconds.
    fn wait_for(done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(3);
        while !done() && Instant::now() < end {
            pump(Duration::from_millis(10));
        }
        done()
    }

    fn pump(time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            let mut msg = MSG::default();
            // SAFETY: `msg` outlives the calls.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn in_front() -> isize {
        // SAFETY: plain query.
        unsafe { GetForegroundWindow() }.0 as isize
    }

    /// The window a click at that point would reach.
    fn on_top_at(point: POINT) -> isize {
        // SAFETY: plain query.
        unsafe { WindowFromPoint(point) }.0 as isize
    }

    fn covered(kind: &str) -> Cover {
        let cover = Cover::start(kind);
        let covers = || in_front() == cover.window && on_top_at(IN_OURS) == cover.window;
        assert!(wait_for(covers), "the {kind} cover is not in front");
        cover
    }

    fn the_first_opening_gets_the_keyboard() {
        let first = |way: &str| {
            let program = Command::new(std::env::current_exe().unwrap())
                .args(["first", way])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let _cover = covered("topmost");
            // Closes its input first, which is what it waits for.
            let output = program.wait_with_output().unwrap();
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        // Not checked, because they only say what `raise` has to get around.
        println!("a plain request: {}", first("asks"));
        println!("raised without the keyboard: {}", first("lifts"));
        assert_eq!(first("opens"), "Ok(()), in front true, on top true");
    }

    fn shows_over_an_app_that_covers_the_monitor() {
        for kind in ["plain", "topmost"] {
            let ours = Ours::opened();
            let cover = covered(kind);
            for _ in 0..2 {
                ours.show();
                let raised = raise(ours.handle(), true, false);
                assert!(raised.is_ok(), "over a {kind} one: {raised:?}");
                pump(Duration::from_millis(300));
                assert_eq!(on_top_at(IN_OURS), ours.0.0 as isize, "over a {kind} one");
                assert_eq!(in_front(), cover.window, "the front app changed, {kind}");
                assert!(ours.has(WS_EX_TOPMOST) && ours.is_out_of_the_taskbar());
                ours.hide();
                pump(Duration::from_millis(50));
                assert_eq!(in_front(), cover.window);
                assert_eq!(on_top_at(IN_OURS), cover.window);
            }
        }
    }

    fn flags_survive_what_the_toolkit_writes() {
        let ours = Ours::new();
        ours.show();
        assert!(!ours.is_out_of_the_taskbar(), "nothing to test");
        ours.hide();

        prepare(ours.handle()).unwrap();
        prepare(ours.handle()).expect("a second time does no harm");
        assert!(ours.is_out_of_the_taskbar());
        for _ in 0..2 {
            ours.show();
            assert!(ours.is_out_of_the_taskbar(), "after showing");
            raise(ours.handle(), true, true).unwrap();
            ours.write_styles(WINIT | WS_VISIBLE);
            assert!(ours.is_out_of_the_taskbar() && ours.has(WS_EX_TOPMOST));
            ours.hide();
            assert!(ours.is_out_of_the_taskbar(), "after hiding");
        }
        assert!(ours.has(WS_EX_ACCEPTFILES), "other styles are left alone");
    }

    fn without_on_top_it_opens_above_and_can_be_covered() {
        let ours = Ours::opened();
        let cover = covered("plain");
        ours.show();
        raise(ours.handle(), false, false).unwrap();
        pump(Duration::from_millis(100));
        assert!(!ours.has(WS_EX_TOPMOST));
        assert_eq!(on_top_at(IN_OURS), ours.0.0 as isize);
        assert_eq!(in_front(), cover.window);

        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let other = HWND(cover.window as *mut _);
        // SAFETY: changes only the order of the windows.
        unsafe { SetWindowPos(other, Some(HWND_TOP), 0, 0, 0, 0, flags) }.unwrap();
        pump(Duration::from_millis(100));
        assert_eq!(on_top_at(IN_OURS), cover.window);

        raise(ours.handle(), false, true).unwrap();
        assert!(wait_for(|| in_front() == ours.0.0 as isize));
        assert_eq!(on_top_at(IN_OURS), ours.0.0 as isize);
        assert!(!ours.has(WS_EX_TOPMOST));
    }

    fn comes_to_the_front_only_when_asked() {
        let ours = Ours::opened();
        let cover = covered("topmost");
        ours.show();
        raise(ours.handle(), true, false).unwrap();
        pump(Duration::from_millis(100));
        assert_eq!(in_front(), cover.window);
        raise(ours.handle(), true, true).unwrap();
        assert!(wait_for(|| in_front() == ours.0.0 as isize));
        assert_eq!(on_top_at(IN_OURS), ours.0.0 as isize);
        raise(ours.handle(), true, true).expect("it is in front already");
        assert!(ours.is_out_of_the_taskbar());
    }

    fn a_window_of_another_thread_is_refused() {
        let ours = Ours::new();
        let window = ours.0.0 as isize;
        std::thread::spawn(move || {
            assert!(prepare(handle(window)).is_err());
            assert!(raise(handle(window), true, true).is_err());
        })
        .join()
        .unwrap();
        drop(ours);
        assert!(prepare(handle(window)).is_err(), "it is gone");
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::cover::Cover;
    use block2::RcBlock;
    use hoardling_sys::keystroke::Keystroke;
    use hoardling_sys::macos::paste::{paste_if_in_front, remember_target, target};
    use hoardling_sys::window::{prepare, raise};
    use hoardling_sys::{Blocked, Pasted};
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::{MainThreadMarker, MainThreadOnly, msg_send};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent, NSEventMask,
        NSEventType, NSFloatingWindowLevel, NSNormalWindowLevel, NSPopUpMenuWindowLevel, NSScreen,
        NSStatusWindowLevel, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
    };
    use objc2_application_services::AXIsProcessTrusted;
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize};
    use raw_window_handle::{AppKitWindowHandle, RawWindowHandle, WindowHandle};
    use std::ptr::NonNull;
    use std::time::{Duration, Instant};

    const OURS: NSRect = NSRect::new(NSPoint::new(100.0, 100.0), NSSize::new(400.0, 300.0));
    const IN_OURS: NSPoint = NSPoint::new(300.0, 250.0);
    const DIALOG: NSRect = NSRect::new(NSPoint::new(200.0, 150.0), NSSize::new(200.0, 200.0));

    fn start(policy: NSApplicationActivationPolicy) -> Retained<NSApplication> {
        let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
        app.setActivationPolicy(policy);
        app.finishLaunching();
        app
    }

    pub fn tests() {
        let app = start(NSApplicationActivationPolicy::Accessory);
        run(&app, Duration::from_millis(200));
        super::run_all(&[
            ("the_level_and_the_space_are_set", &|| {
                the_level_and_the_space_are_set(&app)
            }),
            ("shows_over_an_app_that_covers_the_monitor", &|| {
                shows_over(&app, "borderless")
            }),
            ("another_thread_is_refused", &another_thread_is_refused),
            ("shows_over_an_app_in_a_space_of_its_own", &|| {
                shows_over(&app, "fullscreen")
            }),
            // These two leave the app active.
            ("shows_again_after_the_app_was_hidden", &|| {
                shows_again_after_the_app_was_hidden(&app)
            }),
            ("comes_to_the_front_when_asked", &|| {
                comes_to_the_front_when_asked(&app)
            }),
            ("enter_is_only_for_the_window_that_was_in_front", &|| {
                enter_is_only_for_the_window_that_was_in_front(&app)
            }),
            ("a_hung_app_holds_nobody_up", &|| {
                a_hung_app_holds_nobody_up(&app)
            }),
        ]);
    }

    /// The other app. "fullscreen" is what the green button does. "plain", "sheet" and
    /// "dialog" wait for keys, and the last two answer a paste with a question.
    pub fn cover(kind: &str) {
        let app = start(NSApplicationActivationPolicy::Regular);
        let mtm = MainThreadMarker::from(&*app);
        let screen = NSScreen::screens(mtm).firstObject().unwrap().frame();
        let window = if kind == "fullscreen" {
            let window = new_window(
                NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable,
                OURS,
            );
            window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
            window
        } else if ["plain", "sheet", "dialog"].contains(&kind) {
            new_window(NSWindowStyleMask::Titled, OURS)
        } else {
            let window = new_window(NSWindowStyleMask::Borderless, screen);
            // Above the menu bar.
            window.setLevel(NSStatusWindowLevel);
            window
        };
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        window.makeKeyAndOrderFront(None);
        run(&app, Duration::from_millis(500));
        if kind == "fullscreen" {
            window.toggleFullScreen(None);
            let entered = || window.styleMask().contains(NSWindowStyleMask::FullScreen);
            if !wait_for(&app, entered) {
                println!("it did not go to full screen");
                return;
            }
            // The mask changes before the animation is over.
            run(&app, Duration::from_secs(2));
        }
        println!("{}", window.windowNumber());
        let dialog = new_window(NSWindowStyleMask::Titled, DIALOG);
        run_with(&app, Duration::from_secs(60), |event| {
            if event.r#type() != NSEventType::KeyDown {
                return;
            }
            match (event.keyCode(), kind) {
                (0x24, _) => std::process::exit(0),
                (0x09, "sheet") if !dialog.isVisible() => {
                    let ended = RcBlock::new(|_: isize| ());
                    // SAFETY: takes a window and a block with one NSInteger.
                    let _: () = unsafe {
                        msg_send![&*window, beginSheet: &*dialog, completionHandler: &*ended]
                    };
                }
                (0x09, "dialog") => dialog.makeKeyAndOrderFront(None),
                _ => (),
            }
        });
    }

    fn new_window(style: NSWindowStyleMask, frame: NSRect) -> Retained<NSWindow> {
        let mtm = MainThreadMarker::new().unwrap();
        // SAFETY: closing does not release it, as the strong reference expects.
        unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        }
    }

    /// Made and shown the way winit 0.30 does it.
    struct Ours(Retained<NSWindow>);

    impl Ours {
        fn new() -> Ours {
            // With a frame, because without one it could not take the keyboard.
            // winit has a class of its own for that.
            let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable;
            Ours(new_window(style, OURS))
        }

        fn handle(&self) -> WindowHandle<'_> {
            let view = self.0.contentView().unwrap();
            let raw = AppKitWindowHandle::new(NonNull::from(&*view).cast());
            // SAFETY: the window keeps the view.
            unsafe { WindowHandle::borrow_raw(RawWindowHandle::AppKit(raw)) }
        }

        fn show(&self) {
            self.0.makeKeyAndOrderFront(None);
        }

        fn is_on_top(&self) -> bool {
            on_top() == self.0.windowNumber()
        }
    }

    impl Drop for Ours {
        fn drop(&mut self) {
            self.0.close();
        }
    }

    fn run(app: &NSApplication, time: Duration) {
        run_with(app, time, |_| ());
    }

    fn run_with(app: &NSApplication, time: Duration, on_event: impl Fn(&NSEvent)) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            autoreleasepool(|_| {
                let soon = NSDate::dateWithTimeIntervalSinceNow(0.02);
                // SAFETY: the mode is a constant.
                let mode = unsafe { NSDefaultRunLoopMode };
                let event = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&soon),
                    mode,
                    true,
                );
                if let Some(event) = event {
                    on_event(&event);
                    app.sendEvent(&event);
                }
            });
        }
    }

    fn wait_for(app: &NSApplication, mut done: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() && Instant::now() < end {
            run(app, Duration::from_millis(50));
        }
        done()
    }

    /// The window a click in the middle of ours would reach.
    fn on_top() -> isize {
        let mtm = MainThreadMarker::new().unwrap();
        NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(IN_OURS, 0, mtm)
    }

    fn in_front() -> Option<i32> {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        Some(app.processIdentifier())
    }

    fn the_level_and_the_space_are_set(app: &NSApplication) {
        let ours = Ours::new();
        prepare(ours.handle()).unwrap();
        ours.show();
        raise(ours.handle(), true, false).unwrap();
        assert_eq!(ours.0.level(), NSPopUpMenuWindowLevel);
        // What the toolkit's own `always-on-top` would do.
        ours.0.setLevel(NSFloatingWindowLevel);
        raise(ours.handle(), true, false).unwrap();
        assert_eq!(ours.0.level(), NSPopUpMenuWindowLevel);
        raise(ours.handle(), false, false).unwrap();
        assert_eq!(ours.0.level(), NSNormalWindowLevel);

        // What `no-frame` does.
        ours.0
            .setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::Resizable);
        let behavior = ours.0.collectionBehavior();
        assert!(behavior.contains(NSWindowCollectionBehavior::MoveToActiveSpace));
        assert!(behavior.contains(NSWindowCollectionBehavior::FullScreenAuxiliary));
        run(app, Duration::from_millis(100));
        assert!(ours.0.isVisible() && ours.0.isOnActiveSpace());
        assert!(!app.isActive());
    }

    /// Returns once the other app covers the screen, with the app in front.
    fn covered(app: &NSApplication, kind: &str) -> (Cover, Option<i32>) {
        let cover = Cover::start(kind);
        assert!(
            wait_for(app, || on_top() == cover.window),
            "it covers nothing"
        );
        // Newer systems may refuse this, and then another app stays in front.
        let is_front = wait_for(app, || in_front() == Some(cover.pid() as i32));
        println!("the {kind} cover is the app in front: {is_front}");
        (cover, in_front())
    }

    fn shows_over(app: &NSApplication, kind: &str) {
        let ours = Ours::new();
        prepare(ours.handle()).unwrap();
        let (_cover, front) = covered(app, kind);

        ours.show();
        raise(ours.handle(), true, false).unwrap();
        run(app, Duration::from_millis(500));
        assert!(ours.0.isOnActiveSpace(), "it is on another space");
        assert!(ours.is_on_top(), "window {} is above it", on_top());
        assert!(!app.isActive());
        assert_eq!(in_front(), front, "the front app changed");
    }

    fn shows_again_after_the_app_was_hidden(app: &NSApplication) {
        let own = Some(std::process::id() as i32);
        let ours = Ours::new();
        prepare(ours.handle()).unwrap();
        ours.show();
        raise(ours.handle(), true, false).unwrap();
        // The last time it was active before, as after `give_way`.
        for activate in [false, true, true] {
            app.hide(None);
            assert!(wait_for(app, || {
                app.isHidden() && !app.isActive() && !ours.is_on_top()
            }));
            let (_cover, front) = covered(app, "borderless");

            ours.show();
            raise(ours.handle(), true, activate).unwrap();
            assert!(wait_for(app, || !app.isHidden() && ours.is_on_top()));
            if activate {
                let has_the_keyboard =
                    || app.isActive() && in_front() == own && ours.0.isKeyWindow();
                assert!(
                    wait_for(app, has_the_keyboard),
                    "active {}, in front {:?}, key window {}",
                    app.isActive(),
                    in_front(),
                    ours.0.isKeyWindow()
                );
            } else {
                run(app, Duration::from_millis(300));
                assert!(!app.isActive());
                assert_eq!(in_front(), front, "the front app changed");
            }
        }
    }

    fn another_thread_is_refused() {
        let ours = Ours::new();
        let view = NonNull::from(&*ours.0.contentView().unwrap()).as_ptr() as usize;
        std::thread::spawn(move || {
            let raw = AppKitWindowHandle::new(NonNull::new(view as *mut _).unwrap());
            // SAFETY: the window outlives this thread.
            let handle = unsafe { WindowHandle::borrow_raw(RawWindowHandle::AppKit(raw)) };
            assert!(prepare(handle).is_err());
            assert!(raise(handle, true, true).is_err());
        })
        .join()
        .unwrap();
    }

    fn comes_to_the_front_when_asked(app: &NSApplication) {
        let ours = Ours::new();
        prepare(ours.handle()).unwrap();
        let (cover, _) = covered(app, "borderless");
        ours.show();
        raise(ours.handle(), true, true).unwrap();
        let own = Some(std::process::id() as i32);
        assert!(
            wait_for(app, || app.isActive() && in_front() == own),
            "active {}, in front {:?}, the other app is {}",
            app.isActive(),
            in_front(),
            cover.pid()
        );
        assert!(ours.is_on_top() && ours.0.isKeyWindow());
    }

    /// Without the permission the system lets nobody send keys or ask for windows.
    fn has_permission() -> bool {
        // SAFETY: plain query, which does not show the system's prompt.
        let has = unsafe { AXIsProcessTrusted() };
        println!("Accessibility permission: {has}");
        if !has {
            println!("NOT SHOWN: what follows needs it");
        }
        has
    }

    fn press(text: &str) -> Pasted {
        let keys = [Keystroke::parse(text).unwrap()];
        let started = Instant::now();
        let pasted = paste_if_in_front(&target().unwrap(), &keys).unwrap();
        println!("{text}: {pasted:?} after {:?}", started.elapsed());
        pasted
    }

    fn enter_is_only_for_the_window_that_was_in_front(app: &NSApplication) {
        if !has_permission() {
            return;
        }
        for kind in ["plain", "sheet", "dialog"] {
            let (mut cover, front) = covered(app, kind);
            assert_eq!(front, Some(cover.pid() as i32));
            let started = Instant::now();
            assert!(remember_target());
            println!("{kind}: remembered after {:?}", started.elapsed());
            assert_eq!(press("Cmd+V"), Pasted::Sent);
            if kind == "plain" {
                run(app, Duration::from_millis(300));
                assert_eq!(press("Enter"), Pasted::Sent);
                assert!(wait_for(app, || cover.got_enter()), "no Enter");
                continue;
            }
            assert!(wait_for(app, || on_top() != cover.window), "no {kind}");
            // The dialog takes the keyboard a moment after it shows.
            run(app, Duration::from_millis(500));
            let refused = Pasted::OnlyCopied(Blocked::NotInFront);
            assert_eq!(press("Enter"), refused);
            assert_eq!(press("Cmd+V"), Pasted::Sent);
            run(app, Duration::from_millis(500));
            assert!(!cover.got_enter(), "the {kind} got Enter");
            // Who opens Hoardling with the question on the screen has seen it.
            assert!(remember_target());
            assert_eq!(press("Enter"), Pasted::Sent);
            assert!(wait_for(app, || cover.got_enter()), "no Enter");
        }
    }

    fn a_hung_app_holds_nobody_up(app: &NSApplication) {
        if !has_permission() {
            return;
        }
        let (cover, front) = covered(app, "plain");
        assert_eq!(front, Some(cover.pid() as i32));
        assert!(remember_target());
        // SAFETY: a signal to a child that is still there.
        assert_eq!(unsafe { libc::kill(cover.pid() as i32, libc::SIGSTOP) }, 0);
        let refused = Pasted::OnlyCopied(Blocked::NotInFront);
        let started = Instant::now();
        assert_eq!(press("Enter"), refused);
        assert!(started.elapsed() < Duration::from_secs(1));
        let started = Instant::now();
        assert!(remember_target());
        let took = started.elapsed();
        println!("remembered a hung app after {took:?}");
        assert!(took < Duration::from_millis(200));
        // Its window is not known now.
        assert_eq!(press("Enter"), refused);
    }
}

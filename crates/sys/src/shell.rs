#[cfg(target_os = "macos")]
use crate::macos::paste::remember_target;
#[cfg(windows)]
use crate::windows::paste::remember_target;
use crate::{Error, Event, HotkeyProblem};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

// By their width in pixels.
#[cfg(windows)]
const DRAWINGS: [(u32, &[u8]); 4] = [
    (
        16,
        include_bytes!("../../../packaging/icon/hoardling-16.png"),
    ),
    (
        20,
        include_bytes!("../../../packaging/icon/hoardling-20.png"),
    ),
    (
        24,
        include_bytes!("../../../packaging/icon/hoardling-24.png"),
    ),
    (
        32,
        include_bytes!("../../../packaging/icon/hoardling-32.png"),
    ),
];
#[cfg(target_os = "macos")]
const DRAWING: &[u8] = include_bytes!("../../../packaging/icon/hoardlingTemplate@2x.png");
// Windows has room for 128 units, and the last one has to be zero.
const LONGEST_TOOLTIP: usize = 127;
const NAME: &str = "Hoardling";
const ERROR_HOTKEY_NOT_REGISTERED: i32 = 1419;

// Both crates take a global `Send + Sync` handler, but the OS calls it from the
// message loop of the thread that created the manager. The callback is `Rc`,
// so it lives in a thread local and the handler is a plain function that looks
// it up. Called from any other thread it finds nothing and drops the event.
thread_local! {
    static ROUTER: RefCell<Option<Router>> = const { RefCell::new(None) };
}

static CLAIMED: AtomicBool = AtomicBool::new(false);

struct Router {
    on_event: Rc<dyn Fn(Event)>,
    hotkeys: Rc<RefCell<BTreeMap<u32, Key>>>,
    open: MenuId,
    pause: MenuId,
    quit: MenuId,
}

struct Key {
    hotkey: HotKey,
    /// As the user wrote it.
    text: String,
    /// False once `register_again` could not get it back.
    held: bool,
}

struct Claim;

impl Claim {
    fn take() -> Result<Claim, Error> {
        if CLAIMED.swap(true, Ordering::AcqRel) {
            return Err(Error::Os("the shell is already running".into()));
        }
        Ok(Claim)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        CLAIMED.store(false, Ordering::Release);
    }
}

pub struct Shell {
    manager: GlobalHotKeyManager,
    hotkeys: Rc<RefCell<BTreeMap<u32, Key>>>,
    tray: TrayIcon,
    pause_item: CheckMenuItem,
    skipping: Cell<bool>,
    open_item: MenuItem,
    quit_item: MenuItem,
    _claim: Claim,
}

impl Shell {
    /// Call on the main thread once its event loop is running, and keep the
    /// loop running: it delivers the events. Only one `Shell` can exist at a
    /// time. Do not drop it from inside the callback for a tray click. The
    /// callback runs on the loop's stack, so it should only post the event.
    pub fn new(on_event: Rc<dyn Fn(Event)>) -> Result<Shell, Error> {
        let claim = Claim::take()?;
        // The hotkey and tray crates accept a handler once per process; an
        // event that arrives before it is set switches them to a channel for
        // good. So install first, and leave these plain fns installed for the
        // life of the process. Without a router they drop the event.
        GlobalHotKeyEvent::set_event_handler(Some(on_hotkey));
        MenuEvent::set_event_handler(Some(Arc::new(on_menu)));
        TrayIconEvent::set_event_handler(Some(on_tray));
        let manager = GlobalHotKeyManager::new().map_err(|e| Error::Os(e.to_string()))?;
        let hotkeys = Rc::new(RefCell::new(BTreeMap::new()));

        let open = MenuItem::new("Open", true, None);
        let pause_item = CheckMenuItem::new("Pause recording", true, false, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::with_items(&[&open, &pause_item, &PredefinedMenuItem::separator(), &quit])
            .map_err(os_error)?;
        let tray = build_tray(menu)?;

        ROUTER.with(|router| {
            *router.borrow_mut() = Some(Router {
                on_event,
                hotkeys: hotkeys.clone(),
                open: open.id().clone(),
                pause: pause_item.id().clone(),
                quit: quit.id().clone(),
            });
        });
        Ok(Shell {
            manager,
            hotkeys,
            tray,
            pause_item,
            skipping: Cell::default(),
            open_item: open,
            quit_item: quit,
            _claim: claim,
        })
    }

    /// After an error the icon still shows the old state. That happens while
    /// there is no taskbar, for one.
    pub fn set_paused(&self, on: bool) -> Result<(), Error> {
        self.pause_item.set_checked(on);
        self.draw_icon(on)
    }

    /// The next copy is left out, or that is over. The mark in the menu is only for a pause.
    pub fn set_skipping(&self, text: Option<&str>) -> Result<(), Error> {
        self.skipping.set(text.is_some());
        self.set_tooltip(text.unwrap_or(NAME))?;
        self.draw_icon(self.pause_item.is_checked())
    }

    /// The three entries of the menu in the tray, which are in English until this is called.
    pub fn set_words(&self, [open, pause, quit]: [&str; 3]) {
        self.open_item.set_text(open);
        self.pause_item.set_text(pause);
        self.quit_item.set_text(quit);
    }

    fn draw_icon(&self, paused: bool) -> Result<(), Error> {
        let icon = make_icon(paused || self.skipping.get())?;
        set_tray_icon(&self.tray, icon).map_err(os_error)
    }

    /// The hotkeys go on working without the icon. It stays hidden when the
    /// taskbar is made anew.
    pub fn set_tray_visible(&self, on: bool) -> Result<(), Error> {
        self.tray.set_visible(on).map_err(os_error)?;
        if on {
            // Windows did not take a new picture while it was hidden.
            self.draw_icon(self.pause_item.is_checked())?;
        }
        Ok(())
    }

    /// The caller never passes anything out of a clip.
    pub fn set_tooltip(&self, text: &str) -> Result<(), Error> {
        let text = fit_tooltip(text);
        self.tray.set_tooltip(Some(text)).map_err(os_error)
    }

    /// Replaces the hotkey with that id, if there is one. When the new keys are
    /// refused, the old ones go on working. `Error::Os` can also mean that the
    /// new keys work but the system did not let go of the old ones.
    pub fn set_hotkey(&self, id: u32, keys: &str) -> Result<(), Error> {
        let hotkey = parse_hotkey(keys)?;
        let owner = self
            .hotkeys
            .borrow()
            .iter()
            .find(|(_, key)| key.hotkey.id() == hotkey.id())
            .map(|(owner, _)| *owner);
        match owner {
            Some(owner) if owner == id => return self.renew(id, hotkey, keys),
            Some(_) => return Err(Error::Hotkey(keys.to_string(), HotkeyProblem::Taken)),
            None => {}
        }
        self.register(hotkey, keys)?;
        let key = Key {
            hotkey,
            text: keys.to_string(),
            held: true,
        };
        let old = self.hotkeys.borrow_mut().insert(id, key);
        old.map_or(Ok(()), |old| self.release(old))
    }

    pub fn clear_hotkey(&self, id: u32) -> Result<(), Error> {
        let old = self.hotkeys.borrow_mut().remove(&id);
        old.map_or(Ok(()), |old| self.release(old))
    }

    /// For the moments after which the system may have dropped our hotkeys,
    /// which [`crate::wake`] tells about. Returns the ones it did not give back.
    /// They keep their id and are tried again the next time. On Windows the tray
    /// icon is drawn again too, since a new taskbar can have another scaling. If
    /// that fails, it stays as it was.
    pub fn register_again(&self) -> Vec<(u32, Error)> {
        let keys: Vec<(u32, HotKey, String)> = self
            .hotkeys
            .borrow()
            .iter()
            .map(|(id, key)| (*id, key.hotkey, key.text.clone()))
            .collect();
        if cfg!(windows) {
            let _ = self.draw_icon(self.pause_item.is_checked());
        }
        let mut refused = Vec::new();
        for (id, hotkey, text) in keys {
            if let Err(error) = self.renew(id, hotkey, &text) {
                refused.push((id, error));
            }
        }
        refused
    }

    // The system may have dropped a hotkey without a word, so this asks anew.
    fn renew(&self, id: u32, hotkey: HotKey, keys: &str) -> Result<(), Error> {
        // Fails when the system has dropped it.
        let _ = self.manager.unregister(hotkey);
        let result = self.register(hotkey, keys);
        let key = Key {
            hotkey,
            text: keys.to_string(),
            held: result.is_ok(),
        };
        self.hotkeys.borrow_mut().insert(id, key);
        result
    }

    fn register(&self, hotkey: HotKey, keys: &str) -> Result<(), Error> {
        let refused = |problem| Error::Hotkey(keys.to_string(), problem);
        // macOS takes these without a word and then never delivers them.
        if cfg!(target_os = "macos") && is_reserved(&hotkey) {
            return Err(refused(HotkeyProblem::Reserved));
        }
        self.manager.register(hotkey).map_err(|error| match error {
            global_hotkey::Error::AlreadyRegistered(_) if is_reserved(&hotkey) => {
                refused(HotkeyProblem::Reserved)
            }
            global_hotkey::Error::AlreadyRegistered(_) => refused(HotkeyProblem::Taken),
            global_hotkey::Error::FailedToRegister(_) => refused(HotkeyProblem::NotAKey),
            other => Error::Os(format!("cannot register the hotkey: {other}")),
        })
    }

    fn release(&self, key: Key) -> Result<(), Error> {
        if !key.held {
            return Ok(());
        }
        self.manager.unregister(key.hotkey).or_else(|_| {
            // Nothing is left to release if the system had dropped it already.
            let error = std::io::Error::last_os_error();
            if cfg!(windows) && error.raw_os_error() == Some(ERROR_HOTKEY_NOT_REGISTERED) {
                return Ok(());
            }
            Err(Error::Os(format!("the old hotkey is still held: {error}")))
        })
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // The manager gives the hotkeys back when it goes, after this. The
        // callback goes here, once nothing is borrowed any more.
        drop(ROUTER.take());
    }
}

fn on_hotkey(event: GlobalHotKeyEvent) {
    if event.state() != HotKeyState::Pressed {
        return;
    }
    dispatch(|router| {
        let hotkeys = router.hotkeys.borrow();
        let (id, _) = hotkeys
            .iter()
            .find(|(_, key)| key.hotkey.id() == event.id())?;
        Some(Event::Hotkey(*id))
    });
}

fn on_menu(event: MenuEvent) {
    dispatch(|router| {
        let id = &event.id;
        if *id == router.open {
            Some(Event::TrayOpen)
        } else if *id == router.pause {
            Some(Event::TrayPause)
        } else if *id == router.quit {
            Some(Event::TrayQuit)
        } else {
            None
        }
    });
}

fn on_tray(event: TrayIconEvent) {
    let TrayIconEvent::Click {
        button,
        button_state,
        ..
    } = event
    else {
        return;
    };
    match (button, button_state) {
        // The menu is about to take the front, and an event that is posted comes after that.
        (_, MouseButtonState::Down) => {
            remember_target();
        }
        (MouseButton::Left, MouseButtonState::Up) => dispatch(|_| Some(Event::TrayOpen)),
        _ => {}
    }
}

fn os_error(error: impl std::fmt::Display) -> Error {
    Error::Os(error.to_string())
}

fn build_tray(menu: Menu) -> Result<TrayIcon, Error> {
    let icon = make_icon(false)?;
    let builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(NAME);
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(icon);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_icon(icon);
    builder.build().map_err(os_error)
}

fn set_tray_icon(tray: &TrayIcon, icon: Icon) -> tray_icon::Result<()> {
    #[cfg(target_os = "macos")]
    return tray.set_icon_templated(Some(icon));
    #[cfg(not(target_os = "macos"))]
    tray.set_icon(Some(icon))
}

fn make_icon(paused: bool) -> Result<Icon, Error> {
    #[cfg(windows)]
    let drawing = drawing_for(taskbar_dpi());
    #[cfg(target_os = "macos")]
    let drawing = DRAWING;
    let (pixels, size) = icon_pixels(drawing, paused)?;
    // Only macOS looks at the scale: two pixels of the drawing to a point.
    Icon::from_rgba_with_scale(pixels, size, size, 2.0).map_err(os_error)
}

/// The drawing that Windows does not have to resize, or else the next larger one.
/// shortcut: none is larger than 32 pixels, add 40 and 48 if it looks soft above 200 %.
#[cfg(windows)]
fn drawing_for(dpi: u32) -> &'static [u8] {
    let wanted = 16 * dpi / 96;
    let fitting = DRAWINGS.iter().find(|(size, _)| *size >= wanted);
    fitting.unwrap_or(&DRAWINGS[DRAWINGS.len() - 1]).1
}

/// Zero while there is no taskbar. That gives the smallest drawing, until the
/// icon is drawn again.
#[cfg(windows)]
fn taskbar_dpi() -> u32 {
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    // SAFETY: the class name is a constant, and a window that is gone gives zero.
    unsafe {
        FindWindowW(windows::core::w!("Shell_TrayWnd"), None)
            .map_or(0, |taskbar| GetDpiForWindow(taskbar))
    }
}

/// The drawing as rows of RGBA, and its width, which is its height too.
fn icon_pixels(drawing: &[u8], paused: bool) -> Result<(Vec<u8>, u32), Error> {
    let mut reader = png::Decoder::new(Cursor::new(drawing))
        .read_info()
        .map_err(os_error)?;
    let size = reader.info().width;
    let mut pixels = vec![0; (size * size * 4) as usize];
    reader.next_frame(&mut pixels).map_err(os_error)?;
    if paused {
        for alpha in pixels.iter_mut().skip(3).step_by(4) {
            *alpha = *alpha / 5 * 2;
        }
    }
    Ok((pixels, size))
}

fn fit_tooltip(text: &str) -> &str {
    let mut units = 0;
    let end = text.char_indices().find(|(_, c)| {
        units += c.len_utf16();
        units > LONGEST_TOOLTIP
    });
    end.map_or(text, |(end, _)| &text[..end])
}

// The callback may call back into the shell, so no borrow is held while it runs.
fn dispatch(pick: impl FnOnce(&Router) -> Option<Event>) {
    let found = ROUTER.with(|router| {
        let router = router.borrow();
        let router = router.as_ref()?;
        Some((router.on_event.clone(), pick(router)?))
    });
    if let Some((on_event, event)) = found {
        contained(|| on_event(event));
    }
}

/// Runs a callback on behalf of the system. A panic stops here, because the
/// system's code below us cannot be unwound. A release build has already
/// ended by then.
pub(crate) fn contained(callback: impl FnOnce()) {
    let _ = catch_unwind(AssertUnwindSafe(callback));
}

fn parse_hotkey(keys: &str) -> Result<HotKey, Error> {
    let bad = || Error::Hotkey(keys.to_string(), HotkeyProblem::NotAKey);
    let text = keys
        .split('+')
        .map(|part| {
            let part = part.trim();
            match part.to_ascii_lowercase().as_str() {
                "win" | "windows" => "super",
                _ => part,
            }
        })
        .collect::<Vec<_>>()
        .join("+");
    let hotkey = HotKey::from_str(&text).map_err(|_| bad())?;
    let system = Modifiers::CONTROL | Modifiers::ALT | Modifiers::META;
    let allowed = hotkey.mods.intersects(system) || is_function_key(hotkey.key);
    if !allowed || needs_event_tap(hotkey.key) {
        return Err(bad());
    }
    Ok(hotkey)
}

fn is_function_key(key: Code) -> bool {
    let name = key.to_string();
    name.strip_prefix('F')
        .is_some_and(|number| number.parse().is_ok_and(|n: u8| (1..=24).contains(&n)))
}

// On macOS the hotkey crate would listen to every key press for these.
fn needs_event_tap(key: Code) -> bool {
    cfg!(target_os = "macos")
        && matches!(
            key,
            Code::MediaPlayPause
                | Code::MediaTrackNext
                | Code::MediaTrackPrevious
                | Code::MediaFastForward
                | Code::MediaRewind
        )
}

/// Whether it is Windows itself that refused these keys. It holds them the way
/// any program would and does not say who does, so this goes by what a fresh
/// Windows holds: the ones below, and most of those with the Windows key. F12
/// is there because Microsoft documents that it belongs to debuggers.
#[cfg(windows)]
fn is_reserved(hotkey: &HotKey) -> bool {
    let (ctrl, alt, shift) = (Modifiers::CONTROL, Modifiers::ALT, Modifiers::SHIFT);
    let held = [
        (alt, Code::Tab),
        (alt | shift, Code::Tab),
        (ctrl | alt, Code::Tab),
        (ctrl, Code::Escape),
        (ctrl | shift, Code::Escape),
        (ctrl | alt, Code::Delete),
        (alt, Code::F4),
        (Modifiers::empty(), Code::F12),
    ];
    hotkey.mods.contains(Modifiers::META)
        || held.iter().any(|(mods, key)| hotkey.matches(mods, key))
}

#[cfg(target_os = "macos")]
use crate::macos::system_keys::is_reserved;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn hotkey_text_parses() {
        let want = HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyV);
        assert_eq!(parse_hotkey("Alt+Shift+V").unwrap().id(), want.id());
        assert_eq!(parse_hotkey(" alt + shift + v ").unwrap().id(), want.id());

        let system = parse_hotkey("Win+Shift+V").unwrap().id();
        assert_eq!(parse_hotkey("Cmd+Shift+V").unwrap().id(), system);
        assert_eq!(parse_hotkey("Super+Shift+V").unwrap().id(), system);
        assert_ne!(system, want.id());
    }

    #[test]
    fn a_function_key_needs_no_modifier() {
        let f9 = HotKey::new(None, Code::F9);
        assert_eq!(parse_hotkey("f9").unwrap().id(), f9.id());
        assert!(parse_hotkey("Shift+F24").is_ok());
        for text in ["F", "F0", "F25", "Space", "Shift+Enter"] {
            assert!(parse_hotkey(text).is_err(), "{text}");
        }
    }

    fn alpha_total(pixels: &[u8]) -> u32 {
        let alphas = pixels.iter().skip(3).step_by(4);
        alphas.map(|alpha| u32::from(*alpha)).sum()
    }

    #[test]
    fn icon_has_a_mark_and_dims_when_paused() {
        #[cfg(windows)]
        let drawings = DRAWINGS;
        #[cfg(target_os = "macos")]
        let drawings = [(36, DRAWING)];
        for (width, drawing) in drawings {
            let (pixels, size) = icon_pixels(drawing, false).unwrap();
            assert_eq!(size, width);
            // The lower middle is inside the bundle, the corner is not.
            let alpha_at = |x: u32, y: u32| pixels[((y * size + x) * 4 + 3) as usize];
            assert_eq!(alpha_at(size / 2, size * 7 / 8), 255, "{size}");
            assert_eq!(alpha_at(0, 0), 0, "{size}");

            let (paused, _) = icon_pixels(drawing, true).unwrap();
            assert!(alpha_total(&paused) < alpha_total(&pixels) / 2, "{size}");
            assert!(alpha_total(&paused) > 0, "{size}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_drawing_fits_the_scaling() {
        for (percent, size) in [
            (100, 16),
            (125, 20),
            (150, 24),
            (175, 32),
            (200, 32),
            (300, 32),
        ] {
            let (_, width) = icon_pixels(drawing_for(96 * percent / 100), false).unwrap();
            assert_eq!(width, size, "{percent} %");
        }
    }

    #[test]
    fn a_long_tooltip_is_cut_between_characters() {
        assert_eq!(fit_tooltip("Hoardling"), "Hoardling");
        let full = "a".repeat(LONGEST_TOOLTIP);
        assert_eq!(fit_tooltip(&full), full);
        assert_eq!(fit_tooltip(&format!("{full}b")), full);
        // Each of these takes two units, so the last unit stays free.
        let wide = "\u{1f5c2}".repeat(100);
        assert_eq!(fit_tooltip(&wide).chars().count(), LONGEST_TOOLTIP / 2);
    }

    #[test]
    fn bad_hotkey_is_an_error() {
        for text in [
            "",
            "V",
            "Shift+V",
            "Alt+Shift",
            "Alt+V+Shift",
            "Alt++V",
            "Alt+Banana",
        ] {
            match parse_hotkey(text) {
                Err(Error::Hotkey(shown, problem)) => {
                    assert_eq!(shown, text);
                    assert_eq!(problem, HotkeyProblem::NotAKey);
                }
                other => panic!("{text:?} gave {other:?}"),
            }
        }
    }

    #[cfg(windows)]
    pub(crate) mod live {
        use super::*;
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        use windows_sys::Win32::UI::Shell::{NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
        use windows_sys::Win32::UI::WindowsAndMessaging::*;

        // The handlers and the OS hotkeys are process wide, so one shell at a time.
        // The wake tests are in it because a new taskbar is announced to all windows.
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

        pub(crate) fn exclusive() -> std::sync::MutexGuard<'static, ()> {
            ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn silent() -> Rc<dyn Fn(Event)> {
            Rc::new(|_| {})
        }

        pub(crate) fn pump_until(limit: Duration, done: impl Fn() -> bool) {
            let end = Instant::now() + limit;
            while !done() && Instant::now() < end {
                unsafe {
                    let mut msg: MSG = std::mem::zeroed();
                    while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn key(vk: u16, up: bool) -> INPUT {
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            }
        }

        #[test]
        fn replacing_a_hotkey_releases_the_old_one() {
            let _lock = exclusive();
            let shell = Shell::new(silent()).unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F9").unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F10").unwrap();

            // A second window can only take F9 if the first one gave it up.
            let other = GlobalHotKeyManager::new().unwrap();
            let f9 = parse_hotkey("Ctrl+Alt+Shift+F9").unwrap();
            assert!(other.register(f9).is_ok());
            other.unregister(f9).unwrap();

            assert!(shell.set_hotkey(2, "Ctrl+Alt+Shift+F10").is_err());
            shell.clear_hotkey(1).unwrap();
            shell.set_hotkey(2, "Ctrl+Alt+Shift+F10").unwrap();
        }

        #[test]
        fn menu_clicks_become_events() {
            let _lock = exclusive();
            let seen = Rc::new(RefCell::new(Vec::new()));
            let sink = seen.clone();
            let _shell = Shell::new(Rc::new(move |event| sink.borrow_mut().push(event))).unwrap();
            let ids = ROUTER.with(|router| {
                let router = router.borrow();
                let router = router.as_ref().unwrap();
                [
                    router.open.clone(),
                    router.pause.clone(),
                    router.quit.clone(),
                ]
            });
            for id in ids {
                on_menu(MenuEvent { id });
            }
            on_menu(MenuEvent {
                id: MenuId::new("elsewhere"),
            });
            assert_eq!(
                *seen.borrow(),
                vec![Event::TrayOpen, Event::TrayPause, Event::TrayQuit]
            );
        }

        #[test]
        fn pausing_checks_the_menu_item() {
            let _lock = exclusive();
            let shell = Shell::new(silent()).unwrap();
            assert!(!shell.pause_item.is_checked());
            shell.set_paused(true).unwrap();
            assert!(shell.pause_item.is_checked());
            shell.set_paused(false).unwrap();
            assert!(!shell.pause_item.is_checked());
        }

        #[test]
        fn skipping_a_copy_does_not_check_the_pause() {
            let _lock = exclusive();
            let shell = Shell::new(silent()).unwrap();
            shell
                .set_skipping(Some("The next copy is left out"))
                .unwrap();
            assert!(!shell.pause_item.is_checked());
            shell.set_paused(true).unwrap();
            shell.set_skipping(None).unwrap();
            assert!(shell.pause_item.is_checked());
        }

        pub(crate) fn new_taskbar(shell: &Shell) {
            unsafe {
                let message = RegisterWindowMessageW(windows_sys::w!("TaskbarCreated"));
                SendMessageW(shell.tray.window_handle(), message, 0, 0);
            }
        }

        // A taskbar that crashed takes the icon with it.
        pub(crate) fn lose_icon(shell: &Shell) {
            let lost = (0..1000).any(|id| unsafe {
                let mut icon: NOTIFYICONDATAW = std::mem::zeroed();
                icon.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                icon.hWnd = shell.tray.window_handle();
                icon.uID = id;
                Shell_NotifyIconW(NIM_DELETE, &icon) != 0
            });
            assert!(lost, "the taskbar had no icon of ours");
        }

        // The taskbar answers for the icon as it was until it has caught up.
        pub(crate) fn wait_for_icon(shell: &Shell, shown: bool) {
            let as_wanted = || shell.tray.rect().is_some() == shown;
            pump_until(Duration::from_secs(3), as_wanted);
            assert!(as_wanted(), "wanted the icon shown: {shown}");
        }

        #[test]
        fn the_taskbar_tells_its_scaling() {
            assert!(taskbar_dpi() >= 96);
        }

        #[test]
        fn a_new_taskbar_gets_the_icon_again() {
            let _lock = exclusive();
            let shell = Shell::new(silent()).unwrap();
            wait_for_icon(&shell, true);
            lose_icon(&shell);
            wait_for_icon(&shell, false);
            new_taskbar(&shell);
            wait_for_icon(&shell, true);
        }

        #[test]
        fn hidden_tray_stays_hidden() {
            let _lock = exclusive();
            let (callback, seen) = recording();
            let shell = Shell::new(callback).unwrap();
            shell.set_hotkey(6, "Ctrl+Alt+Shift+F12").unwrap();
            wait_for_icon(&shell, true);
            shell.set_tray_visible(false).unwrap();
            wait_for_icon(&shell, false);
            shell.set_paused(true).unwrap();
            shell.set_tooltip("Hoardling, paused").unwrap();
            pump_until(Duration::from_millis(500), || false);
            assert!(shell.tray.rect().is_none());
            lose_icon(&shell);
            new_taskbar(&shell);
            pump_until(Duration::from_millis(500), || false);
            assert!(shell.tray.rect().is_none());

            press(VK_F12, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(6)]);

            shell.set_tray_visible(true).unwrap();
            wait_for_icon(&shell, true);
        }

        #[test]
        fn a_second_shell_is_refused() {
            let _lock = exclusive();
            let _first = Shell::new(silent()).unwrap();
            assert!(matches!(Shell::new(silent()), Err(Error::Os(_))));
        }

        fn problem(result: Result<(), Error>) -> HotkeyProblem {
            match result {
                Err(Error::Hotkey(_, problem)) => problem,
                other => panic!("{other:?}"),
            }
        }

        #[test]
        fn taken_hotkey_has_its_reason() {
            let _lock = exclusive();
            let shell = Shell::new(silent()).unwrap();
            let other = GlobalHotKeyManager::new().unwrap();
            let f11 = parse_hotkey("Ctrl+Alt+Shift+F11").unwrap();
            other.register(f11).unwrap();
            match shell.set_hotkey(1, "ctrl+Alt+Shift+F11") {
                Err(Error::Hotkey(keys, HotkeyProblem::Taken)) => {
                    assert_eq!(keys, "ctrl+Alt+Shift+F11");
                }
                other => panic!("{other:?}"),
            }
            other.unregister(f11).unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F11").unwrap();
            assert_eq!(
                problem(shell.set_hotkey(2, "Ctrl+Alt+Shift+F11")),
                HotkeyProblem::Taken
            );
        }

        #[test]
        fn reserved_hotkey_has_its_reason() {
            let _lock = exclusive();
            let shell = Shell::new(silent()).unwrap();
            for keys in ["Ctrl+Alt+Delete", "Ctrl+Shift+Escape", "Alt+Tab", "Win+L"] {
                let problem = problem(shell.set_hotkey(1, keys));
                assert_eq!(problem, HotkeyProblem::Reserved, "{keys}");
            }
        }

        type Seen = Rc<RefCell<Vec<Event>>>;

        fn recording() -> (Rc<dyn Fn(Event)>, Seen) {
            let seen: Seen = Rc::new(RefCell::new(Vec::new()));
            let sink = seen.clone();
            (Rc::new(move |event| sink.borrow_mut().push(event)), seen)
        }

        // Presses Ctrl+Alt+Shift+<vk> and waits a bounded time for one event.
        fn press(vk: u16, seen: &Seen) {
            let mut presses = [
                key(VK_CONTROL, false),
                key(VK_MENU, false),
                key(VK_SHIFT, false),
                key(vk, false),
                key(vk, true),
                key(VK_SHIFT, true),
                key(VK_MENU, true),
                key(VK_CONTROL, true),
            ];
            let sent = unsafe {
                SendInput(
                    presses.len() as u32,
                    presses.as_mut_ptr(),
                    std::mem::size_of::<INPUT>() as i32,
                )
            };
            assert_eq!(sent as usize, presses.len());
            pump_until(Duration::from_secs(3), || !seen.borrow().is_empty());
        }

        #[test]
        fn a_pressed_hotkey_reaches_the_callback() {
            let _lock = exclusive();
            let (callback, seen) = recording();
            let shell = Shell::new(callback).unwrap();
            shell.set_hotkey(7, "Ctrl+Alt+Shift+F12").unwrap();
            press(VK_F12, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(7)]);
        }

        // What sleep or an update may do: the key is gone and we were not asked.
        fn lose(keys: &str) {
            let id = parse_hotkey(keys).unwrap().id() as i32;
            unsafe {
                let class = windows_sys::w!("global_hotkey_app");
                let window = FindWindowW(class, std::ptr::null());
                assert_ne!(UnregisterHotKey(window, id), 0, "{keys} was not held");
            }
        }

        #[test]
        fn hotkeys_are_registered_again() {
            let _lock = exclusive();
            let (callback, seen) = recording();
            let shell = Shell::new(callback).unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F8").unwrap();
            shell.set_hotkey(2, "Ctrl+Alt+Shift+F9").unwrap();
            lose("Ctrl+Alt+Shift+F9");
            assert!(shell.register_again().is_empty());
            press(VK_F9, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(2)]);
            seen.borrow_mut().clear();
            press(VK_F8, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(1)]);
        }

        #[test]
        fn setting_the_same_keys_brings_a_lost_hotkey_back() {
            let _lock = exclusive();
            let (callback, seen) = recording();
            let shell = Shell::new(callback).unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F9").unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F9").unwrap();
            lose("Ctrl+Alt+Shift+F9");
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F9").unwrap();
            press(VK_F9, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(1)]);
        }

        #[test]
        fn one_failed_hotkey_does_not_stop_the_others() {
            let _lock = exclusive();
            let (callback, seen) = recording();
            let shell = Shell::new(callback).unwrap();
            for (id, keys) in [
                (1, "Ctrl+Alt+Shift+F8"),
                (2, "Ctrl+Alt+Shift+F9"),
                (3, "Ctrl+Alt+Shift+F10"),
            ] {
                shell.set_hotkey(id, keys).unwrap();
                lose(keys);
            }
            let f9 = parse_hotkey("Ctrl+Alt+Shift+F9").unwrap();
            let other = GlobalHotKeyManager::new().unwrap();
            other.register(f9).unwrap();
            match shell.register_again().as_slice() {
                [(2, Error::Hotkey(keys, HotkeyProblem::Taken))] => {
                    assert_eq!(keys, "Ctrl+Alt+Shift+F9");
                }
                refused => panic!("{refused:?}"),
            }
            for (key, id) in [(VK_F8, 1), (VK_F10, 3)] {
                seen.borrow_mut().clear();
                press(key, &seen);
                assert_eq!(*seen.borrow(), vec![Event::Hotkey(id)]);
            }

            other.unregister(f9).unwrap();
            assert!(shell.register_again().is_empty());
            seen.borrow_mut().clear();
            press(VK_F9, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(2)]);
        }

        #[test]
        fn a_refused_hotkey_can_be_bound_anew() {
            let _lock = exclusive();
            let (callback, seen) = recording();
            let shell = Shell::new(callback).unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F9").unwrap();
            lose("Ctrl+Alt+Shift+F9");
            let f9 = parse_hotkey("Ctrl+Alt+Shift+F9").unwrap();
            let other = GlobalHotKeyManager::new().unwrap();
            other.register(f9).unwrap();
            assert_eq!(shell.register_again().len(), 1);

            let again = shell.set_hotkey(1, "Ctrl+Alt+Shift+F9");
            assert_eq!(problem(again), HotkeyProblem::Taken);
            other.unregister(f9).unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F9").unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F10").unwrap();
            press(VK_F10, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(1)]);
            other.register(f9).unwrap();
        }

        #[test]
        fn a_lost_hotkey_can_be_replaced_and_cleared() {
            let _lock = exclusive();
            let shell = Shell::new(silent()).unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F9").unwrap();
            lose("Ctrl+Alt+Shift+F9");
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F10").unwrap();
            lose("Ctrl+Alt+Shift+F10");
            shell.clear_hotkey(1).unwrap();
            shell.clear_hotkey(1).unwrap();
        }

        #[test]
        fn a_dropped_shell_gives_its_hotkeys_back() {
            let _lock = exclusive();
            let shell = Shell::new(silent()).unwrap();
            shell.set_hotkey(1, "Ctrl+Alt+Shift+F9").unwrap();
            drop(shell);
            let other = GlobalHotKeyManager::new().unwrap();
            let f9 = parse_hotkey("Ctrl+Alt+Shift+F9").unwrap();
            other.register(f9).unwrap();
        }

        #[test]
        fn a_panicking_callback_does_not_end_the_program() {
            let _lock = exclusive();
            let (callback, seen) = recording();
            let shell = Shell::new(Rc::new(move |event| {
                callback(event);
                panic!("on purpose");
            }))
            .unwrap();
            shell.set_hotkey(4, "Ctrl+Alt+Shift+F12").unwrap();
            press(VK_F12, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(4)]);
        }

        #[test]
        fn a_shell_made_after_another_was_dropped_still_gets_hotkeys() {
            let _lock = exclusive();
            drop(Shell::new(silent()).unwrap());
            let (callback, seen) = recording();
            let shell = Shell::new(callback).unwrap();
            shell.set_hotkey(3, "Ctrl+Alt+Shift+F12").unwrap();
            press(VK_F12, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(3)]);
        }

        #[test]
        fn a_failed_replace_keeps_the_old_key_working() {
            let _lock = exclusive();
            let (callback, seen) = recording();
            let shell = Shell::new(callback).unwrap();
            shell.set_hotkey(5, "Ctrl+Alt+Shift+F8").unwrap();
            let other = GlobalHotKeyManager::new().unwrap();
            other
                .register(parse_hotkey("Ctrl+Alt+Shift+F11").unwrap())
                .unwrap();
            assert!(shell.set_hotkey(5, "Ctrl+Alt+Shift+F11").is_err());
            press(VK_F8, &seen);
            assert_eq!(*seen.borrow(), vec![Event::Hotkey(5)]);
        }
    }
}

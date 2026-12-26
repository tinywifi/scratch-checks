// Which program a copy came from, and the title of its window.

use hoardling_core::{App, Seen, Source};
use windows::Win32::Foundation::{ERROR_SUCCESS, GetLastError, HWND, LPARAM, SetLastError};
use windows::Win32::System::DataExchange::GetClipboardOwner;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetShellWindow, InternalGetWindowText, IsWindowVisible,
};
use windows::core::BOOL;

use super::owner::{executable, file_name, process_of, sequence};
use crate::origin::{Front, clean_title, settle};

// Browsers cut titles long before this, and the end of one matters.
const MAX_TITLE_UNITS: usize = 1 << 15;

/// What the system tells about a copy at the moment it is made.
#[derive(Clone)]
pub(super) struct Look {
    pub(super) sequence: u32,
    owner: Option<(u32, App)>,
    front: Option<InFront>,
    titles: Option<Titles>,
}

#[derive(Clone)]
struct InFront {
    /// A window handle, which only counts as a number between threads.
    window: usize,
    pid: u32,
    app: App,
    is_own: bool,
}

#[derive(Clone)]
struct Titles {
    owner: Seen,
    front: Seen,
}

/// Call this as soon as the clipboard changes, before focus or a title moves
/// on. It only asks the system, never another program, so it is quick enough
/// for the listener's callback even when the program that copied has hung.
pub(super) fn look(title: bool) -> Look {
    // Taken first, so that a copy made during the rest counts as a later one.
    let sequence = sequence();
    // SAFETY: plain queries with no pointers.
    let (front, own_pid) = unsafe { (GetForegroundWindow(), GetCurrentProcessId()) };
    look_at(sequence, clipboard_owner(), Some(front), own_pid, title)
}

fn clipboard_owner() -> Option<HWND> {
    // SAFETY: plain query. It fails when nobody owns the clipboard.
    unsafe { GetClipboardOwner() }.ok()
}

fn look_at(
    sequence: u32,
    owner: Option<HWND>,
    front: Option<HWND>,
    own_pid: u32,
    title: bool,
) -> Look {
    let front = front.and_then(|window| {
        let pid = process_of(window)?;
        Some(InFront {
            window: window.0 as usize,
            pid,
            app: app_of(pid),
            is_own: pid == own_pid,
        })
    });
    let owner = owner.and_then(process_of).map(|pid| (pid, app_of(pid)));
    let mut look = Look {
        sequence,
        owner,
        front,
        titles: None,
    };
    if title {
        look.titles = Some(look.read_titles());
    }
    look
}

impl Look {
    /// Where the copy came from, without the address of a page.
    pub(super) fn source(self, title: bool) -> Source {
        let titles = title.then(|| self.titles.clone().unwrap_or_else(|| self.read_titles()));
        let titles = titles.unwrap_or(Titles {
            owner: Seen::Missing,
            front: Seen::Missing,
        });
        let front = match self.front {
            Some(front) if front.is_own => Front::Own(front.app),
            Some(front) => Front::Other(front.app, titles.front),
            None => Front::Unknown,
        };
        let owner = self.owner.map(|(_, app)| (app, titles.owner));
        settle(owner, front, title)
    }

    fn read_titles(&self) -> Titles {
        let front = self.front.as_ref();
        let title_in_front =
            front.map_or(Seen::Missing, |front| title(HWND(front.window as *mut _)));
        let owner = match (&self.owner, front) {
            (Some((pid, _)), Some(front)) if front.pid == *pid => title_in_front.clone(),
            // Clipboard owners are mostly hidden windows, so look for the one
            // the user sees.
            (Some((pid, _)), _) => titled_window_of(*pid).map_or(Seen::Missing, title),
            (None, _) => Seen::Missing,
        };
        Titles {
            owner,
            front: title_in_front,
        }
    }
}

fn app_of(pid: u32) -> App {
    let path = executable(pid);
    App {
        program: path.as_deref().and_then(file_name),
        path,
    }
}

fn title(window: HWND) -> Seen {
    // The desktop has a title that nobody ever sees.
    // SAFETY: plain query.
    if window == unsafe { GetShellWindow() } {
        return Seen::Missing;
    }
    let mut buf = vec![0u16; MAX_TITLE_UNITS];
    // SAFETY: the slice is valid for the call. GetWindowTextW would send a
    // message to windows of our own process; this one never sends any.
    let (len, error) = unsafe {
        SetLastError(ERROR_SUCCESS);
        (InternalGetWindowText(window, &mut buf), GetLastError())
    };
    if len <= 0 && error != ERROR_SUCCESS {
        return Seen::Unreadable;
    }
    let len = usize::try_from(len).unwrap_or(0).min(buf.len());
    clean_title(&String::from_utf16_lossy(&buf[..len]))
}

/// The window nearest the front, which is the one used last.
fn titled_window_of(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        found: Option<HWND>,
    }

    unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` is the struct below, which outlives the enumeration.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        // SAFETY: plain query.
        let visible = unsafe { IsWindowVisible(window) }.as_bool();
        if visible
            && process_of(window) == Some(search.pid)
            && matches!(title(window), Seen::Text(_))
        {
            search.found = Some(window);
        }
        search.found.is_none().into()
    }

    let mut search = Search { pid, found: None };
    // Stopping early counts as an error, so the result says nothing.
    // SAFETY: the callback runs only during this call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    search.found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::clipboard;
    use crate::windows::owner::is_same_copy;
    use crate::{Copied, Fields};
    use hoardling_core::Wanted;
    use std::io::{BufRead, BufReader, Lines, Write};
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::sync::mpsc::{self, TryRecvError};
    use std::sync::{Mutex, MutexGuard, OnceLock};
    use std::thread;
    use std::time::{Duration, Instant};
    use std::{env, fs};
    use windows::Win32::Foundation::{HANDLE, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_BOTTOM,
        HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SMTO_NORMAL, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW, SetWindowPos, WM_NULL, WM_RENDERFORMAT,
        WNDCLASSW, WS_CHILD, WS_EX_NOPARENTNOTIFY, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    const ROLE: &str = "HOARDLING_ORIGIN_TEST";
    const HELPER: &str = "origin-helper.exe";
    const PAGE: &[u8] =
        b"Version:0.9\r\nSourceURL:https://ann:secret@example.com/page\r\n<!--StartFragment-->hi<!--EndFragment-->\0";
    const OTHER_PAGE: &[u8] =
        b"Version:0.9\r\nSourceURL:https://example.com/other\r\n<!--StartFragment-->ho<!--EndFragment-->\0";

    /// A second program. It opens its windows and takes the clipboard through a
    /// hidden one.
    struct Program {
        child: Child,
        output: Lines<BufReader<ChildStdout>>,
        windows: Vec<usize>,
        _turn: MutexGuard<'static, ()>,
    }

    impl Program {
        /// `job` is one of
        /// - `page`: puts a page on the clipboard, and another at `copy_again`,
        /// - `hang`: puts a page there and never answers a message again,
        /// - `deliver`: offers a page and delivers it when asked,
        /// - the number of a frame window to put its own window into.
        fn start(job: &str, titles: &[&str]) -> Program {
            static COPY: OnceLock<std::path::PathBuf> = OnceLock::new();

            let turn = turn();
            // Its own file name tells it apart from the program running the tests.
            let copy = COPY.get_or_init(|| {
                let own = env::current_exe().unwrap();
                let copy = own.with_file_name(HELPER);
                fs::copy(&own, &copy).unwrap();
                copy
            });
            let mut role = vec![job];
            role.extend(titles);
            let mut child = Command::new(copy)
                .args(["--exact", "windows::origin::tests::helper_program"])
                .args(["--ignored", "--nocapture"])
                .env(ROLE, role.join("|"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let output = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut program = Program {
                child,
                output,
                windows: Vec::new(),
                _turn: turn,
            };
            let ready = program.wait_for("windows");
            program.windows = ready
                .split_whitespace()
                .map(|window| window.parse().unwrap())
                .collect();
            program
        }

        fn wait_for(&mut self, word: &str) -> String {
            self.output
                .by_ref()
                .map_while(Result::ok)
                .find_map(|line| line.strip_prefix(word).map(str::to_string))
                .expect("the helper program stopped")
        }

        fn copy_again(&mut self) {
            writeln!(self.child.stdin.as_ref().unwrap()).unwrap();
            self.wait_for("copied");
        }

        fn window(&self, at: usize) -> HWND {
            HWND(self.windows[at] as *mut _)
        }
    }

    impl Drop for Program {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    // The clipboard belongs to the whole desktop session, so tests take turns.
    fn turn() -> MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    #[ignore = "the second program, started by the other tests"]
    fn helper_program() {
        let Ok(role) = env::var(ROLE) else {
            return;
        };
        let mut role = role.split('|');
        let job = role.next().unwrap();
        let windows: Vec<String> = role
            .map(|title| {
                let window = open_window(title);
                // Leaves the first one nearest the front.
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                unsafe { SetWindowPos(window, Some(HWND_BOTTOM), 0, 0, 0, 0, flags) }.unwrap();
                (window.0 as usize).to_string()
            })
            .collect();
        let owner = open_hidden_window();
        match job {
            "page" | "hang" => copy(owner, Some(PAGE)),
            "deliver" => copy(owner, None),
            frame => open_app_window(HWND(frame.parse::<usize>().unwrap() as *mut _)),
        }
        println!("\nwindows {}", windows.join(" "));
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for _ in std::io::stdin().lines() {
                tx.send(()).unwrap();
            }
        });
        loop {
            if job != "hang" {
                pump();
            }
            match rx.try_recv() {
                Ok(()) => {
                    copy(owner, Some(OTHER_PAGE));
                    println!("\ncopied");
                }
                Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(5)),
                Err(TryRecvError::Disconnected) => return,
            }
        }
    }

    fn pump() {
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn open_window(title: &str) -> HWND {
        let title = wide(title);
        unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                50,
                50,
                300,
                200,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap()
    }

    unsafe extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_RENDERFORMAT {
            put(Some(PAGE));
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    fn register_class(class: PCWSTR) {
        let info = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: class,
            ..Default::default()
        };
        unsafe { RegisterClassW(&info) };
    }

    fn open_app_window(frame: HWND) {
        let class = w!("Windows.UI.Core.CoreWindow");
        register_class(class);
        unsafe {
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                class,
                PCWSTR::null(),
                WS_CHILD,
                0,
                0,
                10,
                10,
                Some(frame),
                None,
                None,
                None,
            )
            .unwrap();
        }
    }

    fn open_hidden_window() -> HWND {
        let class = w!("HoardlingOriginOwner");
        register_class(class);
        unsafe {
            CreateWindowExW(
                Default::default(),
                class,
                w!("hidden owner"),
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
        }
        .unwrap()
    }

    fn copy(owner: HWND, page: Option<&[u8]>) {
        let opened = (0..100).any(|_| {
            let opened = unsafe { OpenClipboard(Some(owner)) }.is_ok();
            if !opened {
                thread::sleep(Duration::from_millis(20));
            }
            opened
        });
        assert!(opened, "the test could not open the clipboard");
        unsafe { EmptyClipboard() }.unwrap();
        put(page);
        unsafe { CloseClipboard() }.unwrap();
    }

    /// Without a page it is only promised.
    fn put(page: Option<&[u8]>) {
        unsafe {
            let html = RegisterClipboardFormatW(w!("HTML Format"));
            let Some(page) = page else {
                let _ = SetClipboardData(html, None);
                return;
            };
            let global = GlobalAlloc(GMEM_MOVEABLE, page.len()).unwrap();
            let ptr = GlobalLock(global);
            std::ptr::copy_nonoverlapping(page.as_ptr(), ptr as *mut u8, page.len());
            let _ = GlobalUnlock(global);
            SetClipboardData(html, Some(HANDLE(global.0))).unwrap();
        }
    }

    fn text(text: &str) -> Seen {
        Seen::Text(text.to_string())
    }

    fn judge(owner: Option<HWND>, front: Option<HWND>, own_pid: u32) -> Source {
        look_at(0, owner, front, own_pid, true).source(true)
    }

    fn read_page() -> Copied {
        let with = Fields {
            title: true,
            address: true,
            ..Fields::default()
        };
        let copied = clipboard::read(&|_| Wanted::All, with);
        copied.unwrap().unwrap()
    }

    fn assert_is_helper(source: &Source) {
        assert_eq!(source.program.as_deref(), Some(HELPER));
        let expected = env::current_exe().unwrap().with_file_name(HELPER);
        let path = source.path.as_deref().unwrap();
        assert_eq!(
            fs::canonicalize(path).unwrap(),
            fs::canonicalize(expected).unwrap()
        );
    }

    fn own_name() -> String {
        let own = env::current_exe().unwrap();
        own.file_name().unwrap().to_string_lossy().into_owned()
    }

    fn close(window: HWND) {
        unsafe { DestroyWindow(window) }.unwrap();
    }

    #[test]
    fn owner_wins_over_the_window_in_front() {
        let _program = Program::start("page", &["Invoice", "Older invoice"]);
        let front = open_window("Letter");
        let source = judge(clipboard_owner(), Some(front), 0);
        close(front);
        assert_is_helper(&source);
        assert_eq!(source.front.program, Some(own_name()));
        assert!(source.window_title == text("Invoice"));
        assert!(!source.guessed);
    }

    #[test]
    fn of_the_owners_windows_the_one_in_front_counts() {
        let program = Program::start("page", &["Invoice", "Older invoice"]);
        let source = judge(clipboard_owner(), Some(program.window(1)), 0);
        assert!(source.window_title == text("Older invoice"));
        assert!(!source.guessed);
    }

    #[test]
    fn a_helper_without_a_window_is_named_and_the_title_is_a_guess() {
        let _program = Program::start("page", &[]);
        let front = open_window("Letter");
        let source = judge(clipboard_owner(), Some(front), 0);
        let nothing_in_front = judge(clipboard_owner(), None, 0);
        close(front);
        assert_is_helper(&source);
        assert!(source.window_title == text("Letter"));
        assert!(source.guessed);
        assert_is_helper(&nothing_in_front);
        assert_eq!(nothing_in_front.window_title, Seen::Missing);
        assert!(!nothing_in_front.guessed);
    }

    #[test]
    fn a_window_that_has_no_title_is_not_one_that_is_gone() {
        assert_eq!(title(unsafe { GetShellWindow() }), Seen::Missing);
        let window = open_window("");
        assert_eq!(title(window), Seen::Missing);
        close(window);
        assert_eq!(title(window), Seen::Unreadable);
    }

    #[test]
    fn the_end_of_an_endless_title_is_kept() {
        let window = open_window(&format!("Inbox {} Private", "x".repeat(4096)));
        let title = title(window);
        close(window);
        let Seen::Text(title) = title else {
            panic!("{title:?}");
        };
        assert!(title.starts_with("Inbox ") && title.ends_with(" Private"));
    }

    #[test]
    fn an_unknown_owner_is_a_guess_but_never_ourselves() {
        let front = open_window("Letter");
        let source = judge(None, Some(front), 0);
        let ours = judge(None, Some(front), unsafe { GetCurrentProcessId() });
        close(front);
        assert_eq!(source.program, Some(own_name()));
        assert_eq!(source.front.program, Some(own_name()));
        assert!(source.window_title == text("Letter"));
        assert!(source.guessed);

        assert_eq!((ours.program, ours.path), (None, None));
        assert_eq!(ours.front, App::default());
        assert_eq!(ours.window_title, Seen::Unreadable);
        assert!(!ours.guessed);

        // A handle that is no longer a window.
        let unknown = judge(Some(front), None, 0);
        assert_eq!((unknown.program, unknown.front), (None, App::default()));
        assert_eq!(unknown.window_title, Seen::Unreadable);
    }

    #[test]
    fn title_is_not_read_without_a_need() {
        let _program = Program::start("page", &["Invoice"]);
        let copied = clipboard::read(&|_| Wanted::All, Fields::default());
        let source = copied.unwrap().unwrap().source;
        assert_is_helper(&source);
        assert_eq!(source.window_title, Seen::Missing);
        assert_eq!(source.page_address, Seen::Missing);

        let look = look(false);
        assert!(look.titles.is_none());
        assert_eq!(look.clone().source(false).window_title, Seen::Missing);
        assert!(look.source(true).window_title == text("Invoice"));
    }

    #[test]
    fn a_store_app_is_found_inside_its_frame() {
        let (tx, rx) = mpsc::channel();
        let (stop, stopped) = mpsc::channel::<()>();
        // The frame has to answer while the other program moves in.
        let frame = thread::spawn(move || {
            let frame = open_window("Photos");
            tx.send(frame.0 as usize).unwrap();
            while stopped.recv_timeout(Duration::from_millis(5)) == Err(TIMEOUT) {
                pump();
            }
        });
        let window = rx.recv().unwrap();
        let program = Program::start(&window.to_string(), &[]);
        let source = judge(None, Some(HWND(window as *mut _)), 0);
        drop(program);
        drop(stop);
        frame.join().unwrap();
        assert_is_helper(&source);
        assert!(source.window_title == text("Photos"));
    }

    const TIMEOUT: mpsc::RecvTimeoutError = mpsc::RecvTimeoutError::Timeout;

    #[test]
    fn a_program_that_never_answers_does_not_hold_us_up() {
        let program = Program::start("hang", &["Invoice"]);
        let answered = unsafe {
            SendMessageTimeoutW(
                program.window(0),
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_NORMAL,
                200,
                None,
            )
        };
        assert_eq!(answered.0, 0, "the helper should not answer");

        let start = Instant::now();
        let source = look(true).source(true);
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_is_helper(&source);
        assert!(source.window_title == text("Invoice"));
    }

    #[test]
    fn a_stuck_window_of_our_own_does_not_hold_us_up() {
        let (tx, rx) = mpsc::channel();
        let stuck = thread::spawn(move || {
            tx.send(open_window("Stuck").0 as usize).unwrap();
            thread::sleep(Duration::from_secs(2));
        });
        let window = HWND(rx.recv().unwrap() as *mut _);
        let start = Instant::now();
        assert!(title(window) == text("Stuck"));
        assert!(start.elapsed() < Duration::from_secs(1));
        stuck.join().unwrap();
    }

    #[test]
    fn the_page_address_comes_without_the_password() {
        let _program = Program::start("page", &["Invoice"]);
        let source = read_page().source;
        assert_is_helper(&source);
        assert!(source.window_title == text("Invoice"));
        assert!(source.page_address == text("https://example.com/page"));
        assert!(!source.guessed);
    }

    #[test]
    fn the_source_stays_that_of_the_moment_of_the_copy() {
        let program = Program::start("page", &["Invoice"]);
        // Tells the listener that titles are wanted.
        read_page();
        clipboard::remember_source();
        drop(program);
        let _turn = turn();
        assert_eq!(clipboard_owner(), None);
        let source = read_page().source;
        assert_is_helper(&source);
        assert!(source.window_title == text("Invoice"));
    }

    #[test]
    fn a_later_copy_by_another_program_has_its_own_source() {
        let first = Program::start("page", &["Invoice"]);
        read_page();
        clipboard::remember_source();
        drop(first);
        let _second = Program::start("page", &["Other"]);
        assert!(read_page().source.window_title == text("Other"));
    }

    #[test]
    fn a_later_copy_by_the_same_owner_has_its_own_address() {
        let mut program = Program::start("page", &["Invoice"]);
        clipboard::remember_source();
        let owner = clipboard_owner();
        program.copy_again();
        assert_eq!(clipboard_owner(), owner);
        let copied = read_page();
        assert!(copied.source.page_address == text("https://example.com/other"));
        assert_eq!(copied.capture.formats[0].data, b"ho");
    }

    #[test]
    fn a_copy_without_an_owner_has_an_address() {
        let _turn = turn();
        let owner = open_hidden_window();
        copy(owner, Some(PAGE));
        close(owner);
        assert_eq!(clipboard_owner(), None);
        assert!(read_page().source.page_address == text("https://example.com/page"));
    }

    #[test]
    fn a_page_delivered_on_request_keeps_its_source() {
        let _program = Program::start("deliver", &["Invoice"]);
        clipboard::remember_source();
        let promised = sequence();
        let source = read_page().source;
        // Past the test harness's capture: it shows whether delivering counts
        // as a change to the clipboard.
        let _ = writeln!(
            std::io::stderr(),
            "clipboard number: {promised} promised, {} delivered",
            sequence()
        );
        assert!(source.window_title == text("Invoice"));
        assert!(source.page_address == text("https://example.com/page"));
        // What was delivered to us does not make it another copy.
        assert!(is_same_copy(promised));
    }
}

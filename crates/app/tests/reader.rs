use hoardling::reader::{read_text_with, run_child};
use hoardling_sys::ocr::OcrError;
use std::io::{self, BufRead, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio, exit};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const HOARDLING: &str = env!("CARGO_BIN_EXE_hoardling");
const LONG: Duration = Duration::from_secs(30);
const MOST_TEXT: usize = 8 << 20;

// This executable plays three parts: the tests, the program that reads the
// image, and an app that is killed while it waits for that program.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--read-image") => stand_in(),
        Some("--app") => app(&args[1]),
        Some("--linger") => thread::sleep(Duration::from_secs(8)),
        _ => run_tests(args.iter().find(|arg| !arg.starts_with("--"))),
    }
}

fn run_tests(filter: Option<&String>) {
    let tests: &[(&str, fn())] = &[
        ("text_comes_back_unchanged", text_comes_back_unchanged),
        ("slow_child_is_killed", slow_child_is_killed),
        ("cancel_kills_the_child", cancel_kills_the_child),
        ("held_pipes_do_not_hang", held_pipes_do_not_hang),
        ("cancelled_before_start", cancelled_before_start),
        ("child_ends_with_the_app", child_ends_with_the_app),
        ("exit_codes_become_errors", exit_codes_become_errors),
        ("crash_does_not_show_the_text", crash_does_not_show_the_text),
        (
            "large_image_does_not_deadlock",
            large_image_does_not_deadlock,
        ),
        ("too_much_text_is_refused", too_much_text_is_refused),
        (
            "unusable_image_is_refused_before_start",
            unusable_image_is_refused_before_start,
        ),
        ("missing_program_is_an_error", missing_program_is_an_error),
        (
            "child_gets_little_environment",
            child_gets_little_environment,
        ),
        ("child_has_lower_priority", child_has_lower_priority),
        #[cfg(windows)]
        ("child_has_no_console", child_has_no_console),
        ("app_answers_the_flag", app_answers_the_flag),
        #[cfg(any(windows, target_os = "macos"))]
        ("app_reads_an_image", app_reads_an_image),
    ];

    let mut failed = 0;
    for (name, test) in tests {
        if filter.is_some_and(|filter| !name.contains(filter.as_str())) {
            continue;
        }
        let passed = std::panic::catch_unwind(test).is_ok();
        println!("test {name} ... {}", if passed { "ok" } else { "FAILED" });
        failed += i32::from(!passed);
    }
    if failed > 0 {
        eprintln!("{failed} tests failed");
        exit(101);
    }
}

#[expect(clippy::zombie_processes, reason = "leaving one behind is the test")]
fn stand_in() -> ! {
    // Looks at the image without taking it from the input.
    let start = io::stdin().lock().fill_buf().unwrap_or_default().to_vec();
    let order = start.get(24..).unwrap_or_default();
    let order = order
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let order = String::from_utf8_lossy(order).into_owned();
    let (name, value) = order.split_once(' ').unwrap_or((&order, ""));

    if name == "flood" {
        flood();
    }
    run_child(|png| match name {
        "hang" => hang(value),
        "no-language" => Err(OcrError::NoLanguage),
        "bad-image" => Err(OcrError::BadImage),
        "failed" => Err(OcrError::Failed("the engine\r\nis busy".into())),
        "crash" => panic!("secret words"),
        // Leaves a process behind that holds the pipes of the answer.
        "leftover" => {
            Command::new(this_program())
                .arg("--linger")
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            Ok("text".into())
        }
        "long" => Ok("a".repeat(value.parse().unwrap())),
        "environment" => Ok(std::env::vars().map(|(name, _)| name + "\n").collect()),
        "priority" => Ok(lower_priority().to_string()),
        #[cfg(windows)]
        // SAFETY: a plain query, which answers 0 without a console.
        "console" => Ok(unsafe { windows::Win32::System::Console::GetConsoleCP() }.to_string()),
        "size" => Ok(png.len().to_string()),
        _ => Ok("Grüße\r\n  two\n".into()),
    })
}

// Writes more than a pipe holds before it reads any input.
fn flood() -> ! {
    let _ = io::stderr().write_all(&vec![b'e'; 1 << 20]);
    io::stdout().write_all(&vec![b'a'; 4 << 20]).unwrap();
    let size = io::copy(&mut io::stdin().lock(), &mut io::sink()).unwrap();
    println!("{size}");
    exit(0)
}

fn hang(port: &str) -> ! {
    let mut test = TcpStream::connect((Ipv4Addr::LOCALHOST, port.parse().unwrap())).unwrap();
    test.write_all(&std::process::id().to_le_bytes()).unwrap();
    loop {
        thread::sleep(LONG);
    }
}

#[cfg(unix)]
fn lower_priority() -> bool {
    // The test itself may have been started with any nice value.
    // SAFETY: reads the nice values of this process and its parent.
    unsafe {
        let parent = libc::getppid() as libc::id_t;
        libc::getpriority(libc::PRIO_PROCESS, 0) > libc::getpriority(libc::PRIO_PROCESS, parent)
    }
}

#[cfg(windows)]
fn lower_priority() -> bool {
    use windows::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass,
    };
    // SAFETY: the pseudo handle of this process is always valid.
    unsafe { GetPriorityClass(GetCurrentProcess()) == BELOW_NORMAL_PRIORITY_CLASS.0 }
}

fn app(port: &str) {
    let _ = read(&image(&format!("hang {port}")));
}

fn this_program() -> PathBuf {
    std::env::current_exe().unwrap()
}

fn read(png: &[u8]) -> Result<String, OcrError> {
    read_text_with(&this_program(), LONG, png, &AtomicBool::new(false))
}

fn header(width: u32, height: u32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png
}

fn image(order: &str) -> Vec<u8> {
    let mut png = header(10, 10);
    png.extend_from_slice(order.as_bytes());
    png.push(b'\n');
    png
}

struct Caller(TcpListener);

impl Caller {
    fn new() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        Caller(listener)
    }

    fn port(&self) -> u16 {
        self.0.local_addr().unwrap().port()
    }

    fn image(&self) -> Vec<u8> {
        image(&format!("hang {}", self.port()))
    }

    fn wait_for_child(&self) -> HangingChild {
        let deadline = Instant::now() + LONG;
        let mut stream = loop {
            match self.0.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            assert!(Instant::now() < deadline, "the child did not start");
            thread::sleep(Duration::from_millis(5));
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut pid = [0; 4];
        stream.read_exact(&mut pid).unwrap();
        HangingChild {
            pid: u32::from_le_bytes(pid),
            stream,
        }
    }
}

struct HangingChild {
    pid: u32,
    stream: TcpStream,
}

impl HangingChild {
    // The system closes the connection when the process ends.
    fn assert_gone(mut self) {
        match self.stream.read(&mut [0]) {
            Ok(0) => {}
            Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
            other => panic!("process {} is still running: {other:?}", self.pid),
        }
    }

    fn assert_reaped(self) {
        if cfg!(target_os = "linux") {
            assert!(!Path::new(&format!("/proc/{}", self.pid)).exists());
        }
        self.assert_gone();
    }
}

fn text_comes_back_unchanged() {
    assert_eq!(read(&image("read")), Ok("Grüße\r\n  two\n".into()));
}

fn slow_child_is_killed() {
    let caller = Caller::new();
    let limit = Duration::from_secs(2);
    let png = caller.image();
    let cancel = AtomicBool::new(false);
    thread::scope(|scope| {
        let started = Instant::now();
        let reading = scope.spawn(|| read_text_with(&this_program(), limit, &png, &cancel));
        let child = caller.wait_for_child();
        let result = reading.join().unwrap();
        let took = started.elapsed();

        assert_eq!(result, Err(OcrError::Failed("it took too long".into())));
        assert!(took >= limit && took < limit * 2, "{took:?}");
        child.assert_reaped();
    });
}

fn cancel_kills_the_child() {
    let caller = Caller::new();
    let png = caller.image();
    let cancel = AtomicBool::new(false);
    thread::scope(|scope| {
        let reading = scope.spawn(|| read_text_with(&this_program(), LONG, &png, &cancel));
        let child = caller.wait_for_child();

        cancel.store(true, Ordering::Relaxed);
        let cancelled = Instant::now();
        let result = reading.join().unwrap();
        let took = cancelled.elapsed();
        println!("cancelled in {took:?}");

        assert_eq!(result, Err(OcrError::Failed("it was cancelled".into())));
        // Generous, because a busy test machine can stall either process.
        assert!(took < Duration::from_millis(500), "{took:?}");
        child.assert_reaped();
    });
}

fn held_pipes_do_not_hang() {
    let started = Instant::now();
    let limit = Duration::from_secs(2);
    let png = image("leftover");
    let result = read_text_with(&this_program(), limit, &png, &AtomicBool::new(false));
    assert_eq!(result, Err(OcrError::Failed("it took too long".into())));
    assert!(started.elapsed() < Duration::from_secs(5));
}

fn cancelled_before_start() {
    let result = read_text_with(
        Path::new("no such program"),
        LONG,
        &image("read"),
        &AtomicBool::new(true),
    );
    assert_eq!(result, Err(OcrError::Failed("it was cancelled".into())));
}

fn child_ends_with_the_app() {
    let caller = Caller::new();
    let mut app = Command::new(this_program())
        .args(["--app", &caller.port().to_string()])
        .spawn()
        .unwrap();
    let child = caller.wait_for_child();
    app.kill().unwrap();
    app.wait().unwrap();
    child.assert_gone();
}

fn exit_codes_become_errors() {
    assert_eq!(read(&image("no-language")), Err(OcrError::NoLanguage));
    assert_eq!(read(&image("bad-image")), Err(OcrError::BadImage));
    assert_eq!(
        read(&image("failed")),
        Err(OcrError::Failed("the engine is busy".into()))
    );
}

fn crash_does_not_show_the_text() {
    let Err(OcrError::Failed(message)) = read(&image("crash")) else {
        panic!("a crash should be a failure");
    };
    assert!(message.contains("stopped unexpectedly"), "{message}");
    assert!(!message.contains("secret"), "{message}");
}

fn large_image_does_not_deadlock() {
    let mut png = image("flood");
    png.resize(40 << 20, 0);
    let text = read(&png).unwrap();
    assert_eq!(text.len(), (4 << 20) + "41943040\n".len());
    assert!(text.ends_with("a41943040\n"));

    let mut png = image("size");
    png.resize(40 << 20, 0);
    assert_eq!(read(&png), Ok("41943040".into()));
}

fn too_much_text_is_refused() {
    let most = read(&image(&format!("long {MOST_TEXT}")));
    assert_eq!(most.map(|text| text.len()), Ok(MOST_TEXT));
    assert_eq!(
        read(&image(&format!("long {}", MOST_TEXT + 1))),
        Err(OcrError::Failed("there is too much text".into()))
    );
}

fn unusable_image_is_refused_before_start() {
    let refused = |png: &[u8]| {
        let result = read_text_with(
            Path::new("no such program"),
            LONG,
            png,
            &AtomicBool::new(false),
        );
        assert_eq!(result, Err(OcrError::BadImage));
    };
    refused(b"");
    refused(b"not an image, although it is long enough to be one");
    refused(&header(0, 10));
    refused(&header(10_000, 10_001));
    refused(&header(u32::MAX, u32::MAX));
    let mut png = header(10, 10);
    png.resize((128 << 20) + 1, 0);
    refused(&png);
}

fn missing_program_is_an_error() {
    let result = read_text_with(
        Path::new("no such program"),
        LONG,
        &image("read"),
        &AtomicBool::new(false),
    );
    let Err(OcrError::Failed(message)) = result else {
        panic!("{result:?}");
    };
    assert!(message.contains("could not be started"), "{message}");
}

fn child_gets_little_environment() {
    let names = read(&image("environment")).unwrap();
    let allowed: &[&str] = if cfg!(windows) {
        &["SYSTEMROOT", "SYSTEMDRIVE", "WINDIR"]
    } else {
        // macOS adds the last one to every process that uses its frameworks.
        &["HOME", "TMPDIR", "__CF_USER_TEXT_ENCODING"]
    };
    for name in names.lines() {
        assert!(allowed.contains(&name.to_uppercase().as_str()), "{name}");
    }
}

fn child_has_lower_priority() {
    assert_eq!(read(&image("priority")), Ok("true".into()));
}

#[cfg(windows)]
fn child_has_no_console() {
    assert_eq!(read(&image("console")), Ok("0".into()));
}

fn ask_app(png: &[u8]) -> Output {
    let mut app = Command::new(HOARDLING)
        .arg("--read-image")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The app may refuse the image and exit before it has read all of it.
    let _ = app.stdin.take().unwrap().write_all(png);
    app.wait_with_output().unwrap()
}

fn app_answers_the_flag() {
    for png in [b"no image".to_vec(), Vec::new(), header(20_000, 20_000)] {
        let output = ask_app(&png);
        assert_eq!(output.status.code(), Some(4));
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
    }
    if cfg!(target_os = "linux") {
        let output = ask_app(&header(10, 10));
        assert_eq!(output.status.code(), Some(5));
        assert!(output.stdout.is_empty() && !output.stderr.is_empty());
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn app_reads_an_image() {
    let png = include_bytes!("../../sys/tests/fixtures/two_lines.png");
    let text = read_text_with(Path::new(HOARDLING), LONG, png, &AtomicBool::new(false)).unwrap();
    assert!(text.to_lowercase().contains("clipboard"), "{text}");
}

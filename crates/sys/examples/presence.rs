//! Tries Touch ID or Windows Hello by hand, with a made-up key and away from every history.
//!
//! cargo run -p hoardling-sys --example presence
//!   makes a key, asks for it twice, and removes it
//! cargo run -p hoardling-sys --example presence -- available
//!   only says what this computer has, and asks nothing
//! cargo run -p hoardling-sys --example presence -- keep FILE
//! cargo run -p hoardling-sys --example presence -- open FILE
//! cargo run -p hoardling-sys --example presence -- forget FILE
//!   the same in three steps, to see what a new finger, a new build of this program or another
//!   computer changes in between
use hoardling_sys::presence::{self, PresenceError};
use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::num::NonZeroIsize;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

const KEY: &[u8; 32] = b"a made-up key to try this out ..";
const REASON: &str = "try out the unlocking";

type Window = Option<NonZeroIsize>;
type Outcome = Result<(), Box<dyn Error + Send + Sync>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => with_window(whole_trial),
        ["available"] => {
            println!("This computer has: {:?}", presence::available());
            println!("A PC without a TPM: {}", presence::weak_on_this_pc());
            Ok(())
        }
        ["keep", file] => with_window(|window| keep(file, window)),
        ["open", file] => with_window(|window| ask(&std::fs::read(file)?, window)),
        ["forget", file] => std::fs::read(file)
            .map_err(Into::into)
            .and_then(|blob| remove(&blob))
            .inspect(|()| println!("You can delete {file} now.")),
        _ => Err("use it without arguments, or with: available, keep, open or forget".into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("FAILED: {e}");
            ExitCode::FAILURE
        }
    }
}

fn whole_trial(window: Window) -> Outcome {
    let blob = make(window)?;
    let asked = ask(&blob, window).and_then(|()| ask(&blob, window));
    // Also after an error, so that nothing stays behind.
    remove(&blob)?;
    asked?;
    if cfg!(windows) {
        match presence::unguard(&blob, REASON, window) {
            Err(PresenceError::Gone(_)) => println!("After that it is gone, as it should be."),
            other => return Err(format!("after removing it: {:?}", other.map(|_| "a key")).into()),
        }
    }
    println!("Everything worked.");
    Ok(())
}

// The file comes first, because without it nobody would know the name of the key.
fn keep(file: &str, window: Window) -> Outcome {
    let mut out = File::create_new(file)?;
    let kept = make(window).and_then(|blob| {
        out.write_all(&blob).or_else(|e| {
            remove(&blob)?;
            Err(e.into())
        })
    });
    if kept.is_err() {
        let _ = std::fs::remove_file(file);
    }
    kept
}

fn make(window: Window) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>> {
    match presence::available() {
        Some(kind) => println!("This computer has: {kind:?}"),
        None => return Err("this computer has neither Touch ID nor Windows Hello set up".into()),
    }
    println!("Making a key. Windows may ask twice, a Mac does not ask yet.");
    let name = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let blob = presence::guard(KEY, &format!("trial {name}"), REASON, window)?;
    println!("Made. What would be stored has {} bytes.", blob.len());
    Ok(blob)
}

fn ask(blob: &[u8], window: Window) -> Outcome {
    println!("Asking for the key. Now the system asks you once.");
    let key = presence::unguard(blob, REASON, window)?;
    if key[..] != KEY[..] {
        return Err("another key came back".into());
    }
    println!("The right key came back.");
    Ok(())
}

fn remove(blob: &[u8]) -> Outcome {
    presence::forget(blob)?;
    println!("Removed what the system kept.");
    Ok(())
}

// Windows ties its question to a window, which has to go on answering while the question is open.
#[cfg(windows)]
fn with_window(work: impl FnOnce(Window) -> Outcome + Send) -> Outcome {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, WINDOW_EX_STYLE,
        WM_QUIT, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::w;
    // SAFETY: a window of a class that every Windows has, on this thread, with a loop for its
    // messages. The last message comes from the other thread once the work is done.
    unsafe {
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("Hoardling: trying Windows Hello"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            200,
            200,
            600,
            400,
            None,
            None,
            None,
            None,
        )?;
        let window = NonZeroIsize::new(window.0 as isize);
        let this_thread = GetCurrentThreadId();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let done = work(window);
                let _ = PostThreadMessageW(this_thread, WM_QUIT, WPARAM(0), LPARAM(0));
                done
            });
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                DispatchMessageW(&message);
            }
            worker.join().unwrap()
        })
    }
}

#[cfg(not(windows))]
fn with_window(work: impl FnOnce(Window) -> Outcome) -> Outcome {
    work(None)
}

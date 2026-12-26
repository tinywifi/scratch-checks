//! Hoardling is built without a console of its own, and so is this test. It
//! starts itself to print something the way Hoardling does.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        hoardling::cli::attach_console();
        println!("{}", hoardling::cli::VERSION);
        eprintln!("an error");
    } else {
        parent::main();
    }
}

#[cfg(windows)]
mod parent {
    use hoardling::cli::VERSION;
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{
        AllocConsole, COORD, GetStdHandle, ReadConsoleOutputCharacterW, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };

    pub fn main() {
        let both_piped = child().output().unwrap();

        unsafe { AllocConsole().unwrap() };
        // Without handles of our own, children get none from us either, like
        // those that a console starts.
        let ours = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|stream| unsafe {
            let handle = GetStdHandle(stream).unwrap_or_default();
            SetStdHandle(stream, HANDLE::default()).unwrap();
            (stream, handle)
        });
        let one_piped = child().stdout(Stdio::piped()).spawn().unwrap();
        let one_piped = one_piped.wait_with_output().unwrap();
        let screen_without_output = screen();
        child().status().unwrap();
        let screen_with_output = screen();
        let from_cmd = Command::new("cmd")
            .raw_arg(format!("/d /c \"\"{}\" --version | findstr .\"", program()))
            .output()
            .unwrap();
        for (stream, handle) in ours {
            unsafe { SetStdHandle(stream, handle).unwrap() };
        }

        let version = format!("{VERSION}\n").into_bytes();
        assert_eq!(both_piped.stdout, version);
        assert_eq!(both_piped.stderr, b"an error\n");
        assert_eq!(one_piped.stdout, version);
        assert!(screen_without_output.contains("an error"));
        assert!(!screen_without_output.contains(VERSION));
        assert!(screen_with_output.contains(VERSION));
        assert_eq!(String::from_utf8_lossy(&from_cmd.stdout).trim(), VERSION);
    }

    fn program() -> String {
        std::env::current_exe().unwrap().display().to_string()
    }

    fn child() -> Command {
        let mut child = Command::new(program());
        child.arg("--version");
        child
    }

    fn screen() -> String {
        let screen = File::options()
            .read(true)
            .write(true)
            .open("CONOUT$")
            .unwrap();
        let mut text = [0; 1000];
        let mut length = 0;
        unsafe {
            let screen = HANDLE(screen.as_raw_handle());
            ReadConsoleOutputCharacterW(screen, &mut text, COORD { X: 0, Y: 0 }, &mut length)
                .unwrap();
        }
        String::from_utf16_lossy(&text[..length as usize])
    }
}

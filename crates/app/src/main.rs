#![cfg_attr(windows, windows_subsystem = "windows")]

use hoardling::backups;
use hoardling::cli::{self, Command};
use hoardling::cli_output;
use hoardling::data_folder::{HISTORY, told};
use hoardling::health::OpenFolder;
use hoardling::instance::{Answer, Server, wait_for_the_end};
use hoardling::log;
use hoardling::notice_queue::Cause;
use hoardling::screens::editor;
use hoardling::settings::{self, Settings};
use hoardling::startup::{self, Rights, first_or_sent, open_history};
use hoardling::view::{self, Gate, View};
use hoardling_core::{Error, Opened};
use hoardling_sys::{notice, rights};
use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

fn main() -> ExitCode {
    // A child that reads images must do nothing else first.
    hoardling::reader::run_if_child();
    log::watch_panics();

    let args: Vec<OsString> = env::args_os().skip(1).collect();
    // For the uninstaller, so it is not in the help.
    if args == ["give-back-win-v"] {
        return print(give_back_win_v(), None);
    }
    let command = match cli::parse(args) {
        Ok(Command::Help) => return print(Ok(cli::help().into()), None),
        Ok(Command::Version) => return print(Ok(format!("{}\n", cli::VERSION).into()), None),
        Ok(command) => command,
        Err(e) => return print(Err(e), None),
    };
    let dir = match &command {
        // It does not get our environment, so the folder can be another one than ours.
        Command::Elevated(folder, _) => folder.clone(),
        _ => settings::data_dir(),
    };
    let starts = matches!(
        command,
        Command::Start { .. } | Command::Elevated(..) | Command::Show
    );
    if !starts {
        return print(startup::send(&dir, &command), None);
    }
    let hidden = command == Command::Start { hidden: true };
    let (first, open_folder) = match &command {
        Command::Elevated(_, old) => {
            startup::take_over(&dir, || rights::starter(*old), startup::WAIT_FOR_OLD)
        }
        _ => first_or_sent(&dir, &command),
    };
    let ((first, open_folder), rights) = match &command {
        Command::Start { .. } | Command::Show => {
            startup::ask_for_rights((first, open_folder), hidden)
        }
        _ => ((first, open_folder), Rights::default()),
    };
    let answer = match first {
        Ok((server, dir)) => return run(dir, server, hidden, open_folder, rights),
        Err(answer) => answer,
    };
    let notice = open_folder.as_ref().map(told);
    let why = together(answer.as_ref().err(), notice.as_ref());
    let code = print(answer, notice);
    // Whoever started it from the desktop sees nothing of what was printed.
    if !why.is_empty() {
        let shown = slint::spawn_local(async move { view::give_up(&why, end) });
        let _ = shown.map(|_| slint::run_event_loop_until_quit());
    }
    code
}

fn together(why: Option<&String>, notice: Option<&String>) -> String {
    let why = why.map(|why| format!("{}.", why.trim_end_matches('.')));
    let all: Vec<&str> = why.iter().chain(notice).map(String::as_str).collect();
    all.join(" ")
}

/// `folder` is the one that `instance::claim` gave. Nothing may be read or written elsewhere.
fn run(
    folder: PathBuf,
    server: Server,
    hidden: bool,
    open_folder: Option<OpenFolder>,
    rights: Rights,
) -> ExitCode {
    log::keep_in(&folder);
    let notice = open_folder.as_ref().map(told);
    let shown = notice.clone();
    // The system's icons and hotkeys need an event loop that is running.
    let started = slint::spawn_local(async move {
        // Nobody waits in front of the screen for one that starts with the computer.
        let patience = Duration::from_secs(if hidden { 30 } else { 5 });
        let began = SystemTime::now();
        open_history(
            folder.join(HISTORY),
            Instant::now() + patience,
            move |opened| {
                let started = start(&folder, hidden, opened, open_folder, began, rights);
                // It may exist only this once.
                follow(
                    started.map_err(|why| together(Some(&why), notice.as_ref())),
                    server,
                );
            },
        );
    });
    let ran = started
        .map_err(|e| e.to_string())
        .and_then(|_| slint::run_event_loop_until_quit().map_err(|e| e.to_string()));
    View::uninstall();
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => print(
            Err(format!("Hoardling cannot open windows here: {e}")),
            shown,
        ),
    }
}

/// Lets commands in, last of all, so that every one of them finds the view.
fn follow(started: Result<Arc<Gate>, String>, server: Server) {
    let listening = match started {
        Ok(gate) => {
            let same = gate.clone();
            server.listen(
                move || gate.control_on.load(Ordering::SeqCst),
                move |command| view::obey(command, &same, view::post),
            )
        }
        Err(why) => {
            view::give_up(&why, end);
            server.listen(|| false, move |command| end_or_explain(&command, &why))
        }
    };
    if let Err(e) = listening {
        view::post(Box::new(move |view| {
            let why = format!("The command line cannot reach Hoardling: {e}.");
            view.tell(Cause::CommandLine, &why);
        }));
    }
}

fn end() {
    let _ = slint::quit_event_loop();
}

// Without a history or a clipboard there is nothing else to do.
fn end_or_explain(command: &Command, why: &str) -> Answer {
    if command.quits() {
        end();
        wait_for_the_end();
    }
    Err(why.into())
}

/// Gives what decides about the command line.
fn start(
    dir: &Path,
    hidden: bool,
    opened: Result<Opened, Error>,
    open_folder: Option<OpenFolder>,
    began: SystemTime,
    rights: Rights,
) -> Result<Arc<Gate>, String> {
    let opened = opened.map_err(|e| format!("The history cannot be opened: {e}"))?;
    let (loaded, first) = Settings::for_start(dir);
    let paused = loaded.pause_recording;
    let platform = hoardling_sys::start(|event| {
        view::post(Box::new(move |view| view.on_event(event)));
    })
    .map_err(|e| format!("Hoardling cannot follow the clipboard: {e}"))?;
    let view = View::new(dir, opened.store, loaded, platform, view::post)
        .map_err(|e| format!("Hoardling cannot start: {e}"))?;
    view.on_start(open_folder, opened.recovered_from, began);
    view.on_rights(rights);
    editor::sweep(&view);
    view.install();
    if first {
        view.first_start();
    }
    view.watch_the_session();
    view.watch_the_front();
    backups::look(&view);
    // A build without a key cannot look for newer versions.
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(key) = hoardling::update::build_key() {
        view.watch_for_updates(hoardling::update::System, key);
    }
    // What stands in for settings that cannot be read is not what the person wants.
    if !paused && !first {
        view.look_at_login_entry();
    }
    if hidden && !first {
        view.start_hidden(notice::show);
    } else {
        view.open();
    }
    Ok(view.gate())
}

#[cfg(windows)]
fn give_back_win_v() -> Answer {
    let given_back = hoardling_sys::windows::win_v::give_back();
    given_back.map(|()| Vec::new()).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn give_back_win_v() -> Answer {
    Err("Win+V is only there on Windows".into())
}

fn print(answer: Answer, notice: Option<String>) -> ExitCode {
    #[cfg(windows)]
    cli::attach_console();
    let (mut out, mut err) = (io::stdout(), io::stderr());
    if let Some(notice) = notice {
        let _ = writeln!(err, "{notice}");
    }
    let terminal = out.is_terminal();
    cli_output::report(answer, terminal, &mut out, &mut err).into()
}

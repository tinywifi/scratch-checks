use super::owner::process_of;
use crate::shell::contained;
use crate::{Chosen, Error};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::thread;
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::{HSTRING, Result as WinResult};

pub(super) fn file(new_name: Option<&str>, then: Chosen) -> Result<(), Error> {
    on_a_thread(new_name.map(str::to_string), false, then)
}

pub(super) fn folder(then: Chosen) -> Result<(), Error> {
    on_a_thread(None, true, then)
}

// The dialog waits for the person, so it gets a thread of its own.
fn on_a_thread(new_name: Option<String>, folder: bool, then: Chosen) -> Result<(), Error> {
    let owner = our_window().map(|window| window.0 as isize);
    let spawned = thread::Builder::new()
        .name("choose a file".into())
        .spawn(move || {
            let owner = owner.map(|window| HWND(window as *mut _));
            // SAFETY: COM is only released if it was set up here, after everything of it is gone.
            let chosen = unsafe {
                let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                let chosen = ask(owner, new_name.as_deref(), folder);
                if com.is_ok() {
                    CoUninitialize();
                }
                chosen
            };
            let chosen = match chosen {
                Ok(path) => Ok(Some(path)),
                Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(None),
                Err(e) => Err(Error::Os(format!("cannot ask for a file: {}", e.message()))),
            };
            contained(|| then(chosen));
        });
    let failed = |e| Error::Os(format!("cannot ask for a file: {e}"));
    spawned.map(drop).map_err(failed)
}

// With an owner the dialog stays above our window, which takes no clicks as long as it is open.
fn our_window() -> Option<HWND> {
    // SAFETY: plain queries.
    let (front, ours) = unsafe { (GetForegroundWindow(), GetCurrentProcessId()) };
    (process_of(front) == Some(ours)).then_some(front)
}

/// # Safety
/// COM has to be set up on this thread.
unsafe fn ask(owner: Option<HWND>, new_name: Option<&str>, folder: bool) -> WinResult<PathBuf> {
    let kind = if new_name.is_some() {
        &FileSaveDialog
    } else {
        &FileOpenDialog
    };
    // SAFETY: the strings outlive the calls, and the path is freed once, after it was copied.
    unsafe {
        let dialog: IFileDialog = CoCreateInstance(kind, None, CLSCTX_INPROC_SERVER)?;
        let mut options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM;
        if folder {
            options |= FOS_PICKFOLDERS;
        }
        dialog.SetOptions(options)?;
        if let Some(name) = new_name {
            dialog.SetFileName(&HSTRING::from(name))?;
            if let Some(ending) = Path::new(name).extension() {
                dialog.SetDefaultExtension(&HSTRING::from(ending))?;
            }
        }
        dialog.Show(owner)?;
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let copied = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0 as *const _));
        Ok(copied.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    // Look at the screen: the first window saves a file with this name, the second one opens a file, the third one a folder.
    #[test]
    #[ignore = "opens a window of the system"]
    fn a_file_is_chosen() {
        for new_name in [Some("Hoardling settings.toml"), None] {
            let (tx, rx) = mpsc::channel();
            file(new_name, Box::new(move |chosen| tx.send(chosen).unwrap())).unwrap();
            println!("{:?}", rx.recv().unwrap().unwrap());
        }
        let (tx, rx) = mpsc::channel();
        folder(Box::new(move |chosen| tx.send(chosen).unwrap())).unwrap();
        println!("{:?}", rx.recv().unwrap().unwrap());
    }
}

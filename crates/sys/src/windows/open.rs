use super::elevate::is_elevated;
use crate::Error;
use crate::open::cannot_open;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Downloads, ILFree, KF_FLAG_DEFAULT, SHGetKnownFolderPath, SHOpenFolderAndSelectItems,
    SHParseDisplayName,
};
use windows::core::HSTRING;

/// Many people have moved it to another drive, so its path is asked for.
pub fn downloads() -> Result<PathBuf, Error> {
    // SAFETY: the id outlives the call. The path is copied before it is freed, once.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None);
        let path = path.map_err(|e| Error::Os(format!("cannot find the downloads: {e}")))?;
        let folder = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast_const().cast()));
        Ok(folder.into())
    }
}

pub(crate) fn mark(path: &Path) -> Result<(), Error> {
    // Whatever is started from that window could have our rights.
    if is_elevated() {
        return Err(cannot_open("Hoardling runs as administrator"));
    }
    let path = HSTRING::from(path);
    let mut item = null_mut();
    // SAFETY: the name outlives the call, the item is freed once, and a null one is allowed there.
    // COM is only released if it was set up here. It can be set up already, which is fine.
    let marked = unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        // Without a list of files it marks the item itself, in the folder that holds it.
        let marked = SHParseDisplayName(&path, None, &mut item, 0, None)
            .and_then(|()| SHOpenFolderAndSelectItems(item, None, 0));
        ILFree(Some(item));
        if com.is_ok() {
            CoUninitialize();
        }
        marked
    };
    marked.map_err(cannot_open)
}

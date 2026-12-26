//! Windows Hello keeps a key that signs only after it saw the person. The same challenge always
//! gets the same signature, because that is made with RSA PKCS #1 v1.5, and the key of the history
//! is encrypted with it. If Windows ever signs differently, the key does not come back, and that
//! shows when `unguard` is asked for the first time.
use super::owner::executable;
use crate::presence::{Kind, PresenceError, join, open, random, seal, split};
use std::ffi::c_void;
use std::num::NonZeroIsize;
use std::ptr::null_mut;
use std::slice::from_raw_parts_mut;
use std::time::Duration;
use windows::Foundation::{AsyncStatus, IAsyncOperation};
use windows::Security::Credentials::{
    KeyCredential, KeyCredentialCreationOption, KeyCredentialManager, KeyCredentialOperationResult,
    KeyCredentialRetrievalResult, KeyCredentialStatus,
};
use windows::Storage::Streams::{DataWriter, IBuffer};
use windows::UI::WindowId;
use windows::Win32::Foundation::{ERROR_INVALID_STATE, FreeLibrary, HWND};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::WinRT::IBufferByteAccess;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
};
use windows::core::{
    Error, HRESULT, HSTRING, IUnknown, Interface, PCSTR, PCWSTR, Result as WinResult, RuntimeType,
    factory, init_mta, interface_decl, s, w,
};
use zeroize::{Zeroize, Zeroizing};

const MARK: &[u8; 4] = b"whl1";
// Every program of this login shares the names of the keys.
const NAME: &str = "Hoardling history ";

// The question belongs to a window since an update of Windows 11 24H2. The windows crate does not
// have these two yet. They are in windows.security.credentials.h of that SDK, and the first three
// functions are those of IInspectable. The last ones are called RequestCreateForWindowAsync and
// RequestSignForWindowAsync there.
interface_decl! {
    unsafe trait ICreateWithWindow(ICreateWithWindow_Vtbl, ICreateWithWindow_Impl): IUnknown
        = 0x30b1b9c9_61ef_43e8_88ac_cc433b38d1a6
    {
        unsafe fn iids(&self, count: *mut u32, list: *mut *mut c_void) -> HRESULT;
        unsafe fn class_name(&self, name: *mut *mut c_void) -> HRESULT;
        unsafe fn trust_level(&self, level: *mut i32) -> HRESULT;
        unsafe fn request_create(
            &self,
            window: WindowId,
            name: *mut c_void,
            option: KeyCredentialCreationOption,
            operation: *mut *mut c_void,
        ) -> HRESULT;
    }
}

interface_decl! {
    unsafe trait ISignWithWindow(ISignWithWindow_Vtbl, ISignWithWindow_Impl): IUnknown
        = 0x050deb3b_b19c_4635_9df6_5650d66c62b1
    {
        unsafe fn iids(&self, count: *mut u32, list: *mut *mut c_void) -> HRESULT;
        unsafe fn class_name(&self, name: *mut *mut c_void) -> HRESULT;
        unsafe fn trust_level(&self, level: *mut i32) -> HRESULT;
        unsafe fn request_sign(
            &self,
            window: WindowId,
            data: *mut c_void,
            operation: *mut *mut c_void,
        ) -> HRESULT;
    }
}

impl From<Error> for PresenceError {
    fn from(error: Error) -> Self {
        let why = format!("{} ({:#x})", error.message(), error.code().0);
        // It comes after a right PIN, and a later try can work.
        if error.code() == ERROR_INVALID_STATE.to_hresult() {
            return PresenceError::NotNow(why);
        }
        PresenceError::Other(why)
    }
}

// Each of these four starts with `init_mta`, which keeps COM alive until the program ends. Without
// it this thread could borrow COM from another one, and lose it while the question is open.
pub(crate) fn available() -> Option<Kind> {
    init_mta()
        .and_then(|()| KeyCredentialManager::IsSupportedAsync())
        .and_then(|supported| supported.join())
        .unwrap_or(false)
        .then_some(Kind::WindowsHello)
}

pub(crate) fn guard(
    key: &[u8],
    name: &str,
    _reason: &str,
    window: Option<NonZeroIsize>,
) -> Result<Vec<u8>, PresenceError> {
    init_mta()?;
    let name = format!("{NAME}{name}");
    let mut challenge = [0; 32];
    random(&mut challenge)?;
    let window = window.and_then(window_id);
    let credential = credential(create(&HSTRING::from(&name), window)?)?;
    let sealed = sign(&credential, &challenge, window).and_then(|secret| seal(&secret, key));
    if sealed.is_err() {
        let _ = delete(&name);
    }
    Ok(join(MARK, &[name.as_bytes(), &challenge, &sealed?]))
}

pub(crate) fn unguard(
    blob: &[u8],
    _reason: &str,
    window: Option<NonZeroIsize>,
) -> Result<Zeroizing<Vec<u8>>, PresenceError> {
    init_mta()?;
    let [name, challenge, sealed] = parts(blob)?;
    let name = HSTRING::from(&*String::from_utf8_lossy(name));
    let credential = credential(KeyCredentialManager::OpenAsync(&name)?.join()?)?;
    let secret = sign(&credential, challenge, window.and_then(window_id))?;
    open(&secret, sealed).ok_or_else(|| PresenceError::Gone("the signature does not fit".into()))
}

pub(crate) fn forget(blob: &[u8]) -> Result<(), PresenceError> {
    init_mta()?;
    let [name, _, _] = parts(blob)?;
    delete(&String::from_utf8_lossy(name))
}

// The file can come from anywhere, and must not name the key of another program.
fn parts(blob: &[u8]) -> Result<[&[u8]; 3], PresenceError> {
    let parts: [&[u8]; 3] = split(MARK, blob)?;
    if !parts[0].starts_with(NAME.as_bytes()) {
        return Err(PresenceError::Gone(
            "it names a key of another program".into(),
        ));
    }
    Ok(parts)
}

fn delete(name: &str) -> Result<(), PresenceError> {
    let name = HSTRING::from(name);
    let found = KeyCredentialManager::OpenAsync(&name)?.join()?;
    if found.Status()? != KeyCredentialStatus::NotFound {
        KeyCredentialManager::DeleteAsync(&name)?.join()?;
    }
    Ok(())
}

fn create(name: &HSTRING, window: Option<WindowId>) -> WinResult<KeyCredentialRetrievalResult> {
    let option = KeyCredentialCreationOption::FailIfExists;
    let with_window = factory::<KeyCredentialManager, ICreateWithWindow>().ok();
    if let Some((window, manager)) = window.zip(with_window) {
        let mut operation = null_mut();
        // SAFETY: the signature is that of the header, where the name is an HSTRING that is only
        // read, and the operation is ours.
        unsafe {
            let name = std::mem::transmute_copy(name);
            let started = manager.request_create(window, name, option, &mut operation);
            if started.is_ok() {
                return IAsyncOperation::from_raw(operation).join();
            }
        }
    }
    wait_in_front(KeyCredentialManager::RequestCreateAsync(name, option)?)
}

fn request_sign(
    credential: &KeyCredential,
    data: &IBuffer,
    window: Option<WindowId>,
) -> WinResult<KeyCredentialOperationResult> {
    if let Some((window, with_window)) = window.zip(credential.cast::<ISignWithWindow>().ok()) {
        let mut operation = null_mut();
        // SAFETY: as in `create`, with a buffer that is only read.
        unsafe {
            let started = with_window.request_sign(window, data.as_raw(), &mut operation);
            if started.is_ok() {
                return IAsyncOperation::from_raw(operation).join();
            }
        }
    }
    wait_in_front(credential.RequestSignAsync(data)?)
}

// The signature is a secret here: whoever has it can open the history.
fn sign(
    credential: &KeyCredential,
    challenge: &[u8],
    window: Option<WindowId>,
) -> Result<Zeroizing<Vec<u8>>, PresenceError> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(challenge)?;
    let data = writer.DetachBuffer()?;
    let answer = request_sign(credential, &data, window)?;
    check(answer.Status()?)?;
    let signature = answer.Result()?;
    // SAFETY: the buffer has the length that it says, and nobody else uses it.
    unsafe {
        let start = signature.cast::<IBufferByteAccess>()?.Buffer()?;
        let bytes = from_raw_parts_mut(start, signature.Length()? as usize);
        let copy = Zeroizing::new(bytes.to_vec());
        bytes.zeroize();
        // Nothing should be encrypted with an empty one, which everybody knows. RSA 2048 gives 256.
        if copy.len() < 256 {
            return Err(PresenceError::Other("the signature is too short".into()));
        }
        Ok(copy)
    }
}

fn credential(answer: KeyCredentialRetrievalResult) -> Result<KeyCredential, PresenceError> {
    check(answer.Status()?)?;
    Ok(answer.Credential()?)
}

fn check(status: KeyCredentialStatus) -> Result<(), PresenceError> {
    Err(match status {
        KeyCredentialStatus::Success => return Ok(()),
        KeyCredentialStatus::UserCanceled | KeyCredentialStatus::UserPrefersPassword => {
            PresenceError::Cancelled
        }
        KeyCredentialStatus::SecurityDeviceLocked => {
            PresenceError::NotNow("Windows Hello is locked after too many tries".into())
        }
        KeyCredentialStatus::NotFound => {
            PresenceError::Gone("Windows Hello does not have the key".into())
        }
        other => PresenceError::Other(format!("Windows Hello answered with status {}", other.0)),
    })
}

// Without a window of ours the question often opens behind the program that asks. The name of its
// class is not documented. If it is another one, the question only stays where it is. The first
// window found can be that of the question before, so the search goes on after it.
fn wait_in_front<T: RuntimeType + 'static>(operation: IAsyncOperation<T>) -> WinResult<T> {
    let class = w!("Credential Dialog Xaml Host");
    for _ in 0..100 {
        if operation.Status()? != AsyncStatus::Started {
            break;
        }
        // SAFETY: looks for a window and moves it to the front, which does nothing if it is gone.
        unsafe {
            if let Ok(question) = FindWindowW(class, PCWSTR::null())
                && question != GetForegroundWindow()
                && is_of_windows(question)
            {
                let _ = SetForegroundWindow(question);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    operation.join()
}

// Every program can give its window that class, and could ask for the PIN in it.
fn is_of_windows(question: HWND) -> bool {
    let (mut pid, mut folder) = (0, [0; 260]);
    // SAFETY: plain queries, and both outlive them.
    let len = unsafe {
        GetWindowThreadProcessId(question, Some(&mut pid));
        GetSystemDirectoryW(Some(&mut folder))
    };
    let folder = String::from_utf16_lossy(folder.get(..len as usize).unwrap_or_default());
    executable(pid).is_some_and(|program| {
        program.eq_ignore_ascii_case(&format!("{folder}\\CredentialUIBroker.exe"))
    })
}

// Older systems do not have the function, and there the question belongs to no window.
fn window_id(window: NonZeroIsize) -> Option<WindowId> {
    type Convert = unsafe extern "system" fn(HWND, *mut WindowId) -> HRESULT;
    let library = w!("ext-ms-win-windowing-external-l1-1-0.dll");
    // SAFETY: the type is that of GetWindowIdFromWindow in windows.ui.interop.h. It fails for a
    // window that is gone.
    unsafe {
        with_function(library, s!("GetWindowIdFromWindow"), |function| {
            let convert: Convert = std::mem::transmute(function);
            let mut id = WindowId::default();
            let done = convert(HWND(window.get() as *mut _), &mut id);
            done.is_ok().then_some(id)
        })?
    }
}

pub(crate) fn weak_on_this_pc() -> bool {
    ask_for_tpm() != Some(0)
}

// Windows answers 0 if there is one.
fn ask_for_tpm() -> Option<u32> {
    type Ask = unsafe extern "system" fn(u32, *mut [u32; 4]) -> u32;
    // SAFETY: the type is the documented one of Tbsi_GetDeviceInfo, which fills in four numbers.
    unsafe {
        with_function(w!("tbs.dll"), s!("Tbsi_GetDeviceInfo"), |function| {
            let ask: Ask = std::mem::transmute(function);
            ask(16, &mut [0; 4])
        })
    }
}

// SAFETY: `call` has to use the function as what it is, and only until it returns.
unsafe fn with_function<T>(
    library: PCWSTR,
    name: PCSTR,
    call: impl FnOnce(unsafe extern "system" fn() -> isize) -> T,
) -> Option<T> {
    unsafe {
        let library = LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let result = GetProcAddress(library, name).map(call);
        let _ = FreeLibrary(library);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow};

    #[test]
    fn a_blob_that_is_no_use_asks_nobody() {
        let mac = join(b"tid1", &[&[1; 300], &[2; 113], &[3; 32]]);
        let other_program = join(MARK, &[b"Passwords", &[1; 32], &[2; 72]]);
        for blob in [&mac[..], b"whl1", b"", &other_program] {
            let answer = unguard(blob, "", None);
            assert!(matches!(answer, Err(PresenceError::Gone(_))), "{answer:?}");
            let answer = forget(blob);
            assert!(matches!(answer, Err(PresenceError::Gone(_))), "{answer:?}");
        }
    }

    #[test]
    fn answers_say_what_can_be_done() {
        use PresenceError::*;
        assert_eq!(check(KeyCredentialStatus::Success), Ok(()));
        assert_eq!(check(KeyCredentialStatus::UserCanceled), Err(Cancelled));
        let sorted = |status| check(status).unwrap_err();
        assert!(matches!(
            sorted(KeyCredentialStatus::SecurityDeviceLocked),
            NotNow(_)
        ));
        assert!(matches!(sorted(KeyCredentialStatus::NotFound), Gone(_)));
        assert!(matches!(
            sorted(KeyCredentialStatus::UnknownError),
            Other(_)
        ));
        let failed = |code| PresenceError::from(Error::from_hresult(HRESULT(code)));
        assert!(matches!(failed(0x8007139f_u32 as i32), NotNow(_)));
        assert!(matches!(failed(0x80004005_u32 as i32), Other(_)));
    }

    fn build() -> u32 {
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // SAFETY: the structure says its size.
        unsafe { RtlGetVersion(&mut version) }.unwrap();
        version.dwBuildNumber
    }

    #[test]
    fn what_this_windows_has_is_told_without_a_question() {
        println!("available: {:?}", available());
        // SAFETY: a window that nobody sees, of a class that every Windows has.
        let id = unsafe {
            let window = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                PCWSTR::null(),
                Default::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let id = window_id(NonZeroIsize::new(window.0 as isize).unwrap());
            DestroyWindow(window).unwrap();
            id
        };
        let manager = factory::<KeyCredentialManager, ICreateWithWindow>().map(|_| ());
        println!("a question can belong to a window: {id:?} {manager:?}");
        // Windows 11 24H2 has both.
        if build() >= 26100 {
            assert!(id.is_some_and(|id| id.Value != 0));
            assert_eq!(manager, Ok(()));
        }
        // Every Windows has the function, with or without a TPM.
        let tpm = ask_for_tpm().unwrap();
        println!("the answer about a TPM, where 0 means that there is one: {tpm:#x}");
        // The name of a key that nobody made.
        let blob = join(MARK, &[b"Hoardling history of no key", &[1; 32], &[2; 72]]);
        println!("a key that is not there: {:?}", unguard(&blob, "", None));
        println!("deleting it: {:?}", forget(&blob));
    }
}

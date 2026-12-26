use crate::http::{Body, HttpError, PROGRAM, SILENCE};
use std::ffi::c_void;
use std::mem;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_NAME_NOT_RESOLVED, ERROR_WINHTTP_REDIRECT_FAILED,
    ERROR_WINHTTP_SECURE_FAILURE, ERROR_WINHTTP_TIMEOUT, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_AUTHENTICATION, WINHTTP_DISABLE_COOKIES,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{BOOL, Error, PCSTR, PCWSTR, s, w};

const CHUNK: usize = 16 * 1024;
const MAX_REDIRECTS: u32 = 5;
const SLASH: u16 = b'/' as u16;

type Raw = *mut c_void;
type Open = unsafe extern "system" fn(PCWSTR, u32, PCWSTR, PCWSTR, u32) -> Raw;
type Connect = unsafe extern "system" fn(Raw, PCWSTR, u16, u32) -> Raw;
type OpenRequest =
    unsafe extern "system" fn(Raw, PCWSTR, PCWSTR, PCWSTR, PCWSTR, *const PCWSTR, u32) -> Raw;
type CrackUrl = unsafe extern "system" fn(PCWSTR, u32, u32, *mut URL_COMPONENTS) -> BOOL;
type SetTimeouts = unsafe extern "system" fn(Raw, i32, i32, i32, i32) -> BOOL;
type SetOption = unsafe extern "system" fn(Raw, u32, *const c_void, u32) -> BOOL;
type SendRequest =
    unsafe extern "system" fn(Raw, PCWSTR, u32, *const c_void, u32, u32, usize) -> BOOL;
type ReceiveResponse = unsafe extern "system" fn(Raw, Raw) -> BOOL;
type QueryHeaders =
    unsafe extern "system" fn(Raw, u32, PCWSTR, *mut c_void, *mut u32, *mut u32) -> BOOL;
type QueryDataAvailable = unsafe extern "system" fn(Raw, *mut u32) -> BOOL;
type ReadData = unsafe extern "system" fn(Raw, *mut c_void, u32, *mut u32) -> BOOL;
type CloseHandle = unsafe extern "system" fn(Raw) -> BOOL;

pub(crate) fn fetch(url: &str, limit: Duration, body: &mut Body) -> Result<(), HttpError> {
    let deadline = Instant::now() + limit;
    let silence = SILENCE.as_millis() as i32;
    // Locals drop in reverse order, so the handles close before the library goes.
    let library = WinHttp::load()?;
    // SAFETY: each type above is the documented signature of the function it is
    // used for, and every pointer passed outlives its call.
    unsafe {
        let address = Address::parse(&library, url)?;

        let open: Open = library.function(s!("WinHttpOpen"))?;
        let agent = wide(PROGRAM);
        let access = WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY.0;
        let none = PCWSTR::null();
        let session = library.handle(open(PCWSTR(agent.as_ptr()), access, none, none, 0))?;
        let set_timeouts: SetTimeouts = library.function(s!("WinHttpSetTimeouts"))?;
        check(set_timeouts(
            session.raw,
            silence,
            silence,
            silence,
            silence,
        ))?;
        library.set_option(
            &session,
            WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
            silence as u32,
        )?;

        let connect: Connect = library.function(s!("WinHttpConnect"))?;
        let host = PCWSTR(address.host.as_ptr());
        let connection = library.handle(connect(session.raw, host, address.port, 0))?;

        let open_request: OpenRequest = library.function(s!("WinHttpOpenRequest"))?;
        let path = PCWSTR(address.path.as_ptr());
        let flags = if address.secure {
            WINHTTP_FLAG_SECURE.0
        } else {
            0
        };
        let request = library.handle(open_request(
            connection.raw,
            w!("GET"),
            path,
            none,
            none,
            null(),
            flags,
        ))?;
        library.set_option(
            &request,
            WINHTTP_OPTION_REDIRECT_POLICY,
            WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        )?;
        library.set_option(
            &request,
            WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS,
            MAX_REDIRECTS,
        )?;
        // With authentication on, Windows may answer a server with the user's own login.
        library.set_option(
            &request,
            WINHTTP_OPTION_DISABLE_FEATURE,
            WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
        )?;

        let send: SendRequest = library.function(s!("WinHttpSendRequest"))?;
        check(send(request.raw, none, 0, null(), 0, 0, 0))?;
        let receive: ReceiveResponse = library.function(s!("WinHttpReceiveResponse"))?;
        check(receive(request.raw, null_mut()))?;
        match library.status(&request)? {
            200 => library.read_body(&request, deadline, body),
            // WinHTTP hands over the redirect itself when it may not follow it.
            300..400 => Err(HttpError::Redirect),
            status => Err(HttpError::Status(status)),
        }
    }
}

// Calling WinHTTP through the windows crate would import winhttp.dll and load
// it with the program, so it is loaded by hand and let go of again.
struct WinHttp(HMODULE);

impl WinHttp {
    fn load() -> Result<Self, HttpError> {
        // SAFETY: loads a system library from the system folder only.
        unsafe { LoadLibraryExW(w!("winhttp.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .map(WinHttp)
            .map_err(|e| HttpError::Failed(format!("cannot load winhttp.dll: {e}")))
    }

    /// # Safety
    /// `T` must be the function pointer type of `name`.
    unsafe fn function<T: Copy>(&self, name: PCSTR) -> Result<T, HttpError> {
        const { assert!(size_of::<T>() == size_of::<usize>()) };
        unsafe {
            let found = GetProcAddress(self.0, name)
                .ok_or_else(|| HttpError::Failed("winhttp.dll lacks a function".into()))?;
            Ok(mem::transmute_copy(&found))
        }
    }

    unsafe fn handle(&self, raw: Raw) -> Result<Handle, HttpError> {
        if raw.is_null() {
            return Err(http_error(Error::from_thread()));
        }
        let close = unsafe { self.function(s!("WinHttpCloseHandle"))? };
        Ok(Handle { raw, close })
    }

    unsafe fn set_option(&self, on: &Handle, option: u32, value: u32) -> Result<(), HttpError> {
        unsafe {
            let set: SetOption = self.function(s!("WinHttpSetOption"))?;
            check(set(on.raw, option, (&raw const value).cast(), 4))
        }
    }

    unsafe fn status(&self, request: &Handle) -> Result<u32, HttpError> {
        let (mut status, mut size) = (0u32, 4u32);
        unsafe {
            let query: QueryHeaders = self.function(s!("WinHttpQueryHeaders"))?;
            check(query(
                request.raw,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                (&raw mut status).cast(),
                &mut size,
                null_mut(),
            ))?;
        }
        Ok(status)
    }

    unsafe fn read_body(
        &self,
        request: &Handle,
        deadline: Instant,
        body: &mut Body,
    ) -> Result<(), HttpError> {
        let mut chunk = vec![0u8; CHUNK];
        unsafe {
            let available: QueryDataAvailable = self.function(s!("WinHttpQueryDataAvailable"))?;
            let read: ReadData = self.function(s!("WinHttpReadData"))?;
            loop {
                if Instant::now() > deadline {
                    return Err(HttpError::Timeout);
                }
                // Asking for more than has arrived could wait past the deadline.
                let mut ready = 0u32;
                check(available(request.raw, &mut ready))?;
                let want = ready.clamp(1, CHUNK as u32);
                let mut got = 0u32;
                check(read(request.raw, chunk.as_mut_ptr().cast(), want, &mut got))?;
                if got == 0 {
                    return Ok(());
                }
                body.push(&chunk[..got as usize])?;
            }
        }
    }
}

impl Drop for WinHttp {
    fn drop(&mut self) {
        // SAFETY: loaded by us and freed once.
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

struct Handle {
    raw: Raw,
    close: CloseHandle,
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened by us and closed once, while the library is still loaded.
        unsafe {
            let _ = (self.close)(self.raw);
        }
    }
}

struct Address {
    host: Vec<u16>,
    path: Vec<u16>,
    port: u16,
    secure: bool,
}

impl Address {
    unsafe fn parse(library: &WinHttp, url: &str) -> Result<Address, HttpError> {
        let url_text = wide(url);
        // A length without a pointer asks for a pointer into our own text.
        let mut parts = URL_COMPONENTS {
            dwStructSize: size_of::<URL_COMPONENTS>() as u32,
            dwHostNameLength: u32::MAX,
            dwUrlPathLength: u32::MAX,
            ..Default::default()
        };
        unsafe {
            let crack: CrackUrl = library.function(s!("WinHttpCrackUrl"))?;
            check(crack(PCWSTR(url_text.as_ptr()), 0, 0, &mut parts))?;
            if parts.lpszHostName.is_null() {
                return Err(HttpError::Failed("the address is not valid".into()));
            }
            let host =
                std::slice::from_raw_parts(parts.lpszHostName.0, parts.dwHostNameLength as usize);
            // The query follows the path in our text, so this keeps it.
            let path = PCWSTR(parts.lpszUrlPath.0);
            let path = if path.is_null() { &[] } else { path.as_wide() };
            let slash = (!path.starts_with(&[SLASH])).then_some(SLASH);
            Ok(Address {
                host: host.iter().copied().chain([0]).collect(),
                path: slash
                    .into_iter()
                    .chain(path.iter().copied())
                    .chain([0])
                    .collect(),
                port: parts.nPort,
                secure: url.starts_with("https://"),
            })
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn check(result: BOOL) -> Result<(), HttpError> {
    result.ok().map_err(http_error)
}

// Windows keeps the texts for these codes in winhttp.dll, not with its own.
fn http_error(e: Error) -> HttpError {
    let code = e.code().0 as u32 & 0xffff;
    let message = match code {
        ERROR_WINHTTP_TIMEOUT => return HttpError::Timeout,
        ERROR_WINHTTP_REDIRECT_FAILED => return HttpError::Redirect,
        ERROR_WINHTTP_NAME_NOT_RESOLVED => "the server name was not found",
        ERROR_WINHTTP_CANNOT_CONNECT => "no connection to the server",
        ERROR_WINHTTP_SECURE_FAILURE => "the server's certificate is not trusted",
        _ => return HttpError::Failed(format!("network error {code}")),
    };
    HttpError::Failed(message.into())
}

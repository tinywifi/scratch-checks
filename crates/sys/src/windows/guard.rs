use std::ffi::c_void;
use std::io;
use std::ptr::null;
use std::slice::from_raw_parts_mut;
use windows::Win32::Foundation::{FreeLibrary, HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{BOOL, Error, PCSTR, s, w};
use zeroize::{Zeroize, Zeroizing};

// Not a secret. It keeps data that was made for something else from being taken for a key.
const PURPOSE: &[u8] = b"hoardling history key 1";

// Both functions take the same arguments, apart from the description, which is not used.
type Convert = unsafe extern "system" fn(
    *const CRYPT_INTEGER_BLOB,
    *const c_void,
    *const CRYPT_INTEGER_BLOB,
    *const c_void,
    *const c_void,
    u32,
    *mut CRYPT_INTEGER_BLOB,
) -> BOOL;

pub(crate) fn guard(key: &[u8], _name: &str) -> io::Result<Vec<u8>> {
    // No longer a secret, so it does not have to be wiped.
    convert(s!("CryptProtectData"), key).map(|blob| blob.to_vec())
}

pub(crate) fn unguard(blob: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    convert(s!("CryptUnprotectData"), blob)
}

pub(crate) fn forget(_blob: &[u8]) -> io::Result<()> {
    Ok(())
}

fn convert(function: PCSTR, bytes: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    let blob = |bytes: &[u8]| {
        let len = u32::try_from(bytes.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        Ok::<_, io::Error>(CRYPT_INTEGER_BLOB {
            cbData: len,
            pbData: bytes.as_ptr().cast_mut(),
        })
    };
    let (input, purpose) = (blob(bytes)?, blob(PURPOSE)?);
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the type is the documented signature of both functions, which only read the two
    // inputs. The memory they return is ours until it is freed.
    unsafe {
        // Loaded only while it is needed, because most people never turn this on.
        let library = LoadLibraryExW(w!("crypt32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let done = GetProcAddress(library, function)
            .ok_or_else(Error::from_thread)
            .and_then(|f| {
                let convert: Convert = std::mem::transmute(f);
                convert(
                    &input,
                    null(),
                    &purpose,
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
                .ok()
            });
        let _ = FreeLibrary(library);
        done?;
        let result = from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = Zeroizing::new(result.to_vec());
        result.zeroize();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(copy)
    }
}

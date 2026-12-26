//! The cipher SQLCipher uses, so that no crypto library has to be linked. SQLCipher calls
//! `hoardling_sqlcipher_setup` when it starts, because `.cargo/config.toml` names it.
use aes::Aes256;
use aes::cipher::block_padding::NoPadding;
use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Sha256, Sha512};
use std::ffi::{c_char, c_int, c_uchar, c_void};
use std::ptr;
use std::slice::{from_raw_parts, from_raw_parts_mut};
use zeroize::Zeroize;

const OK: c_int = 0;
const ERROR: c_int = 1;
const SHA256: c_int = 1;
const SHA512: c_int = 2;
const ENCRYPT: c_int = 1;

type Ctx = *mut c_void;

// `struct sqlcipher_provider` of SQLCipher 4, field by field.
#[repr(C)]
pub struct Provider {
    init: Option<extern "C" fn() -> c_int>,
    shutdown: Option<extern "C" fn()>,
    get_provider_name: extern "C" fn(Ctx) -> *const c_char,
    add_random: extern "C" fn(Ctx, *const c_void, c_int) -> c_int,
    random: unsafe extern "C" fn(Ctx, *mut c_void, c_int) -> c_int,
    hmac: unsafe extern "C" fn(
        Ctx,
        c_int,
        *const c_uchar,
        c_int,
        *const c_uchar,
        c_int,
        *const c_uchar,
        c_int,
        *mut c_uchar,
    ) -> c_int,
    kdf: unsafe extern "C" fn(
        Ctx,
        c_int,
        *const c_uchar,
        c_int,
        *const c_uchar,
        c_int,
        c_int,
        c_int,
        *mut c_uchar,
    ) -> c_int,
    cipher: unsafe extern "C" fn(
        Ctx,
        c_int,
        *const c_uchar,
        c_int,
        *const c_uchar,
        *const c_uchar,
        c_int,
        *mut c_uchar,
    ) -> c_int,
    get_cipher: extern "C" fn(Ctx) -> *const c_char,
    get_key_sz: extern "C" fn(Ctx) -> c_int,
    get_iv_sz: extern "C" fn(Ctx) -> c_int,
    get_block_sz: extern "C" fn(Ctx) -> c_int,
    get_hmac_sz: extern "C" fn(Ctx, c_int) -> c_int,
    ctx_init: extern "C" fn(*mut Ctx) -> c_int,
    ctx_free: extern "C" fn(*mut Ctx) -> c_int,
    fips_status: extern "C" fn(Ctx) -> c_int,
    get_provider_version: extern "C" fn(Ctx) -> *const c_char,
    next: *mut Provider,
}

/// # Safety
/// `provider` must point to memory for SQLCipher's own provider struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hoardling_sqlcipher_setup(provider: *mut Provider) -> c_int {
    let ours = Provider {
        init: None,
        shutdown: None,
        get_provider_name: name,
        add_random,
        random,
        hmac,
        kdf,
        cipher,
        get_cipher,
        get_key_sz,
        get_iv_sz: get_block_sz,
        get_block_sz,
        get_hmac_sz,
        ctx_init: ctx_ok,
        ctx_free: ctx_ok,
        fips_status: no_fips,
        get_provider_version: version,
        next: ptr::null_mut(),
    };
    unsafe { provider.write(ours) };
    OK
}

extern "C" fn name(_: Ctx) -> *const c_char {
    c"rustcrypto".as_ptr()
}

extern "C" fn version(_: Ctx) -> *const c_char {
    c"1".as_ptr()
}

extern "C" fn get_cipher(_: Ctx) -> *const c_char {
    c"aes-256-cbc".as_ptr()
}

extern "C" fn get_key_sz(_: Ctx) -> c_int {
    32
}

extern "C" fn get_block_sz(_: Ctx) -> c_int {
    16
}

extern "C" fn get_hmac_sz(_: Ctx, algorithm: c_int) -> c_int {
    match algorithm {
        SHA256 => 32,
        SHA512 => 64,
        // SHA-1 is only for the files of SQLCipher 3, which Hoardling never wrote.
        _ => 0,
    }
}

extern "C" fn no_fips(_: Ctx) -> c_int {
    0
}

extern "C" fn ctx_ok(_: *mut Ctx) -> c_int {
    OK
}

// The system's generator needs no seed from us.
extern "C" fn add_random(_: Ctx, _: *const c_void, _: c_int) -> c_int {
    OK
}

/// # Safety
/// `data` must be valid for `len` bytes, unless one of them is null or zero.
unsafe fn bytes<'a>(data: *const c_uchar, len: c_int) -> &'a [u8] {
    match usize::try_from(len) {
        Ok(len) if len > 0 && !data.is_null() => unsafe { from_raw_parts(data, len) },
        _ => &[],
    }
}

unsafe extern "C" fn random(_: Ctx, out: *mut c_void, len: c_int) -> c_int {
    let Ok(len) = usize::try_from(len) else {
        return ERROR;
    };
    let out = unsafe { from_raw_parts_mut(out.cast::<u8>(), len) };
    if getrandom::fill(out).is_ok() {
        OK
    } else {
        ERROR
    }
}

fn mac<M: Mac + KeyInit>(key: &[u8], parts: [&[u8]; 2], out: *mut c_uchar) -> c_int {
    let Ok(mut mac) = <M as KeyInit>::new_from_slice(key) else {
        return ERROR;
    };
    for part in parts {
        mac.update(part);
    }
    let tag = mac.finalize().into_bytes();
    unsafe { ptr::copy_nonoverlapping(tag.as_ptr(), out, tag.len()) };
    OK
}

unsafe extern "C" fn hmac(
    _: Ctx,
    algorithm: c_int,
    key: *const c_uchar,
    key_len: c_int,
    first: *const c_uchar,
    first_len: c_int,
    second: *const c_uchar,
    second_len: c_int,
    out: *mut c_uchar,
) -> c_int {
    let (key, parts) = unsafe {
        (
            bytes(key, key_len),
            [bytes(first, first_len), bytes(second, second_len)],
        )
    };
    match algorithm {
        SHA256 => mac::<Hmac<Sha256>>(key, parts, out),
        SHA512 => mac::<Hmac<Sha512>>(key, parts, out),
        _ => ERROR,
    }
}

fn pbkdf2<M: Mac + KeyInit + Clone>(
    password: &[u8],
    salt: &[u8],
    rounds: c_int,
    out: &mut [u8],
) -> c_int {
    let Ok(base) = <M as KeyInit>::new_from_slice(password) else {
        return ERROR;
    };
    for (i, chunk) in (1u32..).zip(out.chunks_mut(M::output_size())) {
        let mut mac = base.clone();
        mac.update(salt);
        mac.update(&i.to_be_bytes());
        let mut last = mac.finalize().into_bytes();
        let mut sum = last.clone();
        for _ in 1..rounds {
            let mut mac = base.clone();
            mac.update(&last);
            last = mac.finalize().into_bytes();
            sum.iter_mut().zip(&last).for_each(|(s, l)| *s ^= l);
        }
        chunk.copy_from_slice(&sum[..chunk.len()]);
        last.as_mut_slice().zeroize();
        sum.as_mut_slice().zeroize();
    }
    OK
}

unsafe extern "C" fn kdf(
    _: Ctx,
    algorithm: c_int,
    password: *const c_uchar,
    password_len: c_int,
    salt: *const c_uchar,
    salt_len: c_int,
    rounds: c_int,
    key_len: c_int,
    key: *mut c_uchar,
) -> c_int {
    let Ok(key_len) = usize::try_from(key_len) else {
        return ERROR;
    };
    let (password, salt, key) = unsafe {
        (
            bytes(password, password_len),
            bytes(salt, salt_len),
            from_raw_parts_mut(key, key_len),
        )
    };
    match algorithm {
        SHA256 => pbkdf2::<Hmac<Sha256>>(password, salt, rounds, key),
        SHA512 => pbkdf2::<Hmac<Sha512>>(password, salt, rounds, key),
        _ => ERROR,
    }
}

unsafe extern "C" fn cipher(
    _: Ctx,
    mode: c_int,
    key: *const c_uchar,
    key_len: c_int,
    iv: *const c_uchar,
    input: *const c_uchar,
    len: c_int,
    out: *mut c_uchar,
) -> c_int {
    let Ok(len) = usize::try_from(len) else {
        return ERROR;
    };
    let (key, iv, out) = unsafe {
        // SQLCipher may pass the same buffer twice.
        ptr::copy(input, out, len);
        (
            bytes(key, key_len),
            bytes(iv, 16),
            from_raw_parts_mut(out, len),
        )
    };
    let done = if mode == ENCRYPT {
        cbc::Encryptor::<Aes256>::new_from_slices(key, iv)
            .is_ok_and(|c| c.encrypt_padded::<NoPadding>(out, len).is_ok())
    } else {
        cbc::Decryptor::<Aes256>::new_from_slices(key, iv)
            .is_ok_and(|c| c.decrypt_padded::<NoPadding>(out).is_ok())
    };
    if done { OK } else { ERROR }
}

#[cfg(test)]
mod tests {
    use super::*;

    // SQLCipher writes the page if it hears nothing of the failure.
    #[test]
    fn a_failed_call_is_an_error() {
        let (key, iv, page) = ([1; 32], [2; 16], [3; 32]);
        let run = |mode, key_len, len| {
            let mut out = [0; 32];
            let out = out.as_mut_ptr();
            let (key, iv, page) = (key.as_ptr(), iv.as_ptr(), page.as_ptr());
            unsafe { cipher(ptr::null_mut(), mode, key, key_len, iv, page, len, out) }
        };
        for mode in [ENCRYPT, 0] {
            assert_eq!(run(mode, 32, 32), OK);
            for (key_len, len) in [(31, 32), (0, 32), (32, 31), (32, -1)] {
                assert_ne!(run(mode, key_len, len), OK, "{mode} {key_len} {len}");
            }
        }
    }
}

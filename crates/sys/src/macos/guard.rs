use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use std::io;
use zeroize::Zeroizing;

// The user sees this in Keychain Access, and in the question whether a program may read it.
const SERVICE: &str = "Hoardling history";
const NOT_FOUND: i32 = -25300;

// The key stays in the login keychain, and the blob is the name it has there.
pub(crate) fn guard(key: &[u8], name: &str) -> io::Result<Vec<u8>> {
    set_generic_password(SERVICE, name, key).map_err(io::Error::other)?;
    Ok(name.into())
}

// The keychain makes a copy of its own on the way, which is not wiped.
pub(crate) fn unguard(blob: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    get_generic_password(SERVICE, account(blob)?)
        .map(Zeroizing::new)
        .map_err(io::Error::other)
}

pub(crate) fn forget(blob: &[u8]) -> io::Result<()> {
    match delete_generic_password(SERVICE, account(blob)?) {
        Err(e) if e.code() != NOT_FOUND => Err(io::Error::other(e)),
        _ => Ok(()),
    }
}

fn account(blob: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(blob).map_err(|_| io::ErrorKind::InvalidData.into())
}

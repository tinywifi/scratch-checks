//! The Secure Enclave makes a key that it uses only after Touch ID, and that ends when a finger
//! comes or goes. It never gives the key out, only a wrapped form that no other Mac can use.
//! That goes into the blob and not into the keychain, which would need a paid developer account
//! for this. The key of the history is encrypted for the public half.
use crate::presence::{Kind, PresenceError, join, split};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{Message, msg_send};
use objc2_foundation::{
    NSData, NSDictionary, NSError, NSNumber, NSString, NSUnderlyingErrorKey, ns_string,
};
use std::ffi::{CStr, c_void};
use std::num::NonZeroIsize;
use std::ptr::{NonNull, null, null_mut};
use std::slice::from_raw_parts_mut;
use zeroize::{Zeroize, Zeroizing};

const MARK: &[u8; 4] = b"tid1";
const LOCAL_AUTHENTICATION: &CStr =
    c"/System/Library/Frameworks/LocalAuthentication.framework/LocalAuthentication";

// kSecAccessControlBiometryCurrentSet and kSecAccessControlPrivateKeyUsage
const CURRENT_FINGERS: usize = 1 << 3;
const USE_OF_KEY: usize = 1 << 30;
// kLAPolicyDeviceOwnerAuthenticationWithBiometrics
const BIOMETRICS: isize = 1;
// kLABiometryTypeTouchID
const TOUCH_ID: isize = 1;
// kLAErrorBiometryNotPaired: only a keyboard could have the reader, and there is none.
const NOT_PAIRED: isize = -12;

// Not in the headers. SecKeyCopyAttributes gives the wrapped key under this name, and
// SecKeyCreateWithData takes it back. It is what CryptoKit calls `dataRepresentation`. If Apple
// changes it, `guard` fails and the password still works.
fn wrapped_key() -> &'static NSString {
    ns_string!("toid")
}

type Attributes = NSDictionary<NSString, AnyObject>;
type ErrorOut = *mut *mut NSError;

// The types of Core Foundation are those of Foundation here, which Apple allows for all of them.
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecAttrAccessControl: &'static NSString;
    static kSecAttrAccessibleWhenUnlockedThisDeviceOnly: &'static NSString;
    static kSecAttrIsPermanent: &'static NSString;
    static kSecAttrKeyClass: &'static NSString;
    static kSecAttrKeyClassPrivate: &'static NSString;
    static kSecAttrKeySizeInBits: &'static NSString;
    static kSecAttrKeyType: &'static NSString;
    static kSecAttrKeyTypeECSECPrimeRandom: &'static NSString;
    static kSecAttrTokenID: &'static NSString;
    static kSecAttrTokenIDSecureEnclave: &'static NSString;
    static kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM: &'static NSString;
    static kSecPrivateKeyAttrs: &'static NSString;
    static kSecUseAuthenticationContext: &'static NSString;

    fn SecAccessControlCreateWithFlags(
        allocator: *const c_void,
        protection: &NSString,
        flags: usize,
        error: ErrorOut,
    ) -> *mut AnyObject;
    fn SecKeyCreateRandomKey(attributes: &Attributes, error: ErrorOut) -> *mut AnyObject;
    fn SecKeyCreateWithData(
        data: &NSData,
        attributes: &Attributes,
        error: ErrorOut,
    ) -> *mut AnyObject;
    fn SecKeyCopyAttributes(key: &AnyObject) -> *mut Attributes;
    fn SecKeyCopyPublicKey(key: &AnyObject) -> *mut AnyObject;
    fn SecKeyCreateEncryptedData(
        key: &AnyObject,
        algorithm: &NSString,
        plain: &NSData,
        error: ErrorOut,
    ) -> *mut NSData;
    fn SecKeyCreateDecryptedData(
        key: &AnyObject,
        algorithm: &NSString,
        sealed: &NSData,
        error: ErrorOut,
    ) -> *mut NSData;
}

pub(crate) fn available() -> Option<Kind> {
    autoreleasepool(|_| {
        let context = context().ok()?;
        let no_reader = check(&context).is_err_and(|e| e.code() == NOT_PAIRED);
        // SAFETY: a plain query, which is filled in by the check, whatever that says.
        let kind: isize = unsafe { msg_send![&*context, biometryType] };
        (kind == TOUCH_ID && !no_reader).then_some(Kind::TouchId)
    })
}

pub(crate) fn weak_on_this_pc() -> bool {
    false
}

pub(crate) fn guard(
    key: &[u8],
    _name: &str,
    _reason: &str,
    _window: Option<NonZeroIsize>,
) -> Result<Vec<u8>, PresenceError> {
    autoreleasepool(|_| {
        let context = context()?;
        check(&context).map_err(|e| sort(&e, false))?;
        let (wrapped, sealed) =
            seal(key, USE_OF_KEY | CURRENT_FINGERS).map_err(|e| sort(&e, false))?;
        Ok(join(MARK, &[&wrapped, &sealed, &fingers(&context)]))
    })
}

pub(crate) fn unguard(
    blob: &[u8],
    reason: &str,
    _window: Option<NonZeroIsize>,
) -> Result<Zeroizing<Vec<u8>>, PresenceError> {
    let [wrapped, sealed, fingers_then] = split(MARK, blob)?;
    autoreleasepool(|_| {
        let context = context()?;
        check(&context).map_err(|e| sort(&e, false))?;
        // Only asked for after an error, because it could also change with the program.
        let changed = fingers(&context) != fingers_then;
        // SAFETY: both are plain setters. Without a title there is no button for the password of
        // the Mac, which this key does not accept.
        unsafe {
            let _: () = msg_send![&*context, setLocalizedReason: &*NSString::from_str(reason)];
            let _: () = msg_send![&*context, setLocalizedFallbackTitle: ns_string!("")];
        }
        // An error here can also be a fault that passes, so by itself it does not mean `Gone`.
        let key = load(wrapped, &context).map_err(|e| sort(&e, changed))?;
        open(&key, sealed).map_err(|e| sort(&e, changed))
    })
}

pub(crate) fn forget(_blob: &[u8]) -> Result<(), PresenceError> {
    Ok(())
}

// Loaded only while it is needed, because most people never turn this on.
fn context() -> Result<Retained<AnyObject>, PresenceError> {
    // SAFETY: a plain dlopen of a system framework by absolute path, and a class of it that is
    // made like any other.
    unsafe {
        libc::dlopen(LOCAL_AUTHENTICATION.as_ptr(), libc::RTLD_LAZY);
        let class = AnyClass::get(c"LAContext")
            .ok_or_else(|| PresenceError::Other("LAContext is missing".into()))?;
        Ok(msg_send![class, new])
    }
}

// Whether a finger could be asked for at this moment. Asks nobody.
fn check(context: &AnyObject) -> Result<(), Retained<NSError>> {
    // SAFETY: the documented signature.
    unsafe { msg_send![context, canEvaluatePolicy: BIOMETRICS, error: _] }
}

// Changes when a finger is added or removed, and tells nothing about them.
fn fingers(context: &AnyObject) -> Vec<u8> {
    // SAFETY: a plain query.
    let state: Option<Retained<NSData>> = unsafe { msg_send![context, evaluatedPolicyDomainState] };
    state.map(|s| s.to_vec()).unwrap_or_default()
}

type Failed = Retained<NSError>;

// Returns the wrapped private key and what was encrypted for the public one.
fn seal(key: &[u8], flags: usize) -> Result<(Vec<u8>, Vec<u8>), Failed> {
    // SAFETY: the declarations above are the documented signatures. The functions only read what
    // they get, `made` takes over what they return, and `plain` ends before `key` does.
    unsafe {
        let access = made(|error| {
            SecAccessControlCreateWithFlags(
                null(),
                kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
                flags,
                error,
            )
        })?;
        let private = dictionary(&[
            (kSecAttrIsPermanent, &NSNumber::new_bool(false)),
            (kSecAttrAccessControl, &access),
        ]);
        let attributes = dictionary(&[
            (kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom),
            (kSecAttrKeySizeInBits, &NSNumber::new_i32(256)),
            (kSecAttrTokenID, kSecAttrTokenIDSecureEnclave),
            (kSecPrivateKeyAttrs, &private),
        ]);
        let private = made(|error| SecKeyCreateRandomKey(&attributes, error))?;
        let wrapped = made(|_| SecKeyCopyAttributes(&private))?
            .objectForKey(wrapped_key())
            .and_then(|it| it.downcast::<NSData>().ok())
            .ok_or_else(unexplained)?;
        let public = made(|_| SecKeyCopyPublicKey(&private))?;
        // Without a copy, which would have to be wiped.
        let plain = NSData::dataWithBytesNoCopy_length_freeWhenDone(
            NonNull::from(key).cast(),
            key.len(),
            false,
        );
        let sealed = made(|error| {
            SecKeyCreateEncryptedData(
                &public,
                kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM,
                &plain,
                error,
            )
        })?;
        Ok((wrapped.to_vec(), sealed.to_vec()))
    }
}

// Whoever uses the key is asked through `context`.
fn load(wrapped: &[u8], context: &AnyObject) -> Result<Retained<AnyObject>, Failed> {
    let wrapped = NSData::with_bytes(wrapped);
    // SAFETY: as in `seal`.
    unsafe {
        let attributes = dictionary(&[
            (kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom),
            (kSecAttrKeyClass, kSecAttrKeyClassPrivate),
            (kSecAttrTokenID, kSecAttrTokenIDSecureEnclave),
            (wrapped_key(), &wrapped),
            (kSecUseAuthenticationContext, context),
        ]);
        made(|error| SecKeyCreateWithData(&wrapped, &attributes, error))
    }
}

// Waits for the person if the key wants to see one.
fn open(key: &AnyObject, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, Failed> {
    let sealed = NSData::with_bytes(sealed);
    // SAFETY: as in `seal`. Nobody else knows the data that comes back, so it can be wiped.
    unsafe {
        let plain = made(|error| {
            SecKeyCreateDecryptedData(
                key,
                kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM,
                &sealed,
                error,
            )
        })?;
        let start: *const c_void = msg_send![&*plain, bytes];
        if start.is_null() {
            return Ok(Zeroizing::default());
        }
        let bytes = from_raw_parts_mut(start.cast_mut().cast::<u8>(), plain.len());
        let copy = Zeroizing::new(bytes.to_vec());
        bytes.zeroize();
        Ok(copy)
    }
}

fn dictionary(entries: &[(&NSString, &AnyObject)]) -> Retained<Attributes> {
    let (keys, values): (Vec<_>, Vec<_>) = entries.iter().copied().unzip();
    NSDictionary::from_slices(&keys, &values)
}

// SAFETY: `make` has to return something that is ours to let go, or null, and the same for the
// error.
unsafe fn made<T: Message>(make: impl FnOnce(ErrorOut) -> *mut T) -> Result<Retained<T>, Failed> {
    let mut error = null_mut();
    let value = make(&mut error);
    let (value, error) = unsafe { (Retained::from_raw(value), Retained::from_raw(error)) };
    value.ok_or_else(|| error.unwrap_or_else(unexplained))
}

fn unexplained() -> Failed {
    NSError::new(0, ns_string!("Hoardling"))
}

fn sort(error: &NSError, changed: bool) -> PresenceError {
    let mut codes = vec![(error.domain().to_string(), error.code())];
    let mut error_below = below(error);
    while let Some(error) = error_below.filter(|_| codes.len() < 5) {
        codes.push((error.domain().to_string(), error.code()));
        error_below = below(&error);
    }
    let has = |domain: &str, wanted: &[isize]| {
        codes
            .iter()
            .any(|(d, code)| d == domain && wanted.contains(code))
    };
    let why = format!("{} {codes:?}", error.localizedDescription());
    // The numbers are those of LAError, TKError and OSStatus.
    if has("com.apple.LocalAuthentication", &[-2, -3, -4, -9])
        || has("CryptoTokenKit", &[-4])
        || has("NSOSStatusErrorDomain", &[-128])
    {
        PresenceError::Cancelled
    } else if has("com.apple.LocalAuthentication", &[-5, -6, -7, -8, -12, -13]) {
        PresenceError::NotNow(why)
    } else if changed || has("CryptoTokenKit", &[-3]) {
        // TKErrorCodeCorruptedData comes for a damaged wrapped key, whatever the fingers are.
        PresenceError::Gone(why)
    } else if has("com.apple.LocalAuthentication", &[-1])
        || has("CryptoTokenKit", &[-5])
        || has("NSOSStatusErrorDomain", &[-25293])
    {
        // Too many wrong fingers for this question.
        PresenceError::NotNow(why)
    } else {
        PresenceError::Other(why)
    }
}

fn below(error: &NSError) -> Option<Retained<NSError>> {
    // SAFETY: a constant of Foundation.
    let key = unsafe { NSUnderlyingErrorKey };
    error.userInfo().objectForKey(key)?.downcast().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];

    fn failed(domain: &str, code: isize, changed: bool) -> PresenceError {
        sort(&NSError::new(code, &NSString::from_str(domain)), changed)
    }

    // Never asks a person, not even by mistake.
    fn silent() -> Retained<AnyObject> {
        let context = context().unwrap();
        let _: () = unsafe { msg_send![&*context, setInteractionNotAllowed: true] };
        context
    }

    #[test]
    fn errors_say_what_can_be_done() {
        use PresenceError::*;
        const LA: &str = "com.apple.LocalAuthentication";
        for (domain, code) in [(LA, -2), (LA, -4), ("NSOSStatusErrorDomain", -128)] {
            assert_eq!(failed(domain, code, true), Cancelled, "{domain} {code}");
        }
        // Closed lid, no finger, too many tries. The fingers have nothing to do with it.
        for code in [-6, -7, -8] {
            assert!(matches!(failed(LA, code, true), NotNow(_)), "{code}");
        }
        // This one comes for wrong fingers, and could come for a key that has ended.
        assert!(matches!(failed(LA, -1, false), NotNow(_)));
        assert!(matches!(failed(LA, -1, true), Gone(_)));
        assert!(matches!(failed("CryptoTokenKit", -3, false), Gone(_)));
        assert!(matches!(failed("somewhere", 5, false), Other(_)));
        assert!(matches!(failed("somewhere", 5, true), Gone(_)));
    }

    #[test]
    fn an_error_below_another_one_counts() {
        let cancelled = NSError::new(-2, ns_string!("com.apple.LocalAuthentication"));
        // SAFETY: the value is of the type that belongs to the key.
        let outer = unsafe {
            NSError::errorWithDomain_code_userInfo(
                ns_string!("somewhere"),
                5,
                Some(&dictionary(&[(NSUnderlyingErrorKey, &cancelled)])),
            )
        };
        assert_eq!(sort(&outer, false), PresenceError::Cancelled);
    }

    #[test]
    fn a_blob_that_is_no_use_asks_nobody() {
        let windows = join(b"whl1", &[b"name", &[1; 32], &[2; 72]]);
        for blob in [&windows[..], b"tid1", b""] {
            let answer = unguard(blob, "test Hoardling", None);
            assert!(matches!(answer, Err(PresenceError::Gone(_))), "{answer:?}");
        }
    }

    #[test]
    fn what_this_mac_has_is_told_without_a_question() {
        println!("available: {:?}", available());
        let context = silent();
        println!("a finger could be asked for now: {:?}", check(&context));
        if check(&context).is_err() {
            let refused = guard(&KEY, "", "test Hoardling", None);
            println!("guard says: {refused:?}");
            assert!(refused.is_err());
        }
    }

    // A finger cannot be set up on a machine for tests, but the password of the login counts for
    // this flag, and the rest is the same. Nothing may appear on the screen.
    #[test]
    #[ignore = "needs a Secure Enclave, which not every machine for tests has"]
    fn a_key_for_a_person_does_nothing_without_one() {
        // kSecAccessControlUserPresence
        let (wrapped, sealed) = seal(&KEY, USE_OF_KEY | 1).unwrap();
        let answer = load(&wrapped, &silent()).and_then(|key| open(&key, &sealed));
        let refused = sort(&answer.unwrap_err(), false);
        println!("without a person: {refused:?}");
        // kLAErrorNotInteractive, which shows that the context was the one in use.
        assert!(format!("{refused:?}").contains("-1004"));
    }

    // The same as the real one, except that the key asks for no finger.
    #[test]
    #[ignore = "needs a Secure Enclave, which not every machine for tests has"]
    fn the_secure_enclave_works_without_the_keychain() {
        let (wrapped, sealed) = seal(&KEY, USE_OF_KEY).unwrap();
        println!(
            "wrapped key: {} bytes, sealed: {}",
            wrapped.len(),
            sealed.len()
        );
        assert!(!sealed.windows(32).any(|w| w == KEY));
        let key = load(&wrapped, &silent()).unwrap();
        assert!(*open(&key, &sealed).unwrap() == KEY);

        let mut damaged = sealed.clone();
        *damaged.last_mut().unwrap() ^= 1;
        println!("damaged: {:?}", open(&key, &damaged).unwrap_err());

        let (other, _) = seal(&KEY, USE_OF_KEY).unwrap();
        let other = load(&other, &silent()).unwrap();
        println!("other key: {:?}", open(&other, &sealed).unwrap_err());

        let mut damaged = wrapped.clone();
        *damaged.last_mut().unwrap() ^= 1;
        let answer = load(&damaged, &silent()).and_then(|key| open(&key, &sealed));
        let refused = sort(&answer.unwrap_err(), false);
        println!("damaged wrapped key: {refused:?}");
        assert!(matches!(refused, PresenceError::Gone(_)));
    }
    // An update is another program for macOS as long as there is no developer account.
    #[test]
    #[ignore = "has to run twice with one TRIAL_BLOB, signed anew in between"]
    fn a_program_with_another_signature_can_use_the_key() {
        let file = std::env::var("TRIAL_BLOB").unwrap();
        if let Ok(blob) = std::fs::read(&file) {
            let [wrapped, sealed] = split(MARK, &blob).unwrap();
            let key = load(wrapped, &silent()).unwrap();
            assert!(*open(&key, sealed).unwrap() == KEY);
            println!("the key of the other program works");
        } else {
            let (wrapped, sealed) = seal(&KEY, USE_OF_KEY).unwrap();
            std::fs::write(&file, join(MARK, &[&wrapped, &sealed])).unwrap();
            println!("made a key for the other program");
        }
    }
}

use super::autostart::OpenKey;
use crate::Error;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_BINARY, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    RegDeleteKeyValueW, RegFlushKey, RegOpenKeyExW, RegQueryValueExW, RegSetKeyValueW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_WIN, RegisterHotKey, UnregisterHotKey, VK_V,
};
use windows::core::{PCWSTR, w};

const DISABLED_KEYS: Place = Place {
    key: w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced"),
    name: w!("DisabledHotkeys"),
};
const REMEMBERED: Place = Place {
    key: w!("Software\\Hoardling"),
    name: w!("DisabledHotkeysBefore"),
};

// Explorer reads each character as a virtual key code, so a lower-case v would
// mean F7.
const V: u16 = VK_V.0;
// Explorer is reported to ignore the whole list when it is longer than this.
// It counts after expanding variables and we count before, which only differs
// for a list that names one.
const LONGEST_LIST: usize = 22;
const PROBE_ID: i32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    Now,
    /// Explorer, or another program, still holds Win+V. Explorer lets go of it
    /// the next time the person signs in.
    AfterSignIn,
}

/// Asks Explorer to leave the V key alone. That should cover every shortcut it
/// has for V with the Windows key, not only Win+V. Call it before registering
/// Win+V: while we hold the shortcut ourselves it does not look free.
pub fn take() -> Result<Taken, Error> {
    let now = read(DISABLED_KEYS)?;
    let wanted = with_v(now.as_ref());
    if wanted.keys().len() > LONGEST_LIST {
        return Err(Error::Os(
            "Windows' list of disabled shortcuts has no room for Win+V".into(),
        ));
    }
    // A list without V cannot be our own work, so it replaces whatever was
    // remembered. A list with V may be, so it never does.
    if !has_v(now.as_ref()) || read(REMEMBERED)?.is_none() {
        write(REMEMBERED, Some(&pack(now.as_ref())))?;
        // SAFETY: the predefined key is always valid.
        unsafe { RegFlushKey(HKEY_CURRENT_USER) }
            .ok()
            .map_err(registry_error)?;
    }
    if now.as_ref() != Some(&wanted) {
        write(DISABLED_KEYS, Some(&wanted))?;
    }
    Ok(if is_free() {
        Taken::Now
    } else {
        Taken::AfterSignIn
    })
}

/// Puts the list back as `take` found it, or only removes V if the list was
/// changed since. Explorer takes Win+V back at the next sign-in.
pub fn give_back() -> Result<(), Error> {
    let Some(remembered) = read(REMEMBERED)? else {
        return Ok(());
    };
    if !remembered.is_packed() {
        return Err(Error::Os(
            "what Hoardling remembered about Win+V is damaged, so it was left alone".into(),
        ));
    }
    let before = unpack(&remembered);
    let now = read(DISABLED_KEYS)?;
    if now == Some(with_v(before.as_ref())) {
        write(DISABLED_KEYS, before.as_ref())?;
    } else if let Some(list) = now
        && list.has_v()
        && !has_v(before.as_ref())
    {
        write(DISABLED_KEYS, Some(&list.without_v()))?;
    }
    write(REMEMBERED, None)
}

/// Whether `take` is in force. It can be before Explorer has let go of Win+V;
/// registering the hotkey is what shows that.
pub fn state() -> Result<bool, Error> {
    Ok(read(REMEMBERED)?.is_some() && has_v(read(DISABLED_KEYS)?.as_ref()))
}

fn is_free() -> bool {
    // SAFETY: no window is involved, and the hotkey is released on the thread
    // that registered it.
    unsafe {
        let free = RegisterHotKey(None, PROBE_ID, MOD_WIN, V.into()).is_ok();
        if free {
            let _ = UnregisterHotKey(None, PROBE_ID);
        }
        free
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Value {
    kind: REG_VALUE_TYPE,
    data: Vec<u8>,
}

impl Value {
    fn list(kind: REG_VALUE_TYPE, keys: &[u16]) -> Value {
        let data = keys.iter().chain(&[0]).flat_map(|key| key.to_le_bytes());
        Value {
            kind,
            data: data.collect(),
        }
    }

    fn is_list(&self) -> bool {
        self.kind == REG_SZ || self.kind == REG_EXPAND_SZ
    }

    fn is_packed(&self) -> bool {
        self.kind == REG_BINARY && (self.data.is_empty() || self.data.len() >= 4)
    }

    fn keys(&self) -> Vec<u16> {
        if !self.is_list() {
            return Vec::new();
        }
        self.data
            .as_chunks()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .take_while(|&key| key != 0)
            .collect()
    }

    /// Each key, and whether it is a key at all and not part of a `%NAME%`.
    /// In a plain string a percent sign is itself a key: the left arrow.
    fn marked_keys(&self) -> Vec<(u16, bool)> {
        let keys = self.keys();
        let mut plain = vec![true; keys.len()];
        if self.kind == REG_EXPAND_SZ {
            let mut open = None;
            for (at, &key) in keys.iter().enumerate() {
                if key == u16::from(b'%') {
                    match open.take() {
                        Some(from) => plain[from..=at].fill(false),
                        None => open = Some(at),
                    }
                }
            }
        }
        keys.into_iter().zip(plain).collect()
    }

    fn has_v(&self) -> bool {
        self.marked_keys().contains(&(V, true))
    }

    fn without_v(&self) -> Value {
        let keys: Vec<u16> = (self.marked_keys().into_iter())
            .filter(|&marked| marked != (V, true))
            .map(|(key, _)| key)
            .collect();
        Value::list(self.kind, &keys)
    }
}

fn has_v(value: Option<&Value>) -> bool {
    value.is_some_and(Value::has_v)
}

fn with_v(before: Option<&Value>) -> Value {
    match before {
        Some(list) if list.has_v() => list.clone(),
        Some(list) if list.is_list() => {
            let mut keys = list.keys();
            keys.push(V);
            Value::list(list.kind, &keys)
        }
        _ => Value::list(REG_SZ, &[V]),
    }
}

// The type and the data go into one value, so that a crash cannot leave half of
// it behind. No data at all means there was no list.
fn pack(before: Option<&Value>) -> Value {
    let data = before.map_or(Vec::new(), |value| {
        [&value.kind.0.to_le_bytes(), value.data.as_slice()].concat()
    });
    Value {
        kind: REG_BINARY,
        data,
    }
}

fn unpack(remembered: &Value) -> Option<Value> {
    let (kind, data) = remembered.data.split_first_chunk()?;
    Some(Value {
        kind: REG_VALUE_TYPE(u32::from_le_bytes(*kind)),
        data: data.to_vec(),
    })
}

#[derive(Clone, Copy)]
struct Place {
    key: PCWSTR,
    name: PCWSTR,
}

fn read(place: Place) -> Result<Option<Value>, Error> {
    let mut key = HKEY::default();
    let mut kind = REG_VALUE_TYPE::default();
    let mut data = vec![0; 64];
    // SAFETY: all pointers outlive the calls, `size` is the length of `data`,
    // and `key` is closed by the guard.
    unsafe {
        let opened = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            place.key,
            None,
            KEY_QUERY_VALUE,
            &mut key,
        );
        if opened == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        opened.ok().map_err(registry_error)?;
        let key = OpenKey(key);
        loop {
            let mut size = data.len() as u32;
            let found = RegQueryValueExW(
                key.0,
                place.name,
                None,
                Some(&mut kind),
                Some(data.as_mut_ptr()),
                Some(&mut size),
            );
            if found == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            data.resize(size as usize, 0);
            if found != ERROR_MORE_DATA {
                found.ok().map_err(registry_error)?;
                return Ok(Some(Value { kind, data }));
            }
        }
    }
}

fn write(place: Place, value: Option<&Value>) -> Result<(), Error> {
    let Some(value) = value else {
        // SAFETY: the names are static strings.
        let deleted = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, place.key, place.name) };
        if deleted == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        return deleted.ok().map_err(registry_error);
    };
    // A list that was stored without its terminator has to go back without it.
    // Something other than zero after the end keeps Windows from finding one
    // there and storing it too.
    let mut padded = value.data.clone();
    padded.extend([0xff; 2]);
    // SAFETY: the size is that of `value.data`, which `padded` starts with.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            place.key,
            place.name,
            value.kind.0,
            Some(padded.as_ptr().cast()),
            value.data.len() as u32,
        )
    }
    .ok()
    .map_err(registry_error)
}

fn registry_error(e: windows::core::Error) -> Error {
    Error::Os(format!(
        "cannot read or change Windows' list of disabled shortcuts: {e}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use windows::Win32::System::Registry::REG_DWORD;

    static ALONE: Mutex<()> = Mutex::new(());

    struct Restore {
        list: Option<Value>,
        remembered: Option<Value>,
        _alone: MutexGuard<'static, ()>,
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            for (place, value) in [(DISABLED_KEYS, &self.list), (REMEMBERED, &self.remembered)] {
                if let Err(e) = write(place, value.as_ref()) {
                    eprintln!("the registry was not put back to {value:?}: {e}");
                }
            }
        }
    }

    fn start_with(list: Option<&Value>) -> Restore {
        let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let restore = Restore {
            list: read(DISABLED_KEYS).unwrap(),
            remembered: read(REMEMBERED).unwrap(),
            _alone: alone,
        };
        write(REMEMBERED, None).unwrap();
        write(DISABLED_KEYS, list).unwrap();
        restore
    }

    fn text(keys: &str) -> Value {
        Value::list(REG_SZ, &keys.encode_utf16().collect::<Vec<_>>())
    }

    fn expandable(keys: &str) -> Value {
        Value {
            kind: REG_EXPAND_SZ,
            ..text(keys)
        }
    }

    fn list() -> Option<Value> {
        read(DISABLED_KEYS).unwrap()
    }

    #[test]
    fn take_then_give_back_restores_the_registry() {
        let unterminated = Value {
            kind: REG_SZ,
            data: vec![b'N', 0, b'E', 0],
        };
        let number = Value {
            kind: REG_DWORD,
            data: vec![b'V', 0, 0, 0],
        };
        let starts = [
            None,
            Some(text("")),
            Some(text("NE")),
            Some(text("v")),
            Some(text("NVE")),
            Some(expandable("%VAR%N")),
            Some(unterminated),
            Some(number),
        ];
        for before in starts {
            let _restore = start_with(before.as_ref());
            assert_eq!(list(), before);
            assert!(!state().unwrap());

            take().unwrap();
            let taken = list();
            assert!(has_v(taken.as_ref()), "{before:?} became {taken:?}");
            assert!(state().unwrap());
            take().unwrap();
            assert_eq!(list(), taken);

            give_back().unwrap();
            assert_eq!(list(), before);
            assert_eq!(read(REMEMBERED).unwrap(), None);
            assert!(!state().unwrap());
        }
    }

    #[test]
    fn a_v_between_variables_is_seen() {
        let list = expandable("%A%V%B%");
        assert!(list.has_v());
        assert_eq!(list.without_v(), expandable("%A%%B%"));
        assert!(!expandable("%VAR%").has_v());
        // A percent sign without a second one names nothing.
        assert!(expandable("V%").has_v());
    }

    #[test]
    fn existing_disabled_keys_are_kept() {
        for (before, after) in [
            (text("NE"), text("NEV")),
            (text("%v"), text("%vV")),
            (expandable("%VAR%"), expandable("%VAR%V")),
        ] {
            let _restore = start_with(Some(&before));
            take().unwrap();
            assert_eq!(list(), Some(after));
        }
    }

    #[test]
    fn only_v_is_removed_from_a_list_changed_since() {
        for (changed, after) in [
            (Some(text("XVE")), Some(text("XE"))),
            (Some(expandable("%VAR%VX")), Some(expandable("%VAR%X"))),
            (Some(text("X")), Some(text("X"))),
            (None, None),
        ] {
            let _restore = start_with(Some(&text("N")));
            take().unwrap();
            write(DISABLED_KEYS, changed.as_ref()).unwrap();
            give_back().unwrap();
            assert_eq!(list(), after);
            assert_eq!(read(REMEMBERED).unwrap(), None);
        }
    }

    #[test]
    fn taking_again_remembers_a_list_that_lost_its_v() {
        let _restore = start_with(Some(&text("NV")));
        take().unwrap();
        write(DISABLED_KEYS, Some(&text("N"))).unwrap();
        assert!(!state().unwrap());
        take().unwrap();
        assert_eq!(list(), Some(text("NV")));
        give_back().unwrap();
        assert_eq!(list(), Some(text("N")));
    }

    #[test]
    fn a_v_we_did_not_add_is_left_alone() {
        let _restore = start_with(Some(&text("NV")));
        assert!(!state().unwrap());
        give_back().unwrap();
        assert_eq!(list(), Some(text("NV")));
    }

    #[test]
    fn a_crash_before_the_change_leaves_nothing_to_undo() {
        let _restore = start_with(None);
        write(REMEMBERED, Some(&pack(None))).unwrap();
        assert!(!state().unwrap());
        give_back().unwrap();
        assert_eq!(list(), None);
        assert_eq!(read(REMEMBERED).unwrap(), None);
    }

    #[test]
    fn a_crash_after_giving_back_can_be_repeated() {
        let _restore = start_with(Some(&text("N")));
        write(REMEMBERED, Some(&pack(Some(&text("N"))))).unwrap();
        give_back().unwrap();
        assert_eq!(list(), Some(text("N")));
        assert_eq!(read(REMEMBERED).unwrap(), None);
    }

    #[test]
    fn a_damaged_memory_changes_nothing() {
        for damaged in [
            text("V"),
            Value {
                kind: REG_BINARY,
                data: vec![1, 0],
            },
        ] {
            let _restore = start_with(Some(&text("NV")));
            write(REMEMBERED, Some(&damaged)).unwrap();
            assert!(give_back().is_err());
            assert_eq!(list(), Some(text("NV")));
        }
    }

    #[test]
    fn a_full_list_is_refused_untouched() {
        let full = text(&"N".repeat(LONGEST_LIST));
        let _restore = start_with(Some(&full));
        assert!(take().is_err());
        assert_eq!(list(), Some(full));
        assert_eq!(read(REMEMBERED).unwrap(), None);
    }

    #[test]
    fn a_long_value_is_read_whole() {
        let long = text(&"N".repeat(500));
        let _restore = start_with(Some(&long));
        assert_eq!(list(), Some(long));
    }

    #[test]
    fn a_held_shortcut_is_not_free() {
        const ID: i32 = PROBE_ID + 1;
        let _restore = start_with(None);
        // If this fails, something else holds Win+V, which serves as well.
        let ours = unsafe { RegisterHotKey(None, ID, MOD_WIN, V.into()) }.is_ok();
        let taken = take();
        if ours {
            unsafe { UnregisterHotKey(None, ID) }.unwrap();
        }
        assert_eq!(taken.unwrap(), Taken::AfterSignIn);
        assert_eq!(is_free(), ours);
        assert_eq!(is_free(), ours);
    }
}

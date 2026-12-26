use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
use windows::core::PWSTR;

pub fn ui_languages() -> Vec<String> {
    read().unwrap_or_default()
}

fn read() -> windows::core::Result<Vec<String>> {
    let (mut count, mut length) = (0, 0);
    // SAFETY: without a buffer the call only says how long one has to be.
    unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut length)? };
    let mut names = vec![0u16; length as usize];
    // SAFETY: `length` is the length of `names`.
    unsafe {
        let buffer = Some(PWSTR(names.as_mut_ptr()));
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buffer, &mut length)?;
    }
    // Each name ends in a zero, and the list ends in one more.
    Ok(names
        .split(|&unit| unit == 0)
        .take_while(|name| !name.is_empty())
        .map(String::from_utf16_lossy)
        .collect())
}

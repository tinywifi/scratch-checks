use super::{MAX_CLIP_BYTES, TOO_LARGE};
use crate::windows_formats::{
    NoPng, dib_to_png, hdrop_to_uris, html_fragment, is_png, trim_nul, trim_png, utf16_text,
};

const BAD_PICTURE: &str = "the picture is damaged or of an unknown type";
const BAD_HTML: &str = "the formatted text is damaged";
const BAD_FILES: &str = "the list of files is damaged";

// Windows-1252 from 0x80 to 0x9F. The rest of it is the same as Unicode.
const WINDOWS_1252: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
];

/// What Hoardling calls the format that Ditto stored as `name`.
pub fn name(name: &str) -> String {
    match name {
        "CF_UNICODETEXT" | "CF_TEXT" => "text/plain".to_string(),
        "HTML Format" => "text/html".to_string(),
        "Rich Text Format" => "text/rtf".to_string(),
        "PNG" | "image/png" | "CF_DIB" | "CF_DIBV5" => "image/png".to_string(),
        "CF_HDROP" => "text/uri-list".to_string(),
        other => format!("win:{other}"),
    }
}

/// Lowest first: what Hoardling can show, then what is only wanted when a
/// better format is missing, then what it merely keeps.
pub fn rank(name: &str) -> u8 {
    match name {
        "CF_TEXT" | "CF_DIB" | "CF_DIBV5" => 1,
        "CF_UNICODETEXT" | "HTML Format" | "Rich Text Format" | "PNG" | "image/png"
        | "CF_HDROP" => 0,
        _ => 2,
    }
}

/// How much of a format may be loaded for the result to have a chance of
/// fitting in a clip.
pub fn max_bytes(name: &str) -> usize {
    match name {
        // UTF-16 can shrink to half, and a bitmap to almost nothing. This has
        // room for an 8K screen.
        "CF_UNICODETEXT" | "CF_DIB" | "CF_DIBV5" => 2 * MAX_CLIP_BYTES,
        // Room for thousands of long paths. Millions of tiny ones would each
        // take many times their size in memory.
        "CF_HDROP" => MAX_CLIP_BYTES / 16,
        _ => MAX_CLIP_BYTES,
    }
}

pub fn data(name: &str, mut data: Vec<u8>) -> Result<Vec<u8>, &'static str> {
    let converted = match name {
        "" => return Err("its name is missing or too long"),
        "CF_UNICODETEXT" => utf16_text(&data).into_bytes(),
        "CF_TEXT" => ansi_text(&data).into_bytes(),
        "HTML Format" => html_fragment(&data).ok_or(BAD_HTML)?,
        "Rich Text Format" => {
            data.truncate(trim_nul(&data).len());
            data
        }
        "PNG" | "image/png" if is_png(&data) => {
            data.truncate(trim_png(&data).len());
            data
        }
        "PNG" | "image/png" => return Err(BAD_PICTURE),
        "CF_DIB" | "CF_DIBV5" => dib_to_png(&data, MAX_CLIP_BYTES).map_err(|why| match why {
            NoPng::Broken => BAD_PICTURE,
            NoPng::TooLarge(_) => TOO_LARGE,
        })?,
        "CF_HDROP" => hdrop_to_uris(&data, &ansi_text)
            .ok_or(BAD_FILES)?
            .into_bytes(),
        _ => data,
    };
    if converted.is_empty() {
        return Err("it is empty");
    }
    Ok(converted)
}

// Ditto doesn't record which code page the old text format is in. Text that is
// valid UTF-8 by chance is very rare, and Windows-1252 is the usual one.
fn ansi_text(data: &[u8]) -> String {
    let data = data.split(|b| *b == 0).next().unwrap_or_default();
    match std::str::from_utf8(data) {
        Ok(text) => text.to_string(),
        Err(_) => data
            .iter()
            .map(|b| match b {
                0x80..=0x9F => WINDOWS_1252[usize::from(b - 0x80)],
                _ => char::from(*b),
            })
            .collect(),
    }
}

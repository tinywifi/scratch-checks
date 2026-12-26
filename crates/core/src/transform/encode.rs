use super::{TransformError, position_of};

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const HEX: &[u8; 16] = b"0123456789ABCDEF";

pub(super) fn base64_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.as_bytes().chunks(3) {
        let byte = |i: usize| usize::from(chunk.get(i).copied().unwrap_or(0));
        let group = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(BASE64[group >> (18 - 6 * i) & 63])
            } else {
                '='
            });
        }
    }
    out
}

/// Takes the standard and the URL-safe alphabet, with or without padding and line breaks.
pub(super) fn base64_decode(input: &str) -> Result<String, TransformError> {
    let invalid = |at| {
        let (line, column) = position_of(input, at);
        TransformError::InvalidBase64 { line, column }
    };
    let url_safe = input.contains(['-', '_']);
    let mut out = Vec::with_capacity(input.len() / 4 * 3 + 3);
    let (mut held, mut held_bits) = (0u32, 0);
    let (mut digits, mut padding) = (0usize, 0usize);
    for (at, c) in input.char_indices() {
        let digit = match c {
            'A'..='Z' => u32::from(c) - u32::from('A'),
            'a'..='z' => u32::from(c) - u32::from('a') + 26,
            '0'..='9' => u32::from(c) - u32::from('0') + 52,
            '+' if !url_safe => 62,
            '/' if !url_safe => 63,
            '-' => 62,
            '_' => 63,
            '=' => {
                padding += 1;
                continue;
            }
            _ if c.is_whitespace() => continue,
            _ => return Err(invalid(at)),
        };
        if padding > 0 {
            return Err(invalid(at));
        }
        digits += 1;
        held = held << 6 | digit;
        held_bits += 6;
        if held_bits >= 8 {
            held_bits -= 8;
            out.push((held >> held_bits) as u8);
            held &= (1 << held_bits) - 1;
        }
    }
    let padded = padding == 0 || (padding <= 2 && (digits + padding).is_multiple_of(4));
    // Bits left over at the end are zero unless a character is missing or changed.
    if held_bits == 6 || held != 0 || !padded {
        return Err(invalid(input.trim_end().len()));
    }
    into_text(out)
}

fn into_text(bytes: Vec<u8>) -> Result<String, TransformError> {
    // Windows ends clipboard text at the first zero, so the rest would be lost.
    if bytes.contains(&0) {
        return Err(TransformError::NotText);
    }
    String::from_utf8(bytes).map_err(|_| TransformError::NotText)
}

/// Meant for one value inside an address, so `/`, `?`, `&` and the like are encoded as well.
pub(super) fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    out
}

/// A `+` stays a `+`, because only form data uses it for a space.
pub(super) fn url_decode(input: &str) -> Result<String, TransformError> {
    let bytes = input.as_bytes();
    let digit = |at: usize| {
        bytes
            .get(at)
            .and_then(|&b| char::from(b).to_digit(16))
            .map(|d| d as u8)
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte != b'%' {
            out.push(byte);
            at += 1;
        } else if let (Some(high), Some(low)) = (digit(at + 1), digit(at + 2)) {
            out.push(high << 4 | low);
            at += 3;
        } else {
            let (line, column) = position_of(input, at);
            return Err(TransformError::InvalidPercent { line, column });
        }
    }
    into_text(out)
}

#[cfg(test)]
mod tests {
    use super::super::tests::run;
    use super::super::{Transform, TransformError};

    const TEXTS: [&str; 8] = [
        "",
        "f",
        "fo",
        "foo",
        "a b&c=d/é?+%~\r\n\t",
        "שלום עולם",
        "Привет, е\u{308}",
        "👨\u{200d}👩\u{200d}👧 🏳️\u{200d}🌈",
    ];

    fn fails(t: Transform, input: &str) -> TransformError {
        t.apply(input).expect_err(input)
    }

    #[test]
    fn base64_matches_the_standard() {
        for (text, code) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("é?>~", "w6k/Pn4="),
        ] {
            assert_eq!(run(Transform::Base64Encode, text), code);
            assert_eq!(run(Transform::Base64Decode, code), text);
        }
    }

    #[test]
    fn encoding_and_decoding_gives_the_same_text() {
        for text in TEXTS {
            let base64 = run(Transform::Base64Encode, text);
            assert_eq!(run(Transform::Base64Decode, &base64), text);
            let url = run(Transform::UrlEncode, text);
            assert!(url.is_ascii(), "{url}");
            assert_eq!(run(Transform::UrlDecode, &url), text);
        }
    }

    #[test]
    fn base64_may_be_wrapped_url_safe_or_unpadded() {
        assert_eq!(run(Transform::Base64Decode, " Zm9v\r\nYmFy\n"), "foobar");
        assert_eq!(run(Transform::Base64Decode, "Zm8"), "fo");
        assert_eq!(run(Transform::Base64Decode, "w6k_Pn4"), "é?>~");
        assert_eq!(run(Transform::Base64Decode, "8J-YgA=="), "😀");
    }

    #[test]
    fn bad_base64_is_an_error_with_a_place() {
        for (bad, line, column) in [
            ("Zm9v!", 1, 5),
            ("Zm9v\nYé==", 2, 2),
            ("Zg==Zg==", 1, 5),
            ("Zm9vY", 1, 6),
            ("Zg=", 1, 4),
            ("Zm9v=", 1, 6),
            ("Zm9v====", 1, 9),
            ("=", 1, 2),
            ("Zh==", 1, 5),
            ("w6k/Pn4-", 1, 4),
        ] {
            assert_eq!(
                fails(Transform::Base64Decode, bad),
                TransformError::InvalidBase64 { line, column },
                "{bad:?}"
            );
        }
    }

    #[test]
    fn decoded_bytes_must_be_text() {
        assert_eq!(
            fails(Transform::Base64Decode, "Zm9v//79"),
            TransformError::NotText
        );
        // Windows ends clipboard text at the first zero, so the rest would be lost.
        assert_eq!(
            fails(Transform::Base64Decode, "YQBi"),
            TransformError::NotText
        );
        assert_eq!(
            fails(Transform::UrlDecode, "a%00b"),
            TransformError::NotText
        );
        assert_eq!(
            fails(Transform::UrlDecode, "ok%C3"),
            TransformError::NotText
        );
        assert_eq!(
            fails(Transform::UrlDecode, "ok%C3é"),
            TransformError::NotText
        );
    }

    #[test]
    fn url_encoding_keeps_only_unreserved_characters() {
        assert_eq!(
            run(Transform::UrlEncode, "AZaz09-_.~ a/b?c=1&d+é"),
            "AZaz09-_.~%20a%2Fb%3Fc%3D1%26d%2B%C3%A9"
        );
    }

    #[test]
    fn url_decoding_leaves_the_rest_alone() {
        assert_eq!(
            run(Transform::UrlDecode, "https://x.org/a%20b?q=%d7%A9+1&é=ж"),
            "https://x.org/a b?q=ש+1&é=ж"
        );
    }

    #[test]
    fn bad_url_codes_are_an_error_with_a_place() {
        for (bad, line, column) in [
            ("100%", 1, 4),
            ("a\né%2", 2, 2),
            ("%zz", 1, 1),
            ("%20%+5", 1, 4),
            ("%é0", 1, 1),
        ] {
            assert_eq!(
                fails(Transform::UrlDecode, bad),
                TransformError::InvalidPercent { line, column },
                "{bad:?}"
            );
        }
    }
}

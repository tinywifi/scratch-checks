//! Web addresses as browsers show them, which is not how they are copied.

use crate::clip::percent_decode;

/// With letters in place of `%C3%BC` and `xn--`. What cannot be decoded stays as
/// it is.
pub(crate) fn decoded(address: &str) -> String {
    let is_part = |c: char| c.is_ascii_alphanumeric() || c == '-';
    let address = percent_decode(address);
    let mut out = String::with_capacity(address.len());
    for piece in address.split_inclusive(|c| !is_part(c)) {
        let label = piece.trim_end_matches(|c| !is_part(c));
        let start = label.get(..4).filter(|s| s.eq_ignore_ascii_case("xn--"));
        match start.and_then(|start| from_punycode(&label[start.len()..])) {
            Some(letters) => out.extend([&letters, &piece[label.len()..]]),
            None => out.push_str(piece),
        }
    }
    out
}

/// The letters of one part of a host name, as RFC 3492 has it, without the `xn--`.
fn from_punycode(label: &str) -> Option<String> {
    let (plain, digits) = label.rsplit_once('-').unwrap_or(("", label));
    if digits.is_empty() {
        return None;
    }
    let mut out: Vec<char> = plain.chars().collect();
    let mut digits = digits.bytes().peekable();
    let (mut letter, mut at, mut bias) = (128u32, 0u32, 72u32);
    while digits.peek().is_some() {
        let before = at;
        let mut weight = 1u32;
        for step in (36u32..).step_by(36) {
            let digit = match digits.next()?.to_ascii_lowercase() {
                b @ b'a'..=b'z' => b - b'a',
                b @ b'0'..=b'9' => b - b'0' + 26,
                _ => return None,
            };
            at = at.checked_add(weight.checked_mul(digit.into())?)?;
            let threshold = step.saturating_sub(bias).clamp(1, 26);
            if u32::from(digit) < threshold {
                break;
            }
            weight = weight.checked_mul(36 - threshold)?;
        }
        let len = u32::try_from(out.len()).ok()? + 1;
        let mut delta = (at - before) / if before == 0 { 700 } else { 2 };
        delta += delta / len;
        bias = 0;
        while delta > 455 {
            delta /= 35;
            bias += 36;
        }
        bias += 36 * delta / (delta + 38);
        letter = letter.checked_add(at / len)?;
        at %= len;
        out.insert(at as usize, char::from_u32(letter)?);
        at += 1;
    }
    Some(out.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_get_their_letters_back() {
        for (address, shown) in [
            ("https://xn--bcher-kva.example/", "https://bücher.example/"),
            (
                "https://www.XN--Mnchen-3YA.example",
                "https://www.München.example",
            ),
            ("xn--fiqs8s", "中国"),
            ("xn--80akhbyknj4f:8080/a", "испытание:8080/a"),
            ("xn--mgbh0fb.xn--kgbechtv/", "مثال.إختبار/"),
            ("xn--ls8h.la", "💩.la"),
            ("xn--mller-kva-", "xn--mller-kva-"),
        ] {
            assert_eq!(decoded(address), shown, "{address}");
        }
    }

    #[test]
    fn paths_get_their_letters_back() {
        for (address, shown) in [
            ("a.example/wiki/Schl%C3%BCssel", "a.example/wiki/Schlüssel"),
            ("a.example/my%20bank?q=%26", "a.example/my bank?q=&"),
            ("a.example/100%", "a.example/100%"),
            ("a.example/caf\u{e9}", "a.example/caf\u{e9}"),
        ] {
            assert_eq!(decoded(address), shown, "{address}");
        }
    }

    #[test]
    fn what_is_no_punycode_stays() {
        for address in [
            "xn--",
            "xn--!",
            "xn--a-",
            "xn--b",
            "xn--99999999999",
            "xn--bcher-\u{fc}",
            "axn--bcher-kva",
        ] {
            assert_eq!(decoded(address), address);
        }
    }
}

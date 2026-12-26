/// Red, green, blue and alpha of `#rgb`, `#rrggbb` or `#rrggbbaa`, if the text holds nothing else.
pub fn hex_colour(text: &str) -> Option<[u8; 4]> {
    let digits = text.trim().strip_prefix('#')?;
    if !matches!(digits.len(), 3 | 6 | 8) || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    Some(match digits.len() {
        3 => {
            let doubled = |shift: u32| (value >> shift & 15) as u8 * 17;
            [doubled(8), doubled(4), doubled(0), 0xff]
        }
        6 => (value << 8 | 0xff).to_be_bytes(),
        _ => value.to_be_bytes(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_colours_become_rgba() {
        for (text, rgba) in [
            ("#f80", [0xff, 0x88, 0x00, 0xff]),
            ("#1A2b3C", [0x1a, 0x2b, 0x3c, 0xff]),
            ("#11223344", [0x11, 0x22, 0x33, 0x44]),
            (" #000 \r\n", [0, 0, 0, 0xff]),
        ] {
            assert_eq!(hex_colour(text), Some(rgba), "{text:?}");
        }
    }

    #[test]
    fn other_text_is_no_colour() {
        for text in [
            "",
            "#",
            "f80",
            "#ff",
            "#ffff",
            "#fffff",
            "#fffffff",
            "#112233445",
            "#ggg",
            "#+12",
            "##ff",
            "#fff #000",
            "#é1",
            "#١٢٣",
        ] {
            assert_eq!(hex_colour(text), None, "{text:?}");
        }
    }
}

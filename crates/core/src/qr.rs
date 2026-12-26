use qrcode::{EcLevel, QrCode, Version, bits::Bits};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TooLong;

impl std::fmt::Display for TooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("this text is too long for a QR code")
    }
}

impl std::error::Error for TooLong {}

/// A square grid of modules, row by row, without the quiet zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qr {
    pub size: usize,
    pub dark: Vec<bool>,
}

/// The most bytes the largest code holds, at level L.
const MOST_BYTES: usize = 2_953;

/// The whole text as one byte segment in the smallest version that fits. Left to
/// choose, the encoder puts parts of UTF-8 text in Kanji mode, which a scanner shows
/// as other characters.
fn bits(text: &str) -> Result<(Bits, EcLevel), TooLong> {
    if text.len() > MOST_BYTES {
        return Err(TooLong);
    }
    for level in [EcLevel::M, EcLevel::L] {
        for version in 1..=40 {
            let mut bits = Bits::new(Version::Normal(version));
            let fits = bits
                .push_byte_data(text.as_bytes())
                .and_then(|()| bits.push_terminator(level));
            if fits.is_ok() {
                return Ok((bits, level));
            }
        }
    }
    Err(TooLong)
}

pub fn qr(text: &str) -> Result<Qr, TooLong> {
    let (bits, level) = bits(text)?;
    let code = QrCode::with_bits(bits, level).map_err(|_| TooLong)?;
    let size = code.width();
    let dark = code
        .to_colors()
        .into_iter()
        .map(|c| c == qrcode::Color::Dark)
        .collect();
    Ok(Qr { size, dark })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_is_square() {
        let code = qr("https://example.com").unwrap();
        assert!(code.size >= 21);
        assert_eq!(code.dark.len(), code.size * code.size);
        assert!(code.dark.iter().any(|&d| d));
    }

    /// The mode and the bytes of the first segment, read as a scanner reads them.
    fn first_segment(text: &str) -> (usize, Vec<u8>) {
        let (bits, _) = bits(text).unwrap();
        let wide = !matches!(bits.version(), Version::Normal(1..=9));
        let data = bits.into_bytes();
        let read = |from: usize, len: usize| {
            (from..from + len).fold(0, |value, i| {
                value << 1 | usize::from(data[i / 8] >> (7 - i % 8) & 1)
            })
        };
        let count_bits = if wide { 16 } else { 8 };
        let start = 4 + count_bits;
        let bytes = (0..read(4, count_bits))
            .map(|i| read(start + i * 8, 8) as u8)
            .collect();
        (read(0, 4), bytes)
    }

    #[test]
    fn the_whole_text_is_one_byte_segment() {
        for text in [
            "こんにちは世界、これは日本語のテキストです。".to_string(),
            "Съешь же ещё этих мягких французских булок".into(),
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{1F600}".repeat(20),
            "aABCDEFGHIJ".repeat(268),
            "a".repeat(2953),
        ] {
            assert_eq!(first_segment(&text), (0b0100, text.into_bytes()));
        }
        assert_eq!(qr(&"a".repeat(2954)), Err(TooLong));
    }

    #[test]
    fn medium_correction_comes_first() {
        // 16 bytes need version 2 (25 modules) at level M, and fit version 1 (21) at L.
        assert_eq!(qr(&"a".repeat(16)).unwrap().size, 25);
    }

    #[test]
    fn qr_too_long() {
        assert_eq!(qr(&"a".repeat(4000)), Err(TooLong));
        assert_eq!(TooLong.to_string(), "this text is too long for a QR code");
    }

    #[test]
    fn falls_back_to_low_correction() {
        // fits version 40 at level L (2953 bytes) but not at M (2331)
        assert!(qr(&"a".repeat(2500)).is_ok());
    }
}

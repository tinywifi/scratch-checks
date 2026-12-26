/// Whether text reads from the right, which its first letter decides.
pub fn is_rtl(text: &str) -> bool {
    let first = text.chars().find(|c| c.is_alphabetic());
    // The blocks that Unicode sets aside for scripts written from the right.
    first.is_some_and(|c| {
        matches!(u32::from(c), 0x590..=0x8ff | 0xfb1d..=0xfdff | 0xfe70..=0xfeff | 0x10800..=0x10fff | 0x1e800..=0x1efff)
    })
}

#[cfg(test)]
mod tests {
    use super::is_rtl;

    #[test]
    fn the_first_letter_decides() {
        for text in ["שלום", "مرحبا hello", "12. (שלום)", "\u{fef5}"] {
            assert!(is_rtl(text), "{text}");
        }
        for text in ["", "12 +", "hello שלום", "東京", "Ж", "é"] {
            assert!(!is_rtl(text), "{text}");
        }
    }
}

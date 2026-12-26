//! The languages the person wants to read, as BCP 47 tags, the preferred one
//! first. The list is empty when the system does not say.

#[cfg(target_os = "macos")]
pub use crate::macos::language::ui_languages;
#[cfg(windows)]
pub use crate::windows::language::ui_languages;

/// Only development builds run elsewhere.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn ui_languages() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn the_system_names_at_least_one_language() {
        let tags = ui_languages();
        assert!(!tags.is_empty());
        for tag in &tags {
            let part = |c: char| c.is_ascii_alphanumeric() || c == '-';
            assert!(!tag.is_empty() && tag.chars().all(part), "{tag:?}");
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn development_builds_name_no_language() {
        assert!(ui_languages().is_empty());
    }
}

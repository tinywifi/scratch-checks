use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcrError {
    NoLanguage,
    BadImage,
    Failed(String),
}

impl fmt::Display for OcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OcrError::NoLanguage => f.write_str(no_language(cfg!(target_os = "macos"))),
            OcrError::BadImage => {
                write!(f, "the image could not be read, or it is too large to scan")
            }
            OcrError::Failed(message) => write!(f, "reading text from the image failed: {message}"),
        }
    }
}

impl std::error::Error for OcrError {}

fn no_language(macos: bool) -> &'static str {
    if macos {
        "this Mac offers no language for reading text; update macOS and try again"
    } else {
        "no language is installed for reading text; add one in the system language settings"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_windows_is_told_to_add_a_language() {
        assert!(no_language(false).contains("add one in the system language settings"));
        // macOS brings its languages with it, so there is nothing to add there.
        assert!(!no_language(true).contains("add"));
        assert!(no_language(true).contains("update macOS"));
    }
}

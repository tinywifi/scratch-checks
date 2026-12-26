use crate::ocr::OcrError;
use hoardling_core::png_size;
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{msg_send, sel};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSError, NSRect, NSString};
use std::ffi::CStr;
use std::sync::OnceLock;

const MAX_PIXELS: u64 = 100_000_000;
const VISION: &CStr = c"/System/Library/Frameworks/Vision.framework/Vision";

// VNRequestTextRecognitionLevelAccurate
const LEVEL_ACCURATE: isize = 0;
const VISION_DOMAIN: &str = "com.apple.Vision";
// VNErrorInvalidFormat and VNErrorInvalidImage
const BAD_IMAGE_CODES: [isize; 2] = [2, 13];

struct Line {
    text: String,
    left: f64,
    bottom: f64,
    top: f64,
}

/// Blocks while Vision works, so call it from a worker thread.
pub fn recognise(png: &[u8]) -> Result<String, OcrError> {
    check_size(png)?;
    autoreleasepool(|_| run(png))
}

fn check_size(png: &[u8]) -> Result<(), OcrError> {
    let (width, height) = png_size(png).ok_or(OcrError::BadImage)?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > MAX_PIXELS {
        return Err(OcrError::BadImage);
    }
    Ok(())
}

fn run(png: &[u8]) -> Result<String, OcrError> {
    load_vision()?;
    let request_class = class(c"VNRecognizeTextRequest")?;
    let handler_class = class(c"VNImageRequestHandler")?;

    // SAFETY: the selectors below are part of Vision's public API and the
    // argument and return types match their documented signatures.
    unsafe {
        let request: Retained<AnyObject> = msg_send![request_class, new];
        configure(&request)?;

        let data = NSData::with_bytes(png);
        let options = NSDictionary::<NSString, AnyObject>::new();
        let handler: Allocated<AnyObject> = msg_send![handler_class, alloc];
        let handler: Retained<AnyObject> =
            msg_send![handler, initWithData: &*data, options: &*options];

        let requests = NSArray::from_slice(&[&*request]);
        let done: Result<(), Retained<NSError>> =
            msg_send![&*handler, performRequests: &*requests, error: _];
        done.map_err(|error| vision_error(&error))?;

        Ok(join_lines(read_lines(&request)))
    }
}

// Linking Vision would load it at start even on systems where AppKit does not.
fn load_vision() -> Result<(), OcrError> {
    static LOADED: OnceLock<bool> = OnceLock::new();
    let loaded = *LOADED.get_or_init(|| {
        // SAFETY: a plain dlopen of a system framework by absolute path.
        unsafe { !libc::dlopen(VISION.as_ptr(), libc::RTLD_LAZY).is_null() }
    });
    if loaded {
        Ok(())
    } else {
        Err(OcrError::Failed(
            "the Vision framework is not available".into(),
        ))
    }
}

fn class(name: &CStr) -> Result<&'static AnyClass, OcrError> {
    AnyClass::get(name)
        .ok_or_else(|| OcrError::Failed(format!("{} is missing", name.to_string_lossy())))
}

unsafe fn configure(request: &AnyObject) -> Result<(), OcrError> {
    unsafe {
        let _: () = msg_send![request, setRecognitionLevel: LEVEL_ACCURATE];
        let _: () = msg_send![request, setUsesLanguageCorrection: Bool::YES];

        if responds(request, sel!(setAutomaticallyDetectsLanguage:)) {
            let _: () = msg_send![request, setAutomaticallyDetectsLanguage: Bool::YES];
        }
        if responds(request, sel!(supportedRecognitionLanguagesAndReturnError:)) {
            let languages: Result<Retained<NSArray<NSString>>, Retained<NSError>> =
                msg_send![request, supportedRecognitionLanguagesAndReturnError: _];
            if languages.is_ok_and(|list| list.is_empty()) {
                return Err(OcrError::NoLanguage);
            }
        }
    }
    Ok(())
}

unsafe fn responds(object: &AnyObject, selector: objc2::runtime::Sel) -> bool {
    let answer: Bool = unsafe { msg_send![object, respondsToSelector: selector] };
    answer.as_bool()
}

unsafe fn read_lines(request: &AnyObject) -> Vec<Line> {
    let results: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![request, results] };
    let Some(results) = results else {
        return Vec::new();
    };

    let mut lines = Vec::new();
    for observation in results.to_vec() {
        // SAFETY: each result of a text request is a VNRecognizedTextObservation.
        let candidates: Retained<NSArray<AnyObject>> =
            unsafe { msg_send![&*observation, topCandidates: 1usize] };
        let Some(best) = candidates.firstObject() else {
            continue;
        };
        let text: Retained<NSString> = unsafe { msg_send![&*best, string] };
        let frame: NSRect = unsafe { msg_send![&*observation, boundingBox] };
        lines.push(Line {
            text: text.to_string(),
            left: frame.origin.x,
            bottom: frame.origin.y,
            top: frame.origin.y + frame.size.height,
        });
    }
    lines
}

// Vision's boxes are normalised with the origin at the bottom left.
fn join_lines(mut lines: Vec<Line>) -> String {
    lines.retain(|line| !line.text.trim().is_empty());
    lines.sort_by(|a, b| b.top.total_cmp(&a.top));

    let mut rows: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        let middle = (line.top + line.bottom) / 2.0;
        match rows.last_mut() {
            Some(row) if middle >= row[0].bottom && middle <= row[0].top => row.push(line),
            _ => rows.push(vec![line]),
        }
    }

    let mut text = Vec::new();
    for mut row in rows {
        row.sort_by(|a, b| a.left.total_cmp(&b.left));
        text.extend(row.into_iter().map(|line| line.text));
    }
    text.join("\n")
}

fn vision_error(error: &NSError) -> OcrError {
    if error.domain().to_string() == VISION_DOMAIN && BAD_IMAGE_CODES.contains(&error.code()) {
        OcrError::BadImage
    } else {
        OcrError::Failed(error.localizedDescription().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_LINES: &[u8] = include_bytes!("../../tests/fixtures/two_lines.png");
    const BLANK: &[u8] = include_bytes!("../../tests/fixtures/blank.png");

    fn line(text: &str, left: f64, bottom: f64, top: f64) -> Line {
        Line {
            text: text.into(),
            left,
            bottom,
            top,
        }
    }

    fn header(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png
    }

    fn squash(text: &str) -> String {
        text.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    }

    #[test]
    fn reads_plain_text() {
        let text = recognise(TWO_LINES).expect("fixture should be readable");
        assert_eq!(squash(&text), "helloworldclipboardhistory");
        let first = text.lines().next().unwrap_or_default();
        assert_eq!(squash(first), "helloworld");
    }

    #[test]
    fn image_without_text_is_empty() {
        assert_eq!(recognise(BLANK), Ok(String::new()));
    }

    #[test]
    fn bad_png_is_an_error() {
        assert_eq!(
            recognise(b"not an image at all, just text"),
            Err(OcrError::BadImage)
        );
        assert_eq!(recognise(&[]), Err(OcrError::BadImage));
        // A valid header with no image data behind it gets past our check.
        assert!(recognise(&header(10, 10)).is_err());
    }

    #[test]
    fn oversized_image_is_refused_before_decoding() {
        assert_eq!(recognise(&header(20_000, 20_000)), Err(OcrError::BadImage));
        assert_eq!(
            recognise(&header(u32::MAX, u32::MAX)),
            Err(OcrError::BadImage)
        );
        assert_eq!(recognise(&header(0, 50)), Err(OcrError::BadImage));
    }

    #[test]
    fn size_limit_is_100_megapixels() {
        assert_eq!(check_size(&header(10_000, 10_000)), Ok(()));
        assert_eq!(check_size(&header(10_000, 10_001)), Err(OcrError::BadImage));
    }

    #[test]
    fn lines_run_top_to_bottom() {
        let lines = vec![
            line("last", 0.1, 0.1, 0.2),
            line("first", 0.1, 0.7, 0.8),
            line("middle", 0.1, 0.4, 0.5),
        ];
        assert_eq!(join_lines(lines), "first\nmiddle\nlast");
    }

    #[test]
    fn same_row_runs_left_to_right() {
        let lines = vec![
            line("right", 0.6, 0.50, 0.60),
            line("left", 0.1, 0.52, 0.62),
            line("below", 0.1, 0.2, 0.3),
        ];
        assert_eq!(join_lines(lines), "left\nright\nbelow");
    }

    #[test]
    fn blank_lines_are_dropped() {
        let lines = vec![line("  ", 0.1, 0.5, 0.6), line("text", 0.1, 0.1, 0.2)];
        assert_eq!(join_lines(lines), "text");
    }
}

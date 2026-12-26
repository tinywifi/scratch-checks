use super::paste::{
    Desktop, Step, System, TYPING, Target, Typing, in_front, input_method_composes as composing,
    releases,
};
use crate::type_text::{Keys, Piece, Typed, drive, input_method_composes, only_one};
use crate::{Blocked, Error};
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2::rc::autoreleasepool;
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFRetained, CFString, CFType};
use objc2_core_graphics::{
    CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
};
use std::ptr::NonNull;
use std::sync::mpsc;
use std::time::Duration;

const RETURN: u16 = 0x24;
const TAB: u16 = 0x30;
const ESCAPE: u16 = 0x35;
const SHIFT: u16 = 0x38;
const OPTION: u16 = 0x3A;
const CAPS_LOCK: u16 = 0x39;
/// How long an app gets to say which of its windows is focused.
pub(super) const ANSWER: Duration = Duration::from_millis(200);
// How long the main thread gets to say which input source is current.
const MAIN_ANSWER: Duration = Duration::from_secs(1);

/// A key event and the text it carries, if it types a character.
type Stroke = (Step, Option<Vec<u16>>);

/// Types into `target` if it is in front, and never brings it there. Call it from
/// a worker thread, after `give_way` as for a paste and `bring_forward`. An error
/// before the first key means nothing was typed.
///
/// Typing is refused while an input method composes. The main thread is asked,
/// so its run loop must be running, or nothing is typed. Some input methods do not
/// show that they compose, and may rewrite the text: tools that work through an
/// event tap, such as EVKey and OpenKey, and possibly Vietnamese Telex and VNI.
pub fn type_text(
    target: &Target,
    text: &str,
    delay: Duration,
    stop: &mut dyn FnMut() -> bool,
) -> Result<Typed, Error> {
    let _alone = only_one()?;
    autoreleasepool(|_| {
        let layout = TYPING.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // A remote console would read a made-up key code as some other letter.
        if lacks_a_key(text, &layout) {
            return Err(Error::Os(
                "the keyboard layout cannot type every character of this text".into(),
            ));
        }
        let mut keyboard = Keyboard {
            pid: target.pid,
            window: Some(window_to_type_into(&System, target)?),
            layout,
        };
        drive(text, delay, stop, &mut keyboard)
    })
}

pub(super) fn window_to_type_into(
    desktop: &dyn Desktop,
    target: &Target,
) -> Result<CFRetained<CFType>, Error> {
    in_front(desktop, Some(target)).map_err(Error::Blocked)?;
    focused_window(target.pid, ANSWER).ok_or(Error::Blocked(Blocked::NoTarget))
}

struct Keyboard {
    pid: i32,
    // The app staying in front is not enough: another of its windows must not
    // get the rest of the text. `None` after Enter or Tab, until the next key.
    window: Option<CFRetained<CFType>>,
    layout: Vec<Typing>,
}

impl Keys for Keyboard {
    fn may_go_on(&mut self) -> bool {
        autoreleasepool(|_| {
            !CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, ESCAPE)
                && System.frontmost() == Some(self.pid)
                && focused_window(self.pid, ANSWER)
                    .is_some_and(|now| self.window.as_ref().is_none_or(|then| *then == now))
        })
    }

    // The target is in front by now, so with one input source per document this
    // is the one of its document.
    fn ready(&mut self) -> Result<(), Error> {
        match on_main(composing, MAIN_ANSWER) {
            Some(false) => Ok(()),
            Some(true) => Err(input_method_composes()),
            None => Err(Error::Os(
                "the input method could not be checked in time".into(),
            )),
        }
    }

    fn holding(&mut self) -> bool {
        // Modifiers, and a Caps Lock that reads as down, do not repeat.
        (0..0x80).any(|code| {
            !(0x36..=0x3F).contains(&code)
                && code != CAPS_LOCK
                && CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, code)
        })
    }

    fn press(&mut self, piece: Piece) -> Result<(), Error> {
        self.window = match piece {
            Piece::Enter | Piece::Tab => None,
            Piece::Char(_) => self
                .window
                .take()
                .or_else(|| focused_window(self.pid, ANSWER)),
        };
        let strokes = strokes(piece, &self.layout);
        let chord: Vec<Step> = strokes.iter().map(|(step, _)| *step).collect();
        let held = releases(&chord, |code| {
            CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, code)
        });
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        // All are made before the first is posted, so a failure leaves no key down.
        let events = held
            .into_iter()
            .map(|step| (step, None))
            .chain(strokes)
            .map(|(step, text)| {
                let event = CGEvent::new_keyboard_event(source.as_deref(), step.code, !step.up)
                    .ok_or_else(|| Error::Os("could not create a key event".into()))?;
                CGEvent::set_flags(Some(&event), step.flags);
                if let Some(text) = text {
                    // SAFETY: the pointer and length describe `text`, which is copied.
                    unsafe {
                        CGEvent::keyboard_set_unicode_string(
                            Some(&event),
                            text.len() as _,
                            text.as_ptr(),
                        );
                    }
                }
                Ok(event)
            })
            .collect::<Result<Vec<_>, Error>>()?;
        for event in &events {
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
        }
        Ok(())
    }
}

// `None` when the main thread gave no answer in time. Waiting without a limit
// could hang for ever, and on the main thread itself it would deadlock.
fn on_main<T: Send + 'static>(
    ask: impl FnOnce() -> T + Send + 'static,
    limit: Duration,
) -> Option<T> {
    if MainThreadMarker::new().is_some() {
        return Some(ask());
    }
    let (answer, wait) = mpsc::sync_channel(1);
    DispatchQueue::main().exec_async(move || {
        let _ = answer.send(ask());
    });
    wait.recv_timeout(limit).ok()
}

/// The window that gets the keys of this app. A sheet counts as one of its own.
pub(super) fn focused_window(pid: i32, limit: Duration) -> Option<CFRetained<CFType>> {
    // SAFETY: any process id is accepted.
    let app = unsafe { AXUIElement::new_application(pid) };
    // SAFETY: a plain setting on our own reference.
    unsafe { app.set_messaging_timeout(limit.as_secs_f32()) };
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `value` outlives the call.
    let status = unsafe {
        app.copy_attribute_value(
            &CFString::from_static_str("AXFocusedWindow"),
            NonNull::from(&mut value),
        )
    };
    if status != AXError::Success {
        return None;
    }
    // SAFETY: copy rule, so the value is ours to release.
    NonNull::new(value.cast_mut()).map(|value| unsafe { CFRetained::from_raw(value) })
}

fn lacks_a_key(text: &str, layout: &[Typing]) -> bool {
    // Line breaks, tabs and control characters are dealt with elsewhere.
    text.chars()
        .filter(|c| !c.is_control())
        .any(|c| !layout.iter().any(|(typed, ..)| *typed == c))
}

fn strokes(piece: Piece, layout: &[Typing]) -> Vec<Stroke> {
    let (code, flags, text) = match piece {
        Piece::Enter => (RETURN, CGEventFlags::empty(), None),
        Piece::Tab => (TAB, CGEventFlags::empty(), None),
        Piece::Char(c) => {
            // `lacks_a_key` has refused text with a character that is not here.
            let found = layout.iter().find(|(typed, ..)| *typed == c);
            let (code, flags) = found.map_or((0, CGEventFlags::empty()), |f| (f.1, f.2));
            let text = c.encode_utf16(&mut [0; 2]).to_vec();
            (code, flags, Some(text))
        }
    };
    let mut modifiers = Vec::new();
    if flags.contains(CGEventFlags::MaskShift) {
        modifiers.push((SHIFT, CGEventFlags::MaskShift));
    }
    if flags.contains(CGEventFlags::MaskAlternate) {
        modifiers.push((OPTION, CGEventFlags::MaskAlternate));
    }
    let mut down = CGEventFlags::empty();
    let mut steps = Vec::new();
    for &(code, flag) in &modifiers {
        down |= flag;
        let step = Step {
            code,
            up: false,
            flags: down,
        };
        steps.push((step, None));
    }
    for up in [false, true] {
        let step = Step {
            code,
            up,
            flags: down,
        };
        steps.push((step, text.clone()));
    }
    for &(code, flag) in modifiers.iter().rev() {
        down.remove(flag);
        let step = Step {
            code,
            up: true,
            flags: down,
        };
        steps.push((step, None));
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(code: u16, up: bool, flags: CGEventFlags) -> Step {
        Step { code, up, flags }
    }

    #[test]
    fn a_character_of_the_layout_is_its_key_with_its_modifiers() {
        let shift = CGEventFlags::MaskShift;
        let none = CGEventFlags::empty();
        let layout = [('@', 19, shift)];
        let text = Some(vec![u16::from(b'@')]);
        assert_eq!(
            strokes(Piece::Char('@'), &layout),
            [
                (step(SHIFT, false, shift), None),
                (step(19, false, shift), text.clone()),
                (step(19, true, shift), text),
                (step(SHIFT, true, none), None),
            ]
        );
    }

    #[test]
    fn text_the_layout_cannot_type_is_told_apart() {
        let layout = [('a', 0, CGEventFlags::empty())];
        assert!(!lacks_a_key("aa\r\n\ta", &layout));
        assert!(lacks_a_key("a\u{1f600}", &layout));
        assert!(lacks_a_key("^", &layout));
    }

    #[test]
    fn a_main_thread_that_does_not_answer_gives_nothing() {
        // The harness runs no main loop, and a new thread is never the main one.
        let asked = std::thread::spawn(|| on_main(|| 1, Duration::from_millis(50)));
        assert_eq!(asked.join().unwrap(), None);
    }

    #[test]
    fn enter_is_its_key_without_text() {
        let enter = strokes(Piece::Enter, &[]);
        assert_eq!(enter[0], (step(RETURN, false, CGEventFlags::empty()), None));
    }
}

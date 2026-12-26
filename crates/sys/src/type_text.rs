//! Types a clip as keystrokes, for programs that refuse a paste.

use crate::Error;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
pub use crate::macos::type_text::type_text;
#[cfg(windows)]
pub use crate::windows::type_text::type_text;

/// There are no windows to type into here.
#[cfg(not(any(windows, target_os = "macos")))]
pub enum Target {}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn type_text(
    _target: &Target,
    _text: &str,
    _delay: Duration,
    _stop: &mut dyn FnMut() -> bool,
) -> Result<Typed, Error> {
    Err(Error::Os(
        "typing a clip works on Windows and macOS only".into(),
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Typed {
    /// Characters of the text that were typed; CR LF counts as two.
    pub typed: usize,
    /// False when `stop`, Escape or a change of window ended it early.
    pub finished: bool,
}

// Without `typed`, which is the length of a password, so that no log gets it.
impl std::fmt::Debug for Typed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut shown = f.debug_struct("Typed");
        shown
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

// Two calls at once would mix their keys.
pub(crate) fn only_one() -> Result<MutexGuard<'static, ()>, Error> {
    match TYPING_NOW.try_lock() {
        Ok(guard) => Ok(guard),
        Err(TryLockError::Poisoned(poisoned)) => Ok(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => Err(Error::Os("a clip is already being typed".into())),
    }
}

static TYPING_NOW: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Piece {
    Enter,
    Tab,
    Char(char),
}

pub(crate) trait Keys {
    /// False once Escape was pressed or the target is no longer in front.
    fn may_go_on(&mut self) -> bool;
    /// True while a key other than a modifier is down.
    fn holding(&mut self) -> bool {
        false
    }
    /// Asked with the target in front, before the first key and again after an
    /// Enter or Tab, which may have led to a field with an input method on.
    /// Windows asks the input method window of the focused control. macOS asks
    /// the main thread for the current input source.
    fn ready(&mut self) -> Result<(), Error> {
        Ok(())
    }
    /// Every key this puts down has come up again when it returns.
    fn press(&mut self, piece: Piece) -> Result<(), Error>;
}

// Never zero, so that the target reads keys about as fast as they are sent and
// few are still queued when its windows change.
const SHORTEST_PAUSE: Duration = Duration::from_millis(1);
const POLL: Duration = Duration::from_millis(10);
// Enter and Tab can move the focus or open a window, which takes a moment.
const AFTER_A_JUMP: Duration = Duration::from_millis(100);
// How long to wait for the keys of the shortcut to be let go of.
const LET_GO: Duration = Duration::from_secs(2);

/// About how long it takes to type this text.
pub fn time_for(text: &str, delay: Duration) -> Duration {
    let is_jump = |c: &char| matches!(c, '\n' | '\r' | '\t');
    let jumps = text.chars().filter(is_jump).count() - text.matches("\r\n").count();
    let others = text.chars().filter(|c| !is_jump(c)).count();
    let times = |pause: Duration, count| pause * u32::try_from(count).unwrap_or(u32::MAX);
    times(delay.max(AFTER_A_JUMP), jumps) + times(delay.max(SHORTEST_PAUSE), others)
}

/// Waits until `held` answers no or `stop` answers yes, for up to `limit`. False
/// when the time ran out.
pub(crate) fn wait_until_up(
    mut held: impl FnMut() -> bool,
    limit: Duration,
    stop: &mut dyn FnMut() -> bool,
) -> bool {
    let from = Instant::now();
    while held() && !stop() {
        if from.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(POLL);
    }
    true
}

// `stop` is asked before each character, and about every `POLL` in a longer pause.
// It may take a moment, so the window is looked at after it.
pub(crate) fn drive(
    text: &str,
    delay: Duration,
    stop: &mut dyn FnMut() -> bool,
    keys: &mut dyn Keys,
) -> Result<Typed, Error> {
    let unprintable = |c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t');
    if text.chars().any(unprintable) {
        return Err(Error::Os(
            "the text holds control characters, which cannot be typed".into(),
        ));
    }
    // A key still down from the shortcut would repeat into the target.
    if !wait_until_up(|| keys.holding(), LET_GO, stop) {
        return Err(Error::Os("let go of all keys and try again".into()));
    }
    let mut chars = text.chars().peekable();
    let mut typed = 0;
    let mut ask = true;
    while let Some(c) = chars.next() {
        let mut length = 1;
        let piece = match c {
            '\r' => {
                length += usize::from(chars.next_if_eq(&'\n').is_some());
                Piece::Enter
            }
            '\n' => Piece::Enter,
            '\t' => Piece::Tab,
            c => Piece::Char(c),
        };
        let pause = if typed == 0 {
            Duration::ZERO
        } else {
            delay.max(if ask { AFTER_A_JUMP } else { SHORTEST_PAUSE })
        };
        // A long pause is slept in slices, so that a tap on Escape is not missed.
        let from = Instant::now();
        loop {
            if stop() || !keys.may_go_on() {
                return Ok(Typed {
                    typed,
                    finished: false,
                });
            }
            let left = pause.saturating_sub(from.elapsed());
            if !left.is_zero() {
                std::thread::sleep(left.min(POLL));
            } else if ask {
                keys.ready().map_err(|error| after(typed, error))?;
                // Asking takes a moment, so the window is looked at once more.
                ask = false;
            } else {
                break;
            }
        }
        keys.press(piece).map_err(|error| after(typed, error))?;
        ask = matches!(piece, Piece::Enter | Piece::Tab);
        typed += length;
    }
    Ok(Typed {
        typed,
        finished: true,
    })
}

fn after(typed: usize, error: Error) -> Error {
    match typed {
        0 => error,
        _ => Error::Os(format!("only part of the text was typed: {error}")),
    }
}

pub(crate) fn input_method_composes() -> Error {
    Error::Os("switch the input method to letters first, then type the clip again".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Fake<'a> {
        pressed: Vec<Piece>,
        // Escape or another window, after this many pieces.
        leaves_after: usize,
        stop_after: usize,
        stop: &'a Cell<bool>,
        // Looks at the keyboard until the shortcut's keys are up.
        held: usize,
        refuses_at: usize,
        // How many keys were down, and pressed, each time it was asked.
        asked: Vec<(usize, usize)>,
        composes_at: usize,
    }

    impl Keys for Fake<'_> {
        fn holding(&mut self) -> bool {
            self.held = self.held.saturating_sub(1);
            self.held > 0
        }

        fn ready(&mut self) -> Result<(), Error> {
            self.asked.push((self.held, self.pressed.len()));
            if self.asked.len() > self.composes_at {
                return Err(input_method_composes());
            }
            Ok(())
        }

        fn may_go_on(&mut self) -> bool {
            self.pressed.len() < self.leaves_after
        }

        fn press(&mut self, piece: Piece) -> Result<(), Error> {
            if self.pressed.len() == self.refuses_at {
                return Err(Error::Os("refused".into()));
            }
            self.pressed.push(piece);
            if self.pressed.len() == self.stop_after {
                self.stop.set(true);
            }
            Ok(())
        }
    }

    fn fake(stop: &Cell<bool>) -> Fake<'_> {
        Fake {
            pressed: Vec::new(),
            leaves_after: usize::MAX,
            stop_after: usize::MAX,
            stop,
            held: 0,
            refuses_at: usize::MAX,
            asked: Vec::new(),
            composes_at: usize::MAX,
        }
    }

    #[test]
    fn enter_and_tab_get_time_to_take_effect() {
        for text in ["\ta", "\na"] {
            let from = Instant::now();
            run(text, usize::MAX, usize::MAX);
            assert!(from.elapsed() >= Duration::from_millis(100));
        }
    }

    #[test]
    fn the_time_is_known_before() {
        let ms = Duration::from_millis;
        assert_eq!(time_for(&"é".repeat(500), Duration::ZERO), ms(500));
        assert_eq!(time_for(&"a".repeat(500), ms(10)), ms(5000));
        assert_eq!(time_for("a\tb\r\nc\r\n\rd", ms(10)), ms(440));
        assert_eq!(time_for("a\n", ms(300)), ms(600));
        let text = "ab\tcd\ne".repeat(2);
        let from = Instant::now();
        run(&text, usize::MAX, usize::MAX);
        let (took, expected) = (from.elapsed(), time_for(&text, Duration::ZERO));
        assert!(took >= expected * 9 / 10, "{took:?} and not {expected:?}");
    }

    #[test]
    fn typing_waits_for_held_keys_and_gives_up_if_they_stay() {
        let stop = Cell::new(false);
        let mut soon = Fake {
            held: 3,
            ..fake(&stop)
        };
        assert!(drive("a", Duration::ZERO, &mut || stop.get(), &mut soon).is_ok());
        assert_eq!(soon.held, 0);
        let mut never = Fake {
            held: usize::MAX,
            ..fake(&stop)
        };
        assert!(drive("a", Duration::ZERO, &mut || stop.get(), &mut never).is_err());
        assert!(never.pressed.is_empty());
    }

    #[test]
    fn a_wait_ends_when_the_keys_are_up_or_the_time_is() {
        let mut looks = 3;
        let held = || {
            looks -= 1;
            looks > 0
        };
        assert!(wait_until_up(held, LET_GO, &mut || false));
        assert_eq!(looks, 0);
        let from = Instant::now();
        assert!(!wait_until_up(
            || true,
            Duration::from_millis(30),
            &mut || false
        ));
        assert!(from.elapsed() >= Duration::from_millis(30));
        assert!(wait_until_up(|| false, Duration::ZERO, &mut || false));
    }

    #[test]
    fn the_input_method_is_asked_after_the_held_keys_and_after_each_jump() {
        let stop = Cell::new(false);
        let mut keys = Fake {
            held: 3,
            ..fake(&stop)
        };
        drive("ab\tc\nd", Duration::ZERO, &mut || stop.get(), &mut keys).unwrap();
        assert_eq!(keys.asked, [(0, 0), (0, 3), (0, 5)]);
        let mut composing = Fake {
            composes_at: 1,
            ..fake(&stop)
        };
        let error = drive(
            "a\tsecret",
            Duration::ZERO,
            &mut || stop.get(),
            &mut composing,
        )
        .unwrap_err();
        assert!(error.to_string().contains("part of"), "{error}");
        assert_eq!(composing.pressed.len(), 2);
    }

    #[test]
    fn a_second_call_is_refused_while_one_types() {
        let first = only_one().unwrap();
        assert!(only_one().is_err());
        drop(first);
        assert!(only_one().is_ok());
    }

    #[test]
    fn a_refusal_half_way_says_that_part_is_there() {
        let stop = Cell::new(false);
        let mut fake = Fake {
            refuses_at: 1,
            ..fake(&stop)
        };
        let error = drive("ab", Duration::ZERO, &mut || stop.get(), &mut fake).unwrap_err();
        assert_eq!(
            error.to_string(),
            "only part of the text was typed: refused"
        );
    }

    fn run(text: &str, leaves_after: usize, stop_after: usize) -> (Typed, Vec<Piece>) {
        let stop = Cell::new(stop_after == 0);
        let mut fake = Fake {
            leaves_after,
            stop_after,
            ..fake(&stop)
        };
        let typed = drive(text, Duration::ZERO, &mut || stop.get(), &mut fake).unwrap();
        (typed, fake.pressed)
    }

    fn typed(typed: usize, finished: bool) -> Typed {
        Typed { typed, finished }
    }

    #[test]
    fn the_result_does_not_print_how_much_was_typed() {
        // For a password that is its length.
        assert_eq!(
            format!("{:?}", typed(12, true)),
            "Typed { finished: true, .. }"
        );
    }

    #[test]
    fn every_line_break_is_one_enter() {
        let (result, pressed) = run("a\r\nb\nc\rd\t", usize::MAX, usize::MAX);
        use Piece::{Char, Enter, Tab};
        assert_eq!(
            pressed,
            [
                Char('a'),
                Enter,
                Char('b'),
                Enter,
                Char('c'),
                Enter,
                Char('d'),
                Tab
            ]
        );
        assert_eq!(result, typed(9, true));
    }

    #[test]
    fn nothing_is_pressed_once_the_window_changed_or_stop_is_set() {
        assert_eq!(run("abc", 2, usize::MAX).0, typed(2, false));
        assert_eq!(run("abc", 0, usize::MAX).1, []);
        assert_eq!(run("abc", usize::MAX, 1).0, typed(1, false));
        assert_eq!(run("abc", usize::MAX, 0).1, []);
    }

    #[test]
    fn stop_is_asked_before_every_character_and_during_a_pause() {
        let never = Cell::new(false);
        for (pause, at_least) in [(0, 5), (60, 12)] {
            let mut asked = 0;
            let mut stop = || {
                asked += 1;
                false
            };
            let pause = Duration::from_millis(pause);
            drive("abcde", pause, &mut stop, &mut fake(&never)).unwrap();
            assert!(asked >= at_least, "{asked} times");
        }
    }

    #[test]
    fn a_control_character_types_nothing_and_is_not_quoted() {
        let stop = Cell::new(false);
        let mut fake = fake(&stop);
        let error = drive(
            "secret\u{1b}",
            Duration::ZERO,
            &mut || stop.get(),
            &mut fake,
        )
        .unwrap_err();
        assert!(!error.to_string().contains("secret"), "{error}");
        assert!(fake.pressed.is_empty());
    }
}

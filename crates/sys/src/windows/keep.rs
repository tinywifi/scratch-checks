use std::cell::Cell;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use hoardling_core::{Format, Source, Wanted};
use windows::Win32::System::DataExchange::{CountClipboardFormats, IsClipboardFormatAvailable};
use windows::Win32::System::Threading::GetCurrentProcessId;

use super::clipboard::{
    Ids, Items, MAX_FORMATS, NEWER_COPIES, bytes_of, deliver, find, ids, is_private, items_for,
    list_formats, look_at_copy, put, with_copy,
};
use super::owner::{is_same_copy, sequence};
use super::paste::{self, Target};
use crate::clipboard::{NoData, NotSaved};
use crate::keep::{Content, MAX_BYTES, Step, Taken, numbered};
use crate::keystroke::{Copied, Keystroke};
use crate::{Error, Fields};

/// Every format of the clipboard and its bytes, without our own mark and with the one
/// against the clipboard history.
pub struct Kept(Arc<Items>);

// What somebody copied stays out of logs.
impl fmt::Debug for Kept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Kept({} formats)", self.0.len())
    }
}

/// `None` if another program has marked it private, or if not all of it can be put
/// back: files that only the program that copied them can write, a format that
/// cannot be read or that is of use only to that program, or more than 128 MiB. If
/// there is a list of real files as well, that is kept without the others.
///
/// `Error::Busy` means that it may work in a moment. What another program has only
/// promised is asked for, so that its number stays as it is afterwards.
pub fn keep() -> Result<Option<Kept>, Error> {
    let ids = ids()?;
    for _ in 0..NEWER_COPIES {
        let number = sequence();
        // SAFETY: plain query.
        let is_own = unsafe { IsClipboardFormatAvailable(ids.own) }.is_ok();
        if !is_own {
            match is_private(ids, number)? {
                Some(true) => return Ok(None),
                Some(false) => {}
                None => continue,
            }
        }
        let copy = move |cancelled: &AtomicBool| read_all(ids, cancelled);
        if let Some(items) = with_copy(number, copy, || None)? {
            return Ok(items.map(|items| Kept(Arc::new(items))));
        }
    }
    Err(Error::Busy)
}

fn read_all(ids: &Ids, cancelled: &AtomicBool) -> Option<Items> {
    let mut available = list_formats();
    if available.len() >= MAX_FORMATS {
        return None;
    }
    available.retain(|format| format.id != ids.own);
    let formats: Vec<(u32, &str)> = available.iter().map(|f| (f.id, &*f.name)).collect();
    // Before anything is asked for, since a refusal should cost nobody any work.
    let steps = numbered::plan(&formats)?;
    let mut left = MAX_BYTES;
    let mut items = Items::new();
    for ((id, name), step) in formats.into_iter().zip(steps) {
        if cancelled.load(Ordering::SeqCst) {
            return None;
        }
        if step == Step::LeaveOut {
            if !is_file_content(name) {
                deliver(id);
            }
            continue;
        }
        match bytes_of(id, left) {
            Ok(data) => {
                left -= data.len();
                items.push((id, data));
            }
            Err(NoData::Missing | NoData::TooLarge(_)) if step == Step::KeepIfPossible => {}
            Err(_) => return None,
        }
    }
    if !items.is_empty() {
        // For `put_back`, which says why.
        items.retain(|(id, _)| *id != ids.history);
        items.push((ids.history, vec![0; 4]));
    }
    Some(items)
}

/// That can be a whole file, which its program has yet to fetch.
fn is_file_content(name: &str) -> bool {
    name.eq_ignore_ascii_case("FileContents")
}

/// Gives the number that this leaves behind. `Error::Busy` means that nothing was
/// touched, also because somebody has just copied something else. After any other
/// error the clipboard can be empty, but if a program was slow to give it up, the
/// content still comes once it does. It is lost without a word if Windows has no
/// memory for it then, or if Hoardling has ended.
///
/// Our mark is added, and the one that keeps it out of the clipboard history of
/// Windows. For Windows this is a new copy, which would be listed again, also if the
/// person has deleted it there. Other private marks are there again if they were
/// there before, which is only possible for what we wrote ourselves.
pub fn put_back(kept: &Kept) -> Result<i64, Error> {
    put(Arc::clone(&kept.0), Some(sequence()))
}

/// Like `put_back`, for a clip. Without any formats it empties the clipboard.
pub fn write(formats: &[Format]) -> Result<i64, Error> {
    put(Arc::new(items_for(formats)?), None)
}

/// `write` for a clip that is not to stay anywhere, such as one that is wiped after
/// it was pasted: with the marks that keep it out of the clipboard history of
/// Windows, out of its cloud, and away from other programs that keep copies. These
/// programs can still read it, and what the clipboard held before stays where it is.
pub fn write_private(formats: &[Format]) -> Result<i64, Error> {
    let ids = ids()?;
    let mut items = items_for(formats)?;
    if !items.is_empty() {
        // Microsoft: the first keeps it out of both, and the other two, which have to
        // be a 0 of 32 bits, keep it out of one each.
        let marks = [
            (ids.exclude, vec![1]),
            (ids.history, vec![0; 4]),
            (ids.cloud, vec![0; 4]),
        ];
        items.retain(|(id, _)| marks.iter().all(|(mark, _)| mark != id));
        items.extend(marks);
    }
    put(Arc::new(items), None)
}

/// Whether the clipboard still holds the copy it held at that number. Yes for 0,
/// which is the number while the system does not let us ask.
///
/// Data that a program has only promised raises the number when somebody asks for it.
/// `keep` and `take` ask for all of it, so afterwards nothing is left to raise it. The
/// exceptions are the content of files that are only promised, and for `take` a copy
/// that is marked private.
pub fn same(number: i64) -> bool {
    number == 0 || sequence() == 0 || u32::try_from(number).is_ok_and(is_same_copy)
}

/// What a program has just copied, for a buffer. `want` and `with` are those of
/// `Clipboard::read`. `Error::Busy` means that the clipboard is in use or
/// has changed meanwhile, and an error of another kind that it cannot be read.
pub fn take(want: &dyn Fn(&Source) -> Wanted, with: Fields) -> Result<Taken, Error> {
    let number = sequence();
    let program = look_at_copy(false).source(false).program;
    // Stays empty for a copy that is marked private.
    let is_wanted = Cell::new(None);
    let ask = |source: &Source| {
        if source.private {
            return want(source);
        }
        let wanted = want(source);
        is_wanted.set(Some(!matches!(wanted, Wanted::Nothing { .. })));
        wanted
    };
    let content = match find(&ask, with) {
        Ok(Some(copied)) => Content::Copied(Box::new(copied)),
        Ok(None) if is_wanted.get() == Some(true) => Content::Nothing,
        // SAFETY: plain query.
        Ok(None) if unsafe { CountClipboardFormats() } == 0 => Content::Nothing,
        Ok(None) => Content::Private,
        Err(NotSaved::TooLarge(_)) => Content::TooLarge,
        Err(NotSaved::Other(error)) => return Err(error),
    };
    if is_wanted.get().is_some() {
        let rest = |cancelled: &AtomicBool| {
            let mut formats = list_formats();
            formats.retain(|format| !is_file_content(&format.name));
            formats
                .iter()
                .take_while(|_| !cancelled.load(Ordering::SeqCst))
                .for_each(|format| deliver(format.id));
        };
        // What was wanted is there already, so this may fail.
        let _ = with_copy(number, rest, || Some(()));
    }
    if !same(number.into()) {
        return Err(Error::Busy);
    }
    Ok(Taken { content, program })
}

/// Asks the program in this window to copy, and waits up to a second for something
/// new that can be read. It never brings a window forward. `Err` means that some of
/// the keys may have been sent: as long as none was, the answer is `NotSent`.
pub fn copy_from(target: &Target, keystrokes: &[Keystroke]) -> Result<Copied, Error> {
    // SAFETY: plain query.
    paste::copy_if_in_front(target, unsafe { GetCurrentProcessId() }, keystrokes)
}

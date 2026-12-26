use std::cell::{Cell, RefCell};
use std::fmt;

use hoardling_core::{Format, Source, Wanted};
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardType};
use objc2_foundation::{NSArray, NSString};

use super::clipboard::{
    self, Access, CONCEALED_TYPE, OWN_TYPE, PRIVATE_TYPES, TRANSIENT_TYPE, Verdict,
    access_behavior, access_denied, is_private_by_now, items_for, items_of, judge, nothing_read,
    put, set_data,
};
use super::origin;
use super::paste::{self, Target};
use crate::clipboard::{NotSaved, Reads};
use crate::keep::{Content, MAX_BYTES, Step, Taken, named};
use crate::keystroke::{Copied, Keystroke};
use crate::{Error, Fields};

type Item = Vec<(String, Vec<u8>)>;

/// Every item of the clipboard with all its types and their bytes, but for our mark.
pub struct Kept(Vec<Item>);

// What somebody copied stays out of logs.
impl fmt::Debug for Kept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Kept({} items)", self.0.len())
    }
}

/// `None` if another app has marked it private, or if not all of it can be put back:
/// files that only the app that copied them can write, a type that cannot be read or
/// that the system does not take from us, or more than 128 MiB.
///
/// `Error::Busy` means that it may work in a moment. Like `Clipboard::read`
/// it can wait for an app that has only promised its data, and for the user to answer
/// the system's question about pasting.
pub fn keep() -> Result<Option<Kept>, Error> {
    autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        let access = access_behavior(&pb);
        if access == Access::AlwaysDeny {
            return Err(access_denied());
        }
        let number = pb.changeCount();
        let mut reads = Reads::default();
        let kept = read_all(&pb, &items_of(&pb, number), &mut reads);
        let kept = kept.filter(|_| !is_private_by_now(&pb));
        let changed = pb.changeCount() != number;
        match judge(access, reads.tried, reads.got, changed) {
            Verdict::Denied => Err(nothing_read(&reads)),
            Verdict::Changed => Err(Error::Busy),
            Verdict::Fine => Ok(kept.map(Kept)),
        }
    })
}

fn read_all(
    pb: &NSPasteboard,
    items: &[Retained<NSPasteboardItem>],
    reads: &mut Reads,
) -> Option<Vec<Item>> {
    let names = |types: &NSArray<NSPasteboardType>| -> Vec<String> {
        types.iter().map(|ty| ty.to_string()).collect()
    };
    let types: Vec<Vec<String>> = items.iter().map(|item| names(&item.types())).collect();
    // The clipboard as a whole also has the old names, which its items do not tell.
    let on_top = pb.types().map(|types| names(&types)).unwrap_or_default();
    if items.is_empty() && !on_top.is_empty() {
        return None;
    }
    let has =
        |is: &dyn Fn(&str) -> bool| on_top.iter().chain(types.iter().flatten()).any(|ty| is(ty));
    let is_marked = has(&|ty| PRIVATE_TYPES.contains(&ty));
    if is_marked && !has(&|ty| ty == OWN_TYPE) || has(&named::is_promised_file) {
        return None;
    }
    // All of them before any data is asked for, since a refusal should cost nobody
    // any work.
    let plans = types.iter().map(|types| named::plan(types));
    let plans = plans.collect::<Option<Vec<_>>>()?;
    let trial = NSPasteboardItem::new();
    let mut left = MAX_BYTES;
    let mut kept = Vec::new();
    for (item, plan) in items.iter().zip(plans) {
        let mut parts = Item::new();
        for (ty, step) in plan.into_iter().filter(|(ty, _)| *ty != OWN_TYPE) {
            let accepted = set_data(&trial, b"", ty);
            match accepted.then(|| bytes_of(item, ty, left, reads)).flatten() {
                Some(data) => {
                    left -= data.len();
                    parts.push((ty.to_string(), data));
                }
                None if step == Step::KeepIfPossible => {}
                None => return None,
            }
        }
        if !parts.is_empty() {
            kept.push(parts);
        }
    }
    Some(kept)
}

fn bytes_of(item: &NSPasteboardItem, ty: &str, limit: usize, reads: &mut Reads) -> Option<Vec<u8>> {
    let data = reads.ask(|| item.dataForType(&NSString::from_str(ty)))?;
    (data.length() <= limit).then(|| data.to_vec())
}

/// Gives the number that this leaves behind. `Error::Busy` means that another app has
/// copied something in the middle of it, and after any other error the clipboard is
/// empty.
///
/// Our mark is added. Private marks are there again if they were there before, which
/// is only possible for what we wrote ourselves.
///
/// It always stays on this Mac, so it can no longer be pasted on the user's other
/// devices. An app can ask for that when it copies, and nothing tells us that it did.
/// Without it we would give away what that app has kept here.
pub fn put_back(kept: &Kept) -> Result<i64, Error> {
    autoreleasepool(|_| {
        let item = |parts: &Item| {
            let item = NSPasteboardItem::new();
            for (ty, data) in parts {
                // `keep` has made sure that the system takes it.
                set_data(&item, data, ty);
            }
            item
        };
        put(kept.0.iter().map(item).collect(), true)
    })
}

/// Like `put_back`, for a clip. Without any formats it empties the clipboard.
pub fn write(formats: &[Format]) -> Result<i64, Error> {
    autoreleasepool(|_| put(items_for(formats)?, false))
}

/// `write` for a clip that is not to stay anywhere, such as one that is wiped after
/// it was pasted: it stays on this Mac, so it does not reach the user's other devices
/// through the Universal Clipboard, and it has the marks by which other programs that
/// keep copies know a password and what they are not to record. Every app here can
/// still read it, and it is up to these programs to respect the marks.
pub fn write_private(formats: &[Format]) -> Result<i64, Error> {
    autoreleasepool(|_| {
        let items = items_for(formats)?;
        if let Some(first) = items.first() {
            for mark in [CONCEALED_TYPE, TRANSIENT_TYPE] {
                set_data(first, b"1", mark);
            }
        }
        put(items, true)
    })
}

/// Whether the clipboard still holds the copy it held at that number. Yes for 0,
/// which on Windows is the number while the system does not let us ask.
pub fn same(number: i64) -> bool {
    number == 0 || clipboard::change_number() == number
}

/// What an app has just copied, for a buffer. `want` and `with` are those of
/// `Clipboard::read`, but the listener need not have seen the copy yet.
/// `Error::Busy` means that the clipboard has changed meanwhile, and an error of
/// another kind that it cannot be read. It gives up after the same time as `Clipboard::read`.
pub fn take(want: &dyn Fn(&Source) -> Wanted, with: Fields) -> Result<Taken, Error> {
    let number = clipboard::change_count();
    let first = RefCell::new(None);
    let is_wanted = Cell::new(false);
    let ask = |source: &Source| {
        if source.private {
            return want(source);
        }
        first.borrow_mut().get_or_insert_with(|| source.clone());
        let wanted = want(source);
        is_wanted.set(!matches!(wanted, Wanted::Nothing { .. }));
        wanted
    };
    let content = match clipboard::read_in_time(&ask, with, true) {
        Ok(Some(copied)) => Content::Copied(Box::new(copied)),
        Ok(None) if is_wanted.get() || clipboard::is_empty() => Content::Nothing,
        Ok(None) => Content::Private,
        Err(NotSaved::TooLarge(_)) => Content::TooLarge,
        Err(NotSaved::Other(error)) => return Err(error),
    };
    let program = match first.into_inner() {
        Some(source) => source.path,
        // A private copy, or none.
        None if clipboard::is_remote() => None,
        None => autoreleasepool(|_| {
            let sources = origin::sources_now(number, None, false);
            sources.into_iter().next()?.path
        }),
    };
    if clipboard::change_count() != number {
        return Err(Error::Busy);
    }
    Ok(Taken { content, program })
}

/// Asks this app to copy, and waits up to a second for something new that can be
/// read. It never brings an app forward. `Err` means that some of the keys may have
/// been sent: as long as none was, the answer is `NotSent`.
pub fn copy_from(target: &Target, keystrokes: &[Keystroke]) -> Result<Copied, Error> {
    Ok(paste::copy_if_in_front(target, keystrokes))
}

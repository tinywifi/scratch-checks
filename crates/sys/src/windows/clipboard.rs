use std::mem;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use hoardling_core::windows_formats::{MAX_DIB_BYTES, NoPng};
use hoardling_core::{Format, Seen, Source, Wanted, is_blank_text};
use windows::Win32::Foundation::{
    ERROR_SUCCESS, ERROR_TIMEOUT, GetLastError, GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND,
    LPARAM, LRESULT, SetLastError, WPARAM,
};
use windows::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats,
    GetClipboardData, GetClipboardFormatNameW, GetClipboardOwner, IsClipboardFormatAvailable,
    RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalFlags, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetPropW, GetWindowLongPtrW,
    HWND_MESSAGE, IsHungAppWindow, RegisterClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    SetWindowLongPtrW, WM_CLIPBOARDUPDATE, WM_NULL, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use super::origin::{Look, look};
use super::owner::{OpenedClipboard, is_same_copy, sequence};
use super::wake::Callback;
use crate::clipboard::{
    NoData, NotSaved, Raised, Taken, assemble, tell_private, too_much_text, wait,
};
use crate::origin::{address_in_html, page_address};
use crate::{Copied, Error, Fields, TooLarge};

const CF_DIB: u32 = 8;
pub(super) const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const REGISTERED: std::ops::RangeInclusive<u32> = 0xC000..=0xFFFF;

const MAX_ADDRESS_BYTES: usize = 64 << 10;
// Covers the open retries plus a slow owner rendering or releasing its data.
const DEADLINE: Duration = Duration::from_secs(3);
const RETRY_AFTER: Duration = Duration::from_secs(1);
/// How long a large text can take from the owner to us once it has been delivered.
const ARRIVAL_WAIT: Duration = Duration::from_millis(300);
/// When to stop asking for more of a copy whose main part is there. Nobody else can
/// use the clipboard until we are done.
const ENOUGH_AFTER: Duration = Duration::from_secs(1);
// How long to wait for an owner to answer, at first and at most.
const ANSWER_WAIT: Duration = Duration::from_millis(50);
const LONGEST_ANSWER_WAIT: Duration = Duration::from_millis(400);
/// How often a copy that is replaced by a newer one while we get to it is let go.
pub(super) const NEWER_COPIES: u32 = 5;
/// A well-behaved clipboard has a few dozen formats at most.
pub(super) const MAX_FORMATS: usize = 1024;

// Process-specific or OLE-only formats that mean nothing once stored. An embedded
// object can be the whole document, for a few words out of it. They are not written
// from a clip either: it can come from an imported file or another computer, and
// "Preferred DropEffect" makes a paste move the files instead of copying them. The
// last three name files, which are only checked in a file list.
const SKIPPED_NAMES: &[&str] = &[
    "DataObject",
    "Ole Private Data",
    "OwnerLink",
    "ObjectLink",
    "Link Source",
    "Link Source Descriptor",
    "Custom Link Source",
    "Embed Source",
    "Embedded Object",
    "Object Descriptor",
    "Native",
    "FileContents",
    "FileGroupDescriptor",
    "FileGroupDescriptorW",
    "Preferred DropEffect",
    "Performed DropEffect",
    "Paste Succeeded",
    "Logical Performed DropEffect",
    "DragContext",
    "DragImageBits",
    "Shell IDList Array",
    "FileName",
    "FileNameW",
];

// The same picture once more, for programs that know no PNG.
const PICTURE_NAMES: &[&str] = &["JFIF", "GIF", "System.Drawing.Bitmap"];

pub(super) struct Ids {
    html: u32,
    rtf: u32,
    png: u32,
    png_mime: u32,
    /// Where Chromium puts the address of the page as it is, with any password in it.
    page_address: u32,
    pub(super) own: u32,
    pub(super) exclude: u32,
    viewer_ignore: u32,
    pub(super) history: u32,
    pub(super) cloud: u32,
    /// `SKIPPED_NAMES` and the marks, but for `cloud`. A clip neither gets nor brings
    /// these.
    never: Vec<u32>,
}

pub(super) fn ids() -> Result<&'static Ids, Error> {
    static IDS: OnceLock<Ids> = OnceLock::new();
    if let Some(ids) = IDS.get() {
        return Ok(ids);
    }
    let mut ids = Ids {
        html: register("HTML Format"),
        rtf: register("Rich Text Format"),
        png: register("PNG"),
        png_mime: register("image/png"),
        page_address: register("Chromium internal source URL"),
        own: register("Hoardling Own"),
        exclude: register("ExcludeClipboardContentFromMonitorProcessing"),
        viewer_ignore: register("Clipboard Viewer Ignore"),
        history: register("CanIncludeInClipboardHistory"),
        cloud: register("CanUploadToCloudClipboard"),
        never: SKIPPED_NAMES.iter().map(|name| register(name)).collect(),
    };
    ids.never.extend([
        ids.page_address,
        ids.own,
        ids.exclude,
        ids.viewer_ignore,
        ids.history,
    ]);
    // Without the marker ids we could not honour private copies, so give up.
    let others = [ids.html, ids.rtf, ids.png, ids.png_mime, ids.cloud];
    if others.contains(&0) || ids.never.contains(&0) {
        return Err(Error::Os("cannot register clipboard formats".into()));
    }
    Ok(IDS.get_or_init(|| ids))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn register(name: &str) -> u32 {
    let name = wide(name);
    // SAFETY: the name ends with a zero and outlives the call.
    unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) }
}

fn os_error(what: &str, err: windows::core::Error) -> Error {
    Error::Os(format!("{what}: {err}"))
}

/// What the listener saw at the last change, for a read that gets to it later.
static LAST: Mutex<Option<Look>> = Mutex::new(None);
/// Whether the last read wanted a title. Then the listener takes the next one at
/// the moment of the copy, and otherwise it leaves titles alone. Before the first
/// read nobody knows, and asking later could give the title of another page.
static TITLES: AtomicBool = AtomicBool::new(true);
/// The change number after our own last write, or 0 if that did not work out.
static OWN: AtomicU32 = AtomicU32::new(0);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn remember_source() {
    look_at_number();
    let look = look(TITLES.load(Ordering::Relaxed));
    *lock(&LAST) = Some(look);
}

/// Without a look at the copy that is there now, its event is still on the way, or
/// another program had data delivered and that raised the number. Looking now is
/// as early as it gets in both cases.
pub(super) fn look_at_copy(title: bool) -> Look {
    let last = lock(&LAST).clone();
    let same = last.filter(|look| is_same_copy(look.sequence));
    same.unwrap_or_else(|| look(title))
}

/// Whether the copy is only promised so far, or has no text, picture or file yet. Some programs put
/// the formats there one after the other, and what has only HTML then would be a clip of its own.
///
/// OLE keeps the promised data in a property of the owner's window, which Microsoft does not
/// document. Without it `read` still waits until the owner answers.
pub fn may_be_unfinished() -> bool {
    // SAFETY: plain query.
    let owner = unsafe { GetClipboardOwner() };
    // SAFETY: plain query.
    let has = |id: &u32| unsafe { IsClipboardFormatAvailable(*id) }.is_ok();
    owner.is_ok_and(has_promised) || ![CF_UNICODETEXT, CF_DIB, CF_HDROP].iter().any(has)
}

/// Whether the owner of the clipboard has still to deliver with OLE what is there.
fn has_promised(owner: HWND) -> bool {
    // SAFETY: plain query, and a stale window is allowed.
    !unsafe { GetPropW(owner, w!("ClipboardDataObjectInterface")) }.is_invalid()
}

/// What was known when somebody last looked at the number. The windows of owners only count as
/// numbers here, since they pass between threads.
#[derive(Clone, Copy, Default)]
struct Known {
    number: u32,
    owner: Option<usize>,
    /// The number and the owner of the last copy that was only promised.
    promise: Option<(u32, usize)>,
    /// The number of that promise, if nothing but its delivery has happened since.
    delivered: Option<u32>,
    /// The first number that is known to be about what is there now.
    since: u32,
}

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

/// The numbers are measured on Windows builds 20348 and 26100, see
/// `a_delivery_can_be_told_from_a_new_copy`: a delivery raises it by 2, the end of a program that
/// has not delivered by 1, a delivery with nothing left to deliver by 1, and a new copy with OLE by
/// 4 or more.
fn look_at_number() -> Option<Known> {
    let mut known = lock(&KNOWN);
    let now = sequence();
    // SAFETY: plain query.
    let owner = unsafe { GetClipboardOwner() }.ok();
    let is_promised = owner.is_some_and(has_promised);
    // SAFETY: plain query.
    let has = |id: u32| unsafe { IsClipboardFormatAvailable(id) }.is_ok();
    let is_from_ole = has(register("DataObject"));
    let marks = ids().map(|ids| [ids.exclude, ids.viewer_ignore, ids.history]);
    let may_be_marked = marks.map_or(true, |marks| marks.into_iter().any(has));
    // SAFETY: plain query.
    let is_empty = unsafe { CountClipboardFormats() } == 0;
    if now != sequence() {
        // This was about two copies, and the event of the second is on its way.
        return None;
    }
    let owner = owner.map(|owner| owner.0 as usize);
    let last = known.unwrap_or_default();
    let promise = owner.filter(|_| is_promised).map(|owner| (now, owner));
    let delivered = last.promise.filter(|(before, by)| {
        let is_same = match now.wrapping_sub(*before) {
            1 => owner.is_none(),
            2 => owner.is_none_or(|owner| owner == *by),
            _ => false,
        };
        promise.is_none() && is_same && is_from_ole
    });
    let delivered = delivered.map(|(before, _)| before);
    let is_same = match now.wrapping_sub(last.number) {
        0 => true,
        // Emptying and filling it raises the number by 2 at least. A mark that a program adds to
        // its copy has to be heard.
        1 => (owner.is_none() || owner == last.owner) && !may_be_marked && !is_empty,
        // Two deliveries before anybody could look. A new copy with OLE makes 4 at least.
        3 => {
            let was_promised = last
                .promise
                .is_some_and(|(before, _)| before == last.number);
            let is_delivered = was_promised && promise.is_none() && is_from_ole;
            is_delivered && (owner.is_none() || owner == last.owner) && !may_be_marked
        }
        _ => delivered == Some(last.number),
    };
    *known = Some(Known {
        number: now,
        owner,
        promise: promise.or(last.promise),
        delivered,
        since: if is_same { last.since } else { now },
    });
    *known
}

/// The number of a copy before and after its program has delivered what it had only promised with
/// OLE, or has ended without that. Programs deliver when they end, and to the system it is a change
/// like any other.
///
/// Whoever wants to know this later has to look while the copy is still promised. The listener does,
/// and so does `change_number`.
pub fn delivered() -> Option<(i64, i64)> {
    let known = look_at_number()?;
    Some((known.delivered?.into(), known.number.into()))
}

/// The first number that is known to be about what is there now. Unlike `delivered` this can miss
/// that a program has overwritten a format of its copy in place.
pub fn same_since() -> i64 {
    look_at_number()
        .map_or_else(sequence, |known| known.since)
        .into()
}

/// Meant for the worker thread: blocks for up to a few seconds (more if it
/// has to wait out a stuck owner and retry) when another program holds the
/// clipboard or renders slowly.
///
/// `want` is asked before any data is. It does not know the address of a page yet,
/// and it can be asked again. Of a copy that is marked private it only hears, unless `with` asks
/// for that, too.
pub fn read(want: &dyn Fn(&Source) -> Wanted, with: Fields) -> Result<Option<Copied>, Error> {
    find(want, with).map_err(Error::from)
}

/// `read`, for a caller that has to know whether the size was the reason.
pub(super) fn find(
    want: &dyn Fn(&Source) -> Wanted,
    with: Fields,
) -> Result<Option<Copied>, NotSaved> {
    TITLES.store(with.title, Ordering::Relaxed);
    let ids = ids()?;
    for _ in 0..NEWER_COPIES {
        let look = look_at_copy(with.title);
        let sequence = look.sequence;
        let Some(private) = is_private(ids, sequence)? else {
            continue;
        };
        // SAFETY: plain query.
        let is_ours = unsafe { IsClipboardFormatAvailable(ids.own) }.is_ok();
        if is_ours || private && !with.private {
            // A newer copy has an event of its own, and perhaps another program.
            if !is_ours && is_same_copy(sequence) {
                tell_private(want, look.source(false));
            }
            return Ok(None);
        }
        // SAFETY: plain query.
        if unsafe { CountClipboardFormats() } == 0 {
            return Ok(None);
        }
        let mut source = look.source(with.title);
        let wanted = want(&source);
        if matches!(wanted, Wanted::Nothing { .. }) {
            return Ok(None);
        }
        let arrived = Arc::new(Mutex::new(Arrived::default()));
        let (arriving, wants) = (Arc::clone(&arrived), wanted.clone());
        let taking = move |cancelled: &AtomicBool| {
            take(ids, &wants, with, &arriving, cancelled);
        };
        let enough = || lock(&arrived).is_enough(&wanted).then_some(());
        if with_copy(sequence, taking, enough)?.is_none() {
            continue;
        }
        let arrived = mem::take(&mut *lock(&arrived));
        source.page_address = arrived.address;
        let mut too_large = arrived.too_large;
        let mut formats = Vec::new();
        let mut left = with.max_bytes;
        for raw in arrived.formats {
            let too_large_for = |bytes| TooLarge {
                format: raw.name.clone(),
                bytes,
            };
            if !is_bitmap(raw.id) {
                let size = raw.data.len();
                // What was read after a bitmap can be too much together with its PNG.
                if size > left {
                    too_large.push(too_large_for(Some(size)));
                    continue;
                }
                left -= size;
                formats.extend(convert_one(raw, ids));
                continue;
            }
            let png = match convert::dib_to_png(&raw.data, left) {
                Err(NoPng::Broken) if raw.id == CF_DIBV5 => older_bitmap(sequence, left),
                made => made,
            };
            match png {
                Ok(data) => {
                    left -= data.len();
                    formats.push(Format {
                        name: raw.name,
                        data,
                    });
                }
                Err(NoPng::TooLarge(bytes)) => {
                    let bytes = bytes.and_then(|bytes| usize::try_from(bytes).ok());
                    too_large.push(too_large_for(bytes));
                }
                Err(NoPng::Broken) => {}
            }
        }
        let taken = Taken {
            formats,
            reads: arrived.reads,
            wants: vec![wanted],
            too_large,
            number: sequence.into(),
        };
        return assemble(taken, with, source, Vec::new());
    }
    Ok(None)
}

/// See `Clipboard::text`.
pub fn text(most: usize) -> Result<Option<String>, Error> {
    // Two bytes for every letter, and most letters are one byte for us.
    let limit = most.saturating_mul(2);
    for _ in 0..NEWER_COPIES {
        let sequence = sequence();
        // SAFETY: plain query.
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
            return Ok(None);
        }
        let read = move |_: &AtomicBool| bytes_of(CF_UNICODETEXT, limit);
        return match with_copy(sequence, read, || None)? {
            None => continue,
            Some(Ok(data)) => match convert::utf16_text(&data) {
                text if text.len() > most => Err(too_much_text()),
                text => Ok(Some(text)),
            },
            Some(Err(NoData::Missing)) => Ok(None),
            Some(Err(NoData::TooLarge(_))) => Err(too_much_text()),
        };
    }
    Ok(None)
}

/// `None` if there is another copy by now. The names of the formats can be asked
/// for without opening the clipboard, so that only one marker has to be read.
pub(super) fn is_private(ids: &'static Ids, sequence: u32) -> Result<Option<bool>, Error> {
    // SAFETY: plain query.
    let has = |id: &u32| unsafe { IsClipboardFormatAvailable(*id) }.is_ok();
    if [ids.own, ids.exclude, ids.viewer_ignore].iter().any(has) {
        return Ok(Some(true));
    }
    if !has(&ids.history) {
        return Ok(Some(false));
    }
    let is_marked = |_: &AtomicBool| {
        // An unreadable marker counts as private.
        let mark = copy_format(ids.history, 64);
        !mark.is_ok_and(|d| d.first_chunk::<4>().is_some_and(|c| *c != [0; 4]))
    };
    with_copy(sequence, is_marked, || None)
}

/// Runs `work` with the clipboard open. `None` if there is another copy by now.
/// `enough` is asked when the time is up, and can still give a result then.
pub(super) fn with_copy<T: Send + 'static>(
    sequence: u32,
    work: impl Fn(&AtomicBool) -> T + Clone + Send + 'static,
    enough: impl Fn() -> Option<T>,
) -> Result<Option<T>, Error> {
    let attempt = || {
        if !owner_answers(sequence) {
            return Err(Stuck);
        }
        // Opening it for a copy that is gone could only make the next one fail.
        if !is_same_copy(sequence) {
            return Ok(Ok(None));
        }
        let work = work.clone();
        run_with_deadline("clipboard-read", move |cancelled| {
            let _open = OpenedClipboard::acquire()?;
            Ok(is_same_copy(sequence).then(|| work(cancelled)))
        })
    };
    let mut result = attempt();
    let has_failed = |result: &_| matches!(result, Err(Stuck) | Ok(Err(Error::Busy)));
    // No event comes for this copy again, so look once more unless something newer
    // has been copied since.
    if has_failed(&result) && enough().is_none() {
        if !wait(RETRY_AFTER, || is_same_copy(sequence)) {
            return Ok(None);
        }
        result = attempt();
    }
    // The data of the first try can have arrived after we gave it up. The owner
    // answers again as soon as it has delivered, and then it is still on its way.
    if has_failed(&result) {
        wait(ARRIVAL_WAIT, || {
            is_same_copy(sequence) && enough().is_none()
        });
        if let Some(enough) = enough() {
            return Ok(Some(enough));
        }
        // A late write of ours can have held the clipboard and is done now. The number
        // also rises a moment before we have taken what was delivered.
        if !is_same_copy(sequence) {
            return Ok(None);
        }
    }
    result.unwrap_or_else(|Stuck| {
        Err(Error::Os(
            "the program you copied from did not answer, so the copy was not saved".into(),
        ))
    })
}

/// While we wait for data the clipboard stays open, and nobody can copy anything.
/// An owner that does not even answer this cannot deliver either, so wait for it
/// before opening the clipboard. A newer copy ends the wait.
fn owner_answers(sequence: u32) -> bool {
    let until = Instant::now() + DEADLINE;
    let mut wait = ANSWER_WAIT;
    while is_same_copy(sequence) {
        let started = Instant::now();
        if answers_within(wait) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        // The system does not wait at all for a window that it takes for hung.
        thread::sleep(wait.saturating_sub(started.elapsed()));
        wait = (wait * 2).min(LONGEST_ANSWER_WAIT);
    }
    true
}

fn answers_within(limit: Duration) -> bool {
    // SAFETY: the message does nothing, and a stale window is allowed.
    unsafe {
        let Ok(owner) = GetClipboardOwner() else {
            return true;
        };
        SetLastError(ERROR_SUCCESS);
        let limit = limit.as_millis() as u32;
        let flags = SMTO_ABORTIFHUNG;
        let sent = SendMessageTimeoutW(owner, WM_NULL, WPARAM(0), LPARAM(0), flags, limit, None);
        // Any other error means that there is no such window any more.
        sent.0 != 0 || !matches!(GetLastError(), ERROR_SUCCESS | ERROR_TIMEOUT)
    }
}

// The clipboard owner did not answer in time.
struct Stuck;

fn flatten<T>(attempt: Result<Result<T, Error>, Stuck>) -> Result<T, Error> {
    attempt.unwrap_or(Err(Error::Busy))
}

fn owner_is_hung() -> bool {
    // SAFETY: plain queries, and a stale window is allowed.
    unsafe {
        GetClipboardOwner()
            .ok()
            .is_some_and(|owner| !owner.0.is_null() && IsHungAppWindow(owner).as_bool())
    }
}

// An owner that renders on demand can block GetClipboardData, and one that is
// asked to give up the clipboard can block EmptyClipboard, for as long as it
// likes. So the clipboard work runs on its own thread that we abandon after
// the deadline. Only one such thread exists at a time, and `work` is told when
// it has been abandoned so that it stops touching the clipboard.
fn run_with_deadline<T: Send + 'static>(
    name: &str,
    work: impl FnOnce(&AtomicBool) -> Result<T, Error> + Send + 'static,
) -> Result<Result<T, Error>, Stuck> {
    static RUNNING: AtomicBool = AtomicBool::new(false);

    if owner_is_hung() || RUNNING.swap(true, Ordering::SeqCst) {
        return Err(Stuck);
    }
    let running = Raised::new(&RUNNING);
    let cancelled = Arc::new(AtomicBool::new(false));
    let seen_by_thread = Arc::clone(&cancelled);
    let (tx, rx) = mpsc::channel();
    let spawned = thread::Builder::new().name(name.into()).spawn(move || {
        let result = work(&seen_by_thread);
        // The clipboard is closed by now, so release the slot before replying.
        drop(running);
        let _ = tx.send(result);
    });
    if let Err(err) = spawned {
        return Ok(Err(Error::Os(format!("cannot start {name}: {err}"))));
    }
    match rx.recv_timeout(DEADLINE) {
        Ok(result) => Ok(result),
        Err(RecvTimeoutError::Timeout) => {
            cancelled.store(true, Ordering::SeqCst);
            Err(Stuck)
        }
        Err(RecvTimeoutError::Disconnected) => {
            Ok(Err(Error::Os(format!("{name} stopped unexpectedly"))))
        }
    }
}

pub(super) struct Available {
    pub(super) id: u32,
    /// Empty for the formats of the system, which have none.
    pub(super) name: String,
}

/// One format under our name, and the system's formats that can deliver it, the
/// best first.
struct Offer {
    name: String,
    ids: Vec<u32>,
}

struct RawFormat {
    id: u32,
    name: String,
    data: Vec<u8>,
}

#[derive(Default)]
struct Arrived {
    formats: Vec<RawFormat>,
    /// What was asked for, whether it could be delivered or not.
    reads: Vec<String>,
    too_large: Vec<TooLarge>,
    address: Seen,
}

impl Arrived {
    /// Whether it is worth saving without the rest.
    fn is_enough(&self, wanted: &Wanted) -> bool {
        let is_one = |raw: &RawFormat| ["image/png", "text/uri-list"].contains(&&*raw.name);
        let mut kept = self.formats.iter().filter(|raw| wanted.keeps(&raw.name));
        kept.any(|raw| is_one(raw) || shows_text(raw))
    }
}

fn shows_text(raw: &RawFormat) -> bool {
    // `is_blank_text` looks no further, and to convert 40 MB takes long.
    let start = &raw.data[..raw.data.len().min(1 << 20)];
    raw.id == CF_UNICODETEXT && !is_blank_text(convert::utf16_text(start).as_bytes())
}

/// Puts every format into `arrived` at once, for when the next one takes too long.
fn take(
    ids: &Ids,
    wanted: &Wanted,
    with: Fields,
    arrived: &Mutex<Arrived>,
    cancelled: &AtomicBool,
) {
    let started = Instant::now();
    let offers = offers(&list_formats(), ids);
    let names: Vec<&str> = offers.iter().map(|offer| &*offer.name).collect();
    let reads: Vec<String> = wanted.reads(&names).into_iter().map(String::from).collect();
    let address = match with.address {
        true => address_of_page(ids),
        false => Seen::Missing,
    };
    let is_in_html = with.address && address == Seen::Missing && names.contains(&"text/html");
    *lock(arrived) = Arrived {
        reads: reads.clone(),
        address: if is_in_html {
            Seen::Unreadable
        } else {
            address
        },
        ..Arrived::default()
    };
    let mut left = with.max_bytes;
    for Offer { name, ids: ways } in offers {
        let has_address = is_in_html && name == "text/html";
        // The patterns go by the plain text, which comes first, if it shows anything.
        let is_needed = || wanted.keeps(&name) || !lock(arrived).formats.iter().any(shows_text);
        let is_wanted = reads.contains(&name) && is_needed();
        if !has_address && !is_wanted {
            continue;
        }
        // Without the address every page rule would refuse the copy.
        let is_late = !has_address && started.elapsed() > ENOUGH_AFTER;
        if is_late && lock(arrived).is_enough(wanted) || cancelled.load(Ordering::SeqCst) {
            break;
        }
        let found = first_usable(&ways, left, ids);
        let mut arrived = lock(arrived);
        if has_address && let Ok((_, data)) = &found {
            arrived.address = address_in_html(data);
        }
        match found {
            Ok((id, data)) if is_wanted => {
                // Of a bitmap the PNG counts. That is made later, when nobody waits for
                // the clipboard any more.
                if !is_bitmap(id) {
                    left -= data.len();
                }
                arrived.formats.push(RawFormat { id, name, data });
            }
            Err(NoData::TooLarge(bytes)) if is_wanted => {
                let format = name;
                arrived.too_large.push(TooLarge { format, bytes });
            }
            _ => {}
        }
    }
}

fn is_bitmap(id: u32) -> bool {
    [CF_DIBV5, CF_DIB].contains(&id)
}

fn first_usable(ways: &[u32], left: usize, ids: &Ids) -> Result<(u32, Vec<u8>), NoData> {
    for id in ways {
        let limit = if is_bitmap(*id) && left > 0 {
            MAX_DIB_BYTES
        } else {
            left
        };
        match copy_format(*id, limit) {
            Ok(data) if [ids.png, ids.png_mime].contains(id) && !convert::is_png(&data) => {}
            Ok(data) => return Ok((*id, data)),
            Err(NoData::Missing) => {}
            // The next one is the same picture and no smaller.
            Err(too_large) => return Err(too_large),
        }
    }
    Err(NoData::Missing)
}

/// As the browser tells it, without the page.
fn address_of_page(ids: &Ids) -> Seen {
    // SAFETY: plain query.
    if unsafe { IsClipboardFormatAvailable(ids.page_address) }.is_err() {
        return Seen::Missing;
    }
    copy_format(ids.page_address, MAX_ADDRESS_BYTES).map_or(Seen::Unreadable, |data| {
        page_address(&String::from_utf8_lossy(convert::trim_nul(&data)))
    })
}

/// The picture for programs that know no newer form, for when that one is broken.
fn older_bitmap(sequence: u32, limit: usize) -> Result<Vec<u8>, NoPng> {
    let copy = |_: &AtomicBool| copy_format(CF_DIB, MAX_DIB_BYTES).ok();
    let copied = with_copy(sequence, copy, || None).ok().flatten().flatten();
    convert::dib_to_png(&copied.ok_or(NoPng::Broken)?, limit)
}

/// Needs the clipboard to be open.
pub(super) fn list_formats() -> Vec<Available> {
    let mut out = Vec::new();
    let mut id = 0;
    loop {
        // SAFETY: plain query. It ends the list if the clipboard is not open.
        id = unsafe { EnumClipboardFormats(id) };
        if id == 0 || out.len() >= MAX_FORMATS {
            return out;
        }
        let name = if REGISTERED.contains(&id) {
            format_name(id)
        } else {
            String::new()
        };
        out.push(Available { id, name });
    }
}

fn format_name(id: u32) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: the slice is valid for the call.
    let len = unsafe { GetClipboardFormatNameW(id, &mut buf) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

// What a copy has to offer, without what is of no use later. The byte budget runs
// out on the last ones, so the useful ones go first.
fn offers(available: &[Available], ids: &Ids) -> Vec<Offer> {
    let has = |id: &u32| available.iter().any(|f| f.id == *id);
    let known: [(&str, &[u32]); 5] = [
        ("text/plain", &[CF_UNICODETEXT]),
        ("text/html", &[ids.html]),
        ("text/rtf", &[ids.rtf]),
        ("text/uri-list", &[CF_HDROP]),
        ("image/png", &[ids.png, ids.png_mime, CF_DIBV5, CF_DIB]),
    ];
    let mut offers: Vec<Offer> = known
        .iter()
        .map(|(name, ways)| Offer {
            name: name.to_string(),
            ids: ways.iter().copied().filter(has).collect(),
        })
        .filter(|offer| !offer.ids.is_empty())
        .collect();
    let mut has_picture = offers.iter().any(|offer| offer.name == "image/png");
    for f in available.iter().filter(|f| REGISTERED.contains(&f.id)) {
        let is_known = known.iter().any(|(_, ways)| ways.contains(&f.id));
        let name = f.name.as_str();
        if is_known || name.is_empty() || ids.never.contains(&f.id) {
            continue;
        }
        if is_picture(name) {
            if has_picture {
                continue;
            }
            has_picture = true;
        }
        offers.push(Offer {
            name: format!("win:{name}"),
            ids: vec![f.id],
        });
    }
    offers
}

fn is_picture(name: &str) -> bool {
    // A drawing is more than a picture of it.
    PICTURE_NAMES.contains(&name) || name.starts_with("image/") && name != "image/svg+xml"
}

fn copy_format(id: u32, limit: usize) -> Result<Vec<u8>, NoData> {
    let data = bytes_of(id, limit)?;
    (!data.is_empty()).then_some(data).ok_or(NoData::Missing)
}

/// Needs the clipboard to be open, and a format that the system keeps in memory. A
/// mark can be there without any bytes.
pub(super) fn bytes_of(id: u32, limit: usize) -> Result<Vec<u8>, NoData> {
    if limit == 0 {
        return Err(NoData::TooLarge(None));
    }
    /// What `GlobalFlags` says of a handle that is no memory.
    const INVALID_HANDLE: u32 = 0x8000;
    // SAFETY: the memory belongs to the clipboard, which stays open on this thread
    // until the bytes are copied, so nobody can free it. It is only read while it is
    // locked, and only as much as the system says it has. A handle that is no memory
    // has the size 0 and is not locked.
    unsafe {
        let handle = GetClipboardData(id).map_err(|_| NoData::Missing)?;
        let global = HGLOBAL(handle.0);
        let size = GlobalSize(global);
        if size > limit {
            return Err(NoData::TooLarge(Some(size)));
        }
        if size == 0 {
            let is_memory = GlobalFlags(global) != INVALID_HANDLE;
            return is_memory.then(Vec::new).ok_or(NoData::Missing);
        }
        let ptr = GlobalLock(global);
        if ptr.is_null() {
            return Err(NoData::Missing);
        }
        let mut data = Vec::new();
        let copied = data.try_reserve_exact(size).is_ok();
        if copied {
            data.extend_from_slice(std::slice::from_raw_parts(ptr as *const u8, size));
        }
        let _ = GlobalUnlock(global);
        copied.then_some(data).ok_or(NoData::Missing)
    }
}

/// Has a program that only promised this format hand it over, so that nobody else
/// makes it do so later. Needs the clipboard to be open.
pub(super) fn deliver(id: u32) {
    // SAFETY: the handle stays the clipboard's, and nothing is done with it.
    let _ = unsafe { GetClipboardData(id) };
}

fn convert_one(raw: RawFormat, ids: &Ids) -> Option<Format> {
    let RawFormat { id, name, mut data } = raw;
    let data = if id == CF_UNICODETEXT {
        convert::utf16_text(&data).into_bytes()
    } else if id == CF_HDROP {
        convert::hdrop_to_uris(&data, &ansi_to_string)?.into_bytes()
    } else if id == ids.html {
        convert::html_fragment(&data)?
    } else if id == ids.rtf {
        data.truncate(convert::trim_nul(&data).len());
        data
    } else if id == ids.png || id == ids.png_mime {
        data.truncate(convert::trim_png(&data).len());
        data
    } else {
        // Nothing public says where these end, so the memory counts.
        data
    };
    Some(Format { name, data })
}

fn ansi_to_string(bytes: &[u8]) -> String {
    // SAFETY: the slices are valid for the calls and bring their lengths.
    unsafe {
        let len = MultiByteToWideChar(CP_ACP, Default::default(), bytes, None);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize];
        let written = MultiByteToWideChar(CP_ACP, Default::default(), bytes, Some(&mut buf));
        String::from_utf16_lossy(&buf[..written.max(0) as usize])
    }
}

/// Rises with every change of the clipboard, and is 0 when the system does not let
/// us ask. Data that a program has only promised raises it once more when somebody
/// asks for it, according to Microsoft, but not in our tests on the builds 20348 and
/// 26100. What does raise it there is in `look_at_number`. So the same copy can have several
/// numbers: hand it back to `clear_if_unchanged` instead of comparing it.
///
/// It belongs to whatever is there at this moment. For a copy that was read use
/// `Copied::number`. After a write, take it first, and use it only if
/// `holds_own_copy` still says yes afterwards.
pub fn change_number() -> i64 {
    look_at_number();
    sequence().into()
}

/// Whether the clipboard still holds what we wrote last. In doubt it says no, and
/// an empty clipboard is not ours either.
pub fn holds_own_copy() -> bool {
    let Ok(ids) = ids() else {
        return false;
    };
    // SAFETY: plain query.
    let is_marked = unsafe { IsClipboardFormatAvailable(ids.own) }.is_ok();
    let own = OWN.load(Ordering::SeqCst);
    is_marked && own != 0 && is_same_copy(own)
}

/// Empties the clipboard if it still holds the copy that it held at this number,
/// and says whether it did. Nobody can copy anything between the check and the
/// clearing. Blocks as `write` does.
pub fn clear_if_unchanged(number: i64) -> Result<bool, Error> {
    let known = u32::try_from(number).ok().filter(|number| *number != 0);
    let Some(number) = known.filter(|number| is_same_copy(*number)) else {
        return Ok(false);
    };
    let attempt = run_with_deadline("clipboard-clear", move |cancelled| {
        let _open = OpenedClipboard::acquire()?;
        if cancelled.load(Ordering::SeqCst) {
            return Err(Error::Busy);
        }
        if !is_same_copy(number) {
            return Ok(false);
        }
        empty()?;
        Ok(true)
    });
    flatten(attempt)
}

/// Tells the previous owner that it lost the clipboard and waits for it.
fn empty() -> Result<(), Error> {
    // SAFETY: the caller has opened the clipboard.
    unsafe { EmptyClipboard() }.map_err(|e| os_error("cannot clear the clipboard", e))
}

/// Meant for the worker thread: blocks for up to a few seconds while another
/// program holds the clipboard or is slow to give it up. `Error::Busy` means that
/// nothing was touched. After any other error the clipboard can be empty, and a write
/// that timed out never sets data afterwards.
///
/// Without any formats it empties the clipboard.
pub fn write(formats: &[Format]) -> Result<(), Error> {
    put(Arc::new(items_for(formats)?), None).map(drop)
}

/// The formats of the system and their bytes.
pub(super) type Items = Vec<(u32, Vec<u8>)>;

pub(super) fn items_for(formats: &[Format]) -> Result<Items, Error> {
    let ids = ids()?;
    let mut items = Items::new();
    for format in formats {
        prepare(format, ids, &mut items);
    }
    if items.is_empty() && !formats.is_empty() {
        return Err(Error::Os("nothing to put on the clipboard".into()));
    }
    Ok(items)
}

/// Replaces what is on the clipboard, adds our mark, and gives the number that this
/// left behind. Blocks and fails as `write` does.
///
/// `over` is for content that nobody else has: the number of the copy that it may
/// replace. Nothing newer is touched, and once that copy is gone the content is set
/// even if it is late by then. The clipboard is ours all that time, so there is no
/// newer copy to lose.
pub(super) fn put(items: Arc<Items>, over: Option<u32>) -> Result<i64, Error> {
    let ids = ids()?;
    // Set by whoever comes first: the write that is about to empty the clipboard, or
    // we when we give up on it.
    let turn = Arc::new(OnceLock::new());
    let its_turn = Arc::clone(&turn);
    let attempt = run_with_deadline("clipboard-write", move |cancelled| {
        // Somebody may have copied while we waited for the clipboard.
        let may_start = || over.is_none_or(is_same_copy) && its_turn.set(()).is_ok();
        let is_cancelled = || over.is_none() && cancelled.load(Ordering::SeqCst);
        let number = put_items(ids, &items, may_start, is_cancelled)?;
        // Closing the clipboard may count as a change too. If somebody has copied
        // since, this is no longer our number.
        let now = sequence();
        // SAFETY: plain queries.
        let is_ours = unsafe {
            match items.is_empty() {
                true => CountClipboardFormats() == 0,
                false => IsClipboardFormatAvailable(ids.own).is_ok(),
            }
        };
        if is_ours && !items.is_empty() {
            OWN.store(now, Ordering::SeqCst);
        }
        Ok(if is_ours { now } else { number }.into())
    });
    attempt.unwrap_or_else(|Stuck| match turn.set(()) {
        Ok(()) => Err(Error::Busy),
        Err(()) => Err(too_late()),
    })
}

fn too_late() -> Error {
    Error::Os("the clipboard was emptied, but could not be filled in time".into())
}

fn put_items(
    ids: &Ids,
    items: &Items,
    may_start: impl FnOnce() -> bool,
    is_cancelled: impl Fn() -> bool,
) -> Result<u32, Error> {
    let _open = OpenedClipboard::acquire()?;
    if !may_start() {
        return Err(Error::Busy);
    }
    OWN.store(0, Ordering::SeqCst);
    empty()?;
    if items.is_empty() {
        return Ok(sequence());
    }
    let filled = items.iter().try_for_each(|(id, data)| {
        if is_cancelled() {
            return Err(too_late());
        }
        set_data(*id, data)
    });
    let filled = filled.and_then(|()| set_data(ids.own, &[1]));
    if filled.is_err() {
        // Half of it, and without its marks, would pass for an ordinary copy.
        let _ = empty();
    }
    filled.map(|()| sequence())
}

fn prepare(format: &Format, ids: &Ids, items: &mut Items) {
    match format.name.as_str() {
        "text/plain" => {
            let text = String::from_utf8_lossy(&format.data);
            let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
            for unit in text.encode_utf16().chain(Some(0)) {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            items.push((CF_UNICODETEXT, bytes));
        }
        "text/html" => items.push((ids.html, convert::html_wrap(&format.data))),
        "text/rtf" => {
            let mut bytes = format.data.clone();
            bytes.push(0);
            items.push((ids.rtf, bytes));
        }
        "text/uri-list" => {
            let list = String::from_utf8_lossy(&format.data);
            if let Some(drop) = convert::uris_to_hdrop(&list) {
                items.push((CF_HDROP, drop));
            }
        }
        "image/png" => {
            items.push((ids.png, format.data.clone()));
            if let Some(dib) = convert::png_to_dibv5(&format.data) {
                items.push((CF_DIBV5, dib));
            }
        }
        name => {
            // The system may take "#15" for the number of one of its own formats.
            let is_name = |name: &&str| !name.is_empty() && !name.starts_with('#');
            if let Some(native) = name.strip_prefix("win:").filter(is_name) {
                // The number counts, since the system does not mind the case of a name.
                let id = register(native);
                // Only a 0 keeps it out of the cloud, and a 1 asks to put it there.
                let asks_for_cloud = id == ids.cloud && !format.data.starts_with(&[0; 4]);
                if REGISTERED.contains(&id) && !ids.never.contains(&id) && !asks_for_cloud {
                    items.push((id, format.data.clone()));
                }
            }
        }
    }
}

pub(super) fn set_data(id: u32, data: &[u8]) -> Result<(), Error> {
    // The system has no memory without any bytes.
    let data: &[u8] = if data.is_empty() { &[0] } else { data };
    // SAFETY: the memory is ours until the clipboard takes it, has at least the
    // length of `data`, and is unlocked before that. Without the clipboard open the
    // system refuses it, and we free it.
    unsafe {
        let global = GlobalAlloc(GMEM_MOVEABLE, data.len())
            .map_err(|e| os_error("cannot allocate clipboard memory", e))?;
        let ptr = GlobalLock(global);
        if ptr.is_null() {
            let _ = GlobalFree(Some(global));
            return Err(Error::Os("cannot lock clipboard memory".into()));
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        let _ = GlobalUnlock(global);
        // On success the clipboard owns the memory; on failure it is still ours.
        if let Err(err) = SetClipboardData(id, Some(HANDLE(global.0))) {
            let _ = GlobalFree(Some(global));
            return Err(os_error("cannot set clipboard data", err));
        }
    }
    Ok(())
}

/// Belongs to the main thread: the window is pumped by that thread's message
/// loop and the callback runs there, so keep the callback short. It may drop the
/// listener.
pub struct Listener {
    window: HWND,
    _callback: Rc<Callback>,
}

impl Listener {
    pub fn new(on_change: Box<dyn Fn()>) -> Result<Listener, Error> {
        // SAFETY: asks for our own program, which stays loaded.
        let instance = unsafe { GetModuleHandleW(None) }
            .map_err(|e| os_error("cannot find the module handle", e))?;
        let instance = HINSTANCE(instance.0);
        register_window_class(instance)?;

        // SAFETY: the class is registered, its name is static, and nothing is passed
        // along to the window procedure.
        let window = unsafe {
            CreateWindowExW(
                Default::default(),
                LISTENER_CLASS,
                PCWSTR::null(),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance),
                None,
            )
        }
        .map_err(|e| os_error("cannot create the clipboard window", e))?;
        let callback = Rc::new(on_change);
        // From here on dropping it cleans up, also when the next step fails.
        let listener = Listener {
            window,
            _callback: Rc::clone(&callback),
        };
        // SAFETY: the window is ours. The listener keeps the callback for as long as
        // the window leads to it.
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, Rc::as_ptr(&callback) as isize);
            AddClipboardFormatListener(window)
        }
        .map_err(|e| os_error("cannot listen for clipboard changes", e))?;
        Ok(listener)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: the window is ours and belongs to this thread. It stops leading to
        // the callback before that is let go, and a callback that is running now holds
        // itself.
        unsafe {
            let _ = RemoveClipboardFormatListener(self.window);
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.window);
        }
        *lock(&LAST) = None;
    }
}

const LISTENER_CLASS: PCWSTR = w!("HoardlingClipboardListener");

fn register_window_class(instance: HINSTANCE) -> Result<(), Error> {
    static REGISTERED_OK: OnceLock<bool> = OnceLock::new();
    let ok = *REGISTERED_OK.get_or_init(|| {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: LISTENER_CLASS,
            ..Default::default()
        };
        // SAFETY: the name is static, and the procedure stays loaded with the program.
        unsafe { RegisterClassW(&class) != 0 }
    });
    if ok {
        Ok(())
    } else {
        Err(Error::Os(
            "cannot register the clipboard window class".into(),
        ))
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_CLIPBOARDUPDATE {
        // SAFETY: plain query on the window that the system calls us for.
        let callback = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const Callback;
        // Null while the window is being created or torn down.
        if !callback.is_null() {
            // SAFETY: only `Listener::new` sets it, to the callback in the `Rc` of the
            // listener that owns this window. Both belong to this thread. It is held
            // here as well, since the callback may drop the listener.
            let callback = unsafe {
                Rc::increment_strong_count(callback);
                Rc::from_raw(callback)
            };
            remember_source();
            callback();
        }
        return LRESULT(0);
    }
    // SAFETY: passes on what the system sent.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

// Pure data conversion, kept free of Win32 calls so it can be tested anywhere.
mod convert {
    pub use hoardling_core::windows_formats::{
        MAX_PIXELS, dib_to_png, hdrop_to_uris, html_fragment, is_png, trim_nul, trim_png,
        utf16_text,
    };

    const HTML_PREFIX: &str = "<html><body>\r\n<!--StartFragment-->";
    const HTML_SUFFIX: &str = "<!--EndFragment-->\r\n</body>\r\n</html>";

    fn html_header(start_html: usize, end_html: usize, start: usize, end: usize) -> String {
        format!(
            "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\n\
             StartFragment:{start:010}\r\nEndFragment:{end:010}\r\n"
        )
    }

    pub fn html_wrap(fragment: &[u8]) -> Vec<u8> {
        let header_len = html_header(0, 0, 0, 0).len();
        let start = header_len + HTML_PREFIX.len();
        let end = start + fragment.len();
        let total = end + HTML_SUFFIX.len();
        let mut out = html_header(header_len, total, start, end).into_bytes();
        out.extend_from_slice(HTML_PREFIX.as_bytes());
        out.extend_from_slice(fragment);
        out.extend_from_slice(HTML_SUFFIX.as_bytes());
        out.push(0);
        out
    }

    pub fn uris_to_hdrop(list: &str) -> Option<Vec<u8>> {
        let paths: Vec<String> = list
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(uri_to_path)
            .collect();
        if paths.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        out.extend_from_slice(&20u32.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        for path in &paths {
            for unit in path.encode_utf16().chain(Some(0)) {
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        out.extend_from_slice(&[0, 0]);
        Some(out)
    }

    fn percent_decode(text: &str) -> Option<String> {
        let bytes = text.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        let decoded = String::from_utf8(out).ok()?;
        (!decoded.contains('\0')).then_some(decoded)
    }

    pub fn uri_to_path(uri: &str) -> Option<String> {
        let uri = uri.trim();
        if !uri.get(..7)?.eq_ignore_ascii_case("file://") {
            return None;
        }
        let rest = &uri[7..];
        let slash = rest.find('/')?;
        let (host, path) = rest.split_at(slash);
        let path = percent_decode(path)?;
        if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
            let b = path.as_bytes();
            let drive = b.len() >= 3 && b[1].is_ascii_alphabetic() && b[2] == b':';
            let path = if drive { &path[1..] } else { path.as_str() };
            Some(path.replace('/', "\\"))
        } else {
            Some(format!(
                "\\\\{}{}",
                percent_decode(host)?,
                path.replace('/', "\\")
            ))
        }
    }

    pub fn png_to_dibv5(data: &[u8]) -> Option<Vec<u8>> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().ok()?;
        let (w, h) = {
            let info = reader.info();
            (info.width as usize, info.height as usize)
        };
        if w == 0 || h == 0 || (w as u64) * (h as u64) > MAX_PIXELS {
            return None;
        }
        let mut buf = vec![0; reader.output_buffer_size()?];
        let frame = reader.next_frame(&mut buf).ok()?;
        let channels = match frame.color_type {
            png::ColorType::Grayscale => 1,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            png::ColorType::Indexed => return None,
        };
        let mut out = Vec::with_capacity(124 + w * h * 4);
        let mut put = |value: u32| out.extend_from_slice(&value.to_le_bytes());
        put(124);
        put(w as u32);
        put(h as u32);
        put(1 | (32 << 16)); // one plane, 32 bits
        put(3); // BI_BITFIELDS
        put((w * h * 4) as u32);
        for _ in 0..4 {
            put(0); // resolution and palette counts
        }
        for mask in [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
            put(mask);
        }
        put(0x7352_4742); // sRGB
        for _ in 0..12 {
            put(0); // endpoints and gamma
        }
        put(4); // intent: pictures
        for _ in 0..3 {
            put(0); // profile data, profile size, reserved
        }
        // DIB rows run bottom to top.
        for row in buf[..frame.buffer_size()].chunks_exact(w * channels).rev() {
            for px in row.chunks_exact(channels) {
                let bgra = match channels {
                    1 => [px[0], px[0], px[0], 255],
                    2 => [px[0], px[0], px[0], px[1]],
                    3 => [px[2], px[1], px[0], 255],
                    _ => [px[2], px[1], px[0], px[3]],
                };
                out.extend_from_slice(&bgra);
            }
        }
        Some(out)
    }

    #[cfg(test)]
    fn u32_at(d: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(*d.get(at..)?.first_chunk()?))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use hoardling_core::windows_formats::NoPng;

        fn png_of(w: u32, h: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(color);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(data).unwrap();
            writer.finish().unwrap();
            out
        }

        fn decode(data: &[u8]) -> (png::OutputInfo, Vec<u8>) {
            let mut reader = png::Decoder::new(std::io::Cursor::new(data))
                .read_info()
                .unwrap();
            let mut buf = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut buf).unwrap();
            buf.truncate(info.buffer_size());
            (info, buf)
        }

        #[test]
        fn dibv5_keeps_alpha_and_row_order() {
            // Top row red, bottom row translucent green.
            let rgba = [
                255, 0, 0, 255, 0, 0, 255, 255, 0, 255, 0, 128, 0, 255, 0, 128,
            ];
            let dib = png_to_dibv5(&png_of(2, 2, png::ColorType::Rgba, &rgba)).unwrap();
            assert_eq!(u32_at(&dib, 0), Some(124));
            let back = dib_to_png(&dib, 1000).unwrap();
            let (info, pixels) = decode(&back);
            assert_eq!(info.color_type, png::ColorType::Rgba);
            assert_eq!(pixels, rgba);
        }

        #[test]
        fn opaque_dib_becomes_rgb_png() {
            let rgb = [1, 2, 3, 4, 5, 6];
            let dib = png_to_dibv5(&png_of(2, 1, png::ColorType::Rgb, &rgb)).unwrap();
            let (info, pixels) = decode(&dib_to_png(&dib, 1000).unwrap());
            assert_eq!(info.color_type, png::ColorType::Rgb);
            assert_eq!(pixels, rgb);
        }

        fn bgr_dib(width: i32, height: i32, bpp: u16, pixels: &[u8]) -> Vec<u8> {
            let mut d = Vec::new();
            d.extend_from_slice(&40u32.to_le_bytes());
            d.extend_from_slice(&width.to_le_bytes());
            d.extend_from_slice(&height.to_le_bytes());
            d.extend_from_slice(&1u16.to_le_bytes());
            d.extend_from_slice(&bpp.to_le_bytes());
            d.extend_from_slice(&[0; 24]);
            d.extend_from_slice(pixels);
            d
        }

        #[test]
        fn plain_24_bit_dib_is_opaque_and_padded() {
            // One pixel per row, rows padded to four bytes, bottom row first.
            let dib = bgr_dib(1, 2, 24, &[3, 2, 1, 0, 6, 5, 4, 0]);
            let (_, pixels) = decode(&dib_to_png(&dib, 1000).unwrap());
            assert_eq!(pixels, [4, 5, 6, 1, 2, 3]);
        }

        #[test]
        fn zero_alpha_32_bit_bitfields_is_treated_as_opaque() {
            let mut d = bgr_dib(1, 1, 32, &[]);
            d[16..20].copy_from_slice(&3u32.to_le_bytes());
            for mask in [0xFF0000u32, 0xFF00, 0xFF] {
                d.extend_from_slice(&mask.to_le_bytes());
            }
            d.extend_from_slice(&[30, 20, 10, 0]);
            let (info, pixels) = decode(&dib_to_png(&d, 1000).unwrap());
            assert_eq!(info.color_type, png::ColorType::Rgb);
            assert_eq!(pixels, [10, 20, 30]);
        }

        #[test]
        fn eight_bit_palette_is_resolved() {
            let mut d = bgr_dib(2, 1, 8, &[]);
            d[32..36].copy_from_slice(&2u32.to_le_bytes());
            d.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
            d.extend_from_slice(&[1, 0, 0, 0]);
            let (_, pixels) = decode(&dib_to_png(&d, 1000).unwrap());
            assert_eq!(pixels, [0, 0, 255, 255, 0, 0]);
        }

        #[test]
        fn short_or_lying_dibs_are_rejected() {
            let broken = Err(NoPng::Broken);
            assert_eq!(dib_to_png(&[], 1000), broken);
            assert_eq!(dib_to_png(&bgr_dib(1000, 1000, 32, &[0; 16]), 1000), broken);
            assert_eq!(
                dib_to_png(&bgr_dib(i32::MAX, i32::MIN, 32, &[0; 16]), 1000),
                broken
            );
            assert_eq!(dib_to_png(&bgr_dib(0, 1, 24, &[0; 8]), 1000), broken);
            let mut huge_palette = bgr_dib(1, 1, 8, &[0; 8]);
            huge_palette[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
            assert_eq!(dib_to_png(&huge_palette, 1000), broken);
        }

        #[test]
        fn text_stops_at_nul_and_replaces_lone_surrogates() {
            let units: [u16; 6] = [0x61, 0xD800, 0xD83D, 0xDE00, 0, 0x62];
            let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
            assert_eq!(utf16_text(&bytes), "a\u{FFFD}\u{1F600}");
            assert_eq!(utf16_text(&[0x61]), "");
        }

        #[test]
        fn html_round_trips_through_the_wrapper() {
            let wrapped = html_wrap("<b>h\u{e9}llo</b>".as_bytes());
            assert_eq!(
                html_fragment(&wrapped).unwrap(),
                "<b>h\u{e9}llo</b>".as_bytes()
            );
            let text = String::from_utf8_lossy(&wrapped);
            let start: usize = text.split("StartHTML:").nth(1).unwrap()[..10]
                .parse()
                .unwrap();
            assert!(text[start..].starts_with("<html>"));
        }

        #[test]
        fn html_with_bad_offsets_falls_back_to_markers() {
            let data = b"Version:0.9\r\nStartFragment:0000009999\r\nEndFragment:0000000001\r\n<!--StartFragment-->x<!--EndFragment-->";
            assert_eq!(html_fragment(data).unwrap(), b"x");
            assert!(html_fragment(b"StartFragment:5\r\nEndFragment:99999\r\nno markers").is_none());
        }

        #[test]
        fn file_lists_round_trip() {
            let drop = uris_to_hdrop(
                "file:///C:/a%20b/%C3%A9.txt\r\n# c\r\nfile://srv/share/x.txt\r\nhttp://no\r\n",
            )
            .unwrap();
            let uris = hdrop_to_uris(&drop, &|_| String::new()).unwrap();
            assert_eq!(
                uris,
                "file:///C:/a%20b/%C3%A9.txt\r\nfile://srv/share/x.txt"
            );
            assert!(uris_to_hdrop("http://example.com").is_none());
        }

        #[test]
        fn hdrop_offsets_are_checked() {
            assert!(hdrop_to_uris(&[], &|_| String::new()).is_none());
            let mut bad = vec![0u8; 20];
            bad[0..4].copy_from_slice(&500u32.to_le_bytes());
            assert!(hdrop_to_uris(&bad, &|_| String::new()).is_none());
            bad[0..4].copy_from_slice(&4u32.to_le_bytes());
            assert!(hdrop_to_uris(&bad, &|_| String::new()).is_none());
        }

        #[test]
        fn ansi_hdrop_uses_the_decoder() {
            let mut d = vec![0u8; 20];
            d[0..4].copy_from_slice(&20u32.to_le_bytes());
            d.extend_from_slice(b"C:\\a.txt\0\0");
            let uris = hdrop_to_uris(&d, &|b| String::from_utf8_lossy(b).into_owned()).unwrap();
            assert_eq!(uris, "file:///C:/a.txt");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_that_stops_in_the_middle_leaves_nothing_behind() {
        let items: Items = vec![
            (CF_UNICODETEXT, vec![b'a', 0, 0, 0]),
            (CF_HDROP, vec![0; 24]),
        ];
        let left_after = |is_cancelled: &dyn Fn() -> bool| {
            let written = put_items(ids().unwrap(), &items, || true, is_cancelled);
            // SAFETY: a plain query.
            (written.is_ok(), unsafe { CountClipboardFormats() })
        };
        // Both, our mark, and the other forms of the text that the system adds.
        assert!(matches!(left_after(&|| false), (true, 3..)));
        let asked = std::cell::Cell::new(0);
        let after_the_text = || asked.replace(asked.get() + 1) == 1;
        assert_eq!(left_after(&after_the_text), (false, 0));
        assert_eq!(asked.get(), 2);
    }
}

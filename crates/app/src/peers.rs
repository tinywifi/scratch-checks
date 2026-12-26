use crate::settings::{replace, replace_private};
use hoardling_core::{App, AppList, Capture, Kind};
use hoardling_sync::{Identity, Peer};
use hoardling_sys::volume::{
    NotPrivate, create_private_dir, create_private_file, keeps_private, make_private,
};
use std::{
    fmt, fs, io,
    net::SocketAddr,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, ThreadId},
};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};
use unicode_normalization::UnicodeNormalization as _;
use zeroize::Zeroizing;

const FILE: &str = "peers.toml";
const KEY_FILE: &str = "sync.key";

/// The public key of a machine, which is what tells it apart from every other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerId([u8; 32]);

impl PeerId {
    pub fn parse(text: &str) -> Option<PeerId> {
        if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut key = [0; 32];
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
        }
        Some(PeerId(key))
    }
}

impl From<&Peer> for PeerId {
    fn from(peer: &Peer) -> PeerId {
        PeerId(peer.public)
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// Which kinds of clips may pass in one direction. A clip that is none of these never does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Kinds {
    pub text: bool,
    pub images: bool,
    pub files: bool,
}

impl Kinds {
    pub fn holds(self, kind: Kind) -> bool {
        match kind {
            Kind::Text => self.text,
            Kind::Image => self.images,
            Kind::Files => self.files,
            Kind::Other => false,
        }
    }

    fn to_array(self) -> Array {
        [
            ("text", self.text),
            ("images", self.images),
            ("files", self.files),
        ]
        .into_iter()
        .filter_map(|(name, on)| on.then_some(name))
        .collect()
    }

    // A list that is missing allows nothing.
    fn read(table: &Table, name: &str) -> Result<Kinds, String> {
        let mut kinds = Kinds::default();
        let Some(item) = table.get(name) else {
            return Ok(kinds);
        };
        let wrong = || format!("`{name}` must be a list of text, images and files");
        for word in item.as_array().ok_or_else(wrong)? {
            match word.as_str() {
                Some("text") => kinds.text = true,
                Some("images") => kinds.images = true,
                Some("files") => kinds.files = true,
                _ => return Err(wrong()),
            }
        }
        Ok(kinds)
    }
}

/// What may pass between this machine and one other. The default lets nothing through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Switches {
    pub send: Kinds,
    pub receive: Kinds,
    pub every_copy: bool,
    /// The same for every machine, so `Peers` fills it in.
    never_send: Vec<String>,
    /// More apps may be on that list than could be read.
    list_is_cut: bool,
}

impl Switches {
    /// Sending needs a key press each time. Files from the other side are written to this
    /// disk, so that waits until it is turned on.
    fn newly_paired() -> Switches {
        Switches {
            send: Kinds {
                text: true,
                images: true,
                files: true,
            },
            receive: Kinds {
                text: true,
                images: true,
                files: false,
            },
            ..Switches::default()
        }
    }
}

// Has no `Debug`, because it holds an address.
#[derive(Clone)]
pub struct Machine {
    /// A person typed the name, so pairing again keeps it.
    pub typed: bool,
    pub id: PeerId,
    pub name: String,
    pub address: SocketAddr,
    pub switches: Switches,
}

impl Machine {
    pub fn peer(&self) -> Peer {
        Peer {
            name: self.name.clone(),
            public: self.id.0,
        }
    }
}

// Has no `Debug`, because it holds a clip.
pub struct Outgoing {
    pub clip: Capture,
    /// Every app that the clip may have been copied from. For a new copy these are the owner of the
    /// clipboard and the app in front, for each source that the system tells. For a clip from the
    /// history it is the one that `app_in_history` makes. `clip.source_app` is not looked at,
    /// because it holds only one of the two names.
    pub apps: Vec<App>,
    /// The clip is marked to be wiped after one paste.
    pub wipe: bool,
    /// The clip came from another machine.
    pub received: bool,
    /// The user chose to send this clip now. It is not on its way only because it was copied.
    pub by_hand: bool,
}

/// The app that a clip in the history came from. The history keeps the file name on Windows and the
/// identifier on macOS, and the other name of the app is unknown then.
pub fn app_in_history(source_app: Option<&str>) -> App {
    let name = source_app.map(String::from);
    let is_program = name
        .as_ref()
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".exe"));
    let (program, path) = if is_program {
        (name, None)
    } else {
        (None, name)
    };
    App { program, path }
}

/// What the list of apps that are never sent says about a clip that may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppCheck {
    /// The clip does not come from an app on the list.
    Clear,
    /// It may come from one, which cannot be told. The user should hear that before they send it.
    Unsure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhyNot {
    /// This machine is not in the list.
    NotPaired,
    /// The switch for this kind of clip is off, or the clip is of a kind that is never sent.
    Kind(Kind),
    /// The clip comes from an app whose clips are never sent.
    App,
    /// It cannot be told if the clip comes from such an app, so it does not go by itself.
    AppUnknown,
    /// The clip came from another machine, so it does not go on to the next one by itself.
    Received,
    /// The clip was only copied, and that machine does not get every copy.
    OnlyByHand,
    /// The clip is marked to be wiped, so no copy of it may stay on another machine.
    Wipe,
    /// The address is not on a local network.
    PublicAddress,
    TooLarge,
    TooManyFiles,
    /// One of the files is of a kind that no machine accepts.
    FileKind,
    /// A copied file is gone, cannot be opened or is a folder.
    Unreadable,
    /// Hoardling runs as administrator, and there is no sync then.
    Elevated,
}

impl fmt::Display for WhyNot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WhyNot::NotPaired => {
                "that machine is no longer paired with this one, so pair them again first"
            }
            WhyNot::Kind(Kind::Other) => {
                "only text, images and files can be sent, and this clip has none of them"
            }
            WhyNot::Kind(_) => {
                "sending this kind of clip to that machine is turned off in the settings"
            }
            WhyNot::OnlyByHand => "clips only go to that machine when you send them",
            WhyNot::App => "the clip comes from an app on the list of apps that are never sent",
            WhyNot::AppUnknown => {
                "it is not known if the clip comes from an app that is never sent, so it does not go by itself"
            }
            WhyNot::Received => {
                "the clip came from another machine, so it does not go on to the next one by itself"
            }
            WhyNot::Wipe => "the clip is wiped after one paste, so no copy of it is sent",
            WhyNot::PublicAddress => "the address of that machine is not on a local network",
            WhyNot::TooLarge => "the clip is larger than 64 MB",
            WhyNot::TooManyFiles => "one clip holds at most 1,000 files",
            WhyNot::FileKind => {
                "one of the files is a shortcut, a theme or a settings file, and those are never sent"
            }
            WhyNot::Unreadable => "one of the files is gone, cannot be read or is a folder",
            WhyNot::Elevated => "sync is off while Hoardling runs as administrator",
        })
    }
}

/// Has to be asked before anything is opened for this clip.
pub fn allowed(sw: &Switches, c: &Outgoing) -> Result<AppCheck, WhyNot> {
    may_go(sw, c.clip.kind(), c)
}

/// The same for a clip whose formats have been taken out, so that it no longer shows its kind.
pub(crate) fn may_go(sw: &Switches, kind: Kind, c: &Outgoing) -> Result<AppCheck, WhyNot> {
    if c.wipe {
        return Err(WhyNot::Wipe);
    }
    if c.received && !c.by_hand {
        return Err(WhyNot::Received);
    }
    if !c.by_hand && !sw.every_copy {
        return Err(WhyNot::OnlyByHand);
    }
    let check = match is_from(&c.apps, sw) {
        Some(true) => return Err(WhyNot::App),
        Some(false) => AppCheck::Clear,
        // It was copied on another machine, so the list of this one says nothing about it.
        None if c.received => AppCheck::Clear,
        None if c.by_hand => AppCheck::Unsure,
        None => return Err(WhyNot::AppUnknown),
    };
    if !sw.send.holds(kind) {
        return Err(WhyNot::Kind(kind));
    }
    Ok(check)
}

/// Whether one of the apps is on the list, or `None` if that cannot be told.
fn is_from(apps: &[App], sw: &Switches) -> Option<bool> {
    let entries = sw.never_send.iter().map(|entry| {
        // A program counts by its name, because it may have been moved, and the history keeps no
        // path.
        let name = entry.trim().trim_matches('"').rsplit(['\\', '/']).next();
        name.filter(|name| {
            name.to_ascii_lowercase().ends_with(".exe") && !name.contains(['*', '?'])
        })
        .unwrap_or(entry)
        .to_string()
    });
    let entries: Vec<String> = entries.collect();
    let has_folder = |text: &String| text.contains(['\\', '/']);
    let needs_folder = entries.iter().any(has_folder);
    let (list, unusable) = AppList::new(&entries);
    let judge = |app: &App| {
        let known = |name: &Option<String>| name.clone().filter(|name| !name.trim().is_empty());
        let app = App {
            program: known(&app.program),
            path: known(&app.path),
        };
        if list.has(&app) {
            return Some(true);
        }
        let unsure = sw.list_is_cut
            || !unusable.is_empty()
            || list.cannot_tell(&app)
            || needs_folder && !app.path.as_ref().is_some_and(has_folder);
        (!unsure).then_some(false)
    };
    let answers = match apps {
        [] => vec![judge(&App::default())],
        apps => apps.iter().map(judge).collect(),
    };
    if answers.contains(&Some(true)) {
        return Some(true);
    }
    (!answers.contains(&None)).then_some(false)
}

/// The machines this one is paired with, and its own key. Clones share one list, so a change
/// is seen by a listener that is already running.
#[derive(Clone)]
pub struct Peers(Arc<Inner>);

struct Inner {
    me: Identity,
    known: Mutex<Known>,
    /// Held while the list is written, so that an older one never replaces a newer one.
    saving: Mutex<()>,
    /// Held while a clip is handed over to the app.
    turn: Mutex<()>,
    /// The thread that holds `turn`.
    handing: Mutex<Option<ThreadId>>,
}

#[derive(Default)]
struct Known {
    machines: Vec<Machine>,
    never_send: Vec<String>,
    list_is_cut: bool,
}

impl Peers {
    /// Makes the key of this machine on first use. A damaged file is an error and is left as it
    /// is, since a fresh one would drop every pairing. For the same reason a missing key is an
    /// error if the list has machines in it. `never_send` is the list of apps from the settings,
    /// as for `set_never_send`. It is asked for here so that it cannot be forgotten.
    pub fn load(dir: &Path, never_send: Option<&[String]>) -> io::Result<Peers> {
        fs::create_dir_all(dir)?;
        if !keeps_private(dir)? {
            let err = io::Error::from(NotPrivate::Drive);
            if !dir.join(KEY_FILE).exists() {
                return Err(err);
            }
            let why = format!(
                "{err}. Others may have read the key for sync there, so move {KEY_FILE} and {FILE} out of the data folder and pair again"
            );
            return Err(io::Error::new(err.kind(), why));
        }
        let text = match fs::read_to_string(dir.join(FILE)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
            text => text?,
        };
        let mut known = Known::parse(&text).map_err(|why| damaged(FILE, &why))?;
        known.set_never_send(never_send);
        let me = load_key(dir, known.machines.is_empty())?;
        Ok(Peers(Arc::new(Inner {
            me,
            known: Mutex::new(known),
            saving: Mutex::default(),
            turn: Mutex::default(),
            handing: Mutex::default(),
        })))
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        let _saving = lock(&self.0.saving);
        let text = self.known().to_toml();
        replace_private(&dir.join(FILE), text.as_bytes())
    }

    pub fn list(&self) -> Vec<Machine> {
        let known = self.known();
        known.machines.iter().map(|m| known.complete(m)).collect()
    }

    pub fn find(&self, id: &PeerId) -> Option<Machine> {
        let known = self.known();
        let machine = known.machines.iter().find(|m| m.id == *id)?;
        Some(known.complete(machine))
    }

    /// Adding a machine again gives it the new name and address, and keeps its switches and a
    /// name that a person typed.
    pub fn add(&self, peer: Peer, address: SocketAddr) -> PeerId {
        let id = PeerId::from(&peer);
        let mut known = self.known();
        match known.machines.iter_mut().find(|m| m.id == id) {
            Some(machine) => {
                if !machine.typed {
                    machine.name = peer.name;
                }
                machine.address = address;
            }
            None => known.machines.push(Machine {
                id,
                name: peer.name,
                address,
                switches: Switches::newly_paired(),
                typed: false,
            }),
        }
        id
    }

    /// Gives a machine the name that a person typed, made fit like one that arrives by pairing and
    /// unlike every other name shown here. A name with nothing to read is stored empty, and so shown
    /// as that of a computer without one, until pairing again brings back the name it gives itself.
    pub fn rename(&self, id: &PeerId, name: &str) {
        let mut known = self.known();
        let base = plain_name(name).unwrap_or_default();
        // As they are shown, where a second one of a name has a number.
        let mut shown: Vec<String> = Vec::new();
        let mut others: Vec<String> = Vec::new();
        for machine in &known.machines {
            let base = plain_name(&machine.name).unwrap_or_default();
            let name = unlike(&base, |name| shown.iter().any(|taken| *taken == fold(name)));
            shown.push(fold(&name));
            if machine.id != *id {
                others.push(fold(&name));
            }
        }
        let new = unlike(&base, |name| others.contains(&fold(name)));
        if let Some(machine) = known.machines.iter_mut().find(|m| m.id == *id) {
            machine.typed = !new.is_empty();
            machine.name = new;
        }
    }

    /// Ends the connections of this machine. No clip from it arrives once this has returned, so
    /// it waits for one that is being handed over.
    pub fn remove(&self, id: &PeerId) {
        self.known().machines.retain(|m| m.id != *id);
        self.settle();
    }

    /// For a machine that is not in the list, nothing is allowed.
    pub fn switches(&self, id: &PeerId) -> Switches {
        self.find(id).map(|m| m.switches).unwrap_or_default()
    }

    /// Waits like `remove`, so that nothing arrives any more that is turned off here.
    pub fn set_switches(&self, id: &PeerId, switches: Switches) {
        if let Some(machine) = self.known().machines.iter_mut().find(|m| m.id == *id) {
            machine.switches = switches;
        }
        self.settle();
    }

    /// The apps whose clips are never sent. `None` means that this list could not be read whole.
    /// Nothing is sent by itself then, and the apps that were on it before stay on it.
    pub fn set_never_send(&self, apps: Option<&[String]>) {
        self.known().set_never_send(apps);
    }

    pub fn identity(&self) -> &Identity {
        &self.0.me
    }

    /// Does `work`, which looks at the rules and hands a clip to the app, while no one else does.
    pub(crate) fn hand_over<T>(&self, work: impl FnOnce() -> T) -> T {
        let _turn = lock(&self.0.turn);
        *lock(&self.0.handing) = Some(thread::current().id());
        let result = work();
        *lock(&self.0.handing) = None;
        result
    }

    /// Waits until a clip that was let through before now has been handed over. The app may
    /// change the rules while it is given a clip, and that must not wait for itself.
    pub(crate) fn settle(&self) {
        if *lock(&self.0.handing) != Some(thread::current().id()) {
            drop(lock(&self.0.turn));
        }
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        lock(&self.0.known)
    }
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Known {
    fn set_never_send(&mut self, apps: Option<&[String]>) {
        self.list_is_cut = apps.is_none();
        if let Some(apps) = apps {
            self.never_send = apps.to_vec();
        }
    }

    fn complete(&self, machine: &Machine) -> Machine {
        let mut machine = machine.clone();
        machine.switches.never_send = self.never_send.clone();
        machine.switches.list_is_cut = self.list_is_cut;
        machine
    }

    fn parse(text: &str) -> Result<Known, String> {
        let doc: DocumentMut = text
            .parse()
            .map_err(|err: toml_edit::TomlError| err.message().to_string())?;
        let mut known = Known::default();
        let Some(machines) = doc.get("machine") else {
            return Ok(known);
        };
        let machines = machines
            .as_array_of_tables()
            .ok_or("`machine` must be a list of tables")?;
        for (i, table) in machines.iter().enumerate() {
            let machine = read_machine(table).map_err(|why| format!("machine {}: {why}", i + 1))?;
            known.machines.push(machine);
        }
        Ok(known)
    }

    fn to_toml(&self) -> String {
        let mut machines = ArrayOfTables::new();
        for machine in &self.machines {
            let mut table = Table::new();
            table["name"] = value(machine.name.as_str());
            table["key"] = value(machine.id.to_string());
            table["address"] = value(machine.address.to_string());
            table["send"] = value(machine.switches.send.to_array());
            table["receive"] = value(machine.switches.receive.to_array());
            table["every_copy"] = value(machine.switches.every_copy);
            if machine.typed {
                table["typed"] = value(true);
            }
            machines.push(table);
        }
        let mut doc = DocumentMut::new();
        doc["machine"] = Item::ArrayOfTables(machines);
        doc.to_string()
    }
}

/// Longer names are cut.
pub(crate) const NAME_CHARS: usize = 40;

/// A name fit to stand in a sentence, or `None` if there is nothing in it to read.
pub(crate) fn plain_name(name: &str) -> Option<String> {
    // Also characters that take no room or look like a space, some of which count as letters.
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{2800}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}' | '\u{e0000}'..='\u{e007f}' | '\u{fe00}'..='\u{fe0f}' | '\u{206a}'..='\u{206f}' | '\u{fff9}'..='\u{fffb}' | '\u{e000}'..='\u{f8ff}')
    };
    let shown: String = name.chars().filter(|&c| !hidden(c)).nfc().collect();
    let shown = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    shown
        .chars()
        .any(char::is_alphanumeric)
        .then(|| cut(&shown, NAME_CHARS))
}

/// Equal for two names that a person cannot tell apart by capitals, form or spaces.
pub(crate) fn fold(name: &str) -> String {
    let same: String = name.nfkc().flat_map(char::to_lowercase).collect();
    same.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The name, with the first number from 2 on that makes it one that is not taken. An empty one
/// stays empty.
pub(crate) fn unlike(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut new = base.to_string();
    let mut number = 1;
    while !new.is_empty() && taken(&new) {
        number += 1;
        let suffix = format!(" ({number})");
        new = cut(base, NAME_CHARS - suffix.len()) + suffix.as_str();
    }
    new
}

fn cut(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(most - 1).collect();
    cut.push('\u{2026}');
    cut
}

// The messages name the field and not what is in it, since that can be an address.
fn read_machine(table: &Table) -> Result<Machine, String> {
    let text = |name: &str| {
        let text = table.get(name).and_then(Item::as_str);
        text.ok_or_else(|| format!("`{name}` is missing"))
    };
    let every_copy = match table.get("every_copy") {
        Some(item) => item.as_bool().ok_or("`every_copy` must be true or false")?,
        None => false,
    };
    let typed = table.get("typed").and_then(|v| v.as_bool()) == Some(true);
    Ok(Machine {
        typed,
        id: PeerId::parse(text("key")?).ok_or("`key` is not a public key")?,
        name: text("name")?.to_string(),
        address: text("address")?
            .parse()
            .map_err(|_| "`address` must be an IP address and a port")?,
        switches: Switches {
            send: Kinds::read(table, "send")?,
            receive: Kinds::read(table, "receive")?,
            every_copy,
            ..Switches::default()
        },
    })
}

fn damaged(file: &str, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{file} cannot be used: {why}"),
    )
}

fn load_key(dir: &Path, may_be_new: bool) -> io::Result<Identity> {
    let path = dir.join(KEY_FILE);
    // It may have been copied here from a folder with other permissions.
    match make_private(&path) {
        Err(NotPrivate::Os(err)) if err.kind() == io::ErrorKind::NotFound => {
            if !may_be_new {
                let why = "it is missing. Put it back, or move peers.toml out of the data folder and pair again";
                return Err(damaged(KEY_FILE, why));
            }
            let me = Identity::generate();
            // A key that others can read must not lie here, or a later start would use it.
            let create = |path: &Path| Ok(create_private_file(path)?);
            replace(&path, &*Zeroizing::new(me.to_bytes()), create)?;
            return Ok(me);
        }
        // An elevated Hoardling would give the user the file that it leads to.
        Err(NotPrivate::Link) => {
            return Err(damaged(KEY_FILE, "it is a link. Put the file itself there"));
        }
        closed => closed?,
    }
    let bytes = Zeroizing::new(fs::read(&path)?);
    let key =
        <&[u8; 32]>::try_from(&bytes[..]).map_err(|_| damaged(KEY_FILE, "a key has 32 bytes"))?;
    Ok(Identity::from_bytes(key))
}

/// Makes a folder that only the user can open. One that is there already may have been moved
/// here, so it is made private again, but only until `done`, because Windows then goes through
/// every file in it. A link is refused every time, because another program can put one there
/// later, and so is a drive that cannot keep files private.
pub(crate) fn private_folder(path: &Path, done: &AtomicBool) -> Result<(), NotPrivate> {
    let made = match create_private_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if path.symlink_metadata()?.is_symlink() {
                return Err(NotPrivate::Link);
            }
            if done.load(Ordering::Relaxed) {
                return Ok(());
            }
            false
        }
        made => made.map(|()| true)?,
    };
    make_private(path).inspect_err(|_| {
        if made {
            let _ = fs::remove_dir(path);
        }
    })?;
    done.store(true, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hoardling_core::{Format, Origin};
    use std::slice;

    fn peer(name: &str, key: u8) -> Peer {
        Peer {
            name: name.to_string(),
            public: [key; 32],
        }
    }

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    fn clip(format: &str, app: &str) -> Outgoing {
        Outgoing {
            clip: Capture {
                formats: vec![Format {
                    name: format.to_string(),
                    data: b"file:///x".to_vec(),
                }],
                source_app: None,
                at: 0,
                origin: Origin::default(),
            },
            apps: vec![App {
                program: Some(app.to_string()),
                path: Some(format!(r"C:\Apps\{app}")),
            }],
            wipe: false,
            received: false,
            by_hand: true,
        }
    }

    fn all() -> Kinds {
        Kinds {
            text: true,
            images: true,
            files: true,
        }
    }

    /// Why `Peers::load` fails with this text in the file.
    fn problem(text: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE), text).unwrap();
        let err = Peers::load(dir.path(), Some(&[])).err().expect(text);
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(dir.path().join(FILE)).unwrap(), text);
        err.to_string()
    }

    #[test]
    fn machines_are_still_there_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        assert!(peers.list().is_empty());
        let laptop = peers.add(peer("laptop \"två\"", 7), address("192.168.1.5:4000"));
        let tower = peers.add(peer("tower", 8), address("[fe80::1]:4001"));
        let switches = Switches {
            send: Kinds {
                images: true,
                ..Kinds::default()
            },
            receive: all(),
            every_copy: true,
            ..Switches::default()
        };
        peers.set_switches(&laptop, switches.clone());
        peers.save(dir.path()).unwrap();

        let again = Peers::load(dir.path(), Some(&[])).unwrap();
        assert_eq!(again.identity().public(), peers.identity().public());
        let list = again.list();
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].id, list[1].id), (laptop, tower));
        assert_eq!(list[0].name, "laptop \"två\"");
        assert!(list[0].address == address("192.168.1.5:4000"));
        assert_eq!(list[0].switches, switches);
        assert_eq!(list[1].switches, Switches::newly_paired());
    }

    #[test]
    fn names_that_look_the_same_are_told_apart_and_a_typed_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        let first = peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        let second = peers.add(peer("laptop", 8), address("192.168.1.6:4000"));
        let name = |id| peers.find(id).unwrap().name;

        // The name it already shows: the two do not change places.
        peers.rename(&first, "laptop");
        assert_eq!(name(&first), "laptop");
        peers.rename(&second, "LapTop");
        assert_eq!(name(&second), "LapTop (2)");
        peers.rename(&first, "M\u{fc}ller  PC");
        assert_eq!(name(&first), "M\u{fc}ller PC");
        peers.rename(&second, "mu\u{308}ller\u{a0}pc\u{fe0f}\u{e000}");
        assert_eq!(
            name(&second),
            "m\u{fc}ller\u{a0}pc (2)".replace('\u{a0}', " ")
        );

        // Pairing again keeps what a person typed, also after a restart.
        peers.save(dir.path()).unwrap();
        let again = Peers::load(dir.path(), Some(&[])).unwrap();
        again.add(peer("laptop", 7), address("192.168.1.7:4000"));
        assert_eq!(again.find(&first).unwrap().name, "M\u{fc}ller PC");
        // An empty name gives the computer's own back.
        again.rename(&first, "");
        again.add(peer("tower", 7), address("192.168.1.7:4000"));
        assert_eq!(again.find(&first).unwrap().name, "tower");
    }

    #[test]
    fn a_new_name_is_cleaned_cut_and_unlike_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        let first = peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        let second = peers.add(peer("tower", 8), address("192.168.1.6:4000"));
        let name = |id| peers.find(id).unwrap().name;

        peers.rename(&first, " Mira\u{202e}'s laptop\n ");
        assert_eq!(name(&first), "Mira's laptop");
        peers.rename(&second, "Mira's laptop");
        assert_eq!(name(&second), "Mira's laptop (2)");
        // Its own name is no other one.
        peers.rename(&first, "Mira's laptop");
        assert_eq!(name(&first), "Mira's laptop");

        peers.rename(&first, &"a".repeat(500));
        assert_eq!(name(&first).chars().count(), 40);
        peers.rename(&second, &"a".repeat(500));
        assert_eq!(name(&second).chars().count(), 40);
        assert!(name(&second).ends_with("\u{2026} (2)"), "{}", name(&second));

        // Nothing to read: it is shown as a computer without a name.
        peers.rename(&first, "\u{202e} - ");
        assert_eq!(name(&first), "");

        peers.save(dir.path()).unwrap();
        let again = Peers::load(dir.path(), Some(&[])).unwrap();
        assert_eq!(again.find(&second).unwrap().name, name(&second));
    }

    #[test]
    fn removed_machine_may_do_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        let id = peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        let new = peers.switches(&id);
        assert_eq!(new.send, all());
        assert!(new.receive.text && new.receive.images && !new.receive.files);
        peers.remove(&id);
        assert!(peers.find(&id).is_none());
        assert_eq!(peers.switches(&id), Switches::default());
        for format in ["text/plain", "image/png", "text/uri-list"] {
            assert!(allowed(&peers.switches(&id), &clip(format, "notes")).is_err());
        }
    }

    #[test]
    fn pairing_again_keeps_the_switches() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        let id = peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        peers.set_switches(&id, Switches::default());
        assert_eq!(peers.add(peer("new name", 7), address("10.0.0.9:1")), id);
        let list = peers.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "new name");
        assert!(list[0].address == address("10.0.0.9:1"));
        assert_eq!(list[0].switches, Switches::default());
    }

    #[test]
    fn each_rule_has_its_own_reason() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&["keepass*".to_string()])).unwrap();
        let id = peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        let ask = |c: &Outgoing| allowed(&peers.switches(&id), c);
        assert_eq!(ask(&clip("text/plain", "notes")), Ok(AppCheck::Clear));
        assert_eq!(ask(&clip("text/plain", "KeePassXC.exe")), Err(WhyNot::App));
        let wiped = Outgoing {
            wipe: true,
            ..clip("text/plain", "notes")
        };
        assert_eq!(ask(&wiped), Err(WhyNot::Wipe));
        assert_eq!(
            ask(&clip("secret-format", "notes")),
            Err(WhyNot::Kind(Kind::Other))
        );

        peers.set_never_send(Some(&["notes".to_string()]));
        assert_eq!(ask(&clip("text/plain", "notes")), Err(WhyNot::App));
        peers.set_never_send(Some(&[]));
        for (format, kind) in [
            ("text/plain", Kind::Text),
            ("image/png", Kind::Image),
            ("text/uri-list", Kind::Files),
        ] {
            let mut send = all();
            match kind {
                Kind::Text => send.text = false,
                Kind::Image => send.images = false,
                _ => send.files = false,
            }
            let switches = Switches {
                send,
                ..Switches::default()
            };
            peers.set_switches(&id, switches);
            assert_eq!(ask(&clip(format, "notes")), Err(WhyNot::Kind(kind)));
        }
    }

    fn send_every_copy(peers: &Peers, id: &PeerId) {
        let mut switches = peers.switches(id);
        switches.every_copy = true;
        peers.set_switches(id, switches);
    }

    #[test]
    fn copy_goes_by_itself_only_if_every_copy_does() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        let id = peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        let mut copied = clip("text/plain", "notes");
        assert_eq!(allowed(&peers.switches(&id), &copied), Ok(AppCheck::Clear));
        copied.by_hand = false;
        let answer = allowed(&peers.switches(&id), &copied);
        assert_eq!(answer, Err(WhyNot::OnlyByHand));
        send_every_copy(&peers, &id);
        assert_eq!(allowed(&peers.switches(&id), &copied), Ok(AppCheck::Clear));
    }

    /// What a list says about a clip of this app, sent by hand and by itself.
    fn judged(list: Option<&[&str]>, app: &App) -> [Result<AppCheck, WhyNot>; 2] {
        judged_all(list, slice::from_ref(app))
    }

    fn judged_all(list: Option<&[&str]>, apps: &[App]) -> [Result<AppCheck, WhyNot>; 2] {
        let dir = tempfile::tempdir().unwrap();
        let list: Option<Vec<String>> = list.map(|l| l.iter().map(|e| e.to_string()).collect());
        let peers = Peers::load(dir.path(), list.as_deref()).unwrap();
        let id = peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        send_every_copy(&peers, &id);
        ask_both(&peers, &id, apps)
    }

    fn ask_both(peers: &Peers, id: &PeerId, apps: &[App]) -> [Result<AppCheck, WhyNot>; 2] {
        [true, false].map(|by_hand| {
            let c = Outgoing {
                apps: apps.to_vec(),
                by_hand,
                ..clip("text/plain", "")
            };
            allowed(&peers.switches(id), &c)
        })
    }

    const CLEAR: [Result<AppCheck, WhyNot>; 2] = [Ok(AppCheck::Clear), Ok(AppCheck::Clear)];
    const LISTED: [Result<AppCheck, WhyNot>; 2] = [Err(WhyNot::App), Err(WhyNot::App)];
    const UNSURE: [Result<AppCheck, WhyNot>; 2] = [Ok(AppCheck::Unsure), Err(WhyNot::AppUnknown)];

    fn app(program: &str, path: &str) -> App {
        App {
            program: Some(program.to_string()),
            path: Some(path.to_string()),
        }
    }

    #[test]
    fn app_of_a_new_copy_is_judged_by_both_names() {
        let signal = app("Signal", "org.whispersystems.signal-desktop");
        for entry in ["Signal", "signal.app", "org.whispersystems.*"] {
            assert_eq!(judged(Some(&[entry]), &signal), LISTED, "{entry}");
        }
        assert_eq!(judged(Some(&["notes"]), &signal), CLEAR);

        let program = app("KeePass.exe", r"C:\Program Files\KeePass\KeePass.exe");
        let other = app("notepad.exe", r"C:\Windows\notepad.exe");
        assert_eq!(judged(Some(&["keepass"]), &program), LISTED);
        assert_eq!(judged(Some(&["keepass"]), &other), CLEAR);
        // Paths are of no use on macOS, where no app tells its own.
        let (inside, outside) = if cfg!(target_os = "macos") {
            (UNSURE, UNSURE)
        } else {
            (LISTED, CLEAR)
        };
        for entry in [r"C:\Program Files\KeePass", r"C:\Program Files\KeePass\*"] {
            assert_eq!(judged(Some(&[entry]), &program), inside, "{entry}");
            assert_eq!(judged(Some(&[entry]), &other), outside, "{entry}");
        }
        // A portable program can be in another place than when it was put on the list.
        for entry in [
            r"C:\Program Files\KeePass\KeePass.exe",
            r"E:\Old\KeePass.exe",
        ] {
            assert_eq!(judged(Some(&[entry]), &program), LISTED, "{entry}");
            assert_eq!(judged(Some(&[entry]), &other), CLEAR, "{entry}");
        }
    }

    #[test]
    fn every_app_of_a_new_copy_counts() {
        let signal = app("Signal", "org.whispersystems.signal-desktop");
        let helper = app("helper", "com.example.helper");
        let notes = app("Notes", "com.apple.Notes");
        let all = |apps: &[&App]| {
            let apps: Vec<App> = apps.iter().copied().cloned().collect();
            judged_all(Some(&["Signal"]), &apps)
        };
        let nobody = App::default();
        for apps in [
            [&signal, &notes],
            [&helper, &signal],
            [&nobody, &signal],
            [&signal, &nobody],
        ] {
            assert_eq!(all(&apps), LISTED);
        }
        assert_eq!(all(&[&helper, &notes]), CLEAR);
        assert_eq!(all(&[&notes, &nobody]), UNSURE);
        assert_eq!(all(&[]), UNSURE);
        assert_eq!(judged_all(Some(&[]), &[]), CLEAR);
    }

    #[test]
    fn app_from_the_history_is_unsure_in_doubt() {
        let mac = app_in_history(Some("org.whispersystems.signal-desktop"));
        for entry in ["signal-desktop", "org.whispersystems.signal-desktop"] {
            assert_eq!(judged(Some(&[entry]), &mac), LISTED, "{entry}");
        }
        assert_eq!(judged(Some(&["org.keepassxc.keepassxc"]), &mac), CLEAR);
        assert_eq!(judged(Some(&["Signal"]), &mac), UNSURE);

        let windows = app_in_history(Some("KeePassXC.exe"));
        let other = app_in_history(Some("notes.exe"));
        // Without a path, one to a program counts by the name at its end.
        for entry in [
            "keepassxc",
            "KeePassXC.exe",
            r"C:\Apps\KeePassXC.exe",
            "\"D:\\KeePassXC.exe\"",
        ] {
            assert_eq!(judged(Some(&[entry]), &windows), LISTED, "{entry}");
            assert_eq!(judged(Some(&[entry]), &other), CLEAR, "{entry}");
        }
        for entry in [
            r"C:\Apps\KeePass",
            r"C:\Apps\KeePass\*",
            r"C:\Apps\*.exe",
            "D:\\",
        ] {
            assert_eq!(judged(Some(&[entry]), &other), UNSURE, "{entry}");
        }

        // Not every program ends in `.exe`.
        let setup = app_in_history(Some("setup.tmp"));
        for entry in [r"C:\Setup", r"C:\Setup\setup.tmp"] {
            assert_eq!(judged(Some(&[entry]), &setup), UNSURE, "{entry}");
        }

        for nobody in [None, Some("")] {
            let nobody = app_in_history(nobody);
            assert_eq!(judged(Some(&["keepass"]), &nobody), UNSURE);
            assert_eq!(judged(Some(&[]), &nobody), CLEAR);
        }
    }

    #[test]
    fn entry_that_cannot_be_used_makes_every_app_unsure() {
        let notes = app("notes.exe", r"C:\Apps\notes.exe");
        for entry in ["\"\"", "keepass.exe --hidden"] {
            assert_eq!(judged(Some(&["signal", entry]), &notes), UNSURE, "{entry}");
            assert_eq!(judged(Some(&["notes", entry]), &notes), LISTED, "{entry}");
        }
    }

    #[test]
    fn list_that_was_not_read_whole_lets_nothing_go_by_itself() {
        let (notes, keepass) = (app("notes", "org.notes"), app("KeePass", "org.keepass"));
        assert_eq!(judged(None, &notes), UNSURE);
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&["keepass".to_string()])).unwrap();
        let id = peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        send_every_copy(&peers, &id);
        let ask = |app: &App| ask_both(&peers, &id, slice::from_ref(app));
        assert_eq!(ask(&notes), CLEAR);
        peers.set_never_send(None);
        assert_eq!(ask(&notes), UNSURE);
        // Nobody has taken it off the list.
        assert_eq!(ask(&keepass), LISTED);
        peers.set_never_send(Some(&[]));
        assert_eq!(ask(&keepass), CLEAR);
    }

    #[test]
    fn received_clip_is_not_sent_back() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&["keepass".to_string()])).unwrap();
        let id = peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        send_every_copy(&peers, &id);
        let ask = |by_hand, apps: Vec<App>| {
            let c = Outgoing {
                apps,
                received: true,
                by_hand,
                ..clip("text/plain", "")
            };
            allowed(&peers.switches(&id), &c)
        };
        for nobody in [vec![], vec![App::default()]] {
            assert_eq!(ask(false, nobody.clone()), Err(WhyNot::Received));
            assert_eq!(ask(true, nobody), Ok(AppCheck::Clear));
        }
        let keepass = app("KeePass.exe", r"C:\Apps\KeePass.exe");
        assert_eq!(ask(true, vec![keepass]), Err(WhyNot::App));
    }

    /// A drive that others can read gets no key, and one that has a key already is not used.
    #[cfg(any(windows, target_os = "macos"))]
    fn check_refused(dir: &Path) {
        let refused = || {
            let err = Peers::load(dir, Some(&[])).err().unwrap();
            assert_eq!(err.kind(), io::ErrorKind::Unsupported);
            err.to_string()
        };
        assert!(!refused().contains(KEY_FILE));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
        fs::write(dir.join(KEY_FILE), [1; 32]).unwrap();
        assert!(refused().contains("move sync.key and peers.toml out"));
        fs::remove_file(dir.join(KEY_FILE)).unwrap();
    }

    // The drive that Windows starts from can keep files private, so no path may be taken for one
    // that is there.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a drive with exFAT, and its path in HOARDLING_EXFAT"]
    fn drive_without_access_lists_gets_no_key() {
        let drive = std::env::var("HOARDLING_EXFAT").unwrap();
        let dir = tempfile::tempdir_in(drive).unwrap();
        check_refused(&dir.path().join("full"));
        let elsewhere = tempfile::tempdir().unwrap();
        let link = elsewhere.path().join("link");
        std::os::windows::fs::symlink_dir(dir.path(), &link).unwrap();
        check_refused(&link.join("linked"));
        let before = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir.path()).unwrap();
        check_refused(Path::new("relative"));
        std::env::set_current_dir(before).unwrap();
        assert!(dir.path().join("relative").is_dir());
    }

    /// A drive in a file, which is gone again at the end of the test.
    #[cfg(target_os = "macos")]
    pub(crate) struct Image(tempfile::TempDir);

    #[cfg(target_os = "macos")]
    impl Image {
        pub(crate) fn new(format: &str, owners: &str) -> Image {
            let image = Image(tempfile::tempdir().unwrap());
            let file = image.0.path().join("drive.dmg");
            let drive = image.path();
            fs::create_dir(&drive).unwrap();
            let (file, drive) = (file.to_str().unwrap(), drive.to_str().unwrap());
            hdiutil(&[
                "create", "-size", "20m", "-volname", "drive", "-fs", format, file,
            ]);
            hdiutil(&[
                "attach",
                "-nobrowse",
                "-owners",
                owners,
                "-mountpoint",
                drive,
                file,
            ]);
            image
        }

        pub(crate) fn path(&self) -> std::path::PathBuf {
            self.0.path().join("drive")
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for Image {
        fn drop(&mut self) {
            let _ = std::process::Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(self.path())
                .output();
        }
    }

    #[cfg(target_os = "macos")]
    fn hdiutil(args: &[&str]) {
        let mut why = String::new();
        // The system looks into every new drive, and is in the way now and then.
        for _ in 0..5 {
            let out = std::process::Command::new("hdiutil").args(args).output();
            let out = out.unwrap();
            if out.status.success() {
                return;
            }
            why = String::from_utf8_lossy(&out.stderr).into_owned();
            thread::sleep(std::time::Duration::from_secs(1));
        }
        panic!("hdiutil {}: {why}", args[0]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn drive_that_ignores_owners_gets_no_key() {
        for format in ["APFS", "ExFAT"] {
            let drive = Image::new(format, "off");
            check_refused(&drive.path().join("data"));
            let link = drive.0.path().join("link");
            std::os::unix::fs::symlink(drive.path(), &link).unwrap();
            check_refused(&link.join("linked"));
        }
        let drive = Image::new("APFS", "on");
        Peers::load(&drive.path().join("data"), Some(&[])).unwrap();
        assert!(drive.path().join("data").join(KEY_FILE).exists());
    }

    // With a file that is half read, a save would drop the other half.
    #[test]
    fn damaged_list_is_an_error_and_stays_as_it_is() {
        assert!(problem("this is [not toml").starts_with(FILE));
        let good = format!(
            "[[machine]]\nname = \"a\"\nkey = \"{}\"\naddress = \"10.0.0.1:1\"\n",
            PeerId([7; 32])
        );
        for (old, new, named) in [
            ("name", "nom", "name"),
            ("07", "0g", "key"),
            ("0707", "07", "key"),
            ("10.0.0.1:1", "10.0.0.1", "address"),
            ("[[machine]]", "[[machine]]\nsend = \"text\"", "send"),
            ("[[machine]]", "[[machine]]\nreceive = [\"all\"]", "receive"),
            ("[[machine]]", "[[machine]]\nevery_copy = 1", "every_copy"),
        ] {
            let text = good.replacen(old, new, 1);
            let why = problem(&format!("{good}{text}"));
            assert!(why.contains("machine 2"), "{why}");
            assert!(why.contains(&format!("`{named}`")), "{why}");
            assert!(!why.contains("10.0.0.1"), "{why}");
        }
        problem("machine = 3\n");
    }

    #[test]
    fn missing_switches_allow_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!(
            "[[machine]]\nname = \"a\"\nkey = \"{}\"\naddress = \"10.0.0.1:1\"\n",
            PeerId([7; 32])
        );
        Peers::load(dir.path(), Some(&[])).unwrap();
        fs::write(dir.path().join(FILE), text).unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        assert_eq!(peers.list()[0].switches, Switches::default());
    }

    #[test]
    fn damaged_key_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(KEY_FILE), b"short").unwrap();
        let err = Peers::load(dir.path(), Some(&[])).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(dir.path().join(KEY_FILE)).unwrap(), b"short");
    }

    // An elevated Hoardling could be led to a file that only administrators may change.
    #[test]
    fn a_link_in_place_of_the_key_is_refused_and_what_it_leads_to_stays() {
        use crate::data_folder::tests::of;
        use hoardling_sys::volume::Access;
        let dir = tempfile::tempdir().unwrap();
        let (data, other) = (dir.path().join("data"), dir.path().join("other"));
        fs::create_dir(&data).unwrap();
        fs::write(&other, [1; 32]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, data.join(KEY_FILE)).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&other, data.join(KEY_FILE)).unwrap();
        #[cfg(windows)]
        icacls(&other, &["/grant", "*S-1-1-0:F"]);
        let err = Peers::load(&data, Some(&[])).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(
            err.to_string()
                .contains("sync.key cannot be used: it is a link"),
            "{err}"
        );
        assert_eq!(of(&other), Access::Open);
    }

    // A new key would drop every pairing without a word.
    #[test]
    fn missing_key_is_an_error_once_there_are_machines() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        peers.save(dir.path()).unwrap();
        fs::remove_file(dir.path().join(KEY_FILE)).unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        peers.save(dir.path()).unwrap();
        fs::remove_file(dir.path().join(KEY_FILE)).unwrap();
        let err = Peers::load(dir.path(), Some(&[])).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains(KEY_FILE), "{err}");
        assert!(!dir.path().join(KEY_FILE).exists());
    }

    #[test]
    fn two_saves_at_once_both_work() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        thread::scope(|s| {
            for n in 0..2 {
                let (peers, dir) = (&peers, dir.path());
                s.spawn(move || {
                    for i in 0..50 {
                        peers.add(peer("laptop", 2 * i + n), address("10.0.0.1:1"));
                        peers.save(dir).unwrap();
                    }
                });
            }
        });
        // Whichever save came last, it holds what both threads added.
        assert_eq!(
            Peers::load(dir.path(), Some(&[])).unwrap().list().len(),
            100
        );
    }

    #[test]
    fn private_key_is_not_in_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        peers.add(peer("laptop", 7), address("192.168.1.5:4000"));
        peers.save(dir.path()).unwrap();
        let key = fs::read(dir.path().join(KEY_FILE)).unwrap();
        assert_eq!(key, peers.identity().to_bytes());
        let hex = PeerId(key.try_into().unwrap()).to_string();
        let text = fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(!text.contains(&hex));
        let mut names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, [FILE, KEY_FILE]);
    }

    #[cfg(unix)]
    #[test]
    fn key_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        Peers::load(dir.path(), Some(&[])).unwrap();
        assert_eq!(mode(), 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        Peers::load(dir.path(), Some(&[])).unwrap();
        assert_eq!(mode(), 0o600);
    }

    #[cfg(windows)]
    pub(crate) fn icacls(path: &Path, more: &[&str]) -> String {
        let out = std::process::Command::new("icacls")
            .arg(path)
            .args(more)
            .output();
        String::from_utf8_lossy(&out.unwrap().stdout).into_owned()
    }

    /// How many entries the access list has, and the list as text.
    #[cfg(windows)]
    pub(crate) fn entries(path: &Path) -> (usize, String) {
        let shown = icacls(path, &[]);
        // One line for each entry, then an empty one and a summary.
        let count = shown.lines().take_while(|l| !l.trim().is_empty()).count();
        (count, shown)
    }

    #[cfg(windows)]
    #[test]
    fn key_file_is_private() {
        let dir = tempfile::tempdir().unwrap();
        icacls(dir.path(), &["/grant", "*S-1-1-0:(OI)(CI)R"]);
        let path = dir.path().join(KEY_FILE);
        Peers::load(dir.path(), Some(&[])).unwrap();
        let user = std::env::var("USERNAME").unwrap().to_lowercase();
        let check = || {
            let (count, shown) = entries(&path);
            assert_eq!(count, 1, "{shown}");
            assert!(
                shown.to_lowercase().contains(&format!("{user}:(f)")),
                "{shown}"
            );
        };
        check();

        let key = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, key).unwrap();
        assert!(entries(&path).0 > 1);
        Peers::load(dir.path(), Some(&[])).unwrap();
        check();
    }
}

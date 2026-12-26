//! What the sync screen shows, without a window.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    time::{Duration, SystemTime},
};

use hoardling_core::{App, Capture, Kind, Origin};
use hoardling_sync::SyncError;

use crate::{
    lang::Lang,
    peers::{
        AppCheck, Kinds, Machine, Outgoing, PeerId, Peers, Switches, WhyNot, fold, may_go,
        plain_name, unlike,
    },
    sync_net::{PORT, PairError, Refusal, SendError, is_local},
};

/// A table of one sentence for each value of an error. A new value does not compile until it has a
/// row here, and the test then asks for a sentence that no other value has. An empty key stands
/// for a value whose sentence comes from what it holds.
macro_rules! sentences {
    ($key:ident, $all:ident, $type:ty { $($pattern:pat => $sample:expr => $name:literal,)* }) => {
        fn $key(value: &$type) -> &'static str {
            match value {
                $($pattern => $name,)*
            }
        }

        #[cfg(test)]
        fn $all() -> Vec<($type, &'static str)> {
            vec![$(($sample, $name),)*]
        }
    };
}

sentences!(send_key, send_keys, SendError {
    SendError::NotAllowed(_) => SendError::NotAllowed(WhyNot::Wipe) => "",
    SendError::NotFound => SendError::NotFound => "sync.send.not-found",
    SendError::Refused => SendError::Refused => "sync.send.refused",
    SendError::NoAnswer => SendError::NoAnswer => "sync.send.no-answer",
    SendError::WrongKey => SendError::WrongKey => "sync.send.wrong-key",
    SendError::Cancelled => SendError::Cancelled => "sync.send.cancelled",
    SendError::CutOff => SendError::CutOff => "sync.send.cut-off",
});

sentences!(why_key, why_keys, WhyNot {
    WhyNot::NotPaired => WhyNot::NotPaired => "sync.why.not-paired",
    WhyNot::Kind(Kind::Other) => WhyNot::Kind(Kind::Other) => "sync.why.no-kind",
    WhyNot::Kind(Kind::Text) => WhyNot::Kind(Kind::Text) => "sync.why.kind-off-text",
    WhyNot::Kind(Kind::Image) => WhyNot::Kind(Kind::Image) => "sync.why.kind-off-images",
    WhyNot::Kind(Kind::Files) => WhyNot::Kind(Kind::Files) => "sync.why.kind-off-files",
    WhyNot::App => WhyNot::App => "sync.why.app",
    WhyNot::AppUnknown => WhyNot::AppUnknown => "sync.why.app-unknown",
    WhyNot::Received => WhyNot::Received => "sync.why.received",
    WhyNot::OnlyByHand => WhyNot::OnlyByHand => "sync.why.only-by-hand",
    WhyNot::Wipe => WhyNot::Wipe => "sync.why.wipe",
    WhyNot::PublicAddress => WhyNot::PublicAddress => "sync.why.public-address",
    WhyNot::TooLarge => WhyNot::TooLarge => "sync.why.too-large",
    WhyNot::TooManyFiles => WhyNot::TooManyFiles => "sync.why.too-many-files",
    WhyNot::FileKind => WhyNot::FileKind => "sync.why.file-kind",
    WhyNot::Unreadable => WhyNot::Unreadable => "sync.why.unreadable",
    WhyNot::Elevated => WhyNot::Elevated => "note.admin-sync",
});

sentences!(refusal_key, refusal_keys, Refusal {
    Refusal::KindOff(Kind::Text) => Refusal::KindOff(Kind::Text) => "sync.refusal.kind-off-text",
    Refusal::KindOff(Kind::Image) => Refusal::KindOff(Kind::Image) => "sync.refusal.kind-off-images",
    Refusal::KindOff(Kind::Files) => Refusal::KindOff(Kind::Files) => "sync.refusal.kind-off-files",
    Refusal::KindOff(Kind::Other) => Refusal::KindOff(Kind::Other) => "sync.refusal.kind-off-other",
    Refusal::FileKind => Refusal::FileKind => "sync.refusal.file-kind",
    Refusal::FolderFull => Refusal::FolderFull => "sync.refusal.folder-full",
    Refusal::DriveFull => Refusal::DriveFull => "sync.refusal.drive-full",
    Refusal::NoMark => Refusal::NoMark => "sync.refusal.no-mark",
    Refusal::Link => Refusal::Link => "sync.refusal.link",
    Refusal::NotPrivate => Refusal::NotPrivate => "sync.refusal.not-private",
    Refusal::NotSaved => Refusal::NotSaved => "sync.refusal.not-saved",
});

sentences!(pair_net_key, pair_net_keys, SendError {
    SendError::NotAllowed(_) => SendError::NotAllowed(WhyNot::PublicAddress) => "",
    SendError::NotFound => SendError::NotFound => "sync.pair.not-found",
    SendError::Refused => SendError::Refused => "sync.pair.refused",
    SendError::NoAnswer => SendError::NoAnswer => "sync.pair.no-answer",
    SendError::WrongKey => SendError::WrongKey => "sync.pair.wrong-key",
    SendError::Cancelled => SendError::Cancelled => "sync.pair.cancelled",
    SendError::CutOff => SendError::CutOff => "sync.pair.cut-off",
});

sentences!(pair_sync_key, pair_sync_keys, SyncError {
    SyncError::Io(_) => SyncError::Io(std::io::ErrorKind::Other.into()) => "sync.pair.io",
    SyncError::TimedOut => SyncError::TimedOut => "sync.pair.timed-out",
    SyncError::Closed => SyncError::Closed => "sync.pair.closed",
    SyncError::BadCode => SyncError::BadCode => "sync.pair.bad-code",
    SyncError::SpentCode => SyncError::SpentCode => "sync.pair.spent-code",
    SyncError::WrongCode => SyncError::WrongCode => "sync.pair.wrong-code",
    SyncError::BadName => SyncError::BadName => "sync.pair.bad-name",
    SyncError::Version => SyncError::Version => "sync.pair.version",
    SyncError::UnknownPeer => SyncError::UnknownPeer => "sync.pair.unknown-peer",
    SyncError::TooLarge => SyncError::TooLarge => "sync.pair.too-large",
    SyncError::Refused => SyncError::Refused => "sync.pair.turned-down",
    SyncError::Rejected => SyncError::Rejected => "sync.pair.rejected",
});

/// Why a clip did not arrive and what to do about it.
pub fn send_error(lang: &Lang, error: &SendError) -> String {
    match error {
        SendError::NotAllowed(why) => why_not(lang, *why),
        _ => lang.say(send_key(error), &[("port", &PORT.to_string())]),
    }
}

/// Why a clip stays on this computer and what to do about it.
pub fn why_not(lang: &Lang, why: WhyNot) -> String {
    lang.say(why_key(&why), &[])
}

/// Why files from another machine were not kept and what to do about it.
pub fn refusal(lang: &Lang, refused: Refusal) -> String {
    lang.say(refusal_key(&refused), &[])
}

pub fn pair_error(lang: &Lang, error: &PairError) -> String {
    match error {
        PairError::Net(SendError::NotAllowed(why)) => why_not(lang, *why),
        PairError::Net(e) => lang.say(pair_net_key(e), &[]),
        PairError::Sync(e) => lang.say(pair_sync_key(e), &[]),
    }
}

/// The name another computer gave itself, made fit to stand in a sentence.
pub fn clean_name(lang: &Lang, name: &str) -> String {
    plain_name(name).unwrap_or_else(|| lang.say("sync.nameless", &[]))
}

pub fn name_of(lang: &Lang, peers: &Peers, id: &PeerId) -> Option<String> {
    let mut all = named(lang, peers).into_iter();
    all.find(|(machine, _)| machine.id == *id)
        .map(|(_, name)| name)
}

/// The other machines in the order they were paired, each under a name no other one has here.
/// A machine that was set up anew has a new key, and so is a second one under the old name.
fn named(lang: &Lang, peers: &Peers) -> Vec<(Machine, String)> {
    let mut all: Vec<(Machine, String)> = Vec::new();
    for machine in others(peers) {
        let base = clean_name(lang, &machine.name);
        let name = unlike(&base, |name| all.iter().any(|(_, t)| fold(t) == fold(name)));
        all.push((machine, name));
    }
    all
}

/// When each machine was last reached, and what has been said about it since. It lasts as long
/// as the program runs.
#[derive(Default)]
pub struct Reach(HashMap<PeerId, Seen>);

#[derive(Default)]
struct Seen {
    at: Option<SystemTime>,
    last_failed: bool,
    /// The causes that have been said. A refusal counts for the kind of its clip only, since a
    /// switch over there may be the cause.
    failed: Vec<(SendError, Option<Kind>)>,
    /// The reasons for files and clips from there that have been said, and when.
    refused: Vec<(Refusal, SystemTime)>,
    too_large: Option<SystemTime>,
    /// Why clips of a kind do not arrive there. Said or not, it is so until one does.
    not_sent: Vec<(Kind, SendError)>,
    /// Why the last clip of a kind from there was not kept, and when.
    not_kept: Vec<(Refusal, SystemTime)>,
}

/// After this long the same refusal is news again, since the person may have tried a remedy.
const AGAIN: Duration = Duration::from_secs(60);

/// What is refused here may not be sent from there any more, or would be kept now, and nothing would
/// tell. So that is no fault after this long without another clip of its kind.
const FORGET: Duration = Duration::from_secs(24 * 60 * 60);

/// Clips that do not get to another computer or from it.
// Has no `Debug`, because it holds a name.
#[derive(Clone)]
pub struct Fault {
    /// Stays the same as long as it is about the same thing. No name is in it.
    pub id: String,
    pub sentence: String,
}

fn not_reached(lang: &Lang, name: &str, error: &SendError) -> String {
    let what = lang.say("sync.notice.not-reached", &[("name", name)]);
    format!("{what} {}", send_error(lang, error))
}

fn not_kept(lang: &Lang, name: &str, why: Refusal) -> String {
    let what = match why {
        Refusal::KindOff(_) => "sync.notice.kind-off",
        _ => "sync.notice.refused",
    };
    let what = lang.say(what, &[("name", name)]);
    format!("{what} {}", refusal(lang, why))
}

/// What was refused. Only files are refused for anything else than their kind.
fn refused_kind(why: Refusal) -> Kind {
    match why {
        Refusal::KindOff(kind) => kind,
        _ => Kind::Files,
    }
}

fn lately(told: SystemTime, now: SystemTime) -> bool {
    matches!(now.duration_since(told), Ok(age) if age <= AGAIN)
}

impl Reach {
    /// Takes the result of a send and gives what the footer should say: once for each cause
    /// until a clip has arrived there, and for a refusal until one of the same kind has.
    pub fn sent(
        &mut self,
        lang: &Lang,
        peers: &Peers,
        id: &PeerId,
        kind: Kind,
        result: &Result<(), SendError>,
        now: SystemTime,
    ) -> Option<String> {
        // Nothing was tried, or the user stopped it.
        if let Err(SendError::NotAllowed(_) | SendError::Cancelled) = result {
            return None;
        }
        let seen = self.0.entry(*id).or_default();
        // This says more about the way there than anything before. Only a refusal is about its kind,
        // and lasts until there is another answer about that.
        let is_answer = matches!(result, Ok(()) | Err(SendError::Refused));
        seen.not_sent
            .retain(|(of, error)| *error == SendError::Refused && !(is_answer && *of == kind));
        let error = match result {
            Ok(()) => {
                seen.at = Some(now);
                seen.last_failed = false;
                seen.failed
                    .retain(|(_, of)| of.is_some_and(|of| of != kind));
                return None;
            }
            Err(error) => *error,
        };
        seen.not_sent.push((kind, error));
        seen.last_failed = true;
        let told = (error, (error == SendError::Refused).then_some(kind));
        if seen.failed.contains(&told) {
            return None;
        }
        seen.failed.push(told);
        Some(not_reached(lang, &name_of(lang, peers, id)?, &error))
    }

    /// Takes the kind of a clip that came from a machine, or why it was not kept, and gives what
    /// the footer should say. It does not say that our clips arrive there, since a firewall can
    /// block one direction only.
    pub fn received(
        &mut self,
        lang: &Lang,
        peers: &Peers,
        id: &PeerId,
        got: Result<Kind, Refusal>,
        now: SystemTime,
    ) -> Option<String> {
        self.reached(*id, now);
        let seen = self.0.entry(*id).or_default();
        let kind = got.unwrap_or_else(refused_kind);
        seen.not_kept.retain(|(why, _)| refused_kind(*why) != kind);
        let why = got.err()?;
        seen.not_kept.push((why, now));
        match seen.refused.iter_mut().find(|(said, _)| *said == why) {
            // A switch stays as it is until somebody changes it.
            Some(_) if matches!(why, Refusal::KindOff(_)) => return None,
            Some((_, at)) if lately(*at, now) => return None,
            Some((_, at)) => *at = now,
            None => seen.refused.push((why, now)),
        }
        Some(not_kept(lang, &name_of(lang, peers, id)?, why))
    }

    /// What does not work now, for the status screen, whether it was said before or not. Ask at each
    /// fill, so that the words are in the language of that moment.
    pub fn faults(&self, lang: &Lang, peers: &Peers, now: SystemTime) -> Vec<Fault> {
        let mut faults: Vec<Fault> = Vec::new();
        for (machine, name) in named(lang, peers) {
            let Some(seen) = self.0.get(&machine.id) else {
                continue;
            };
            let mut add = |about: &str, sentence| {
                let id = format!("{} {about}", machine.id);
                // Two kinds are refused there in the same words.
                if !faults.iter().any(|fault| fault.id == id) {
                    faults.push(Fault { id, sentence });
                }
            };
            for (_, error) in &seen.not_sent {
                let about = match error {
                    SendError::Refused => "refused",
                    _ => "unreached",
                };
                add(about, not_reached(lang, &name, error));
            }
            for (why, at) in &seen.not_kept {
                let is_old = now.duration_since(*at).is_ok_and(|age| age > FORGET);
                if !is_old {
                    let about = format!("{:?}", refused_kind(*why));
                    add(&about, not_kept(lang, &name, *why));
                }
            }
        }
        faults
    }

    /// The history here did not take a clip that the sender was told had arrived.
    pub fn too_large(
        &mut self,
        lang: &Lang,
        peers: &Peers,
        id: &PeerId,
        now: SystemTime,
    ) -> Option<String> {
        let seen = self.0.entry(*id).or_default();
        if seen.too_large.is_some_and(|at| lately(at, now)) {
            return None;
        }
        seen.too_large = Some(now);
        let name = name_of(lang, peers, id)?;
        Some(lang.say("sync.notice.too-large", &[("name", &name)]))
    }

    /// Has to be called with the switches from before and after every change of them. A kind that
    /// is turned on again is news again if it is refused.
    pub fn switched(&mut self, id: &PeerId, before: &Switches, after: &Switches) {
        let Some(seen) = self.0.get_mut(id) else {
            return;
        };
        let turned_on =
            |before: Kinds, after: Kinds, kind| after.holds(kind) && !before.holds(kind);
        seen.failed
            .retain(|(_, of)| !of.is_some_and(|of| turned_on(before.send, after.send, of)));
        seen.refused.retain(|(why, _)| {
            !matches!(why, Refusal::KindOff(kind) if turned_on(before.receive, after.receive, *kind))
        });
        // The last clip of a kind means nothing for one that is not sent any more, or that may get
        // through now.
        let same = |before: Kinds, after: Kinds, kind| after.holds(kind) == before.holds(kind);
        seen.not_sent.retain(|(of, error)| {
            after.send != Kinds::default()
                && (*error != SendError::Refused || same(before.send, after.send, *of))
        });
        seen.not_kept
            .retain(|(why, _)| same(before.receive, after.receive, refused_kind(*why)));
    }

    /// After pairing, when the two have just talked to each other.
    pub fn paired(&mut self, id: &PeerId, now: SystemTime) {
        self.forget(id);
        self.reached(*id, now);
    }

    /// Has to be called when a machine is removed.
    pub fn forget(&mut self, id: &PeerId) {
        self.0.remove(id);
    }

    pub fn last(&self, id: &PeerId) -> Option<SystemTime> {
        self.0.get(id)?.at
    }

    fn reached(&mut self, id: PeerId, now: SystemTime) {
        self.0.entry(id).or_default().at = Some(now);
    }
}

/// One paired machine as the list shows it.
pub struct Row {
    pub id: PeerId,
    pub name: String,
    pub sends: String,
    /// What a person could believe arrives there, but does not.
    pub not_sent: Option<String>,
    pub accepts: String,
    pub not_accepted: Option<String>,
    /// Missing if nothing is sent there at all.
    pub every_copy: Option<String>,
    pub reached: String,
}

/// The paired machines, without this computer.
pub fn machines(lang: &Lang, peers: &Peers, reach: &Reach, now: SystemTime) -> Vec<Row> {
    named(lang, peers)
        .into_iter()
        .map(|(machine, name)| {
            let switches = &machine.switches;
            let (sends, not_sent) = in_words(lang, switches.send, "sends", "not-sent");
            let (accepts, not_accepted) =
                in_words(lang, switches.receive, "accepts", "not-accepted");
            let every_copy = (switches.send != Kinds::default()).then(|| {
                let key = if switches.every_copy {
                    "sync.list.every-copy"
                } else {
                    "sync.list.by-hand"
                };
                lang.say(key, &[])
            });
            Row {
                id: machine.id,
                name,
                sends,
                not_sent,
                accepts,
                not_accepted,
                every_copy,
                reached: match reach.0.get(&machine.id) {
                    Some(seen) if seen.last_failed => lang.say("sync.list.unreached", &[]),
                    _ => reached(lang, reach.last(&machine.id), now),
                },
            }
        })
        .collect()
}

fn others(peers: &Peers) -> impl Iterator<Item = Machine> {
    let me = peers.identity().public();
    let machines = peers.list().into_iter();
    machines.filter(move |machine| machine.peer().public != me)
}

/// What passes in one direction, and what does not if something does.
fn in_words(lang: &Lang, kinds: Kinds, some: &str, rest: &str) -> (String, Option<String>) {
    let all = [
        (kinds.text, "sync.kind.text"),
        (kinds.images, "sync.kind.images"),
        (kinds.files, "sync.kind.files"),
    ];
    let listed = |wanted: bool| {
        let words: Vec<String> = all
            .iter()
            .filter(|(on, _)| *on == wanted)
            .map(|(_, key)| lang.say(key, &[]))
            .collect();
        let (last, before) = words.split_last()?;
        Some(if before.is_empty() {
            last.clone()
        } else {
            let before = before.join(", ");
            lang.say("sync.and", &[("first", &before), ("last", last)])
        })
    };
    let say = |key: &str, kinds: &str| lang.say(&format!("sync.list.{key}"), &[("kinds", kinds)]);
    match listed(true) {
        Some(on) => (say(some, &on), listed(false).map(|off| say(rest, &off))),
        None => (say(&format!("{some}-nothing"), ""), None),
    }
}

fn reached(lang: &Lang, last: Option<SystemTime>, now: SystemTime) -> String {
    let Some(last) = last else {
        return lang.say("sync.list.never-reached", &[]);
    };
    let minutes = now.duration_since(last).unwrap_or_default().as_secs() / 60;
    match minutes {
        0 => lang.say("sync.list.reached-now", &[]),
        1..60 => lang.count("sync.list.minutes", minutes, &[]),
        60..1440 => lang.count("sync.list.hours", minutes / 60, &[]),
        _ => lang.count("sync.list.days", minutes / 1440, &[]),
    }
}

/// The button under a notice about files that were not kept, for where the folder can help.
pub fn open_folder_button(lang: &Lang, refused: Refusal) -> Option<String> {
    let in_the_folder = match refused {
        Refusal::FolderFull | Refusal::DriveFull | Refusal::NotSaved => true,
        Refusal::KindOff(_)
        | Refusal::FileKind
        | Refusal::NoMark
        | Refusal::Link
        | Refusal::NotPrivate => false,
    };
    in_the_folder.then(|| lang.say("sync.button.open-folder", &[]))
}

/// The showing side, once somebody has connected. The code is of no more use then, and nobody
/// knows yet who it is.
pub fn connected_step(lang: &Lang) -> PairStep {
    PairStep::Waiting(lang.say("sync.step.connected", &[]))
}

/// Where the preview says a received clip came from.
pub fn received_from(lang: &Lang, peers: &Peers, id: &PeerId) -> String {
    match name_of(lang, peers, id) {
        Some(name) => lang.say("sync.from.machine", &[("name", &name)]),
        None => lang.say("sync.from.forgotten", &[]),
    }
}

/// After a `Peers::save` that did not work.
pub fn save_failed(lang: &Lang) -> String {
    lang.say("sync.notice.not-saved", &[])
}

/// What stands where the list would be.
pub fn no_machines(lang: &Lang) -> String {
    lang.say("sync.list.empty", &[])
}

/// What to ask before a machine is removed.
pub fn remove_question(lang: &Lang, peers: &Peers, id: &PeerId) -> Option<String> {
    let name = name_of(lang, peers, id)?;
    Some(lang.say("sync.remove.question", &[("name", &name)]))
}

/// What the list of `send-to` needs to know about one selected clip, so that nothing large has to
/// be read for it. Has no `Debug`, because it holds an app name.
pub struct Selected {
    pub kind: Kind,
    /// Every app it may come from: one for a clip from the history, none if that is not known.
    pub apps: Vec<App>,
    pub wipe: bool,
    /// It came from another computer.
    pub received: bool,
    /// It holds `image/png`.
    pub picture: bool,
}

/// One machine in the list of `send-to`.
pub struct Target {
    pub id: PeerId,
    pub name: String,
    /// The selected clips that can go there, by their place in the selection.
    pub goes: Vec<usize>,
    /// Why none of them can go there. Nothing has been sent.
    pub blocked: Option<String>,
    /// What of the selection will not arrive, if something of it does.
    pub left_out: Option<String>,
    /// Has to be shown before anything is sent there.
    pub warning: Option<String>,
}

/// The machines the clips could be sent to. Whether files can be read, and how large they are,
/// is only known once they are sent.
pub fn send_to(lang: &Lang, peers: &Peers, clips: &[Selected]) -> Vec<Target> {
    named(lang, peers)
        .into_iter()
        .map(|(machine, name)| target(lang, &machine, name, clips))
        .collect()
}

fn target(lang: &Lang, machine: &Machine, name: String, clips: &[Selected]) -> Target {
    let mut goes = Vec::new();
    let (mut reasons, mut pictures, mut unsure) = (Vec::new(), false, 0);
    for (at, clip) in clips.iter().enumerate() {
        match check(&machine.switches, clip) {
            Err(not) => {
                let reason = why_not(lang, not);
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
            Ok(app) => {
                goes.push(at);
                pictures |=
                    clip.kind == Kind::Text && clip.picture && !machine.switches.send.images;
                unsure += u64::from(app == AppCheck::Unsure);
            }
        }
    }
    let why = (!reasons.is_empty()).then(|| reasons.join(" "));
    let (blocked, skipped) = if goes.is_empty() {
        (why, None)
    } else {
        let total = clips.len().to_string();
        let count = (clips.len() - goes.len()) as u64;
        let skipped = why.map(|why| {
            let how_many = lang.count("sync.target.skipped", count, &[("total", &total)]);
            format!("{how_many} {why}")
        });
        (None, skipped)
    };
    let picture = pictures.then(|| {
        let key = match clips.len() {
            1 => "sync.target.no-picture",
            _ => "sync.target.no-pictures",
        };
        lang.say(key, &[])
    });
    let left_out: Vec<String> = skipped.into_iter().chain(picture).collect();
    let warning = (unsure > 0).then(|| match clips.len() {
        1 => lang.say("sync.target.unsure-clip", &[]),
        _ => lang.count("sync.target.unsure", unsure, &[]),
    });
    Target {
        id: machine.id,
        name,
        goes,
        blocked,
        left_out: (!left_out.is_empty()).then(|| left_out.join(" ")),
        warning,
    }
}

/// What `may_go` answers for a send by hand.
fn check(switches: &Switches, clip: &Selected) -> Result<AppCheck, WhyNot> {
    let outgoing = Outgoing {
        clip: Capture {
            formats: Vec::new(),
            source_app: None,
            at: 0,
            origin: Origin::default(),
        },
        apps: clip.apps.clone(),
        wipe: clip.wipe,
        received: clip.received,
        by_hand: true,
    };
    may_go(switches, clip.kind, &outgoing)
}

/// While clips are on their way.
pub fn sending(lang: &Lang, peers: &Peers, id: &PeerId) -> Option<String> {
    let name = name_of(lang, peers, id)?;
    Some(lang.say("sync.sending", &[("name", &name)]))
}

/// What to show when a send by hand has ended, with the first error if not all of them arrived.
/// Nothing is said about a machine that was forgotten meanwhile.
pub fn sent_by_hand(
    lang: &Lang,
    peers: &Peers,
    id: &PeerId,
    sent: u64,
    total: u64,
    error: Option<&SendError>,
) -> Option<String> {
    let name = name_of(lang, peers, id)?;
    let Some(error) = error else {
        return Some(lang.count("sync.received", sent, &[("name", &name)]));
    };
    let values = [("name", name.as_str()), ("sent", &sent.to_string())];
    let how_many = lang.count("sync.reached-part", total, &values);
    Some(format!("{how_many} {}", send_error(lang, error)))
}

/// The next clip for the same machine would end the same way, or the user wants no more.
pub fn stops_the_rest(error: &SendError) -> bool {
    matches!(
        error,
        SendError::NotFound | SendError::NoAnswer | SendError::Cancelled
    )
}

/// What the other machine needs, on the screen of the one that shows the code. Neither this nor
/// the two types below has `Debug`, because they hold the code, addresses and typed text.
#[derive(PartialEq, Eq)]
pub struct Offer {
    /// The likeliest one first.
    pub addresses: Vec<String>,
    pub port: String,
    pub code: String,
}

/// Where pairing stands. Before these, the joining side shows its form.
#[derive(PartialEq, Eq)]
pub enum PairStep {
    Offering { offer: Offer, hint: String },
    Waiting(String),
    Done(String),
    Failed(String),
}

pub fn offer_step(lang: &Lang, addresses: &[IpAddr], port: u16, code: &str) -> PairStep {
    if addresses.is_empty() {
        return PairStep::Failed(lang.say("sync.step.no-address", &[]));
    }
    let mut addresses = addresses.to_vec();
    addresses.sort_by_key(|&ip| unlikely(ip));
    let (first, second) = code.split_at_checked(4).unwrap_or((code, ""));
    let offer = Offer {
        addresses: addresses.iter().map(IpAddr::to_string).collect(),
        port: port.to_string(),
        code: format!("{first} {second}").trim().to_string(),
    };
    let hint = match offer.addresses.len() {
        1 => "sync.step.offering-one",
        _ => "sync.step.offering",
    };
    let hint = lang.say(hint, &[]);
    PairStep::Offering { offer, hint }
}

/// Home networks mostly use 192.168. The others are more often those of virtual machines, and
/// 169.254 is what a computer gives itself without a router.
fn unlikely(ip: IpAddr) -> u8 {
    match ip {
        IpAddr::V4(ip) => match ip.octets() {
            // VirtualBox and libvirt.
            [192, 168, 56 | 122, _] => 3,
            [192, 168, ..] => 0,
            [10, ..] => 1,
            [169, 254, ..] => 4,
            _ => 2,
        },
        IpAddr::V6(_) => 5,
    }
}

/// The joining side, from the moment `join_pair` is called.
pub fn waiting_step(lang: &Lang) -> PairStep {
    PairStep::Waiting(lang.say("sync.step.waiting", &[]))
}

/// What `offer_pair` or `join_pair` came to.
pub fn ended_step(lang: &Lang, peers: &Peers, result: &Result<PeerId, PairError>) -> PairStep {
    match result {
        Ok(id) => {
            // A portable copy takes its key along, and `others` leaves such a machine out.
            let me = peers.identity().public();
            if peers.find(id).is_some_and(|m| m.peer().public == me) {
                return PairStep::Failed(lang.say("sync.step.same-folder", &[]));
            }
            let name = name_of(lang, peers, id).unwrap_or_default();
            let mut done = lang.say("sync.step.done", &[("name", &name)]);
            let own = peers.find(id).map(|m| clean_name(lang, &m.name));
            let twice = others(peers)
                .filter(|m| Some(clean_name(lang, &m.name)) == own)
                .count()
                > 1;
            if twice {
                done = format!("{done} {}", lang.say("sync.step.same-name", &[]));
            }
            PairStep::Done(done)
        }
        Err(error) => PairStep::Failed(pair_error(lang, error)),
    }
}

pub fn offer_ended_step(
    lang: &Lang,
    peers: &Peers,
    result: &Result<PeerId, PairError>,
) -> PairStep {
    let key = match result {
        Ok(_) | Err(PairError::Net(_)) => return ended_step(lang, peers, result),
        // These say the same on both sides.
        Err(PairError::Sync(SyncError::Io(_) | SyncError::BadName)) => {
            return ended_step(lang, peers, result);
        }
        Err(PairError::Sync(SyncError::TimedOut)) => "sync.offer.timed-out",
        // Also what a port scan leaves behind.
        Err(PairError::Sync(SyncError::Closed)) => "sync.offer.closed",
        // Anybody on the network can connect, so nothing here may send the person after a fault
        // of the other computer.
        Err(PairError::Sync(_)) => "sync.offer.stranger",
    };
    PairStep::Failed(lang.say(key, &[]))
}

/// The offer was dropped because nobody used it in time.
pub fn expired_step(lang: &Lang) -> PairStep {
    PairStep::Failed(lang.say("sync.step.expired", &[]))
}

/// A field of the joining side while it is typed into.
#[derive(PartialEq, Eq)]
pub enum Typed<T> {
    /// Nothing is wrong yet.
    More,
    Wrong(String),
    Ready(T),
}

/// `own` are the addresses of this computer.
pub fn typed_address(lang: &Lang, text: &str, own: &[IpAddr]) -> Typed<Ipv4Addr> {
    let text = text.trim();
    let wrong = |key: &str| Typed::Wrong(lang.say(&format!("sync.typed.{key}"), &[]));
    match text.matches(':').count() {
        0 => {}
        1 => return wrong("port-in-address"),
        _ => return wrong("not-ipv4"),
    }
    if let Ok(ip) = text.parse::<Ipv4Addr>() {
        if ip.is_loopback() || own.contains(&IpAddr::V4(ip)) {
            return wrong("this-computer");
        }
        if !is_local(IpAddr::V4(ip)) {
            return wrong("public-address");
        }
        return Typed::Ready(ip);
    }
    let numbers: Vec<&str> = text.split('.').collect();
    let number_at_all = |n: &&str| n.parse::<u8>().is_ok() && n.bytes().all(|b| b.is_ascii_digit());
    if numbers.len() == 4
        && numbers.iter().all(number_at_all)
        && numbers.iter().any(|n| n.len() > 1 && n.starts_with('0'))
    {
        return wrong("leading-zeros");
    }
    // Only the last of up to four numbers may still be missing.
    let mut parts: Vec<&str> = text.split('.').collect();
    let count = parts.len();
    let last = parts.pop().unwrap_or_default();
    let number =
        |part: &&str| part.bytes().all(|b| b.is_ascii_digit()) && part.parse::<u8>().is_ok();
    let begun = count <= 4 && parts.iter().all(number) && (last.is_empty() || number(&last));
    // Four numbers that do not parse have a mistake in them.
    if begun && (count < 4 || last.is_empty()) {
        Typed::More
    } else {
        wrong("not-an-address")
    }
}

pub fn typed_port(lang: &Lang, text: &str) -> Typed<u16> {
    let text = text.trim();
    if text.is_empty() {
        return Typed::More;
    }
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    match text.parse() {
        Ok(port) if digits && port != 0 => Typed::Ready(port),
        _ => Typed::Wrong(lang.say("sync.typed.port", &[])),
    }
}

/// Spaces and hyphens may stand between the digits.
pub fn typed_code(lang: &Lang, text: &str) -> Typed<String> {
    let digits: String = text
        .chars()
        .filter(|&c| !c.is_whitespace() && c != '-')
        .collect();
    let wrong = |key: &str| Typed::Wrong(lang.say(key, &[]));
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return wrong("sync.typed.code-letters");
    }
    match digits.len() {
        0..8 => Typed::More,
        8 => Typed::Ready(digits),
        _ => wrong("sync.typed.code-long"),
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use hoardling_sync::Peer;

    use super::*;
    use crate::peers::{NAME_CHARS, app_in_history};

    fn lang(code: &str) -> Lang {
        Lang::new(code, &[])
    }

    #[test]
    fn every_error_has_its_own_sentence() {
        for code in ["en", "de"] {
            let lang = lang(code);
            let send = send_keys().into_iter().filter(|(_, key)| !key.is_empty());
            let mut all: Vec<String> = send.map(|(e, _)| send_error(&lang, &e)).collect();
            all.extend(why_keys().into_iter().map(|(e, _)| why_not(&lang, e)));
            all.extend(refusal_keys().into_iter().map(|(e, _)| refusal(&lang, e)));
            let pairing = pair_net_keys()
                .into_iter()
                .filter(|(_, key)| !key.is_empty());
            all.extend(pairing.map(|(e, _)| pair_error(&lang, &PairError::Net(e))));
            let protocol = pair_sync_keys().into_iter();
            all.extend(protocol.map(|(e, _)| pair_error(&lang, &PairError::Sync(e))));
            for (at, sentence) in all.iter().enumerate() {
                // A key that is not in the file comes back as itself.
                assert!(sentence.ends_with('.'), "{code}: {sentence}");
                assert!(!sentence.contains(['{', '}']), "{code}: {sentence}");
                assert!(!all[..at].contains(sentence), "{code}: twice: {sentence}");
            }
        }
    }

    /// A word that only the right sentence has, so that two cannot change places.
    #[rustfmt::skip]
    const WORDS: &[(&str, &str, &str)] = &[
        ("sync.send.not-found", "at its address", "unter seiner Adresse"),
        ("sync.send.refused", "as files are at first", "anfangs auch bei Dateien"),
        ("sync.send.no-answer", "did not answer", "nicht geantwortet"),
        ("sync.send.wrong-key", "may not be paired", "nicht mehr gekoppelt"),
        ("sync.send.cancelled", "Sending was cancelled", "Senden wurde abgebrochen"),
        ("sync.send.cut-off", "was lost", "Verbindung zum anderen Computer ist abgebrochen"),
        ("sync.why.not-paired", "no longer paired", "nicht mehr mit"),
        ("sync.why.no-kind", "none of them", "nichts davon"),
        ("sync.why.kind-off-text", "Sending text to the other computer is turned off here", "von Text an den anderen"),
        ("sync.why.kind-off-images", "Sending images", "von Bildern an den anderen"),
        ("sync.why.kind-off-files", "Sending files", "von Dateien an den anderen"),
        ("sync.why.app", "all its clips can be sent", "alle ihre Clips"),
        ("sync.why.app-unknown", "cannot tell", "nicht erkennen"),
        ("sync.why.received", "came from another computer", "kam von einem anderen"),
        ("sync.why.only-by-hand", "to the other computer only when you send", "nur dann an den anderen Computer"),
        ("sync.why.wipe", "stay on both computers", "auf beiden Computern bleiben"),
        ("sync.why.public-address", "address of the other computer is not on a local", "Adresse des anderen Computers"),
        ("sync.why.too-large", "64 MB", "64 MB"),
        ("sync.why.too-many-files", "1,000", "1.000"),
        ("sync.why.file-kind", "never sent", "nie gesendet"),
        ("sync.why.unreadable", "is gone", "nicht mehr da"),
        ("note.admin-sync", "as administrator", "als Administrator"),
        ("sync.refusal.kind-off-text", "A clip with text", "Ein Clip mit Text"),
        ("sync.refusal.kind-off-images", "Accepting images", "von Bildern"),
        ("sync.refusal.kind-off-files", "Accepting files", "von Dateien"),
        ("sync.refusal.kind-off-other", "without text, images or files", "ohne Text"),
        ("sync.refusal.file-kind", "never accepted", "nie angenommen"),
        ("sync.refusal.folder-full", "2 GB", "2 GB"),
        ("sync.refusal.drive-full", "is full", "ist voll"),
        ("sync.refusal.no-mark", "cannot mark", "kennzeichnen"),
        ("sync.refusal.link", "is a link", "eine Verknüpfung zu"),
        ("sync.refusal.not-private", "from other accounts", "vor anderen Konten"),
        ("sync.refusal.not-saved", "could not be saved", "nicht im Ordner"),
        ("sync.pair.not-found", "No computer can be reached", "kein Computer erreichbar"),
        ("sync.pair.refused", "Nothing is waiting", "wartet nichts"),
        ("sync.pair.no-answer", "may block", "sperrt"),
        ("sync.pair.wrong-key", "could not be verified. Start pairing again on both", "auf beiden Computern neu"),
        ("sync.pair.cancelled", "Pairing was cancelled", "Koppeln wurde abgebrochen"),
        ("sync.pair.cut-off", "lost during pairing", "beim Koppeln abgebrochen"),
        ("sync.pair.io", "connection failed", "fehlgeschlagen"),
        ("sync.pair.timed-out", "too long", "zu lange"),
        ("sync.pair.closed", "ended the connection", "Verbindung beendet"),
        ("sync.pair.bad-code", "eight digits", "acht Ziffern"),
        ("sync.pair.spent-code", "Get a new code on the other computer", "auf dem anderen Computer einen neuen Code anzeigen"),
        ("sync.pair.wrong-code", "do not match", "stimmen nicht"),
        ("sync.pair.bad-name", "name of this computer", "Name dieses Computers"),
        ("sync.pair.version", "different versions", "verschiedene Versionen"),
        ("sync.pair.unknown-peer", "does not know", "kennt diesen nicht"),
        ("sync.pair.too-large", "more than pairing allows", "mehr gesendet"),
        ("sync.pair.turned-down", "turned the pairing down", "abgelehnt"),
        ("sync.pair.rejected", "What came from this address", "Was von dieser Adresse"),
    ];

    #[test]
    fn each_error_has_the_sentence_that_belongs_to_it() {
        for code in ["en", "de"] {
            let lang = lang(code);
            let mut all: Vec<(&str, String)> = Vec::new();
            all.extend(
                send_keys()
                    .into_iter()
                    .map(|(e, k)| (k, send_error(&lang, &e))),
            );
            all.extend(why_keys().into_iter().map(|(e, k)| (k, why_not(&lang, e))));
            all.extend(
                refusal_keys()
                    .into_iter()
                    .map(|(e, k)| (k, refusal(&lang, e))),
            );
            all.extend(
                pair_net_keys()
                    .into_iter()
                    .map(|(e, k)| (k, pair_error(&lang, &PairError::Net(e)))),
            );
            all.extend(
                pair_sync_keys()
                    .into_iter()
                    .map(|(e, k)| (k, pair_error(&lang, &PairError::Sync(e)))),
            );
            // The words are found by key, so a row that took the key of another has to show.
            let keys: Vec<&str> = all
                .iter()
                .map(|(key, _)| *key)
                .filter(|key| !key.is_empty())
                .collect();
            let listed: Vec<&str> = WORDS.iter().map(|(key, ..)| *key).collect();
            assert_eq!(keys, listed);
            for (key, sentence) in all.into_iter().filter(|(key, _)| !key.is_empty()) {
                let (_, en, de) = WORDS.iter().find(|(other, ..)| *other == key).unwrap();
                let word = if code == "en" { en } else { de };
                assert!(sentence.contains(word), "{key}: {sentence}");
            }
        }
    }

    #[test]
    fn side_that_shows_the_code_gets_sentences_of_its_own() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let failed = |error: PairError| match offer_ended_step(&lang, &peers, &Err(error)) {
            PairStep::Failed(sentence) => sentence,
            _ => panic!("not failed"),
        };
        for (error, key) in pair_sync_keys() {
            let shown = failed(PairError::Sync(error));
            let word = match key {
                "sync.pair.closed" => "something else connected",
                "sync.pair.io" => "connection failed",
                "sync.pair.bad-name" => "name of this computer",
                "sync.pair.timed-out" => "connected but did not finish",
                _ => "What connected was not the computer you are pairing",
            };
            assert!(shown.contains(word), "{key}: {shown}");
            assert!(!shown.contains("firewall"), "{shown}");
        }
        let stopped = failed(PairError::Net(SendError::Cancelled));
        assert!(stopped.contains("Pairing was cancelled"), "{stopped}");
        let done = offer_ended_step(&lang, &peers, &Ok(machine.id));
        assert!(done == ended_step(&lang, &peers, &Ok(machine.id)));
    }

    #[test]
    fn zeros_in_front_of_a_number_are_named() {
        let lang = lang("en");
        let Typed::Wrong(zeros) = typed_address(&lang, "192.168.001.020", &[]) else {
            panic!("accepted");
        };
        assert!(zeros.contains("zeros"), "{zeros}");
        let by_itself = Ipv4Addr::new(169, 254, 3, 4);
        assert!(typed_address(&lang, "169.254.3.4", &[]) == Typed::Ready(by_itself));
    }

    #[test]
    fn errors_of_a_send_are_in_the_chosen_language() {
        let blocked = SendError::NotAllowed(WhyNot::Wipe);
        let german = send_error(&lang("de"), &blocked);
        assert_eq!(german, why_not(&lang("de"), WhyNot::Wipe));
        assert_ne!(german, why_not(&lang("en"), WhyNot::Wipe));
        let silent = send_error(&lang("en"), &SendError::NoAnswer);
        assert!(
            silent.contains("firewall") && silent.contains("47215"),
            "{silent}"
        );
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + seconds)
    }

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    /// A list of its own with one other machine in it.
    fn paired(name: &str) -> (tempfile::TempDir, Peers, Machine) {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&[])).unwrap();
        let other = Peer {
            name: name.to_string(),
            public: [7; 32],
        };
        let id = peers.add(other, address("192.168.1.9:47215"));
        let machine = peers.find(&id).unwrap();
        (dir, peers, machine)
    }

    #[test]
    fn offline_machine_stays_quiet() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let mut reach = Reach::default();
        let mut send = |result, seconds| {
            reach.sent(&lang, &peers, &machine.id, Kind::Text, &result, at(seconds))
        };

        let first = send(Err(SendError::NoAnswer), 0).unwrap();
        assert!(first.starts_with("Clips did not reach Desk. "), "{first}");
        assert!(first.ends_with(&send_error(&lang, &SendError::NoAnswer)));
        assert_eq!(send(Err(SendError::NoAnswer), 1), None);
        assert!(send(Err(SendError::NotFound), 2).is_some(), "another cause");
        assert_eq!(send(Ok(()), 3), None);
        assert!(send(Err(SendError::NotFound), 4).is_some());
        assert_eq!(reach.last(&machine.id), Some(at(3)));
    }

    #[test]
    fn what_stays_here_on_purpose_is_no_news() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let mut reach = Reach::default();
        let kept = Err(SendError::NotAllowed(WhyNot::App));
        assert_eq!(
            reach.sent(&lang, &peers, &machine.id, Kind::Text, &kept, at(0)),
            None
        );
        let cancelled = Err(SendError::Cancelled);
        assert_eq!(
            reach.sent(&lang, &peers, &machine.id, Kind::Text, &cancelled, at(0)),
            None
        );
        assert_eq!(reach.last(&machine.id), None);
    }

    #[test]
    fn refused_files_are_told_once() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let mut reach = Reach::default();
        let failed = Err(SendError::NoAnswer);
        assert!(
            reach
                .sent(&lang, &peers, &machine.id, Kind::Text, &failed, at(0))
                .is_some()
        );

        let full = Err(Refusal::FolderFull);
        let told = reach
            .received(&lang, &peers, &machine.id, full, at(1))
            .unwrap();
        assert!(
            told.starts_with("Files from Desk were not saved. "),
            "{told}"
        );
        assert_eq!(
            reach.received(&lang, &peers, &machine.id, full, at(2)),
            None
        );
        // A text that was kept says nothing about files.
        assert_eq!(
            reach.received(&lang, &peers, &machine.id, Ok(Kind::Text), at(3)),
            None
        );
        assert_eq!(
            reach.received(&lang, &peers, &machine.id, full, at(4)),
            None
        );
        // Hearing from it does not show that our clips arrive there.
        assert_eq!(
            reach.sent(&lang, &peers, &machine.id, Kind::Text, &failed, at(5)),
            None
        );
        reach.forget(&machine.id);
        assert_eq!(reach.last(&machine.id), None);
    }

    #[test]
    fn name_of_a_machine_is_foreign_text() {
        let lang = lang("en");
        let odd = "  De\u{202e}sk\r\n\u{200b}\u{2028}\u{0} ";
        assert_eq!(clean_name(&lang, odd), "Desk");
        let long = clean_name(&lang, &"ü".repeat(500));
        assert_eq!(long, format!("{}…", "ü".repeat(NAME_CHARS - 1)));
        assert_eq!(clean_name(&lang, "\u{202e}\n"), "Unnamed computer");
    }

    fn me(peers: &Peers) -> Peer {
        Peer {
            name: "This one".to_string(),
            public: peers.identity().public(),
        }
    }

    fn switch(peers: &Peers, machine: &Machine, change: impl FnOnce(&mut Switches)) {
        let mut switches = peers.switches(&machine.id);
        change(&mut switches);
        peers.set_switches(&machine.id, switches);
    }

    #[test]
    fn own_machine_is_not_listed() {
        let (_dir, peers, machine) = paired("Desk");
        peers.add(me(&peers), address("192.168.1.2:47215"));
        let rows = machines(&lang("en"), &peers, &Reach::default(), at(0));
        let ids: Vec<PeerId> = rows.iter().map(|row| row.id).collect();
        assert_eq!(ids, [machine.id]);
    }

    #[test]
    fn switches_are_shown_in_words() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("De\nsk");
        let row = || machines(&lang, &peers, &Reach::default(), at(0)).remove(0);

        // As it is after pairing.
        let new = row();
        assert_eq!(new.name, "Desk");
        assert_eq!(new.sends, "Sent to it: text, images and files.");
        assert_eq!(new.not_sent, None);
        assert_eq!(new.accepts, "Accepted from it: text and images.");
        assert_eq!(
            new.not_accepted.as_deref(),
            Some("Not accepted from it: files.")
        );
        assert_eq!(
            new.every_copy.as_deref(),
            Some("Clips go to it only when you send them.")
        );
        assert_eq!(new.reached, "Not reached since Hoardling started.");

        switch(&peers, &machine, |sw| {
            sw.send.images = false;
            sw.send.files = false;
            sw.receive = Kinds::default();
            sw.every_copy = true;
        });
        let changed = row();
        assert_eq!(changed.sends, "Sent to it: text.");
        assert_eq!(
            changed.not_sent.as_deref(),
            Some("Not sent to it: images and files.")
        );
        assert_eq!(changed.accepts, "Nothing is accepted from it.");
        assert_eq!(changed.not_accepted, None);
        let by_itself = changed.every_copy.unwrap();
        assert!(
            by_itself.starts_with("New copies of these kinds"),
            "{by_itself}"
        );
        assert!(by_itself.contains("wiped"), "{by_itself}");

        switch(&peers, &machine, |sw| sw.send = Kinds::default());
        assert_eq!(row().sends, "Nothing is sent to it.");
        assert_eq!(row().not_sent, None);
        assert_eq!(row().every_copy, None);
        switch(&peers, &machine, |sw| sw.every_copy = false);
        assert_eq!(row().every_copy, None);
    }

    #[test]
    fn empty_list_and_a_single_address_have_their_own_words() {
        let lang = lang("en");
        assert!(no_machines(&lang).contains("Pair a computer"));
        let hint = |addresses: &[IpAddr]| match offer_step(&lang, addresses, 1, "01234567") {
            PairStep::Offering { hint, .. } => hint,
            _ => panic!("no offer"),
        };
        assert!(hint(&[ip("10.0.0.5")]).starts_with("Type this address"));
        let two = [ip("10.0.0.5"), ip("10.0.0.6")];
        assert!(hint(&two).starts_with("Type one of these addresses"));
    }

    #[test]
    fn last_time_reached_is_said_in_words() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let mut reach = Reach::default();
        reach.sent(&lang, &peers, &machine.id, Kind::Text, &Ok(()), at(0));
        let after = |seconds| {
            machines(&lang, &peers, &reach, at(seconds))
                .remove(0)
                .reached
        };
        assert_eq!(after(59), "Reached just now.");
        assert_eq!(after(60), "Reached 1 minute ago.");
        assert_eq!(after(75 * 60), "Reached 1 hour ago.");
        assert_eq!(after(2 * 3600), "Reached 2 hours ago.");
        assert_eq!(after(3 * 24 * 3600), "Reached 3 days ago.");
        // The clock was set back.
        let earlier = machines(&lang, &peers, &reach, SystemTime::UNIX_EPOCH);
        assert_eq!(earlier[0].reached, "Reached just now.");
    }

    #[test]
    fn removing_asks_and_says_what_stays() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("De\u{202e}sk");
        let question = remove_question(&lang, &peers, &machine.id).unwrap();
        assert!(question.starts_with("Forget Desk? "), "{question}");
        assert!(
            question.contains("already received from it stay"),
            "{question}"
        );
    }

    fn selected(kind: Kind) -> Selected {
        Selected {
            kind,
            apps: vec![app_in_history(Some("editor.exe"))],
            wipe: false,
            received: false,
            picture: false,
        }
    }

    #[test]
    fn send_to_says_why_a_machine_cannot_take_the_clip() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        peers.add(me(&peers), address("192.168.1.2:47215"));
        let to = |clips: &[Selected]| {
            let mut targets = send_to(&lang, &peers, clips);
            assert_eq!(targets.len(), 1, "this computer is no target");
            targets.remove(0)
        };
        let both = || Selected {
            picture: true,
            ..selected(Kind::Text)
        };

        let free = to(&[both()]);
        assert_eq!((free.id, free.name.as_str()), (machine.id, "Desk"));
        assert_eq!(free.goes, [0]);
        assert_eq!(
            (free.blocked, free.left_out, free.warning),
            (None, None, None)
        );

        switch(&peers, &machine, |sw| sw.send.images = false);
        let beside = to(&[both()]);
        assert_eq!(beside.blocked, None);
        let left_out = "Only the text is sent. The picture stays on this computer.";
        assert_eq!(beside.left_out.as_deref(), Some(left_out));
        assert_eq!(to(&[selected(Kind::Text)]).left_out, None);

        let alone = to(&[selected(Kind::Image)]);
        let off = why_not(&lang, WhyNot::Kind(Kind::Image));
        assert_eq!(alone.blocked, Some(off.clone()));
        assert!(alone.goes.is_empty() && alone.left_out.is_none());

        let wiped = Selected {
            wipe: true,
            ..both()
        };
        let kept = to(&[wiped]);
        assert_eq!(kept.blocked, Some(why_not(&lang, WhyNot::Wipe)));
        assert_eq!(kept.left_out, None, "nothing of it goes");

        let some = to(&[selected(Kind::Text), selected(Kind::Image), both()]);
        assert_eq!(some.goes, [0, 2]);
        assert_eq!(some.blocked, None);
        let said = some.left_out.unwrap();
        let start = format!("1 of 3 clips cannot go there. {off}");
        assert!(said.starts_with(&start), "{said}");
        assert!(said.ends_with("only the text is sent."), "{said}");
    }

    #[test]
    fn unsure_app_warns_before_sending_by_hand() {
        let lang = lang("en");
        let (_dir, peers, _machine) = paired("Desk");
        let unknown = || Selected {
            apps: Vec::new(),
            ..selected(Kind::Text)
        };
        let to = |clips: &[Selected]| send_to(&lang, &peers, clips).remove(0);
        // Without a list there is nothing to be unsure about.
        assert_eq!(to(&[unknown()]).warning, None);

        peers.set_never_send(Some(&["vault.exe".to_string()]));
        let one = to(&[unknown()]);
        assert_eq!(one.goes, [0]);
        let warned = one.warning.unwrap();
        assert!(
            warned.starts_with("Hoardling cannot tell if this clip"),
            "{warned}"
        );
        assert_eq!(to(&[selected(Kind::Text)]).warning, None);
        let two = to(&[unknown(), selected(Kind::Text), unknown()])
            .warning
            .unwrap();
        assert!(two.contains("2 of these clips"), "{two}");
    }

    #[test]
    fn every_app_of_a_clip_and_where_it_came_from_count() {
        let lang = lang("en");
        let (_dir, peers, _machine) = paired("Desk");
        peers.set_never_send(Some(&["vault.exe".to_string()]));
        let to = |clip: Selected| send_to(&lang, &peers, &[clip]).remove(0);
        let two = Selected {
            apps: ["editor.exe", "vault.exe"]
                .map(|app| app_in_history(Some(app)))
                .into(),
            ..selected(Kind::Text)
        };
        assert_eq!(to(two).blocked, Some(why_not(&lang, WhyNot::App)));
        // The list of this computer says nothing about an app on another one.
        let came = Selected {
            apps: Vec::new(),
            received: true,
            ..selected(Kind::Text)
        };
        let came = to(came);
        assert_eq!((came.goes, came.warning), (vec![0], None));
    }

    #[test]
    fn kind_that_is_off_is_told_as_such() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let off = Refusal::KindOff(Kind::Files);
        assert_eq!(open_folder_button(&lang, off), None);
        let mut reach = Reach::default();
        let told = reach
            .received(&lang, &peers, &machine.id, Err(off), at(0))
            .unwrap();
        assert!(
            told.starts_with("Clips from Desk were not kept. "),
            "{told}"
        );
    }

    #[test]
    fn send_by_hand_says_how_it_went() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("De\u{2066}sk");
        let id = machine.id;
        assert_eq!(
            sending(&lang, &peers, &id).as_deref(),
            Some("Sending to Desk. Press Esc to stop.")
        );
        let done = |sent, total, error: Option<&SendError>| {
            sent_by_hand(&lang, &peers, &id, sent, total, error)
        };
        assert_eq!(
            done(1, 1, None).as_deref(),
            Some("Desk has received 1 clip.")
        );
        assert_eq!(
            done(5, 5, None).as_deref(),
            Some("Desk has received 5 clips.")
        );
        let lost = SendError::CutOff;
        let part = format!("2 of 5 clips reached Desk. {}", send_error(&lang, &lost));
        assert_eq!(done(2, 5, Some(&lost)), Some(part));

        for error in [
            SendError::NotFound,
            SendError::NoAnswer,
            SendError::Cancelled,
        ] {
            assert!(stops_the_rest(&error), "{error:?}");
        }
        assert!(!stops_the_rest(&SendError::NotAllowed(WhyNot::TooLarge)));
        peers.remove(&id);
        assert_eq!(sending(&lang, &peers, &id), None);
        assert_eq!(
            done(0, 1, Some(&SendError::NotAllowed(WhyNot::NotPaired))),
            None
        );
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn likeliest_address_is_shown_first() {
        let lang = lang("en");
        let found = [
            "169.254.3.4",
            "192.168.56.1",
            "172.17.0.1",
            "10.0.0.5",
            "192.168.1.20",
        ]
        .map(ip);
        let PairStep::Offering { offer, hint } = offer_step(&lang, &found, 50123, "01234567")
        else {
            panic!("no offer");
        };
        let ordered = [
            "192.168.1.20",
            "10.0.0.5",
            "172.17.0.1",
            "192.168.56.1",
            "169.254.3.4",
        ];
        assert_eq!(offer.addresses, ordered);
        assert_eq!(
            (offer.port.as_str(), offer.code.as_str()),
            ("50123", "0123 4567")
        );
        assert!(
            hint.contains("firewall") && !hint.contains("0123"),
            "{hint}"
        );

        let PairStep::Failed(none) = offer_step(&lang, &[], 50123, "01234567") else {
            panic!("an offer nobody can reach");
        };
        assert!(none.contains("network"), "{none}");
    }

    #[test]
    fn address_is_checked_while_it_is_typed() {
        let lang = lang("en");
        let own = [ip("192.168.1.20")];
        let typed = |text| typed_address(&lang, text, &own);
        for part in ["", "1", "192.", "192.168.1", "192.168.1.", " 10.0 "] {
            assert!(typed(part) == Typed::More, "{part:?}");
        }
        let ready = Typed::Ready(Ipv4Addr::new(192, 168, 1, 9));
        assert!(typed(" 192.168.1.9 ") == ready);
        let wrong = |text| match typed(text) {
            Typed::Wrong(sentence) => sentence,
            _ => panic!("{text:?} is not wrong"),
        };
        let number = wrong("192.168.1.300");
        for text in ["desk", "1..2", "1.2.3.4.5", ".1", "300"] {
            assert_eq!(wrong(text), number, "{text:?}");
        }
        let others = [
            wrong("192.168.1.9:5000"),
            wrong("fe80::1"),
            wrong("8.8.8.8"),
            wrong("192.168.1.20"),
            wrong("127.0.0.1"),
        ];
        assert!(others[0].contains("port"), "{}", others[0]);
        assert!(others[1].contains("IPv4"), "{}", others[1]);
        assert!(others[2].contains("local network"), "{}", others[2]);
        assert!(others[3].contains("this computer"), "{}", others[3]);
        assert_eq!(others[3], others[4]);
        assert!(!others.contains(&number));
    }

    #[test]
    fn port_and_code_are_checked_while_they_are_typed() {
        let lang = lang("en");
        assert!(typed_port(&lang, " ") == Typed::More);
        assert!(typed_port(&lang, "50123") == Typed::Ready(50123));
        for text in ["0", "65536", "+5", "a"] {
            assert!(matches!(typed_port(&lang, text), Typed::Wrong(_)), "{text}");
        }

        assert!(typed_code(&lang, "0123 4") == Typed::More);
        let code = Typed::Ready("01234567".to_string());
        assert!(typed_code(&lang, " 0123-4567 ") == code);
        for text in ["012a", "012345678"] {
            let Typed::Wrong(sentence) = typed_code(&lang, text) else {
                panic!("{text}");
            };
            assert!(!sentence.contains(text), "{sentence}");
        }
    }

    #[test]
    fn pairing_waits_then_ends() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("De\u{202e}sk");
        let waiting = waiting_step(&lang);
        assert!(matches!(waiting, PairStep::Waiting(_)));
        let PairStep::Done(done) = ended_step(&lang, &peers, &Ok(machine.id)) else {
            panic!("not done");
        };
        assert!(done.starts_with("Desk is paired."), "{done}");
        let error = PairError::Sync(SyncError::WrongCode);
        let failed = PairStep::Failed(pair_error(&lang, &error));
        assert!(ended_step(&lang, &peers, &Err(error)) == failed);
        let PairStep::Failed(late) = expired_step(&lang) else {
            panic!("not failed");
        };
        assert!(late.contains("new one"), "{late}");
    }

    #[test]
    fn name_from_another_computer_is_cleaned_wherever_it_stands() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("De\u{2066}sk");
        let mut reach = Reach::default();
        let failed = Err(SendError::NoAnswer);
        let unreached = reach
            .sent(&lang, &peers, &machine.id, Kind::Text, &failed, at(0))
            .unwrap();
        assert!(
            unreached.starts_with("Clips did not reach Desk."),
            "{unreached}"
        );
        let full = Err(Refusal::FolderFull);
        let refused = reach
            .received(&lang, &peers, &machine.id, full, at(0))
            .unwrap();
        assert!(refused.starts_with("Files from Desk were"), "{refused}");
        assert_eq!(send_to(&lang, &peers, &[])[0].name, "Desk");
        for c in '\u{2060}'..='\u{2069}' {
            assert_eq!(clean_name(&lang, &format!("De{c}sk")), "Desk", "{c:?}");
        }
        for blank in [
            "\u{3164}",
            "\u{2800}",
            "\u{ad}",
            "\u{180e}",
            "\u{34f}",
            "\u{e0041}",
            "-- ()",
        ] {
            assert_eq!(clean_name(&lang, blank), "Unnamed computer", "{blank:?}");
        }
        assert_eq!(
            clean_name(&lang, "D\u{ad}e\u{34f}s\u{e0041}k\u{3164}"),
            "Desk"
        );
    }

    #[test]
    fn two_machines_of_one_name_are_told_apart() {
        let lang = lang("en");
        let (_dir, peers, first) = paired("Desk");
        let add = |name: &str, key| {
            let peer = Peer {
                name: name.to_string(),
                public: [key; 32],
            };
            peers.add(peer, address("192.168.1.3:47215"))
        };
        // One that calls itself what the second would be shown as.
        add("Desk (2)", 8);
        let second = add("De\u{ad}sk", 9);
        let rows = machines(&lang, &peers, &Reach::default(), at(0));
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["Desk", "Desk (2)", "Desk (3)"]);
        assert_eq!(send_to(&lang, &peers, &[])[2].name, "Desk (3)");
        let question = remove_question(&lang, &peers, &second).unwrap();
        assert!(question.starts_with("Forget Desk (3)?"), "{question}");
        let mut reach = Reach::default();
        let failed = Err(SendError::NoAnswer);
        let unreached = reach
            .sent(&lang, &peers, &second, Kind::Text, &failed, at(0))
            .unwrap();
        assert!(unreached.contains("reach Desk (3)."), "{unreached}");
        let full = Err(Refusal::FolderFull);
        let refused = reach.received(&lang, &peers, &second, full, at(0)).unwrap();
        assert!(refused.contains("from Desk (3) "), "{refused}");

        let done = |id| match ended_step(&lang, &peers, &Ok(id)) {
            PairStep::Done(sentence) => sentence,
            _ => panic!("not done"),
        };
        assert!(
            done(second).starts_with("Desk (3) is paired."),
            "{}",
            done(second)
        );
        assert!(done(second).contains("the same name"), "{}", done(second));
        assert!(done(first.id).contains("the same name"));
        let odd = add("Laptop", 10);
        assert!(!done(odd).contains("the same name"));
    }

    #[test]
    fn nothing_is_said_about_a_machine_that_was_forgotten() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        peers.remove(&machine.id);
        let mut reach = Reach::default();
        let failed = Err(SendError::NotAllowed(WhyNot::NotPaired));
        assert_eq!(
            reach.sent(&lang, &peers, &machine.id, Kind::Text, &failed, at(0)),
            None
        );
        let lost = Err(SendError::CutOff);
        assert_eq!(
            reach.sent(&lang, &peers, &machine.id, Kind::Text, &lost, at(0)),
            None
        );
        let full = Err(Refusal::FolderFull);
        assert_eq!(
            reach.received(&lang, &peers, &machine.id, full, at(0)),
            None
        );
        assert_eq!(remove_question(&lang, &peers, &machine.id), None);
        assert!(reach.faults(&lang, &peers, at(0)).is_empty());
    }

    /// The footer says each thing once. The status screen says what is so.
    #[test]
    fn what_fails_now_is_said_until_a_clip_of_that_kind_gets_through() {
        let (english, german) = (lang("en"), lang("de"));
        let (_dir, peers, machine) = paired("Desk");
        let id = machine.id;
        let mut reach = Reach::default();
        let send = |reach: &mut Reach, kind, result| {
            reach.sent(&english, &peers, &id, kind, &result, at(0));
        };
        let said = |reach: &Reach, lang: &Lang| -> Vec<String> {
            let faults = reach.faults(lang, &peers, at(9));
            faults.into_iter().map(|fault| fault.sentence).collect()
        };
        let lost = |lang: &Lang, error| not_reached(lang, "Desk", &error);
        use SendError::{NoAnswer, NotFound, Refused};

        // A text that arrives says nothing about a picture.
        for _ in 0..3 {
            send(&mut reach, Kind::Image, Err(Refused));
            assert_eq!(said(&reach, &english), [lost(&english, Refused)]);
            send(&mut reach, Kind::Text, Ok(()));
            assert_eq!(said(&reach, &english), [lost(&english, Refused)]);
        }
        send(&mut reach, Kind::Files, Err(Refused));
        assert_eq!(said(&reach, &english).len(), 1, "the same words twice");
        send(&mut reach, Kind::Files, Ok(()));
        send(&mut reach, Kind::Image, Ok(()));
        assert!(said(&reach, &english).is_empty());

        // Of the ways not to get there the last one counts, and any clip that arrives ends them.
        for error in [NoAnswer, NotFound, NoAnswer, NoAnswer] {
            for kind in [Kind::Text, Kind::Image] {
                send(&mut reach, kind, Err(error));
                assert_eq!(said(&reach, &english), [lost(&english, error)]);
            }
        }
        assert_eq!(said(&reach, &german), [lost(&german, NoAnswer)]);
        assert_ne!(said(&reach, &german), said(&reach, &english));
        send(&mut reach, Kind::Files, Err(SendError::Cancelled));
        assert_eq!(said(&reach, &english).len(), 1, "nothing was tried");
        send(&mut reach, Kind::Files, Ok(()));
        assert!(said(&reach, &english).is_empty());

        // An answer is an answer, and the picture did not get there all the same.
        send(&mut reach, Kind::Image, Err(Refused));
        send(&mut reach, Kind::Text, Err(NoAnswer));
        let both = [lost(&english, Refused), lost(&english, NoAnswer)];
        assert_eq!(said(&reach, &english), both);
        // No answer says nothing about pictures, and neither does a text that arrives.
        send(&mut reach, Kind::Image, Err(NoAnswer));
        assert_eq!(said(&reach, &english), both);
        send(&mut reach, Kind::Text, Ok(()));
        assert_eq!(said(&reach, &english), both[..1]);
        send(&mut reach, Kind::Text, Err(NoAnswer));
        let ids: Vec<String> = reach
            .faults(&english, &peers, at(9))
            .into_iter()
            .map(|fault| fault.id)
            .collect();
        assert!(ids[0] != ids[1] && !ids.concat().contains("Desk"));

        // Pictures are not sent any more, and then nothing is.
        let on = peers.switches(&id);
        let mut fewer = on.clone();
        fewer.send.images = false;
        reach.switched(&id, &on, &fewer);
        assert_eq!(said(&reach, &english), both[1..]);
        let mut none = fewer.clone();
        none.send = Kinds::default();
        reach.switched(&id, &fewer, &none);
        assert!(said(&reach, &english).is_empty());

        send(&mut reach, Kind::Text, Err(NoAnswer));
        reach.paired(&id, at(1));
        assert!(said(&reach, &english).is_empty());
    }

    #[test]
    fn what_is_not_kept_here_is_said_until_a_clip_of_that_kind_is() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let id = machine.id;
        let mut reach = Reach::default();
        let get = |reach: &mut Reach, got| {
            reach.received(&lang, &peers, &id, got, at(0));
        };
        let said = |reach: &Reach, seconds| -> Vec<String> {
            let faults = reach.faults(&lang, &peers, at(seconds));
            faults.into_iter().map(|fault| fault.sentence).collect()
        };
        let why = |why| not_kept(&lang, "Desk", why);
        let images = Refusal::KindOff(Kind::Image);

        get(&mut reach, Err(Refusal::FolderFull));
        get(&mut reach, Err(Refusal::DriveFull));
        get(&mut reach, Err(images));
        get(&mut reach, Ok(Kind::Text));
        let both = [why(Refusal::DriveFull), why(images)];
        assert_eq!(said(&reach, 9), both);
        // Nobody knows if they still come, or if there is room now.
        let day = 24 * 60 * 60;
        assert_eq!(said(&reach, day), both);
        assert!(said(&reach, day + 1).is_empty());
        get(&mut reach, Ok(Kind::Files));
        assert_eq!(said(&reach, 9), both[1..]);

        let off = peers.switches(&id);
        let mut on = off.clone();
        on.receive.images = !off.receive.images;
        reach.switched(&id, &off, &on);
        assert!(said(&reach, 9).is_empty());
    }

    #[test]
    fn blocked_direction_is_told_once_and_shown() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let mut reach = Reach::default();
        let id = machine.id;
        let row = |reach: &Reach| machines(&lang, &peers, reach, at(9)).remove(0).reached;
        let failed = Err(SendError::NoAnswer);
        assert!(
            reach
                .sent(&lang, &peers, &id, Kind::Text, &failed, at(0))
                .is_some()
        );
        // It sends to us while we cannot send to it.
        for second in 1..10 {
            assert_eq!(
                reach.received(&lang, &peers, &id, Ok(Kind::Text), at(second)),
                None
            );
            assert_eq!(
                reach.sent(&lang, &peers, &id, Kind::Text, &failed, at(second)),
                None
            );
        }
        assert_eq!(row(&reach), "The last clip did not reach it.");
        // Another cause is news.
        let refused = Err(SendError::Refused);
        assert!(
            reach
                .sent(&lang, &peers, &id, Kind::Text, &refused, at(10))
                .is_some()
        );
        assert_eq!(
            reach.sent(&lang, &peers, &id, Kind::Text, &refused, at(11)),
            None
        );
        reach.sent(&lang, &peers, &id, Kind::Text, &Ok(()), at(9));
        assert_eq!(row(&reach), "Reached just now.");
    }

    #[test]
    fn another_refusal_or_a_later_one_is_told_again() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let mut reach = Reach::default();
        let mut got = |why, second| {
            let refused = Err(why);
            reach
                .received(&lang, &peers, &machine.id, refused, at(second))
                .is_some()
        };
        assert!(got(Refusal::FolderFull, 0));
        assert!(!got(Refusal::FolderFull, 30));
        assert!(!got(Refusal::FolderFull, 60));
        assert!(got(Refusal::FolderFull, 61));
        assert!(got(Refusal::DriveFull, 62));
        assert!(got(Refusal::FileKind, 63));
        assert!(!got(Refusal::FileKind, 64));
    }

    #[test]
    fn pairing_counts_as_reaching_and_clears_old_notices() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let mut reach = Reach::default();
        let id = machine.id;
        let failed = Err(SendError::NoAnswer);
        let full = Err(Refusal::FolderFull);
        reach.sent(&lang, &peers, &id, Kind::Text, &failed, at(0));
        reach.received(&lang, &peers, &id, full, at(0));
        reach.paired(&id, at(1));
        let reached = machines(&lang, &peers, &reach, at(1)).remove(0).reached;
        assert_eq!(reached, "Reached just now.");
        assert!(reach.received(&lang, &peers, &id, full, at(2)).is_some());
        assert!(
            reach
                .sent(&lang, &peers, &id, Kind::Text, &failed, at(2))
                .is_some()
        );
    }

    #[test]
    fn code_and_addresses_cannot_be_printed_for_a_log() {
        // Does not compile for a type that has `Debug`, since two of these then fit.
        trait NoDebug<A> {
            fn check() {}
        }
        impl<T: ?Sized> NoDebug<()> for T {}
        impl<T: ?Sized + std::fmt::Debug> NoDebug<u8> for T {}
        <Offer as NoDebug<_>>::check();
        <PairStep as NoDebug<_>>::check();
        <Typed<Ipv4Addr> as NoDebug<_>>::check();
        <Selected as NoDebug<_>>::check();
        <Fault as NoDebug<_>>::check();
    }

    #[test]
    fn notices_around_received_clips_and_saving() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("De\u{2066}sk");
        let id = machine.id;
        for why in [Refusal::FolderFull, Refusal::DriveFull, Refusal::NotSaved] {
            let button = open_folder_button(&lang, why);
            assert_eq!(button.as_deref(), Some("Open the folder"), "{why:?}");
        }
        for why in [
            Refusal::FileKind,
            Refusal::NoMark,
            Refusal::Link,
            Refusal::NotPrivate,
        ] {
            assert_eq!(open_folder_button(&lang, why), None, "{why:?}");
        }
        let large = "A clip from Desk was larger than your limit and was not kept. Raise “Maximum clip size” to keep such clips.";
        assert_eq!(
            Reach::default()
                .too_large(&lang, &peers, &id, at(0))
                .as_deref(),
            Some(large)
        );
        assert_eq!(received_from(&lang, &peers, &id), "From Desk");
        peers.remove(&id);
        assert_eq!(Reach::default().too_large(&lang, &peers, &id, at(0)), None);
        let forgotten = "From a computer that is not in the list any more";
        assert_eq!(received_from(&lang, &peers, &id), forgotten);
        assert!(save_failed(&lang).contains("next start"));
    }

    #[test]
    fn causes_that_take_turns_are_told_once_each() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let mut reach = Reach::default();
        let told = (0..10)
            .filter(|&turn| {
                let error = [SendError::NoAnswer, SendError::NotFound][turn % 2];
                let failed = Err(error);
                reach
                    .sent(&lang, &peers, &machine.id, Kind::Text, &failed, at(0))
                    .is_some()
            })
            .count();
        assert_eq!(told, 2);
    }

    #[test]
    fn kind_that_is_off_there_is_told_once_until_one_arrives() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let id = machine.id;
        let mut reach = Reach::default();
        let send = |reach: &mut Reach, kind, ok: bool, second| {
            let result = if ok { Ok(()) } else { Err(SendError::Refused) };
            reach
                .sent(&lang, &peers, &id, kind, &result, at(second))
                .is_some()
        };
        assert!(send(&mut reach, Kind::Files, false, 0));
        for second in [61, 122] {
            assert!(!send(&mut reach, Kind::Text, true, second));
            assert!(!send(&mut reach, Kind::Files, false, second));
        }
        let row = machines(&lang, &peers, &reach, at(122)).remove(0);
        assert_eq!(row.reached, "The last clip did not reach it.");
        assert!(send(&mut reach, Kind::Image, false, 123), "another kind");
        // One of that kind arrived.
        send(&mut reach, Kind::Files, true, 124);
        assert!(send(&mut reach, Kind::Files, false, 125));
        // The switch here was turned off and on again.
        let on = peers.switches(&id);
        let mut off = on.clone();
        off.send.files = false;
        reach.switched(&id, &on, &off);
        assert!(!send(&mut reach, Kind::Files, false, 126));
        reach.switched(&id, &off, &on);
        assert!(send(&mut reach, Kind::Files, false, 127));
    }

    #[test]
    fn kind_that_is_off_here_is_told_once_until_it_is_turned_on() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let id = machine.id;
        let mut reach = Reach::default();
        let got = |reach: &mut Reach, refused, second| {
            reach
                .received(&lang, &peers, &id, refused, at(second))
                .is_some()
        };
        let files = Err(Refusal::KindOff(Kind::Files));
        assert!(got(&mut reach, files, 0));
        for second in [61, 122] {
            assert!(!got(&mut reach, Ok(Kind::Text), second));
            assert!(!got(&mut reach, files, second));
        }
        assert!(got(&mut reach, Err(Refusal::KindOff(Kind::Image)), 123));
        // Reasons that take turns are each told once a minute.
        let full = Err(Refusal::FolderFull);
        assert!(got(&mut reach, full, 124));
        assert!(got(&mut reach, Err(Refusal::FileKind), 125));
        assert!(!got(&mut reach, full, 126));
        assert!(!got(&mut reach, files, 127));
        let off = peers.switches(&id);
        let mut on = off.clone();
        on.receive.files = true;
        reach.switched(&id, &off, &on);
        assert!(got(&mut reach, files, 128));
        reach.paired(&id, at(129));
        assert!(got(&mut reach, files, 130));
    }

    #[test]
    fn clip_over_the_limit_is_not_told_every_time() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        let id = machine.id;
        let mut reach = Reach::default();
        let told = reach.too_large(&lang, &peers, &id, at(0)).unwrap();
        assert!(told.contains("Maximum clip size"), "{told}");
        assert_eq!(reach.too_large(&lang, &peers, &id, at(60)), None);
        assert!(reach.too_large(&lang, &peers, &id, at(61)).is_some());
    }

    #[test]
    fn what_goes_by_itself_names_everything_that_stays() {
        let (_dir, peers, machine) = paired("Desk");
        switch(&peers, &machine, |sw| sw.every_copy = true);
        for (code, words) in [
            (
                "en",
                [
                    "excluded or unknown",
                    "wiped",
                    "64 MB",
                    "folder",
                    "shortcut",
                ],
            ),
            (
                "de",
                [
                    "ausgeschlossen oder unbekannt",
                    "gelöscht",
                    "64 MB",
                    "Ordner",
                    "Verknüpfung",
                ],
            ),
        ] {
            let rows = machines(&lang(code), &peers, &Reach::default(), at(0));
            let said = rows[0].every_copy.clone().unwrap();
            assert!(words.iter().all(|word| said.contains(word)), "{said}");
        }
    }

    #[test]
    fn copied_data_folder_is_named_on_both_sides() {
        let lang = lang("en");
        let (_dir, peers, _machine) = paired("Desk");
        let own = peers.add(me(&peers), address("192.168.1.2:47215"));
        for step in [
            ended_step(&lang, &peers, &Ok(own)),
            offer_ended_step(&lang, &peers, &Ok(own)),
        ] {
            let PairStep::Failed(sentence) = step else {
                panic!("paired with itself");
            };
            assert!(sentence.contains("same data folder"), "{sentence}");
        }
    }

    #[test]
    fn each_reason_that_keeps_a_clip_is_said_once() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        switch(&peers, &machine, |sw| sw.send.files = false);
        let wiped = || Selected {
            wipe: true,
            ..selected(Kind::Text)
        };
        let to = |clips: &[Selected]| send_to(&lang, &peers, clips).remove(0);
        let wipe = why_not(&lang, WhyNot::Wipe);
        let off = why_not(&lang, WhyNot::Kind(Kind::Files));
        let some = to(&[
            wiped(),
            selected(Kind::Files),
            wiped(),
            selected(Kind::Text),
        ]);
        let said = format!("3 of 4 clips cannot go there. {wipe} {off}");
        assert_eq!(some.left_out, Some(said));
        let none = to(&[wiped(), selected(Kind::Files), wiped()]);
        assert_eq!(none.blocked, Some(format!("{wipe} {off}")));
    }

    #[test]
    fn words_that_could_send_a_person_wrong() {
        let lang = lang("en");
        let (_dir, peers, machine) = paired("Desk");
        peers.add(
            Peer {
                name: "Desk".to_string(),
                public: [8; 32],
            },
            address("192.168.1.3:47215"),
        );
        // The older entry is the one paired again here.
        let PairStep::Done(done) = ended_step(&lang, &peers, &Ok(machine.id)) else {
            panic!("not done");
        };
        assert!(done.ends_with("forget the other one."), "{done}");

        let closed = Err(PairError::Sync(SyncError::Closed));
        let PairStep::Failed(left) = offer_ended_step(&lang, &peers, &closed) else {
            panic!("not failed");
        };
        assert!(left.contains("something else connected"), "{left}");
        assert!(!left.contains("other computer"), "{left}");

        peers.remove(&machine.id);
        let from = received_from(&lang, &peers, &machine.id);
        assert_eq!(from, "From a computer that is not in the list any more");

        let PairStep::Waiting(checked) = connected_step(&lang) else {
            panic!("not waiting");
        };
        assert!(checked.starts_with("Somebody has connected."), "{checked}");
    }
}

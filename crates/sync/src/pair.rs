use crate::{
    Identity, MAX_HANDSHAKE, PROTOCOL, SyncError, Timed, keys, prologue, read_first, read_frame,
    write_first, write_frame,
};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use snow::{Builder, HandshakeState};
use spake2::{Ed25519Group, Password, Spake2};
use std::{
    io::{Read, Write},
    sync::{Mutex, PoisonError},
};
use zeroize::Zeroizing;

const PATTERN: &str = "Noise_XXpsk0_25519_ChaChaPoly_SHA256";
const CODE_DIGITS: usize = 8;
const CODES: u32 = 100_000_000;
const MAX_NAME: usize = 128;

type Key = Zeroizing<[u8; 32]>;

/// A machine this one is paired with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub name: String,
    pub public: [u8; 32],
}

/// A random code of eight digits, good for one call to `offer_pairing`.
pub fn new_code() -> String {
    loop {
        let n = getrandom::u32().expect("the system gives random numbers");
        // The last, incomplete run of codes would come up more often than the rest.
        if n < u32::MAX / CODES * CODES {
            return format!("{:08}", n % CODES);
        }
    }
}

/// Pairs from the machine that shows the code. Once anything has been sent the code is used
/// up, whatever the result. Only make a new one when the user asks for it, or an attacker gets
/// to keep guessing. Used codes are forgotten on exit, so never store one.
pub fn offer_pairing<S: Read + Write>(
    s: S,
    me: &Identity,
    my_name: &str,
    code: &str,
) -> Result<Peer, SyncError> {
    check_name(my_name)?;
    spend(me, code)?;
    let mut s = Timed::new(s);
    let [offer, accept] = roles(PROTOCOL);
    let (spake, hello) = Spake2::start_a(&Password::new(code), &offer, &accept);
    write_first(&mut s, &hello)?;
    let theirs = read_first(&mut s)?;
    let shared = Shared::new(spake, &theirs, [&hello, &theirs])?;

    write_frame(&mut s, &shared.proof(&shared.offer))?;
    shared.check(&shared.accept, &read_frame(&mut s, MAX_HANDSHAKE)?)?;

    let mut noise = shared.noise(me)?.build_initiator()?;
    write_frame(&mut s, &keys::step(&mut noise, b"")?)?;
    let name = keys::read_step(&mut noise, &read_frame(&mut s, MAX_HANDSHAKE)?)?;
    let peer = peer(&noise, name)?;
    write_frame(&mut s, &keys::step(&mut noise, my_name.as_bytes())?)?;

    // Without this answer we would keep a peer that may never have got our key.
    let mut noise = noise.into_transport_mode()?;
    let answer = read_frame(&mut s, MAX_HANDSHAKE)?;
    match noise.read_message(&answer, &mut [0; MAX_HANDSHAKE])? {
        0 => Ok(peer),
        _ => Err(SyncError::Rejected),
    }
}

/// Pairs from the machine where the code is typed in. The code is used up here too.
pub fn accept_pairing<S: Read + Write>(
    s: S,
    me: &Identity,
    my_name: &str,
    code: &str,
) -> Result<Peer, SyncError> {
    check_name(my_name)?;
    spend(me, code)?;
    let mut s = Timed::new(s);
    let [offer, accept] = roles(PROTOCOL);
    let (spake, hello) = Spake2::start_b(&Password::new(code), &offer, &accept);
    let theirs = read_first(&mut s)?;
    write_first(&mut s, &hello)?;
    let shared = Shared::new(spake, &theirs, [&theirs, &hello])?;

    shared.check(&shared.offer, &read_frame(&mut s, MAX_HANDSHAKE)?)?;
    write_frame(&mut s, &shared.proof(&shared.accept))?;

    let mut noise = shared.noise(me)?.build_responder()?;
    keys::expect_empty(&mut noise, &read_frame(&mut s, MAX_HANDSHAKE)?)?;
    write_frame(&mut s, &keys::step(&mut noise, my_name.as_bytes())?)?;
    let name = keys::read_step(&mut noise, &read_frame(&mut s, MAX_HANDSHAKE)?)?;
    let peer = peer(&noise, name)?;

    let mut noise = noise.into_transport_mode()?;
    let mut answer = [0; MAX_HANDSHAKE];
    let len = noise.write_message(b"", &mut answer)?;
    write_frame(&mut s, &answer[..len])?;
    Ok(peer)
}

fn check_name(name: &str) -> Result<(), SyncError> {
    if name.is_empty() || name.len() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(SyncError::BadName);
    }
    Ok(())
}

/// Every attempt lets an attacker try one code, so the same code must not be tried twice.
fn spend(me: &Identity, code: &str) -> Result<(), SyncError> {
    static SPENT: Mutex<Vec<([u8; 32], u32)>> = Mutex::new(Vec::new());

    if code.len() != CODE_DIGITS || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SyncError::BadCode);
    }
    let entry = (me.public(), code.parse().map_err(|_| SyncError::BadCode)?);
    let mut spent = SPENT.lock().unwrap_or_else(PoisonError::into_inner);
    if spent.contains(&entry) {
        return Err(SyncError::SpentCode);
    }
    spent.push(entry);
    Ok(())
}

fn roles(protocol: u8) -> [spake2::Identity; 2] {
    ["offer", "accept"].map(|role| {
        spake2::Identity::new(format!("hoardling pairing {protocol} {role}").as_bytes())
    })
}

fn peer(noise: &HandshakeState, name: Vec<u8>) -> Result<Peer, SyncError> {
    let name = String::from_utf8(name).map_err(|_| SyncError::Rejected)?;
    check_name(&name).map_err(|_| SyncError::Rejected)?;
    let public = noise
        .get_remote_static()
        .and_then(|key| key.try_into().ok())
        .ok_or(SyncError::Rejected)?;
    Ok(Peer { name, public })
}

/// What both sides derive from the code and their opening messages: one key per direction to
/// prove knowledge of the code, and one to go on with.
struct Shared {
    transcript: Vec<u8>,
    offer: Key,
    accept: Key,
    next: Key,
}

impl Shared {
    fn new(
        spake: Spake2<Ed25519Group>,
        theirs: &[u8],
        [offer, accept]: [&[u8]; 2],
    ) -> Result<Shared, SyncError> {
        let secret = Zeroizing::new(spake.finish(theirs).map_err(|_| SyncError::Rejected)?);
        let kdf = Hkdf::<Sha256>::new(None, &secret);
        let key = |label: &[u8]| {
            let mut out = Key::default();
            kdf.expand(label, &mut *out)
                .expect("HKDF can fill 32 bytes");
            out
        };
        // `finish` takes messages of one length only, so these two cannot run together.
        let transcript = [&prologue("pairing"), offer, accept].concat();
        Ok(Shared {
            transcript,
            offer: key(b"offer proof"),
            accept: key(b"accept proof"),
            next: key(b"noise psk"),
        })
    }

    fn mac(&self, key: &Key) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&**key).expect("HMAC takes a key of any length");
        mac.update(&self.transcript);
        mac
    }

    fn proof(&self, key: &Key) -> [u8; 32] {
        self.mac(key).finalize().into_bytes().into()
    }

    fn check(&self, key: &Key, proof: &[u8]) -> Result<(), SyncError> {
        self.mac(key)
            .verify_slice(proof)
            .map_err(|_| SyncError::WrongCode)
    }

    fn noise<'a>(&'a self, me: &'a Identity) -> Result<Builder<'a>, SyncError> {
        Ok(me.noise(PATTERN, &self.transcript)?.psk(0, &self.next)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipe::{End, Silent, both, pipe};
    use std::collections::HashSet;

    type Outcome = Result<Peer, SyncError>;

    struct Machines {
        desk: Identity,
        laptop: Identity,
    }

    impl Machines {
        fn new() -> Machines {
            Machines {
                desk: Identity::generate(),
                laptop: Identity::generate(),
            }
        }

        fn pair(&self, ends: (End, End), offered: &str, typed: &str) -> (Outcome, Outcome) {
            both(
                ends,
                |s| offer_pairing(s, &self.desk, "desk", offered),
                |s| accept_pairing(s, &self.laptop, "laptop", typed),
            )
        }

        fn as_seen(&self) -> (Peer, Peer) {
            let peer = |name: &str, id: &Identity| Peer {
                name: name.to_string(),
                public: id.public(),
            };
            (peer("laptop", &self.laptop), peer("desk", &self.desk))
        }
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn pairing_gives_each_side_the_other() {
        let m = Machines::new();
        let (offer, accept) = m.pair(pipe(), "12345678", "12345678");
        assert_eq!((offer.unwrap(), accept.unwrap()), m.as_seen());
    }

    #[test]
    fn wrong_code_fails_on_both_sides() {
        let m = Machines::new();
        let (offer, accept) = m.pair(pipe(), "12345678", "12345679");
        assert!(matches!(offer, Err(SyncError::Closed)), "{offer:?}");
        assert!(matches!(accept, Err(SyncError::WrongCode)), "{accept:?}");
    }

    #[test]
    fn a_short_proof_is_refused() {
        let shared = Shared {
            transcript: b"seen by both".to_vec(),
            offer: Key::default(),
            accept: Key::default(),
            next: Key::default(),
        };
        let proof = shared.proof(&shared.offer);
        assert!(shared.check(&shared.offer, &proof).is_ok());
        for short in [&proof[..0], &proof[..1], &proof[..31]] {
            assert!(shared.check(&shared.offer, short).is_err());
        }
    }

    #[test]
    fn a_code_works_for_one_attempt() {
        let m = Machines::new();
        let (offer, accept) = m.pair(pipe(), "12345678", "00000000");
        assert!(offer.is_err() && accept.is_err());

        let ends = pipe();
        let sent = [ends.0.sent(), ends.1.sent()];
        let (offer, accept) = m.pair(ends, "12345678", "00000000");
        assert!(matches!(offer, Err(SyncError::SpentCode)), "{offer:?}");
        assert!(matches!(accept, Err(SyncError::SpentCode)), "{accept:?}");
        assert!(sent.iter().all(|s| s.lock().unwrap().is_empty()));
    }

    #[test]
    fn codes_are_eight_digits() {
        let codes: HashSet<String> = (0..500).map(|_| new_code()).collect();
        assert!(codes.len() > 490);
        assert!(
            codes
                .iter()
                .all(|c| c.len() == 8 && c.bytes().all(|b| b.is_ascii_digit()))
        );

        let me = Identity::generate();
        for bad in ["", "1234567", "123456789", "1234567a", "+1234567", "١٢٣٤"] {
            let offer = offer_pairing(pipe().0, &me, "desk", bad);
            assert!(matches!(offer, Err(SyncError::BadCode)), "{bad}");
        }
    }

    #[test]
    fn unusable_names_are_refused() {
        let me = Identity::generate();
        for bad in ["", "two\nlines", &"x".repeat(129)] {
            let offer = offer_pairing(pipe().0, &me, bad, &new_code());
            assert!(matches!(offer, Err(SyncError::BadName)), "{bad:?}");
        }
    }

    #[test]
    fn another_version_or_role_fails_the_proof() {
        let ours = roles(PROTOCOL);
        let [offer, accept] = roles(PROTOCOL);
        for (theirs, matches) in [
            (roles(PROTOCOL), true),
            (roles(PROTOCOL + 1), false),
            ([accept, offer], false),
        ] {
            let code = Password::new("12345678");
            let (a, a_hello) = Spake2::<Ed25519Group>::start_a(&code, &ours[0], &ours[1]);
            let (b, b_hello) = Spake2::<Ed25519Group>::start_b(&code, &theirs[0], &theirs[1]);
            let a = Shared::new(a, &b_hello, [&a_hello, &b_hello]).unwrap();
            let b = Shared::new(b, &a_hello, [&a_hello, &b_hello]).unwrap();
            assert_eq!(b.check(&b.offer, &a.proof(&a.offer)).is_ok(), matches);
            assert_eq!(a.check(&a.accept, &b.proof(&b.accept)).is_ok(), matches);
        }
    }

    #[test]
    fn two_machines_showing_a_code_do_not_pair() {
        let (a, b) = (Identity::generate(), Identity::generate());
        let (a, b) = both(
            pipe(),
            |s| offer_pairing(s, &a, "desk", "12345678"),
            |s| offer_pairing(s, &b, "laptop", "12345678"),
        );
        assert!(a.is_err() && b.is_err());
    }

    // Each changed byte stands for someone altering a version, a name, a key or a proof.
    #[test]
    fn a_changed_byte_stops_pairing() {
        let ends = pipe();
        let lengths = [ends.0.sent(), ends.1.sent()];
        let m = Machines::new();
        let (offer, accept) = m.pair(ends, "12345678", "12345678");
        assert!(offer.is_ok() && accept.is_ok());

        for (side, sent) in lengths.iter().enumerate() {
            let length = sent.lock().unwrap().len();
            for at in 0..length {
                let m = Machines::new();
                let mut ends = pipe();
                if side == 0 {
                    ends.0.flip = Some(at);
                } else {
                    ends.1.flip = Some(at);
                }
                let (offer, accept) = m.pair(ends, "12345678", "12345678");
                let receiver = if side == 0 { &accept } else { &offer };
                assert!(receiver.is_err(), "side {side}, byte {at}");
                // Only the last message can fail after the other side is done.
                if offer.is_ok() || accept.is_ok() {
                    assert!(side == 1 && at >= length - 18, "side {side}, byte {at}");
                }
            }
        }
    }

    #[test]
    fn a_cut_connection_stops_pairing() {
        let ends = pipe();
        let lengths = [ends.0.sent(), ends.1.sent()];
        let m = Machines::new();
        assert!(m.pair(ends, "12345678", "12345678").0.is_ok());

        let offered = lengths[0].lock().unwrap().len();
        for at in 0..offered {
            let mut ends = pipe();
            ends.0.cut = Some(at);
            let (offer, accept) = Machines::new().pair(ends, "12345678", "12345678");
            assert!(offer.is_err() && accept.is_err(), "byte {at}");
        }
        let accepted = lengths[1].lock().unwrap().len();
        for at in 0..accepted {
            let mut ends = pipe();
            ends.1.cut = Some(at);
            let (offer, accept) = Machines::new().pair(ends, "12345678", "12345678");
            assert!(offer.is_err() && accept.is_err(), "byte {at}");
        }
    }

    #[test]
    fn names_and_keys_are_not_sent_in_the_clear() {
        let ends = pipe();
        let sent = [ends.0.sent(), ends.1.sent()];
        let m = Machines::new();
        assert!(m.pair(ends, "12345678", "12345678").0.is_ok());
        for sent in sent {
            let sent = sent.lock().unwrap();
            for secret in [
                &b"desk"[..],
                b"laptop",
                &m.desk.public(),
                &m.laptop.public(),
            ] {
                assert!(!contains(&sent, secret));
            }
        }
    }

    #[test]
    fn a_stream_that_times_out_ends_the_attempt() {
        let me = Identity::generate();
        let offer = offer_pairing(Silent, &me, "desk", "12345678");
        assert!(matches!(offer, Err(SyncError::TimedOut)), "{offer:?}");
    }
}

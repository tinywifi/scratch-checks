use crate::{
    Identity, Peer, SyncError, Timed, keys, prologue, read_first, read_frame, write_first,
    write_frame,
};
use hoardling_core::Format;
use snow::{HandshakeState, TransportState};
use std::io::{Read, Write};

const PATTERN: &str = "Noise_IK_25519_ChaChaPoly_SHA256";
const MAX_CHUNK: usize = u16::MAX as usize - keys::TAG;
/// A clip with more formats is `SyncError::TooLarge`.
pub const MAX_FORMATS: usize = 1000;

const GO: &[u8] = &[1];
const DONE: &[u8] = &[2];

/// Sends one clip. `Ok` means the other machine has all of it.
pub fn send<S: Read + Write>(
    s: S,
    me: &Identity,
    to: &Peer,
    formats: &[Format],
) -> Result<(), SyncError> {
    let size = size(formats)?;
    let mut channel = open(s, me, to)?;
    channel.write(&size.to_be_bytes())?;
    channel.expect(GO)?;

    channel.stream.allow(size);
    write_body(&mut channel, size, formats)?;
    channel.expect(DONE)
}

/// Waits for one clip from any of the `known` machines. Returns which of them sent it.
/// `max_bytes` covers the names and lengths of the formats as well as their data.
pub fn receive<S: Read + Write>(
    s: S,
    me: &Identity,
    known: &[Peer],
    max_bytes: u64,
) -> Result<(usize, Vec<Format>), SyncError> {
    receive_if(s, me, known, max_bytes, |_, _| true)
}

/// What a sender says will come, before any of it is read.
#[derive(Debug, PartialEq, Eq)]
pub enum Announced<'a> {
    /// The size of the whole clip. By now the sender has shown that it holds the key of a known
    /// machine, which a recorded message cannot do.
    Clip(u64),
    /// One format, with the length of its data.
    Format { name: &'a str, size: u64 },
}

/// Like `receive`, but asks `accept` about the clip and about each of its formats. It gets the
/// place of the sender in `known`. The first `false` ends the transfer.
pub fn receive_if<S: Read + Write>(
    s: S,
    me: &Identity,
    known: &[Peer],
    max_bytes: u64,
    mut accept: impl FnMut(usize, Announced<'_>) -> bool,
) -> Result<(usize, Vec<Format>), SyncError> {
    let (from, mut channel) = answer(s, me, known)?;
    let size = channel.read(8)?;
    let size = u64::from_be_bytes(size.try_into().map_err(|_| SyncError::Rejected)?);
    if size > max_bytes {
        return Err(SyncError::TooLarge);
    }
    if !accept(from, Announced::Clip(size)) {
        return Err(SyncError::Refused);
    }
    channel.write(GO)?;

    channel.stream.allow(size);
    let mut body = Body {
        channel,
        unread: size,
        chunk: Vec::new(),
        used: 0,
    };
    let mut formats = Vec::new();
    while body.left() > 0 {
        if formats.len() == MAX_FORMATS {
            return Err(SyncError::TooLarge);
        }
        formats.push(body.format(|format| accept(from, format))?);
    }
    body.channel.write(DONE)?;
    Ok((from, formats))
}

fn size(formats: &[Format]) -> Result<u64, SyncError> {
    let long_name = |f: &Format| f.name.len() > usize::from(u16::MAX);
    if formats.len() > MAX_FORMATS || formats.iter().any(long_name) {
        return Err(SyncError::TooLarge);
    }
    Ok(formats
        .iter()
        .map(|f| 2 + f.name.len() as u64 + 8 + f.data.len() as u64)
        .sum())
}

fn write_body<S: Read + Write>(
    channel: &mut Channel<S>,
    size: u64,
    formats: &[Format],
) -> Result<(), SyncError> {
    let mut chunk = Vec::with_capacity(size.min(MAX_CHUNK as u64) as usize);
    for format in formats {
        for mut part in [
            &(format.name.len() as u16).to_be_bytes(),
            format.name.as_bytes(),
            &(format.data.len() as u64).to_be_bytes(),
            &format.data,
        ] {
            while !part.is_empty() {
                let (now, later) = part.split_at(part.len().min(MAX_CHUNK - chunk.len()));
                chunk.extend_from_slice(now);
                part = later;
                if chunk.len() == MAX_CHUNK {
                    channel.write(&chunk)?;
                    chunk.clear();
                }
            }
        }
    }
    if !chunk.is_empty() {
        channel.write(&chunk)?;
    }
    Ok(())
}

fn open<S: Read + Write>(s: S, me: &Identity, to: &Peer) -> Result<Channel<S>, SyncError> {
    let mut s = Timed::new(s);
    let prologue = prologue("transfer");
    let mut noise = me
        .noise(PATTERN, &prologue)?
        .remote_public_key(&to.public)?
        .build_initiator()?;
    write_first(&mut s, &keys::step(&mut noise, b"")?)?;
    keys::expect_empty(&mut noise, &read_first(&mut s)?)?;
    Channel::new(s, noise)
}

fn answer<S: Read + Write>(
    s: S,
    me: &Identity,
    known: &[Peer],
) -> Result<(usize, Channel<S>), SyncError> {
    let mut s = Timed::from_stranger(s);
    let prologue = prologue("transfer");
    let mut noise = me.noise(PATTERN, &prologue)?.build_responder()?;
    keys::expect_empty(&mut noise, &read_first(&mut s)?)?;
    let from = noise
        .get_remote_static()
        .and_then(|key| known.iter().position(|peer| peer.public == key))
        .ok_or(SyncError::UnknownPeer)?;
    s.allow(0);
    // The first message can be a recording. Our answer holds a new key, and only the real
    // sender can use it, so nothing in a recording decrypts after this point.
    write_first(&mut s, &keys::step(&mut noise, b"")?)?;
    Ok((from, Channel::new(s, noise)?))
}

struct Channel<S> {
    stream: Timed<S>,
    noise: TransportState,
}

impl<S: Read + Write> Channel<S> {
    fn new(stream: Timed<S>, noise: HandshakeState) -> Result<Channel<S>, SyncError> {
        let noise = noise.into_transport_mode()?;
        Ok(Channel { stream, noise })
    }

    fn write(&mut self, message: &[u8]) -> Result<(), SyncError> {
        let mut sealed = vec![0; message.len() + keys::TAG];
        let len = self.noise.write_message(message, &mut sealed)?;
        write_frame(&mut self.stream, &sealed[..len])
    }

    fn read(&mut self, max: usize) -> Result<Vec<u8>, SyncError> {
        let sealed = read_frame(&mut self.stream, max + keys::TAG)?;
        let mut message = vec![0; sealed.len()];
        let len = self.noise.read_message(&sealed, &mut message)?;
        message.truncate(len);
        Ok(message)
    }

    fn expect(&mut self, message: &[u8]) -> Result<(), SyncError> {
        if self.read(message.len())? != message {
            return Err(SyncError::Rejected);
        }
        Ok(())
    }
}

/// The formats of a clip as they arrive. Memory grows with what has come in, not with what
/// the other side says will follow.
struct Body<S> {
    channel: Channel<S>,
    unread: u64,
    chunk: Vec<u8>,
    used: usize,
}

impl<S: Read + Write> Body<S> {
    fn left(&self) -> u64 {
        self.unread + (self.chunk.len() - self.used) as u64
    }

    fn format(&mut self, accept: impl FnOnce(Announced<'_>) -> bool) -> Result<Format, SyncError> {
        let name_len = u16::from_be_bytes(self.array()?);
        let name = self.take(name_len.into())?;
        let name = String::from_utf8(name).map_err(|_| SyncError::Rejected)?;
        let size = u64::from_be_bytes(self.array()?);
        if !accept(Announced::Format { name: &name, size }) {
            return Err(SyncError::Refused);
        }
        let data = self.take(size)?;
        Ok(Format { name, data })
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], SyncError> {
        let bytes = self.take(N as u64)?;
        bytes.try_into().map_err(|_| SyncError::Rejected)
    }

    fn take(&mut self, mut count: u64) -> Result<Vec<u8>, SyncError> {
        if count > self.left() {
            return Err(SyncError::Rejected);
        }
        let mut out = Vec::new();
        while count > 0 {
            if self.used == self.chunk.len() {
                self.next_chunk()?;
            }
            let ready = &self.chunk[self.used..];
            let now = count.min(ready.len() as u64) as usize;
            out.extend_from_slice(&ready[..now]);
            self.used += now;
            count -= now as u64;
        }
        Ok(out)
    }

    /// Every chunk but the last is full, so a slow trickle of tiny ones is not accepted.
    fn next_chunk(&mut self) -> Result<(), SyncError> {
        let size = self.unread.min(MAX_CHUNK as u64) as usize;
        self.chunk = self.channel.read(size)?;
        self.used = 0;
        if self.chunk.len() != size {
            return Err(SyncError::Rejected);
        }
        self.unread -= size as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        accept_pairing, new_code, offer_pairing,
        pipe::{End, Silent, both, pipe},
    };

    const PLENTY: u64 = 1 << 20;

    type Received = Result<(usize, Vec<Format>), SyncError>;

    fn format(name: &str, data: &[u8]) -> Format {
        Format {
            name: name.to_string(),
            data: data.to_vec(),
        }
    }

    fn peer(name: &str, id: &Identity) -> Peer {
        Peer {
            name: name.to_string(),
            public: id.public(),
        }
    }

    /// Two machines that know each other, and a clip to send from the first to the second.
    struct Pair {
        desk: Identity,
        laptop: Identity,
        clip: Vec<Format>,
    }

    impl Pair {
        fn new() -> Pair {
            Pair {
                desk: Identity::generate(),
                laptop: Identity::generate(),
                clip: vec![
                    format("text/plain", b"a clip"),
                    format("text/html", b"<b>a clip</b>"),
                ],
            }
        }

        fn run(&self, ends: (End, End), max_bytes: u64) -> (Result<(), SyncError>, Received) {
            let known = [peer("desk", &self.desk)];
            both(
                ends,
                |s| send(s, &self.desk, &peer("laptop", &self.laptop), &self.clip),
                |s| receive(s, &self.laptop, &known, max_bytes),
            )
        }

        /// The bytes that each side writes in a transfer that works.
        fn recorded(&self) -> [Vec<u8>; 2] {
            let ends = pipe();
            let sent = [ends.0.sent(), ends.1.sent()];
            let (sending, received) = self.run(ends, PLENTY);
            sending.unwrap();
            assert_eq!(received.unwrap().1, self.clip);
            sent.map(|s| s.lock().unwrap().clone())
        }
    }

    fn play(mut end: End, bytes: &[u8]) {
        if end.write_all(bytes).is_ok() {
            let _ = end.read_to_end(&mut Vec::new());
        }
    }

    #[test]
    fn pair_then_send() {
        let (desk, laptop) = (Identity::generate(), Identity::generate());
        let code = new_code();
        let (to, from) = both(
            pipe(),
            |s| offer_pairing(s, &desk, "desk", &code).unwrap(),
            |s| accept_pairing(s, &laptop, "laptop", &code).unwrap(),
        );
        let picture: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
        let clip = [
            format("text/plain", "naïve 日本".as_bytes()),
            format("image/png", &picture),
            format("empty", b""),
        ];
        let known = [peer("phone", &Identity::generate()), from];
        let (sent, received) = both(
            pipe(),
            |s| send(s, &desk, &to, &clip),
            |s| receive(s, &laptop, &known, PLENTY),
        );
        sent.unwrap();
        assert_eq!(received.unwrap(), (1, clip.to_vec()));
    }

    #[test]
    fn unknown_peer_is_refused() {
        let m = Pair::new();
        let ends = pipe();
        let answered = ends.1.sent();
        let known = [peer("phone", &Identity::generate())];
        let (sent, received) = both(
            ends,
            |s| send(s, &m.desk, &peer("laptop", &m.laptop), &m.clip),
            |s| receive(s, &m.laptop, &known, PLENTY),
        );
        assert!(matches!(sent, Err(SyncError::Closed)), "{sent:?}");
        assert!(
            matches!(received, Err(SyncError::UnknownPeer)),
            "{received:?}"
        );
        assert!(answered.lock().unwrap().is_empty());
    }

    #[test]
    fn a_clip_for_another_machine_cannot_be_read() {
        let m = Pair::new();
        let phone = peer("phone", &Identity::generate());
        let known = [peer("desk", &m.desk)];
        let (sent, received) = both(
            pipe(),
            |s| send(s, &m.desk, &phone, &m.clip),
            |s| receive(s, &m.laptop, &known, PLENTY),
        );
        assert!(sent.is_err());
        assert!(matches!(received, Err(SyncError::Rejected)), "{received:?}");
    }

    #[test]
    fn changed_byte_is_refused() {
        let m = Pair::new();
        for (side, bytes) in m.recorded().iter().enumerate() {
            for at in 0..bytes.len() {
                let mut ends = pipe();
                if side == 0 {
                    ends.0.flip = Some(at);
                } else {
                    ends.1.flip = Some(at);
                }
                let (sent, received) = m.run(ends, PLENTY);
                assert!(sent.is_err(), "side {side}, byte {at}");
                // The receiver has the whole clip by the time it sends its last message.
                let last = side == 1 && at >= bytes.len() - 19;
                assert_eq!(received.is_ok(), last, "side {side}, byte {at}");
            }
        }
    }

    #[test]
    fn replayed_transfer_is_refused() {
        let m = Pair::new();
        let [sent, answered] = m.recorded();
        let known = [peer("desk", &m.desk)];
        let ((), received) = both(
            pipe(),
            |s| play(s, &sent),
            |s| receive(s, &m.laptop, &known, PLENTY),
        );
        assert!(matches!(received, Err(SyncError::Rejected)), "{received:?}");

        let laptop = peer("laptop", &m.laptop);
        let ((), sending) = both(
            pipe(),
            |s| play(s, &answered),
            |s| send(s, &m.desk, &laptop, &m.clip),
        );
        assert!(matches!(sending, Err(SyncError::Rejected)), "{sending:?}");
    }

    #[test]
    fn too_large_is_refused_before_reading_it() {
        let mut m = Pair::new();
        m.clip = vec![format("text/plain", &[b'x'; 5000])];
        let exact = 2 + 10 + 8 + 5000;
        assert!(m.run(pipe(), exact).1.is_ok());

        let ends = pipe();
        let sent = ends.0.sent();
        let (sending, received) = m.run(ends, exact - 1);
        assert!(matches!(sending, Err(SyncError::Closed)), "{sending:?}");
        assert!(matches!(received, Err(SyncError::TooLarge)), "{received:?}");
        assert!(sent.lock().unwrap().len() < 200);
    }

    #[test]
    fn unwanted_clip_is_refused_before_reading_it() {
        let mut m = Pair::new();
        let long = vec![b'x'; 5 * MAX_CHUNK];
        m.clip = vec![format("text/plain", b"hi"), format("file:a", &long)];
        let known = [peer("phone", &Identity::generate()), peer("desk", &m.desk)];
        let run = |refuse: usize| {
            let ends = pipe();
            let sent = ends.0.sent();
            let mut asked = Vec::new();
            let accept = |from: usize, what: Announced<'_>| {
                assert_eq!(from, 1);
                asked.push(format!("{what:?}"));
                asked.len() != refuse
            };
            let (sending, received) = both(
                ends,
                |s| send(s, &m.desk, &peer("laptop", &m.laptop), &m.clip),
                |s| receive_if(s, &m.laptop, &known, PLENTY, accept),
            );
            let sent = sent.lock().unwrap().len();
            (sending, received, asked, sent)
        };

        let (sending, received, asked, _) = run(0);
        sending.unwrap();
        assert_eq!(received.unwrap().1, m.clip);
        let expect = [
            format!("Clip({})", 22 + 16 + long.len()),
            r#"Format { name: "text/plain", size: 2 }"#.to_string(),
            format!(r#"Format {{ name: "file:a", size: {} }}"#, long.len()),
        ];
        assert_eq!(asked, expect);

        for refuse in 1..=3 {
            let (sending, received, asked, sent) = run(refuse);
            assert!(matches!(sending, Err(SyncError::Closed)), "{sending:?}");
            assert!(matches!(received, Err(SyncError::Refused)), "{received:?}");
            assert_eq!(asked, expect[..refuse]);
            assert!(refuse > 1 || sent < 200, "{sent}");
        }
    }

    #[test]
    fn cut_connection_is_an_error() {
        let m = Pair::new();
        for (side, bytes) in m.recorded().iter().enumerate() {
            for at in 0..bytes.len() {
                let mut ends = pipe();
                if side == 0 {
                    ends.0.cut = Some(at);
                } else {
                    ends.1.cut = Some(at);
                }
                let (sent, received) = m.run(ends, PLENTY);
                assert!(sent.is_err() && received.is_err(), "side {side}, byte {at}");
            }
        }
    }

    #[test]
    fn a_stream_that_times_out_ends_the_transfer() {
        let m = Pair::new();
        let sent = send(Silent, &m.desk, &peer("laptop", &m.laptop), &m.clip);
        assert!(matches!(sent, Err(SyncError::TimedOut)), "{sent:?}");
        let received = receive(Silent, &m.laptop, &[], PLENTY);
        assert!(matches!(received, Err(SyncError::TimedOut)), "{received:?}");
    }

    #[test]
    fn garbage_from_a_stranger_is_refused() {
        let m = Pair::new();
        for len in 0..300u16 {
            let mut bytes = len.to_be_bytes().to_vec();
            bytes.resize(2 + usize::from(len), 1);
            let ((), received) = both(
                pipe(),
                |s| play(s, &bytes),
                |s| receive(s, &m.laptop, &[], PLENTY),
            );
            assert!(
                matches!(received, Err(SyncError::Rejected)),
                "{len}: {received:?}"
            );
        }
    }

    /// What a sender with its own idea of the rules gets for this announcement and body.
    fn receive_from(size: u64, max_bytes: u64, chunks: &[&[u8]]) -> Received {
        let m = Pair::new();
        let known = [peer("desk", &m.desk)];
        both(
            pipe(),
            |s| {
                let mut channel = open(s, &m.desk, &peer("laptop", &m.laptop)).unwrap();
                channel.write(&size.to_be_bytes()).unwrap();
                if channel.expect(GO).is_ok() {
                    let _ = chunks.iter().try_for_each(|chunk| channel.write(chunk));
                    let _ = channel.expect(DONE);
                }
            },
            |s| receive(s, &m.laptop, &known, max_bytes),
        )
        .1
    }

    #[test]
    fn a_clip_that_makes_no_sense_is_refused() {
        let good = b"\0\x01a\0\0\0\0\0\0\0\x02hi";
        let received = receive_from(13, PLENTY, &[good]).unwrap();
        assert_eq!(received.1, [format("a", b"hi")]);

        for bad in [
            &b"\0"[..],
            b"\0\x09a\0\0\0\0\0\0\0\x02hi",
            b"\0\x01\xff\0\0\0\0\0\0\0\x02hi",
            b"\0\x01a\0\0\0\0\0\0\0\x03hi",
            b"\0\x01a\xff\xff\xff\xff\xff\xff\xff\xffhi",
            b"\0\x01a\0\0\0\0\0\0\0\x01hi",
        ] {
            let received = receive_from(bad.len() as u64, PLENTY, &[bad]);
            assert!(
                matches!(received, Err(SyncError::Rejected)),
                "{bad:?}: {received:?}"
            );
        }
    }

    #[test]
    fn chunks_must_match_the_announced_size() {
        let clip = b"\0\x01a\0\0\0\0\0\0\0\x02hi";
        for (size, chunks) in [
            (13, vec![&clip[..5], &clip[5..]]),
            (13, vec![&b""[..], clip]),
            (12, vec![clip]),
            (14, vec![clip]),
        ] {
            let received = receive_from(size, PLENTY, &chunks);
            assert!(
                matches!(received, Err(SyncError::Rejected)),
                "{size}: {received:?}"
            );
        }
    }

    #[test]
    fn a_huge_claim_takes_no_memory() {
        let mut start = b"\0\x01a\x7f\xff\xff\xff\xff\xff\xff\0".to_vec();
        start.resize(MAX_CHUNK, 0);
        let received = receive_from(u64::MAX, u64::MAX, &[&start]);
        assert!(matches!(received, Err(SyncError::TimedOut)), "{received:?}");
    }

    #[test]
    fn too_many_formats_are_refused() {
        let mut m = Pair::new();
        m.clip = vec![format("", b""); MAX_FORMATS];
        assert_eq!(m.run(pipe(), PLENTY).1.unwrap().1.len(), MAX_FORMATS);

        m.clip.push(format("", b""));
        let (sent, _) = m.run(pipe(), PLENTY);
        assert!(matches!(sent, Err(SyncError::TooLarge)), "{sent:?}");

        let body = vec![0; 10 * (MAX_FORMATS + 1)];
        let received = receive_from(body.len() as u64, PLENTY, &[&body]);
        assert!(matches!(received, Err(SyncError::TooLarge)), "{received:?}");
    }

    #[test]
    fn a_name_that_does_not_fit_is_refused_before_sending() {
        let mut m = Pair::new();
        m.clip.push(format(&"x".repeat(65_536), b""));
        let ends = pipe();
        let written = ends.0.sent();
        let (sent, _) = m.run(ends, PLENTY);
        assert!(matches!(sent, Err(SyncError::TooLarge)), "{sent:?}");
        assert!(written.lock().unwrap().is_empty());
    }

    // A paired machine takes what it is given. It has no way to name something it wants.
    #[test]
    fn a_receiver_cannot_ask_for_anything() {
        let m = Pair::new();
        let known = [peer("desk", &m.desk)];
        for request in [
            &b"C:\\Users\\me\\secret.txt"[..],
            b"/etc/passwd",
            b"/",
            DONE,
            b"",
        ] {
            let ends = pipe();
            let sent = ends.0.sent();
            let (sending, before) = both(
                ends,
                |s| send(s, &m.desk, &peer("laptop", &m.laptop), &m.clip),
                |s| {
                    let (_, mut channel) = answer(s, &m.laptop, &known).unwrap();
                    channel.read(8).unwrap();
                    let before = sent.lock().unwrap().len();
                    channel.write(request).unwrap();
                    assert!(channel.read(MAX_CHUNK).is_err());
                    before
                },
            );
            assert!(matches!(sending, Err(SyncError::Rejected)), "{sending:?}");
            assert_eq!(sent.lock().unwrap().len(), before);
        }
    }
}

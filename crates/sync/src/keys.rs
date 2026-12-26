use crate::{MAX_HANDSHAKE, SyncError};
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{AeadInOut, Nonce},
};
use snow::{
    Builder, HandshakeState,
    params::{CipherChoice, DHChoice, HashChoice},
    resolvers::{CryptoResolver, DefaultResolver},
    types::{Cipher, Dh, Hash, Random},
};
use std::fmt;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

pub(crate) const TAG: usize = 16;

/// The long-term key of this machine.
pub struct Identity(StaticSecret);

impl Identity {
    pub fn generate() -> Identity {
        let mut bytes = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *bytes).expect("the system gives random numbers");
        Identity::from_bytes(&bytes)
    }

    pub fn from_bytes(b: &[u8; 32]) -> Identity {
        Identity(StaticSecret::from(*b))
    }

    /// The private key itself. The caller has to keep it safe and wipe its copy.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0.to_bytes()
    }

    pub fn public(&self) -> [u8; 32] {
        PublicKey::from(&self.0).to_bytes()
    }

    pub(crate) fn noise<'a>(
        &'a self,
        pattern: &str,
        prologue: &'a [u8],
    ) -> Result<Builder<'a>, SyncError> {
        let builder = Builder::with_resolver(pattern.parse()?, Box::new(Wiped))
            .local_private_key(self.0.as_bytes())?
            .prologue(prologue)?;
        Ok(builder)
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity").finish_non_exhaustive()
    }
}

pub(crate) fn step(noise: &mut HandshakeState, payload: &[u8]) -> Result<Vec<u8>, SyncError> {
    let mut message = vec![0; MAX_HANDSHAKE];
    let len = noise.write_message(payload, &mut message)?;
    message.truncate(len);
    Ok(message)
}

pub(crate) fn read_step(noise: &mut HandshakeState, message: &[u8]) -> Result<Vec<u8>, SyncError> {
    let mut payload = vec![0; message.len()];
    let len = noise.read_message(message, &mut payload)?;
    payload.truncate(len);
    Ok(payload)
}

pub(crate) fn expect_empty(noise: &mut HandshakeState, message: &[u8]) -> Result<(), SyncError> {
    if !read_step(noise, message)?.is_empty() {
        return Err(SyncError::Rejected);
    }
    Ok(())
}

/// Snow's own key types leave their keys behind in freed memory. These wipe them.
struct Wiped;

impl CryptoResolver for Wiped {
    fn resolve_rng(&self) -> Option<Box<dyn Random>> {
        DefaultResolver.resolve_rng()
    }

    fn resolve_dh(&self, choice: &DHChoice) -> Option<Box<dyn Dh>> {
        matches!(choice, DHChoice::Curve25519).then(|| Box::new(KeyPair::new([0; 32])) as _)
    }

    fn resolve_hash(&self, choice: &HashChoice) -> Option<Box<dyn Hash>> {
        DefaultResolver.resolve_hash(choice)
    }

    fn resolve_cipher(&self, choice: &CipherChoice) -> Option<Box<dyn Cipher>> {
        matches!(choice, CipherChoice::ChaChaPoly)
            .then(|| Box::new(ChaChaPoly(ChaCha20Poly1305::new(&[0; 32].into()))) as _)
    }
}

struct KeyPair {
    secret: StaticSecret,
    public: PublicKey,
}

impl KeyPair {
    fn new(bytes: [u8; 32]) -> KeyPair {
        let secret = StaticSecret::from(bytes);
        let public = PublicKey::from(&secret);
        KeyPair { secret, public }
    }
}

impl Dh for KeyPair {
    fn name(&self) -> &'static str {
        "25519"
    }

    fn pub_len(&self) -> usize {
        32
    }

    fn priv_len(&self) -> usize {
        32
    }

    fn set(&mut self, privkey: &[u8]) {
        let mut bytes = Zeroizing::new([0; 32]);
        bytes.copy_from_slice(privkey);
        *self = KeyPair::new(*bytes);
    }

    fn generate(&mut self, rng: &mut dyn Random) -> Result<(), snow::Error> {
        let mut bytes = Zeroizing::new([0; 32]);
        rng.try_fill_bytes(&mut *bytes)?;
        *self = KeyPair::new(*bytes);
        Ok(())
    }

    fn pubkey(&self) -> &[u8] {
        self.public.as_bytes()
    }

    fn privkey(&self) -> &[u8] {
        self.secret.as_bytes()
    }

    fn dh(&self, pubkey: &[u8], out: &mut [u8]) -> Result<(), snow::Error> {
        let theirs: [u8; 32] = pubkey
            .get(..32)
            .and_then(|key| key.try_into().ok())
            .ok_or(snow::Error::Dh)?;
        let shared = self.secret.diffie_hellman(&PublicKey::from(theirs));
        if !shared.was_contributory() {
            return Err(snow::Error::Dh);
        }
        out[..32].copy_from_slice(shared.as_bytes());
        Ok(())
    }
}

struct ChaChaPoly(ChaCha20Poly1305);

/// Noise counts messages in the last eight bytes of the nonce, little end first.
fn nonce(n: u64) -> Nonce<ChaCha20Poly1305> {
    let mut bytes = [0; 12];
    bytes[4..].copy_from_slice(&n.to_le_bytes());
    bytes.into()
}

impl Cipher for ChaChaPoly {
    fn name(&self) -> &'static str {
        "ChaChaPoly"
    }

    fn set(&mut self, key: &[u8; 32]) {
        self.0 = ChaCha20Poly1305::new(key.into());
    }

    fn encrypt(&self, n: u64, ad: &[u8], plain: &[u8], out: &mut [u8]) -> usize {
        let (text, tag) = out[..plain.len() + TAG].split_at_mut(plain.len());
        text.copy_from_slice(plain);
        let sealed = self
            .0
            .encrypt_inout_detached(&nonce(n), ad, text.into())
            .expect("a Noise message is far below the cipher's limit");
        tag.copy_from_slice(&sealed);
        plain.len() + TAG
    }

    fn decrypt(
        &self,
        n: u64,
        ad: &[u8],
        sealed: &[u8],
        out: &mut [u8],
    ) -> Result<usize, snow::Error> {
        let (text, tag) = sealed
            .split_last_chunk::<TAG>()
            .ok_or(snow::Error::Decrypt)?;
        let out = out.get_mut(..text.len()).ok_or(snow::Error::Decrypt)?;
        out.copy_from_slice(text);
        self.0
            .decrypt_inout_detached(&nonce(n), ad, out.into(), tag.into())
            .map_err(|_| snow::Error::Decrypt)?;
        Ok(text.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_never_appear_in_debug_output() {
        let bytes = [0xa7; 32];
        let me = Identity::from_bytes(&bytes);
        assert_eq!(me.to_bytes(), bytes);
        let shown = format!("{me:?} {me:#?}").to_lowercase();
        assert!(!shown.contains("a7") && !shown.contains("167"), "{shown}");
    }

    // With such a key the shared secret is always zero, so anyone could work it out.
    #[test]
    fn a_public_key_that_hides_nothing_is_refused() {
        let ours = KeyPair::new([7; 32]);
        for weak in [0, 1] {
            let mut theirs = [0; 32];
            theirs[0] = weak;
            assert!(ours.dh(&theirs, &mut [0; 32]).is_err());
        }
    }

    #[test]
    fn talks_to_snow_with_its_own_keys() {
        for pattern in [
            "Noise_XXpsk0_25519_ChaChaPoly_SHA256",
            "Noise_IK_25519_ChaChaPoly_SHA256",
        ] {
            let (us, them) = (Identity::generate(), Identity::generate());
            let (our_public, their_public) = (us.public(), them.public());
            let their_key = them.to_bytes();
            let psk = [7; 32];
            let mut ours = us.noise(pattern, b"both").unwrap();
            let mut theirs = Builder::new(pattern.parse().unwrap())
                .local_private_key(&their_key)
                .unwrap()
                .prologue(b"both")
                .unwrap();
            if pattern.contains("psk0") {
                ours = ours.psk(0, &psk).unwrap();
                theirs = theirs.psk(0, &psk).unwrap();
            } else {
                ours = ours.remote_public_key(&their_public).unwrap();
            }
            let mut ours = ours.build_initiator().unwrap();
            let mut theirs = theirs.build_responder().unwrap();
            while !ours.is_handshake_finished() {
                let message = step(&mut ours, b"ping").unwrap();
                assert_eq!(read_step(&mut theirs, &message).unwrap(), b"ping");
                if !theirs.is_handshake_finished() {
                    let message = step(&mut theirs, b"pong").unwrap();
                    assert_eq!(read_step(&mut ours, &message).unwrap(), b"pong");
                }
            }
            assert_eq!(theirs.get_remote_static(), Some(&our_public[..]));

            let mut ours = ours.into_transport_mode().unwrap();
            let mut theirs = theirs.into_transport_mode().unwrap();
            let (mut sealed, mut open) = ([0; 100], [0; 100]);
            for text in [&b"first"[..], b"", b"third"] {
                let len = ours.write_message(text, &mut sealed).unwrap();
                let len = theirs.read_message(&sealed[..len], &mut open).unwrap();
                assert_eq!(&open[..len], text);
            }
        }
    }
}

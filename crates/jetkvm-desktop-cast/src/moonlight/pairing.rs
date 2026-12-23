//! Pairing with a TV: both sides prove to each other that they know the PIN the TV shows, and
//! then remember each other's certificate.
//!
//! The PIN never crosses the network.
//! Each side encrypts with a key made from it, and commits to a random secret and its own
//! certificate before it learns the other's, so a machine between the two cannot put its own
//! certificate in without knowing the PIN.

use aws_lc_rs::cipher::{
    AES_128, DecryptingKey, DecryptionContext, EncryptingKey, UnboundCipherKey,
};
use aws_lc_rs::digest::{SHA256, digest};

use crate::moonlight::identity::{Certificate, Identity};

/// The length of an AES block, and of each random value the two sides exchange.
const BLOCK: usize = 16;

/// Why a pairing ended.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PairingError {
    /// A message came before the one it answers, or has the wrong size.
    #[error("the TV sent an unexpected message")]
    Unexpected,
    /// The TV does not know the PIN, or is not the one that asked to pair.
    #[error("the TV did not prove that it knows the PIN")]
    Unproven,
    /// The TV cannot be remembered.
    #[error("the pairing cannot be saved")]
    Unsaved,
    /// A cryptographic operation failed.
    #[error("the cryptography failed")]
    Crypto,
}

/// A pairing underway with one TV.
pub(crate) struct Pairing {
    tv: Certificate,
    salt: [u8; BLOCK],
    key: Option<[u8; BLOCK]>,
    /// The computer's secret and its challenge to the TV.
    sent: Option<([u8; BLOCK], [u8; BLOCK])>,
    /// What the TV committed to, before it learned the computer's secret.
    commitment: Option<Vec<u8>>,
}

impl Pairing {
    pub(crate) fn new(tv: Certificate, salt: [u8; BLOCK]) -> Self {
        Self {
            tv,
            salt,
            key: None,
            sent: None,
            commitment: None,
        }
    }

    /// Takes the PIN the user read off the TV.
    pub(crate) fn enter_pin(&mut self, pin: &str) {
        let hash = digest(&SHA256, &[&self.salt, pin.as_bytes()].concat());
        self.key = hash.as_ref().first_chunk().copied();
    }

    /// Answers the TV's challenge, and challenges the TV.
    pub(crate) fn answer_challenge(
        &mut self,
        identity: &Identity,
        challenge: &[u8],
    ) -> Result<Vec<u8>, PairingError> {
        let key = self.key.ok_or(PairingError::Unexpected)?;
        let (secret, own_challenge) = (random()?, random()?);
        let challenge = decrypt(&key, challenge)?;
        let proof = [&challenge, identity.certificate().signature(), &secret].concat();
        let answer = [digest(&SHA256, &proof).as_ref(), &own_challenge].concat();
        self.sent = Some((secret, own_challenge));
        encrypt(&key, &answer)
    }

    /// Takes the TV's commitment, and reveals the computer's secret, signed.
    pub(crate) fn reveal_secret(
        &mut self,
        identity: &Identity,
        commitment: &[u8],
    ) -> Result<Vec<u8>, PairingError> {
        let key = self.key.ok_or(PairingError::Unexpected)?;
        let (secret, _) = self.sent.ok_or(PairingError::Unexpected)?;
        self.commitment = Some(decrypt(&key, commitment)?);
        let signature = identity.sign(&secret).ok_or(PairingError::Crypto)?;
        Ok([secret.as_slice(), &signature].concat())
    }

    /// Checks the TV's secret against its commitment, and returns its certificate, which it
    /// now has proven to own.
    pub(crate) fn finish(self, secret: &[u8]) -> Result<Certificate, PairingError> {
        let (_, own_challenge) = self.sent.ok_or(PairingError::Unexpected)?;
        let commitment = self.commitment.ok_or(PairingError::Unexpected)?;
        let (secret, signature) = secret
            .split_at_checked(BLOCK)
            .ok_or(PairingError::Unexpected)?;
        let proof = [&own_challenge, self.tv.signature(), secret].concat();
        let proven = digest(&SHA256, &proof).as_ref() == commitment;
        if proven && self.tv.signed(secret, signature) {
            Ok(self.tv)
        } else {
            Err(PairingError::Unproven)
        }
    }
}

fn random() -> Result<[u8; BLOCK], PairingError> {
    let mut bytes = [0; BLOCK];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| PairingError::Crypto)?;
    Ok(bytes)
}

/// Encrypts whole blocks, each on its own, as the protocol has it.
fn encrypt(key: &[u8; BLOCK], blocks: &[u8]) -> Result<Vec<u8>, PairingError> {
    let mut blocks = blocks.to_vec();
    UnboundCipherKey::new(&AES_128, key)
        .and_then(EncryptingKey::ecb)
        .and_then(|key| key.encrypt(&mut blocks))
        .map_err(|_| PairingError::Unexpected)?;
    Ok(blocks)
}

fn decrypt(key: &[u8; BLOCK], blocks: &[u8]) -> Result<Vec<u8>, PairingError> {
    let mut blocks = blocks.to_vec();
    UnboundCipherKey::new(&AES_128, key)
        .and_then(DecryptingKey::ecb)
        .and_then(|key| key.decrypt(&mut blocks, DecryptionContext::None).map(drop))
        .map_err(|_| PairingError::Unexpected)?;
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    const SALT: [u8; BLOCK] = [7; BLOCK];

    /// Plays the TV's side with the PIN it shows, and returns how the pairing ended.
    fn pair_as_tv(
        computer: &Identity,
        tv: &Identity,
        shown: &str,
        entered: &str,
    ) -> googletest::Result<std::result::Result<Certificate, PairingError>> {
        let mut pairing = Pairing::new(tv.certificate().clone(), SALT);
        pairing.enter_pin(entered);
        let hash = digest(&SHA256, &[&SALT, shown.as_bytes()].concat());
        let key: &[u8; BLOCK] = hash.as_ref().first_chunk().or_fail()?;

        let answer = pairing.answer_challenge(computer, &encrypt(key, &[1; BLOCK])?)?;
        let answer = decrypt(key, &answer)?;
        let (_, challenge) = answer.split_at_checked(32).or_fail()?;
        let secret = [3; BLOCK];
        let proof = [challenge, tv.certificate().signature(), &secret].concat();
        pairing.reveal_secret(computer, &encrypt(key, digest(&SHA256, &proof).as_ref())?)?;
        let signature = tv.sign(&secret).or_fail()?;
        Ok(pairing.finish(&[secret.as_slice(), &signature].concat()))
    }

    /// The right PIN pairs the TV that owns the certificate, and a wrong one pairs nothing.
    #[test]
    fn only_the_right_pin_pairs() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let computer = Identity::open(&directory.path().join("computer.pem"))?;
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        assert_that!(
            pair_as_tv(&computer, &tv, "1234", "1234")?,
            ok(eq(tv.certificate()))
        );
        assert_that!(
            pair_as_tv(&computer, &tv, "1234", "4321")?,
            err(eq(&PairingError::Unproven))
        );
        Ok(())
    }

    /// Nothing is answered before the user entered a PIN, or out of order.
    #[test]
    fn steps_out_of_order_are_refused() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let computer = Identity::open(&directory.path().join("computer.pem"))?;
        let mut pairing = Pairing::new(computer.certificate().clone(), SALT);
        let refused = err(eq(&PairingError::Unexpected));
        assert_that!(pairing.answer_challenge(&computer, &[0; BLOCK]), refused);
        pairing.enter_pin("1234");
        let refused = err(eq(&PairingError::Unexpected));
        assert_that!(pairing.reveal_secret(&computer, &[0; 32]), refused);
        assert_that!(pairing.finish(&[0; 32]), err(eq(&PairingError::Unexpected)));
        Ok(())
    }
}

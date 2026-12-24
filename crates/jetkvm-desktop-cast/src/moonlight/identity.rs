//! Who this computer is to the TVs, and which TVs it knows.
//!
//! One file holds all of it as PEM: the computer's RSA key and certificate, which the TVs
//! remember, and then the certificate of each paired TV.
//!
//! The file alone knows which TVs are paired, and is read whenever that matters.
//! So forgetting them is one change to it, which holds at once for everything that serves from
//! it, another copy of this program included.

use std::path::{Path, PathBuf};

use aws_lc_rs::digest;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{
    KeyPair as _, RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_SHA256, RsaKeyPair, UnparsedPublicKey,
};
use pem::Pem;
use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256, RsaKeySize};
use tokio_rustls::rustls;
use x509_parser::prelude::{FromDer as _, X509Certificate};

const CERTIFICATE: &str = "CERTIFICATE";
const PRIVATE_KEY: &str = "PRIVATE KEY";

/// Why the computer's identity cannot be used.
#[derive(Debug, thiserror::Error)]
pub(crate) enum IdentityError {
    /// The file cannot be read.
    #[error("reading {path} failed")]
    Read {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: std::io::Error,
    },
    /// The file cannot be written.
    #[error("writing {path} failed")]
    Write {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: std::io::Error,
    },
    /// The file holds no key and certificate this computer can use.
    #[error("{path} holds no usable key and certificate; delete it to start over")]
    Malformed {
        /// The file.
        path: PathBuf,
    },
    /// A new key or certificate cannot be made.
    #[error("creating a key and certificate failed")]
    Create(#[from] rcgen::Error),
    /// The certificate does not work for TLS.
    #[error("the computer's certificate cannot be used")]
    Certificate(#[source] rustls::Error),
}

/// An X.509 certificate with an RSA key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Certificate {
    der: Vec<u8>,
    signature: Vec<u8>,
    public_key: Vec<u8>,
}

impl Certificate {
    /// Reads the certificate in `der`, or `None` when it is none.
    pub(crate) fn from_der(der: &[u8]) -> Option<Self> {
        let (rest, certificate) = X509Certificate::from_der(der).ok()?;
        rest.is_empty().then(|| Self {
            der: der.to_vec(),
            signature: certificate.signature_value.data.to_vec(),
            public_key: certificate.public_key().subject_public_key.data.to_vec(),
        })
    }

    /// Reads the certificate in `text`, or `None` when it is none.
    pub(crate) fn from_pem(text: &[u8]) -> Option<Self> {
        let block = pem::parse(text).ok()?;
        (block.tag() == CERTIFICATE).then(|| Self::from_der(block.contents()))?
    }

    pub(crate) fn pem(&self) -> String {
        pem::encode(&Pem::new(CERTIFICATE, self.der.clone()))
    }

    pub(crate) fn der(&self) -> &[u8] {
        &self.der
    }

    /// The signature its issuer put on it.
    pub(crate) fn signature(&self) -> &[u8] {
        &self.signature
    }

    /// Whether the owner of the certificate's key signed `message`.
    pub(crate) fn signed(&self, message: &[u8], signature: &[u8]) -> bool {
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, &self.public_key)
            .verify(message, signature)
            .is_ok()
    }
}

/// The file with the computer's identity and its paired TVs, and what is still to do to it.
pub(crate) struct IdentityFile {
    path: PathBuf,
    /// Whether the user has forgotten the TVs and the file could not be written to say so.
    forgotten: bool,
}

impl IdentityFile {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            forgotten: false,
        }
    }

    /// Forgets every paired TV: at once where the file can be written, and before it is read
    /// again where not.
    ///
    /// What serves the TVs borrows this for as long as it lives, so no pairing that was
    /// underway here is left to save itself after that.
    pub(crate) fn forget(&mut self) {
        self.forgotten = true;
        if let Err(err) = self.settle() {
            tracing::error!(
                ?err,
                "the TVs with Moonlight are not forgotten in their file yet"
            );
        }
    }

    /// Reads the identity, or creates it, once the file names no TV the user has forgotten.
    pub(crate) fn open(&mut self) -> Result<Identity, IdentityError> {
        self.settle()?;
        Identity::open(&self.path)
    }

    fn settle(&mut self) -> Result<(), IdentityError> {
        if self.forgotten {
            Identity::forget(&self.path)?;
            self.forgotten = false;
        }
        Ok(())
    }
}

/// The computer's key and certificate, and the file that names the TVs paired with it.
pub(crate) struct Identity {
    path: PathBuf,
    key_der: Vec<u8>,
    key: RsaKeyPair,
    certificate: Certificate,
}

/// Reads the blocks of the file at `path`, or returns `None` when there is no such file.
fn read(path: &Path) -> Result<Option<Vec<Pem>>, IdentityError> {
    match std::fs::read(path) {
        Ok(text) => {
            let blocks = pem::parse_many(text).map_err(|_| IdentityError::Malformed {
                path: path.to_owned(),
            })?;
            Ok(Some(blocks))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(IdentityError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Reads the certificates of the paired TVs, which follow the computer's key and certificate in
/// the file's `blocks`, or returns `None` when one of them is none.
fn paired_in(blocks: &[Pem]) -> Option<Vec<Certificate>> {
    let paired = blocks.iter().skip(2);
    paired
        .map(|block| Certificate::from_der(block.contents()))
        .collect()
}

impl Identity {
    /// Reads the identity in the file at `path`, or creates it.
    pub(crate) fn open(path: &Path) -> Result<Self, IdentityError> {
        match read(path)? {
            Some(blocks) => Self::parse(path, &blocks).ok_or_else(|| IdentityError::Malformed {
                path: path.to_owned(),
            }),
            None => Self::create(path),
        }
    }

    fn parse(path: &Path, blocks: &[Pem]) -> Option<Self> {
        let [key, certificate, ..] = blocks else {
            return None;
        };
        // A file with a TV that cannot be read is damaged as a whole.
        paired_in(blocks)?;
        let certificate = Certificate::from_der(certificate.contents())?;
        let key_pair = RsaKeyPair::from_pkcs8(key.contents()).ok()?;
        (key_pair.public_key().as_ref() == certificate.public_key).then(|| Self {
            path: path.to_owned(),
            key_der: key.contents().to_vec(),
            key: key_pair,
            certificate,
        })
    }

    fn create(path: &Path) -> Result<Self, IdentityError> {
        let malformed = || IdentityError::Malformed {
            path: path.to_owned(),
        };
        let key = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_2048)?;
        let certificate = CertificateParams::default().self_signed(&key)?;
        let identity = Self {
            path: path.to_owned(),
            key: RsaKeyPair::from_pkcs8(&key.serialize_der()).map_err(|_| malformed())?,
            key_der: key.serialize_der(),
            certificate: Certificate::from_der(certificate.der()).ok_or_else(malformed)?,
        };
        identity.save(&[])?;
        Ok(identity)
    }

    /// Forgets every TV paired in the file at `path`, and keeps the computer's key and
    /// certificate where they can be read.
    pub(crate) fn forget(path: &Path) -> Result<(), IdentityError> {
        let identity = match read(path) {
            Ok(None) => return Ok(()),
            Ok(Some(blocks)) => Self::parse(path, &blocks),
            Err(IdentityError::Malformed { .. }) => None,
            Err(err) => return Err(err),
        };
        match identity {
            Some(identity) => identity.save(&[]),
            // Nothing tells the TVs in a damaged file from the rest of it, so it goes as a whole.
            None => std::fs::remove_file(path).map_err(|source| IdentityError::Write {
                path: path.to_owned(),
                source,
            }),
        }
    }

    /// Replaces the file in one step, with these `paired` TVs, readable by its owner alone.
    fn save(&self, paired: &[Certificate]) -> Result<(), IdentityError> {
        let blocks: Vec<_> = std::iter::once(Pem::new(PRIVATE_KEY, self.key_der.clone()))
            .chain(
                std::iter::once(&self.certificate)
                    .chain(paired)
                    .map(|certificate| Pem::new(CERTIFICATE, certificate.der.clone())),
            )
            .collect();
        let text = pem::encode_many(&blocks);
        crate::replace_file(&self.path, text.as_bytes()).map_err(|source| IdentityError::Write {
            path: self.path.clone(),
            source,
        })
    }

    pub(crate) fn certificate(&self) -> &Certificate {
        &self.certificate
    }

    pub(crate) fn key_der(&self) -> &[u8] {
        &self.key_der
    }

    /// A name for this computer that stays the same as long as its certificate.
    pub(crate) fn id(&self) -> String {
        let hash = digest::digest(&digest::SHA256, self.certificate.der());
        hex::encode(hash.as_ref().first_chunk::<8>().unwrap_or(&[0; 8]))
    }

    /// Signs `message` with the computer's key, or returns `None` when that fails.
    pub(crate) fn sign(&self, message: &[u8]) -> Option<Vec<u8>> {
        let mut signature = vec![0; self.key.public_modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                message,
                &mut signature,
            )
            .ok()?;
        Some(signature)
    }

    /// Reads the TVs the file names now.
    pub(crate) fn paired(&self) -> Result<Vec<Certificate>, IdentityError> {
        let Some(blocks) = read(&self.path)? else {
            return Ok(Vec::new());
        };
        paired_in(&blocks).ok_or_else(|| IdentityError::Malformed {
            path: self.path.clone(),
        })
    }

    /// Whether the file names the TV with this `certificate` now.
    pub(crate) fn is_paired(&self, certificate: &[u8]) -> bool {
        self.paired()
            .inspect_err(|err| tracing::warn!(?err, "the paired TVs cannot be read"))
            .is_ok_and(|paired| paired.iter().any(|tv| tv.der == certificate))
    }

    /// Pairs `tv`, unless that cannot be saved.
    pub(crate) fn pair(&mut self, tv: Certificate) -> Result<(), IdentityError> {
        let mut paired = self.paired()?;
        if !paired.contains(&tv) {
            paired.push(tv);
            self.save(&paired)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The key, the certificate and the paired TVs are the same after a restart, and only the
    /// user can read the file.
    #[test]
    fn an_identity_and_its_tvs_survive_a_restart() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("tv").join("identity.pem");
        let mut identity = Identity::open(&path)?;
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        identity.pair(tv.certificate().clone())?;

        let again = Identity::open(&path)?;
        assert_that!(again.id(), eq(&identity.id()));
        assert_that!(again.is_paired(tv.certificate().der()), eq(true));
        let signature = again.sign(b"message").or_fail()?;
        assert_that!(
            identity.certificate().signed(b"message", &signature),
            eq(true)
        );
        assert_that!(
            identity.certificate().signed(b"other", &signature),
            eq(false)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_that!(
                std::fs::metadata(&path)?.permissions().mode() & 0o777,
                eq(0o600)
            );
        }

        // Forgetting the TVs keeps who the computer is.
        Identity::forget(&path)?;
        let forgotten = Identity::open(&path)?;
        assert_that!(forgotten.id(), eq(&identity.id()));
        assert_that!(forgotten.paired()?, is_empty());
        Ok(())
    }

    /// Forgetting the TVs takes no port and no time: it holds at once for an identity that was
    /// opened before, as another copy of the program has it while it serves the TVs from
    /// Moonlight's ports.
    #[test]
    fn forgetting_holds_at_once_whoever_has_the_ports() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("identity.pem");
        let mut serving = Identity::open(&path)?;
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        let other = Identity::open(&directory.path().join("other.pem"))?;
        serving.pair(tv.certificate().clone())?;
        assert_that!(serving.is_paired(tv.certificate().der()), eq(true));

        IdentityFile::new(path.clone()).forget();
        assert_that!(Identity::open(&path)?.paired()?, is_empty());
        assert_that!(serving.is_paired(tv.certificate().der()), eq(false));

        // A TV that pairs after that does not bring the forgotten one back.
        serving.pair(other.certificate().clone())?;
        assert_that!(serving.paired()?, elements_are![eq(other.certificate())]);
        Ok(())
    }

    /// TVs the user has forgotten stay forgotten when their file cannot be written at first: it
    /// is written before anything reads who is in it.
    #[test]
    fn forgotten_tvs_stay_forgotten() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("identity.pem");
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        Identity::open(&path)?.pair(tv.certificate().clone())?;
        let mut file = IdentityFile::new(path.clone());

        // A directory is in the file's place for a while.
        let kept = directory.path().join("kept.pem");
        std::fs::rename(&path, &kept)?;
        std::fs::create_dir(&path)?;
        file.forget();
        assert_that!(file.open().err(), some(anything()));
        std::fs::remove_dir(&path)?;
        std::fs::rename(&kept, &path)?;
        assert_that!(Identity::open(&path)?.paired()?, len(eq(1)));

        assert_that!(file.open()?.paired()?, is_empty());
        assert_that!(Identity::open(&path)?.paired()?, is_empty());
        Ok(())
    }

    /// A TV whose pairing cannot be saved is not paired.
    #[test]
    fn only_a_saved_pairing_counts() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("identity.pem");
        let mut identity = Identity::open(&path)?;
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        // A file cannot replace a directory.
        std::fs::remove_file(&path)?;
        std::fs::create_dir(&path)?;
        assert_that!(identity.pair(tv.certificate().clone()), err(anything()));
        std::fs::remove_dir(&path)?;
        assert_that!(identity.paired()?, is_empty());
        identity.pair(tv.certificate().clone())?;
        assert_that!(identity.paired()?, len(eq(1)));
        Ok(())
    }

    /// A damaged file is reported and left alone, as a new identity would unpair every TV, until
    /// the user forgets them.
    #[test]
    fn a_damaged_file_is_not_replaced() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("identity.pem");
        std::fs::write(&path, "not a key")?;
        assert_that!(
            Identity::open(&path).err(),
            some(matches_pattern!(IdentityError::Malformed { .. }))
        );
        assert_that!(std::fs::read_to_string(&path)?, eq("not a key"));

        // Forgetting the TVs is what makes room for a new one.
        IdentityFile::new(path.clone()).forget();
        assert_that!(path.exists(), eq(false));
        Ok(())
    }
}

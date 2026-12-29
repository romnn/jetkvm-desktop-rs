//! The weakest encryption that a session takes.

use std::sync::Arc;

use str0m::RtcConfig;
use str0m::crypto::dtls::SrtpProfile;

use super::dtls;

/// The weakest encryption that a session takes, for the media and for the data channels.
///
/// The client offers this one first and only stronger ones after it, so a device that has none of them is
/// not connected to at all.
/// The side that runs the DTLS server chooses among them:
///
/// - Through a JetKVM, that is this client, whose first choice counts.
/// - OS Services takes the cheapest for a computer, which is AES-128-GCM if that is offered.
///
/// The variants go from the weakest to the strongest and are named after the profiles of SRTP, which
/// encrypts the media.
/// AES-128 in counter mode costs a JetKVM the least CPU per megabit of the three, which leaves it more room
/// for encoding.
/// DTLS encrypts the data channels itself, and always takes AES-128 or better.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    strum::Display,
    strum::EnumString,
    strum::VariantArray,
    serde::Deserialize,
    serde::Serialize,
)]
#[strum(serialize_all = "kebab-case")]
#[serde(rename_all = "kebab-case")]
pub enum Cipher {
    /// `SRTP_AES128_CM_HMAC_SHA1_80`: AES-128 in counter mode with an 80-bit HMAC-SHA1 tag.
    #[default]
    Aes128Cm,
    /// `AEAD_AES_128_GCM`: AES-128 in Galois/counter mode.
    Aes128Gcm,
    /// `AEAD_AES_256_GCM`: AES-256 in Galois/counter mode.
    Aes256Gcm,
}

impl Cipher {
    /// Has `config` offer and take nothing weaker than this cipher.
    pub(super) fn apply(self, config: RtcConfig) -> RtcConfig {
        use SrtpProfile::{AEAD_AES_128_GCM, AEAD_AES_256_GCM, AES128_CM_SHA1_80};
        match self {
            Self::Aes128Cm => {
                config.set_srtp_profiles(&[AES128_CM_SHA1_80, AEAD_AES_128_GCM, AEAD_AES_256_GCM])
            }
            Self::Aes128Gcm => config.set_srtp_profiles(&[AEAD_AES_128_GCM, AEAD_AES_256_GCM]),
            Self::Aes256Gcm => config
                .set_srtp_profiles(&[AEAD_AES_256_GCM])
                .set_crypto_provider(Arc::new(dtls::with_aes_256_alone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;

    use googletest::prelude::*;
    use strum::VariantArray as _;

    use super::*;

    /// Each choice is offered first, then what is stronger, and never anything weaker.
    #[test]
    fn nothing_weaker_than_the_choice_is_offered() {
        use SrtpProfile::{AEAD_AES_128_GCM, AEAD_AES_256_GCM, AES128_CM_SHA1_80};
        for (cipher, offered) in [
            (
                Cipher::Aes128Cm,
                &[AES128_CM_SHA1_80, AEAD_AES_128_GCM, AEAD_AES_256_GCM][..],
            ),
            (Cipher::Aes128Gcm, &[AEAD_AES_128_GCM, AEAD_AES_256_GCM]),
            (Cipher::Aes256Gcm, &[AEAD_AES_256_GCM]),
        ] {
            let config = cipher.apply(RtcConfig::new());
            assert_that!(config.srtp_profiles(), eq(offered), "{cipher}");
        }
    }

    /// The names the command line takes round-trip, and the default is the cheapest.
    #[test]
    fn names_round_trip() {
        for &cipher in Cipher::VARIANTS {
            assert_that!(Cipher::from_str(&cipher.to_string()), ok(eq(cipher)));
        }
        assert_that!(Cipher::from_str("aes128-cm"), ok(eq(Cipher::Aes128Cm)));
        assert_that!(Cipher::default(), eq(Cipher::Aes128Cm));
    }
}

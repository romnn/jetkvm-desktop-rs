//! The SRTP protection profile that encrypts the media.

use str0m::crypto::dtls::SrtpProfile;

/// The SRTP protection profile the client prefers for media.
///
/// The client offers every profile, this one first, so no choice can fail the connection.
/// The side that runs the DTLS server chooses: the device's firmware answers as the DTLS
/// client, which leaves the choice to this client and its order, while a device that ran
/// the server would apply its own order instead.
/// AES-128 in counter mode costs the device the least CPU per megabit of the three, which
/// leaves it more room for encoding.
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
    /// Every profile in the order the client offers them: this one, then the others from
    /// the cheapest.
    pub(crate) fn preference(self) -> [SrtpProfile; 3] {
        use SrtpProfile::{AEAD_AES_128_GCM, AEAD_AES_256_GCM, AES128_CM_SHA1_80};
        match self {
            Self::Aes128Cm => [AES128_CM_SHA1_80, AEAD_AES_128_GCM, AEAD_AES_256_GCM],
            Self::Aes128Gcm => [AEAD_AES_128_GCM, AES128_CM_SHA1_80, AEAD_AES_256_GCM],
            Self::Aes256Gcm => [AEAD_AES_256_GCM, AES128_CM_SHA1_80, AEAD_AES_128_GCM],
        }
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;

    use googletest::prelude::*;
    use strum::VariantArray as _;

    use super::*;

    /// Each choice is offered first, and every other profile stays offered behind it, so a
    /// device without the chosen one still connects.
    #[test]
    fn each_choice_leads_and_keeps_every_profile() {
        let profile = |cipher| match cipher {
            Cipher::Aes128Cm => SrtpProfile::AES128_CM_SHA1_80,
            Cipher::Aes128Gcm => SrtpProfile::AEAD_AES_128_GCM,
            Cipher::Aes256Gcm => SrtpProfile::AEAD_AES_256_GCM,
        };
        for &cipher in Cipher::VARIANTS {
            let preference = cipher.preference();
            assert_that!(preference.first(), some(eq(&profile(cipher))), "{cipher}");
            assert_that!(
                preference,
                unordered_elements_are![
                    eq(SrtpProfile::AES128_CM_SHA1_80),
                    eq(SrtpProfile::AEAD_AES_128_GCM),
                    eq(SrtpProfile::AEAD_AES_256_GCM),
                ],
                "{cipher}"
            );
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

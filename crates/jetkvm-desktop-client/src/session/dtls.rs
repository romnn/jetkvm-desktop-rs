//! DTLS with AES-256 alone.
//!
//! DTLS encrypts the data channels, with a cipher suite that is negotiated apart from the SRTP profile of the
//! media.
//! str0m offers all that its DTLS library has, AES-128 first, and has no setting for them.
//! So this does what its provider does, with the same library, and leaves the others out.

use std::sync::Arc;
use std::time::Instant;

use dimpl::crypto::Dtls12CipherSuite;
use str0m::config::DtlsVersion;
use str0m::crypto::dtls::{
    DtlsCert, DtlsImplError, DtlsInstance, DtlsOutput, DtlsProvider, ProtocolVersion, SrtpProfile,
};
use str0m::crypto::{CryptoError, CryptoProvider, from_feature_flags};

/// Returns str0m's crypto provider, whose DTLS takes nothing but AES-256.
pub(super) fn with_aes_256_alone() -> CryptoProvider {
    CryptoProvider {
        dtls_provider: &Aes256,
        ..from_feature_flags()
    }
}

#[derive(Debug)]
struct Aes256;

impl DtlsProvider for Aes256 {
    fn generate_certificate(&self) -> Option<DtlsCert> {
        from_feature_flags().dtls_provider.generate_certificate()
    }

    fn new_dtls(
        &self,
        certificate: &DtlsCert,
        now: Instant,
        _version: DtlsVersion,
        mtu: Option<usize>,
        srtp_profiles: &[SrtpProfile],
    ) -> Result<Box<dyn DtlsInstance>, CryptoError> {
        let mut config = dimpl::Config::builder()
            // ICE has shown already that the other side is where it says.
            .use_server_cookie(false)
            .srtp_profiles(srtp_profiles)
            .dtls12_cipher_suites(&[Dtls12CipherSuite::ECDHE_ECDSA_AES256_GCM_SHA384]);
        if let Some(mtu) = mtu {
            config = config.mtu(mtu);
        }
        let config = config
            .build()
            .map_err(|err| CryptoError::Other(err.to_string()))?;
        let dtls = dimpl::Dtls::new_12(Arc::new(config), certificate.clone(), now);
        Ok(Box::new(Dtls(dtls)))
    }
}

#[derive(Debug)]
struct Dtls(dimpl::Dtls);

impl DtlsInstance for Dtls {
    fn set_active(&mut self, active: bool) {
        self.0.set_active(active);
    }

    fn handle_packet(&mut self, packet: &[u8]) -> Result<(), DtlsImplError> {
        self.0.handle_packet(packet)
    }

    fn poll_output<'a>(&mut self, buffer: &'a mut [u8]) -> DtlsOutput<'a> {
        self.0.poll_output(buffer)
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), DtlsImplError> {
        self.0.handle_timeout(now)
    }

    fn send_application_data(&mut self, data: &[u8]) -> Result<usize, DtlsImplError> {
        self.0.send_application_data(data)
    }

    fn is_active(&self) -> bool {
        self.0.is_active()
    }

    fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.0.protocol_version()
    }

    fn is_closing(&self) -> bool {
        self.0.is_closing()
    }

    fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    fn close(&mut self) -> Result<(), DtlsImplError> {
        self.0.close()
    }
}

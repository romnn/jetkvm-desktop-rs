//! OPAQUE as ADR 38 sets it up for the code and ADR 90 for the password of a computer, from the secret to
//! the check that both sides know it.
//!
//! The service registers the secret with itself, so only the three messages of a login travel.

use std::fmt;

use argon2::Argon2;
use opaque_ke::ciphersuite::CipherSuite;
use opaque_ke::errors::{InternalError, ProtocolError};
use opaque_ke::generic_array::{ArrayLength, GenericArray};
use opaque_ke::ksf::Ksf;
use opaque_ke::{
    ClientLogin, ClientLoginFinishParameters, ClientRegistration,
    ClientRegistrationFinishParameters, CredentialFinalization, CredentialRequest,
    CredentialResponse, Identifiers, Ristretto255, ServerLogin, ServerLoginParameters,
    ServerRegistration, ServerSetup, TripleDh,
};
use rand::rngs::OsRng;
use zeroize::Zeroizing;

/// The lengths of the three messages.
pub(crate) const KE1: usize = 96;
pub(crate) const KE2: usize = 320;
pub(crate) const KE3: usize = 64;

/// The lengths of the two parts of a registration.
pub(crate) const SETUP: usize = 128;
pub(crate) const RECORD: usize = 192;

/// What the two sides prove that they know.
#[derive(Clone, Copy, Default)]
pub(crate) enum Profile {
    /// The code is not stretched: whoever could read the registration could read the code as well.
    #[default]
    Code,
    /// The password of the computer, whose registration lies in a file.
    Password,
}

impl Profile {
    fn credential(self) -> &'static [u8] {
        match self {
            Self::Code => b"os-services-direct/1",
            Self::Password => b"os-services-direct/1 password",
        }
    }
}

/// The key stretching, which `opaque-ke` takes from [`Default`] where it is not handed over.
impl Ksf for Profile {
    fn hash<L: ArrayLength<u8>>(
        &self,
        input: GenericArray<u8, L>,
    ) -> Result<GenericArray<u8, L>, InternalError> {
        match self {
            Self::Code => Ok(input),
            Self::Password => {
                let mut stretched = GenericArray::default();
                argon2::Params::new(64 * 1024, 3, 4, None)
                    .map(|cost| {
                        Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, cost)
                    })
                    .and_then(|argon2| argon2.hash_password_into(&input, &[0; 16], &mut stretched))
                    .map_err(|_| InternalError::KsfError)?;
                Ok(stretched)
            }
        }
    }
}

struct Suite;

impl CipherSuite for Suite {
    type OprfCs = Ristretto255;
    type KeyExchange = TripleDh<Ristretto255, sha2::Sha512>;
    type Ksf = Profile;
}

/// What the service has of a secret.
#[derive(Clone)]
pub(crate) struct Registration {
    profile: Profile,
    setup: ServerSetup<Suite>,
    record: ServerRegistration<Suite>,
}

/// The service between KE2 and KE3.
pub(crate) struct ServiceState(ServerLogin<Suite>);

/// The viewer between KE1 and KE2.
pub(crate) struct ViewerState {
    profile: Profile,
    login: ClientLogin<Suite>,
    secret: Zeroizing<Vec<u8>>,
}

/// KE1, once it is known to be one.
pub(crate) struct Request(CredentialRequest<Suite>);

/// A message for the other side, and what this one keeps to read the next.
pub(crate) struct Step<State, const N: usize> {
    pub message: [u8; N],
    pub state: State,
}

impl Request {
    pub(crate) fn read(ke1: &[u8; KE1]) -> Result<Self, ProtocolError> {
        CredentialRequest::deserialize(ke1).map(Self)
    }
}

impl Registration {
    pub(crate) fn new(profile: Profile, secret: &[u8]) -> Result<Self, ProtocolError> {
        let setup = ServerSetup::new(&mut OsRng);
        let viewer = ClientRegistration::start(&mut OsRng, secret)?;
        let service = ServerRegistration::start(&setup, viewer.message, profile.credential())?;
        let parameters =
            ClientRegistrationFinishParameters::new(Identifiers::default(), Some(&profile));
        let upload = viewer
            .state
            .finish(&mut OsRng, secret, service.message, parameters)?;
        Ok(Self {
            profile,
            setup,
            record: ServerRegistration::finish(upload.message),
        })
    }

    /// Reads the two parts in the form that `opaque-ke` writes them.
    pub(crate) fn read(
        profile: Profile,
        setup: &[u8],
        record: &[u8],
    ) -> Result<Self, ProtocolError> {
        Ok(Self {
            profile,
            setup: ServerSetup::deserialize(setup)?,
            record: ServerRegistration::deserialize(record)?,
        })
    }

    /// Writes the two parts, one after the other.
    pub(crate) fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let setup = Zeroizing::new(self.setup.serialize());
        let record = Zeroizing::new(self.record.serialize());
        Zeroizing::new([setup.as_slice(), record.as_slice()].concat())
    }

    /// Answers KE1 with KE2.
    pub(crate) fn answer(
        &self,
        Request(request): Request,
        context: &[u8],
    ) -> Result<Step<ServiceState, KE2>, ProtocolError> {
        let started = ServerLogin::start(
            &mut OsRng,
            &self.setup,
            Some(self.record.clone()),
            request,
            self.profile.credential(),
            in_context(context),
        )?;
        Ok(Step {
            message: exactly(&started.message.serialize())?,
            state: ServiceState(started.state),
        })
    }
}

impl ServiceState {
    /// Checks KE3, which only a viewer that knows the secret can make.
    pub(crate) fn finish(self, ke3: &[u8; KE3], context: &[u8]) -> Result<(), ProtocolError> {
        let Self(login) = self;
        let message = CredentialFinalization::deserialize(ke3)?;
        login.finish(message, in_context(context))?;
        Ok(())
    }
}

impl ViewerState {
    /// Makes KE1.
    pub(crate) fn start(profile: Profile, secret: &[u8]) -> Result<Step<Self, KE1>, ProtocolError> {
        let started = ClientLogin::start(&mut OsRng, secret)?;
        Ok(Step {
            message: exactly(&started.message.serialize())?,
            state: Self {
                profile,
                login: started.state,
                secret: Zeroizing::new(secret.to_vec()),
            },
        })
    }

    /// Checks KE2, which only a service that knows the secret can make, and returns KE3.
    ///
    /// This stretches a password, which takes a while.
    pub(crate) fn finish(
        self,
        ke2: &[u8; KE2],
        context: &[u8],
    ) -> Result<[u8; KE3], ProtocolError> {
        let finished = self.login.finish(
            &mut OsRng,
            &self.secret,
            CredentialResponse::deserialize(ke2)?,
            ClientLoginFinishParameters {
                context: Some(context),
                ksf: Some(&self.profile),
                ..ClientLoginFinishParameters::default()
            },
        )?;
        exactly(&finished.message.serialize())
    }
}

/// Shows nothing of the secret or of what it is checked with.
impl fmt::Debug for ViewerState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ViewerState(…)")
    }
}

fn exactly<const N: usize>(message: &[u8]) -> Result<[u8; N], ProtocolError> {
    message
        .try_into()
        .map_err(|_| ProtocolError::SerializationError)
}

fn in_context(context: &[u8]) -> ServerLoginParameters<'_, 'static> {
    ServerLoginParameters {
        context: Some(context),
        ..ServerLoginParameters::default()
    }
}

/// The states of a fixed exchange, in the form that `opaque-ke` writes them.
#[cfg(test)]
pub(crate) mod fixed {
    use super::{Profile, ServiceState, ViewerState};
    use opaque_ke::errors::ProtocolError;
    use opaque_ke::{ClientLogin, ServerLogin};
    use zeroize::Zeroizing;

    pub(crate) fn service(state: &[u8]) -> Result<ServiceState, ProtocolError> {
        ServerLogin::deserialize(state).map(ServiceState)
    }

    pub(crate) fn viewer(
        profile: Profile,
        state: &[u8],
        secret: &[u8],
    ) -> Result<ViewerState, ProtocolError> {
        Ok(ViewerState {
            profile,
            login: ClientLogin::deserialize(state)?,
            secret: Zeroizing::new(secret.to_vec()),
        })
    }
}

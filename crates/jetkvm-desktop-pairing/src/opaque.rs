//! OPAQUE as ADR 38 sets it up, from the code to the check that both sides know it.
//!
//! The service registers the code with itself, so only the three messages of a login travel.

use opaque_ke::ciphersuite::CipherSuite;
use opaque_ke::errors::ProtocolError;
use opaque_ke::ksf::Identity;
use opaque_ke::{
    ClientLogin, ClientLoginFinishParameters, ClientRegistration,
    ClientRegistrationFinishParameters, CredentialFinalization, CredentialRequest,
    CredentialResponse, Ristretto255, ServerLogin, ServerLoginParameters, ServerRegistration,
    ServerSetup, TripleDh,
};
use rand::rngs::OsRng;

use crate::Code;

/// The lengths of the three messages.
pub(crate) const KE1: usize = 96;
pub(crate) const KE2: usize = 320;
pub(crate) const KE3: usize = 64;

const CREDENTIAL: &[u8] = b"os-services-direct/1";

struct Suite;

/// The code is not stretched: whoever could read the registration could read the code as well.
impl CipherSuite for Suite {
    type OprfCs = Ristretto255;
    type KeyExchange = TripleDh<Ristretto255, sha2::Sha512>;
    type Ksf = Identity;
}

/// What the service has of a code.
pub(crate) struct Registration {
    setup: ServerSetup<Suite>,
    record: ServerRegistration<Suite>,
}

/// The service between KE2 and KE3.
pub(crate) struct ServiceState(ServerLogin<Suite>);

/// The viewer between KE1 and KE2.
pub(crate) struct ViewerState {
    login: ClientLogin<Suite>,
    code: Code,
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
    pub(crate) fn new(code: &Code) -> Result<Self, ProtocolError> {
        let code = code.as_str().as_bytes();
        let setup = ServerSetup::new(&mut OsRng);
        let viewer = ClientRegistration::start(&mut OsRng, code)?;
        let service = ServerRegistration::start(&setup, viewer.message, CREDENTIAL)?;
        let parameters = ClientRegistrationFinishParameters::default();
        let upload = viewer
            .state
            .finish(&mut OsRng, code, service.message, parameters)?;
        Ok(Self {
            setup,
            record: ServerRegistration::finish(upload.message),
        })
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
            CREDENTIAL,
            in_context(context),
        )?;
        Ok(Step {
            message: exactly(&started.message.serialize())?,
            state: ServiceState(started.state),
        })
    }
}

impl ServiceState {
    /// Checks KE3, which only a viewer that knows the code can make.
    pub(crate) fn finish(&self, ke3: &[u8; KE3], context: &[u8]) -> Result<(), ProtocolError> {
        let Self(login) = self;
        let message = CredentialFinalization::deserialize(ke3)?;
        login.clone().finish(message, in_context(context))?;
        Ok(())
    }
}

impl ViewerState {
    /// Makes KE1.
    pub(crate) fn start(code: &Code) -> Result<Step<Self, KE1>, ProtocolError> {
        let started = ClientLogin::start(&mut OsRng, code.as_str().as_bytes())?;
        Ok(Step {
            message: exactly(&started.message.serialize())?,
            state: Self {
                login: started.state,
                code: code.clone(),
            },
        })
    }

    /// Checks KE2, which only a service that knows the code can make, and returns KE3.
    pub(crate) fn finish(
        &self,
        ke2: &[u8; KE2],
        context: &[u8],
    ) -> Result<[u8; KE3], ProtocolError> {
        let finished = self.login.clone().finish(
            &mut OsRng,
            self.code.as_str().as_bytes(),
            CredentialResponse::deserialize(ke2)?,
            ClientLoginFinishParameters {
                context: Some(context),
                ..ClientLoginFinishParameters::default()
            },
        )?;
        exactly(&finished.message.serialize())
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
    use super::{Code, Registration, ServiceState, ViewerState};
    use opaque_ke::errors::ProtocolError;
    use opaque_ke::{ClientLogin, ServerLogin, ServerRegistration, ServerSetup};

    pub(crate) fn registration(setup: &[u8], record: &[u8]) -> Result<Registration, ProtocolError> {
        Ok(Registration {
            setup: ServerSetup::deserialize(setup)?,
            record: ServerRegistration::deserialize(record)?,
        })
    }

    pub(crate) fn service(state: &[u8]) -> Result<ServiceState, ProtocolError> {
        ServerLogin::deserialize(state).map(ServiceState)
    }

    pub(crate) fn viewer(state: &[u8], code: Code) -> Result<ViewerState, ProtocolError> {
        let login = ClientLogin::deserialize(state)?;
        Ok(ViewerState { login, code })
    }
}

//! Where the viewer connects, and whom it expects there.

use color_eyre::eyre;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::pairing::PublicKey;
use jetkvm_desktop_client::session::{Destination, Expected};

use crate::pairing::{Keyring, KnownKey};
use crate::password_file::PasswordFile;

/// Whom a connection is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whom {
    /// Whatever is at the address that the user typed: a JetKVM, or a computer that this viewer knows.
    Anybody,
    JetKvm,
    /// A computer that runs OS Services: the one with this key, or else any that this viewer knows.
    Computer(Option<KnownKey>),
    /// A computer that runs OS Services, but nobody can tell which one, for this reason.
    /// So nothing connects there until the user has changed that and starts anew.
    Unclear(String),
}

impl Whom {
    /// Returns the key that the computer has to prove, once that is known.
    pub fn key(&self) -> Option<&KnownKey> {
        match self {
            Self::Computer(known) => known.as_ref(),
            Self::Anybody | Self::JetKvm | Self::Unclear(_) => None,
        }
    }
}

/// Where one connection goes, and whom it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Goal {
    /// The addresses where that may be, the likeliest first.
    pub addresses: Vec<DeviceAddress>,
    pub whom: Whom,
}

impl Goal {
    /// Whether one of its addresses is where `address` leads.
    pub fn is_at(&self, address: &DeviceAddress) -> bool {
        self.addresses.iter().any(|own| address.leads_to(own))
    }

    /// Returns what the client needs to connect there.
    ///
    /// # Errors
    ///
    /// Fails when nobody can tell who is expected.
    pub fn destination(&self) -> eyre::Result<Destination> {
        let expected = match &self.whom {
            Whom::Anybody => Expected::Any,
            Whom::JetKvm => Expected::JetKvm,
            Whom::Computer(known) => Expected::Computer(known.as_ref().map(|known| known.key)),
            Whom::Unclear(reason) => eyre::bail!("{reason}"),
        };
        Ok(Destination {
            addresses: self.addresses.clone(),
            expected,
        })
    }
}

/// The ways to a device, each of which carries whom it leads to.
#[derive(Debug, Clone)]
pub struct Route {
    /// What the user calls it: the name of the connection or of the computer, or else the address.
    pub name: String,
    /// The one way to it, or its JetKVM.
    pub main: Goal,
    /// The file with the password of its JetKVM, which nothing else gets.
    pub password_file: Option<PasswordFile>,
    /// OS Services on it, beside its JetKVM.
    pub direct: Option<Goal>,
    pub keyring: Keyring,
}

impl Route {
    /// Returns the way to OS Services, or the one way where nobody knows yet what is there.
    pub fn to_computer(&self) -> &Goal {
        self.direct.as_ref().unwrap_or(&self.main)
    }

    fn to_computer_mut(&mut self) -> &mut Goal {
        self.direct.as_mut().unwrap_or(&mut self.main)
    }

    /// Expects the computer with this key from now on, which a code has made known.
    pub fn expect(&mut self, key: PublicKey) {
        let known = self.keyring.known(key);
        self.to_computer_mut().whom = Whom::Computer(Some(known));
    }

    /// Adds an address where the computer may be too, after those it has.
    pub fn also_at(&mut self, address: DeviceAddress) {
        let Goal { addresses, .. } = self.to_computer_mut();
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }

    /// Returns every address where it may answer.
    pub fn addresses(&self) -> impl Iterator<Item = &DeviceAddress> {
        let direct = self.direct.iter().flat_map(|goal| &goal.addresses);
        self.main.addresses.iter().chain(direct)
    }

    /// Whether its name is that of the computer, and not only the address of its JetKVM.
    pub fn names_computer(&self) -> bool {
        let is_address = self.name.parse::<DeviceAddress>().is_ok_and(|name| {
            let mut own = self.main.addresses.iter();
            own.any(|address| name.leads_to(address))
        });
        self.direct.is_some() || !is_address
    }

    /// Returns the address that is shown for it.
    pub fn address(&self) -> String {
        let address = self.main.addresses.first();
        address.map_or_else(|| self.name.clone(), ToString::to_string)
    }
}

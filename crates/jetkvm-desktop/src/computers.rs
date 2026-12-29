//! The computers that this viewer knows, as the list shows them, and the one that is connected.

use crate::NAME;
use crate::config::{Identity, Target};

/// What the menu of the computers says besides their names.
pub const ADD: &str = "Add Computer…";
pub const DISCONNECT: &str = "Disconnect";

/// The computers to choose from, in the menu bar and at the top of the side window.
#[derive(Debug, Clone, Default)]
pub struct Computers {
    /// Those that are saved, in the order and with the names of the list.
    pub saved: Vec<Known>,
    /// The one that the viewer is for, if one is open.
    /// It is not among the others when the user typed the address of another.
    pub current: Option<Known>,
}

/// A computer in the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub identity: Identity,
    /// What the user reads, which may be the same for two.
    pub name: String,
    /// Whether that is what the computer is called, and not only the address of its JetKVM.
    pub names_computer: bool,
}

/// Where the user wants to go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Go {
    /// To this computer, which is saved.
    To(Identity),
    /// To those that the menu does not have.
    Add,
    /// Back to the list, with nothing connected.
    ToList,
    /// Out of the app.
    Quit,
}

impl Computers {
    /// Returns those that are `saved`, and the `current` one.
    pub fn of(saved: &[Target], current: Option<&Target>) -> Self {
        let known = |Target {
                         identity, route, ..
                     }: &Target| Known {
            identity: identity.clone(),
            name: route.name.clone(),
            names_computer: route.names_computer(),
        };
        let saved: Vec<_> = saved.iter().map(known).collect();
        let current = current.map(|target| {
            // The user may have typed the address of one, which has its name in the list.
            let same = saved.iter().find(|saved| saved.identity == target.identity);
            same.cloned().unwrap_or_else(|| known(target))
        });
        Self { saved, current }
    }

    /// Returns the title of the window that the user works in.
    pub fn title(&self) -> &str {
        self.current.as_ref().map_or(NAME, |current| &current.name)
    }

    pub fn is_current(&self, identity: &Identity) -> bool {
        let current = self.current.as_ref();
        current.is_some_and(|current| current.identity == *identity)
    }

    /// Returns the current one where it is not saved, which stands above the others.
    pub fn unsaved(&self) -> Option<&Known> {
        let is_saved = |current: &Known| {
            let mut saved = self.saved.iter();
            saved.any(|saved| saved.identity == current.identity)
        };
        self.current.as_ref().filter(|current| !is_saved(current))
    }

    /// Returns saved ones with these names, for tests and pictures.
    #[cfg(test)]
    pub fn for_test(saved: &[&str], current: &str) -> Self {
        let known = |name: &str| Known {
            identity: Identity::Address(name.into()),
            name: name.into(),
            names_computer: true,
        };
        Self {
            saved: saved.iter().copied().map(known).collect(),
            current: Some(known(current)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use color_eyre::eyre;
    use googletest::prelude::*;
    use indoc::formatdoc;
    use jetkvm_desktop_client::pairing::{KeyPair, Name};

    use crate::config::Config;
    use crate::pairing::PairedComputer;

    /// The current one has the name that the list shows, however the user got there.
    #[gtest]
    fn the_current_computer_has_its_name_in_the_list() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let key = KeyPair::generate().public();
        let text = formatdoc! {r#"
            [connections.office]
            address = "192.0.2.50"
            direct = "office.example.ts.net"
            key = "{key}"
            [connections.attic]
            address = "192.0.2.51"
        "#};
        let config = Config::for_test(&text, folder.path())?;
        let title = |target: &Target| {
            let computers = Computers::of(&config.connections().targets, Some(target));
            let names: Vec<_> = computers.saved.iter().map(|saved| &saved.name).collect();
            expect_that!(names, elements_are![eq(&"attic"), eq(&"office")]);
            let entries = computers.unsaved().into_iter().chain(&computers.saved);
            let marked = entries.filter(|entry| computers.is_current(&entry.identity));
            let marked: Vec<_> = marked.map(|entry| entry.name.as_str()).collect();
            expect_that!(marked, elements_are![eq(&computers.title())]);
            computers.title().to_owned()
        };
        for (typed, name) in [
            ("office", "office"),
            ("192.0.2.50", "office"),
            ("office.example.ts.net", "office"),
            ("192.0.2.51", "attic"),
            ("192.0.2.77", "192.0.2.77"),
        ] {
            expect_that!(title(&config.find(typed)?), eq(name), "{typed}");
        }

        // A code makes one known that the user typed the address of.
        let computer = PairedComputer {
            name: Name::new("studio")?,
            key,
            addresses: vec!["192.0.2.77".parse()?],
        };
        expect_that!(title(&config.just_paired(&computer)?), eq("office"));
        Ok(())
    }
}

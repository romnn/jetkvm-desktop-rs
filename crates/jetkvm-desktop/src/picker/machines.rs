//! What the list has: the connections that are saved, and the machines that the search found.

use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::discovery::{Kind, Machine};
use jetkvm_desktop_client::pairing::PublicKey;

use super::list::{Access, Computer, Computers, RowId};
use crate::config::{Identity, Target};
use crate::route::Whom;

/// The machines to choose from.
#[derive(Debug, Default)]
pub struct Machines {
    /// The one that is connected or was so last, where it is not saved.
    recent: Option<Connection>,
    connections: Vec<Connection>,
    /// What was found besides.
    /// None of them goes again, and new ones come last, so that no row moves away under the
    /// pointer.
    found: Vec<Found>,
    /// Why the connections are not known.
    pub problem: Option<String>,
    /// How many times the search has looked everywhere, after a certain number of which a machine counts
    /// as gone.
    pub searches: u32,
    /// How many rows there were so far.
    rows: u32,
}

/// A machine that answered the search.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    row: RowId,
    machine: Machine,
    /// Where the same one answered too, the local network first.
    addresses: Vec<DeviceAddress>,
    /// See [`Machines::searches`].
    gone_after: u32,
}

/// A connection that is saved.
#[derive(Debug)]
struct Connection {
    row: RowId,
    target: Target,
    /// Whether a code has paired its computer, also where the settings have the key too.
    is_paired: bool,
    /// Where a computer says to have its key too, which the connection makes it prove.
    elsewhere: Vec<DeviceAddress>,
    /// See [`Machines::searches`].
    gone_after: u32,
}

/// What a row leads to.
#[derive(Debug)]
pub enum Selected {
    Saved {
        target: Box<Target>,
        /// Where a computer says to have its key too.
        elsewhere: Vec<DeviceAddress>,
        /// Whether a code has paired its computer.
        is_paired: bool,
    },
    /// A JetKVM that was found at this address.
    JetKvm(DeviceAddress),
    /// A computer that was found, which has to be paired.
    Computer {
        name: String,
        addresses: Vec<DeviceAddress>,
    },
}

/// How sure it is that a machine that answered is the one of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Match {
    Key,
    /// One of the two names no key, so nothing but the address tells.
    Address,
}

impl Match {
    /// Compares a machine that has the key `known`, as far as that is known, with one that `says` its
    /// key.
    fn of(
        known: Option<PublicKey>,
        says: Option<PublicKey>,
        is_at_its_address: bool,
    ) -> Option<Self> {
        match (known, says) {
            // Another machine can have its address later.
            (Some(known), Some(says)) => (known == says).then_some(Self::Key),
            _ => is_at_its_address.then_some(Self::Address),
        }
    }
}

impl Machines {
    /// Takes these for the connections there are, of whose computers a code has `paired` some, for the
    /// next search to find, and for the `recent` one, which is none of them.
    ///
    /// One that was there already keeps its row and what the search has found out.
    pub fn connect(&mut self, targets: Vec<Target>, paired: &[PublicKey], recent: Option<Target>) {
        let mut before = std::mem::take(&mut self.connections);
        before.extend(self.recent.take());
        let connections = targets.into_iter().map(|target| {
            let key = target.route.to_computer().whom.key();
            let is_paired = key.is_some_and(|known| paired.contains(&known.key));
            self.connection(target, is_paired, &mut before)
        });
        self.connections = connections.collect();
        self.recent = recent.map(|target| self.connection(target, false, &mut before));
        // What was found may be saved by now.
        let mut found = std::mem::take(&mut self.found);
        found.retain(|found| {
            let mut matches = self.known().filter_map(|it| it.compare(&found.machine));
            matches.next().is_none()
        });
        self.found = found;
    }

    fn connection(
        &mut self,
        target: Target,
        is_paired: bool,
        before: &mut Vec<Connection>,
    ) -> Connection {
        let mut same = before.iter();
        if let Some(at) = same.position(|before| before.target.identity == target.identity) {
            return Connection {
                target,
                is_paired,
                ..before.swap_remove(at)
            };
        }
        Connection {
            row: self.new_row(),
            target,
            is_paired,
            elsewhere: Vec::new(),
            gone_after: self.searches + 1,
        }
    }

    /// Returns those that need no search.
    fn known(&self) -> impl Iterator<Item = &Connection> {
        self.recent.iter().chain(&self.connections)
    }

    /// Returns the addresses to search beside the local networks.
    pub fn addresses(&self) -> Vec<DeviceAddress> {
        self.known()
            .flat_map(|it| it.target.route.addresses().cloned())
            .collect()
    }

    /// Returns the row of the one with this `identity`.
    pub fn row_of(&self, identity: &Identity) -> Option<RowId> {
        let mut known = self.known();
        let same = known.find(|connection| connection.target.identity == *identity)?;
        Some(same.row)
    }

    /// Returns the one with this `identity` among those that are saved.
    pub fn saved(&self, identity: &Identity) -> Option<&Target> {
        let mut targets = self.connections.iter().map(|connection| &connection.target);
        targets.find(|target| target.identity == *identity)
    }

    /// Returns a row that there was not before, so a click never means another one.
    fn new_row(&mut self) -> RowId {
        self.rows += 1;
        RowId(self.rows)
    }

    /// Returns after how many searches a machine is gone that answers now: once a whole one that begins
    /// after this did not reach it.
    fn gone_after(&self) -> u32 {
        self.searches + 2
    }

    /// Takes in a machine that answered, unless it is there already, by its connection or itself.
    pub fn add(&mut self, machine: Machine) {
        let gone_after = self.gone_after();
        for wanted in [Match::Key, Match::Address] {
            // The user may have saved one more than once.
            let connections = self.recent.iter_mut().chain(&mut self.connections);
            let mut same = connections
                .filter(|it| it.compare(&machine) == Some(wanted))
                .peekable();
            let is_saved = same.peek().is_some();
            for connection in same {
                connection.gone_after = gone_after;
                if !connection.is_at(&machine) && !connection.elsewhere.contains(&machine.address) {
                    connection.elsewhere.push(machine.address.clone());
                }
            }
            if is_saved {
                return;
            }
        }
        for wanted in [Match::Key, Match::Address] {
            let mut found = self.found.iter_mut();
            if let Some(same) = found.find(|it| it.compare(&machine) == Some(wanted)) {
                same.gone_after = gone_after;
                if !same.addresses.contains(&machine.address) {
                    // Only one in the tailnet has names there.
                    let place = if machine.by_name.is_empty() {
                        0
                    } else {
                        same.addresses.len()
                    };
                    same.addresses.insert(place, machine.address);
                }
                return;
            }
        }
        let row = self.new_row();
        self.found.push(Found {
            row,
            addresses: vec![machine.address.clone()],
            machine,
            gone_after,
        });
    }

    /// Returns what `row` leads to, unless it is gone.
    pub fn selected(&self, row: RowId) -> Option<Selected> {
        if let Some(connection) = self.known().find(|it| it.row == row) {
            return Some(Selected::Saved {
                target: Box::new(connection.target.clone()),
                elsewhere: connection.elsewhere.clone(),
                is_paired: connection.is_paired,
            });
        }
        let found = self.found.iter().find(|found| found.row == row)?;
        Some(match found.machine.kind {
            Kind::JetKvm => Selected::JetKvm(found.machine.address.clone()),
            Kind::Computer => Selected::Computer {
                name: found.name(),
                addresses: found.addresses.clone(),
            },
        })
    }

    /// Returns what the list shows of them.
    pub fn listed(&self) -> Computers {
        let known = |connection: &Connection| Computer {
            name: connection.target.route.name.clone(),
            row: connection.row,
            access: match &connection.target.route.to_computer().whom {
                Whom::Computer(Some(_)) => Access::Known,
                Whom::JetKvm | Whom::Anybody | Whom::Unclear(_) => Access::Open,
                // Its JetKVM leads there without a code.
                Whom::Computer(None) if connection.target.route.direct.is_some() => Access::Open,
                Whom::Computer(None) => Access::Unknown,
            },
            reachable: self.searches < connection.gone_after,
        };
        let found = self.found.iter().map(|found| Computer {
            name: found.name(),
            row: found.row,
            access: match found.machine.kind {
                Kind::JetKvm => Access::JetKvm,
                Kind::Computer => Access::Unknown,
            },
            reachable: self.searches < found.gone_after,
        });
        Computers {
            recent: self.recent.as_ref().map(known),
            saved: self.connections.iter().map(known).collect(),
            found: found.collect(),
            searching: self.searches == 0,
            adds: false,
            problem: self.problem.clone(),
        }
    }
}

impl Connection {
    fn compare(&self, machine: &Machine) -> Option<Match> {
        let known = self.target.route.to_computer().whom.key();
        let known = known.map(|known| known.key);
        Match::of(known, machine.key, self.is_at(machine))
    }

    /// Whether one of its addresses leads to `machine`.
    fn is_at(&self, machine: &Machine) -> bool {
        self.target.route.addresses().any(|address| {
            let mut found = std::iter::once(&machine.address).chain(&machine.by_name);
            found.any(|found| address.leads_to(found))
        })
    }
}

impl Found {
    fn compare(&self, machine: &Machine) -> Option<Match> {
        let is_there = self.addresses.contains(&machine.address);
        Match::of(self.machine.key, machine.key, is_there)
    }

    /// Returns what it calls itself, or else its name in the tailnet or its address.
    fn name(&self) -> String {
        let own = self.machine.own_name.as_ref();
        own.map_or_else(|| self.machine.name.clone(), ToString::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Listed};
    use color_eyre::eyre::{self, OptionExt as _};
    use googletest::prelude::*;
    use indoc::indoc;
    use jetkvm_desktop_client::pairing::{KeyPair, Name};

    fn machine(name: &str, address: &str, by_name: &[&str]) -> eyre::Result<Machine> {
        let by_name = by_name.iter().map(|name| name.parse());
        Ok(Machine {
            name: name.into(),
            address: address.parse()?,
            by_name: by_name.collect::<std::result::Result<_, _>>()?,
            kind: if address.ends_with(":8080") {
                Kind::Computer
            } else {
                Kind::JetKvm
            },
            own_name: None,
            key: None,
        })
    }

    fn says(key: PublicKey, address: &str) -> eyre::Result<Machine> {
        Ok(Machine {
            key: Some(key),
            ..machine(address, address, &[])?
        })
    }

    /// Two connections, one of them with a JetKVM, and two machines that were found.
    fn machines() -> eyre::Result<Machines> {
        let folder = tempfile::tempdir()?;
        let text = indoc! {r#"
            [connections.office]
            address = "192.0.2.50"
            direct = "office"
            [connections.attic]
            direct = "attic.example.ts.net"
        "#};
        let Listed { mut targets, .. } = Config::for_test(text, folder.path())?.connections();
        // The one with a JetKVM first
        targets.reverse();
        let mut machines = Machines::default();
        machines.connect(targets, &[], None);
        machines.add(machine("lab", "100.64.0.7:8080", &[])?);
        machines.add(machine("192.0.2.77", "192.0.2.77:80", &[])?);
        Ok(machines)
    }

    /// Returns the row called `name`, and what it leads to.
    fn row(machines: &Machines, name: &str) -> eyre::Result<Computer> {
        let Computers { saved, found, .. } = machines.listed();
        let mut rows = saved.into_iter().chain(found);
        rows.find(|row| row.name == name).ok_or_eyre("no such row")
    }

    /// Returns the addresses to pair or to connect with that the row called `name` leads to.
    fn addresses(machines: &Machines, name: &str) -> eyre::Result<Vec<String>> {
        let row = row(machines, name)?.row;
        let addresses = match machines.selected(row).ok_or_eyre("nothing selected")? {
            Selected::Saved {
                target, elsewhere, ..
            } => {
                let known = target.route.to_computer().addresses.iter();
                known.chain(&elsewhere).cloned().collect()
            }
            Selected::JetKvm(address) => vec![address],
            Selected::Computer { addresses, .. } => addresses,
        };
        Ok(addresses.iter().map(ToString::to_string).collect())
    }

    /// A machine shows once: by its connection if it has one, whichever of its addresses answered,
    /// and in its place when it answers again.
    #[gtest]
    fn a_machine_shows_once() -> eyre::Result<()> {
        let mut machines = machines()?;
        let shown = machines.found.clone();
        assert_that!(shown, len(eq(2)));
        for again in [
            machine(
                "office",
                "100.64.0.9:8080",
                &["office.example.ts.net:8080", "office:8080"],
            )?,
            machine("192.0.2.50", "192.0.2.50:80", &[])?,
            machine(
                "attic",
                "100.64.0.10:8080",
                &["attic.example.ts.net:8080", "attic:8080"],
            )?,
            machine("lab-renamed", "100.64.0.7:8080", &[])?,
        ] {
            machines.add(again);
        }
        expect_that!(machines.found, eq(&shown));
        Ok(())
    }

    /// A machine that a whole search did not reach stays in its place and says so, until it answers
    /// again.
    #[gtest]
    fn a_machine_that_is_gone_says_so() -> eyre::Result<()> {
        let mut machines = machines()?;
        let reachable = |machines: &Machines| -> Vec<bool> {
            let Computers { saved, found, .. } = machines.listed();
            let computers = saved.iter().chain(&found);
            computers.map(|computer| computer.reachable).collect()
        };
        expect_that!(reachable(&machines), eq(&[true, true, true, true]));

        // The first search ends, and one connection has not answered.
        machines.add(machine("192.0.2.50", "192.0.2.50:80", &[])?);
        machines.searches += 1;
        expect_that!(reachable(&machines), eq(&[true, false, true, true]));
        // Only one answers the next.
        machines.add(machine("lab", "100.64.0.7:8080", &[])?);
        machines.searches += 1;
        expect_that!(reachable(&machines), eq(&[false, false, true, false]));
        // Back in the search after that, before it is over
        let attic = "attic.example.ts.net:8080";
        machines.add(machine("attic", attic, &[])?);
        expect_that!(reachable(&machines), eq(&[false, true, true, false]));
        Ok(())
    }

    /// A computer that answers in both networks shows once, by the key that it says, and is paired with in
    /// the local network first.
    #[gtest]
    fn a_computer_in_two_networks_shows_once() -> eyre::Result<()> {
        let key = Some(known_key());
        let studio = |machine| Machine {
            own_name: Name::new("studio").ok(),
            key,
            ..machine
        };
        let mut machines = Machines::default();
        machines.add(studio(machine("lab", "100.64.0.7:8080", &["lab:8080"])?));
        machines.add(studio(machine("192.0.2.30", "192.0.2.30:8080", &[])?));
        expect_that!(machines.listed().found, len(eq(1)));
        expect_that!(row(&machines, "studio")?.access, eq(Access::Unknown));
        expect_that!(
            addresses(&machines, "studio")?,
            elements_are![eq("192.0.2.30:8080"), eq("100.64.0.7:8080")]
        );

        // Another one with the same name is another computer.
        machines.add(Machine {
            key: Some(known_key()),
            ..studio(machine("192.0.2.31", "192.0.2.31:8080", &[])?)
        });
        let rows: Vec<_> = machines.listed().found;
        let rows: Vec<_> = rows.iter().map(|computer| computer.row).collect();
        expect_that!(rows, len(eq(2)));
        // Each row leads to its own, although they read the same.
        let leads_to = rows.into_iter().filter_map(|row| machines.selected(row));
        let leads_to: Vec<_> = leads_to
            .filter_map(|selected| match selected {
                Selected::Computer { addresses, .. } => addresses.first().map(ToString::to_string),
                _ => None,
            })
            .collect();
        expect_that!(
            leads_to,
            elements_are![eq("192.0.2.30:8080"), eq("192.0.2.31:8080")]
        );
        Ok(())
    }

    /// A saved computer asks for a code while its key is not known, unless its JetKVM leads there without
    /// one.
    #[gtest]
    fn a_saved_computer_without_a_key_asks_for_a_code() -> eyre::Result<()> {
        let mut machines = machines()?;
        let access = |machines: &Machines| -> Vec<Access> {
            let saved = machines.listed().saved.into_iter();
            saved.map(|computer| computer.access).collect()
        };
        expect_that!(access(&machines), eq(&[Access::Open, Access::Unknown]));
        for connection in &mut machines.connections {
            connection.target.route.expect(known_key());
        }
        expect_that!(access(&machines), eq(&[Access::Known, Access::Known]));
        Ok(())
    }

    /// A code is for the computer alone, and its JetKVM never gets it.
    #[gtest]
    fn a_code_never_goes_to_a_jetkvm() -> eyre::Result<()> {
        expect_that!(
            addresses(&machines()?, "office")?,
            elements_are![eq("office")]
        );
        Ok(())
    }

    /// A row that is gone leads nowhere, also when another one with its name has come.
    #[gtest]
    fn a_row_that_is_gone_leads_nowhere() -> eyre::Result<()> {
        let mut machines = machines()?;
        let before = row(&machines, "attic")?.row;
        let connections = std::mem::take(&mut machines.connections);
        let targets = connections.into_iter().map(|connection| connection.target);
        machines.connect(targets.collect(), &[], None);
        expect_that!(machines.selected(before).is_none(), eq(true));
        let now = row(&machines, "attic")?.row;
        expect_that!(machines.selected(now).is_some(), eq(true));
        Ok(())
    }

    /// What was found and is saved now, as another viewer has paired it, shows once.
    #[gtest]
    fn a_found_computer_that_is_saved_shows_once() -> eyre::Result<()> {
        let mut machines = machines()?;
        let key = known_key();
        machines.add(says(key, "192.0.2.30:8080")?);
        expect_that!(machines.listed().found, len(eq(3)));
        let connections = std::mem::take(&mut machines.connections);
        let targets = connections.into_iter().map(|connection| connection.target);
        let mut targets: Vec<_> = targets.collect();
        if let Some(attic) = targets.last_mut() {
            attic.route.expect(key);
        }
        machines.connect(targets, &[key], None);
        expect_that!(machines.listed().found, len(eq(2)));
        let attic = machines.selected(row(&machines, "attic")?.row);
        expect_that!(
            matches!(
                attic,
                Some(Selected::Saved {
                    is_paired: true,
                    ..
                })
            ),
            eq(true)
        );
        Ok(())
    }

    /// A computer that this viewer knows is the same one where it answers besides, and nothing new.
    #[gtest]
    fn a_known_computer_answers_elsewhere() -> eyre::Result<()> {
        let mut machines = machines()?;
        let known = known_key();
        if let Some(attic) = machines.connections.last_mut() {
            attic.target.route.expect(known);
        }
        machines.searches += 1;
        for _ in 0..2 {
            machines.add(says(known, "192.0.2.30:8080")?);
        }
        expect_that!(
            addresses(&machines, "attic")?,
            elements_are![eq("attic.example.ts.net"), eq("192.0.2.30:8080")]
        );
        expect_that!(row(&machines, "attic")?.reachable, eq(true));
        expect_that!(machines.listed().found, len(eq(2)));
        Ok(())
    }

    /// Where a router gave the address of a known computer to another one, the list has both.
    #[gtest]
    fn an_address_can_belong_to_another_computer_later() -> eyre::Result<()> {
        let known = known_key();
        let mut machines = machines()?;
        if let Some(attic) = machines.connections.last_mut() {
            attic.target.route.expect(known);
        }
        machines.searches += 1;
        machines.add(says(known_key(), "attic.example.ts.net:8080")?);
        expect_that!(row(&machines, "attic")?.reachable, eq(false));
        expect_that!(machines.listed().found, len(eq(3)));

        machines.add(says(known, "192.0.2.30:8080")?);
        expect_that!(row(&machines, "attic")?.reachable, eq(true));
        expect_that!(machines.listed().found, len(eq(3)));
        Ok(())
    }

    /// The key decides before the address, whichever row comes first.
    #[gtest]
    fn a_key_wins_over_an_address() -> eyre::Result<()> {
        let mut machines = machines()?;
        let known = known_key();
        if let Some(attic) = machines.connections.last_mut() {
            attic.target.route.expect(known);
        }
        machines.searches += 1;
        // The other connection has the address, but nobody knows its key.
        machines.add(says(known, "office:8080")?);
        expect_that!(row(&machines, "attic")?.reachable, eq(true));
        expect_that!(row(&machines, "office")?.reachable, eq(false));
        Ok(())
    }

    fn known_key() -> PublicKey {
        KeyPair::generate().public()
    }

    /// The list is read again while the user looks at it, and each row stays the one of its computer: also that of
    /// the one that is not saved, and that of one that is saved now.
    #[gtest]
    fn a_row_stays_with_its_computer() -> eyre::Result<()> {
        let folder = tempfile::tempdir()?;
        let (office, attic) = (
            "[connections.office]\naddress = \"192.0.2.50\"\n",
            "[connections.attic]\naddress = \"192.0.2.51\"\n",
        );
        let before = Config::for_test(office, folder.path())?;
        let after = Config::for_test(&format!("{attic}{office}"), folder.path())?;
        let recent = before.find("192.0.2.77")?;
        let mut machines = Machines::default();
        machines.connect(before.connections().targets, &[], Some(recent.clone()));
        let row = |machines: &Machines, target: &Target| {
            let row = machines.row_of(&target.identity);
            row.ok_or_eyre("it has no row")
        };
        let office = before.find("office")?;
        let rows = [row(&machines, &office)?, row(&machines, &recent)?];

        machines.connect(after.connections().targets, &[], Some(recent.clone()));
        expect_that!(row(&machines, &office)?, eq(rows[0]));
        expect_that!(row(&machines, &recent)?, eq(rows[1]));
        let attic = row(&machines, &after.find("attic")?)?;
        expect_that!(rows, not(contains(eq(attic))));

        // Forgetting another computer leaves Enter pointing at the unsaved one.
        let [_, chosen] = rows;
        machines.connect(Vec::new(), &[], Some(recent.clone()));
        let Some(Selected::Saved { target, .. }) = machines.selected(chosen) else {
            eyre::bail!("the recent computer lost its row");
        };
        expect_that!(target.identity, eq(&recent.identity));
        Ok(())
    }
}

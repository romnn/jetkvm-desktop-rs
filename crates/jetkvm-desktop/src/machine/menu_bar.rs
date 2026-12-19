//! The Machine menu in the macOS menu bar, through muda.

use std::sync::Arc;

use jetkvm_client::power::Offer;
use muda::{MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use winit::event_loop::EventLoopProxy;

use super::Entry;
use crate::UserEvent;

/// An item the user clicked.
#[derive(Debug)]
pub struct MenuPick(MenuId);

pub struct Menu {
    bar: muda::Menu,
    machine: Submenu,
    items: Vec<Item>,
}

/// An entry and the menu item that shows it.
struct Item {
    entry: Entry,
    item: MenuItem,
}

impl Menu {
    pub fn new(proxy: &EventLoopProxy<UserEvent>) -> Self {
        MenuEvent::set_event_handler(Some(Arc::new({
            let proxy = proxy.clone();
            move |event: MenuEvent| {
                if proxy
                    .send_event(UserEvent::Menu(MenuPick(event.id)))
                    .is_err()
                {
                    tracing::debug!("menu click after the event loop ended");
                }
            }
        })));
        let bar = muda::Menu::new();
        // macOS names the first menu after the app; it keeps the items of winit's default
        // menu, which this bar replaces.
        let app = Submenu::new("JetKVM", true);
        let machine = Submenu::new("Machine", true);
        let built = app
            .append_items(&[
                &PredefinedMenuItem::about(None, None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::services(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::hide(None),
                &PredefinedMenuItem::hide_others(None),
                &PredefinedMenuItem::show_all(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::quit(None),
            ])
            .and_then(|()| bar.append_items(&[&app, &machine]));
        if let Err(err) = built {
            tracing::error!(%err, "building the menu bar failed");
        }
        Self {
            bar,
            machine,
            items: Vec::new(),
        }
    }

    /// Replaces winit's default menu bar, which it installs as the app finishes launching.
    pub fn install(&self) {
        self.bar.init_for_nsapp();
    }

    pub fn update(&mut self, entries: &[Entry]) {
        let Self { machine, items, .. } = self;
        if items.iter().map(|item| &item.entry).eq(entries) {
            return;
        }
        // Clicks on removed items find no item, so a click older than the state is dropped.
        for Item { item, .. } in items.drain(..) {
            if let Err(err) = machine.remove(&item) {
                tracing::warn!(%err, "removing a menu item failed");
            }
        }
        for entry in entries {
            let item = MenuItem::new(&entry.label, entry.offer.is_some(), None);
            if let Err(err) = machine.append(&item) {
                tracing::warn!(%err, "adding a menu item failed");
            }
            items.push(Item {
                entry: entry.clone(),
                item,
            });
        }
    }

    #[expect(
        clippy::unused_self,
        reason = "the menu is in the menu bar; the status panel shows nothing of it"
    )]
    pub fn show(&self, _ui: &mut egui::Ui) {}

    /// Returns the offer of the clicked item, while the menu still has it.
    pub fn picked(&self, pick: MenuPick) -> Option<Offer> {
        let MenuPick(id) = pick;
        let item = self.items.iter().find(|item| item.item.id() == &id)?;
        item.entry.offer.clone()
    }
}

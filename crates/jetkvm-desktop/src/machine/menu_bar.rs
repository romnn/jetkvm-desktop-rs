//! The macOS menu bar, through muda: the Machine menu with the power actions, and the View
//! menu that opens the side window.

use std::sync::Arc;

use jetkvm_desktop_client::power::Offer;
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use winit::event_loop::{EventLoopBuilder, EventLoopProxy};
use winit::platform::macos::EventLoopBuilderExtMacOS as _;

use super::{Picked, label};
use crate::{NAME, UserEvent};

/// A click on an item of the menu bar.
#[derive(Debug)]
pub struct MenuPick(MenuId);

/// Leaves the menu bar to muda, whose app menu has the Services menu it registers.
pub fn prepare_event_loop(builder: &mut EventLoopBuilder<UserEvent>) {
    builder.with_default_menu(false);
}

pub struct Menu {
    bar: muda::Menu,
    machine: Submenu,
    side_window: MenuItem,
    quit: MenuItem,
    /// The session's offers, which keep their items while the session lasts.
    items: Vec<Item>,
}

/// An offer and the menu item that shows it.
struct Item {
    offer: Offer,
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
        // macOS names the first menu after the app.
        let app = Submenu::new(NAME, true);
        let machine = Submenu::new("Machine", false);
        let view = Submenu::new("View", true);
        let side_window = MenuItem::new("Statistics", true, None);
        // The predefined item ends the process without the app closing its windows first.
        let command_q = Accelerator::new(Modifiers::META, Code::KeyQ);
        let quit = MenuItem::new(format!("Quit {NAME}"), true, Some(command_q));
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
                &quit,
            ])
            .and_then(|()| view.append(&side_window))
            .and_then(|()| bar.append_items(&[&app, &machine, &view]));
        if let Err(err) = built {
            tracing::error!(%err, "building the menu bar failed");
        }
        Self {
            bar,
            machine,
            side_window,
            quit,
            items: Vec::new(),
        }
    }

    /// Puts the menu bar in place, once the app has finished launching.
    pub fn install(&self) {
        self.bar.init_for_nsapp();
    }

    /// Shows a session's offers, or none once it ended; the Machine menu is disabled while
    /// it has none.
    pub fn set_offers(&mut self, offers: &[Offer]) {
        let Self { machine, items, .. } = self;
        if items.iter().map(|item| &item.offer).eq(offers) {
            return;
        }
        // Clicks on removed items find no item, so a click from an ended session is dropped.
        for Item { item, .. } in items.drain(..) {
            if let Err(err) = machine.remove(&item) {
                tracing::warn!(%err, "removing a menu item failed");
            }
        }
        for offer in offers {
            let item = MenuItem::new(label(offer), true, None);
            if let Err(err) = machine.append(&item) {
                tracing::warn!(%err, "adding a menu item failed");
            }
            items.push(Item {
                offer: offer.clone(),
                item,
            });
        }
        machine.set_enabled(!offers.is_empty());
    }

    /// Enables or disables every item in place.
    pub fn set_enabled(&self, enabled: bool) {
        for Item { item, .. } in &self.items {
            item.set_enabled(enabled);
        }
    }

    /// Returns what the clicked item asks for, while the menu still has it.
    pub fn picked(&self, pick: MenuPick) -> Option<Picked> {
        let MenuPick(id) = pick;
        if id == *self.side_window.id() {
            return Some(Picked::SideWindow);
        }
        if id == *self.quit.id() {
            return Some(Picked::Quit);
        }
        let item = self.items.iter().find(|item| item.item.id() == &id)?;
        Some(Picked::Offer(item.offer.clone()))
    }
}

//! The Machine menu in the status panel, where the window has no menu bar of its own.

use jetkvm_client::power::Offer;
use winit::event_loop::EventLoopProxy;

use super::Entry;
use crate::UserEvent;

/// An item the user clicked.
#[derive(Debug)]
pub struct MenuPick(Offer);

pub struct Menu {
    proxy: EventLoopProxy<UserEvent>,
    entries: Vec<Entry>,
}

impl Menu {
    pub fn new(proxy: &EventLoopProxy<UserEvent>) -> Self {
        Self {
            proxy: proxy.clone(),
            entries: Vec::new(),
        }
    }

    #[expect(
        clippy::unused_self,
        reason = "the menu bar installs itself here; the panel's menu is drawn with the panel"
    )]
    pub fn install(&self) {}

    pub fn update(&mut self, entries: &[Entry]) {
        entries.clone_into(&mut self.entries);
    }

    /// Draws the menu; a click arrives as [`UserEvent::Menu`], as the menu bar's do.
    pub fn show(&self, ui: &mut egui::Ui) {
        ui.menu_button("Machine", |ui| {
            for Entry { label, offer } in &self.entries {
                let clicked = ui
                    .add_enabled(offer.is_some(), egui::Button::new(label.as_str()))
                    .clicked();
                if let Some(offer) = offer.as_ref().filter(|_| clicked)
                    && self
                        .proxy
                        .send_event(UserEvent::Menu(MenuPick(offer.clone())))
                        .is_err()
                {
                    tracing::debug!("menu click after the event loop ended");
                }
            }
        });
    }

    /// Returns the offer of the clicked item, while the menu still has it.
    pub fn picked(&self, pick: MenuPick) -> Option<Offer> {
        let MenuPick(offer) = pick;
        self.entries
            .iter()
            .any(|entry| entry.offer.as_ref() == Some(&offer))
            .then_some(offer)
    }
}

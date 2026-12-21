//! The Machine menu in the status panel, where the window has no menu bar of its own.

use jetkvm_desktop_client::power::Offer;
use winit::event_loop::{EventLoopBuilder, EventLoopProxy};

use super::label;
use crate::UserEvent;

/// A click on the menu bar, which the window does not have.
#[derive(Debug, Clone, Copy)]
pub enum MenuPick {}

/// Leaves the event loop as it is, as the window has no menu bar.
pub fn prepare_event_loop(_builder: &mut EventLoopBuilder<UserEvent>) {}

pub struct Menu;

#[expect(
    clippy::unused_self,
    reason = "the window has no menu bar, so only `show` draws anything"
)]
impl Menu {
    pub fn new(_proxy: &EventLoopProxy<UserEvent>) -> Self {
        Self
    }

    pub fn install(&self) {}

    pub fn set_offers(&mut self, _offers: &[Offer]) {}

    pub fn set_enabled(&self, _enabled: bool) {}

    pub fn picked(&self, pick: MenuPick) -> Option<Offer> {
        match pick {}
    }

    /// Draws the menu; returns the offer the user clicked.
    pub fn show(&self, ui: &mut egui::Ui, offers: &[Offer], enabled: bool) -> Option<Offer> {
        ui.menu_button("Machine", |ui| {
            if offers.is_empty() {
                ui.add_enabled(false, egui::Button::new("No power control"));
            }
            let mut picked = None;
            for offer in offers {
                if ui
                    .add_enabled(enabled, egui::Button::new(label(offer)))
                    .clicked()
                {
                    picked = Some(offer.clone());
                }
            }
            picked
        })
        .inner
        .flatten()
    }
}

//! Stands in for the menu bar where an app has none: the side window alone has the controls.

use jetkvm_desktop_client::power::Offer;
use winit::event_loop::{EventLoopBuilder, EventLoopProxy};

use super::Picked;
use crate::UserEvent;

/// A click on the menu bar, which does not exist here.
#[derive(Debug, Clone, Copy)]
pub enum MenuPick {}

pub fn prepare_event_loop(_builder: &mut EventLoopBuilder<UserEvent>) {}

pub struct Menu;

#[expect(clippy::unused_self, reason = "there is no menu bar to change")]
impl Menu {
    pub fn new(_proxy: &EventLoopProxy<UserEvent>) -> Self {
        Self
    }

    pub fn install(&self) {}

    pub fn set_offers(&mut self, _offers: &[Offer]) {}

    pub fn set_enabled(&self, _enabled: bool) {}

    pub fn picked(&self, pick: MenuPick) -> Option<Picked> {
        match pick {}
    }
}

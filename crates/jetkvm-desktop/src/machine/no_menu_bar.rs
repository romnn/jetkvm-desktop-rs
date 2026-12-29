//! Stands in for the menu bar where an app has none: the side window alone has the controls.

use std::sync::Arc;

use winit::event_loop::EventLoopBuilder;

use super::{Machine, Picked};
use crate::audio::controls::Control;
use crate::computers::Computers;
use crate::press::Shortcuts;
use crate::stages::Envelope;

/// A click on the menu bar, which does not exist here.
#[derive(Debug, Clone, Copy)]
pub enum MenuPick {}

pub fn prepare_event_loop(_builder: &mut EventLoopBuilder<Envelope>) {}

pub struct Menu;

#[expect(clippy::unused_self, reason = "there is no menu bar to change")]
impl Menu {
    pub fn new(_picked: impl Fn(MenuPick) + Send + Sync + 'static) -> Self {
        Self
    }

    pub fn install(&self) {}

    pub fn show_list(&mut self, _computers: &Arc<Computers>) {}

    pub fn show_viewer(
        &mut self,
        _computers: &Arc<Computers>,
        _machine: &Machine,
        _has_side_window: bool,
        _microphone: Control,
        _shortcuts: Shortcuts,
    ) {
    }

    pub fn picked(&mut self, pick: MenuPick) -> Option<Picked> {
        match pick {}
    }
}

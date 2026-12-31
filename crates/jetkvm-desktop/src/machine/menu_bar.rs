//! The macOS menu bar offers computers, power actions, keyboard shortcuts and the View menu.

use std::sync::Arc;

use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{
    CheckMenuItem, ContextMenu, IsMenuItem, MenuEvent, MenuId, MenuItem, PredefinedMenuItem,
    Submenu,
};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{
    NSApplication, NSCellImagePosition, NSImage, NSMenu, NSStatusBar, NSStatusBarButton,
    NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSString, ns_string};
use winit::event_loop::EventLoopBuilder;
use winit::platform::macos::EventLoopBuilderExtMacOS as _;

use super::{Direct, HardwareOffer, Machine, Offer, Picked};
use crate::NAME;
use crate::app::App;
use crate::audio::controls::Control;
use crate::computers::{ADD, Computers, DISCONNECT, Go, Known};
use crate::config::Identity;
use crate::press::{Press, Shortcuts};
use crate::stages::Envelope;

const NO_LATENCY: &str = "Latency unavailable";

/// A click on an item of the menu bar.
#[derive(Debug)]
pub struct MenuPick(MenuId);

/// Leaves the menu bar to muda, whose app menu has the Services menu it registers.
pub fn prepare_event_loop(builder: &mut EventLoopBuilder<Envelope>) {
    builder.with_default_menu(false);
}

/// The menu bar, which the app has from its start to its end, whichever window is open.
pub struct Menu {
    bar: muda::Menu,
    computers: Submenu,
    /// What that menu shows, unless it has to be built again.
    shown: Option<Arc<Computers>>,
    /// The computers in it.
    listed: Vec<Listed>,
    add: MenuItem,
    disconnect: MenuItem,
    /// Whether a viewer is open, and whether with its side window, as the items show it.
    viewer: Option<(bool, bool)>,
    power: Submenu,
    status: Option<StatusItem>,
    status_actions: Submenu,
    status_verdict: MenuItem,
    keyboard: Submenu,
    presses: Vec<(Press, MenuId)>,
    view: Submenu,
    side_window: CheckMenuItem,
    microphone: CheckMenuItem,
    microphone_control: Control,
    tvs: MenuItem,
    quit: MenuItem,
    /// The session's offers, which keep their items while the session lasts.
    items: Vec<Item>,
    /// Whether those take clicks.
    enabled: bool,
}

/// A computer and the menu item that shows it.
struct Listed {
    identity: Identity,
    id: MenuId,
}

/// An offer and the item that shows it in both menus.
struct Item {
    offer: Offer,
    item: MenuItem,
}

/// Removes the system status item when the viewer closes or the setting is turned off.
struct StatusItem {
    item: Retained<NSStatusItem>,
    button: Retained<NSStatusBarButton>,
    /// The rounded latency and verdict label keep native updates tied to visible changes.
    reading: Option<(f64, &'static str)>,
    computer: String,
}

impl StatusItem {
    fn new(menu: &Submenu, reading: Option<(f64, &'static str)>, computer: &str) -> Option<Self> {
        let main = MainThreadMarker::new()?;
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("display"),
            Some(ns_string!("JetKVM Desktop")),
        )?;
        image.setTemplate(true);
        let bar = NSStatusBar::systemStatusBar();
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);
        let Some(button) = item.button(main) else {
            bar.removeStatusItem(&item);
            return None;
        };
        // SAFETY: Muda owns this NSMenu on the main thread and AppKit retains it in setMenu.
        #[expect(
            unsafe_code,
            reason = "muda exposes its retained NSMenu as an opaque pointer"
        )]
        let native_menu = unsafe { &*menu.ns_menu().cast::<NSMenu>() };
        item.setMenu(Some(native_menu));
        button.setImage(Some(&image));
        button.setImagePosition(NSCellImagePosition::ImageLeading);
        let mut status = Self {
            item,
            button,
            reading,
            computer: computer.to_owned(),
        };
        status.show(reading);
        Some(status)
    }

    fn show(&mut self, reading: Option<(f64, &'static str)>) {
        let title = reading.map_or_else(String::new, |(millis, _)| format!("{millis:.0} ms"));
        self.button.setTitle(&NSString::from_str(&title));
        self.reading = reading;
    }
}

impl Drop for StatusItem {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

impl Menu {
    /// Builds the menu bar, of which `picked` hears every click.
    pub fn new(picked: impl Fn(MenuPick) + Send + Sync + 'static) -> Self {
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            picked(MenuPick(event.id));
        })));
        let bar = muda::Menu::new();
        // macOS names the first menu after the app.
        let app = Submenu::new(NAME, true);
        let computers = Submenu::new("Computers", true);
        let power = Submenu::new("Power", false);
        let status_actions = Submenu::new("Power", true);
        let status_verdict = MenuItem::new(NO_LATENCY, false, None);
        let keyboard = Submenu::new("Keyboard", false);
        let view = Submenu::new("View", true);
        let side_window = CheckMenuItem::new(crate::side::TITLE, false, false, None);
        let microphone = CheckMenuItem::new("Microphone", false, false, None);
        let tvs = MenuItem::new(format!("{}…", crate::side::TVS), false, None);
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
            .and_then(|()| {
                view.append_items(&[
                    &side_window,
                    &microphone,
                    &tvs,
                    &PredefinedMenuItem::separator(),
                    // AppKit gives it the name of what it does now.
                    &PredefinedMenuItem::fullscreen(Some("Enter Full Screen")),
                ])
            })
            .and_then(|()| bar.append_items(&[&app, &computers, &power, &keyboard, &view]))
            .and_then(|()| status_actions.append(&status_verdict));
        if let Err(err) = built {
            tracing::error!(%err, "building the menu bar failed");
        }
        Self {
            bar,
            computers,
            shown: None,
            listed: Vec::new(),
            add: MenuItem::new(ADD, true, None),
            disconnect: MenuItem::new(DISCONNECT, false, None),
            viewer: None,
            power,
            status: None,
            status_actions,
            status_verdict,
            keyboard,
            presses: Vec::new(),
            view,
            side_window,
            microphone,
            microphone_control: Control::Missing,
            tvs,
            quit,
            items: Vec::new(),
            enabled: true,
        }
    }

    /// Puts the menu bar in place, once the app has finished launching.
    pub fn install(&self) {
        self.bar.init_for_nsapp();
        // Keep AppKit's action but leave Control+Command+F for the other computer.
        if let Some(main) = MainThreadMarker::new()
            && let Some(bar) = NSApplication::sharedApplication(main).mainMenu()
        {
            let menus = bar
                .itemArray()
                .into_iter()
                .filter_map(|item| item.submenu());
            for item in menus.flat_map(|menu| menu.itemArray()) {
                if item.action() == Some(sel!(toggleFullScreen:)) {
                    item.setKeyEquivalent(ns_string!(""));
                }
            }
        }
    }

    /// Shows the `computers` where no viewer is open.
    pub fn show_list(&mut self, computers: &Arc<Computers>) {
        self.set_computers(computers);
        self.set_viewer(false, false);
        self.set_microphone(Control::Missing);
        self.set_offers(None, &[]);
        self.set_shortcuts(Shortcuts::default());
    }

    /// Shows the computers, power actions and controls available to this viewer.
    pub fn show_viewer(
        &mut self,
        computers: &Arc<Computers>,
        machine: &Machine,
        has_side_window: bool,
        microphone: Control,
        shortcuts: Shortcuts,
    ) {
        self.set_computers(computers);
        self.set_viewer(true, has_side_window);
        self.set_microphone(microphone);
        self.set_shortcuts(shortcuts);
        self.set_offers(machine.direct, machine.hardware_offers());
        self.set_enabled(machine.enabled());
    }

    /// Shows the active viewer's latency in the system menu bar if enabled.
    pub fn show_status(&mut self, app: &App) {
        if !app.shows_menu_bar_icon() {
            self.status = None;
            return;
        }
        let computer = app.computers().title();
        let reading = app.menu_bar_latency().map(|reading| {
            (
                reading.latency.sum().round_ties_even(),
                reading.verdict.label(),
            )
        });
        if let Some(status) = &mut self.status {
            if status.reading == reading && status.computer == computer {
                return;
            }
            status.show(reading);
            computer.clone_into(&mut status.computer);
        } else {
            let Some(status) = StatusItem::new(&self.status_actions, reading, computer) else {
                return;
            };
            self.status = Some(status);
        }
        let verdict = reading.map_or(NO_LATENCY, |(_, verdict)| verdict);
        self.status_verdict
            .set_text(format!("{computer} — {verdict}"));
    }

    /// Retires the power item IDs before another viewer can take clicks.
    pub fn leave_viewer(&mut self) {
        self.status = None;
        self.set_offers(None, &[]);
    }

    fn set_shortcuts(&mut self, shortcuts: Shortcuts) {
        if self
            .presses
            .iter()
            .map(|&(press, _)| press)
            .eq(shortcuts.presses())
        {
            return;
        }
        while self.keyboard.remove_at(0).is_some() {}
        self.presses.clear();
        for press in shortcuts.presses() {
            let item = MenuItem::new(press.name, true, None);
            if let Err(err) = self.keyboard.append(&item) {
                tracing::warn!(%err, "adding a keyboard shortcut failed");
            } else {
                self.presses.push((press, item.id().clone()));
            }
        }
        self.keyboard.set_enabled(!self.presses.is_empty());
    }

    fn set_microphone(&mut self, control: Control) {
        if self.microphone_control == control {
            return;
        }
        // Give each action a new item ID so a queued click cannot start another session's microphone.
        let item = CheckMenuItem::new(
            "Microphone",
            control.change().is_some(),
            control.is_on(),
            None,
        );
        if let Err(err) = self.view.insert(&item, 1) {
            tracing::warn!(%err, "adding the microphone menu item failed");
            return;
        }
        if let Err(err) = self.view.remove(&self.microphone) {
            tracing::warn!(%err, "removing the microphone menu item failed");
        }
        self.microphone = item;
        self.microphone_control = control;
    }

    fn set_viewer(&mut self, is_open: bool, has_side_window: bool) {
        if self.viewer.replace((is_open, has_side_window)) == Some((is_open, has_side_window)) {
            return;
        }
        self.disconnect.set_enabled(is_open);
        self.side_window.set_enabled(is_open);
        self.tvs.set_enabled(is_open);
        self.side_window.set_checked(has_side_window);
    }

    /// Shows the computers, with a check mark at the current one, and below them the ways to others and
    /// out.
    fn set_computers(&mut self, computers: &Arc<Computers>) {
        let shown = self.shown.as_ref();
        if shown.is_some_and(|shown| Arc::ptr_eq(shown, computers)) {
            return;
        }
        while self.computers.remove_at(0).is_some() {}
        let append = |item: &dyn IsMenuItem| {
            if let Err(err) = self.computers.append(item) {
                tracing::warn!(%err, "adding a menu item failed");
            }
        };
        let list = |Known { identity, name, .. }: &Known| {
            // A single `&` would mark the letter after it as a shortcut.
            let text = name.replace('&', "&&");
            let item = CheckMenuItem::new(text, true, computers.is_current(identity), None);
            append(&item);
            Listed {
                identity: identity.clone(),
                id: item.id().clone(),
            }
        };
        let mut listed = Vec::new();
        if let Some(current) = computers.unsaved() {
            listed.push(list(current));
            append(&PredefinedMenuItem::separator());
        }
        listed.extend(computers.saved.iter().map(list));
        if !computers.saved.is_empty() {
            append(&PredefinedMenuItem::separator());
        }
        append(&self.add);
        append(&PredefinedMenuItem::separator());
        append(&self.disconnect);
        self.listed = listed;
        self.shown = Some(Arc::clone(computers));
    }

    /// Keeps the Power menu and its item IDs while the same actions are available.
    fn set_offers(&mut self, direct: Option<Direct>, hardware: &[HardwareOffer]) {
        let Self {
            power,
            status_actions,
            items,
            enabled,
            ..
        } = self;
        let mut shown = items.iter().map(|item| &item.offer);
        let direct = direct.into_iter().flat_map(Direct::offers);
        if direct.clone().all(|offer| shown.next() == Some(&offer))
            && hardware
                .iter()
                .all(|offer| matches!(shown.next(), Some(Offer::JetKvm(old)) if old == offer))
            && shown.next().is_none()
        {
            return;
        }
        // Clicks on removed items find no item, so a click from an ended session is dropped.
        for Item { item, .. } in items.drain(..) {
            for err in [power.remove(&item), status_actions.remove(&item)]
                .into_iter()
                .filter_map(Result::err)
            {
                tracing::warn!(%err, "removing a menu item failed");
            }
        }
        for offer in direct.chain(hardware.iter().cloned().map(Offer::JetKvm)) {
            let item = MenuItem::new(format!("{}…", offer.label()), *enabled, None);
            for err in [power.append(&item), status_actions.append(&item)]
                .into_iter()
                .filter_map(Result::err)
            {
                tracing::warn!(%err, "adding a menu item failed");
            }
            items.push(Item { offer, item });
        }
        power.set_enabled(!items.is_empty());
    }

    /// Enables or disables every offer in place.
    fn set_enabled(&mut self, enabled: bool) {
        if std::mem::replace(&mut self.enabled, enabled) == enabled {
            return;
        }
        for Item { item, .. } in &self.items {
            item.set_enabled(enabled);
        }
    }

    /// Returns what the clicked item asks for, while the menu still has it.
    pub fn picked(&mut self, pick: MenuPick) -> Option<Picked> {
        let MenuPick(id) = pick;
        if self.microphone.id() == &id {
            // Undo muda's automatic check until the viewer accepts the change.
            self.microphone.set_checked(self.microphone_control.is_on());
            return self.microphone_control.change().map(Picked::Audio);
        }
        let mut listed = self.listed.iter();
        if let Some(Listed { identity, .. }) = listed.find(|listed| listed.id == id) {
            // muda moves the check mark by itself, which follows the connection instead.
            self.shown = None;
            return Some(Picked::Go(Go::To(identity.clone())));
        }
        let items = [
            (self.add.id(), Picked::Go(Go::Add)),
            (self.disconnect.id(), Picked::Go(Go::ToList)),
            (self.quit.id(), Picked::Go(Go::Quit)),
            (self.side_window.id(), Picked::SideWindow),
            (self.tvs.id(), Picked::Tvs),
        ];
        let mut items = items.into_iter();
        if let Some((_, picked)) = items.find(|(item, _)| **item == id) {
            if let Picked::SideWindow = picked {
                // It has moved the mark of this one too.
                self.viewer = None;
            }
            return Some(picked);
        }
        if let Some((press, _)) = self.presses.iter().find(|(_, item)| *item == id) {
            return Some(Picked::Press(*press));
        }
        let item = self.items.iter().find(|item| item.item.id() == &id)?;
        Some(Picked::Offer(item.offer.clone()))
    }
}

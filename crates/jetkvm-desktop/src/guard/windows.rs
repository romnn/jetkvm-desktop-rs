//! Windows waits for a low-level keyboard hook before delivering each key.
//! The hook runs on a dedicated thread while the picture has the keyboard.
//! The hook wakes the viewer only for keys that Windows will not deliver.
//! The Windows key and its shortcuts stay with Windows so it can always lock the desktop.
//! Exiting the thread removes the hook.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;

use jetkvm_desktop_client::hid::MouseButtons;
use jetkvm_desktop_client::state::GuestOs;
use parking_lot::Mutex;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_INSERT, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU,
    VK_RBUTTON, VK_RWIN, VK_SHIFT, VK_XBUTTON1, VK_XBUTTON2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, CallNextHookEx, GetForegroundWindow, GetMessageTime,
    GetMessageW, GetQueueStatus, GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId,
    HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_UP, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, QS_INPUT, SM_SWAPBUTTON, SetForegroundWindow, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_QUIT,
};
use windows::core::{Owned, PWSTR};
use winit::event::{ElementState, WindowEvent};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::platform::scancode::PhysicalKeyExtScancode as _;
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use winit::window::Window;

use super::capture::{Capture, Change, Key};
use crate::input::{Keys, Stroke, mouse_button};
use crate::shortcut::{self, Shortcut};
use crate::{UserEvent, WindowProxy};

/// Brings the shortcuts of Windows to one window while it is on.
pub struct Guard {
    /// The address of the window.
    window: isize,
    shortcuts: Vec<Shortcut>,
    proxy: WindowProxy,
    capture: Arc<Mutex<Capture>>,
    hook: Option<std::io::Result<Hook>>,
}

struct Hook {
    thread_id: u32,
    thread: JoinHandle<()>,
}

impl Guard {
    /// Makes one that is off.
    pub fn new(window: &Window, shortcuts: &[Shortcut], proxy: &WindowProxy) -> Self {
        let handle = window.window_handle().map(|handle| handle.as_raw());
        let window = match handle {
            Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
            _ => 0,
        };
        Self {
            window,
            shortcuts: shortcuts.to_vec(),
            proxy: proxy.clone(),
            capture: Arc::default(),
            hook: None,
        }
    }

    pub fn set(&mut self, on: bool, can_exit: bool, keys: &Keys) {
        let active = on || can_exit;
        let mut capture = self.capture.lock();
        (capture.shortcuts, capture.can_exit) = (on, can_exit);
        if active && self.hook.is_none() {
            capture.begin(keys);
            drop(capture);
            self.hook = Some(self.begin().inspect_err(|err| {
                tracing::warn!(%err, "the shortcuts of Windows stay here");
            }));
        } else if !active && !capture.has_presses(keys) && !capture.has_pending() {
            drop(capture);
            self.end();
        }
    }

    pub fn set_media_key_system(&self, media_key_system: Option<GuestOs>) {
        self.capture.lock().media_key_system = media_key_system;
    }

    /// A redraw can interrupt the message loop with earlier input still queued.
    pub fn next(&self, before: Option<&WindowEvent>) -> Option<Stroke> {
        let change = match before {
            Some(WindowEvent::KeyboardInput { event, .. }) => shortcut::MODIFIERS
                .into_iter()
                .find_map(|(code, modifier)| {
                    (event.physical_key == code).then_some(Change::Modifier(modifier, event.state))
                }),
            Some(WindowEvent::MouseInput { button, state, .. }) => {
                mouse_button(*button).map(|bit| Change::Button(bit, *state))
            }
            Some(WindowEvent::MouseWheel { .. } | WindowEvent::CursorMoved { .. }) | None => None,
            Some(_) => return None,
        };
        let mut capture = self.capture.lock();
        if !capture.has_pending() {
            return None;
        }
        if before.is_none() {
            // SAFETY: this reads the input flags of the calling thread.
            if unsafe { GetQueueStatus(QS_INPUT) } >> 16 != 0 {
                return None;
            }
            return capture.pop(None, None);
        }
        // SAFETY: this reads the timestamp of the message being dispatched on this thread.
        let time = unsafe { GetMessageTime() }.cast_unsigned();
        capture.pop(Some(time), change)
    }

    fn begin(&self) -> std::io::Result<Hook> {
        let hooked = Hooked {
            window: self.window,
            shortcuts: self.shortcuts.clone(),
            proxy: self.proxy.clone(),
            capture: Arc::clone(&self.capture),
        };
        let (begun, beginning) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("keys".into())
            .spawn(move || run(hooked, &begun))?;
        let thread_id = beginning.recv().map_err(std::io::Error::other)??;
        Ok(Hook { thread_id, thread })
    }

    fn end(&mut self) {
        let Some(Ok(Hook { thread_id, thread })) = self.hook.take() else {
            return;
        };
        // SAFETY: the message has no pointers, and a thread that has ended gets none.
        let told = unsafe { PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Err(err) = told {
            tracing::debug!(%err, "could not stop the keyboard hook");
            return;
        }
        if thread.join().is_err() {
            tracing::warn!("the hook ended by a panic");
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.end();
    }
}

/// Gives away the right to take foreground focus as the pointer leaves this full-screen viewer.
pub fn yield_focus(_guard: &mut Guard) {
    // SAFETY: `ASFW_ANY` is a constant sentinel and passes no pointers.
    if let Err(err) = unsafe { AllowSetForegroundWindow(ASFW_ANY) } {
        tracing::debug!(%err, "could not allow foreground focus");
    }
}

/// Moves foreground focus to this window when another full-screen viewer holds it.
pub fn take_focus(guard: &Guard) -> bool {
    if guard.window == 0 {
        return false;
    }
    let own = HWND(guard.window as *mut _);
    if is_other_fullscreen_viewer(own) != Some(true) {
        return false;
    }
    // SAFETY: `own` is the live HWND owned by this viewer window.
    if unsafe { SetForegroundWindow(own) }.as_bool() {
        return false;
    }
    tracing::debug!("SetForegroundWindow did not move focus");
    true
}

pub fn revoke_focus(_guard: &mut Guard) {}

fn process_image(process: HANDLE) -> Option<Vec<u16>> {
    let mut buffer = vec![0u16; 1024];
    let mut len = u32::try_from(buffer.len()).ok()?;
    // SAFETY: `buffer` is writable for `len` code units and `len` receives the count written.
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &raw mut len,
        )
    }
    .ok()?;
    buffer.truncate(usize::try_from(len).ok()?);
    (!buffer.is_empty()).then_some(buffer)
}

fn is_other_fullscreen_viewer(own: HWND) -> Option<bool> {
    // SAFETY: this only queries which window currently has foreground focus.
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_invalid() || foreground == own {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: `foreground` is a window handle and `pid` is a valid out-pointer.
    let thread = unsafe { GetWindowThreadProcessId(foreground, Some(&raw mut pid)) };
    // SAFETY: this only reads the current process identifier.
    if thread == 0 || pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return None;
    }
    // SAFETY: `OpenProcess` queries process metadata and returns a handle closed by `Owned`.
    let other = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // SAFETY: `other` is the owned handle just returned by `OpenProcess`.
    let other = unsafe { Owned::new(other) };
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the life of the process.
    if process_image(*other)? != process_image(unsafe { GetCurrentProcess() })? {
        return None;
    }
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid out-pointer for the window's bounding rectangle.
    unsafe { GetWindowRect(foreground, &raw mut rect) }.ok()?;
    // SAFETY: `MonitorFromWindow` returns an invalid handle if `foreground` has no monitor.
    let monitor = unsafe { MonitorFromWindow(foreground, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).ok()?,
        ..MONITORINFO::default()
    };
    // SAFETY: `monitor` is valid and `info.cbSize` matches `MONITORINFO`.
    Some(unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() && rect == info.rcMonitor)
}

thread_local! {
    /// What the hook of this thread is for.
    static HOOKED: RefCell<Option<Hooked>> = const { RefCell::new(None) };
}

/// Runs the hook until the thread is told to quit.
fn run(hooked: Hooked, begun: &mpsc::Sender<std::io::Result<u32>>) {
    HOOKED.set(Some(hooked));
    // SAFETY: the function has the signature of such a hook, and is there as long as the process.
    let hook = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), None, 0) } {
        Ok(hook) => hook,
        Err(err) => {
            let _ = begun.send(Err(std::io::Error::other(err)));
            return;
        }
    };
    let mut message = MSG::default();
    // From here on, the thread has a queue for the word to quit.
    // SAFETY: this only looks for messages of this thread.
    let is_waiting = unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_NOREMOVE) };
    tracing::trace!(?is_waiting, "the hook runs");
    // SAFETY: this only looks a number up.
    if begun.send(Ok(unsafe { GetCurrentThreadId() })).is_ok() {
        // SAFETY: Windows calls the hook within this, which ends with `WM_QUIT` or an error.
        while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.0 > 0 {}
    }
    // SAFETY: this is the hook from above.
    if let Err(err) = unsafe { UnhookWindowsHookEx(hook) } {
        tracing::debug!(%err, "the hook has ended already");
    }
}

/// Is called for every key on the computer, before anything else gets it.
unsafe extern "system" fn on_key(code: i32, kind: WPARAM, event: LPARAM) -> LRESULT {
    let takes = u32::try_from(code) == Ok(HC_ACTION) && {
        // SAFETY: with this code, Windows passes such an event, which outlives the call.
        let event = unsafe { &*(event.0 as *const KBDLLHOOKSTRUCT) };
        HOOKED.with_borrow(|hooked| hooked.as_ref().is_some_and(|hooked| hooked.take(event)))
    };
    if takes {
        return LRESULT(1);
    }
    // SAFETY: these are the arguments of this call.
    unsafe { CallNextHookEx(None, code, kind, event) }
}

struct Hooked {
    window: isize,
    shortcuts: Vec<Shortcut>,
    proxy: WindowProxy,
    capture: Arc<Mutex<Capture>>,
}

impl Hooked {
    fn take(&self, event: &KBDLLHOOKSTRUCT) -> bool {
        let PhysicalKey::Code(code) = PhysicalKey::from_scancode(scan_code(event)) else {
            return false;
        };
        // Windows assigns A through Z to letters and uses lowercase character codes for function keys.
        let logical = if event.vkCode == u32::from(VK_INSERT.0) {
            Some(KeyCode::Insert)
        } else {
            char::from_u32(event.vkCode)
                .filter(char::is_ascii_uppercase)
                .and_then(shortcut::letter)
        };
        let key = Key {
            code,
            logical,
            state: if event.flags.contains(LLKHF_UP) {
                ElementState::Released
            } else {
                ElementState::Pressed
            },
            time: event.time,
            held: held_modifiers(),
            buttons: held_buttons(),
        };
        // SAFETY: this only looks up which window is in front.
        let foreground = unsafe { GetForegroundWindow() } == HWND(self.window as *mut _);
        let mut capture = self.capture.lock();
        let empty = !capture.has_pending();
        let takes = capture.take(key, &self.shortcuts, foreground);
        let wake = empty && capture.has_pending();
        drop(capture);
        if wake {
            self.proxy.tell(UserEvent::Captured);
        }
        takes
    }
}

fn is_down(VIRTUAL_KEY(key): VIRTUAL_KEY) -> bool {
    // SAFETY: this only looks up whether a key is down, as of before this event.
    unsafe { GetAsyncKeyState(key.into()) < 0 }
}

fn held_modifiers() -> ModifiersState {
    let mut held = ModifiersState::empty();
    held.set(ModifiersState::CONTROL, is_down(VK_CONTROL));
    held.set(ModifiersState::ALT, is_down(VK_MENU));
    held.set(ModifiersState::SHIFT, is_down(VK_SHIFT));
    held.set(ModifiersState::SUPER, is_down(VK_LWIN) || is_down(VK_RWIN));
    held
}

fn held_buttons() -> MouseButtons {
    // GetAsyncKeyState reads physical buttons while the window receives logical ones.
    // SAFETY: this reads the current button mapping without passing any pointers.
    let (primary, secondary) = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } == 0 {
        (VK_LBUTTON, VK_RBUTTON)
    } else {
        (VK_RBUTTON, VK_LBUTTON)
    };
    MouseButtons::default()
        .with(MouseButtons::PRIMARY, is_down(primary))
        .with(MouseButtons::SECONDARY, is_down(secondary))
        .with(MouseButtons::MIDDLE, is_down(VK_MBUTTON))
        .with(MouseButtons::BACK, is_down(VK_XBUTTON1))
        .with(MouseButtons::FORWARD, is_down(VK_XBUTTON2))
}

/// The extended bit distinguishes keypad Enter from Return.
fn scan_code(event: &KBDLLHOOKSTRUCT) -> u32 {
    event.scanCode
        | if event.flags.contains(LLKHF_EXTENDED) {
            0xe000
        } else {
            0
        }
}

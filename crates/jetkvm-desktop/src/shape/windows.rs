use color_eyre::eyre;
use jetkvm_desktop_video::FrameSize;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowInfo, WINDOWINFO, WM_NCDESTROY, WM_SIZING, WMSZ_BOTTOM, WMSZ_BOTTOMLEFT,
    WMSZ_BOTTOMRIGHT, WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT,
};
use windows::core::{BOOL, s, w};
use winit::dpi::PhysicalSize;
use winit::platform::windows::MonitorHandleExtWindows as _;
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use winit::window::{ResizeDirection, Window};

use super::geometry::Rect;

pub(super) fn constrain(
    window: &Window,
    picture: FrameSize,
    inner: Option<PhysicalSize<u32>>,
) -> eyre::Result<Option<PhysicalSize<u32>>> {
    let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
        eyre::bail!("the viewer has no Windows handle");
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    // Windows keeps the ratio itself, so no pointer to a viewer survives a switch of computers.
    let ratio = f64::from(picture.width) / f64::from(picture.height);
    let data = usize::try_from(ratio.to_bits())?;
    // SAFETY: the procedure lives for the whole program and the same pair updates its data.
    eyre::ensure!(
        unsafe { SetWindowSubclass(hwnd, Some(sizing), 0, data) }.as_bool(),
        "the resize procedure is refused by Windows"
    );
    Ok(inner.and_then(|inner| {
        if window.fullscreen().is_some()
            || window.is_maximized()
            || window.is_minimized() == Some(true)
        {
            return None;
        }
        let info = dimensions(hwnd)?;
        let work = window.available_monitors().filter_map(|screen| {
            let handle = HMONITOR(screen.hmonitor() as *mut _);
            let mut monitor = MONITORINFO {
                cbSize: u32::try_from(size_of::<MONITORINFO>()).ok()?,
                ..MONITORINFO::default()
            };
            // SAFETY: winit supplies the monitor handle and the record has the size Windows expects.
            unsafe { GetMonitorInfoW(handle, &raw mut monitor) }
                .as_bool()
                .then(|| Rect::from(monitor.rcWork))
        });
        let border = info.rcWindow.bottom - info.rcClient.bottom;
        let room = Rect::from(info.rcClient).room_below(work, border)?;
        super::fit(picture, inner, room)
    }))
}

impl From<RECT> for Rect {
    fn from(rect: RECT) -> Self {
        Self {
            x: rect.left..rect.right,
            y: rect.top..rect.bottom,
        }
    }
}

/// A snapped window can share the moving edge with its neighbor.
fn dimensions(hwnd: HWND) -> Option<WINDOWINFO> {
    if snapped(hwnd) {
        return None;
    }
    let mut info = WINDOWINFO {
        cbSize: u32::try_from(size_of::<WINDOWINFO>()).ok()?,
        ..WINDOWINFO::default()
    };
    // SAFETY: the window is live and the record has the size Windows expects.
    unsafe { GetWindowInfo(hwnd, &raw mut info) }.ok()?;
    Some(info)
}

/// Linking directly to `IsWindowArranged` would keep the viewer from starting before Windows 10 version 1903.
fn snapped(hwnd: HWND) -> bool {
    // SAFETY: the viewer links to user32 for the life of the process.
    unsafe {
        let Ok(library) = GetModuleHandleW(w!("user32.dll")) else {
            return false;
        };
        let Some(address) = GetProcAddress(library, s!("IsWindowArranged")) else {
            return false;
        };
        // SAFETY: this is the signature of IsWindowArranged and the window is alive.
        let arranged: unsafe extern "system" fn(HWND) -> BOOL = std::mem::transmute(address);
        arranged(hwnd).as_bool()
    }
}

unsafe extern "system" fn sizing(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if message == WM_SIZING
        && let Some(edge) = direction(wparam)
        && let Some(info) = dimensions(hwnd)
    {
        // SAFETY: WM_SIZING lends the procedure a writable rectangle until it returns.
        let rect = unsafe { &mut *(lparam.0 as *mut RECT) };
        let ratio = f64::from_bits(data as u64);
        let resized = Rect::from(*rect).resize(edge, ratio, decorations(&info));
        rect.left = resized.x.start;
        rect.top = resized.y.start;
        rect.right = resized.x.end;
        rect.bottom = resized.y.end;
        return LRESULT(1);
    } else if message == WM_NCDESTROY {
        // SAFETY: this is the last message of the window that owns this procedure.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(sizing), id) };
    }
    // SAFETY: the next procedure gets the arguments unchanged during the same call.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn decorations(info: &WINDOWINFO) -> PhysicalSize<i32> {
    let outer = info.rcWindow;
    let inner = info.rcClient;
    PhysicalSize::new(
        (outer.right - outer.left) - (inner.right - inner.left),
        (outer.bottom - outer.top) - (inner.bottom - inner.top),
    )
}

fn direction(edge: WPARAM) -> Option<ResizeDirection> {
    Some(match u32::try_from(edge.0).ok()? {
        WMSZ_TOP => ResizeDirection::North,
        WMSZ_BOTTOM => ResizeDirection::South,
        WMSZ_LEFT => ResizeDirection::West,
        WMSZ_RIGHT => ResizeDirection::East,
        WMSZ_TOPLEFT => ResizeDirection::NorthWest,
        WMSZ_TOPRIGHT => ResizeDirection::NorthEast,
        WMSZ_BOTTOMLEFT => ResizeDirection::SouthWest,
        WMSZ_BOTTOMRIGHT => ResizeDirection::SouthEast,
        _ => return None,
    })
}

//! What the windows draw with: the instance of the graphics driver, and the size and the pace that
//! their surfaces allow.

use winit::dpi::PhysicalSize;
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use winit::window::Window;

/// Returns the instance for the windows, which on Linux draws with OpenGL where there is no Vulkan.
///
/// The picker and the viewer share this instance.
pub fn instance(display: OwnedDisplayHandle, runtime: &tokio::runtime::Runtime) -> wgpu::Instance {
    let descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    if !cfg!(target_os = "linux") {
        return wgpu::Instance::new(descriptor);
    }
    let vulkan = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..descriptor
    });
    let adapters = runtime.block_on(vulkan.enumerate_adapters(wgpu::Backends::VULKAN));
    if adapters.is_empty() {
        opengl(display)
    } else {
        vulkan
    }
}

/// Returns an instance that draws with OpenGL on `display`.
///
/// The side window needs an EGL context of its own, so that its buffer swaps cannot hold up the
/// viewer.
pub fn opengl(display: OwnedDisplayHandle) -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::GL,
        ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display))
    })
}

/// Returns `size` as far as `device` can draw it, or `None` for a minimized window, which has none.
pub fn surface_size(device: &wgpu::Device, size: PhysicalSize<u32>) -> Option<PhysicalSize<u32>> {
    let most = device.limits().max_texture_dimension_2d;
    let size = PhysicalSize::new(size.width.min(most), size.height.min(most));
    (size.width > 0 && size.height > 0).then_some(size)
}

/// Whether `window` may present only what the compositor asked for with a frame callback, which
/// winit's `pre_present_notify` registers and the next redraw waits for.
///
/// OpenGL waits for that callback itself when it presents, and under Wayland a covered window gets
/// none.
pub fn needs_frame_callbacks(adapter: &wgpu::Adapter, window: &Window) -> bool {
    adapter.get_info().backend == wgpu::Backend::Gl && is_on_wayland(window)
}

pub fn is_on_wayland(window: &Window) -> bool {
    window
        .display_handle()
        .is_ok_and(|handle| matches!(handle.as_raw(), RawDisplayHandle::Wayland(_)))
}

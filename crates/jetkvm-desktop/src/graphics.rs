//! The instance of the graphics driver that the windows draw with.

use winit::event_loop::OwnedDisplayHandle;

/// Returns the instance for every window, which on Linux draws with OpenGL where there is no Vulkan.
pub fn instance(display: OwnedDisplayHandle, runtime: &tokio::runtime::Runtime) -> wgpu::Instance {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let has_vulkan = || {
        let adapters = runtime.block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        !adapters.is_empty()
    };
    if cfg!(target_os = "linux") && !has_vulkan() {
        opengl(display)
    } else {
        instance
    }
}

/// Returns an instance that can draw with OpenGL on `display`.
///
/// Everything drawn with OpenGL through one instance shares one context and its lock, held while a
/// window waits for the display, so each thread that draws needs an instance of its own.
pub fn opengl(display: OwnedDisplayHandle) -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::GL,
        ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display))
    })
}

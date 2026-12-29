//! What the windows draw with: the graphics driver, and the size and the pace that their surfaces allow.

use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use winit::dpi::PhysicalSize;
use winit::event_loop::{ActiveEventLoop, OwnedDisplayHandle};
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use winit::window::Window;

/// The graphics driver that the first window chooses, and each later one takes too.
#[derive(Clone, Default)]
pub struct Driver {
    instance: Rc<OnceCell<wgpu::Instance>>,
}

/// What a window is drawn with.
pub struct Drawing {
    pub instance: wgpu::Instance,
    pub surface: wgpu::Surface<'static>,
    pub adapter: wgpu::Adapter,
}

impl Driver {
    /// Returns what draws into `window`, on the graphics card that `preference` picks among several.
    ///
    /// # Errors
    ///
    /// Fails where no driver of this computer can draw into the window.
    pub fn open(
        &self,
        event_loop: &ActiveEventLoop,
        runtime: &tokio::runtime::Handle,
        window: &Arc<Window>,
        preference: wgpu::PowerPreference,
    ) -> eyre::Result<Drawing> {
        let drawing_with = |instance| Drawing::with(instance, runtime, window, preference);
        let drawing = if let Some(instance) = self.instance.get() {
            drawing_with(instance.clone())?
        } else if cfg!(target_os = "linux") {
            let vulkan = drawing_with(wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::VULKAN,
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            }));
            match vulkan {
                Ok(vulkan) if vulkan.is_on_card() => vulkan,
                vulkan => {
                    let opengl = drawing_with(opengl(event_loop.owned_display_handle()));
                    match (vulkan, opengl) {
                        (Ok(_), Ok(opengl))
                            if opengl.is_on_card() && opengl.can_configure(runtime, window) =>
                        {
                            opengl
                        }
                        (Ok(vulkan), _) => vulkan,
                        (Err(_), opengl) => opengl.wrap_err(
                            "nothing on this computer can draw a window: that takes Vulkan, OpenGL 3.3 or \
                             OpenGL ES 3.0, from the driver of the graphics card or from Mesa",
                        )?,
                    }
                }
            }
        } else {
            drawing_with(wgpu::Instance::new(
                wgpu::InstanceDescriptor::new_without_display_handle(),
            ))?
        };
        let info = drawing.adapter.get_info();
        tracing::debug!(name = %info.name, kind = ?info.device_type, api = ?info.backend, "chose what draws a window");
        self.instance.get_or_init(|| drawing.instance.clone());
        Ok(drawing)
    }
}

impl Drawing {
    /// Takes the best device of `instance` that can draw into `window`, which is the processor only without a
    /// graphics card.
    fn with(
        instance: wgpu::Instance,
        runtime: &tokio::runtime::Handle,
        window: &Arc<Window>,
        preference: wgpu::PowerPreference,
    ) -> eyre::Result<Self> {
        let surface = instance.create_surface(Arc::clone(window))?;
        let options = wgpu::RequestAdapterOptions {
            power_preference: preference,
            compatible_surface: Some(&surface),
            ..wgpu::RequestAdapterOptions::default()
        };
        let adapter = runtime.block_on(instance.request_adapter(&options))?;
        Ok(Self {
            instance,
            surface,
            adapter,
        })
    }

    fn is_on_card(&self) -> bool {
        self.adapter.get_info().device_type != wgpu::DeviceType::Cpu
    }

    /// Whether `window` takes a surface of this driver, which OpenGL finds out only as it configures one.
    ///
    /// NVIDIA's refuses that under Wayland.
    fn can_configure(&self, runtime: &tokio::runtime::Handle, window: &Arc<Window>) -> bool {
        let configure = || -> eyre::Result<()> {
            let surface = self.instance.create_surface(Arc::clone(window))?;
            let descriptor = wgpu::DeviceDescriptor {
                required_limits: wgpu::Limits::default()
                    .or_worse_values_from(&self.adapter.limits()),
                ..wgpu::DeviceDescriptor::default()
            };
            let (device, _) = runtime.block_on(self.adapter.request_device(&descriptor))?;
            let config = surface
                .get_default_config(&self.adapter, 1, 1)
                .ok_or_eyre("the surface supports no format")?;
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            surface.configure(&device, &config);
            runtime
                .block_on(scope.pop())
                .map_or(Ok(()), |err| Err(err.into()))
        };
        configure()
            .inspect_err(|err| tracing::debug!(%err, "OpenGL cannot draw into the window"))
            .is_ok()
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

/// Returns the time between two refreshes of the display that `window` is on, or that of a common one
/// where the system does not tell.
pub fn refresh(window: &Window) -> Duration {
    let rate = window
        .current_monitor()
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .filter(|rate| *rate > 0)
        .unwrap_or(60_000);
    Duration::from_secs(1000) / rate
}

/// Whether `window` may present only what the compositor asked for with a frame callback, which
/// winit's `pre_present_notify` registers and the next redraw waits for.
///
/// On Wayland, Mesa can block in a buffer swap until the compositor asks for another frame.
pub fn needs_frame_callbacks(adapter: &wgpu::Adapter, window: &Window) -> bool {
    adapter.get_info().backend == wgpu::Backend::Gl && is_on_wayland(window)
}

pub fn is_on_wayland(window: &Window) -> bool {
    window
        .display_handle()
        .is_ok_and(|handle| matches!(handle.as_raw(), RawDisplayHandle::Wayland(_)))
}

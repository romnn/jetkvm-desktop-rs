//! What the windows draw with: the graphics driver, and the size and the pace that their surfaces allow.

use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use winit::dpi::PhysicalSize;
use winit::event_loop::{ActiveEventLoop, OwnedDisplayHandle};
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use winit::window::{Window, WindowAttributes};

/// The graphics driver that the first window chooses, and each later one takes too.
#[derive(Clone, Default)]
pub struct Driver {
    instance: Rc<OnceCell<wgpu::Instance>>,
}

/// A window and a candidate driver for it.
pub struct Drawing {
    pub window: Arc<Window>,
    pub instance: wgpu::Instance,
    pub surface: wgpu::Surface<'static>,
    pub adapter: wgpu::Adapter,
}

impl Driver {
    /// Opens a window with the first driver on which `create` can configure its surface.
    ///
    /// # Errors
    ///
    /// Fails if the window cannot open or no driver can draw into it.
    pub fn open<T>(
        &self,
        event_loop: &ActiveEventLoop,
        runtime: &tokio::runtime::Handle,
        attributes: WindowAttributes,
        preference: wgpu::PowerPreference,
        create: impl Fn(Drawing) -> eyre::Result<T>,
    ) -> eyre::Result<T> {
        let window = Arc::new(event_loop.create_window(attributes)?);
        let candidate = |instance| Drawing::with(instance, runtime, &window, preference);
        let open = |drawing: Drawing| {
            let instance = drawing.instance.clone();
            let info = drawing.adapter.get_info();
            let canvas = create(drawing).inspect_err(|err| {
                tracing::debug!(%err, api = ?info.backend, "cannot draw into the window");
            })?;
            self.instance.get_or_init(|| instance);
            tracing::debug!(name = %info.name, kind = ?info.device_type, api = ?info.backend, "chose what draws a window");
            Ok(canvas)
        };
        if let Some(instance) = self.instance.get() {
            return open(candidate(instance.clone())?);
        }
        let descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        if !cfg!(target_os = "linux") {
            return open(candidate(wgpu::Instance::new(descriptor))?);
        }

        let vulkan = candidate(wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..descriptor
        }));
        let gl = || candidate(opengl(event_loop.owned_display_handle()));
        match vulkan {
            // Only a graphics card beats Vulkan on the processor.
            Ok(cpu) if !cpu.is_on_card() => match gl() {
                Ok(card) if card.is_on_card() => open(card).or_else(|_| open(cpu)),
                other => open(cpu).or_else(|_| other.and_then(open)),
            },
            vulkan => vulkan.and_then(open).or_else(|_| gl().and_then(open)),
        }
        .wrap_err(
            "nothing on this computer can draw a window: that takes Vulkan, OpenGL 3.3 or \
             OpenGL ES 3.0, from the driver of the graphics card or from Mesa",
        )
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
            window: Arc::clone(window),
            instance,
            surface,
            adapter,
        })
    }

    fn is_on_card(&self) -> bool {
        self.adapter.get_info().device_type != wgpu::DeviceType::Cpu
    }
}

/// Configures the surface for the first frame.
///
/// # Errors
///
/// A driver can still refuse the window here, as NVIDIA's EGL does on Wayland.
pub fn configure(
    runtime: &tokio::runtime::Handle,
    surface: &wgpu::Surface<'_>,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    size: PhysicalSize<u32>,
    tearing: bool,
) -> eyre::Result<wgpu::SurfaceConfiguration> {
    let capabilities = surface.get_capabilities(adapter);
    // Both egui and decoded video supply gamma-encoded colors.
    let format = capabilities
        .formats
        .iter()
        .copied()
        .find(|format| !format.is_srgb())
        .or_else(|| capabilities.formats.first().copied())
        .ok_or_eyre("the surface supports no format")?;
    let size = surface_size(device, size).unwrap_or(PhysicalSize::new(1, 1));
    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        width: size.width,
        height: size.height,
        present_mode: present_mode(&capabilities, tearing),
        desired_maximum_frame_latency: 1,
        alpha_mode: wgpu::CompositeAlphaMode::Auto,
        view_formats: Vec::new(),
        color_space: wgpu::SurfaceColorSpace::Auto,
    };
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    surface.configure(device, &config);
    if let Some(err) = runtime.block_on(scope.pop()) {
        return Err(err.into());
    }
    Ok(config)
}

/// Shows the picture immediately if tearing is allowed and the surface supports it.
/// Otherwise the next refresh shows the newest picture where possible, or the next in order.
fn present_mode(capabilities: &wgpu::SurfaceCapabilities, tearing: bool) -> wgpu::PresentMode {
    let modes = &capabilities.present_modes;
    if tearing && modes.contains(&wgpu::PresentMode::Immediate) {
        wgpu::PresentMode::Immediate
    } else if modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::Fifo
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

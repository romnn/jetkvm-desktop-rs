//! What the windows draw with: the graphics driver, and the size and the pace that their surfaces allow.

use std::cell::OnceCell;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use jetkvm_desktop_video::{Acceleration, GraphicsDevice};
use winit::dpi::PhysicalSize;
use winit::event_loop::{ActiveEventLoop, EventLoopProxy, OwnedDisplayHandle};
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use winit::window::{Window, WindowAttributes};

use crate::drawing::{Artist, Drawer, Drawing, Gate, Target};
use crate::stages::Envelope;

/// The first window chooses the driver for the whole app.
///
/// On Wayland, NVIDIA's driver crashes when one instance goes while another begins.
/// Destroying a device that a decoder shared can block Vulkan indefinitely, so the next viewer keeps it.
pub struct Devices {
    driver: OnceCell<Driver>,
    display: OwnedDisplayHandle,
    runtime: tokio::runtime::Handle,
    events: EventLoopProxy<Envelope>,
    /// The one that a hardware decoder can share.
    shared: OnceCell<Device>,
    /// The one for a viewer that decodes in software alone.
    plain: OnceCell<Device>,
    /// What draws the side window, and what draws the list.
    side: OnceCell<Drawer>,
    list: OnceCell<Drawer>,
}

/// A window beside the video, of which one is open at a time.
#[derive(Debug, Clone, Copy)]
pub enum Role {
    Side,
    List,
}

/// Each drawing thread needs its own OpenGL context so that buffer swaps block only that thread.
enum Driver {
    Shared(wgpu::Instance),
    OpenGl,
}

impl Driver {
    fn instance(&self, display: &OwnedDisplayHandle) -> wgpu::Instance {
        match self {
            Self::Shared(instance) => instance.clone(),
            Self::OpenGl => opengl(display.clone()),
        }
    }
}

/// A driver that offers to draw into the window.
struct Candidate {
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    adapter: wgpu::Adapter,
}

/// What successive viewers can share.
#[derive(Clone)]
pub struct Device {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub graphics: GraphicsDevice,
}

/// A viewer's surface, ready for its first frame.
pub struct Canvas {
    pub surface: wgpu::Surface<'static>,
    pub config: wgpu::SurfaceConfiguration,
    pub device: Device,
}

impl Devices {
    pub fn new(
        display: OwnedDisplayHandle,
        runtime: &tokio::runtime::Runtime,
        events: EventLoopProxy<Envelope>,
    ) -> Self {
        Self {
            driver: OnceCell::new(),
            display,
            runtime: runtime.handle().clone(),
            events,
            shared: OnceCell::new(),
            plain: OnceCell::new(),
            side: OnceCell::new(),
            list: OnceCell::new(),
        }
    }

    /// AccessKit must attach to each egui window before the desktop sees it.
    pub fn egui_window(
        &self,
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
    ) -> eyre::Result<(Arc<Window>, accesskit_winit::Adapter)> {
        #[cfg(target_os = "macos")]
        let active = attributes.active;
        let window = Arc::new(event_loop.create_window(attributes.with_visible(false))?);
        let access = accesskit_winit::Adapter::with_event_loop_proxy(
            event_loop,
            &window,
            self.events.clone(),
        );
        // On macOS winit gives the keyboard to every window it shows after creation.
        #[cfg(target_os = "macos")]
        if !active {
            crate::native::appkit_window(&window)?.orderFront(None);
            return Ok((window, access));
        }
        window.set_visible(true);
        Ok((window, access))
    }

    /// Has the thread for windows of this `role` draw `window`, on the GPU of the viewers once there was one.
    pub fn draw(
        &self,
        role: Role,
        window: Arc<Window>,
        gate: Arc<Gate>,
        artist: impl Artist + 'static,
    ) -> eyre::Result<Drawing> {
        let drawer = match role {
            Role::Side => &self.side,
            Role::List => &self.list,
        };
        let start_thread = |instance| {
            let events = self.events.clone();
            Drawer::begin(instance, self.runtime.clone(), move |window| {
                let _ = events.send_event(Envelope::WindowEnded(window));
            })
        };
        let (drawer, target) = if let Some(driver) = self.driver.get() {
            let drawer = if let Some(drawer) = drawer.get() {
                drawer
            } else {
                let begun = start_thread(driver.instance(&self.display))?;
                drawer.get_or_init(|| begun)
            };
            let adapter = match driver {
                Driver::Shared(_) => self
                    .shared
                    .get()
                    .or_else(|| self.plain.get())
                    .map(|device| device.adapter.clone()),
                Driver::OpenGl => None,
            };
            (drawer, drawer.target(&window, adapter)?)
        } else {
            // Only the first window has to prove the driver before the thread can take over.
            let (instance, target) =
                self.choose(&window, wgpu::PowerPreference::LowPower, |candidate| {
                    let target = Target::first(
                        candidate.surface,
                        candidate.adapter,
                        window.inner_size(),
                        &self.runtime,
                    )?;
                    Ok((candidate.instance, target))
                })?;
            let begun = start_thread(instance)?;
            (drawer.get_or_init(|| begun), target)
        };
        Ok(drawer.draw(window, gate, target, artist))
    }

    /// Configures the viewer's window with the device kept for its kind of decoder.
    pub fn open(
        &self,
        window: &Arc<Window>,
        acceleration: Acceleration,
        tearing: bool,
    ) -> eyre::Result<Canvas> {
        let kept = match acceleration {
            Acceleration::Hardware => &self.shared,
            Acceleration::Off => &self.plain,
        };
        let configure_window = |surface, device: Device| {
            let config = configure(
                &self.runtime,
                &surface,
                &device.adapter,
                &device.graphics.device,
                window.inner_size(),
                tearing,
            )?;
            Ok(Canvas {
                surface,
                config,
                device,
            })
        };
        if let Some(device) = kept.get() {
            let surface = device.instance.create_surface(Arc::clone(window))?;
            return configure_window(surface, device.clone());
        }
        let canvas = self.choose(
            window,
            wgpu::PowerPreference::HighPerformance,
            |candidate| {
                let device = Device::open(
                    candidate.instance,
                    candidate.adapter,
                    acceleration,
                    &self.runtime,
                )?;
                configure_window(candidate.surface, device)
            },
        )?;
        kept.get_or_init(|| canvas.device.clone());
        Ok(canvas)
    }

    /// Keeps the driver only once the real window has accepted its configuration.
    fn choose<T>(
        &self,
        window: &Arc<Window>,
        preference: wgpu::PowerPreference,
        create: impl Fn(Candidate) -> eyre::Result<T>,
    ) -> eyre::Result<T> {
        let candidate = |instance| Candidate::with(instance, &self.runtime, window, preference);
        if let Some(driver) = self.driver.get() {
            return create(candidate(driver.instance(&self.display))?);
        }
        let open = |drawing: Candidate| {
            let info = drawing.adapter.get_info();
            let driver = match info.backend {
                wgpu::Backend::Gl => Driver::OpenGl,
                _ => Driver::Shared(drawing.instance.clone()),
            };
            let canvas = create(drawing).inspect_err(|err| {
                tracing::debug!(%err, api = ?info.backend, "cannot draw into the window");
            })?;
            self.driver.get_or_init(|| driver);
            tracing::debug!(name = %info.name, kind = ?info.device_type, api = ?info.backend, "chose what draws a window");
            Ok(canvas)
        };
        let descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        if !cfg!(target_os = "linux") {
            return open(candidate(wgpu::Instance::new(descriptor))?);
        }

        let vulkan = candidate(wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..descriptor
        }));
        let gl = || candidate(opengl(self.display.clone()));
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

impl Device {
    fn open(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        acceleration: Acceleration,
        runtime: &tokio::runtime::Handle,
    ) -> eyre::Result<Self> {
        let graphics =
            runtime.block_on(jetkvm_desktop_video::request_device(&adapter, acceleration))?;
        // Polling a lost device can panic before the event loop could handle a request to quit.
        // The JetKVM releases what the target holds once it misses the session.
        graphics.device.set_device_lost_callback(|_, message| {
            tracing::error!(%message, "the graphics device is lost, which ends the viewer");
            crate::end(true);
        });
        Ok(Self {
            instance,
            adapter,
            graphics,
        })
    }
}

impl Candidate {
    fn with(
        instance: wgpu::Instance,
        runtime: &tokio::runtime::Handle,
        window: &Arc<Window>,
        preference: wgpu::PowerPreference,
    ) -> eyre::Result<Self> {
        let surface = instance.create_surface(Arc::clone(window))?;
        let adapter = adapter(&instance, &surface, preference, runtime)?;
        Ok(Self {
            instance,
            surface,
            adapter,
        })
    }

    fn is_on_card(&self) -> bool {
        self.adapter.get_info().device_type != wgpu::DeviceType::Cpu
    }
}

/// Asks the driver for an adapter that can present to this surface.
pub fn adapter(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'_>,
    preference: wgpu::PowerPreference,
    runtime: &tokio::runtime::Handle,
) -> Result<wgpu::Adapter, wgpu::RequestAdapterError> {
    let options = wgpu::RequestAdapterOptions {
        power_preference: preference,
        compatible_surface: Some(surface),
        ..wgpu::RequestAdapterOptions::default()
    };
    runtime.block_on(instance.request_adapter(&options))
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
fn opengl(display: OwnedDisplayHandle) -> wgpu::Instance {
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

/// Returns the display's refresh interval, assuming 60 Hz when the system gives no rate.
pub fn refresh(window: &Window) -> Duration {
    Duration::from_secs(1000) / refresh_millihertz(window).unwrap_or(60_000)
}

/// Returns the current monitor's rate in millihertz if the system knows it.
pub fn refresh_millihertz(window: &Window) -> Option<u32> {
    window
        .current_monitor()
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .filter(|rate| *rate > 0)
}

/// Whether the window must wait for the compositor to request each frame.
/// Winit registers a callback at `pre_present_notify` and waits for it before the next redraw.
///
/// On Wayland, Mesa can block in a buffer swap until the compositor asks for another frame.
pub fn needs_frame_callbacks(adapter: &wgpu::Adapter, window: &Window) -> bool {
    adapter.get_info().backend == wgpu::Backend::Gl && is_on_wayland(window)
}

/// Brings `window` to the front and gives it the keyboard.
/// Wayland needs to know which window received the click.
#[cfg_attr(
    not(target_os = "linux"),
    expect(unused_variables, reason = "only Wayland asks where the user clicked")
)]
pub fn bring_to_front(window: &Window, clicked: &Window) {
    if window.is_minimized() == Some(true) {
        window.set_minimized(false);
    }
    window.focus_window();
    #[cfg(target_os = "linux")]
    winit::platform::wayland::WindowExtWayland::activate_for_click_in(window, clicked);
}

pub fn is_on_wayland(window: &Window) -> bool {
    window
        .display_handle()
        .is_ok_and(|handle| matches!(handle.as_raw(), RawDisplayHandle::Wayland(_)))
}

//! Importing decoded CoreVideo pixel buffers into `wgpu`'s Metal backend without copying
//! their planes through the CPU.
//!
//! Each plane's `wgpu::hal::metal::Texture` carries a [`hal::DropCallback`] owning its
//! `CVMetalTexture` and a shared `Arc<Backing>` retaining the `CVPixelBuffer` and the
//! [`CVMetalTextureCache`].
//! `wgpu_core`'s `LifetimeTracker` keeps every texture referenced by a submitted command
//! buffer alive until Metal's completion handler signals that submission complete, then drops
//! the `hal::metal::Texture` (`MTLTexture` first, `DropGuard` last).
//! Once both planes' callbacks drop their `CVMetalTexture`s, `Backing::drop` releases the
//! `CVPixelBuffer` and flushes the cache so CoreVideo returns the buffer to VideoToolbox.

use std::ptr::{self, NonNull};
use std::sync::Arc;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVImageBufferIsFlipped, CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture,
    CVMetalTextureIsFlipped, CVPixelBuffer, kCVMetalTextureUsage,
};
use objc2_metal::{MTLPixelFormat, MTLTexture, MTLTextureType, MTLTextureUsage};
use parking_lot::Mutex;
use wgpu::hal;

use super::{DecodeError, NO_ERROR};
use crate::decode::{Acceleration, GraphicsDevice};
use crate::frame::{ColorSpace, FrameSize, PlaneTextures};

/// Handle to a Metal device and CoreVideo texture cache shared between VideoToolbox and
/// `wgpu`.
#[derive(Clone, Default)]
pub struct VideoContext {
    shared: Option<Arc<SharedMetal>>,
    acceleration: Acceleration,
}

impl VideoContext {
    /// Returns the context of a decoder that decodes only in software, beside no GPU.
    #[must_use]
    pub fn software() -> Self {
        Self {
            shared: None,
            acceleration: Acceleration::Off,
        }
    }

    pub(crate) fn acceleration(&self) -> Acceleration {
        self.acceleration
    }

    pub(super) fn shared(&self) -> Option<&Arc<SharedMetal>> {
        self.shared.as_ref()
    }
}

impl std::fmt::Debug for VideoContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VideoContext")
            .field("metal", &self.shared.is_some())
            .field("acceleration", &self.acceleration)
            .finish()
    }
}

/// Opens a `wgpu` device on `adapter`, paired with a CoreVideo Metal texture cache when
/// `acceleration` allows hardware and `adapter` uses the Metal backend.
///
/// Falls back to an ordinary `wgpu` device whose decoder uploads pictures through host
/// memory when `adapter` is not Metal or creating the texture cache fails.
///
/// # Errors
///
/// Returns [`wgpu::RequestDeviceError`] when the adapter cannot open a device.
pub async fn request_device(
    adapter: &wgpu::Adapter,
    acceleration: Acceleration,
) -> Result<GraphicsDevice, wgpu::RequestDeviceError> {
    let (device, queue) = crate::decode::plain_device(adapter).await?;
    let video = match acceleration {
        Acceleration::Hardware => match SharedMetal::new(&device) {
            Some(shared) => {
                tracing::info!("shared metal video device ready");
                VideoContext {
                    shared: Some(Arc::new(shared)),
                    acceleration: Acceleration::Hardware,
                }
            }
            None => VideoContext::default(),
        },
        Acceleration::Off => VideoContext::software(),
    };
    Ok(GraphicsDevice {
        device,
        queue,
        video,
    })
}

/// The Metal device and CoreVideo texture cache shared between the decoder and `wgpu`.
pub(super) struct SharedMetal {
    /// Declared before `device` so the texture cache drops before the `wgpu` device does.
    cache: Arc<Mutex<TextureCache>>,
    device: wgpu::Device,
}

impl SharedMetal {
    fn new(device: &wgpu::Device) -> Option<Self> {
        // The HAL guard ends before the device is cloned into `SharedMetal`.
        let cache = autoreleasepool(|_| {
            // SAFETY: the Metal HAL device is only inspected to borrow its `MTLDevice`,
            // never destroyed.
            let Some(hal_device) = (unsafe { device.as_hal::<hal::api::Metal>() }) else {
                tracing::warn!("wgpu device is not backed by Metal; using CPU upload");
                return None;
            };
            // SAFETY: `kCVMetalTextureUsage` is CoreVideo's constant key string.
            let usage_key = unsafe { kCVMetalTextureUsage };
            let usage = CFNumber::new_isize(MTLTextureUsage::ShaderRead.0.cast_signed());
            let attrs =
                CFDictionary::<CFString, CFType>::from_slices(&[usage_key], &[usage.as_ref()]);
            let mut raw = ptr::null_mut();
            // SAFETY: `raw_device()` is valid while `device` lives, `attrs` maps
            // `kCVMetalTextureUsage` to an `MTLTextureUsage` number, and `raw` receives a +1
            // retained cache on success.
            let status = unsafe {
                CVMetalTextureCache::create(
                    None,
                    None,
                    hal_device.raw_device(),
                    Some(attrs.as_opaque()),
                    NonNull::from(&mut raw),
                )
            };
            if status != NO_ERROR {
                tracing::warn!(status, "CVMetalTextureCacheCreate failed; using CPU upload");
                return None;
            }
            // SAFETY: `CVMetalTextureCacheCreate` returns a +1 retained object owned here.
            NonNull::new(raw).map(|cache| unsafe { CFRetained::from_raw(cache) })
        })?;
        Some(Self {
            cache: Arc::new(Mutex::new(TextureCache(cache))),
            device: device.clone(),
        })
    }
}

/// CoreVideo's Metal texture cache, serialized behind a [`Mutex`] because CoreVideo does not
/// guarantee concurrent calls on one cache are safe.
struct TextureCache(CFRetained<CVMetalTextureCache>);

// SAFETY: a `CVMetalTextureCache` is tied to its thread-safe `MTLDevice`, not to the thread
// that created it, and every call on it is serialized by `SharedMetal::cache`.
unsafe impl Send for TextureCache {}

impl TextureCache {
    fn flush(&self) {
        autoreleasepool(|_| {
            self.0.flush(0);
        });
    }
}

/// Holds the decoded pixel buffer until both plane textures drop, then releases the buffer
/// and flushes the cache.
///
/// Holding only the texture cache, never `wgpu::Device`, prevents reference cycles and keeps
/// `wgpu::Device` from dropping inside `wgpu`'s maintenance lock.
struct Backing {
    buffer: Option<CFRetained<CVPixelBuffer>>,
    cache: Arc<Mutex<TextureCache>>,
}

// SAFETY: CoreVideo pixel buffers are atomically reference-counted and not tied to a thread;
// `Backing` never locks or reads the buffer and only releases its reference on drop.
unsafe impl Send for Backing {}

// SAFETY: `Backing` exposes no shared access to `buffer`; it is shared through an `Arc` only
// so both planes' drop callbacks keep the buffer alive until both finish.
unsafe impl Sync for Backing {}

impl Drop for Backing {
    fn drop(&mut self) {
        // Release the pixel buffer before flushing so CoreVideo can recycle it during this
        // flush.
        self.buffer = None;
        self.cache.lock().flush();
    }
}

/// Keeps one plane's `CVMetalTexture` and the shared [`Backing`] alive until `wgpu` drops the
/// wrapped `MTLTexture`; `texture` is declared first so it drops before `backing`.
#[expect(
    dead_code,
    reason = "retaining the CVMetalTexture and Backing keeps the plane's IOSurface live \
              until wgpu drops the wrapped texture and flushes the cache"
)]
struct PlaneGuard {
    texture: CFRetained<CVMetalTexture>,
    backing: Arc<Backing>,
}

// SAFETY: `CVMetalTexture` is atomically reference-counted and `PlaneGuard` only drops it
// when `wgpu` runs its drop callback.
unsafe impl Send for PlaneGuard {}

// SAFETY: `PlaneGuard` exposes no shared access to `texture`.
unsafe impl Sync for PlaneGuard {}

/// One plane imported from CoreVideo before `wgpu` adopts it.
struct ImportedPlane {
    cv: CFRetained<CVMetalTexture>,
    mtl: Retained<ProtocolObject<dyn MTLTexture>>,
}

/// A decoded NV12 picture whose planes stay on the GPU as Metal textures backed by its
/// CoreVideo pixel buffer.
pub(crate) struct GpuPicture {
    device: wgpu::Device,
    /// Taken when the renderer binds the picture; dropping an unbound picture drops these
    /// textures and releases its CoreVideo objects at once.
    textures: Option<PlaneTextures>,
    size: FrameSize,
    color_space: ColorSpace,
}

impl GpuPicture {
    /// `wgpu`'s `LifetimeTracker` keeps each plane's `wgpu::Texture` and `DropCallback` alive
    /// until Metal finishes sampling it, so replacing a picture never recycles an in-use
    /// buffer.
    pub(crate) const REUSES_IMAGES: bool = false;

    pub(crate) fn size(&self) -> FrameSize {
        self.size
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    /// Builds the bind group that samples the picture's Metal plane textures on `device`.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::WrongDevice`] when `device` is not the Metal device the picture
    /// was imported for, or when the picture was already bound.
    pub(crate) fn bind_group(
        &mut self,
        device: &wgpu::Device,
        bind: impl FnOnce(&PlaneTextures) -> wgpu::BindGroup,
    ) -> Result<wgpu::BindGroup, DecodeError> {
        if self.device != *device {
            return Err(DecodeError::WrongDevice);
        }
        let textures = self.textures.take().ok_or(DecodeError::WrongDevice)?;
        Ok(bind(&textures))
    }
}

/// Wraps the luma and chroma planes of an uncropped NV12 `buffer` as `wgpu` Metal textures
/// through `shared`'s texture cache, returning `None` to fall back to CPU upload.
pub(super) fn import(
    shared: &Arc<SharedMetal>,
    buffer: &CFRetained<CVPixelBuffer>,
    size: FrameSize,
    color_space: ColorSpace,
) -> Option<GpuPicture> {
    let chroma_size = size.chroma();
    let imported = autoreleasepool(|_| {
        let flipped = CVImageBufferIsFlipped(buffer);
        let cache = shared.cache.lock();
        let luma = import_plane(&cache, buffer, MTLPixelFormat::R8Unorm, size, 0, flipped)?;
        let chroma = import_plane(
            &cache,
            buffer,
            MTLPixelFormat::RG8Unorm,
            chroma_size,
            1,
            flipped,
        )?;
        Some([luma, chroma])
    });
    let Some([luma, chroma]) = imported else {
        // Evict any entry created before the failure so the cache does not pin `buffer`.
        shared.cache.lock().flush();
        return None;
    };

    let backing = Arc::new(Backing {
        buffer: Some(buffer.clone()),
        cache: Arc::clone(&shared.cache),
    });
    let [luma, chroma] = [
        (luma, wgpu::TextureFormat::R8Unorm, size),
        (chroma, wgpu::TextureFormat::Rg8Unorm, chroma_size),
    ]
    .map(|(plane, format, extent)| wrap_plane(&shared.device, plane, &backing, format, extent));
    Some(GpuPicture {
        device: shared.device.clone(),
        textures: Some(PlaneTextures { luma, chroma }),
        size,
        color_space,
    })
}

/// Wraps `plane` of `buffer` as a `CVMetalTexture` and extracts its `MTLTexture`.
fn import_plane(
    cache: &TextureCache,
    buffer: &CVPixelBuffer,
    pixel_format: MTLPixelFormat,
    size: FrameSize,
    plane: usize,
    buffer_flipped: bool,
) -> Option<ImportedPlane> {
    let mut raw = ptr::null_mut();
    // SAFETY: `cache` and `buffer` are valid, `size` matches the plane's dimensions checked
    // by the caller, and `raw` receives a +1 retained texture on success.
    let status = unsafe {
        CVMetalTextureCache::create_texture_from_image(
            None,
            &cache.0,
            buffer,
            None,
            pixel_format,
            size.width as usize,
            size.height as usize,
            plane,
            NonNull::from(&mut raw),
        )
    };
    if status != NO_ERROR {
        tracing::warn!(
            plane,
            status,
            "importing decoded picture into Metal failed; using CPU upload"
        );
        return None;
    }
    // SAFETY: `CVMetalTextureCacheCreateTextureFromImage` returns a +1 retained object.
    let cv = NonNull::new(raw).map(|texture| unsafe { CFRetained::from_raw(texture) })?;
    if CVMetalTextureIsFlipped(&cv) != buffer_flipped {
        tracing::warn!(plane, "imported Metal texture is flipped; using CPU upload");
        return None;
    }
    let mtl = CVMetalTextureGetTexture(&cv)?;
    Some(ImportedPlane { cv, mtl })
}

/// Adopts `plane` into `device` as a read-only sampled `wgpu::Texture` whose drop callback
/// keeps its CoreVideo texture and `backing` alive until GPU completion.
fn wrap_plane(
    device: &wgpu::Device,
    plane: ImportedPlane,
    backing: &Arc<Backing>,
    format: wgpu::TextureFormat,
    size: FrameSize,
) -> wgpu::Texture {
    let descriptor = wgpu::TextureDescriptor {
        label: Some("decoded plane"),
        size: wgpu::Extent3d {
            width: size.width,
            height: size.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    let guard = PlaneGuard {
        texture: plane.cv,
        backing: Arc::clone(backing),
    };
    // `wgpu` runs this once its `hal::metal::Texture` drops after every GPU submission that
    // sampled it has completed.
    // ast-grep-ignore: no-explicit-drop
    let release: hal::DropCallback = Box::new(move || drop(guard));
    // SAFETY: CoreVideo created `plane.mtl` on `device`'s `MTLDevice` as a 2D, single-mip,
    // single-layer, single-sample `ShaderRead` texture matching `format` and `size`;
    // `release` keeps its `CVMetalTexture` and `CVPixelBuffer` alive until `wgpu` drops it.
    let hal_texture = unsafe {
        hal::metal::Device::texture_from_raw(
            plane.mtl,
            format,
            MTLTextureType::Type2D,
            1,
            1,
            descriptor.size.into(),
            Some(release),
        )
    };
    // SAFETY: `hal_texture` belongs to `device`, matches `descriptor`, holds samples
    // VideoToolbox already decoded synchronously, and is only sampled as a shader resource.
    unsafe {
        device.create_texture_from_hal::<hal::api::Metal>(
            hal_texture,
            &descriptor,
            wgpu::TextureUses::RESOURCE,
        )
    }
}

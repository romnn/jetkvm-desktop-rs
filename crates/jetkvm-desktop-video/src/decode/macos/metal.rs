//! Importing decoded CoreVideo pixel buffers into `wgpu`'s Metal backend without copying
//! their planes through the CPU.
//!
//! VideoToolbox decodes into Metal-compatible, IOSurface-backed NV12 `CVPixelBuffer`s.
//! Each plane is wrapped as a `CVMetalTexture` through a [`CVMetalTextureCache`] bound to
//! `wgpu`'s `MTLDevice`, then adopted by `wgpu` through
//! [`wgpu::hal::metal::Device::texture_from_raw`] and [`wgpu::Device::create_texture_from_hal`].
//!
//! ## Lifetime guarantee
//!
//! Each `CVMetalTexture` and its underlying `CVPixelBuffer` stay alive until the GPU has
//! finished every use of them, and no longer, through `wgpu`'s resource lifetime tracking:
//!
//! 1. Each plane's `wgpu::hal::metal::Texture` carries a [`hal::DropCallback`] that owns a
//!    [`PlaneGuard`], which retains that plane's `CVMetalTexture` and a shared `Arc<Backing>`
//!    retaining the `CVPixelBuffer`.
//! 2. `wgpu_core`'s `LifetimeTracker` retains an `Arc` of every texture referenced by a
//!    submitted command buffer inside `EncoderInFlight::trackers`, and drops it in
//!    `triage_submissions` only after `wgpu_hal`'s Metal command buffer `addCompletedHandler`
//!    signals that submission complete (processed on the next `queue.submit`, `device.poll`,
//!    or `queue` drop).
//! 3. When the last reference drops, `wgpu_hal::metal::Texture` drops its `MTLTexture` first
//!    and its `DropGuard` last, invoking the callback.
//! 4. Dropping each [`PlaneGuard`] releases its `CVMetalTexture` before decrementing the
//!    shared [`Backing`]; once both planes have been released, `Backing::drop` releases the
//!    `CVPixelBuffer` and calls [`CVMetalTextureCache::flush`] so CoreVideo evicts the unused
//!    cache entries and returns the buffer to VideoToolbox's pool at once.

use std::ptr::{self, NonNull};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVImageBufferIsFlipped, CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture,
    CVMetalTextureIsFlipped, CVPixelBuffer, kCVMetalTextureUsage,
};
use objc2_metal::{MTLDevice, MTLPixelFormat, MTLTexture, MTLTextureType, MTLTextureUsage};
use parking_lot::Mutex;
use wgpu::hal;

use super::{DecodeError, NO_ERROR};
use crate::decode::{Acceleration, GraphicsDevice};
use crate::frame::{ColorSpace, FrameSize, PlaneTextures};

/// Handle to a Metal device and CoreVideo texture cache shared between VideoToolbox and
/// `wgpu`.
///
/// Cloning is cheap and keeps the `wgpu` device and texture cache alive for as long as any
/// decoder needs them.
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
/// Without hardware, the Metal cache is not created.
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
            Ok(shared) => {
                tracing::info!("shared metal video device ready");
                VideoContext {
                    shared: Some(Arc::new(shared)),
                    acceleration: Acceleration::Hardware,
                }
            }
            Err(err) => {
                tracing::warn!(%err, "shared metal video device unavailable; using CPU upload");
                VideoContext::default()
            }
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
    #[cfg(test)]
    live_backings: Arc<AtomicUsize>,
}

impl SharedMetal {
    fn new(device: &wgpu::Device) -> Result<Self, CacheError> {
        // The HAL guard ends before the device is cloned into `SharedMetal`.
        let cache = {
            // SAFETY: the Metal HAL device is only inspected to borrow its `MTLDevice`,
            // never destroyed.
            let hal_device =
                unsafe { device.as_hal::<hal::api::Metal>() }.ok_or(CacheError::NotMetal)?;
            create_texture_cache(hal_device.raw_device())?
        };
        Ok(Self {
            cache: Arc::new(Mutex::new(TextureCache(cache))),
            device: device.clone(),
            #[cfg(test)]
            live_backings: Arc::new(AtomicUsize::new(0)),
        })
    }

    #[cfg(test)]
    pub(super) fn live_backings(&self) -> usize {
        self.live_backings.load(Ordering::Acquire)
    }
}

/// Why setting up a shared Metal texture cache failed.
#[derive(Debug, thiserror::Error)]
enum CacheError {
    #[error("the wgpu device is not backed by Metal")]
    NotMetal,
    #[error("CVMetalTextureCacheCreate failed with status {0}")]
    Status(i32),
    #[error("CVMetalTextureCacheCreate returned nothing")]
    Missing,
}

/// Why importing one pixel buffer into Metal failed, sending that picture to the CPU path.
#[derive(Debug, thiserror::Error)]
pub(super) enum ImportError {
    #[error(
        "CVMetalTextureCacheCreateTextureFromImage failed for plane {plane} with status {status}"
    )]
    CreateTexture { plane: usize, status: i32 },
    #[error("CVMetalTextureCacheCreateTextureFromImage returned nothing for plane {plane}")]
    MissingTexture { plane: usize },
    #[error("CVMetalTextureGetTexture returned nothing for plane {plane}")]
    MissingMetalTexture { plane: usize },
    #[error("imported Metal texture for plane {plane} does not match the expected layout")]
    UnexpectedLayout { plane: usize },
    #[error("imported Metal texture for plane {plane} has a different vertical orientation")]
    FlippedOrientation { plane: usize },
}

/// CoreVideo's Metal texture cache, kept behind a [`Mutex`] because CoreVideo does not
/// guarantee concurrent access to one cache is safe.
struct TextureCache(CFRetained<CVMetalTextureCache>);

// SAFETY: a `CVMetalTextureCache` is tied to its thread-safe `MTLDevice`, not to the thread
// that created it, and every call on it is serialized by `SharedMetal::cache`.
unsafe impl Send for TextureCache {}

impl TextureCache {
    /// Evicts unreferenced textures from the cache so CoreVideo releases their pixel buffers.
    fn flush(&self) {
        autoreleasepool(|_| {
            self.0.flush(0);
        });
    }
}

/// Holds the decoded pixel buffer until both imported plane textures drop, then releases the
/// buffer and flushes the cache.
///
/// Holding only the texture cache, never `wgpu::Device`, keeps the `wgpu` drop callback from
/// creating a reference cycle or dropping a `wgpu::Device` inside `wgpu`'s maintenance lock.
struct Backing {
    buffer: Option<CFRetained<CVPixelBuffer>>,
    cache: Arc<Mutex<TextureCache>>,
    #[cfg(test)]
    live_backings: Arc<AtomicUsize>,
}

// SAFETY: CoreVideo pixel buffers are reference-counted atomically and not tied to a thread;
// `Backing` never reads or locks the buffer and only releases its reference on drop.
unsafe impl Send for Backing {}

// SAFETY: `Backing` exposes no shared access to `buffer`; it is shared through an `Arc` only
// so both planes' drop callbacks keep the buffer alive until both finish.
unsafe impl Sync for Backing {}

impl Drop for Backing {
    fn drop(&mut self) {
        // Release the pixel buffer before flushing the cache so CoreVideo can recycle it
        // during this flush.
        self.buffer = None;
        self.cache.lock().flush();
        #[cfg(test)]
        self.live_backings.fetch_sub(1, Ordering::Release);
    }
}

/// Keeps one plane's `CVMetalTexture` and the picture's [`Backing`] alive until `wgpu` drops
/// the wrapped `MTLTexture`.
struct PlaneGuard {
    /// Declared before `backing` so each plane releases its `CVMetalTexture` before the last
    /// `Arc<Backing>` drops the pixel buffer and flushes the cache.
    #[expect(
        dead_code,
        reason = "retaining the CVMetalTexture keeps the plane's IOSurface view live for the \
                  GPU until wgpu drops the wrapped texture"
    )]
    texture: CFRetained<CVMetalTexture>,
    #[expect(
        dead_code,
        reason = "keeps the pixel buffer alive and flushes the texture cache once both \
                  planes drop"
    )]
    backing: Arc<Backing>,
}

// SAFETY: `CVMetalTexture` is a CoreFoundation/CoreVideo object with atomic thread-safe
// reference counting, and `PlaneGuard` only drops its reference when `wgpu` runs its drop
// callback.
unsafe impl Send for PlaneGuard {}

// SAFETY: `PlaneGuard` exposes no shared access to its `CVMetalTexture`.
unsafe impl Sync for PlaneGuard {}

/// One plane imported from CoreVideo before `wgpu` adopts it.
struct ImportedPlane {
    cv: CFRetained<CVMetalTexture>,
    mtl: Retained<ProtocolObject<dyn MTLTexture>>,
}

/// The `wgpu` textures of an imported picture and the device they belong to.
struct ImportedPlanes {
    device: wgpu::Device,
    textures: PlaneTextures,
}

/// A decoded NV12 picture whose planes stay on the GPU as Metal textures backed by its
/// CoreVideo pixel buffer.
pub(crate) struct GpuPicture {
    /// Taken when the renderer binds the picture; dropping an unbound picture drops these
    /// textures and releases its CoreVideo objects at once.
    planes: Option<ImportedPlanes>,
    size: FrameSize,
    color_space: ColorSpace,
}

impl GpuPicture {
    /// Replacing a picture in `VideoRenderer` never recycles its pixel buffer before the GPU
    /// has finished sampling it: `wgpu`'s `LifetimeTracker` keeps each plane's `wgpu::Texture`
    /// and its `DropCallback` alive until Metal's command-buffer completion handler signals
    /// the submission complete.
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
        let Some(imported) = self.planes.as_ref() else {
            return Err(DecodeError::WrongDevice);
        };
        if imported.device != *device {
            return Err(DecodeError::WrongDevice);
        }
        let bind_group = bind(&imported.textures);
        // The bind group now retains both textures; releasing them here lets `wgpu` drop them
        // as soon as the renderer replaces this bind group and the GPU finishes sampling them.
        self.planes = None;
        Ok(bind_group)
    }
}

/// Wraps the luma and chroma planes of an uncropped NV12 `buffer` as `wgpu` Metal textures
/// through `shared`'s texture cache.
pub(super) fn import(
    shared: &Arc<SharedMetal>,
    buffer: &CFRetained<CVPixelBuffer>,
    size: FrameSize,
    color_space: ColorSpace,
) -> Result<GpuPicture, ImportError> {
    let chroma_size = size.chroma();
    let imported = autoreleasepool(|_| {
        let (luma_cv, chroma_cv) = {
            let cache = shared.cache.lock();
            let luma_cv = create_plane_texture(&cache, buffer, MTLPixelFormat::R8Unorm, size, 0)?;
            let chroma_cv =
                create_plane_texture(&cache, buffer, MTLPixelFormat::RG8Unorm, chroma_size, 1)?;
            (luma_cv, chroma_cv)
        };
        let buffer_flipped = CVImageBufferIsFlipped(buffer);
        let luma = extract_plane(luma_cv, MTLPixelFormat::R8Unorm, size, 0, buffer_flipped)?;
        let chroma = extract_plane(
            chroma_cv,
            MTLPixelFormat::RG8Unorm,
            chroma_size,
            1,
            buffer_flipped,
        )?;
        Ok([luma, chroma])
    });
    let [luma, chroma] = match imported {
        Ok(planes) => planes,
        Err(err) => {
            // Evict any plane entry created before the failure so the cache does not pin the
            // buffer.
            shared.cache.lock().flush();
            return Err(err);
        }
    };

    #[cfg(test)]
    shared.live_backings.fetch_add(1, Ordering::Relaxed);
    let backing = Arc::new(Backing {
        buffer: Some(buffer.clone()),
        cache: Arc::clone(&shared.cache),
        #[cfg(test)]
        live_backings: Arc::clone(&shared.live_backings),
    });
    let luma_texture = wrap_plane(
        &shared.device,
        luma.mtl,
        PlaneGuard {
            texture: luma.cv,
            backing: Arc::clone(&backing),
        },
        wgpu::TextureFormat::R8Unorm,
        size,
    );
    let chroma_texture = wrap_plane(
        &shared.device,
        chroma.mtl,
        PlaneGuard {
            texture: chroma.cv,
            backing,
        },
        wgpu::TextureFormat::Rg8Unorm,
        chroma_size,
    );
    Ok(GpuPicture {
        planes: Some(ImportedPlanes {
            device: shared.device.clone(),
            textures: PlaneTextures {
                luma: luma_texture,
                chroma: chroma_texture,
            },
        }),
        size,
        color_space,
    })
}

/// Creates a CoreVideo texture cache on `metal_device` configured for shader-read textures.
fn create_texture_cache(
    metal_device: &ProtocolObject<dyn MTLDevice>,
) -> Result<CFRetained<CVMetalTextureCache>, CacheError> {
    autoreleasepool(|_| {
        // SAFETY: `kCVMetalTextureUsage` is CoreVideo's constant key string.
        let usage_key = unsafe { kCVMetalTextureUsage };
        let usage = CFNumber::new_isize(MTLTextureUsage::ShaderRead.0.cast_signed());
        let texture_attributes =
            CFDictionary::<CFString, CFType>::from_slices(&[usage_key], &[usage.as_ref()]);
        let mut cache = ptr::null_mut();
        // SAFETY: `metal_device` is a valid `MTLDevice` kept alive by the `wgpu` device,
        // `texture_attributes` maps `kCVMetalTextureUsage` to an `MTLTextureUsage` number as
        // CoreVideo documents, and `cache` receives a new owned reference on success.
        let status = unsafe {
            CVMetalTextureCache::create(
                None,
                None,
                metal_device,
                Some(texture_attributes.as_opaque()),
                NonNull::from(&mut cache),
            )
        };
        if status != NO_ERROR {
            return Err(CacheError::Status(status));
        }
        NonNull::new(cache)
            // SAFETY: `CVMetalTextureCacheCreate` follows the Create rule and returns a +1
            // retained object owned by the caller.
            .map(|cache| unsafe { CFRetained::from_raw(cache) })
            .ok_or(CacheError::Missing)
    })
}

/// Creates a `CVMetalTexture` viewing `plane` of `buffer` with `pixel_format` and `size`.
fn create_plane_texture(
    cache: &TextureCache,
    buffer: &CVPixelBuffer,
    pixel_format: MTLPixelFormat,
    size: FrameSize,
    plane: usize,
) -> Result<CFRetained<CVMetalTexture>, ImportError> {
    let mut raw = ptr::null_mut();
    // SAFETY: `cache` and `buffer` are valid CoreVideo objects, `size` matches the plane's
    // dimensions checked by the caller, and `raw` receives a new owned reference on success.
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
        return Err(ImportError::CreateTexture { plane, status });
    }
    NonNull::new(raw)
        // SAFETY: `CVMetalTextureCacheCreateTextureFromImage` follows the Create rule and
        // returns a +1 retained object owned by the caller.
        .map(|texture| unsafe { CFRetained::from_raw(texture) })
        .ok_or(ImportError::MissingTexture { plane })
}

/// Extracts and validates the `MTLTexture` behind `cv` before handing it to `wgpu`.
fn extract_plane(
    cv: CFRetained<CVMetalTexture>,
    expected_format: MTLPixelFormat,
    expected_size: FrameSize,
    plane: usize,
    buffer_flipped: bool,
) -> Result<ImportedPlane, ImportError> {
    if CVMetalTextureIsFlipped(&cv) != buffer_flipped {
        return Err(ImportError::FlippedOrientation { plane });
    }
    let mtl = CVMetalTextureGetTexture(&cv).ok_or(ImportError::MissingMetalTexture { plane })?;
    let layout_ok = mtl.textureType() == MTLTextureType::Type2D
        && mtl.pixelFormat() == expected_format
        && mtl.width() == expected_size.width as usize
        && mtl.height() == expected_size.height as usize
        && mtl.depth() == 1
        && mtl.mipmapLevelCount() == 1
        && mtl.sampleCount() == 1
        && mtl.arrayLength() == 1
        && mtl.usage().contains(MTLTextureUsage::ShaderRead)
        && !mtl.isFramebufferOnly();
    if !layout_ok {
        return Err(ImportError::UnexpectedLayout { plane });
    }
    Ok(ImportedPlane { cv, mtl })
}

/// Adopts `mtl_texture` into `device` as a read-only sampled `wgpu::Texture` whose drop
/// callback owns `guard`.
fn wrap_plane(
    device: &wgpu::Device,
    mtl_texture: Retained<ProtocolObject<dyn MTLTexture>>,
    guard: PlaneGuard,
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
    // `wgpu` runs this once its `hal::metal::Texture` drops after every GPU submission that
    // sampled it has completed.
    // ast-grep-ignore: no-explicit-drop
    let release: hal::DropCallback = Box::new(move || drop(guard));
    // SAFETY: `mtl_texture` was verified by `extract_plane` to be a 2D, single-mip,
    // single-layer, single-sample `ShaderRead` texture matching `format` and `size`, created
    // on `device`'s `MTLDevice`; `release` keeps its `CVMetalTexture` and `CVPixelBuffer`
    // alive until `wgpu` drops the texture after GPU completion.
    let hal_texture = unsafe {
        hal::metal::Device::texture_from_raw(
            mtl_texture,
            format,
            MTLTextureType::Type2D,
            1,
            1,
            descriptor.size.into(),
            Some(release),
        )
    };
    // SAFETY: `hal_texture` comes from `device`'s `MTLDevice`, matches `descriptor`, holds
    // samples VideoToolbox already decoded synchronously, and is only sampled as a shader
    // resource (`TextureUses::RESOURCE`).
    unsafe {
        device.create_texture_from_hal::<hal::api::Metal>(
            hal_texture,
            &descriptor,
            wgpu::TextureUses::RESOURCE,
        )
    }
}

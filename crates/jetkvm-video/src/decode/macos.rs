//! Hardware decoding on macOS through VideoToolbox.
//!
//! Each Annex B access unit is rewritten into the length-prefixed form VideoToolbox takes
//! and decoded synchronously into an IOSurface-backed NV12 pixel buffer.
//! [`Storage`] keeps the newest buffer locked for reading, so the renderer uploads its planes
//! straight from the memory the decoder wrote, which Apple silicon shares with the GPU.

use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::ptr::{self, NonNull};

use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGFloat, CGRect, Type,
};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets, kCMBlockBufferAssureMemoryNowFlag,
    kCMFormatDescriptionExtension_FullRangeVideo, kCMFormatDescriptionExtension_YCbCrMatrix,
    kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4,
};
use objc2_core_video::{
    CVImageBuffer, CVImageBufferGetCleanRect, CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
    VTDecompressionSession, kVTCouldNotFindVideoDecoderErr,
    kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
};

use crate::frame::{
    AccessUnit, Codec, ColorMatrix, ColorSpace, DecodedFrame, FrameSize, Nv12, Plane,
};
use crate::nal::{NalKind, ParameterSetKind};

/// The status of success, which `OSStatus` calls `noErr` and `CVReturn` `kCVReturnSuccess`.
const NO_ERROR: i32 = 0;

/// The size of the big-endian length before each NAL unit in a sample, the size of a `u32`.
const NAL_LENGTH_SIZE: c_int = 4;

/// A decoding failure.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// No hardware decoder takes this codec.
    #[error("no hardware decoder for {codec:?} in VideoToolbox")]
    NoHardware {
        /// The codec.
        codec: Codec,
    },
    /// The stream has not yet carried every kind of parameter set the codec needs.
    #[error("waiting for a keyframe with its parameter sets")]
    MissingParameterSets,
    /// A parameter set ends before the ID it declares.
    #[error("parameter set without an ID")]
    MalformedParameterSet,
    /// A NAL unit does not fit the four-byte length that precedes it in a sample.
    #[error("NAL unit of {length} bytes too large")]
    UnitTooLarge {
        /// The unit's length in bytes.
        length: usize,
    },
    /// A call into VideoToolbox, `CoreMedia` or CoreVideo failed.
    #[error("{step} failed with status {status}")]
    Status {
        /// The call.
        step: &'static str,
        /// The `OSStatus` or `CVReturn` it returned.
        status: i32,
    },
    /// A call reported success but returned no object.
    #[error("{step} returned nothing")]
    Missing {
        /// The call.
        step: &'static str,
    },
    /// The decoder returned a pixel format the renderer does not draw.
    #[error("unsupported decoded pixel format {format:#010x}")]
    PixelFormat {
        /// The CoreVideo pixel format code.
        format: u32,
    },
    /// The decoded picture's visible rectangle does not lie within its planes.
    #[error("decoded picture's visible rectangle {rect:?} does not fit its planes")]
    PlaneLayout {
        /// The clean rectangle CoreVideo reports, with its origin at the lower left.
        rect: CGRect,
    },
}

pub(crate) struct Decoder {
    /// The codec of the stream that the parameter sets belong to.
    codec: Option<Codec>,
    parameter_sets: ParameterSets,
    session: Option<Session>,
    /// The length-prefixed NAL units of the access unit being decoded.
    sample: Vec<u8>,
}

impl Decoder {
    /// Returns a decoder that opens a session once it has the parameter sets.
    pub(crate) fn new() -> Self {
        Self {
            codec: None,
            parameter_sets: ParameterSets::default(),
            session: None,
            sample: Vec::new(),
        }
    }

    pub(crate) fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        let decoded = self.decode_unit(unit);
        if decoded.is_err() {
            // The session goes with any picture it has not handed out; the next one opens
            // on the next unit, which the caller feeds from a keyframe on.
            self.session = None;
        }
        decoded
    }

    fn decode_unit(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        if self.codec != Some(unit.codec) {
            self.codec = Some(unit.codec);
            self.parameter_sets = ParameterSets::default();
            self.session = None;
        }

        // Parameter sets go into the stored sets, everything else into the sample.
        let mut changed = false;
        self.sample.clear();
        for nal in unit.nal_units() {
            match nal.kind {
                NalKind::ParameterSet { kind, id } => {
                    let id = id.ok_or(DecodeError::MalformedParameterSet)?;
                    changed |= self.parameter_sets.store(kind, id, nal.bytes);
                }
                NalKind::Other => {
                    let length =
                        u32::try_from(nal.bytes.len()).map_err(|_| DecodeError::UnitTooLarge {
                            length: nal.bytes.len(),
                        })?;
                    self.sample.extend_from_slice(&length.to_be_bytes());
                    self.sample.extend_from_slice(nal.bytes);
                }
            }
        }

        // New sets need a new format description and so a new session; the old one goes
        // first, so two never hold the hardware at once.
        if changed {
            self.session = None;
        }
        if self.sample.is_empty() {
            return Ok(());
        }
        let session = match &mut self.session {
            Some(session) => session,
            None => self
                .session
                .insert(Session::open(unit.codec, &self.parameter_sets)?),
        };
        session.decode(&self.sample)
    }

    pub(crate) fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let Some(session) = self.session.as_mut() else {
            return Ok(None);
        };
        let Some(buffer) = session.newest.take() else {
            return Ok(None);
        };
        Ok(Some(DecodedFrame {
            storage: Storage::new(buffer, session.color_space)?,
        }))
    }
}

/// The parameter sets the stream has carried, by kind and by the ID each declares.
///
/// A set replaces the stored one of its kind with the same ID, as in the decoding process
/// of both codecs, so a unit may update any subset of them.
#[derive(Default)]
struct ParameterSets {
    video: BTreeMap<u32, Vec<u8>>,
    sequence: BTreeMap<u32, Vec<u8>>,
    picture: BTreeMap<u32, Vec<u8>>,
}

impl ParameterSets {
    /// Stores `bytes` as the set of `kind` with `id`, and returns whether that changed the
    /// stored sets.
    fn store(&mut self, kind: ParameterSetKind, id: u32, bytes: &[u8]) -> bool {
        let sets = match kind {
            ParameterSetKind::Video => &mut self.video,
            ParameterSetKind::Sequence => &mut self.sequence,
            ParameterSetKind::Picture => &mut self.picture,
        };
        if sets
            .get(&id)
            .is_some_and(|stored| stored.as_slice() == bytes)
        {
            return false;
        }
        sets.insert(id, bytes.to_vec());
        true
    }

    /// Returns every stored set in the order `CoreMedia` takes them, VPS, SPS and then PPS,
    /// or `None` while a kind that `codec` needs is missing.
    fn ordered(&self, codec: Codec) -> Option<Vec<&[u8]>> {
        let needs_video = codec == Codec::H265;
        let complete = !self.sequence.is_empty()
            && !self.picture.is_empty()
            && (!needs_video || !self.video.is_empty());
        complete.then(|| {
            self.video
                .values()
                .chain(self.sequence.values())
                .chain(self.picture.values())
                .map(Vec::as_slice)
                .collect()
        })
    }
}

/// A decompression session for one version of the stored parameter sets.
struct Session {
    format: CFRetained<CMFormatDescription>,
    /// The colours the parameter sets describe, which every picture of the session shares.
    color_space: ColorSpace,
    decompression: CFRetained<VTDecompressionSession>,
    /// The newest decoded picture that has not been taken.
    newest: Option<CFRetained<CVPixelBuffer>>,
}

impl Session {
    fn open(codec: Codec, parameter_sets: &ParameterSets) -> Result<Self, DecodeError> {
        let parameter_sets = parameter_sets
            .ordered(codec)
            .ok_or(DecodeError::MissingParameterSets)?;
        let format = format_description(codec, &parameter_sets)?;
        let color_space = color_space(&format);

        // SAFETY: the keys are VideoToolbox's and CoreVideo's constant strings.
        let (hardware_key, formats_key, io_surface_key) = unsafe {
            (
                kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferIOSurfacePropertiesKey,
            )
        };
        let yes: &CFType = CFBoolean::new(true);
        // Without a software fallback, a machine that lacks the hardware gets a clear error.
        let specification = CFDictionary::<CFString, CFType>::from_slices(&[hardware_key], &[yes]);
        // The NV12 format of the stream's own range, so that VideoToolbox converts nothing.
        let pixel_format = CFNumber::new_i32(nv12_format(color_space.full_range).cast_signed());
        // An empty IOSurface dictionary asks for IOSurface-backed buffers with default options.
        let io_surface = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let attributes = CFDictionary::<CFString, CFType>::from_slices(
            &[formats_key, io_surface_key],
            &[pixel_format.as_ref(), io_surface.as_ref()],
        );

        let record = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(on_decoded),
            decompressionOutputRefCon: ptr::null_mut(),
        };
        let mut session = ptr::null_mut();
        // SAFETY: the dictionaries hold the key and value types VideoToolbox documents, the
        // session copies the callback record, and `session` receives a new reference.
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &format,
                Some(specification.as_opaque()),
                Some(attributes.as_opaque()),
                &raw const record,
                NonNull::from(&mut session),
            )
        };
        if status == kVTCouldNotFindVideoDecoderErr {
            return Err(DecodeError::NoHardware { codec });
        }
        check("VTDecompressionSessionCreate", status)?;
        // SAFETY: a Create function returns its object with a reference the caller owns.
        let session = unsafe { created("VTDecompressionSessionCreate", session)? };
        tracing::info!(?codec, "hardware decoder open");
        Ok(Self {
            format,
            color_space,
            decompression: session,
            newest: None,
        })
    }

    /// Decodes one sample of length-prefixed NAL units, keeping its picture as the newest
    /// if the decoder completed one.
    fn decode(&mut self, sample: &[u8]) -> Result<(), DecodeError> {
        let sample_buffer = self.sample_buffer(sample)?;
        let mut output = Output {
            status: NO_ERROR,
            picture: None,
        };
        // SAFETY: without the asynchronous or temporal processing flags, VideoToolbox calls
        // `on_decoded` for this frame before `decode_frame` returns, so `output` outlives
        // every use of the pointer, and nothing else touches it meanwhile.
        let status = unsafe {
            self.decompression.decode_frame(
                &sample_buffer,
                VTDecodeFrameFlags::empty(),
                (&raw mut output).cast(),
                ptr::null_mut(),
            )
        };
        check("VTDecompressionSessionDecodeFrame", status)?;
        check("decoding a frame", output.status)?;
        if let Some(picture) = output.picture {
            self.newest = Some(picture);
        }
        Ok(())
    }

    /// Copies `sample`, which must not be empty, into a sample buffer of one frame.
    fn sample_buffer(&self, sample: &[u8]) -> Result<CFRetained<CMSampleBuffer>, DecodeError> {
        let mut block = ptr::null_mut();
        // SAFETY: with no memory block and the default allocator, CoreMedia allocates
        // `sample.len()` bytes, at once because of the flag; `block` receives a new reference.
        check("CMBlockBufferCreateWithMemoryBlock", unsafe {
            CMBlockBuffer::create_with_memory_block(
                None,
                ptr::null_mut(),
                sample.len(),
                None,
                ptr::null(),
                0,
                sample.len(),
                kCMBlockBufferAssureMemoryNowFlag,
                NonNull::from(&mut block),
            )
        })?;
        // SAFETY: a Create function returns its object with a reference the caller owns.
        let block = unsafe { created("CMBlockBufferCreateWithMemoryBlock", block)? };
        // SAFETY: `sample` is readable for its length, which the block holds exactly.
        check("CMBlockBufferReplaceDataBytes", unsafe {
            CMBlockBuffer::replace_data_bytes(NonNull::from(sample).cast(), &block, 0, sample.len())
        })?;

        let sizes = [sample.len()];
        let mut sample_buffer = ptr::null_mut();
        // SAFETY: one sample without timing, whose size the one-entry array gives; the
        // sample buffer retains the block and the format description, and `sample_buffer`
        // receives a new reference.
        check("CMSampleBufferCreateReady", unsafe {
            CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(&self.format),
                1,
                0,
                ptr::null(),
                1,
                sizes.as_ptr(),
                NonNull::from(&mut sample_buffer),
            )
        })?;
        // SAFETY: a Create function returns its object with a reference the caller owns.
        unsafe { created("CMSampleBufferCreateReady", sample_buffer) }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is valid; Apple asks for invalidation before the last release,
        // so the teardown happens now rather than whenever the last reference goes.
        unsafe { self.decompression.invalidate() };
    }
}

/// Creates the format description that `parameter_sets`, in stream order, describe.
fn format_description(
    codec: Codec,
    parameter_sets: &[&[u8]],
) -> Result<CFRetained<CMFormatDescription>, DecodeError> {
    let pointers: Vec<NonNull<u8>> = parameter_sets
        .iter()
        .map(|set| NonNull::from(*set).cast())
        .collect();
    let sizes: Vec<usize> = parameter_sets.iter().map(|set| set.len()).collect();
    let pointers_ptr = NonNull::from(pointers.as_slice()).cast::<NonNull<u8>>();
    let sizes_ptr = NonNull::from(sizes.as_slice()).cast::<usize>();
    let mut format = ptr::null();
    // SAFETY: both arrays hold one entry per parameter set, each pointer is readable for its
    // size, and `format` receives a new reference.
    let status = unsafe {
        match codec {
            Codec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                None,
                parameter_sets.len(),
                pointers_ptr,
                sizes_ptr,
                NAL_LENGTH_SIZE,
                NonNull::from(&mut format),
            ),
            Codec::H265 => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                None,
                parameter_sets.len(),
                pointers_ptr,
                sizes_ptr,
                NAL_LENGTH_SIZE,
                None,
                NonNull::from(&mut format),
            ),
        }
    };
    check("CMVideoFormatDescriptionCreateFromParameterSets", status)?;
    // SAFETY: a Create function returns its object with a reference the caller owns.
    unsafe {
        created(
            "CMVideoFormatDescriptionCreateFromParameterSets",
            format.cast_mut(),
        )
    }
}

/// What the output callback reports for one frame.
struct Output {
    status: i32,
    picture: Option<CFRetained<CVPixelBuffer>>,
}

/// Receives a decoded frame into the [`Output`] that `frame` points to.
unsafe extern "C-unwind" fn on_decoded(
    _session: *mut c_void,
    frame: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _presentation_time: CMTime,
    _presentation_duration: CMTime,
) {
    // SAFETY: `frame` is the `Output` that `Session::decode` passed for this frame, which
    // stays alive and untouched until the decode call that runs this callback returns.
    let Some(output) = (unsafe { frame.cast::<Output>().as_mut() }) else {
        return;
    };
    if status != NO_ERROR {
        output.status = status;
    }
    // A dropped frame comes without an image, which leaves the previous picture newest.
    if let Some(image) = NonNull::new(image) {
        // SAFETY: the image is a valid pixel buffer during the callback, and retaining it
        // keeps it alive after.
        output.picture = Some(unsafe { CFRetained::retain(image) });
    }
}

/// A decoded NV12 picture whose planes stay readable for as long as it lives.
pub(crate) struct Storage {
    #[expect(
        dead_code,
        reason = "the lock keeps the planes that `luma` and `chroma` point into readable"
    )]
    buffer: LockedBuffer,
    size: FrameSize,
    color_space: ColorSpace,
    luma: PlaneLayout,
    chroma: PlaneLayout,
}

// SAFETY: CoreVideo buffers are reference counted atomically and not tied to a thread; the
// storage only reads the locked planes and unlocks them once, from whichever thread drops it.
unsafe impl Send for Storage {}

impl Storage {
    fn new(
        buffer: CFRetained<CVPixelBuffer>,
        color_space: ColorSpace,
    ) -> Result<Self, DecodeError> {
        let format = CVPixelBufferGetPixelFormatType(&buffer);
        if format != nv12_format(color_space.full_range) {
            return Err(DecodeError::PixelFormat { format });
        }
        let rect = CVImageBufferGetCleanRect(&buffer);
        let layout_error = DecodeError::PlaneLayout { rect };
        let Some(visible) = Visible::of(rect, CVPixelBufferGetHeight(&buffer)) else {
            return Err(layout_error);
        };
        if CVPixelBufferGetPlaneCount(&buffer) != 2 {
            return Err(layout_error);
        }

        let buffer = LockedBuffer::lock(buffer)?;
        let Visible {
            left,
            top,
            width,
            height,
        } = visible;
        // The chroma plane holds two bytes per two-by-two block of pixels, so a visible
        // rectangle at an even origin starts `left` bytes into chroma row `top / 2`.
        let (Some(luma), Some(chroma)) = (
            PlaneLayout::of(
                &buffer.0,
                0,
                PlaneRegion {
                    left_bytes: left,
                    top_row: top,
                    row_bytes: width,
                    rows: height,
                },
            ),
            PlaneLayout::of(
                &buffer.0,
                1,
                PlaneRegion {
                    left_bytes: left,
                    top_row: top / 2,
                    row_bytes: width.div_ceil(2) * 2,
                    rows: height.div_ceil(2),
                },
            ),
        ) else {
            return Err(layout_error);
        };
        Ok(Self {
            buffer,
            size: FrameSize { width, height },
            color_space,
            luma,
            chroma,
        })
    }

    pub(crate) fn size(&self) -> FrameSize {
        self.size
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    pub(crate) fn nv12(&self) -> Nv12<'_> {
        Nv12 {
            luma: self.luma.plane(),
            chroma: self.chroma.plane(),
        }
    }
}

/// The visible part of a buffer, in pixels from its top-left corner.
#[derive(Clone, Copy)]
struct Visible {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
}

impl Visible {
    /// Converts the clean rectangle `rect` of a buffer `buffer_height` rows tall, or returns
    /// `None` when it is empty, outside the buffer, or at an odd origin that 4:2:0 chroma
    /// cannot start at.
    fn of(rect: CGRect, buffer_height: usize) -> Option<Self> {
        let left = whole_pixels(rect.origin.x)?;
        let bottom = whole_pixels(rect.origin.y)?;
        let width = whole_pixels(rect.size.width)?;
        let height = whole_pixels(rect.size.height)?;
        // CoreVideo puts the origin at the lower-left corner, so the top edge lies `height`
        // rows above the bottom edge.
        let buffer_height = u32::try_from(buffer_height).ok()?;
        let top = buffer_height.checked_sub(bottom.checked_add(height)?)?;
        let usable = width > 0 && height > 0 && left.is_multiple_of(2) && top.is_multiple_of(2);
        usable.then_some(Self {
            left,
            top,
            width,
            height,
        })
    }
}

/// Rounds a coordinate to whole pixels, or returns `None` when it is negative or too large.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is rounded and checked to lie within the range of a u32 first"
)]
fn whole_pixels(value: CGFloat) -> Option<u32> {
    let rounded = value.round();
    (0.0..=CGFloat::from(u32::MAX))
        .contains(&rounded)
        .then_some(rounded as u32)
}

/// The rows of a plane that hold the visible rectangle.
#[derive(Clone, Copy)]
struct PlaneRegion {
    /// How many bytes into each row the visible part starts.
    left_bytes: u32,
    top_row: u32,
    /// How many bytes of each row are visible.
    row_bytes: u32,
    rows: u32,
}

/// Where the visible part of one plane of a locked buffer lies in memory.
#[derive(Clone, Copy)]
struct PlaneLayout {
    /// The first visible byte.
    start: NonNull<u8>,
    /// The length from the first visible byte to the last, across the row stride.
    length: usize,
    bytes_per_row: u32,
    rows: u32,
}

impl PlaneLayout {
    /// Returns where `region` of plane `index` of a locked buffer lies, or `None` when the
    /// plane does not hold it.
    fn of(buffer: &CVPixelBuffer, index: usize, region: PlaneRegion) -> Option<Self> {
        let PlaneRegion {
            left_bytes,
            top_row,
            row_bytes,
            rows,
        } = region;
        let base = NonNull::new(CVPixelBufferGetBaseAddressOfPlane(buffer, index).cast::<u8>())?;
        let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, index);
        let plane_rows = CVPixelBufferGetHeightOfPlane(buffer, index);
        let (left, top, row_bytes, rows_usize) = (
            left_bytes as usize,
            top_row as usize,
            row_bytes as usize,
            rows as usize,
        );
        let fits = rows > 0 && left + row_bytes <= stride && top + rows_usize <= plane_rows;
        if !fits {
            return None;
        }
        // SAFETY: the plane holds `plane_rows` rows of `stride` bytes, and the offset lies
        // within its row `top`, as checked above.
        let start = unsafe { base.add(top * stride + left) };
        Some(Self {
            start,
            length: stride * (rows_usize - 1) + row_bytes,
            bytes_per_row: u32::try_from(stride).ok()?,
            rows,
        })
    }

    fn plane(&self) -> Plane<'_> {
        let PlaneLayout {
            start,
            length,
            bytes_per_row,
            rows,
        } = *self;
        // SAFETY: `PlaneLayout::of` checked that the `length` bytes from `start` lie within
        // the plane, and the `Storage` holding this layout keeps the buffer locked.
        let bytes = unsafe { std::slice::from_raw_parts(start.as_ptr(), length) };
        Plane {
            bytes,
            bytes_per_row,
            rows,
        }
    }
}

/// A pixel buffer whose base address is locked for reading until it drops.
struct LockedBuffer(CFRetained<CVPixelBuffer>);

impl LockedBuffer {
    fn lock(buffer: CFRetained<CVPixelBuffer>) -> Result<Self, DecodeError> {
        // SAFETY: the buffer is valid; `drop` undoes the lock with the same flag.
        check("CVPixelBufferLockBaseAddress", unsafe {
            CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly)
        })?;
        Ok(Self(buffer))
    }
}

impl Drop for LockedBuffer {
    fn drop(&mut self) {
        // SAFETY: `lock` locked the buffer read-only, and this unlocks it once, with the
        // same flag as Apple requires.
        let status =
            unsafe { CVPixelBufferUnlockBaseAddress(&self.0, CVPixelBufferLockFlags::ReadOnly) };
        if status != NO_ERROR {
            tracing::warn!(status, "unlocking a decoded picture failed");
        }
    }
}

/// Returns the colours that the parameter sets behind `format` describe.
///
/// A stream that names no matrix is treated as BT.709, the matrix of high-definition video,
/// and one that does not claim the full range as limited range.
fn color_space(format: &CMFormatDescription) -> ColorSpace {
    // SAFETY: the keys and the value are CoreMedia's constant strings, and the extensions
    // come from a valid format description.
    let (bt601, matrix, full_range) = unsafe {
        (
            kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4,
            format.extension(kCMFormatDescriptionExtension_YCbCrMatrix),
            format.extension(kCMFormatDescriptionExtension_FullRangeVideo),
        )
    };
    let bt601: &CFType = bt601;
    let matrix = match matrix {
        Some(matrix) if *matrix == *bt601 => ColorMatrix::Bt601,
        _ => ColorMatrix::Bt709,
    };
    let full_range = full_range.is_some_and(|full_range| {
        full_range
            .downcast_ref::<CFBoolean>()
            .is_some_and(CFBoolean::as_bool)
    });
    ColorSpace { matrix, full_range }
}

/// Returns the CoreVideo code of NV12 in the full or the limited range.
fn nv12_format(full_range: bool) -> u32 {
    if full_range {
        kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
    } else {
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    }
}

fn check(step: &'static str, status: i32) -> Result<(), DecodeError> {
    if status == NO_ERROR {
        Ok(())
    } else {
        Err(DecodeError::Status { step, status })
    }
}

/// Takes over the reference to an object that a CoreFoundation-style Create function
/// returned through `object`.
///
/// # Safety
///
/// `object` must be null or carry a reference the caller owns.
unsafe fn created<T: Type>(
    step: &'static str,
    object: *mut T,
) -> Result<CFRetained<T>, DecodeError> {
    NonNull::new(object)
        // SAFETY: the caller owns the reference, which moves into the `CFRetained`.
        .map(|object| unsafe { CFRetained::from_raw(object) })
        .ok_or(DecodeError::Missing { step })
}

//! Decoding on macOS through VideoToolbox: in hardware where it can, and with VideoToolbox's
//! own software decoder otherwise.
//!
//! Each Annex B access unit is rewritten into the length-prefixed form VideoToolbox takes
//! and decoded synchronously into an IOSurface-backed NV12 pixel buffer.
//! The decoder keeps the stream's parameter sets in fixed slots by ID and builds the format
//! description from the chain that each picture's first slice selects.
//! When the [`VideoContext`] shares a Metal device, uncropped buffers are wrapped as live
//! Metal textures through `CVMetalTextureCache` and handed to `wgpu` without a CPU copy;
//! cropped buffers, buffers that fail Metal import, and contexts without a shared Metal
//! device fall back to [`HostPicture`], which locks the pixel buffer for reading and lets the
//! renderer upload its planes.
//!
//! The decoder owns its recovery, and a session never spans a gap: after lost access units,
//! a skipped picture, a failed decode or a new sequence it discards pictures until the next
//! random-access picture, which opens a fresh session, while the store keeps taking in
//! parameter sets.
//! The old session stays only to hand out the picture it decoded last.
//! [`Fallback`] decides when software-only sessions take over from hardware-preferred ones:
//! at once when a session does not open or cannot take the stream's format, and after
//! three failed restarts in a row otherwise.

mod metal;

use std::ffi::{c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGFloat, CGRect, Type,
};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets, kCMBlockBufferAssureMemoryNowFlag,
    kCMFormatDescriptionChromaLocation_Bottom, kCMFormatDescriptionChromaLocation_BottomLeft,
    kCMFormatDescriptionChromaLocation_Center, kCMFormatDescriptionChromaLocation_Top,
    kCMFormatDescriptionChromaLocation_TopLeft,
    kCMFormatDescriptionExtension_ChromaLocationTopField,
    kCMFormatDescriptionExtension_FullRangeVideo, kCMFormatDescriptionExtension_YCbCrMatrix,
    kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4,
};
use objc2_core_video::{
    CVImageBuffer, CVImageBufferGetCleanRect, CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetExtendedPixels, CVPixelBufferGetHeight,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount,
    CVPixelBufferGetWidth, CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
    VTDecompressionSession, VTSessionCopyProperty, kVTCouldNotFindVideoDecoderErr,
    kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
    kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
    kVTVideoDecoderUnsupportedDataFormatErr,
};

use self::metal::SharedMetal;
use crate::decode::Acceleration;
use crate::decode::annex_b::{self, FirstSlice, Nal};
use crate::decode::fallback::{Active, Fallback};
use crate::decode::store::{Chain, OutOfRange, Store};
use crate::frame::{
    AccessUnit, ChromaSiting, Codec, ColorMatrix, ColorSpace, DecodedFrame, FrameSize, HostPlanes,
    Plane, Siting,
};

pub(crate) use self::metal::GpuPicture;
pub use self::metal::{VideoContext, request_device};

/// The status of success, which `OSStatus` calls `noErr` and `CVReturn` `kCVReturnSuccess`.
const NO_ERROR: i32 = 0;

/// The size of the big-endian length before each NAL unit in a sample, the size of a `u32`.
const NAL_LENGTH_SIZE: c_int = 4;

/// A decoding failure.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// No decoder in VideoToolbox takes this codec or the stream's format, as far as it is
    /// allowed to look.
    #[error("no decoder for this {codec:?} stream in VideoToolbox")]
    NoDecoder {
        /// The codec.
        codec: Codec,
    },
    /// A picture uses a parameter set the stream has not carried.
    #[error("a picture refers to a parameter set the stream has not carried")]
    MissingParameterSets,
    /// A header ends early, or names an ID outside its range.
    #[error("malformed NAL unit header")]
    MalformedStream,
    /// An access unit holds slices of a picture without its first, so the picture is lost.
    #[error("an access unit holds slices of a picture without its first")]
    PartialPicture,
    /// The stream changed its format at a picture that depends on earlier ones, in a way
    /// the running session cannot follow.
    #[error("format change at a picture that is not a keyframe")]
    IncompatibleFormatChange,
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
    /// VideoToolbox decoded no picture for an access unit.
    #[error("no picture from VideoToolbox for an access unit")]
    NoPicture,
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
    /// The picture was imported for a different `wgpu` device than the renderer draws on.
    #[error("the picture was decoded on another device")]
    WrongDevice,
}

pub(crate) struct Decoder {
    /// The ways VideoToolbox is asked to decode, which one is used, and the session open
    /// with it; none takes pictures until a random-access picture opens one, at the start
    /// and after every gap.
    fallback: Fallback<Engine, Session>,
    /// The parameter sets of the stream, for its codec.
    store: Option<Store>,
    /// Shared Metal device and texture cache when decoded pictures stay on the GPU.
    metal: Option<Arc<SharedMetal>>,
    /// Gains one for each picture VideoToolbox completes.
    pictures: Arc<AtomicU64>,
}

/// The picture of an access unit, once its parameter sets went into the store.
struct Taken<'a> {
    slice: FirstSlice,
    /// The NAL units to decode the picture from.
    sample: Vec<&'a [u8]>,
}

/// How VideoToolbox is asked to decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Engine {
    /// In hardware where it can, and with its own software decoder otherwise.
    Hardware,
    /// Only with its software decoder.
    Software,
}

impl Decoder {
    /// Returns a decoder that opens a session at the first random-access picture, in
    /// hardware unless `video` allows none, and then only in software.
    pub(crate) fn with_context(video: &VideoContext, pictures: Arc<AtomicU64>) -> Self {
        let engines = match video.acceleration() {
            Acceleration::Hardware => vec![Engine::Hardware, Engine::Software],
            Acceleration::Off => vec![Engine::Software],
        };
        Self {
            fallback: Fallback::new(engines),
            store: None,
            metal: video.shared().map(Arc::clone),
            pictures,
        }
    }

    pub(crate) fn needs_keyframe(&self) -> bool {
        !self.fallback.is_open() && !self.fallback.exhausted()
    }

    pub(crate) fn backend(&self) -> Option<&'static str> {
        self.fallback
            .active()
            .and_then(|active| active.decoder.backend)
    }

    pub(crate) fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        // The pictures after a loss may depend on lost ones, whatever this unit carries, so
        // decoding starts afresh at the next random-access picture.
        if unit.after_loss {
            self.fallback.retire();
        }
        let decoded = self.decode_unit(unit);
        if decoded.is_err() {
            // Decoding starts afresh at the next random-access picture.
            self.fallback.retire();
        }
        decoded
    }

    pub(crate) fn skip(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        // The pictures after a loss before this unit, or after its skipped picture, may
        // depend on what is missing, so decoding starts afresh at the next random-access
        // picture; the loss counts even when the unit cannot be read, and a picture already
        // decoded stays to be handed out.
        if unit.after_loss {
            self.fallback.retire();
        }
        // Only a unit read to hold no coded samples skips no picture; one that cannot be
        // read may have held one, and one with slices but not the first held one.
        let taken = self.take_in(unit);
        if !matches!(taken, Ok(None)) {
            self.fallback.retire();
        }
        taken.map(drop)
    }

    /// Takes in the parameter sets of `unit`, and returns the first slice of its picture
    /// and the NAL units to decode it from, or `None` when it holds no coded samples.
    fn take_in<'a>(&mut self, unit: AccessUnit<'a>) -> Result<Option<Taken<'a>>, DecodeError> {
        if self
            .store
            .as_ref()
            .is_some_and(|store| store.codec() != unit.codec)
        {
            self.store = None;
            self.fallback.retire();
        }
        let store = self.store.get_or_insert_with(|| Store::new(unit.codec));

        // Parameter sets go into the store, everything else into the sample.
        let mut sample = Vec::new();
        let mut first_slice: Option<FirstSlice> = None;
        let mut slices = false;
        for bytes in annex_b::nal_units(unit.data) {
            match annex_b::parse(unit.codec, bytes).ok_or(DecodeError::MalformedStream)? {
                Nal::ParameterSet(set) => store.insert(set, bytes)?,
                Nal::FirstSlice(slice) => {
                    first_slice.get_or_insert(slice);
                    sample.push(bytes);
                }
                Nal::Slice => {
                    slices = true;
                    sample.push(bytes);
                }
                Nal::Other => sample.push(bytes),
            }
        }
        match first_slice {
            Some(slice) => Ok(Some(Taken { slice, sample })),
            None if slices => Err(DecodeError::PartialPicture),
            None => Ok(None),
        }
    }

    fn decode_unit(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        let Some(Taken { slice, sample }) = self.take_in(unit)? else {
            return Ok(());
        };
        let store = self.store.get_or_insert_with(|| Store::new(unit.codec));

        // The slice selects the active chain of parameter sets.
        let chain = store.chain(slice.picture_parameter_set)?;

        // A new sequence counts from its first picture on, so that a decoder no way took
        // asks for a keyframe of the new sequence at once.
        if let Some(chain) = chain {
            self.fallback.sequence(chain.sequence());
        }
        // Without a session that takes pictures, only a picture decoding can start at is
        // decoded, which opens a fresh one.
        if !self.fallback.is_open() && !slice.random_access() {
            return Ok(());
        }
        // A session started at a CRA picture skips the RASL pictures after it.
        if self.fallback.is_open() && !self.fallback.admits(slice.kind) {
            return Ok(());
        }

        // A running session decodes the picture while its format matches the chain or
        // VideoToolbox accepts the change; only a keyframe may replace it.
        let mut replacement = None;
        if let Some(Active {
            decoder: session, ..
        }) = self.fallback.active_mut()
        {
            let chain = chain.ok_or(DecodeError::MissingParameterSets)?;
            if !session.format.matches(&chain) {
                let format = Format::new(&chain)?;
                if session.accepts(&format) {
                    session.format = format;
                } else if slice.random_access() {
                    replacement = Some(format);
                } else {
                    return Err(DecodeError::IncompatibleFormatChange);
                }
            }
        }
        if replacement.is_some() {
            self.fallback.retire();
        }

        if !self.fallback.is_open() {
            // The only place a session starts: a random-access picture whose parameter
            // sets have all arrived.
            // A keyframe missing a set fails, so that the caller asks for another.
            let chain = chain.ok_or(DecodeError::MissingParameterSets)?;
            // A session still holding a picture from before goes first, so two never hold
            // the hardware at once.
            self.fallback.close();
            while let Some(&engine) = self.fallback.backend() {
                let format = match replacement.take() {
                    Some(format) => format,
                    None => Format::new(&chain)?,
                };
                match Session::open(unit.codec, format, engine, self.metal.is_some()) {
                    Ok(session) => {
                        self.fallback.install(session, unit.tag);
                        break;
                    }
                    Err(err) => {
                        tracing::warn!(%err, ?engine, "VideoToolbox did not open a session");
                        // Only a codec or format VideoToolbox does not decode proves the
                        // engine cannot take the stream.
                        let next = if matches!(err, DecodeError::NoDecoder { .. }) {
                            self.fallback.incompatible()
                        } else {
                            self.fallback.unopened()
                        };
                        if !next {
                            return Err(err);
                        }
                    }
                }
            }
        }
        // Once no engine takes the stream, its pictures are skipped.
        let Some(Active {
            backend: &mut engine,
            decoder: session,
        }) = self.fallback.active_mut()
        else {
            return Ok(());
        };
        let color_space = session.format.color_space;
        let decoded = session.decode(&sample);
        match decoded {
            Ok(Some(buffer)) => {
                self.pictures.fetch_add(1, Ordering::Relaxed);
                session.newest = Some(Picture {
                    buffer,
                    color_space,
                    tag: unit.tag,
                });
                Ok(())
            }
            // Without temporal processing, VideoToolbox returns each picture before the
            // decode call returns, so a unit without one failed.
            Ok(None) => {
                tracing::warn!(?engine, "VideoToolbox returned no picture");
                self.fallback.failed();
                Err(DecodeError::NoPicture)
            }
            Err(err) => {
                tracing::warn!(%err, ?engine, "VideoToolbox failed to decode");
                self.fallback.failed();
                Err(err)
            }
        }
    }

    pub(crate) fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let Some(picture) = self
            .fallback
            .hand_out()
            .and_then(|active| active.decoder.newest.take())
        else {
            return Ok(None);
        };
        let tag = Some(picture.tag);
        match picture_for_renderer(picture, self.metal.as_ref()) {
            Ok(picture) => {
                self.fallback.handed_out(tag);
                Ok(Some(DecodedFrame { picture, tag }))
            }
            Err(err) => {
                // A picture in a format the renderer does not take proves the engine cannot
                // take the stream; any other failure only counts against it.
                if matches!(err, DecodeError::PixelFormat { .. }) {
                    self.fallback.hand_out_incompatible();
                } else {
                    self.fallback.hand_out_failed();
                }
                Err(err)
            }
        }
    }
}

impl From<OutOfRange> for DecodeError {
    fn from(OutOfRange: OutOfRange) -> Self {
        Self::MalformedStream
    }
}

/// A decoded picture, the colours of the format description it was decoded with, and the
/// tag of the access unit it was decoded from, the one being decoded when the session,
/// which decodes synchronously, returned it.
struct Picture {
    buffer: CFRetained<CVPixelBuffer>,
    color_space: ColorSpace,
    tag: u64,
}

/// A format description and the chain of parameter sets it was built from.
struct Format {
    chain: Vec<Vec<u8>>,
    description: CFRetained<CMFormatDescription>,
    /// The colours the parameter sets describe.
    color_space: ColorSpace,
}

impl Format {
    fn new(chain: &Chain<'_>) -> Result<Self, DecodeError> {
        let description = format_description(chain)?;
        Ok(Self {
            chain: chain.sets().map(<[u8]>::to_vec).collect(),
            color_space: color_space(&description),
            description,
        })
    }

    /// Whether this format was built from exactly the sets of `chain`.
    fn matches(&self, chain: &Chain<'_>) -> bool {
        self.chain.iter().map(Vec::as_slice).eq(chain.sets())
    }

    /// The NV12 format of the stream's own range, so that VideoToolbox converts nothing.
    fn pixel_format(&self) -> u32 {
        nv12_format(self.color_space.full_range)
    }
}

/// A decompression session and the format description it currently decodes.
struct Session {
    format: Format,
    decompression: CFRetained<VTDecompressionSession>,
    /// Names how the session decodes, as it says once opened, or `None` when it does not.
    backend: Option<&'static str>,
    /// The newest picture the session decoded that has not been taken, which goes when the
    /// session does.
    newest: Option<Picture>,
}

impl Session {
    /// Opens a session that decodes in hardware where it can, or only in software for
    /// [`Engine::Software`]; either way it hands out IOSurface-backed NV12 buffers, marked
    /// Metal-compatible when `metal_compatible` is set.
    fn open(
        codec: Codec,
        format: Format,
        engine: Engine,
        metal_compatible: bool,
    ) -> Result<Self, DecodeError> {
        // SAFETY: the keys are VideoToolbox's and CoreVideo's constant strings.
        let (hardware_key, formats_key, io_surface_key, metal_key) = unsafe {
            (
                kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferIOSurfacePropertiesKey,
                kCVPixelBufferMetalCompatibilityKey,
            )
        };
        let hardware: &CFType = CFBoolean::new(engine == Engine::Hardware);
        let specification =
            CFDictionary::<CFString, CFType>::from_slices(&[hardware_key], &[hardware]);
        let pixel_format = CFNumber::new_i32(format.pixel_format().cast_signed());
        // An empty IOSurface dictionary asks for IOSurface-backed buffers with default options.
        let io_surface = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let metal_flag: &CFType = CFBoolean::new(true);
        let attributes = if metal_compatible {
            CFDictionary::<CFString, CFType>::from_slices(
                &[formats_key, io_surface_key, metal_key],
                &[pixel_format.as_ref(), io_surface.as_ref(), metal_flag],
            )
        } else {
            CFDictionary::<CFString, CFType>::from_slices(
                &[formats_key, io_surface_key],
                &[pixel_format.as_ref(), io_surface.as_ref()],
            )
        };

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
                &format.description,
                Some(specification.as_opaque()),
                Some(attributes.as_opaque()),
                &raw const record,
                NonNull::from(&mut session),
            )
        };
        if status == kVTCouldNotFindVideoDecoderErr
            || status == kVTVideoDecoderUnsupportedDataFormatErr
        {
            return Err(DecodeError::NoDecoder { codec });
        }
        check("VTDecompressionSessionCreate", status)?;
        // SAFETY: a Create function returns its object with a reference the caller owns.
        let decompression = unsafe { created("VTDecompressionSessionCreate", session)? };
        let backend = backend_of(&decompression);
        tracing::info!(?codec, ?engine, ?backend, metal_compatible, "decoder open");
        Ok(Self {
            format,
            decompression,
            backend,
            newest: None,
        })
    }

    /// Whether this session can decode with `format` instead of its own: VideoToolbox
    /// accepts the new description, and the pixel format stays.
    fn accepts(&self, format: &Format) -> bool {
        format.pixel_format() == self.format.pixel_format()
            // SAFETY: the session and the description are valid.
            && unsafe {
                self.decompression
                    .can_accept_format_description(&format.description)
            }
    }

    /// Decodes the NAL units of one picture and returns the picture, if the decoder
    /// completed one.
    fn decode(&self, units: &[&[u8]]) -> Result<Option<CFRetained<CVPixelBuffer>>, DecodeError> {
        let sample_buffer = self.sample_buffer(units)?;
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
        Ok(output.picture)
    }

    /// Writes `units`, each behind its big-endian length, into a sample buffer of one
    /// frame with the current format description.
    fn sample_buffer(&self, units: &[&[u8]]) -> Result<CFRetained<CMSampleBuffer>, DecodeError> {
        let length: usize = units.iter().map(|unit| size_of::<u32>() + unit.len()).sum();
        let mut block = ptr::null_mut();
        // SAFETY: with no memory block and the default allocator, CoreMedia allocates
        // `length` bytes, at once because of the flag; `block` receives a new reference.
        check("CMBlockBufferCreateWithMemoryBlock", unsafe {
            CMBlockBuffer::create_with_memory_block(
                None,
                ptr::null_mut(),
                length,
                None,
                ptr::null(),
                0,
                length,
                kCMBlockBufferAssureMemoryNowFlag,
                NonNull::from(&mut block),
            )
        })?;
        // SAFETY: a Create function returns its object with a reference the caller owns.
        let block = unsafe { created("CMBlockBufferCreateWithMemoryBlock", block)? };
        let mut offset = 0;
        for unit in units {
            let prefix = u32::try_from(unit.len())
                .map_err(|_| DecodeError::UnitTooLarge { length: unit.len() })?
                .to_be_bytes();
            for piece in [&prefix[..], unit] {
                // SAFETY: `piece` is readable for its length, and the block holds `length`
                // bytes, the sum of every prefix and unit, so the piece fits at `offset`.
                check("CMBlockBufferReplaceDataBytes", unsafe {
                    CMBlockBuffer::replace_data_bytes(
                        NonNull::from(piece).cast(),
                        &block,
                        offset,
                        piece.len(),
                    )
                })?;
                offset += piece.len();
            }
        }

        let sizes = [length];
        let mut sample_buffer = ptr::null_mut();
        // SAFETY: one sample without timing, whose size the one-entry array gives; the
        // sample buffer retains the block and the format description, and `sample_buffer`
        // receives a new reference.
        check("CMSampleBufferCreateReady", unsafe {
            CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(&self.format.description),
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

/// Creates the format description of `chain`, with its sets in the order `CoreMedia` takes.
fn format_description(chain: &Chain<'_>) -> Result<CFRetained<CMFormatDescription>, DecodeError> {
    let mut format = ptr::null();
    let status = match *chain {
        Chain::H264 { sequence, picture } => {
            let sets = [sequence, picture];
            let pointers = sets.map(|set| NonNull::from(set).cast::<u8>());
            let sizes = sets.map(<[u8]>::len);
            // SAFETY: both arrays hold one entry per set, each pointer is readable for its
            // size, and `format` receives a new reference.
            unsafe {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    sets.len(),
                    NonNull::from(&pointers).cast(),
                    NonNull::from(&sizes).cast(),
                    NAL_LENGTH_SIZE,
                    NonNull::from(&mut format),
                )
            }
        }
        Chain::H265 {
            video,
            sequence,
            picture,
        } => {
            let sets = [video, sequence, picture];
            let pointers = sets.map(|set| NonNull::from(set).cast::<u8>());
            let sizes = sets.map(<[u8]>::len);
            // SAFETY: as above.
            unsafe {
                CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    None,
                    sets.len(),
                    NonNull::from(&pointers).cast(),
                    NonNull::from(&sizes).cast(),
                    NAL_LENGTH_SIZE,
                    None,
                    NonNull::from(&mut format),
                )
            }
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
///
/// `luma` and `chroma` point into `buffer`, so only a borrow of the picture, which holds
/// the lock, turns them into planes.
pub(crate) struct HostPicture {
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
// picture only reads the locked planes and unlocks them once, from whichever thread drops it.
unsafe impl Send for HostPicture {}

/// Geometry and format checks shared between the Metal import path and the CPU upload path.
#[derive(Clone, Copy)]
struct ValidatedBuffer {
    rect: CGRect,
    visible: Visible,
    /// Whether the visible rectangle covers both planes from `(0, 0)` with no left or top
    /// extended-pixel padding, so Metal can sample the IOSurface planes directly.
    uncropped: bool,
}

impl ValidatedBuffer {
    fn check(buffer: &CVPixelBuffer, color_space: ColorSpace) -> Result<Self, DecodeError> {
        let format = CVPixelBufferGetPixelFormatType(buffer);
        if format != nv12_format(color_space.full_range) {
            return Err(DecodeError::PixelFormat { format });
        }
        let rect = CVImageBufferGetCleanRect(buffer);
        let layout_error = DecodeError::PlaneLayout { rect };
        let Some(visible) = Visible::of(rect, CVPixelBufferGetHeight(buffer)) else {
            return Err(layout_error);
        };
        if CVPixelBufferGetPlaneCount(buffer) != 2 {
            return Err(layout_error);
        }
        let size = visible.size();
        let chroma = size.chroma();
        let mut extra_left = 0;
        let mut extra_top = 0;
        // SAFETY: `buffer` is a valid planar pixel buffer, the non-null out-pointers are valid
        // stack locals, and CoreVideo accepts null for unused right and bottom outputs.
        unsafe {
            CVPixelBufferGetExtendedPixels(
                buffer,
                &raw mut extra_left,
                ptr::null_mut(),
                &raw mut extra_top,
                ptr::null_mut(),
            );
        }
        let uncropped = visible.left == 0
            && visible.top == 0
            && extra_left == 0
            && extra_top == 0
            && size.width as usize == CVPixelBufferGetWidth(buffer)
            && size.height as usize == CVPixelBufferGetHeight(buffer)
            && size.width as usize == CVPixelBufferGetWidthOfPlane(buffer, 0)
            && size.height as usize == CVPixelBufferGetHeightOfPlane(buffer, 0)
            && chroma.width as usize == CVPixelBufferGetWidthOfPlane(buffer, 1)
            && chroma.height as usize == CVPixelBufferGetHeightOfPlane(buffer, 1);
        Ok(Self {
            rect,
            visible,
            uncropped,
        })
    }
}

/// Prepares `picture` for the renderer: imported into Metal when `metal` is present and the
/// buffer is uncropped, or locked for CPU upload otherwise, including when Metal import fails.
fn picture_for_renderer(
    picture: Picture,
    metal: Option<&Arc<SharedMetal>>,
) -> Result<crate::frame::Picture, DecodeError> {
    let validated = ValidatedBuffer::check(&picture.buffer, picture.color_space)?;
    if let Some(shared) = metal
        && validated.uncropped
    {
        match metal::import(
            shared,
            &picture.buffer,
            validated.visible.size(),
            picture.color_space,
        ) {
            Ok(gpu) => return Ok(crate::frame::Picture::Gpu(gpu)),
            Err(err) => {
                tracing::warn!(%err, "importing decoded picture into Metal failed; using CPU upload");
            }
        }
    }
    Ok(crate::frame::Picture::Host(HostPicture::from_validated(
        picture, validated,
    )?))
}

impl HostPicture {
    fn from_validated(picture: Picture, validated: ValidatedBuffer) -> Result<Self, DecodeError> {
        let Picture {
            buffer,
            color_space,
            ..
        } = picture;
        let layout_error = DecodeError::PlaneLayout {
            rect: validated.rect,
        };
        let buffer = LockedBuffer::lock(buffer)?;
        let Visible {
            left,
            top,
            width,
            height,
        } = validated.visible;
        // The chroma plane holds one two-byte sample per two-by-two block of pixels.
        let (Some(luma), Some(chroma)) = (
            PlaneLayout::of(
                &buffer,
                0,
                PlaneRegion {
                    left,
                    top,
                    width,
                    height,
                    bytes_per_sample: 1,
                },
            ),
            PlaneLayout::of(
                &buffer,
                1,
                PlaneRegion {
                    left: left / 2,
                    top: top / 2,
                    width: width.div_ceil(2),
                    height: height.div_ceil(2),
                    bytes_per_sample: 2,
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

    pub(crate) fn planes(&self) -> HostPlanes<'_> {
        let plane = |layout: &PlaneLayout| {
            let PlaneLayout {
                start,
                stride,
                row_bytes,
                rows,
            } = *layout;
            // SAFETY: `PlaneLayout::of` checked that each of the `rows` rows of `row_bytes`
            // bytes from `start`, `stride` bytes apart, holds samples within the plane,
            // which the decoder wrote, and `self.buffer` keeps the buffer locked for reading
            // for as long as the borrow of `self` lasts.
            unsafe { Plane::strided(start, stride, row_bytes, rows) }
        };
        HostPlanes::Nv12([plane(&self.luma), plane(&self.chroma)])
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
    fn size(self) -> FrameSize {
        FrameSize {
            width: self.width,
            height: self.height,
        }
    }

    /// Converts the clean rectangle `rect` of a buffer `buffer_height` rows tall, or returns
    /// `None` when it is empty, outside the buffer, or at an odd origin that 4:2:0 chroma
    /// cannot start at.
    fn of(rect: CGRect, buffer_height: usize) -> Option<Self> {
        // Each edge rounds on its own, so a rectangle within the buffer stays within it.
        let left = whole_pixels(rect.origin.x)?;
        let right = whole_pixels(rect.origin.x + rect.size.width)?;
        let bottom = whole_pixels(rect.origin.y)?;
        let upper = whole_pixels(rect.origin.y + rect.size.height)?;
        let width = right.checked_sub(left)?;
        let height = upper.checked_sub(bottom)?;
        // CoreVideo puts the origin at the lower-left corner, so the top edge lies `height`
        // rows above the bottom edge.
        let buffer_height = u32::try_from(buffer_height).ok()?;
        let top = buffer_height.checked_sub(upper)?;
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

/// The samples of one plane that hold the visible rectangle.
#[derive(Clone, Copy)]
struct PlaneRegion {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    bytes_per_sample: u32,
}

/// The samples of a plane, and how many bytes apart its rows are.
#[derive(Clone, Copy)]
struct PlaneSize {
    width: usize,
    height: usize,
    stride: usize,
}

/// Where a region's samples are in its plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RegionBytes {
    /// The bytes from the plane's start to the region's first sample.
    offset: usize,
    /// The bytes of each of the region's rows.
    row_bytes: u32,
}

impl PlaneRegion {
    /// Returns where the region's samples are in `plane`, or `None` when the region is
    /// empty or reaches past the plane's samples.
    ///
    /// The bounds count samples, as the bytes of a row past its last sample are padding the
    /// decoder may not write; the stride only addresses rows.
    fn within(self, plane: PlaneSize) -> Option<RegionBytes> {
        let Self {
            left,
            top,
            width,
            height,
            bytes_per_sample,
        } = self;
        let (left, top, bytes_per_sample) =
            (left as usize, top as usize, bytes_per_sample as usize);
        let fits = width > 0
            && height > 0
            && left.checked_add(width as usize)? <= plane.width
            && top.checked_add(height as usize)? <= plane.height
            && plane.width.checked_mul(bytes_per_sample)? <= plane.stride;
        if !fits {
            return None;
        }
        Some(RegionBytes {
            offset: top
                .checked_mul(plane.stride)?
                .checked_add(left.checked_mul(bytes_per_sample)?)?,
            row_bytes: width.checked_mul(self.bytes_per_sample)?,
        })
    }
}

/// Where the visible part of one plane of a locked buffer lies in memory.
///
/// It is neither `Copy` nor `Clone`, and only [`HostPicture::planes`] turns it into a plane,
/// so the pointer is never read once the lock it was taken under is gone.
struct PlaneLayout {
    /// The first visible byte.
    start: NonNull<u8>,
    stride: usize,
    /// How many bytes of each row are visible.
    row_bytes: u32,
    rows: u32,
}

impl PlaneLayout {
    /// Returns where `region` of plane `index` of `buffer` lies, or `None` when the plane
    /// does not hold it.
    fn of(buffer: &LockedBuffer, index: usize, region: PlaneRegion) -> Option<Self> {
        let buffer = &buffer.0;
        let base = NonNull::new(CVPixelBufferGetBaseAddressOfPlane(buffer, index).cast::<u8>())?;
        let plane = PlaneSize {
            width: CVPixelBufferGetWidthOfPlane(buffer, index),
            height: CVPixelBufferGetHeightOfPlane(buffer, index),
            stride: CVPixelBufferGetBytesPerRowOfPlane(buffer, index),
        };
        let RegionBytes { offset, row_bytes } = region.within(plane)?;
        Some(Self {
            // SAFETY: the plane holds `plane.height` rows of `plane.stride` bytes from
            // `base`, and `within` checked that the offset lies within its samples.
            start: unsafe { base.add(offset) },
            stride: plane.stride,
            row_bytes,
            rows: region.height,
        })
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
/// one that does not claim the full range as limited range, and one that does not place
/// its chroma as sited left, as H.264 and H.265 do by default.
fn color_space(format: &CMFormatDescription) -> ColorSpace {
    // SAFETY: the keys and the value are CoreMedia's constant strings, and the extensions
    // come from a valid format description.
    let (bt601, matrix, full_range, location) = unsafe {
        (
            kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4,
            format.extension(kCMFormatDescriptionExtension_YCbCrMatrix),
            format.extension(kCMFormatDescriptionExtension_FullRangeVideo),
            format.extension(kCMFormatDescriptionExtension_ChromaLocationTopField),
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
    ColorSpace {
        matrix,
        full_range,
        chroma_siting: location
            .map_or_else(ChromaSiting::default, |location| chroma_siting(&location)),
    }
}

/// Returns where the chroma sits for `CoreMedia`'s chroma `location`; any other location
/// sits it left, as H.264 and H.265 do by default.
fn chroma_siting(location: &CFType) -> ChromaSiting {
    // SAFETY: the values are CoreMedia's constant strings.
    let locations = unsafe {
        [
            (
                kCMFormatDescriptionChromaLocation_Center,
                Siting::Midway,
                Siting::Midway,
            ),
            (
                kCMFormatDescriptionChromaLocation_TopLeft,
                Siting::First,
                Siting::First,
            ),
            (
                kCMFormatDescriptionChromaLocation_Top,
                Siting::Midway,
                Siting::First,
            ),
            (
                kCMFormatDescriptionChromaLocation_BottomLeft,
                Siting::First,
                Siting::Second,
            ),
            (
                kCMFormatDescriptionChromaLocation_Bottom,
                Siting::Midway,
                Siting::Second,
            ),
        ]
    };
    locations
        .into_iter()
        .find(|&(value, _, _)| *location == *AsRef::<CFType>::as_ref(value))
        .map_or_else(ChromaSiting::default, |(_, horizontal, vertical)| {
            ChromaSiting {
                horizontal,
                vertical,
            }
        })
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

/// Names how `decompression` decodes for the HUD: in hardware, or in VideoToolbox's software
/// decoder; `None` when the session does not say.
fn backend_of(decompression: &VTDecompressionSession) -> Option<&'static str> {
    let mut value: *mut CFType = ptr::null_mut();
    // SAFETY: the session and the key are valid, and `value` receives a new reference to a
    // CF object on success.
    let status = unsafe {
        VTSessionCopyProperty(
            decompression,
            kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
            None,
            (&raw mut value).cast(),
        )
    };
    if status != NO_ERROR {
        return None;
    }
    // SAFETY: a Copy function returns its object with a reference the caller owns.
    let value = unsafe { created("VTSessionCopyProperty", value) }.ok()?;
    let hardware = value.downcast_ref::<CFBoolean>()?.as_bool();
    Some(if hardware {
        "videotoolbox"
    } else {
        "videotoolbox (software)"
    })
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

#[cfg(test)]
mod tests {
    use objc2_core_foundation::{CGPoint, CGSize};
    use objc2_core_media::{
        kCMFormatDescriptionChromaLocation_DV420, kCMFormatDescriptionChromaLocation_Left,
    };
    use objc2_core_video::{
        CVAttachmentMode, CVPixelBufferCreate, kCVImageBufferCleanApertureHeightKey,
        kCVImageBufferCleanApertureHorizontalOffsetKey, kCVImageBufferCleanApertureKey,
        kCVImageBufferCleanApertureVerticalOffsetKey, kCVImageBufferCleanApertureWidthKey,
    };

    use super::*;
    use googletest::prelude::*;

    /// A 64x64 H.264 IDR keyframe in BT.709 limited range (`tv`), split into four coloured
    /// quadrants: red top-left, green top-right, blue bottom-left and yellow bottom-right.
    const H264_QUADRANTS_BT709_LIMITED: [u8; 113] = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x0a, 0xda, 0x10, 0x9a, 0x6a, 0x04, 0x04, 0x02,
        0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x03, 0x01, 0x07, 0x89, 0x13, 0x50, 0x00,
        0x00, 0x00, 0x01, 0x68, 0xce, 0x03, 0xb2, 0xc8, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x3a,
        0x11, 0x8a, 0x00, 0x02, 0x9b, 0xf1, 0xc0, 0x00, 0x43, 0x96, 0x38, 0x00, 0x0a, 0x38, 0x49,
        0xc4, 0x62, 0x80, 0x00, 0xc2, 0x64, 0x70, 0x00, 0x12, 0xab, 0x8e, 0x00, 0x03, 0x16, 0xf2,
        0x75, 0xd7, 0x4f, 0x5c, 0xd8, 0xa0, 0x00, 0x23, 0x9b, 0x1c, 0x00, 0x05, 0x6d, 0xa3, 0x80,
        0x00, 0xa6, 0xdd, 0xac, 0xce, 0x28, 0x00, 0x09, 0x78, 0x47, 0x00, 0x01, 0x0e, 0x58, 0xe0,
        0x00, 0x28, 0xf9, 0x6b, 0x5d, 0x74, 0xf5, 0xe0,
    ];

    /// A 64x64 H.265 IDR keyframe in BT.601 full range (`pc`), with the same four coloured
    /// quadrants: red top-left, green top-right, blue bottom-left and yellow bottom-right.
    const H265_QUADRANTS_BT601_FULL: [u8; 144] = [
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x92, 0x80, 0x90, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x20, 0x81, 0x05, 0x96, 0x4a, 0x92, 0x4c, 0xae, 0x6e,
        0x0c, 0x0c, 0x0c, 0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x40,
        0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01,
        0xaf, 0x04, 0x78, 0x3c, 0x87, 0x71, 0xfe, 0x89, 0xfb, 0xff, 0xfe, 0x1d, 0x7f, 0x65, 0xfb,
        0x73, 0xe7, 0x7c, 0x1b, 0xf9, 0x2c, 0xff, 0xff, 0xe6, 0x5a, 0xff, 0xff, 0x71, 0xc0, 0xa6,
        0x16, 0xfe, 0xa3, 0xfe, 0x8d, 0xf7, 0x41, 0x35, 0xff, 0xe1, 0xb7, 0x8a, 0x5e, 0xff, 0x80,
        0xf5, 0x7f, 0xf7, 0x60, 0xa1, 0xff, 0x0f, 0x3f, 0xe0,
    ];

    /// The same 64x64 H.264 keyframe with 4 columns cropped at the left and 4 rows at the
    /// top, leaving a 60x60 visible picture.
    const H264_CROPPED_QUADRANTS: [u8; 114] = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x0a, 0xda, 0x10, 0x9d, 0xde, 0x6a, 0x04, 0x04,
        0x02, 0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x03, 0x01, 0x07, 0x89, 0x13, 0x50,
        0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x03, 0xb2, 0xc8, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84,
        0x3a, 0x11, 0x8a, 0x00, 0x02, 0x9b, 0xf1, 0xc0, 0x00, 0x43, 0x96, 0x38, 0x00, 0x0a, 0x38,
        0x49, 0xc4, 0x62, 0x80, 0x00, 0xc2, 0x64, 0x70, 0x00, 0x12, 0xab, 0x8e, 0x00, 0x03, 0x16,
        0xf2, 0x75, 0xd7, 0x4f, 0x5c, 0xd8, 0xa0, 0x00, 0x23, 0x9b, 0x1c, 0x00, 0x05, 0x6d, 0xa3,
        0x80, 0x00, 0xa6, 0xdd, 0xac, 0xce, 0x28, 0x00, 0x09, 0x78, 0x47, 0x00, 0x01, 0x0e, 0x58,
        0xe0, 0x00, 0x28, 0xf9, 0x6b, 0x5d, 0x74, 0xf5, 0xe0,
    ];

    /// A Metal adapter and graphics device opened through [`request_device`] for GPU tests.
    struct MetalTest {
        adapter: wgpu::Adapter,
        graphics: crate::decode::GraphicsDevice,
        gpu: jetkvm_desktop_offscreen::Gpu,
    }

    /// Formats a failure message for Mac runners that expose no usable Metal GPU.
    fn no_metal_gpu(detail: impl std::fmt::Display) -> std::io::Error {
        std::io::Error::other(format!("no usable Metal GPU on this runner: {detail}"))
    }

    /// Returns the CoreFoundation retain count of `buffer`.
    fn retain_count(buffer: &CVPixelBuffer) -> usize {
        AsRef::<CFType>::as_ref(buffer).retain_count()
    }

    /// Opens a Metal device on this Mac runner, failing with a clear message when the runner
    /// exposes no usable Metal GPU.
    fn open_metal() -> googletest::Result<MetalTest> {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let instance = wgpu::Instance::default();
        let adapter = runtime
            .block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|err| no_metal_gpu(format!("request_adapter failed ({err})")))?;
        let info = adapter.get_info();
        if info.backend != wgpu::Backend::Metal {
            return Err(no_metal_gpu(format!(
                "adapter {:?} uses {:?} instead of Metal",
                info.name, info.backend
            ))
            .into());
        }
        let graphics = runtime
            .block_on(request_device(&adapter, Acceleration::Hardware))
            .map_err(|err| {
                no_metal_gpu(format!("request_device failed on {:?} ({err})", info.name))
            })?;
        if graphics.video.shared().is_none() {
            return Err(no_metal_gpu(format!(
                "CVMetalTextureCache did not open on {:?}",
                info.name
            ))
            .into());
        }
        let gpu = jetkvm_desktop_offscreen::Gpu {
            info,
            device: graphics.device.clone(),
            queue: graphics.queue.clone(),
        };
        Ok(MetalTest {
            adapter,
            graphics,
            gpu,
        })
    }

    /// Decodes a single keyframe access unit on a fresh decoder bound to `video`.
    fn decode_one(
        video: &VideoContext,
        codec: Codec,
        data: &[u8],
    ) -> googletest::Result<DecodedFrame> {
        let mut decoder = Decoder::with_context(video, Arc::default());
        decoder.decode(AccessUnit {
            codec,
            data,
            after_loss: false,
            tag: 1,
        })?;
        decoder.take_picture()?.or_fail()
    }

    /// Uploads `frame` into `renderer`, draws it over a `target_size` RGBA target with
    /// `scaling`, and reads the rendered pixels back.
    fn render_frame(
        gpu: &jetkvm_desktop_offscreen::Gpu,
        renderer: &mut crate::render::VideoRenderer,
        frame: DecodedFrame,
        target_size: [u32; 2],
        scaling: crate::render::Scaling,
    ) -> googletest::Result<Vec<[u8; 4]>> {
        let uploaded = renderer.upload(&gpu.device, &gpu.queue, frame)?;
        assert_that!(uploaded, eq(true));
        let [width, height] = target_size;
        let target = jetkvm_desktop_offscreen::Target::new(
            gpu,
            width,
            height,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        #[expect(clippy::cast_precision_loss, reason = "small test targets")]
        let viewport = crate::render::Viewport {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
        };
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        renderer.draw(&mut target.pass(&mut encoder, None), viewport, scaling);
        Ok(target.pixels(gpu, encoder)?)
    }

    /// Creates an NV12 `CVPixelBuffer` filled with `luma(x, y)` and `chroma(cx, cy)`, backed
    /// by a Metal-compatible IOSurface when `metal_compatible` is set, or plain host memory
    /// otherwise.
    fn make_nv12_buffer(
        width: usize,
        height: usize,
        full_range: bool,
        metal_compatible: bool,
        luma: impl Fn(usize, usize) -> u8,
        chroma: impl Fn(usize, usize) -> [u8; 2],
    ) -> googletest::Result<CFRetained<CVPixelBuffer>> {
        let attributes = if metal_compatible {
            // SAFETY: the keys are CoreVideo's constant strings.
            let (io_surface_key, metal_key) = unsafe {
                (
                    kCVPixelBufferIOSurfacePropertiesKey,
                    kCVPixelBufferMetalCompatibilityKey,
                )
            };
            let io_surface = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
            let metal_flag: &CFType = CFBoolean::new(true);
            Some(CFDictionary::<CFString, CFType>::from_slices(
                &[io_surface_key, metal_key],
                &[io_surface.as_ref(), metal_flag],
            ))
        } else {
            None
        };
        let mut raw = ptr::null_mut();
        // SAFETY: `attributes` holds valid CoreVideo pixel buffer attributes (or is absent),
        // and `raw` receives a new owned reference on success.
        let status = unsafe {
            CVPixelBufferCreate(
                None,
                width,
                height,
                nv12_format(full_range),
                attributes.as_deref().map(CFDictionary::as_opaque),
                NonNull::from(&mut raw),
            )
        };
        check("CVPixelBufferCreate", status)?;
        // SAFETY: `CVPixelBufferCreate` follows the Create rule and returns an owned object.
        let buffer = unsafe { created("CVPixelBufferCreate", raw)? };

        // Lock read-write so CoreVideo flushes the CPU writes to the IOSurface on unlock.
        // SAFETY: `buffer` is valid and exclusively owned here; unlock uses matching flags.
        check("CVPixelBufferLockBaseAddress", unsafe {
            CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::empty())
        })?;
        let y_base = CVPixelBufferGetBaseAddressOfPlane(&buffer, 0).cast::<u8>();
        let y_stride = CVPixelBufferGetBytesPerRowOfPlane(&buffer, 0);
        for row in 0..height {
            for column in 0..width {
                // SAFETY: `row < height` and `column < width <= y_stride` within plane 0.
                unsafe {
                    y_base.add(row * y_stride + column).write(luma(column, row));
                }
            }
        }
        let uv_base = CVPixelBufferGetBaseAddressOfPlane(&buffer, 1).cast::<u8>();
        let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(&buffer, 1);
        let chroma_width = width.div_ceil(2);
        let chroma_height = height.div_ceil(2);
        for row in 0..chroma_height {
            for column in 0..chroma_width {
                let [cb, cr] = chroma(column, row);
                // SAFETY: `row < chroma_height` and `column * 2 + 1 < uv_stride` within
                // plane 1.
                unsafe {
                    let dst = uv_base.add(row * uv_stride + column * 2);
                    dst.write(cb);
                    dst.add(1).write(cr);
                }
            }
        }
        // SAFETY: balances the read-write lock above with matching empty flags.
        check("CVPixelBufferUnlockBaseAddress", unsafe {
            CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags::empty())
        })?;
        Ok(buffer)
    }

    /// Attaches a centred clean aperture of `width` by `height` pixels to `buffer`.
    fn attach_clean_aperture(buffer: &CVPixelBuffer, width: i32, height: i32) {
        // SAFETY: the keys are CoreVideo's constant clean-aperture strings.
        let (aperture_key, width_key, height_key, h_offset_key, v_offset_key) = unsafe {
            (
                kCVImageBufferCleanApertureKey,
                kCVImageBufferCleanApertureWidthKey,
                kCVImageBufferCleanApertureHeightKey,
                kCVImageBufferCleanApertureHorizontalOffsetKey,
                kCVImageBufferCleanApertureVerticalOffsetKey,
            )
        };
        let width = CFNumber::new_i32(width);
        let height = CFNumber::new_i32(height);
        let zero = CFNumber::new_i32(0);
        let aperture = CFDictionary::<CFString, CFType>::from_slices(
            &[width_key, height_key, h_offset_key, v_offset_key],
            &[
                width.as_ref(),
                height.as_ref(),
                zero.as_ref(),
                zero.as_ref(),
            ],
        );
        // SAFETY: `kCVImageBufferCleanApertureKey` takes a dictionary with these four numeric
        // keys.
        unsafe {
            buffer.set_attachment(
                aperture_key,
                aperture.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            );
        }
    }

    /// Checks that a 64x64 rendered frame shows red top-left, green top-right, blue
    /// bottom-left and yellow bottom-right, proving orientation and chroma ordering.
    fn assert_quadrant_colors(label: &str, pixels: &[[u8; 4]]) -> googletest::Result<()> {
        let checks = [
            ("top-left red", 16, 16, [true, false, false]),
            ("top-right green", 48, 16, [false, true, false]),
            ("bottom-left blue", 16, 48, [false, false, true]),
            ("bottom-right yellow", 48, 48, [true, true, false]),
        ];
        for (name, x, y, expected) in checks {
            let pixel = pixels.get(y * 64 + x).copied().or_fail()?;
            let [r, g, b, _] = pixel;
            let matched = [r, g, b]
                .into_iter()
                .zip(expected)
                .all(|(channel, bright)| if bright { channel > 200 } else { channel < 40 });
            assert_that!(matched, eq(true), "{label}: {name} expected, got {pixel:?}");
        }
        Ok(())
    }

    /// Decoded H.264 (BT.709 limited) and H.265 (BT.601 full) keyframes stay on the Metal GPU
    /// and render pixel-for-pixel identically to the CPU upload path, preserving colours,
    /// range, bit depth and orientation.
    #[test]
    fn decoded_pictures_stay_on_the_gpu_and_match_the_cpu_path() -> googletest::Result<()> {
        let metal = open_metal()?;
        let cases = [
            (
                "H.264 BT.709 limited",
                Codec::H264,
                &H264_QUADRANTS_BT709_LIMITED[..],
                ColorMatrix::Bt709,
                false,
            ),
            (
                "H.265 BT.601 full",
                Codec::H265,
                &H265_QUADRANTS_BT601_FULL[..],
                ColorMatrix::Bt601,
                true,
            ),
        ];

        for (label, codec, data, expected_matrix, expected_full_range) in cases {
            let mut gpu_renderer = crate::render::VideoRenderer::new(
                &metal.gpu.device,
                wgpu::TextureFormat::Rgba8Unorm,
            );
            let mut cpu_renderer = crate::render::VideoRenderer::new(
                &metal.gpu.device,
                wgpu::TextureFormat::Rgba8Unorm,
            );

            let gpu_frame = decode_one(&metal.graphics.video, codec, data)?;
            let cpu_frame = decode_one(&VideoContext::default(), codec, data)?;

            // The shared Metal context keeps the decoded picture on the GPU while the default
            // context takes the CPU upload path, with matching metadata.
            assert_that!(
                matches!(gpu_frame.picture, crate::frame::Picture::Gpu(_)),
                eq(true),
                "{label}: expected Picture::Gpu"
            );
            assert_that!(
                matches!(cpu_frame.picture, crate::frame::Picture::Host(_)),
                eq(true),
                "{label}: expected Picture::Host"
            );
            assert_that!(
                gpu_frame.size(),
                eq(FrameSize {
                    width: 64,
                    height: 64
                })
            );
            assert_that!(gpu_frame.size(), eq(cpu_frame.size()));
            assert_that!(gpu_frame.color_space(), eq(cpu_frame.color_space()));
            assert_that!(gpu_frame.color_space().matrix, eq(expected_matrix));
            assert_that!(gpu_frame.color_space().full_range, eq(expected_full_range));
            assert_that!(gpu_frame.layout(), eq(crate::frame::Layout::Nv12));

            let gpu_pixels = render_frame(
                &metal.gpu,
                &mut gpu_renderer,
                gpu_frame,
                [64, 64],
                crate::render::Scaling::Bilinear,
            )?;
            let cpu_pixels = render_frame(
                &metal.gpu,
                &mut cpu_renderer,
                cpu_frame,
                [64, 64],
                crate::render::Scaling::Bilinear,
            )?;

            // Metal pictures use wgpu's lifetime tracking rather than a reusable decoder pool,
            // so replacing them never stalls on a prior draw.
            assert_that!(gpu_renderer.draws_decoder_images(), eq(false));

            // Both paths sample the exact same NV12 planes and conversion uniform.
            assert_that!(gpu_pixels, eq(&cpu_pixels), "{label}: 1:1 pixels differ");
            assert_quadrant_colors(label, &gpu_pixels)?;

            // Verify downscaling with the multi-tap Area filter matches pixel-for-pixel too.
            let gpu_scaled_frame = decode_one(&metal.graphics.video, codec, data)?;
            let cpu_scaled_frame = decode_one(&VideoContext::default(), codec, data)?;
            let gpu_scaled = render_frame(
                &metal.gpu,
                &mut gpu_renderer,
                gpu_scaled_frame,
                [32, 32],
                crate::render::Scaling::Area,
            )?;
            let cpu_scaled = render_frame(
                &metal.gpu,
                &mut cpu_renderer,
                cpu_scaled_frame,
                [32, 32],
                crate::render::Scaling::Area,
            )?;
            assert_that!(
                gpu_scaled,
                eq(&cpu_scaled),
                "{label}: downscaled Area pixels differ"
            );
        }
        Ok(())
    }

    /// Imported `CVMetalTexture`s and their `CVPixelBuffer` stay alive across renderer drop
    /// until the GPU finishes drawing them, and are freed and flushed from CoreVideo's cache
    /// immediately afterwards, as well as when an undrawn frame is dropped.
    #[test]
    fn gpu_picture_is_freed_when_dropped_or_after_gpu_finishes() -> googletest::Result<()> {
        let metal = open_metal()?;
        let shared = metal.graphics.video.shared().or_fail()?;
        let color_space = ColorSpace {
            matrix: ColorMatrix::Bt709,
            full_range: false,
            chroma_siting: ChromaSiting::default(),
        };

        // Undrawn frame dropped before upload frees its pixel buffer immediately.
        let buffer = make_nv12_buffer(32, 32, false, true, |_, _| 173, |_, _| [42, 26])?;
        let probe = buffer.clone();
        {
            let picture = picture_for_renderer(
                Picture {
                    buffer,
                    color_space,
                    tag: 0,
                },
                Some(shared),
            )?;
            assert_that!(matches!(picture, crate::frame::Picture::Gpu(_)), eq(true));
            assert_that!(shared.live_backings(), eq(1));
            assert_that!(retain_count(&probe), gt(1));
        }
        assert_that!(shared.live_backings(), eq(0));
        assert_that!(retain_count(&probe), eq(1));

        // Drawn frame stays alive after `VideoRenderer` drops while the command buffer runs,
        // then releases the `CVPixelBuffer` and evicts the cache entries once the GPU finishes.
        let buffer = make_nv12_buffer(32, 32, false, true, |_, _| 173, |_, _| [42, 26])?;
        let probe = buffer.clone();
        let picture = picture_for_renderer(
            Picture {
                buffer,
                color_space,
                tag: 1,
            },
            Some(shared),
        )?;
        assert_that!(matches!(picture, crate::frame::Picture::Gpu(_)), eq(true));
        let frame = DecodedFrame {
            picture,
            tag: Some(1),
        };
        let target = jetkvm_desktop_offscreen::Target::new(
            &metal.gpu,
            32,
            32,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        let mut encoder = metal
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut renderer = crate::render::VideoRenderer::new(
                &metal.gpu.device,
                wgpu::TextureFormat::Rgba8Unorm,
            );
            assert_that!(
                renderer.upload(&metal.gpu.device, &metal.gpu.queue, frame)?,
                eq(true)
            );
            assert_that!(shared.live_backings(), eq(1));
            assert_that!(retain_count(&probe), gt(1));
            let viewport = crate::render::Viewport {
                x: 0.0,
                y: 0.0,
                width: 32.0,
                height: 32.0,
            };
            renderer.draw(
                &mut target.pass(&mut encoder, None),
                viewport,
                crate::render::Scaling::Bilinear,
            );
            // `renderer` drops here, before the command buffer is submitted or finishes.
        }
        // The recorded command buffer still keeps the Metal textures and pixel buffer alive
        // even after the renderer has been dropped.
        assert_that!(shared.live_backings(), eq(1));
        assert_that!(retain_count(&probe), gt(1));
        // `Target::pixels` submits and waits for the GPU, running `wgpu`'s maintenance pass.
        let pixels = target.pixels(&metal.gpu, encoder)?;
        assert_that!(shared.live_backings(), eq(0));
        assert_that!(retain_count(&probe), eq(1));
        let [r, g, b, _] = pixels[16 * 32 + 16];
        assert_that!(
            (r < 40, g > 200, b < 40),
            eq((true, true, true)),
            "rendered pixel should be green, got {:?}",
            pixels[16 * 32 + 16]
        );
        Ok(())
    }

    /// Repeated VideoToolbox decodes replaced in one renderer release every GPU backing once
    /// the GPU finishes its draws.
    #[test]
    fn repeated_gpu_draws_leak_no_pixel_buffers() -> googletest::Result<()> {
        let metal = open_metal()?;
        let shared = metal.graphics.video.shared().or_fail()?;
        {
            let mut decoder = Decoder::with_context(&metal.graphics.video, Arc::default());
            let mut renderer = crate::render::VideoRenderer::new(
                &metal.gpu.device,
                wgpu::TextureFormat::Rgba8Unorm,
            );
            for tag in 0..20_u64 {
                decoder.decode(AccessUnit {
                    codec: Codec::H264,
                    data: &H264_QUADRANTS_BT709_LIMITED,
                    after_loss: false,
                    tag,
                })?;
                let frame = decoder.take_picture()?.or_fail()?;
                assert_that!(
                    matches!(frame.picture, crate::frame::Picture::Gpu(_)),
                    eq(true)
                );
                let _ = render_frame(
                    &metal.gpu,
                    &mut renderer,
                    frame,
                    [64, 64],
                    crate::render::Scaling::Bilinear,
                )?;
            }
        }
        metal.gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
        assert_that!(shared.live_backings(), eq(0));
        Ok(())
    }

    /// A non-Metal-compatible buffer falls back to the CPU upload path and renders normally,
    /// while binding a GPU picture onto a different `wgpu` device fails with
    /// [`DecodeError::WrongDevice`] without leaking.
    #[test]
    fn unimportable_and_wrong_device_pictures_are_handled_safely() -> googletest::Result<()> {
        let metal = open_metal()?;
        let shared = metal.graphics.video.shared().or_fail()?;
        let color_space = ColorSpace {
            matrix: ColorMatrix::Bt709,
            full_range: false,
            chroma_siting: ChromaSiting::default(),
        };
        let mut renderer =
            crate::render::VideoRenderer::new(&metal.gpu.device, wgpu::TextureFormat::Rgba8Unorm);

        // Import failure: a plain CPU-backed pixel buffer without an IOSurface cannot be
        // wrapped by `CVMetalTextureCache`, so it falls back to `HostPicture` and renders.
        let non_metal = make_nv12_buffer(32, 32, false, false, |_, _| 63, |_, _| [102, 240])?;
        let picture = picture_for_renderer(
            Picture {
                buffer: non_metal,
                color_space,
                tag: 1,
            },
            Some(shared),
        )?;
        assert_that!(
            matches!(picture, crate::frame::Picture::Host(_)),
            eq(true),
            "non-IOSurface buffer must fall back to CPU upload"
        );
        assert_that!(shared.live_backings(), eq(0));
        let pixels = render_frame(
            &metal.gpu,
            &mut renderer,
            DecodedFrame {
                picture,
                tag: Some(1),
            },
            [32, 32],
            crate::render::Scaling::Bilinear,
        )?;
        let [r, g, b, _] = pixels[16 * 32 + 16];
        assert_that!(
            (r > 200, g < 40, b < 40),
            eq((true, true, true)),
            "fallback frame should render red, got {:?}",
            pixels[16 * 32 + 16]
        );

        // Wrong wgpu device fails with `DecodeError::WrongDevice` and frees the frame's
        // backing without leaking.
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let (other_device, other_queue) =
            runtime.block_on(crate::decode::plain_device(&metal.adapter))?;
        let mut other_renderer =
            crate::render::VideoRenderer::new(&other_device, wgpu::TextureFormat::Rgba8Unorm);
        let gpu_frame = decode_one(
            &metal.graphics.video,
            Codec::H264,
            &H264_QUADRANTS_BT709_LIMITED,
        )?;
        assert_that!(
            other_renderer.upload(&other_device, &other_queue, gpu_frame),
            err(pat!(DecodeError::WrongDevice))
        );
        assert_that!(shared.live_backings(), eq(0));
        Ok(())
    }

    /// Clean-aperture-cropped buffers and cropped bitstreams take the CPU upload path where
    /// needed and render only the visible rectangle.
    #[test]
    fn cropped_pictures_fall_back_and_match_the_cpu_path() -> googletest::Result<()> {
        let metal = open_metal()?;
        let shared = metal.graphics.video.shared().or_fail()?;
        let color_space = ColorSpace {
            matrix: ColorMatrix::Bt709,
            full_range: false,
            chroma_siting: ChromaSiting::default(),
        };
        let mut renderer =
            crate::render::VideoRenderer::new(&metal.gpu.device, wgpu::TextureFormat::Rgba8Unorm);

        // Cropped Metal-compatible buffer: a centred 24x24 clean aperture inside a 32x32
        // buffer falls back to `HostPicture` and renders only the inner green region.
        let cropped = make_nv12_buffer(
            32,
            32,
            false,
            true,
            |x, y| {
                if (4..28).contains(&x) && (4..28).contains(&y) {
                    173
                } else {
                    16
                }
            },
            |cx, cy| {
                if (2..14).contains(&cx) && (2..14).contains(&cy) {
                    [42, 26]
                } else {
                    [128, 128]
                }
            },
        )?;
        attach_clean_aperture(&cropped, 24, 24);
        let picture = picture_for_renderer(
            Picture {
                buffer: cropped,
                color_space,
                tag: 2,
            },
            Some(shared),
        )?;
        assert_that!(
            matches!(picture, crate::frame::Picture::Host(_)),
            eq(true),
            "cropped buffer must fall back to CPU upload"
        );
        let frame = DecodedFrame {
            picture,
            tag: Some(2),
        };
        assert_that!(
            frame.size(),
            eq(FrameSize {
                width: 24,
                height: 24
            })
        );
        let pixels = render_frame(
            &metal.gpu,
            &mut renderer,
            frame,
            [24, 24],
            crate::render::Scaling::Bilinear,
        )?;
        for corner in [pixels[0], pixels[23], pixels[23 * 24], pixels[23 * 24 + 23]] {
            let [r, g, b, _] = corner;
            assert_that!(
                (r < 40, g > 200, b < 40),
                eq((true, true, true)),
                "cropped corner should be green without black border, got {corner:?}"
            );
        }

        // Cropped H.264 bitstream: rendered pixels match the CPU path at 60x60.
        let gpu_cropped = decode_one(&metal.graphics.video, Codec::H264, &H264_CROPPED_QUADRANTS)?;
        let cpu_cropped = decode_one(
            &VideoContext::default(),
            Codec::H264,
            &H264_CROPPED_QUADRANTS,
        )?;
        assert_that!(
            gpu_cropped.size(),
            eq(FrameSize {
                width: 60,
                height: 60
            })
        );
        let gpu_pixels = render_frame(
            &metal.gpu,
            &mut renderer,
            gpu_cropped,
            [60, 60],
            crate::render::Scaling::Bilinear,
        )?;
        let cpu_pixels = render_frame(
            &metal.gpu,
            &mut renderer,
            cpu_cropped,
            [60, 60],
            crate::render::Scaling::Bilinear,
        )?;
        assert_that!(gpu_pixels, eq(&cpu_pixels));
        Ok(())
    }

    /// `Acceleration::Off` opens no Metal texture cache and decodes in software on the CPU
    /// upload path.
    #[test]
    fn software_acceleration_skips_metal_import() -> googletest::Result<()> {
        let metal = open_metal()?;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let software = runtime.block_on(request_device(&metal.adapter, Acceleration::Off))?;
        assert_that!(software.video.shared().is_none(), eq(true));
        let mut software_decoder = Decoder::with_context(&software.video, Arc::default());
        software_decoder.decode(AccessUnit {
            codec: Codec::H264,
            data: &H264_QUADRANTS_BT709_LIMITED,
            after_loss: false,
            tag: 1,
        })?;
        let software_frame = software_decoder.take_picture()?.or_fail()?;
        assert_that!(
            matches!(software_frame.picture, crate::frame::Picture::Host(_)),
            eq(true)
        );
        assert_that!(
            software_decoder.backend(),
            some(eq("videotoolbox (software)"))
        );
        Ok(())
    }

    /// Each of `CoreMedia`'s chroma locations maps to its siting, and any other to left.
    #[test]
    fn chroma_locations_map_to_their_siting() {
        let siting = |horizontal, vertical| ChromaSiting {
            horizontal,
            vertical,
        };
        // SAFETY: the values are CoreMedia's constant strings.
        let cases = unsafe {
            [
                (
                    kCMFormatDescriptionChromaLocation_Left,
                    siting(Siting::First, Siting::Midway),
                ),
                (
                    kCMFormatDescriptionChromaLocation_DV420,
                    siting(Siting::First, Siting::Midway),
                ),
                (
                    kCMFormatDescriptionChromaLocation_Center,
                    siting(Siting::Midway, Siting::Midway),
                ),
                (
                    kCMFormatDescriptionChromaLocation_TopLeft,
                    siting(Siting::First, Siting::First),
                ),
                (
                    kCMFormatDescriptionChromaLocation_Top,
                    siting(Siting::Midway, Siting::First),
                ),
                (
                    kCMFormatDescriptionChromaLocation_BottomLeft,
                    siting(Siting::First, Siting::Second),
                ),
                (
                    kCMFormatDescriptionChromaLocation_Bottom,
                    siting(Siting::Midway, Siting::Second),
                ),
            ]
        };
        for (location, expected) in cases {
            assert_that!(chroma_siting(location.as_ref()), eq(expected), "{location}");
        }
    }

    /// A clean aperture whose origin and width are fractional rounds each edge on its own,
    /// so it stays within the 1918 pixels it lies in, where rounding the width on its own
    /// would reach the 1919th.
    #[test]
    fn fractional_clean_aperture_stays_within_its_edges() -> googletest::Result<()> {
        let rect = CGRect::new(CGPoint::new(1.5, 0.0), CGSize::new(1916.5, 1080.0));
        let visible = Visible::of(rect, 1080).or_fail()?;
        assert_that!((visible.left, visible.width), eq((2, 1916)));
        Ok(())
    }

    /// A region that reaches past a plane's samples is refused, even where the padding of
    /// its rows would still hold it.
    #[test]
    fn region_past_the_samples_is_refused() {
        let plane = PlaneSize {
            width: 1918,
            height: 1080,
            stride: 1920,
        };
        let region = |left, width| PlaneRegion {
            left,
            top: 0,
            width,
            height: 1080,
            bytes_per_sample: 1,
        };
        assert_that!(region(2, 1917).within(plane), none());
        assert_that!(
            region(2, 1916).within(plane),
            some(eq(RegionBytes {
                offset: 2,
                row_bytes: 1916
            }))
        );
    }
}

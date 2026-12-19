//! Decoding on macOS through VideoToolbox: in hardware where it can, and with VideoToolbox's
//! own software decoder otherwise.
//!
//! Each Annex B access unit is rewritten into the length-prefixed form VideoToolbox takes
//! and decoded synchronously into an IOSurface-backed NV12 pixel buffer.
//! The decoder keeps the stream's parameter sets in fixed slots by ID and builds the format
//! description from the chain that each picture's first slice selects.
//! [`HostPicture`] keeps the newest buffer locked for reading, so the renderer uploads its
//! planes straight from the memory the decoder wrote, which Apple silicon shares with the GPU.
//!
//! The decoder owns its recovery, and a session never spans a gap: after lost access units,
//! a skipped picture, a failed decode or a new sequence it discards pictures until the next
//! random-access picture, which opens a fresh session, while the store keeps taking in
//! parameter sets.
//! The old session stays only to hand out the picture it decoded last.
//! [`Fallback`] decides when software-only sessions take over from hardware-preferred ones:
//! at once when a session does not open or cannot take the stream's format, and after
//! three failed restarts in a row otherwise.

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
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount, CVPixelBufferGetWidthOfPlane,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey,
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

use crate::decode::Acceleration;
use crate::decode::annex_b::{self, FirstSlice, Nal};
use crate::decode::fallback::{Active, Fallback};
use crate::decode::store::{Chain, OutOfRange, Store};
use crate::frame::{
    AccessUnit, ChromaSiting, Codec, ColorMatrix, ColorSpace, DecodedFrame, FrameSize, HostPlanes,
    Plane, Siting,
};

pub(crate) use crate::decode::host_only::GpuPicture;
pub use crate::decode::host_only::{VideoContext, request_device};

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
}

pub(crate) struct Decoder {
    /// The ways VideoToolbox is asked to decode, which one is used, and the session open
    /// with it; none takes pictures until a random-access picture opens one, at the start
    /// and after every gap.
    fallback: Fallback<Engine, Session>,
    /// The parameter sets of the stream, for its codec.
    store: Option<Store>,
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
                match Session::open(unit.codec, format, engine) {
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
        match HostPicture::new(picture) {
            Ok(host) => {
                self.fallback.handed_out(tag);
                Ok(Some(DecodedFrame {
                    picture: crate::frame::Picture::Host(host),
                    tag,
                }))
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
    /// [`Engine::Software`]; either way it hands out IOSurface-backed NV12 buffers.
    fn open(codec: Codec, format: Format, engine: Engine) -> Result<Self, DecodeError> {
        // SAFETY: the keys are VideoToolbox's and CoreVideo's constant strings.
        let (hardware_key, formats_key, io_surface_key) = unsafe {
            (
                kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferIOSurfacePropertiesKey,
            )
        };
        let hardware: &CFType = CFBoolean::new(engine == Engine::Hardware);
        let specification =
            CFDictionary::<CFString, CFType>::from_slices(&[hardware_key], &[hardware]);
        let pixel_format = CFNumber::new_i32(format.pixel_format().cast_signed());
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
        tracing::info!(?codec, ?engine, ?backend, "decoder open");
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

impl HostPicture {
    fn new(picture: Picture) -> Result<Self, DecodeError> {
        let Picture {
            buffer,
            color_space,
            ..
        } = picture;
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

    use super::*;
    use googletest::prelude::*;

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

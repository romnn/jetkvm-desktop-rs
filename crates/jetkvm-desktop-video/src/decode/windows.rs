//! Hardware decoding on Windows through Media Foundation on Direct3D 11.
//!
//! Microsoft's H.264 and HEVC decoder transforms (MFTs) decode through DXVA on any GPU
//! vendor once they have a Direct3D 11 device, into textures on that device.
//! They are synchronous: each access unit goes in with `ProcessInput`, and `ProcessOutput`
//! then hands out every picture it completed.
//! Only the picture that will be shown is copied, through a staging texture, into host
//! memory that [`HostPicture`] owns.
//!
//! The decoder owns its recovery: at the start, after lost access units and after a
//! failure it skips pictures until the next random-access picture, which it finds in the
//! Annex B stream itself, and sends it with the parameter sets the units it skipped
//! carried.

use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CLSID_MSH265DecoderMFT, IMFActivate, IMFAttributes, IMFDXGIBuffer,
    IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFTransform, MF_E_NO_MORE_TYPES,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_FRAME_SIZE,
    MF_MT_GEOMETRIC_APERTURE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
    MF_MT_VIDEO_CHROMA_SITING, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE,
    MF_VERSION, MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFNominalRange_0_255, MFSTARTUP_LITE, MFShutdown, MFStartup,
    MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFT_TRANSFORM_CLSID_Attribute,
    MFTEnumEx, MFVideoArea, MFVideoChromaSubsampling,
    MFVideoChromaSubsampling_Horizontally_Cosited, MFVideoChromaSubsampling_Unknown,
    MFVideoChromaSubsampling_Vertically_Cosited, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFVideoFormat_NV12, MFVideoTransferMatrix_BT601,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, Interface};

use crate::decode::annex_b::FirstSlice;
use crate::decode::stream::Feed;
use crate::frame::{
    AccessUnit, ChromaSiting, Codec, ColorMatrix, ColorSpace, DecodedFrame, FrameSize, HostPlanes,
    Plane, Siting,
};

pub(crate) use crate::decode::host_only::GpuPicture;
pub use crate::decode::host_only::{VideoContext, request_device};

/// A decoding failure.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// Microsoft's decoder for this codec is not installed, such as HEVC without the HEVC
    /// Video Extensions.
    #[error("the Media Foundation decoder from Microsoft for {codec:?} is not installed")]
    NoHardware {
        /// The codec.
        codec: Codec,
    },
    /// A Media Foundation, Direct3D or COM call failed.
    #[error("{step} failed")]
    Call {
        /// The call.
        step: &'static str,
        /// The error it returned.
        #[source]
        source: windows::core::Error,
    },
    /// A call reported success but returned no object.
    #[error("{step} returned nothing")]
    Missing {
        /// The call.
        step: &'static str,
    },
    /// The decoder transform lacks something this decoder relies on.
    #[error("the decoder transform {lack}")]
    Unsupported {
        /// What it lacks.
        lack: &'static str,
    },
    /// A picture uses a parameter set the stream has not carried.
    #[error("a picture refers to a parameter set the stream has not carried")]
    MissingParameterSets,
    /// A NAL unit header ends early, or names an ID outside its range.
    #[error("malformed NAL unit header")]
    MalformedStream,
    /// An access unit holds slices of a picture without its first, so the picture is lost.
    #[error("an access unit holds slices of a picture without its first")]
    PartialPicture,
    /// An access unit is larger than a Media Foundation buffer can hold.
    #[error("access unit of {length} bytes too large")]
    UnitTooLarge {
        /// The unit's length in bytes.
        length: usize,
    },
    /// The output type's aperture is not a rectangle of whole pixels at an even origin
    /// within the frame.
    #[error("unusable picture aperture in the decoder's output type")]
    Aperture,
    /// The decoded texture does not hold the visible rectangle its output type describes.
    #[error("decoded texture of {width}x{height} does not hold the visible picture")]
    TextureLayout {
        /// Texture width in pixels.
        width: u32,
        /// Texture height in pixels.
        height: u32,
    },
}

/// Attaches the failed call to a Windows error.
trait AtStep<T> {
    fn at(self, step: &'static str) -> Result<T, DecodeError>;
}

impl<T> AtStep<T> for windows::core::Result<T> {
    fn at(self, step: &'static str) -> Result<T, DecodeError> {
        self.map_err(|source| DecodeError::Call { step, source })
    }
}

pub(crate) struct Decoder {
    session: Option<Session>,
    /// The stream's parameter sets, for its codec.
    feed: Option<Feed>,
    /// Whether pictures are skipped until the next random-access picture: at the start,
    /// after lost access units, and after a failure.
    recovering: bool,
    /// Gains one for each picture the decoder transform completes.
    pictures: Arc<AtomicU64>,
}

impl Decoder {
    /// Returns a decoder that opens the hardware at the first random-access picture.
    pub(crate) fn with_context(_video: &VideoContext, pictures: Arc<AtomicU64>) -> Self {
        Self {
            session: None,
            feed: None,
            recovering: true,
            pictures,
        }
    }

    pub(crate) fn needs_keyframe(&self) -> bool {
        self.recovering
    }

    pub(crate) fn backend(&self) -> Option<&'static str> {
        self.session.as_ref().map(|_| "media foundation")
    }

    pub(crate) fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        // The pictures after a loss may depend on lost ones, whatever this unit carries, so
        // decoding resumes at the next random-access picture.
        self.recovering |= unit.after_loss;
        let decoded = self.decode_unit(unit);
        if decoded.is_err() {
            // Decoding starts over with a new session at the next random-access picture.
            self.session = None;
            self.recovering = true;
        }
        decoded
    }

    pub(crate) fn skip(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        // The pictures after a loss before this unit, or after its skipped picture, may
        // depend on what is missing, so decoding resumes at the next random-access picture;
        // the loss counts even when the unit cannot be read.
        self.recovering |= unit.after_loss;
        // Only a unit read to hold no coded samples skips no picture; one that cannot be
        // read may have held one, and one with slices but not the first held one.
        let taken = self.take_in(unit);
        self.recovering |= !matches!(taken, Ok(None));
        taken.map(drop)
    }

    /// Takes in the parameter sets of `unit` and returns the first slice of its picture, or
    /// `None` when it holds no coded samples.
    fn take_in(&mut self, unit: AccessUnit<'_>) -> Result<Option<FirstSlice>, DecodeError> {
        // Shut a session for another codec down first, so two never hold the hardware at once.
        if self
            .feed
            .as_ref()
            .is_some_and(|feed| feed.codec() != unit.codec)
        {
            self.feed = None;
            self.session = None;
            self.recovering = true;
        }
        self.feed
            .get_or_insert_with(|| Feed::new(unit.codec))
            .take_in(unit.data)
    }

    fn decode_unit(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        let Some(slice) = self.take_in(unit)? else {
            return Ok(());
        };
        let feed = self.feed.get_or_insert_with(|| Feed::new(unit.codec));

        // The decoder is sent only pictures, and while recovering only those decoding can
        // start at, the only pictures a session opens at.
        if self.recovering && !slice.random_access() {
            return Ok(());
        }
        let session = if let Some(session) = &mut self.session {
            session
        } else {
            let session = self.session.insert(Session::open(unit.codec)?);
            feed.decoder_opened();
            session
        };
        session.decode(
            AccessUnit {
                data: &feed.packet(slice, unit.data)?,
                ..unit
            },
            &self.pictures,
        )?;
        self.recovering &= !slice.random_access();
        Ok(())
    }

    pub(crate) fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let Some(session) = self.session.as_mut() else {
            return Ok(None);
        };
        let picture = session.take_picture();
        if picture.is_err() {
            self.session = None;
            self.recovering = true;
        }
        picture
    }
}

/// An open decoder transform and the Direct3D 11 device it decodes on.
///
/// Fields drop in order, so the transform shuts down before the device goes, and COM and
/// Media Foundation stop last.
struct Session {
    /// The newest decoded picture, still on the GPU.
    newest: Option<Picture>,
    staging: Option<Staging>,
    transform: Transform,
    direct3d: Device,
    #[expect(
        dead_code,
        reason = "COM and Media Foundation must stay started until the session's objects are \
                  released"
    )]
    runtime: Runtime,
}

/// A decoded picture and the format of the output type it was decoded into.
struct Picture {
    sample: IMFSample,
    format: OutputFormat,
}

/// The staging texture that pictures are copied through, sized for the decoder's textures.
struct Staging {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
}

impl Session {
    fn open(codec: Codec) -> Result<Self, DecodeError> {
        let runtime = Runtime::start()?;
        let direct3d = Device::create()?;

        let mut reset_token = 0;
        let mut manager = None;
        // SAFETY: both out-pointers are valid; the manager arrives with a reference we own.
        unsafe { MFCreateDXGIDeviceManager(&raw mut reset_token, &raw mut manager) }
            .at("MFCreateDXGIDeviceManager")?;
        let manager = manager.ok_or(DecodeError::Missing {
            step: "MFCreateDXGIDeviceManager",
        })?;
        // SAFETY: the device is valid and the token is the one the manager was created with.
        unsafe { manager.ResetDevice(&direct3d.device, reset_token) }
            .at("IMFDXGIDeviceManager::ResetDevice")?;

        let transform = find_transform(codec, &manager)?;
        tracing::info!(?codec, "Direct3D 11 decoder open");
        Ok(Self {
            newest: None,
            staging: None,
            transform,
            direct3d,
            runtime,
        })
    }

    /// Decodes `unit`, counting each picture the decoder completes in `pictures`.
    fn decode(&mut self, unit: AccessUnit<'_>, pictures: &AtomicU64) -> Result<(), DecodeError> {
        let sample = input_sample(unit)?;
        // SAFETY: decoders have one input stream, number zero, and the drain after every
        // unit leaves the decoder ready for input.
        unsafe { self.transform.decoder.ProcessInput(0, &sample, 0) }
            .at("IMFTransform::ProcessInput")?;
        self.drain(pictures)
    }

    fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let Some(picture) = self.newest.take() else {
            return Ok(None);
        };
        // The decoder carries each input sample's time over to the picture decoded from it.
        // SAFETY: the sample is valid.
        let tag = unsafe { picture.sample.GetSampleTime() }
            .ok()
            .map(i64::cast_unsigned);
        Ok(Some(DecodedFrame {
            picture: crate::frame::Picture::Host(self.copy_to_host(&picture)?),
            tag,
        }))
    }

    /// Takes every picture the decoder has completed, counting each in `pictures` and
    /// keeping the newest, until it needs more input.
    fn drain(&mut self, pictures: &AtomicU64) -> Result<(), DecodeError> {
        loop {
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            // SAFETY: the negotiation checked that the decoder provides its own samples, so
            // the buffer starts empty.
            let result = unsafe {
                self.transform
                    .decoder
                    .ProcessOutput(0, &mut buffers, &raw mut status)
            };
            let [buffer] = buffers;
            // The caller owns whatever sample and events the decoder filled in, success or not.
            let sample = ManuallyDrop::into_inner(buffer.pSample);
            drop(ManuallyDrop::into_inner(buffer.pEvents));
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        let format = self.transform.format.ok_or(DecodeError::Unsupported {
                            lack: "output a picture before naming its size",
                        })?;
                        self.newest = Some(Picture { sample, format });
                        pictures.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                // The stream's size or format changed, and the decoder offers new output
                // types; the picture comes from the next call.
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.transform.negotiate_nv12()?;
                }
                Err(source) => {
                    return Err(DecodeError::Call {
                        step: "IMFTransform::ProcessOutput",
                        source,
                    });
                }
            }
        }
    }

    /// Copies the visible rectangle of `picture` from its decoder texture into tight host
    /// planes.
    fn copy_to_host(&mut self, picture: &Picture) -> Result<HostPicture, DecodeError> {
        // SAFETY: the sample is valid; a decoder sample holds one buffer.
        let buffer =
            unsafe { picture.sample.GetBufferByIndex(0) }.at("IMFSample::GetBufferByIndex")?;
        let buffer = buffer.cast::<IMFDXGIBuffer>().at("IMFDXGIBuffer")?;
        let mut texture: Option<ID3D11Texture2D> = None;
        // SAFETY: `texture` receives a reference to the interface the IID names.
        unsafe { buffer.GetResource(&ID3D11Texture2D::IID, (&raw mut texture).cast()) }
            .at("IMFDXGIBuffer::GetResource")?;
        let texture = texture.ok_or(DecodeError::Missing {
            step: "IMFDXGIBuffer::GetResource",
        })?;
        // SAFETY: the buffer is valid.
        let subresource =
            unsafe { buffer.GetSubresourceIndex() }.at("IMFDXGIBuffer::GetSubresourceIndex")?;
        let mut source = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the texture is valid and `source` is writable.
        unsafe { texture.GetDesc(&raw mut source) };
        if source.Format != DXGI_FORMAT_NV12 {
            return Err(DecodeError::Unsupported {
                lack: "decodes into a texture that is not NV12",
            });
        }
        let OutputFormat {
            visible,
            color_space,
        } = picture.format;
        let layout_error = DecodeError::TextureLayout {
            width: source.Width,
            height: source.Height,
        };
        if !visible.fits(source.Width, source.Height) {
            return Err(layout_error);
        }

        let staging = self.staging(source.Width, source.Height)?;
        // SAFETY: both textures are NV12 on this device, and the staging texture has the
        // size of one subresource of the source, which the copy fills.
        unsafe {
            self.direct3d.context.CopySubresourceRegion(
                &staging,
                0,
                0,
                0,
                0,
                &texture,
                subresource,
                None,
            );
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE {
            pData: ptr::null_mut(),
            RowPitch: 0,
            DepthPitch: 0,
        };
        // SAFETY: the staging texture is readable by the CPU, and `mapped` is writable;
        // mapping waits for the copy to finish.
        unsafe {
            self.direct3d
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
        }
        .at("ID3D11DeviceContext::Map")?;
        let planes = NonNull::new(mapped.pData.cast::<u8>()).and_then(|base| {
            let texture = MappedTexture {
                base,
                pitch: mapped.RowPitch as usize,
                width: source.Width as usize,
                rows: (source.Height + source.Height.div_ceil(2)) as usize,
            };
            visible.copy_planes(&texture, source.Height)
        });
        // SAFETY: the staging texture was mapped above.
        unsafe { self.direct3d.context.Unmap(&staging, 0) };
        let CopiedPlanes { luma, chroma } = planes.ok_or(layout_error)?;
        Ok(HostPicture {
            luma,
            chroma,
            size: FrameSize {
                width: visible.width,
                height: visible.height,
            },
            color_space,
        })
    }

    /// Returns the staging texture for decoder textures of `width` by `height`, creating it
    /// when the size changed.
    fn staging(&mut self, width: u32, height: u32) -> Result<ID3D11Texture2D, DecodeError> {
        if let Some(staging) = &self.staging
            && staging.width == width
            && staging.height == height
        {
            return Ok(staging.texture.clone());
        }
        let description = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0.cast_unsigned(),
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: the description is valid for a staging texture, and `texture` receives a
        // reference we own.
        unsafe {
            self.direct3d.device.CreateTexture2D(
                &raw const description,
                None,
                Some(&raw mut texture),
            )
        }
        .at("ID3D11Device::CreateTexture2D")?;
        let texture = texture.ok_or(DecodeError::Missing {
            step: "ID3D11Device::CreateTexture2D",
        })?;
        self.staging = Some(Staging {
            texture: texture.clone(),
            width,
            height,
        });
        Ok(texture)
    }
}

/// A hardware Direct3D 11 device that decoders can use, and its immediate context.
struct Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

impl Device {
    fn create() -> Result<Self, DecodeError> {
        let mut device = None;
        let mut context = None;
        // SAFETY: the out-pointers are valid and receive references we own.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                Some(&raw mut context),
            )
        }
        .at("D3D11CreateDevice")?;
        let (Some(device), Some(context)) = (device, context) else {
            return Err(DecodeError::Missing {
                step: "D3D11CreateDevice",
            });
        };
        // The decoder works on the device from its own threads while this one copies pictures.
        let multithread = context
            .cast::<ID3D11Multithread>()
            .at("ID3D11Multithread")?;
        // SAFETY: the interface is valid.
        let _previous_setting = unsafe { multithread.SetMultithreadProtected(true) };
        Ok(Self { device, context })
    }
}

/// Opens Microsoft's decoder transform for `codec` on the device of `manager`.
fn find_transform(codec: Codec, manager: &IMFDXGIDeviceManager) -> Result<Transform, DecodeError> {
    let (subtype, clsid) = match codec {
        Codec::H264 => (MFVideoFormat_H264, CLSID_MSH264DecoderMFT),
        Codec::H265 => (MFVideoFormat_HEVC, CLSID_MSH265DecoderMFT),
    };
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let mut array = ptr::null_mut();
    let mut count = 0;
    // SAFETY: the type info and out-pointers are valid; on success `array` holds `count`
    // activation objects that we own.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&raw const input),
            None,
            &raw mut array,
            &raw mut count,
        )
    }
    .at("MFTEnumEx")?;
    // SAFETY: MFTEnumEx returned the array and its length, and nothing else owns it.
    let activates = unsafe { take_activates(array, count) };
    let microsoft = activates.into_iter().find(|activate| {
        // SAFETY: the activation object is valid and the key lives through the call.
        unsafe { activate.GetGUID(&MFT_TRANSFORM_CLSID_Attribute) }
            .is_ok_and(|transform_clsid| transform_clsid == clsid)
    });
    let activate = microsoft.ok_or(DecodeError::NoHardware { codec })?;
    Transform::open(activate, subtype, manager)
}

/// Moves the activation objects out of an array that `MFTEnumEx` returned, and frees it.
///
/// # Safety
///
/// `array` must be null, or hold `count` entries in memory from `CoTaskMemAlloc` that the
/// caller owns.
unsafe fn take_activates(array: *mut Option<IMFActivate>, count: u32) -> Vec<IMFActivate> {
    if array.is_null() {
        return Vec::new();
    }
    // SAFETY: the caller guarantees `count` initialized entries, owned by us.
    let slots = unsafe { std::slice::from_raw_parts_mut(array, count as usize) };
    let activates = slots.iter_mut().filter_map(Option::take).collect();
    // SAFETY: every entry has been moved out, so freeing the array leaks no reference.
    unsafe { CoTaskMemFree(Some(array.cast_const().cast())) };
    activates
}

/// A decoder transform, which shuts down through its activation object when dropped.
struct Transform {
    activate: IMFActivate,
    decoder: IMFTransform,
    /// The format of the negotiated output type, or `None` while the decoder has not named
    /// the picture size, before the first stream change.
    format: Option<OutputFormat>,
}

impl Transform {
    /// Activates a transform and prepares it to decode `subtype` into NV12 textures on the
    /// device of `manager`, following Microsoft's sequence for Direct3D 11 decoders.
    fn open(
        activate: IMFActivate,
        subtype: GUID,
        manager: &IMFDXGIDeviceManager,
    ) -> Result<Self, DecodeError> {
        // SAFETY: the activation object is valid; `Transform` shuts the object down on drop.
        let decoder = unsafe { activate.ActivateObject::<IMFTransform>() }
            .at("IMFActivate::ActivateObject")?;
        let mut transform = Self {
            activate,
            decoder,
            format: None,
        };
        let decoder = &transform.decoder;

        // SAFETY: the transform is valid.
        let attributes = unsafe { decoder.GetAttributes() }.at("IMFTransform::GetAttributes")?;
        if !flag(&attributes, &MF_SA_D3D11_AWARE) {
            return Err(DecodeError::Unsupported {
                lack: "cannot decode on Direct3D 11",
            });
        }
        // Output each picture as soon as it is decoded, without reordering delay.
        // SAFETY: the attribute store is valid.
        unsafe { attributes.SetUINT32(&MF_LOW_LATENCY, 1) }.at("MF_LOW_LATENCY")?;
        // The message carries the manager's interface pointer, which the transform retains.
        let manager = manager.as_raw().expose_provenance();
        // SAFETY: the pointer is a live device manager for the duration of the call.
        unsafe { decoder.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager) }
            .at("MFT_MESSAGE_SET_D3D_MANAGER")?;

        // SAFETY: creates an empty media type that we own.
        let input = unsafe { MFCreateMediaType() }.at("MFCreateMediaType")?;
        // SAFETY: the media type is valid and the GUIDs live through the calls.
        unsafe { input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video) }.at("MF_MT_MAJOR_TYPE")?;
        // SAFETY: as above.
        unsafe { input.SetGUID(&MF_MT_SUBTYPE, &raw const subtype) }.at("MF_MT_SUBTYPE")?;
        // A GPU that cannot decode the stream through DXVA fails here, with
        // `MF_E_UNSUPPORTED_D3D_TYPE`.
        // SAFETY: decoders have one input stream, number zero.
        unsafe { decoder.SetInputType(0, &input, 0) }.at("IMFTransform::SetInputType")?;
        transform.negotiate_nv12()?;

        let decoder = &transform.decoder;
        // Streaming starts here, so the decoder allocates its resources now rather than on
        // the first unit.
        // SAFETY: the transform is configured, and these messages carry no parameter.
        unsafe { decoder.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0) }
            .at("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING")?;
        // SAFETY: as above.
        unsafe { decoder.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) }
            .at("MFT_MESSAGE_NOTIFY_START_OF_STREAM")?;
        Ok(transform)
    }

    /// Sets the first NV12 output type the decoder offers, and reads the allocation model
    /// and the picture format it implies.
    fn negotiate_nv12(&mut self) -> Result<(), DecodeError> {
        let output = nv12_output_type(&self.decoder)?;
        // SAFETY: the type is one the decoder offered for its only output stream.
        unsafe { self.decoder.SetOutputType(0, &output, 0) }.at("IMFTransform::SetOutputType")?;
        // SAFETY: decoders have one output stream, number zero.
        let stream = unsafe { self.decoder.GetOutputStreamInfo(0) }
            .at("IMFTransform::GetOutputStreamInfo")?;
        // A decoder that decodes through DXVA hands out its own samples in Direct3D
        // textures; one in software would want samples from us.
        let provides =
            MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
        if stream.dwFlags & provides.cast_unsigned() == 0 {
            return Err(DecodeError::Unsupported {
                lack: "decodes in software rather than on the GPU",
            });
        }
        self.format = OutputFormat::of(&output)?;
        Ok(())
    }
}

impl Drop for Transform {
    fn drop(&mut self) {
        // SAFETY: the transform came from this activation object and is not used after.
        if let Err(err) = unsafe { self.activate.ShutdownObject() } {
            tracing::warn!(%err, "shutting the decoder transform down failed");
        }
    }
}

/// Whether the boolean attribute `key` is set; an absent attribute counts as false.
fn flag(attributes: &IMFAttributes, key: &GUID) -> bool {
    // SAFETY: the attribute store is valid and the key lives through the call.
    unsafe { attributes.GetUINT32(key) }.is_ok_and(|value| value != 0)
}

/// Returns the first NV12 output type the decoder offers.
fn nv12_output_type(decoder: &IMFTransform) -> Result<IMFMediaType, DecodeError> {
    for index in 0..u32::MAX {
        // SAFETY: decoders have one output stream, number zero.
        let offered = match unsafe { decoder.GetOutputAvailableType(0, index) } {
            Ok(offered) => offered,
            Err(err) if err.code() == MF_E_NO_MORE_TYPES => break,
            Err(source) => {
                return Err(DecodeError::Call {
                    step: "IMFTransform::GetOutputAvailableType",
                    source,
                });
            }
        };
        // SAFETY: the media type is valid.
        let subtype = unsafe { offered.GetGUID(&MF_MT_SUBTYPE) };
        if subtype.is_ok_and(|subtype| subtype == MFVideoFormat_NV12) {
            return Ok(offered);
        }
    }
    Err(DecodeError::Unsupported {
        lack: "offers no NV12 output",
    })
}

/// Copies `unit` into a Media Foundation sample.
fn input_sample(unit: AccessUnit<'_>) -> Result<IMFSample, DecodeError> {
    let length = u32::try_from(unit.data.len()).map_err(|_| DecodeError::UnitTooLarge {
        length: unit.data.len(),
    })?;
    // SAFETY: creates a buffer of `length` bytes that we own.
    let buffer = unsafe { MFCreateMemoryBuffer(length) }.at("MFCreateMemoryBuffer")?;
    let mut memory = ptr::null_mut();
    // SAFETY: the buffer is valid, and `memory` receives its start until `Unlock`.
    unsafe { buffer.Lock(&raw mut memory, None, None) }.at("IMFMediaBuffer::Lock")?;
    if !memory.is_null() {
        // SAFETY: the locked buffer holds at least `length` bytes and is not `unit.data`.
        unsafe { ptr::copy_nonoverlapping(unit.data.as_ptr(), memory, unit.data.len()) };
    }
    // SAFETY: the buffer was locked above.
    unsafe { buffer.Unlock() }.at("IMFMediaBuffer::Unlock")?;
    if memory.is_null() {
        return Err(DecodeError::Missing {
            step: "IMFMediaBuffer::Lock",
        });
    }
    // SAFETY: the buffer holds `length` valid bytes.
    unsafe { buffer.SetCurrentLength(length) }.at("IMFMediaBuffer::SetCurrentLength")?;

    // SAFETY: creates an empty sample that we own.
    let sample = unsafe { MFCreateSample() }.at("MFCreateSample")?;
    // SAFETY: the sample and buffer are valid, and the sample retains the buffer.
    unsafe { sample.AddBuffer(&buffer) }.at("IMFSample::AddBuffer")?;
    // The time is the unit's tag, which the picture decoded from it carries back out.
    // SAFETY: the sample is valid.
    unsafe { sample.SetSampleTime(unit.tag.cast_signed()) }.at("IMFSample::SetSampleTime")?;
    Ok(sample)
}

/// The visible picture and colours of an output type.
#[derive(Clone, Copy)]
struct OutputFormat {
    visible: Visible,
    color_space: ColorSpace,
}

impl OutputFormat {
    /// Reads the format of `media_type`, or `None` when it does not name a picture size yet.
    fn of(media_type: &IMFMediaType) -> Result<Option<Self>, DecodeError> {
        // SAFETY: the media type is valid.
        let Ok(packed) = (unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE) }) else {
            return Ok(None);
        };
        let frame = frame_size(packed);
        if frame.width == 0 || frame.height == 0 {
            return Ok(None);
        }
        // The display aperture names the picture to show, such as 1920x1080 in a 1920x1088
        // frame; without one, the geometric aperture does, and without that, the frame.
        let aperture = aperture(media_type, &MF_MT_MINIMUM_DISPLAY_APERTURE)
            .or_else(|| aperture(media_type, &MF_MT_GEOMETRIC_APERTURE));
        let visible = match aperture {
            Some(area) => Visible::of(area).ok_or(DecodeError::Aperture)?,
            None => Visible {
                left: 0,
                top: 0,
                width: frame.width,
                height: frame.height,
            },
        };
        if !visible.fits(frame.width, frame.height) {
            return Err(DecodeError::Aperture);
        }

        // SAFETY: the media type is valid.
        let matrix = match unsafe { media_type.GetUINT32(&MF_MT_YUV_MATRIX) } {
            Ok(matrix) if matrix == MFVideoTransferMatrix_BT601.0.cast_unsigned() => {
                ColorMatrix::Bt601
            }
            _ => ColorMatrix::Bt709,
        };
        // SAFETY: the media type is valid.
        let full_range = unsafe { media_type.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE) }
            .is_ok_and(|range| range == MFNominalRange_0_255.0.cast_unsigned());
        // SAFETY: the media type is valid.
        let chroma_siting = unsafe { media_type.GetUINT32(&MF_MT_VIDEO_CHROMA_SITING) }
            .map_or_else(|_| ChromaSiting::default(), chroma_siting);
        Ok(Some(Self {
            visible,
            color_space: ColorSpace {
                matrix,
                full_range,
                chroma_siting,
            },
        }))
    }
}

/// Unpacks `MF_MT_FRAME_SIZE`, which holds the width in its upper 32 bits and the height in
/// its lower 32.
#[expect(
    clippy::cast_possible_truncation,
    reason = "each half of the attribute is one 32-bit dimension"
)]
fn frame_size(packed: u64) -> FrameSize {
    FrameSize {
        width: (packed >> 32) as u32,
        height: packed as u32,
    }
}

/// Reads the aperture `key` of `media_type`, or `None` when the type has none.
fn aperture(media_type: &IMFMediaType, key: &GUID) -> Option<MFVideoArea> {
    let mut area = MFVideoArea::default();
    let mut blob_size = 0;
    // SAFETY: `area` is plain integers, so any bytes form a valid value, and the slice
    // covers exactly its memory.
    let bytes = unsafe {
        std::slice::from_raw_parts_mut((&raw mut area).cast::<u8>(), size_of::<MFVideoArea>())
    };
    // SAFETY: the media type is valid and the buffer is writable for its length.
    unsafe { media_type.GetBlob(key, bytes, Some(&raw mut blob_size)) }.ok()?;
    (blob_size as usize == size_of::<MFVideoArea>()).then_some(area)
}

/// The rectangle of a decoded frame to show, in pixels from its top-left corner.
#[derive(Clone, Copy)]
struct Visible {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
}

impl Visible {
    /// Converts an aperture, or returns `None` when it has a fractional, negative or odd
    /// origin, which 4:2:0 chroma cannot start at, or no area.
    fn of(area: MFVideoArea) -> Option<Self> {
        let MFVideoArea {
            OffsetX: left,
            OffsetY: top,
            Area: size,
        } = area;
        if left.fract != 0 || top.fract != 0 {
            return None;
        }
        let visible = Self {
            left: u32::try_from(left.value).ok()?,
            top: u32::try_from(top.value).ok()?,
            width: u32::try_from(size.cx).ok()?,
            height: u32::try_from(size.cy).ok()?,
        };
        let usable = visible.width > 0
            && visible.height > 0
            && visible.left.is_multiple_of(2)
            && visible.top.is_multiple_of(2);
        usable.then_some(visible)
    }

    /// Whether the rectangle lies within a frame of `width` by `height`.
    fn fits(self, width: u32, height: u32) -> bool {
        self.left
            .checked_add(self.width)
            .is_some_and(|right| right <= width)
            && self
                .top
                .checked_add(self.height)
                .is_some_and(|bottom| bottom <= height)
    }

    /// Copies the visible luma and chroma rows out of a mapped NV12 texture whose luma is
    /// `texture_height` rows tall, or returns `None` when a row lies outside it.
    fn copy_planes(self, mapped: &MappedTexture, texture_height: u32) -> Option<CopiedPlanes> {
        let luma = copy_rows(
            mapped,
            RowRange {
                first: self.top as usize,
                count: self.height as usize,
                start: self.left as usize,
                length: self.width as usize,
            },
        )?;
        // The chroma rows follow the luma rows of the whole texture, each holding two
        // bytes per two pixels, so the visible part starts `left` bytes in.
        let chroma = copy_rows(
            mapped,
            RowRange {
                first: (texture_height + self.top / 2) as usize,
                count: self.height.div_ceil(2) as usize,
                start: self.left as usize,
                length: self.width.div_ceil(2) as usize * 2,
            },
        )?;
        Some(CopiedPlanes { luma, chroma })
    }
}

/// Rows to copy from a mapped texture.
#[derive(Clone, Copy)]
struct RowRange {
    first: usize,
    count: usize,
    /// The first byte of each row to copy.
    start: usize,
    /// How many bytes of each row to copy.
    length: usize,
}

/// Copies `rows` out of `mapped` into a tight plane.
fn copy_rows(mapped: &MappedTexture, rows: RowRange) -> Option<Vec<u8>> {
    let RowRange {
        first,
        count,
        start,
        length,
    } = rows;
    let mut plane = Vec::with_capacity(count * length);
    for row in first..first + count {
        plane.extend_from_slice(mapped.row(row, start, length)?);
    }
    Some(plane)
}

/// A staging texture while it is mapped, read one row at a time.
///
/// Only the first `width` bytes of each row hold pixels; the rest of the row pitch is
/// padding that the GPU copy may leave uninitialized, so no slice ever covers it.
struct MappedTexture {
    base: NonNull<u8>,
    /// The distance between rows in bytes.
    pitch: usize,
    /// The bytes of pixels in each row.
    width: usize,
    /// The luma rows followed by the chroma rows.
    rows: usize,
}

impl MappedTexture {
    /// Returns `length` bytes of row `row` from byte `start`, or `None` when they do not
    /// lie within the row's pixels.
    fn row(&self, row: usize, start: usize, length: usize) -> Option<&[u8]> {
        let fits = row < self.rows && start.checked_add(length)? <= self.width;
        if !fits {
            return None;
        }
        // SAFETY: the texture stays mapped while `self` is used, before `Unmap`, and each
        // of its `rows` rows holds `width` bytes of pixels written by the copy, `pitch`
        // bytes apart; the bytes asked for lie within those pixels.
        Some(unsafe {
            std::slice::from_raw_parts(self.base.as_ptr().add(row * self.pitch + start), length)
        })
    }
}

/// The visible NV12 planes of a picture, each row exactly as long as its visible part.
struct CopiedPlanes {
    luma: Vec<u8>,
    chroma: Vec<u8>,
}

/// COM and Media Foundation started on this thread until it drops.
struct Runtime {
    /// COM initialization belongs to the thread, so the runtime must stop on it too.
    thread: PhantomData<*const ()>,
}

impl Runtime {
    fn start() -> Result<Self, DecodeError> {
        // SAFETY: initializes COM on this thread; `drop` balances it.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .at("CoInitializeEx")?;
        // SAFETY: starts Media Foundation; `drop` balances it.
        if let Err(source) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
            // SAFETY: balances the initialization above.
            unsafe { CoUninitialize() };
            return Err(DecodeError::Call {
                step: "MFStartup",
                source,
            });
        }
        Ok(Self {
            thread: PhantomData,
        })
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: balances `MFStartup` and then `CoInitializeEx` from `start`, on the same
        // thread, after every object of the session has been released.
        unsafe {
            if let Err(err) = MFShutdown() {
                tracing::warn!(%err, "stopping Media Foundation failed");
            }
            CoUninitialize();
        }
    }
}

/// A decoded NV12 picture in host memory, in tight planes of its visible rectangle.
pub(crate) struct HostPicture {
    luma: Vec<u8>,
    chroma: Vec<u8>,
    size: FrameSize,
    color_space: ColorSpace,
}

impl HostPicture {
    pub(crate) fn size(&self) -> FrameSize {
        self.size
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    pub(crate) fn planes(&self) -> HostPlanes<'_> {
        let width = self.size.width;
        HostPlanes::Nv12([
            Plane::packed(&self.luma, width),
            Plane::packed(&self.chroma, width.div_ceil(2) * 2),
        ])
    }
}

/// Returns where Media Foundation's chroma siting `flags` sit the chroma; a stream that does
/// not place it, with no flags, sits it left, as H.264 and H.265 do by default.
fn chroma_siting(flags: u32) -> ChromaSiting {
    if flags == MFVideoChromaSubsampling_Unknown.0.cast_unsigned() {
        return ChromaSiting::default();
    }
    let siting = |flag: MFVideoChromaSubsampling| {
        if flags & flag.0.cast_unsigned() == 0 {
            Siting::Midway
        } else {
            Siting::First
        }
    };
    ChromaSiting {
        horizontal: siting(MFVideoChromaSubsampling_Horizontally_Cosited),
        vertical: siting(MFVideoChromaSubsampling_Vertically_Cosited),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use windows::Win32::Media::MediaFoundation::{
        MFVideoChromaSubsampling_Cosited, MFVideoChromaSubsampling_DV_PAL,
        MFVideoChromaSubsampling_MPEG1, MFVideoChromaSubsampling_MPEG2,
    };

    /// Media Foundation's sitings map to theirs, and an unknown one to left.
    #[test]
    fn chroma_sitings_map_to_their_siting() {
        let siting = |horizontal, vertical| ChromaSiting {
            horizontal,
            vertical,
        };
        for (flags, expected) in [
            (
                MFVideoChromaSubsampling_Unknown,
                siting(Siting::First, Siting::Midway),
            ),
            (
                MFVideoChromaSubsampling_MPEG2,
                siting(Siting::First, Siting::Midway),
            ),
            (
                MFVideoChromaSubsampling_MPEG1,
                siting(Siting::Midway, Siting::Midway),
            ),
            (
                MFVideoChromaSubsampling_DV_PAL,
                siting(Siting::First, Siting::First),
            ),
            (
                MFVideoChromaSubsampling_Cosited,
                siting(Siting::First, Siting::First),
            ),
        ] {
            assert_that!(
                chroma_siting(flags.0.cast_unsigned()),
                eq(expected),
                "{flags:?}"
            );
        }
    }
}

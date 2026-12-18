//! Hardware decoding on Windows through Media Foundation on Direct3D 11.
//!
//! Microsoft's H.264 and HEVC decoder transforms (MFTs) decode through DXVA on any GPU
//! vendor once they have a Direct3D 11 device, into textures on that device.
//! They are synchronous: each access unit goes in with `ProcessInput`, and `ProcessOutput`
//! then hands out every picture it completed.
//! Only the picture that will be shown is copied, through a staging texture, into host
//! memory that [`Storage`] owns.

use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ptr;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample,
    IMFTransform, MF_E_NO_MORE_TYPES, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_LOW_LATENCY, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE,
    MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_VERSION,
    MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFNominalRange_0_255, MFSTARTUP_LITE, MFSampleExtension_CleanPoint,
    MFShutdown, MFStartup, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoArea,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoTransferMatrix_BT601,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, Interface};

use crate::frame::{
    AccessUnit, Codec, ColorMatrix, ColorSpace, DecodedFrame, FrameSize, Nv12, Plane,
};

/// A decoding failure.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// No Media Foundation decoder that decodes on Direct3D 11 takes this codec, such as
    /// HEVC without Microsoft's HEVC Video Extensions.
    #[error("no Direct3D 11 decoder for {codec:?} in Media Foundation")]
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
    /// An access unit is larger than a Media Foundation buffer can hold.
    #[error("access unit of {length} bytes too large")]
    UnitTooLarge {
        /// The unit's length in bytes.
        length: usize,
    },
    /// The decoded texture does not hold the picture its media type describes.
    #[error("decoded texture of {width}x{height} does not hold the picture")]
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
}

impl Decoder {
    /// Returns a decoder that opens the hardware on the first access unit.
    pub(crate) fn new() -> Self {
        Self { session: None }
    }

    pub(crate) fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        // Shut a session for another codec down first, so two never hold the hardware at once.
        if self
            .session
            .as_ref()
            .is_some_and(|session| session.codec != unit.codec)
        {
            self.session = None;
        }
        let session = match &mut self.session {
            Some(session) => session,
            None => self.session.insert(Session::open(unit.codec)?),
        };
        let decoded = session.decode(unit);
        if decoded.is_err() {
            // A failed session is reopened from scratch on the next unit, which the caller
            // feeds from a keyframe on.
            self.session = None;
        }
        decoded
    }

    pub(crate) fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let Some(session) = self.session.as_mut() else {
            return Ok(None);
        };
        let picture = session.take_picture();
        if picture.is_err() {
            self.session = None;
        }
        picture
    }
}

/// An open decoder transform and the Direct3D 11 device it decodes on.
///
/// Fields drop in order, so the transform shuts down before the device goes, and COM and
/// Media Foundation stop last.
struct Session {
    codec: Codec,
    /// The newest decoded picture, still on the GPU.
    newest: Option<Picture>,
    staging: Option<Staging>,
    transform: Transform,
    direct3d: Device,
    /// How many units were fed, which also serves as their sample time.
    inputs: i64,
    #[expect(
        dead_code,
        reason = "COM and Media Foundation must stay started until the session's objects are \
                  released"
    )]
    runtime: Runtime,
}

/// A decoded picture and the format the decoder output it in.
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
            codec,
            newest: None,
            staging: None,
            transform,
            direct3d,
            inputs: 0,
            runtime,
        })
    }

    fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        let sample = input_sample(unit, self.inputs)?;
        // SAFETY: decoders have one input stream, number zero, and the drain after every
        // unit leaves the decoder ready for input.
        unsafe { self.transform.transform.ProcessInput(0, &sample, 0) }
            .at("IMFTransform::ProcessInput")?;
        self.inputs += 1;
        self.drain()
    }

    fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let Some(picture) = self.newest.take() else {
            return Ok(None);
        };
        Ok(Some(DecodedFrame {
            storage: self.copy_to_host(&picture)?,
        }))
    }

    /// Takes every picture the decoder has completed, keeping the newest, until it needs
    /// more input.
    fn drain(&mut self) -> Result<(), DecodeError> {
        let decoder = &self.transform.transform;
        loop {
            // SAFETY: decoders have one output stream, number zero.
            let stream = unsafe { decoder.GetOutputStreamInfo(0) }
                .at("IMFTransform::GetOutputStreamInfo")?;
            // A decoder that decodes through DXVA hands out its own samples in Direct3D
            // textures; one that fell back to software would want samples from us.
            let provides =
                MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
            if stream.dwFlags & provides.cast_unsigned() == 0 {
                return Err(DecodeError::Unsupported {
                    lack: "decodes in software rather than on the GPU",
                });
            }

            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            // SAFETY: the decoder provides its own samples, so the buffer starts empty.
            let result = unsafe { decoder.ProcessOutput(0, &mut buffers, &raw mut status) };
            let [buffer] = buffers;
            // The caller owns whatever sample and events the decoder filled in, success or not.
            let sample = ManuallyDrop::into_inner(buffer.pSample);
            drop(ManuallyDrop::into_inner(buffer.pEvents));
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        // SAFETY: the decoder has an output type, the one it decoded into.
                        let output_type = unsafe { decoder.GetOutputCurrentType(0) }
                            .at("IMFTransform::GetOutputCurrentType")?;
                        self.newest = Some(Picture {
                            sample,
                            format: OutputFormat::of(&output_type)?,
                        });
                    }
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                // The stream's size or format changed, and the decoder offers new output
                // types; the picture comes from the next call.
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    set_nv12_output(decoder)?;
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

    /// Copies `picture` from its decoder texture into host memory.
    fn copy_to_host(&mut self, picture: &Picture) -> Result<Storage, DecodeError> {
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

        let staging = self.staging(source.Width, source.Height)?;
        let rows = source.Height + source.Height.div_ceil(2);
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
        let length = mapped.RowPitch as usize * rows as usize;
        let bytes = if mapped.pData.is_null() {
            Vec::new()
        } else {
            // SAFETY: a mapped NV12 texture holds its luma rows and then its chroma rows,
            // each `RowPitch` bytes long, until `Unmap`.
            unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), length) }.to_vec()
        };
        // SAFETY: the staging texture was mapped above.
        unsafe { self.direct3d.context.Unmap(&staging, 0) };

        Storage::new(
            bytes,
            TextureLayout {
                bytes_per_row: mapped.RowPitch,
                width: source.Width,
                height: source.Height,
            },
            picture.format,
        )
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

/// Opens the first decoder transform for `codec` that decodes on the device of `manager`.
fn find_transform(codec: Codec, manager: &IMFDXGIDeviceManager) -> Result<Transform, DecodeError> {
    let subtype = match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::H265 => MFVideoFormat_HEVC,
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
    for activate in activates {
        match Transform::open(activate, subtype, manager) {
            Ok(transform) => return Ok(transform),
            Err(err) => tracing::debug!(%err, "decoder transform unusable"),
        }
    }
    Err(DecodeError::NoHardware { codec })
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
    transform: IMFTransform,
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
        let transform = unsafe { activate.ActivateObject::<IMFTransform>() }
            .at("IMFActivate::ActivateObject")?;
        let transform = Self {
            activate,
            transform,
        };
        let decoder = &transform.transform;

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
        // SAFETY: decoders have one input stream, number zero.
        unsafe { decoder.SetInputType(0, &input, 0) }.at("IMFTransform::SetInputType")?;
        set_nv12_output(decoder)?;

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

/// Sets the first NV12 output type the decoder offers.
fn set_nv12_output(decoder: &IMFTransform) -> Result<(), DecodeError> {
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
            // SAFETY: the type is one the decoder offered for this stream.
            return unsafe { decoder.SetOutputType(0, &offered, 0) }
                .at("IMFTransform::SetOutputType");
        }
    }
    Err(DecodeError::Unsupported {
        lack: "offers no NV12 output",
    })
}

/// Copies `unit` into a Media Foundation sample with sample time `time`.
fn input_sample(unit: AccessUnit<'_>, time: i64) -> Result<IMFSample, DecodeError> {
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

    // SAFETY: creates an empty sample that we own, and the calls below fill it.
    let sample = unsafe { MFCreateSample() }.at("MFCreateSample")?;
    // SAFETY: the sample and buffer are valid, and the sample retains the buffer.
    unsafe { sample.AddBuffer(&buffer) }.at("IMFSample::AddBuffer")?;
    // SAFETY: the sample is valid.
    unsafe { sample.SetSampleTime(time) }.at("IMFSample::SetSampleTime")?;
    if unit.is_keyframe() {
        // SAFETY: the sample is valid.
        unsafe { sample.SetUINT32(&MFSampleExtension_CleanPoint, 1) }
            .at("MFSampleExtension_CleanPoint")?;
    }
    Ok(sample)
}

/// The size and colours of the pictures an output type describes.
#[derive(Clone, Copy)]
struct OutputFormat {
    size: FrameSize,
    color_space: ColorSpace,
}

impl OutputFormat {
    fn of(media_type: &IMFMediaType) -> Result<Self, DecodeError> {
        // SAFETY: the media type is valid.
        let packed = unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE) }.at("MF_MT_FRAME_SIZE")?;
        // The width is in the upper 32 bits, the height in the lower.
        let [w0, w1, w2, w3, h0, h1, h2, h3] = packed.to_be_bytes();
        let frame = FrameSize {
            width: u32::from_be_bytes([w0, w1, w2, w3]),
            height: u32::from_be_bytes([h0, h1, h2, h3]),
        };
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
        Ok(Self {
            size: display_aperture(media_type).unwrap_or(frame),
            color_space: ColorSpace { matrix, full_range },
        })
    }
}

/// Returns the size of the picture to show, which decoders give when it is smaller than
/// the frame, such as 1920x1080 in a 1920x1088 frame.
///
/// The aperture's offset is ignored, because encoders crop only at the right and bottom.
fn display_aperture(media_type: &IMFMediaType) -> Option<FrameSize> {
    let mut area = MFVideoArea::default();
    let mut blob_size = 0;
    // SAFETY: `area` is plain integers, so any bytes form a valid value, and the slice
    // covers exactly its memory.
    let bytes = unsafe {
        std::slice::from_raw_parts_mut((&raw mut area).cast::<u8>(), size_of::<MFVideoArea>())
    };
    // SAFETY: the media type is valid and the buffer is writable for its length.
    unsafe {
        media_type.GetBlob(
            &MF_MT_MINIMUM_DISPLAY_APERTURE,
            bytes,
            Some(&raw mut blob_size),
        )
    }
    .ok()?;
    if blob_size as usize != size_of::<MFVideoArea>() {
        return None;
    }
    Some(FrameSize {
        width: u32::try_from(area.Area.cx).ok()?,
        height: u32::try_from(area.Area.cy).ok()?,
    })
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

/// The memory layout of a mapped NV12 texture.
#[derive(Clone, Copy)]
struct TextureLayout {
    bytes_per_row: u32,
    width: u32,
    height: u32,
}

/// A decoded NV12 picture in host memory.
pub(crate) struct Storage {
    bytes: Vec<u8>,
    bytes_per_row: u32,
    /// Where the chroma plane starts, after the luma rows of the whole texture.
    chroma_offset: usize,
    size: FrameSize,
    color_space: ColorSpace,
}

impl Storage {
    fn new(
        bytes: Vec<u8>,
        texture: TextureLayout,
        format: OutputFormat,
    ) -> Result<Self, DecodeError> {
        let TextureLayout {
            bytes_per_row,
            width,
            height,
        } = texture;
        let OutputFormat { size, color_space } = format;
        let chroma_offset = bytes_per_row as usize * height as usize;
        let fits = size.width <= width
            && size.height <= height
            && width <= bytes_per_row
            && bytes.len() >= chroma_offset + bytes_per_row as usize * height.div_ceil(2) as usize;
        if !fits {
            return Err(DecodeError::TextureLayout { width, height });
        }
        Ok(Self {
            bytes,
            bytes_per_row,
            chroma_offset,
            size,
            color_space,
        })
    }

    pub(crate) fn size(&self) -> FrameSize {
        self.size
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    pub(crate) fn nv12(&self) -> Nv12<'_> {
        let FrameSize { height, .. } = self.size;
        let chroma_rows = height.div_ceil(2);
        let luma_length = self.bytes_per_row as usize * height as usize;
        let chroma_length = self.bytes_per_row as usize * chroma_rows as usize;
        // `Storage::new` checked that both planes lie within the bytes.
        let luma = self.bytes.get(..luma_length).unwrap_or_default();
        let chroma = self
            .bytes
            .get(self.chroma_offset..self.chroma_offset + chroma_length)
            .unwrap_or_default();
        Nv12 {
            luma: Plane {
                bytes: luma,
                bytes_per_row: self.bytes_per_row,
                rows: height,
            },
            chroma: Plane {
                bytes: chroma,
                bytes_per_row: self.bytes_per_row,
                rows: chroma_rows,
            },
        }
    }
}

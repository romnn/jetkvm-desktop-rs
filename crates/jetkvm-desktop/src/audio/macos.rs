//! Audio output and the microphone on macOS, through a HAL output unit of Core Audio.
//!
//! The default output qualifies only by its transport type: built in, on PCI, or HDMI and
//! DisplayPort from the GPU, or USB, with the vendor and product IDs its model UID ends in.
//! The unit is pinned to that device by its ID, so a later change of the default cannot move it, and
//! is checked to be on it once it runs.
//! It links only functions macOS has had since 10.6.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull, null, null_mut};

use block2::RcBlock;
use color_eyre::eyre::{self, OptionExt as _};
use objc2::runtime::Bool;
use objc2_audio_toolbox::{
    AURenderCallbackStruct, AudioComponentDescription, AudioComponentFindNext,
    AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
    AudioOutputUnitStop, AudioUnit, AudioUnitElement, AudioUnitGetProperty, AudioUnitInitialize,
    AudioUnitPropertyID, AudioUnitRender, AudioUnitRenderActionFlags, AudioUnitScope,
    AudioUnitSetProperty, AudioUnitUninitialize, kAudioOutputUnitProperty_CurrentDevice,
    kAudioOutputUnitProperty_EnableIO, kAudioOutputUnitProperty_SetInputCallback,
    kAudioUnitManufacturer_Apple, kAudioUnitProperty_SetRenderCallback,
    kAudioUnitProperty_StreamFormat, kAudioUnitScope_Global, kAudioUnitScope_Input,
    kAudioUnitScope_Output, kAudioUnitSubType_HALOutput, kAudioUnitType_Output,
};
use objc2_av_foundation::{AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertySelector, kAudioDevicePropertyModelUID,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyTransportType,
    kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE,
    kAudioDeviceTransportTypeBuiltIn, kAudioDeviceTransportTypeDisplayPort,
    kAudioDeviceTransportTypeHDMI, kAudioDeviceTransportTypePCI, kAudioDeviceTransportTypeUSB,
    kAudioDeviceTransportTypeUnknown, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyManufacturer, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectSystemObject,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};
use objc2_core_foundation::{CFRetained, CFString};

use super::microphone::{Input, Sink};
use super::playout::Feed;
use super::safety::{Descriptor, Endpoint, Hardware, SafeEndpoint, UsbIds, usb_id};

// The release is a program without an app bundle, so macOS finds in the program itself why it wants
// the microphone, without which it would end the program at the first recording.
embed_plist::embed_info_plist!("../../Info.plist");

/// The transports of sound hardware of this computer off USB.
const LOCAL_NOT_USB: [u32; 4] = [
    kAudioDeviceTransportTypeBuiltIn,
    kAudioDeviceTransportTypePCI,
    kAudioDeviceTransportTypeHDMI,
    kAudioDeviceTransportTypeDisplayPort,
];

/// The transports of physical Bluetooth audio devices.
const BLUETOOTH: [u32; 2] = [
    kAudioDeviceTransportTypeBluetooth,
    kAudioDeviceTransportTypeBluetoothLE,
];

/// The frames per second the output unit is fed, which it converts to the device's own.
const RATE: u32 = 48_000;

/// The channels the output unit is fed, which it maps onto the device's first two.
const CHANNELS: u32 = 2;

/// The unit's part that plays, and the one that records.
const OUTPUT: AudioUnitElement = 0;
const INPUT: AudioUnitElement = 1;

/// A device, by its Core Audio ID.
pub type EndpointKey = AudioObjectID;

/// Core Audio, which needs no connection.
pub struct System;

impl System {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "every platform shares this signature, and on Linux connecting can fail"
    )]
    pub fn connect() -> eyre::Result<Self> {
        Ok(Self)
    }

    /// Returns the default output, with the sound hardware of this computer it plays on.
    #[expect(
        clippy::unused_self,
        reason = "every platform shares this signature, and on Linux the connection asks the \
                  sound server"
    )]
    pub fn default_output(&self) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
        default(kAudioHardwarePropertyDefaultOutputDevice, |_| Some(RATE))
    }

    /// Returns the default microphone, with the sound hardware of this computer it belongs to.
    #[expect(
        clippy::unused_self,
        reason = "every platform shares this signature, and on Linux the connection asks the \
                  sound server"
    )]
    pub fn default_microphone(&self) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
        // The unit does not convert the rate of a recording.
        default(kAudioHardwarePropertyDefaultInputDevice, nominal_rate)
    }

    /// Plays `feed` on `endpoint`, pinned to its device.
    ///
    /// # Errors
    ///
    /// Fails, closing the unit, when it plays on another device.
    #[expect(
        clippy::unused_self,
        reason = "every platform shares this signature, and on Linux the connection opens it"
    )]
    pub fn open(&self, endpoint: &SafeEndpoint<EndpointKey>, feed: Feed) -> eyre::Result<Stream> {
        let device = endpoint.endpoint().key;
        let unit = new_unit()?;
        // From here on the stream owns the unit, so a failure disposes of it.
        let mut stream = Running { unit, state: None };
        // SAFETY: each property is set to a value of the type it holds.
        unsafe {
            check(
                set_property(
                    unit,
                    kAudioOutputUnitProperty_CurrentDevice,
                    kAudioUnitScope_Global,
                    OUTPUT,
                    &device,
                ),
                "pinning the output unit to the device",
            )?;
            check(
                set_property(
                    unit,
                    kAudioUnitProperty_StreamFormat,
                    kAudioUnitScope_Input,
                    OUTPUT,
                    &format(RATE, CHANNELS),
                ),
                "setting the output unit's format",
            )?;
        }
        let render = NonNull::from(Box::leak(Box::new(feed)));
        stream.state = Some(render);
        let callback = AURenderCallbackStruct {
            inputProc: Some(render_callback),
            inputProcRefCon: render.as_ptr().cast(),
        };
        // SAFETY: the callback's state lives until the unit is disposed of, after which no
        // callback runs; the unit was created above.
        unsafe {
            check(
                set_property(
                    unit,
                    kAudioUnitProperty_SetRenderCallback,
                    kAudioUnitScope_Input,
                    OUTPUT,
                    &callback,
                ),
                "setting the output unit's callback",
            )?;
            check(AudioUnitInitialize(unit), "initializing the output unit")?;
            check(AudioOutputUnitStart(unit), "starting the output unit")?;
        }
        ensure_on(unit, device)?;
        Ok(stream)
    }

    /// Prepares to record the first channel of `microphone` into `sink`, pinned to its device.
    ///
    /// # Errors
    ///
    /// Fails, closing the unit, when it is on another device.
    #[expect(
        clippy::unused_self,
        reason = "every platform shares this signature, and on Linux the connection opens it"
    )]
    pub fn record(
        self,
        microphone: &SafeEndpoint<EndpointKey>,
        sink: Sink,
    ) -> eyre::Result<Recording> {
        let Endpoint {
            key: device, rate, ..
        } = microphone.endpoint();
        let unit = new_unit()?;
        // From here on the recording owns the unit, so a failure disposes of it.
        let mut recording = Running { unit, state: None };
        let recorder = NonNull::from(Box::leak(Box::new(Recorder {
            unit,
            rate: *rate,
            sink,
        })));
        recording.state = Some(recorder);
        let callback = AURenderCallbackStruct {
            inputProc: Some(input_callback),
            inputProcRefCon: recorder.as_ptr().cast(),
        };
        let (global, output) = (kAudioUnitScope_Global, kAudioUnitScope_Output);
        // SAFETY: each property is set to a value of the type it holds, on the unit created above.
        // The callback's state lives until the unit is disposed of, after which no callback runs.
        unsafe {
            let switch = kAudioOutputUnitProperty_EnableIO;
            check(
                set_property(unit, switch, kAudioUnitScope_Input, INPUT, &1_u32),
                "turning the unit's input on",
            )?;
            check(
                set_property(unit, switch, output, OUTPUT, &0_u32),
                "turning the unit's output off",
            )?;
            let pinned = kAudioOutputUnitProperty_CurrentDevice;
            check(
                set_property(unit, pinned, global, OUTPUT, device),
                "pinning the unit to the microphone",
            )?;
            let stream_format = kAudioUnitProperty_StreamFormat;
            check(
                set_property(unit, stream_format, output, INPUT, &format(*rate, 1)),
                "setting the recording's format",
            )?;
            let called = kAudioOutputUnitProperty_SetInputCallback;
            check(
                set_property(unit, called, global, OUTPUT, &callback),
                "setting the unit's input callback",
            )?;
            check(AudioUnitInitialize(unit), "initializing the unit")?;
        }
        ensure_on(unit, *device)?;
        Ok(recording)
    }
}

/// Lets the user decide whether the app may use a microphone.
///
/// macOS asks once and remembers the answer.
/// Without the permission, it would hand over silence.
pub async fn permission() -> eyre::Result<()> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    ask_for_permission(answer)?;
    eyre::ensure!(
        answered.await?,
        "macOS does not let this app use it, which you can change in the system's settings, under \
         Privacy & Security"
    );
    Ok(())
}

fn ask_for_permission(answer: tokio::sync::oneshot::Sender<bool>) -> eyre::Result<()> {
    // SAFETY: the constant is set once the framework is loaded, which it is with the program.
    let audio = unsafe { AVMediaTypeAudio }.ok_or_eyre("macOS knows no microphone")?;
    let answer = Cell::new(Some(answer));
    let answer = RcBlock::new(move |granted: Bool| {
        if let Some(answer) = answer.take()
            && answer.send(granted.as_bool()).is_err()
        {
            tracing::debug!("nobody waits for the permission any more");
        }
    });
    // SAFETY: the media type is one of the two that the method takes, and the block is called once,
    // from one thread.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &answer) };
    Ok(())
}

/// Creates a HAL output unit, which records as well.
fn new_unit() -> eyre::Result<AudioUnit> {
    let description = AudioComponentDescription {
        componentType: kAudioUnitType_Output,
        componentSubType: kAudioUnitSubType_HALOutput,
        componentManufacturer: kAudioUnitManufacturer_Apple,
        componentFlags: 0,
        componentFlagsMask: 0,
    };
    // SAFETY: the description is valid for the call.
    let component = unsafe { AudioComponentFindNext(null_mut(), NonNull::from(&description)) };
    eyre::ensure!(!component.is_null(), "the system has no HAL output unit");
    let mut unit: AudioUnit = null_mut();
    // SAFETY: the component was found above, and `unit` is valid for the write.
    check(
        unsafe { AudioComponentInstanceNew(component, NonNull::from(&mut unit)) },
        "creating the output unit",
    )?;
    Ok(unit)
}

/// The format of interleaved samples in `f32`.
fn format(rate: u32, channels: u32) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: f64::from(rate),
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: channels * 4,
        mFramesPerPacket: 1,
        mBytesPerFrame: channels * 4,
        mChannelsPerFrame: channels,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

/// Fails unless `unit` is on `device`.
fn ensure_on(unit: AudioUnit, device: AudioObjectID) -> eyre::Result<()> {
    let mut current: AudioObjectID = 0;
    // SAFETY: the unit is a live one of its caller, and the property holds a device ID.
    check(
        unsafe {
            get_property(
                unit,
                kAudioOutputUnitProperty_CurrentDevice,
                kAudioUnitScope_Global,
                &mut current,
            )
        },
        "reading the unit's device",
    )?;
    eyre::ensure!(
        current == device,
        "the unit is on device {current} instead of device {device}"
    );
    Ok(())
}

/// A running unit, which stops when dropped.
pub struct Running<State> {
    unit: AudioUnit,
    /// What the unit's callback works with until the unit is disposed of.
    state: Option<NonNull<State>>,
}

/// A playback stream, which plays until dropped.
pub type Stream = Running<Feed>;

/// A recording, which holds its microphone until dropped.
pub type Recording = Running<Recorder>;

impl Input for Recording {
    fn start(&self) -> eyre::Result<()> {
        // SAFETY: this owns the unit, which was initialized.
        check(
            unsafe { AudioOutputUnitStart(self.unit) },
            "starting the unit",
        )
    }
}

impl<State> Drop for Running<State> {
    fn drop(&mut self) {
        // SAFETY: this owns the unit, and stopping and uninitializing one that never started
        // only fails; once it is disposed of, no callback runs, so the state, which was leaked
        // for it, can be taken back.
        unsafe {
            AudioOutputUnitStop(self.unit);
            AudioUnitUninitialize(self.unit);
            AudioComponentInstanceDispose(self.unit);
            if let Some(state) = self.state {
                drop(Box::from_raw(state.as_ptr()));
            }
        }
    }
}

/// What the callback of a recording works with.
pub struct Recorder {
    unit: AudioUnit,
    rate: u32,
    sink: Sink,
}

/// Hands what the unit has recorded to the sink it was registered with.
unsafe extern "C-unwind" fn input_callback(
    recorder: NonNull<c_void>,
    flags: NonNull<AudioUnitRenderActionFlags>,
    time: NonNull<AudioTimeStamp>,
    bus: u32,
    frames: u32,
    _data: *mut AudioBufferList,
) -> i32 {
    // SAFETY: the unit passes the recorder registered with the callback, which outlives it, from
    // one thread at a time.
    let recorder = unsafe { recorder.cast::<Recorder>().as_mut() };
    // Without memory of ours, the unit points to its own.
    let mut buffers = AudioBufferList {
        mNumberBuffers: 1,
        mBuffers: [AudioBuffer {
            mNumberChannels: 1,
            mDataByteSize: frames * 4,
            mData: null_mut(),
        }],
    };
    // SAFETY: the unit is the one that calls, with its own flags and time, and the list has one
    // buffer, as the format is interleaved.
    let status = unsafe {
        AudioUnitRender(
            recorder.unit,
            flags.as_ptr(),
            time,
            bus,
            frames,
            NonNull::from(&mut buffers),
        )
    };
    if status != 0 {
        let signs = &recorder.sink.signs;
        signs.fail(format_args!("Core Audio reports error {status}"));
        return status;
    }
    let [
        AudioBuffer {
            mDataByteSize,
            mData,
            ..
        },
    ] = buffers.mBuffers;
    let Some(samples) = NonNull::new(mData.cast::<f32>()) else {
        return 0;
    };
    let length = usize::try_from(mDataByteSize).unwrap_or(0) / size_of::<f32>();
    // SAFETY: the unit filled its buffer with `length` samples of the format set, which stay until
    // the next rendering.
    let samples = unsafe { std::slice::from_raw_parts(samples.as_ptr(), length) };
    recorder
        .sink
        .write(recorder.rate, None, samples.iter().copied());
    0
}

/// Fills the output unit's buffer from the feed it was registered with.
unsafe extern "C-unwind" fn render_callback(
    feed: NonNull<c_void>,
    _flags: NonNull<AudioUnitRenderActionFlags>,
    _time: NonNull<AudioTimeStamp>,
    _bus: u32,
    _frames: u32,
    data: *mut AudioBufferList,
) -> i32 {
    // SAFETY: the unit passes the feed registered with the callback, which outlives it,
    // from one thread at a time.
    let feed = unsafe { feed.cast::<Feed>().as_mut() };
    // SAFETY: the unit passes a buffer list valid for the call, of one buffer, as the
    // format is interleaved.
    let Some(AudioBufferList {
        mBuffers:
            [
                AudioBuffer {
                    mDataByteSize,
                    mData,
                    ..
                },
            ],
        ..
    }) = (unsafe { data.as_ref() })
    else {
        return 0;
    };
    let Some(samples) = NonNull::new(mData.cast::<MaybeUninit<f32>>()) else {
        return 0;
    };
    let length = usize::try_from(*mDataByteSize).unwrap_or(0) / size_of::<f32>();
    // SAFETY: the buffer has room for `length` samples of the format set, for this call
    // only; they need not be initialized, as the feed only writes each one.
    let samples = unsafe { std::slice::from_raw_parts_mut(samples.as_ptr(), length) };
    feed.fill(samples, CHANNELS as usize, MaybeUninit::new);
    0
}

/// Sets the property `id` of `unit`, of its `element` in `scope`, to `value`.
///
/// # Safety
///
/// `unit` must be a live unit, and `T` the type the property holds.
unsafe fn set_property<T>(
    unit: AudioUnit,
    id: AudioUnitPropertyID,
    scope: AudioUnitScope,
    element: AudioUnitElement,
    value: &T,
) -> i32 {
    let size = u32::try_from(size_of::<T>()).unwrap_or(0);
    // SAFETY: as the caller ensures, for a value of `size` bytes.
    unsafe { AudioUnitSetProperty(unit, id, scope, element, ptr::from_ref(value).cast(), size) }
}

/// Reads the property `id` of `unit` in `scope` into `value`.
///
/// # Safety
///
/// As for [`set_property`].
unsafe fn get_property<T>(
    unit: AudioUnit,
    id: AudioUnitPropertyID,
    scope: AudioUnitScope,
    value: &mut T,
) -> i32 {
    let mut size = u32::try_from(size_of::<T>()).unwrap_or(0);
    // SAFETY: as the caller ensures; the unit writes at most `size` bytes.
    unsafe {
        AudioUnitGetProperty(
            unit,
            id,
            scope,
            0,
            NonNull::from(value).cast(),
            NonNull::from(&mut size),
        )
    }
}

/// Turns a Core Audio status into an error naming what failed.
fn check(status: i32, what: &str) -> eyre::Result<()> {
    eyre::ensure!(status == 0, "{what} failed with status {status}");
    Ok(())
}

/// Decides whether an output of `transport` type other than USB is sound hardware of this
/// computer off USB or a Bluetooth device.
fn classify(transport: u32) -> Hardware {
    if LOCAL_NOT_USB.contains(&transport) {
        Hardware::LocalNotUsb
    } else if BLUETOOTH.contains(&transport) {
        Hardware::Bluetooth
    } else if transport == kAudioDeviceTransportTypeUnknown {
        Hardware::Unidentified("macOS does not say what it is attached to".into())
    } else {
        Hardware::Other(format!(
            "its transport is {:?}, such as AirPlay, an aggregate or a virtual device",
            String::from_utf8_lossy(&transport.to_be_bytes())
        ))
    }
}

/// Identifies a USB output by the vendor and product IDs its `model` UID ends in, as
/// `USB Audio:1d6b:0104`, which Apple's USB audio driver writes and Chromium reads, and by its
/// `manufacturer`.
fn classify_usb(model: Option<&str>, manufacturer: Option<String>) -> Hardware {
    let ids = model.and_then(|model| {
        let (rest, product) = model.rsplit_once(':')?;
        let (name, vendor) = rest.rsplit_once(':')?;
        let (vendor, product) = (usb_id(vendor)?, usb_id(product)?);
        (!name.is_empty()).then_some(UsbIds { vendor, product })
    });
    match ids {
        Some(ids) => Hardware::LocalUsb(Descriptor { ids, manufacturer }),
        None => Hardware::Unidentified(format!(
            "its USB model UID, {}, names no IDs",
            model.unwrap_or("missing")
        )),
    }
}

fn address(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// Returns the device that the system names in the property `selector`, with the sound hardware of
/// this computer it is and the rate that `rate` finds for it.
fn default(
    selector: AudioObjectPropertySelector,
    rate: impl Fn(AudioObjectID) -> Option<u32>,
) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
    let system = AudioObjectID::try_from(kAudioObjectSystemObject)?;
    let Some(device) = u32_property(system, selector).filter(|&device| device != 0) else {
        return Ok(None);
    };
    let transport = u32_property(device, kAudioDevicePropertyTransportType)
        .unwrap_or(kAudioDeviceTransportTypeUnknown);
    let hardware = if transport == kAudioDeviceTransportTypeUSB {
        classify_usb(
            string_property(device, kAudioDevicePropertyModelUID).as_deref(),
            string_property(device, kAudioObjectPropertyManufacturer),
        )
    } else {
        classify(transport)
    };
    let name = string_property(device, kAudioObjectPropertyName)
        .unwrap_or_else(|| format!("device {device}"));
    let rate = rate(device).ok_or_eyre("the device names no rate")?;
    Ok(Some(Endpoint {
        key: device,
        name,
        rate,
        hardware,
    }))
}

/// Reads a property of `object` whose value is a `u32`.
fn u32_property(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<u32> {
    let address = address(selector);
    let mut value = 0_u32;
    let mut size = u32::try_from(size_of::<u32>()).ok()?;
    // SAFETY: the address, size and value pointers are valid for the call, and Core Audio
    // writes at most `size` bytes, which it checks against the property's type.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    (status == 0).then_some(value)
}

/// Reads the rate that `device` runs at.
fn nominal_rate(device: AudioObjectID) -> Option<u32> {
    let address = address(kAudioDevicePropertyNominalSampleRate);
    let mut rate = 0.0_f64;
    let mut size = u32::try_from(size_of::<f64>()).ok()?;
    // SAFETY: as in `u32_property`, for a property whose value is an `f64`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut rate).cast::<c_void>(),
        )
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the rates of sound hardware are whole numbers far below u32's limit"
    )]
    let rate = rate as u32;
    Some(rate).filter(|&rate| status == 0 && rate > 0)
}

/// Reads a property of `object` whose value is a string.
fn string_property(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<String> {
    let address = address(selector);
    let mut value: *const CFString = null();
    let mut size = u32::try_from(size_of::<*const CFString>()).ok()?;
    // SAFETY: as in `u32_property`, for a property whose value is a `CFStringRef`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    let value = NonNull::new(value.cast_mut()).filter(|_| status == 0)?;
    // SAFETY: Core Audio returns the string retained, under the create rule, so it is
    // released once here.
    let string = unsafe { CFRetained::from_raw(value) };
    Some(string.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Built-in, PCI, HDMI and DisplayPort outputs are hardware off USB, Bluetooth transports are
    /// recognized separately, and aggregate or virtual ones are neither.
    #[test]
    fn only_local_transports_are_hardware_off_usb() {
        assert_that!(
            classify(kAudioDeviceTransportTypeBuiltIn),
            eq(&Hardware::LocalNotUsb)
        );
        assert_that!(
            classify(kAudioDeviceTransportTypeHDMI),
            eq(&Hardware::LocalNotUsb)
        );
        for transport in [
            kAudioDeviceTransportTypeBluetooth,
            kAudioDeviceTransportTypeBluetoothLE,
        ] {
            assert_that!(classify(transport), eq(&Hardware::Bluetooth));
        }
        for transport in [
            objc2_core_audio::kAudioDeviceTransportTypeAggregate,
            objc2_core_audio::kAudioDeviceTransportTypeVirtual,
        ] {
            assert_that!(
                classify(transport),
                matches_pattern!(Hardware::Other(anything()))
            );
        }
        assert_that!(
            classify(kAudioDeviceTransportTypeUnknown),
            matches_pattern!(Hardware::Unidentified(anything()))
        );
    }

    /// A USB output is the device whose IDs its model UID ends in, after a name that may hold a
    /// colon itself; a model UID without a name, or without four hex digits for each ID,
    /// identifies nothing.
    #[test]
    fn usb_outputs_are_the_device_their_model_uid_names() {
        for (model, vendor, product) in [
            ("USB Emulation Device:1d6b:0104", 0x1d6b, 0x0104),
            ("Desktop Speaker: Mk II:2717:5086", 0x2717, 0x5086),
            ("Headset:046D:0A44", 0x046d, 0x0a44),
        ] {
            assert_that!(
                classify_usb(Some(model), Some("Acme".into())),
                eq(&Hardware::LocalUsb(Descriptor {
                    ids: UsbIds { vendor, product },
                    manufacturer: Some("Acme".into()),
                })),
                "{model}"
            );
        }
        for model in [
            None,
            Some("Speaker"),
            Some("1d6b:0104"),
            Some(":1d6b:0104"),
            Some("Speaker:1d6b:104"),
            Some("Speaker:2717:+508"),
            Some("Speaker:2717:15086"),
        ] {
            assert_that!(
                classify_usb(model, None),
                matches_pattern!(Hardware::Unidentified(contains_substring("names no IDs"))),
                "{model:?}"
            );
        }
    }
}

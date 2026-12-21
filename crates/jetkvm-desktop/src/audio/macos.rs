//! Audio output on macOS, through a HAL output unit of Core Audio.
//!
//! The default output qualifies only by its transport type: built in, on PCI, or HDMI and
//! DisplayPort from the GPU, or USB, with the vendor and product IDs its model UID ends in.
//! The output unit is pinned to that device by its ID, so a later change of the default
//! cannot move it, and is checked to be on it once it plays.
//! It links only functions macOS has had since 10.6.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull, null, null_mut};

use color_eyre::eyre;
use objc2_audio_toolbox::{
    AURenderCallbackStruct, AudioComponentDescription, AudioComponentFindNext,
    AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
    AudioOutputUnitStop, AudioUnit, AudioUnitGetProperty, AudioUnitInitialize, AudioUnitPropertyID,
    AudioUnitRenderActionFlags, AudioUnitScope, AudioUnitSetProperty, AudioUnitUninitialize,
    kAudioOutputUnitProperty_CurrentDevice, kAudioUnitManufacturer_Apple,
    kAudioUnitProperty_SetRenderCallback, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Global,
    kAudioUnitScope_Input, kAudioUnitSubType_HALOutput, kAudioUnitType_Output,
};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertySelector, kAudioDevicePropertyModelUID, kAudioDevicePropertyTransportType,
    kAudioDeviceTransportTypeBuiltIn, kAudioDeviceTransportTypeDisplayPort,
    kAudioDeviceTransportTypeHDMI, kAudioDeviceTransportTypePCI, kAudioDeviceTransportTypeUSB,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyManufacturer, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectSystemObject,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};
use objc2_core_foundation::{CFRetained, CFString};

use super::playout::Feed;
use super::safety::{Descriptor, Endpoint, Hardware, SafeEndpoint, UsbIds, usb_id};

/// The transports of sound hardware of this computer off USB.
const LOCAL_NOT_USB: [u32; 4] = [
    kAudioDeviceTransportTypeBuiltIn,
    kAudioDeviceTransportTypePCI,
    kAudioDeviceTransportTypeHDMI,
    kAudioDeviceTransportTypeDisplayPort,
];

/// The frames per second the output unit is fed, which it converts to the device's own.
const RATE: u32 = 48_000;

/// The channels the output unit is fed, which it maps onto the device's first two.
const CHANNELS: u32 = 2;

/// An output device, by its Core Audio ID.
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
        let system = AudioObjectID::try_from(kAudioObjectSystemObject)?;
        let Some(device) = u32_property(system, kAudioHardwarePropertyDefaultOutputDevice)
            .filter(|&device| device != 0)
        else {
            return Ok(None);
        };
        let transport = u32_property(device, kAudioDevicePropertyTransportType).unwrap_or(0);
        let hardware = if transport == kAudioDeviceTransportTypeUSB {
            classify_usb(
                string_property(device, kAudioDevicePropertyModelUID).as_deref(),
                string_property(device, kAudioObjectPropertyManufacturer),
            )
        } else {
            classify(transport)
        };
        Ok(Some(Endpoint {
            key: device,
            name: string_property(device, kAudioObjectPropertyName)
                .unwrap_or_else(|| format!("device {device}")),
            rate: RATE,
            hardware,
        }))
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
        // From here on the stream owns the unit, so a failure disposes of it.
        let mut stream = Stream { unit, render: None };
        // SAFETY: each property is set to a value of the type it holds.
        unsafe {
            check(
                set_property(
                    unit,
                    kAudioOutputUnitProperty_CurrentDevice,
                    kAudioUnitScope_Global,
                    &device,
                ),
                "pinning the output unit to the device",
            )?;
            let format = AudioStreamBasicDescription {
                mSampleRate: f64::from(RATE),
                mFormatID: kAudioFormatLinearPCM,
                mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
                mBytesPerPacket: CHANNELS * 4,
                mFramesPerPacket: 1,
                mBytesPerFrame: CHANNELS * 4,
                mChannelsPerFrame: CHANNELS,
                mBitsPerChannel: 32,
                mReserved: 0,
            };
            check(
                set_property(
                    unit,
                    kAudioUnitProperty_StreamFormat,
                    kAudioUnitScope_Input,
                    &format,
                ),
                "setting the output unit's format",
            )?;
        }
        let render = NonNull::from(Box::leak(Box::new(feed)));
        stream.render = Some(render);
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
                    &callback,
                ),
                "setting the output unit's callback",
            )?;
            check(AudioUnitInitialize(unit), "initializing the output unit")?;
            check(AudioOutputUnitStart(unit), "starting the output unit")?;
        }
        let mut current: AudioObjectID = 0;
        // SAFETY: the property holds a device ID.
        check(
            unsafe {
                get_property(
                    unit,
                    kAudioOutputUnitProperty_CurrentDevice,
                    kAudioUnitScope_Global,
                    &mut current,
                )
            },
            "reading the output unit's device",
        )?;
        eyre::ensure!(
            current == device,
            "the output unit plays on device {current} instead of device {device}"
        );
        Ok(stream)
    }
}

/// A playing output unit, which stops when dropped.
pub struct Stream {
    unit: AudioUnit,
    /// The callback's feed, which the unit uses until it is disposed of.
    render: Option<NonNull<Feed>>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the stream owns the unit, and stopping and uninitializing one that never
        // started only fails; once it is disposed of, no callback runs, so the feed, which
        // was leaked for it, can be taken back.
        unsafe {
            AudioOutputUnitStop(self.unit);
            AudioUnitUninitialize(self.unit);
            AudioComponentInstanceDispose(self.unit);
            if let Some(render) = self.render {
                drop(Box::from_raw(render.as_ptr()));
            }
        }
    }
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

/// Sets the property `id` of `unit` in `scope` to `value`.
///
/// # Safety
///
/// `unit` must be a live unit, and `T` the type the property holds.
unsafe fn set_property<T>(
    unit: AudioUnit,
    id: AudioUnitPropertyID,
    scope: AudioUnitScope,
    value: &T,
) -> i32 {
    let size = u32::try_from(size_of::<T>()).unwrap_or(0);
    // SAFETY: as the caller ensures, for a value of `size` bytes.
    unsafe { AudioUnitSetProperty(unit, id, scope, 0, ptr::from_ref(value).cast(), size) }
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
/// computer off USB.
fn classify(transport: u32) -> Hardware {
    if LOCAL_NOT_USB.contains(&transport) {
        Hardware::LocalNotUsb
    } else {
        Hardware::Other(format!(
            "its transport is {:?}, such as Bluetooth, AirPlay, an aggregate or a virtual device",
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
        None => Hardware::Other(format!(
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

    /// Built-in, PCI, HDMI and DisplayPort outputs are hardware off USB; Bluetooth, aggregate
    /// and virtual ones are not.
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
            objc2_core_audio::kAudioDeviceTransportTypeBluetooth,
            objc2_core_audio::kAudioDeviceTransportTypeAggregate,
            objc2_core_audio::kAudioDeviceTransportTypeVirtual,
            0,
        ] {
            assert_that!(
                classify(transport),
                matches_pattern!(Hardware::Other(anything()))
            );
        }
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
                matches_pattern!(Hardware::Other(contains_substring("names no IDs"))),
                "{model:?}"
            );
        }
    }
}

//! Has `wgpu` wait for its own queue where it would wait for the whole device.
//!
//! Before `wgpu` releases a swapchain, as when a window's size changes, it calls
//! `vkDeviceWaitIdle`, so that the GPU has finished all work submitted on it.
//! That also waits for the decoder's queues, and Vulkan allows it only while no other thread
//! submits to any queue.
//! The decoder would have to stand still for as long as `wgpu` works on the swapchain, which
//! on X11 takes dozens of round trips to the display server.
//! `wgpu` submits and presents on one queue only, so waiting for that one tells it as much.
//!
//! The wait belongs in `wgpu`, which knows its queue; this module can go once it waits so.

use std::collections::BTreeMap;

use ash::vk;
use parking_lot::Mutex;

use super::queues::WGPU_FAMILY;

/// `wgpu`'s queue on a device, and the device's function that waits for a queue.
#[derive(Clone, Copy)]
struct OwnQueue {
    queue: vk::Queue,
    wait_idle: vk::PFN_vkQueueWaitIdle,
}

/// `wgpu`'s queue on each shared device, as Vulkan passes [`wait_for_own_queue`] nothing but
/// the device.
static OWN_QUEUES: Mutex<BTreeMap<vk::Device, OwnQueue>> = Mutex::new(BTreeMap::new());

/// Returns `device` with its `vkDeviceWaitIdle` replaced, to hand over to `wgpu`.
///
/// # Safety
///
/// `device` must be a live device with a queue in [`WGPU_FAMILY`], the first of which only
/// `wgpu` uses.
pub(super) unsafe fn wait_for_own_queue_only(device: &ash::Device) -> ash::Device {
    let mut functions = device.fp_v1_0().clone();
    let own = OwnQueue {
        // SAFETY: the caller passes a live device that has this queue.
        queue: unsafe { device.get_device_queue(WGPU_FAMILY, 0) },
        wait_idle: functions.queue_wait_idle,
    };
    // A new device can have the handle of one that is gone, whose queue this replaces.
    OWN_QUEUES.lock().insert(device.handle(), own);
    functions.device_wait_idle = wait_for_own_queue;
    ash::Device::from_parts_1_3(
        device.handle(),
        functions,
        device.fp_v1_1().clone(),
        device.fp_v1_2().clone(),
        device.fp_v1_3().clone(),
    )
}

/// Stands in for `vkDeviceWaitIdle`, with its contract for `wgpu`'s queue alone.
unsafe extern "system" fn wait_for_own_queue(device: vk::Device) -> vk::Result {
    let own = OWN_QUEUES.lock().get(&device).copied();
    own.map_or(vk::Result::ERROR_UNKNOWN, |own| {
        // SAFETY: `wgpu` calls this for a live device it was handed, on which nothing else
        // uses its queue, and `vkDeviceWaitIdle` already asks it not to use the queue
        // meanwhile.
        unsafe { (own.wait_idle)(own.queue) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle as _;
    use googletest::prelude::*;

    /// A device whose queue handles tell their device, family and index apart, and whose
    /// waits answer with the queue they were for.
    fn stand_in(handle: u64) -> ash::Device {
        unsafe extern "system" fn get_device_queue(
            device: vk::Device,
            family: u32,
            index: u32,
            queue: *mut vk::Queue,
        ) {
            let handle = device.as_raw() * 100 + u64::from(family) * 10 + u64::from(index) + 1;
            // SAFETY: `ash` passes a queue of its own to write to.
            unsafe { queue.write(vk::Queue::from_raw(handle)) };
        }
        unsafe extern "system" fn queue_wait_idle(queue: vk::Queue) -> vk::Result {
            vk::Result::from_raw(i32::try_from(queue.as_raw()).unwrap_or(-1))
        }
        let mut functions = ash::DeviceFnV1_0::load(|_| std::ptr::null());
        functions.get_device_queue = get_device_queue;
        functions.queue_wait_idle = queue_wait_idle;
        ash::Device::from_parts_1_3(
            vk::Device::from_raw(handle),
            functions,
            ash::DeviceFnV1_1::load(|_| std::ptr::null()),
            ash::DeviceFnV1_2::load(|_| std::ptr::null()),
            ash::DeviceFnV1_3::load(|_| std::ptr::null()),
        )
    }

    /// Waiting for a device waits for the queue `wgpu` uses on that device, and for no other.
    #[cfg_attr(miri, ignore = "the stand-ins' handles are numbers, not pointers")]
    #[test]
    fn waiting_for_a_device_waits_for_its_wgpu_queue() {
        // SAFETY: the stand-ins have every queue, and nothing uses them.
        let (first, second) = unsafe {
            (
                wait_for_own_queue_only(&stand_in(1)),
                wait_for_own_queue_only(&stand_in(2)),
            )
        };
        let wait = |device: &ash::Device| {
            // SAFETY: the stand-ins' functions touch no memory but what they are passed.
            unsafe { (device.fp_v1_0().device_wait_idle)(device.handle()) }.as_raw()
        };
        assert_that!((wait(&first), wait(&second)), eq((101, 201)));
    }
}

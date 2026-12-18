//! Which queues the shared device creates, and whether `wgpu` or FFmpeg owns each.
//!
//! One plan feeds both the device's `VkDeviceQueueCreateInfo`s and FFmpeg's queue family
//! table, so the two can never disagree.
//! `wgpu` renders on queue 0 of family 0.
//! FFmpeg decodes, and prepares new frames with compute and transfer work, on one queue of
//! each family it needs, all outside family 0, so no queue handle has two owners.

use ash::vk;

/// What a queue family can do, as the device reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FamilyCaps {
    pub(super) index: u32,
    pub(super) flags: vk::QueueFlags,
    /// The video codec operations of a video family; empty for others.
    pub(super) video_ops: vk::VideoCodecOperationFlagsKHR,
}

/// Who submits to a planned family's one queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Owner {
    /// FFmpeg, for decoding or for preparing frames.
    Ffmpeg,
    /// `wgpu`, which renders, presents and copies pictures on it.
    Wgpu,
}

/// A queue family the device creates one queue on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlannedFamily {
    pub(super) caps: FamilyCaps,
    pub(super) owner: Owner,
}

/// The queues of the shared device.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct QueuePlan {
    /// Every family the device creates a queue on, in FFmpeg's order of preference.
    ///
    /// FFmpeg takes, for each purpose, the first family that can serve it, and shares its
    /// frames with every listed family.
    /// The graphics family comes last, listed only so the render thread may read FFmpeg's
    /// frames.
    pub(super) families: Vec<PlannedFamily>,
    /// The family FFmpeg decodes on.
    pub(super) decode: u32,
    /// The family FFmpeg runs compute work on.
    pub(super) compute: u32,
    /// The family FFmpeg runs transfers on.
    pub(super) transfer: u32,
}

/// The queue family the device lacks to run FFmpeg's queues beside `wgpu`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum MissingFamily {
    /// Family 0, where `wgpu` renders, has no graphics capability.
    #[error("queue family 0 cannot render")]
    Graphics,
    /// No family decodes any of the wanted codecs.
    #[error("no queue family decodes H.264 or H.265")]
    Decode,
    /// Only family 0, which `wgpu` owns, runs compute work.
    #[error("only wgpu's queue family runs compute work")]
    Compute,
    /// Only family 0, which `wgpu` owns, runs transfers.
    #[error("only wgpu's queue family runs transfers")]
    Transfer,
}

impl QueuePlan {
    /// Plans the queues for a device with `families`, decoding any of `codec_ops`.
    pub(super) fn new(
        families: &[FamilyCaps],
        codec_ops: vk::VideoCodecOperationFlagsKHR,
    ) -> Result<Self, MissingFamily> {
        let graphics = families
            .first()
            .filter(|family| family.index == 0 && family.flags.contains(vk::QueueFlags::GRAPHICS))
            .ok_or(MissingFamily::Graphics)?;
        let candidates = families.iter().filter(|family| family.index != 0);
        let first_with = |flag: vk::QueueFlags| {
            candidates
                .clone()
                .find(|family| family.flags.contains(flag))
                .map(|family| family.index)
        };

        // FFmpeg looks for a decode family per codec, so each wanted codec gets one.
        let mut decode_families: Vec<u32> = Vec::new();
        for op in [
            vk::VideoCodecOperationFlagsKHR::DECODE_H265,
            vk::VideoCodecOperationFlagsKHR::DECODE_H264,
        ] {
            let decoding = candidates.clone().find(|family| {
                codec_ops.contains(op)
                    && family.flags.contains(vk::QueueFlags::VIDEO_DECODE_KHR)
                    && family.video_ops.contains(op)
            });
            if let Some(family) = decoding
                && !decode_families.contains(&family.index)
            {
                decode_families.push(family.index);
            }
        }
        let &decode = decode_families.first().ok_or(MissingFamily::Decode)?;
        let compute = first_with(vk::QueueFlags::COMPUTE).ok_or(MissingFamily::Compute)?;
        let transfer = first_with(vk::QueueFlags::TRANSFER).ok_or(MissingFamily::Transfer)?;

        let used =
            |index: u32| decode_families.contains(&index) || index == compute || index == transfer;
        let families = candidates
            .filter(|family| used(family.index))
            .map(|&caps| PlannedFamily {
                caps,
                owner: Owner::Ffmpeg,
            })
            .chain([PlannedFamily {
                caps: *graphics,
                owner: Owner::Wgpu,
            }])
            .collect();
        Ok(Self {
            families,
            decode,
            compute,
            transfer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn family(
        index: u32,
        flags: vk::QueueFlags,
        video_ops: vk::VideoCodecOperationFlagsKHR,
    ) -> FamilyCaps {
        FamilyCaps {
            index,
            flags,
            video_ops,
        }
    }

    const GRAPHICS: vk::QueueFlags = vk::QueueFlags::from_raw(
        vk::QueueFlags::GRAPHICS.as_raw()
            | vk::QueueFlags::COMPUTE.as_raw()
            | vk::QueueFlags::TRANSFER.as_raw(),
    );
    const COMPUTE: vk::QueueFlags = vk::QueueFlags::from_raw(
        vk::QueueFlags::COMPUTE.as_raw() | vk::QueueFlags::TRANSFER.as_raw(),
    );
    const BOTH_CODECS: vk::VideoCodecOperationFlagsKHR = vk::VideoCodecOperationFlagsKHR::from_raw(
        vk::VideoCodecOperationFlagsKHR::DECODE_H264.as_raw()
            | vk::VideoCodecOperationFlagsKHR::DECODE_H265.as_raw(),
    );
    const NONE: vk::VideoCodecOperationFlagsKHR = vk::VideoCodecOperationFlagsKHR::empty();

    /// With dedicated transfer, compute and video families, as NVIDIA GPUs have, FFmpeg
    /// gets one queue of each, and the graphics family is listed last with its full
    /// capabilities for `wgpu`.
    #[test]
    fn dedicated_families_go_to_ffmpeg_and_family_zero_to_wgpu() -> googletest::Result<()> {
        let graphics = family(0, GRAPHICS, NONE);
        let transfer = family(1, vk::QueueFlags::TRANSFER, NONE);
        let compute = family(2, COMPUTE, NONE);
        let decode = family(
            3,
            vk::QueueFlags::VIDEO_DECODE_KHR | vk::QueueFlags::TRANSFER,
            BOTH_CODECS,
        );
        let encode = family(4, vk::QueueFlags::VIDEO_ENCODE_KHR, NONE);
        let plan = QueuePlan::new(&[graphics, transfer, compute, decode, encode], BOTH_CODECS)?;

        // The encode family is not created; FFmpeg's picks come before wgpu's family.
        let ffmpeg = |caps| PlannedFamily {
            caps,
            owner: Owner::Ffmpeg,
        };
        assert_that!(
            plan,
            eq(&QueuePlan {
                families: vec![
                    ffmpeg(transfer),
                    ffmpeg(compute),
                    ffmpeg(decode),
                    PlannedFamily {
                        caps: graphics,
                        owner: Owner::Wgpu,
                    },
                ],
                decode: 3,
                compute: 2,
                transfer: 1,
            })
        );
        Ok(())
    }

    /// A graphics family with a single queue, as on AMD GPUs, still decodes: FFmpeg's
    /// compute and transfer work runs on the compute family.
    #[test]
    fn a_single_graphics_queue_leaves_ffmpeg_the_compute_family() -> googletest::Result<()> {
        let plan = QueuePlan::new(
            &[
                family(0, GRAPHICS, NONE),
                family(1, COMPUTE, NONE),
                family(
                    2,
                    vk::QueueFlags::VIDEO_DECODE_KHR,
                    vk::VideoCodecOperationFlagsKHR::DECODE_H265,
                ),
            ],
            BOTH_CODECS,
        )?;
        assert_that!((plan.decode, plan.compute, plan.transfer), eq((2, 1, 1)));
        let owners: Vec<(u32, Owner)> = plan
            .families
            .iter()
            .map(|planned| (planned.caps.index, planned.owner))
            .collect();
        assert_that!(
            owners,
            eq(&vec![
                (1, Owner::Ffmpeg),
                (2, Owner::Ffmpeg),
                (0, Owner::Wgpu)
            ])
        );
        Ok(())
    }

    /// A device whose only compute family is wgpu's would have FFmpeg submit to wgpu's
    /// queue, so it gets no plan; neither does one without a decode family for the
    /// wanted codecs.
    #[test]
    fn devices_without_separate_queues_get_no_plan() {
        let decode_h265 = family(
            1,
            vk::QueueFlags::VIDEO_DECODE_KHR,
            vk::VideoCodecOperationFlagsKHR::DECODE_H265,
        );
        assert_that!(
            QueuePlan::new(&[family(0, GRAPHICS, NONE), decode_h265], BOTH_CODECS),
            err(eq(&MissingFamily::Compute))
        );
        assert_that!(
            QueuePlan::new(
                &[
                    family(0, GRAPHICS, NONE),
                    family(1, COMPUTE, NONE),
                    decode_h265,
                ],
                vk::VideoCodecOperationFlagsKHR::DECODE_H264,
            ),
            err(eq(&MissingFamily::Decode))
        );
    }
}

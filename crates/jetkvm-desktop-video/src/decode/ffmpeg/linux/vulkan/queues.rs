//! Which queues the shared device creates besides `wgpu`'s, and which codecs they decode.
//!
//! One plan feeds both the device's `VkDeviceQueueCreateInfo`s and FFmpeg's queue family
//! table, so the two can never disagree.
//! `wgpu` renders on queue 0 of family 0.
//! The decoder thread decodes, prepares new frames, and copies pictures out, through FFmpeg
//! and on its own, on one queue of each family it needs, all outside family 0, so no queue
//! handle has two owners.

use ash::vk;

use crate::frame::Codec;

/// The family `wgpu` renders and presents on, on its queue 0.
pub(super) const WGPU_FAMILY: u32 = 0;

/// What a queue family can do, as the device reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FamilyCaps {
    pub(super) index: u32,
    pub(super) flags: vk::QueueFlags,
    /// The video codec operations of a video family; empty for others.
    pub(super) video_ops: vk::VideoCodecOperationFlagsKHR,
}

/// The decoder thread's queues on the shared device.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct QueuePlan {
    /// Every family the decoder thread gets one queue of, in FFmpeg's order of preference.
    ///
    /// FFmpeg takes, for each purpose, the first family that can serve it, and shares its
    /// frames with every listed family.
    pub(super) families: Vec<FamilyCaps>,
    /// The family FFmpeg decodes on.
    pub(super) decode: u32,
    /// The family FFmpeg runs compute work on, and the decoder thread copies pictures on.
    pub(super) compute: u32,
    /// The family FFmpeg runs transfers on.
    pub(super) transfer: u32,
    /// The codecs one of the families decodes.
    codecs: vk::VideoCodecOperationFlagsKHR,
}

/// The queue family the device lacks to run the decoder's queues beside `wgpu`'s.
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
        families
            .first()
            .filter(|family| {
                family.index == WGPU_FAMILY && family.flags.contains(vk::QueueFlags::GRAPHICS)
            })
            .ok_or(MissingFamily::Graphics)?;
        let candidates = families.iter().filter(|family| family.index != WGPU_FAMILY);
        let first_with = |flag: vk::QueueFlags| {
            candidates
                .clone()
                .find(|family| family.flags.contains(flag))
                .map(|family| family.index)
        };

        // FFmpeg looks for a decode family per codec, so each wanted codec gets one.
        let mut decode_families: Vec<u32> = Vec::new();
        let mut codecs = vk::VideoCodecOperationFlagsKHR::empty();
        for op in [
            vk::VideoCodecOperationFlagsKHR::DECODE_H265,
            vk::VideoCodecOperationFlagsKHR::DECODE_H264,
        ] {
            let decoding = candidates.clone().find(|family| {
                codec_ops.contains(op)
                    && family.flags.contains(vk::QueueFlags::VIDEO_DECODE_KHR)
                    && family.video_ops.contains(op)
            });
            if let Some(family) = decoding {
                codecs |= op;
                if !decode_families.contains(&family.index) {
                    decode_families.push(family.index);
                }
            }
        }
        let &decode = decode_families.first().ok_or(MissingFamily::Decode)?;
        let compute = first_with(vk::QueueFlags::COMPUTE).ok_or(MissingFamily::Compute)?;
        let transfer = first_with(vk::QueueFlags::TRANSFER).ok_or(MissingFamily::Transfer)?;

        let used =
            |index: u32| decode_families.contains(&index) || index == compute || index == transfer;
        let families = candidates
            .filter(|family| used(family.index))
            .copied()
            .collect();
        Ok(Self {
            families,
            decode,
            compute,
            transfer,
            codecs,
        })
    }

    /// Whether one of the families decodes `codec`, without which FFmpeg cannot open a
    /// decoder for it.
    pub(super) fn decodes(&self, codec: Codec) -> bool {
        self.codecs.contains(match codec {
            Codec::H264 => vk::VideoCodecOperationFlagsKHR::DECODE_H264,
            Codec::H265 => vk::VideoCodecOperationFlagsKHR::DECODE_H265,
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

    /// With dedicated transfer, compute and video families, as NVIDIA GPUs have, the
    /// decoder gets one queue of each, and the graphics family stays `wgpu`'s alone.
    #[test]
    fn dedicated_families_go_to_the_decoder() -> googletest::Result<()> {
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

        // Neither the encode family nor wgpu's is listed for FFmpeg.
        assert_that!(
            plan,
            eq(&QueuePlan {
                families: vec![transfer, compute, decode],
                decode: 3,
                compute: 2,
                transfer: 1,
                codecs: BOTH_CODECS,
            })
        );
        Ok(())
    }

    /// A graphics family with a single queue, as on AMD GPUs, still decodes: the decoder's
    /// compute and transfer work runs on the compute family, and only the codec a family
    /// decodes counts as decodable.
    #[test]
    fn a_single_graphics_queue_leaves_the_decoder_the_compute_family() -> googletest::Result<()> {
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
        let indices: Vec<u32> = plan.families.iter().map(|family| family.index).collect();
        assert_that!(indices, eq(&vec![1, 2]));
        assert_that!(
            (plan.decodes(Codec::H265), plan.decodes(Codec::H264)),
            eq((true, false))
        );
        Ok(())
    }

    /// A device whose only compute family is wgpu's would have the decoder submit to
    /// wgpu's queue, so it gets no plan; neither does one without a decode family for the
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

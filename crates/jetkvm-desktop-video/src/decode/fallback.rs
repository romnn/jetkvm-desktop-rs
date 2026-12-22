//! Which backend decodes a stream, the decoder open on it, and when the next backend takes
//! over: the one owner of failover, which the FFmpeg and macOS decoders share.
//!
//! Neither the timing nor the code of a decoder's error says whose fault it is, so only
//! progress decides: a backend that keeps failing to get past the picture it restarted at
//! gives way to the next one, and the last one never gives way to a failure.
//! See [ADR 11](../../../../adr/0011-software-decoding-is-the-last-backend.md).

use crate::decode::annex_b::PictureKind;

/// How many failed restarts in a row a backend gets before the next one takes over.
const MAX_FAILED_RESTARTS: u32 = 3;

/// The backends of a stream in the order they are tried, and the decoder open on one.
///
/// A decoder never spans a gap in the stream: a loss, a skipped picture or a new sequence
/// ends its run, and the next picture decoding can start at opens a fresh decoder.
pub(crate) struct Fallback<B, D> {
    backends: Vec<B>,
    /// The index of the backend decoders open on; past the last once every backend proved
    /// unable to take the stream.
    current: usize,
    /// The decoder opened last, while it decodes or holds a picture to hand out.
    run: Option<Run<D>>,
    /// The restarts on the current backend that failed since it last made progress.
    failed_restarts: u32,
    /// The tag of the random-access picture decoding last restarted at, whose own picture
    /// is no progress.
    started_at: Option<u64>,
    /// The sequence parameter set of the active sequence, whose change starts over at the
    /// first backend.
    sequence: Option<Vec<u8>>,
}

/// A decoder and the backend it was opened on.
struct Run<D> {
    decoder: D,
    backend: usize,
    /// Whether it still decodes, rather than only holding a picture it completed before a
    /// gap, whose hand-out counts against no backend.
    live: bool,
    /// Whether no trailing picture followed the random-access picture it started at yet,
    /// so RASL pictures, whose references it never had, are skipped.
    leading: bool,
}

/// A backend and a decoder open on it, both borrowed.
pub(crate) struct Active<B, D> {
    pub(crate) backend: B,
    pub(crate) decoder: D,
}

impl<B, D> Fallback<B, D> {
    /// Starts at the first of `backends`, which are tried in their order; the last is the
    /// floor that only an incompatible stream gets past.
    pub(crate) fn new(backends: Vec<B>) -> Self {
        Self {
            backends,
            current: 0,
            run: None,
            failed_restarts: 0,
            started_at: None,
            sequence: None,
        }
    }

    /// Returns the backend the next decoder opens on, or `None` once no backend takes the
    /// stream.
    pub(crate) fn backend(&self) -> Option<&B> {
        self.backends.get(self.current)
    }

    /// Whether every backend proved unable to take the stream's configuration.
    pub(crate) fn exhausted(&self) -> bool {
        self.backend().is_none()
    }

    /// Whether a decoder takes pictures, rather than waiting for a picture decoding can
    /// start at to open one.
    pub(crate) fn is_open(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.live)
    }

    /// Returns the decoder opened last with its backend, whether it still decodes or only
    /// holds a picture.
    pub(crate) fn active(&self) -> Option<Active<&B, &D>> {
        let Run {
            decoder, backend, ..
        } = self.run.as_ref()?;
        let backend = self.backends.get(*backend)?;
        Some(Active { backend, decoder })
    }

    /// Returns the decoder that takes pictures with its backend, to decode with them.
    pub(crate) fn active_mut(&mut self) -> Option<Active<&mut B, &mut D>> {
        let Run {
            decoder,
            backend,
            live: true,
            ..
        } = self.run.as_mut()?
        else {
            return None;
        };
        let backend = self.backends.get_mut(*backend)?;
        Some(Active { backend, decoder })
    }

    /// Returns the decoder opened last with its backend, to hand its picture out.
    pub(crate) fn hand_out(&mut self) -> Option<Active<&mut B, &mut D>> {
        let Run {
            decoder, backend, ..
        } = self.run.as_mut()?;
        let backend = self.backends.get_mut(*backend)?;
        Some(Active { backend, decoder })
    }

    /// Takes `decoder`, just opened on the current backend at the random-access picture
    /// tagged `tag`, which its own picture is no progress past.
    pub(crate) fn install(&mut self, decoder: D, tag: u64) {
        self.run = Some(Run {
            decoder,
            backend: self.current,
            live: true,
            leading: true,
        });
        self.started_at = Some(tag);
    }

    /// Returns whether a picture of `kind`, after the one the run started at, goes to the
    /// open decoder.
    ///
    /// The RASL pictures of the random-access picture a run started at may refer to pictures
    /// from before the gap, so they are skipped, as an HEVC decoder that starts at a CRA
    /// picture does (8.1.3, `NoRaslOutputFlag`); the first trailing or random-access picture
    /// ends them.
    /// A skipped picture is neither a loss nor a failure.
    pub(crate) fn admits(&mut self, kind: PictureKind) -> bool {
        let Some(run) = self.run.as_mut().filter(|run| run.live) else {
            return false;
        };
        match kind {
            PictureKind::SkippedLeading => !run.leading,
            PictureKind::DecodableLeading => true,
            PictureKind::RandomAccess | PictureKind::Trailing => {
                run.leading = false;
                true
            }
        }
    }

    /// Ends the open decoder's run at a gap in the stream, a loss, a skipped picture or a
    /// change of codec, without holding it against its backend; it stays only to hand out
    /// a picture it completed.
    pub(crate) fn retire(&mut self) {
        if let Some(run) = &mut self.run {
            run.live = false;
        }
    }

    /// Closes the decoder, with any picture it holds, without holding it against its
    /// backend, so that the next one opens where it held hardware.
    pub(crate) fn close(&mut self) {
        self.run = None;
    }

    /// Notes the sequence parameter set of the active sequence: a new one ends the open
    /// decoder's run, and starts over at the first backend with no failures counted.
    pub(crate) fn sequence(&mut self, sequence: &[u8]) {
        if self.sequence.as_deref() == Some(sequence) {
            return;
        }
        self.sequence = Some(sequence.to_vec());
        self.retire();
        self.current = 0;
        self.failed_restarts = 0;
    }

    /// Notes that the picture of the unit tagged `tag` was handed out: one tagged after the
    /// picture decoding restarted at shows the backend gets past it, while a late one from
    /// before, or one from a retired decoder, shows nothing.
    pub(crate) fn handed_out(&mut self, tag: Option<u64>) {
        let live = self.is_open();
        if live && tag.is_some_and(|tag| self.started_at.is_none_or(|start| tag > start)) {
            self.failed_restarts = 0;
        }
    }

    /// Notes that a picture came out in a format the renderer does not take, which, from a
    /// decoder that still takes pictures, proves the backend [incompatible](Self::incompatible).
    /// A retired decoder only goes, as its picture predates the gap.
    pub(crate) fn hand_out_incompatible(&mut self) {
        if self.is_open() {
            self.incompatible();
        } else {
            self.close();
        }
    }

    /// Notes that handing out a picture failed, which, from a decoder that still takes
    /// pictures, is a [failed restart](Self::failed).
    /// A retired decoder only goes, as its picture predates the gap.
    pub(crate) fn hand_out_failed(&mut self) {
        if self.is_open() {
            self.failed();
        } else {
            self.close();
        }
    }

    /// Moves to the next backend, as the current one cannot take the stream's
    /// configuration, even past the last; returns whether one is left.
    pub(crate) fn incompatible(&mut self) -> bool {
        self.advance();
        !self.exhausted()
    }

    /// Moves to the next backend, as the current one did not open, and returns `true`; the
    /// last backend stays instead and counts a failed restart, as what kept it from opening
    /// may pass, and returns `false`.
    pub(crate) fn unopened(&mut self) -> bool {
        if self.current + 1 < self.backends.len() {
            self.advance();
            true
        } else {
            self.failed();
            false
        }
    }

    /// Closes the decoder after a restart failed: decoding a picture, handing one out, or
    /// getting one for a whole unit.
    /// The backend stays for the next random-access picture; after
    /// [`MAX_FAILED_RESTARTS`] in a row without progress the next backend takes over,
    /// unless this is the last.
    pub(crate) fn failed(&mut self) {
        self.run = None;
        self.failed_restarts += 1;
        if self.failed_restarts >= MAX_FAILED_RESTARTS && self.current + 1 < self.backends.len() {
            self.advance();
        }
    }

    fn advance(&mut self) {
        self.run = None;
        self.current += 1;
        self.failed_restarts = 0;
        self.started_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Two backends named for their order, with a decoder that is only a marker.
    fn two_backends() -> Fallback<&'static str, ()> {
        Fallback::new(vec!["first", "last"])
    }

    /// Fails a restart that opened at the picture tagged `tag` and handed out only that
    /// picture.
    fn fail_after_keyframe(fallback: &mut Fallback<&'static str, ()>, tag: u64) {
        fallback.install((), tag);
        fallback.handed_out(Some(tag));
        fallback.failed();
    }

    /// One failed restart keeps the backend, and so do two.
    #[test]
    fn a_failed_restart_keeps_the_backend() {
        let mut fallback = two_backends();
        fail_after_keyframe(&mut fallback, 0);
        fail_after_keyframe(&mut fallback, 1);
        assert_that!(fallback.backend(), some(eq(&"first")));
        assert_that!(fallback.is_open(), eq(false));
    }

    /// A backend that hands out only the pictures it restarts at gives way after three
    /// restarts.
    #[test]
    fn three_restarts_without_progress_advance() {
        let mut fallback = two_backends();
        for tag in 0..3 {
            fail_after_keyframe(&mut fallback, tag);
        }
        assert_that!(fallback.backend(), some(eq(&"last")));
    }

    /// A picture after the restart picture resets the count.
    #[test]
    fn progress_resets_the_count() {
        let mut fallback = two_backends();
        fail_after_keyframe(&mut fallback, 0);
        fail_after_keyframe(&mut fallback, 1);
        fallback.install((), 2);
        fallback.handed_out(Some(3));
        fallback.failed();
        fail_after_keyframe(&mut fallback, 4);
        assert_that!(fallback.backend(), some(eq(&"first")));
    }

    /// A late picture from before the restart is no progress.
    #[test]
    fn a_picture_from_before_the_restart_is_no_progress() {
        let mut fallback = two_backends();
        for tag in [10, 11] {
            fail_after_keyframe(&mut fallback, tag);
        }
        fallback.install((), 12);
        fallback.handed_out(Some(9));
        fallback.failed();
        assert_that!(fallback.backend(), some(eq(&"last")));
    }

    /// A new sequence retires the open decoder, which may still hand out its picture, but
    /// how that goes is never charged to the backend chosen for the new sequence.
    #[test]
    fn a_new_sequence_retires_a_pending_picture() {
        let mut fallback = two_backends();
        fallback.sequence(b"one");
        fallback.install((), 0);
        fallback.sequence(b"two");
        assert_that!(fallback.is_open(), eq(false));
        assert_that!(fallback.hand_out().is_some(), eq(true));
        fallback.hand_out_failed();
        fallback.hand_out_incompatible();
        assert_that!(fallback.hand_out().is_none(), eq(true));
        fail_after_keyframe(&mut fallback, 1);
        fail_after_keyframe(&mut fallback, 2);
        assert_that!(fallback.backend(), some(eq(&"first")));
    }

    /// A loss retires the open decoder, which keeps its backend, and the next decoder opens
    /// fresh.
    #[test]
    fn a_loss_retires_the_decoder() {
        let mut fallback = Fallback::<&str, u64>::new(vec!["first", "last"]);
        fallback.install(1, 0);
        fallback.retire();
        assert_that!(fallback.is_open(), eq(false));
        assert_that!(fallback.active_mut().is_none(), eq(true));
        fallback.install(2, 5);
        assert_that!(fallback.active().map(|active| *active.decoder), some(eq(2)));
        assert_that!(fallback.backend(), some(eq(&"first")));
    }

    /// The RASL pictures right after the picture a run started at are skipped, the others
    /// go to the decoder, and a trailing picture ends the skipping.
    #[test]
    fn rasl_pictures_after_the_start_are_skipped() {
        let mut fallback = two_backends();
        assert_that!(fallback.admits(PictureKind::Trailing), eq(false));
        fallback.install((), 0);
        assert_that!(fallback.admits(PictureKind::SkippedLeading), eq(false));
        assert_that!(fallback.admits(PictureKind::DecodableLeading), eq(true));
        assert_that!(fallback.admits(PictureKind::SkippedLeading), eq(false));
        assert_that!(fallback.admits(PictureKind::Trailing), eq(true));
        assert_that!(fallback.admits(PictureKind::SkippedLeading), eq(true));
        assert_that!(fallback.is_open(), eq(true));
    }

    /// The last backend never gives way to failures, only to an incompatible stream.
    #[test]
    fn the_last_backend_is_a_floor() {
        let mut fallback = Fallback::<&str, ()>::new(vec!["last"]);
        for tag in 0..10 {
            fail_after_keyframe(&mut fallback, tag);
        }
        assert_that!(fallback.unopened(), eq(false));
        assert_that!(fallback.backend(), some(eq(&"last")));
        assert_that!(fallback.incompatible(), eq(false));
        assert_that!(fallback.exhausted(), eq(true));
    }

    /// A backend that does not open gives way at once unless it is the last.
    #[test]
    fn an_unopened_backend_gives_way() {
        let mut fallback = two_backends();
        assert_that!(fallback.unopened(), eq(true));
        assert_that!(fallback.backend(), some(eq(&"last")));
    }

    /// A new sequence starts over at the first backend, even once none was left, while the
    /// same sequence again changes nothing.
    #[test]
    fn a_new_sequence_starts_over() {
        let mut fallback = two_backends();
        fallback.sequence(b"one");
        assert_that!(fallback.incompatible(), eq(true));
        assert_that!(fallback.incompatible(), eq(false));
        fallback.sequence(b"one");
        assert_that!(fallback.exhausted(), eq(true));
        fallback.sequence(b"two");
        assert_that!(fallback.backend(), some(eq(&"first")));
    }
}

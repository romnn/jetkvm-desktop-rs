//! Which backend decodes a stream, the decoder open on it, and when the next backend takes
//! over: the one owner of failover, which the Linux and macOS decoders share.
//!
//! Neither the timing nor the code of a decoder's error says whose fault it is, so only
//! progress decides: a backend that keeps failing to get past the picture it restarted at
//! gives way to the next one, and the last one never gives way to a failure.
//! See [ADR 11](../../../../adr/0011-software-decoding-is-the-last-backend.md).

/// How many failed restarts in a row a backend gets before the next one takes over.
const MAX_FAILED_RESTARTS: u32 = 3;

/// The backends of a stream in the order they are tried, and the decoder open on one.
pub(crate) struct Fallback<B, D> {
    backends: Vec<B>,
    /// The index of the backend decoders open on; past the last once every backend proved
    /// unable to take the stream.
    current: usize,
    /// The decoder open on the current backend.
    decoder: Option<D>,
    /// The restarts on the current backend that failed since it last made progress.
    failed_restarts: u32,
    /// The tag of the random-access picture decoding last restarted at, whose own picture
    /// is no progress.
    started_at: Option<u64>,
    /// The sequence parameter set of the active sequence, whose change starts over at the
    /// first backend.
    sequence: Option<Vec<u8>>,
}

/// The current backend and the decoder open on it, both borrowed.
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
            decoder: None,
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

    pub(crate) fn is_open(&self) -> bool {
        self.decoder.is_some()
    }

    /// Returns the open decoder with its backend.
    pub(crate) fn active(&self) -> Option<Active<&B, &D>> {
        let decoder = self.decoder.as_ref()?;
        let backend = self.backends.get(self.current)?;
        Some(Active { backend, decoder })
    }

    /// Returns the open decoder with its backend, to change them.
    pub(crate) fn active_mut(&mut self) -> Option<Active<&mut B, &mut D>> {
        let decoder = self.decoder.as_mut()?;
        let backend = self.backends.get_mut(self.current)?;
        Some(Active { backend, decoder })
    }

    /// Takes `decoder`, just opened on the current backend.
    pub(crate) fn install(&mut self, decoder: D) {
        self.decoder = Some(decoder);
    }

    /// Records that decoding restarts at the random-access picture tagged `tag`.
    pub(crate) fn started(&mut self, tag: u64) {
        self.started_at = Some(tag);
    }

    /// Closes the decoder without holding it against its backend, as after lost access
    /// units or when the codec changes.
    pub(crate) fn close(&mut self) {
        self.decoder = None;
    }

    /// Notes the sequence parameter set of the active sequence: a new one starts over at
    /// the first backend with no failures counted, closing a decoder on any other.
    ///
    /// On the first backend the decoder stays open, as the decoder follows a new sequence
    /// itself or makes way for a new one when it cannot.
    pub(crate) fn sequence(&mut self, sequence: &[u8]) {
        if self.sequence.as_deref() == Some(sequence) {
            return;
        }
        self.sequence = Some(sequence.to_vec());
        if self.current != 0 {
            self.decoder = None;
        }
        self.current = 0;
        self.failed_restarts = 0;
    }

    /// Notes that the picture of the unit tagged `tag` was handed out: one tagged after the
    /// picture decoding restarted at shows the backend gets past it, while a late one from
    /// before shows nothing.
    pub(crate) fn progressed(&mut self, tag: Option<u64>) {
        if tag.is_some_and(|tag| self.started_at.is_none_or(|start| tag > start)) {
            self.failed_restarts = 0;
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
        self.decoder = None;
        self.failed_restarts += 1;
        if self.failed_restarts >= MAX_FAILED_RESTARTS && self.current + 1 < self.backends.len() {
            self.advance();
        }
    }

    fn advance(&mut self) {
        self.decoder = None;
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
        fallback.install(());
        fallback.started(tag);
        fallback.progressed(Some(tag));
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
        fallback.install(());
        fallback.started(2);
        fallback.progressed(Some(3));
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
        fallback.install(());
        fallback.started(12);
        fallback.progressed(Some(9));
        fallback.failed();
        assert_that!(fallback.backend(), some(eq(&"last")));
    }

    /// The picture a decoder holds goes with it when a new sequence closes it, so it is
    /// never handed out, nor counted, on the backend chosen for that sequence.
    #[test]
    fn a_pending_picture_goes_with_its_decoder() {
        let mut fallback = Fallback::<&str, Option<u64>>::new(vec!["first", "last"]);
        fallback.sequence(b"one");
        assert_that!(fallback.unopened(), eq(true));
        fallback.install(Some(7));
        fallback.sequence(b"two");
        assert_that!(fallback.active().is_none(), eq(true));
        assert_that!(fallback.backend(), some(eq(&"first")));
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

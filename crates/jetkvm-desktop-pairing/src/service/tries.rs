//! How often a viewer has tried the password, and when it may again.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::PublicKey;

/// How many tries need no wait.
const FREE: u32 = 5;
/// The wait after the last of those, which doubles with each further try up to the longest.
const FIRST_WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(300);

/// The tries of the password that each viewer has made since its last right one.
///
/// The service keeps one for as long as it runs, for all its networks together.
/// It has a viewer only once that has signed an offer, so nobody else can fill it or slow a viewer down.
#[derive(Debug, Default)]
pub struct PasswordTries(HashMap<PublicKey, Tried>);

#[derive(Debug, Clone, Copy)]
struct Tried {
    count: u32,
    last: Instant,
}

impl PasswordTries {
    /// Counts a try of `viewer`, or returns the whole seconds until it may make one.
    pub(super) fn begin(&mut self, viewer: PublicKey, now: Instant) -> Result<(), u64> {
        let mut count = 0;
        if let Some(before) = self.0.get(&viewer) {
            let passed = now.saturating_duration_since(before.last);
            let left = wait_after(before.count).saturating_sub(passed);
            if !left.is_zero() {
                return Err(left.as_secs() + u64::from(left.subsec_nanos() > 0));
            }
            count = before.count;
        }
        let count = count.saturating_add(1);
        self.0.insert(viewer, Tried { count, last: now });
        Ok(())
    }

    /// Forgets the tries of `viewer`, which knows the password.
    pub(super) fn end(&mut self, viewer: &PublicKey) {
        self.0.remove(viewer);
    }
}

/// How long the next try has to wait after this many.
fn wait_after(tries: u32) -> Duration {
    match tries.checked_sub(FREE) {
        Some(more) => FIRST_WAIT
            .saturating_mul(2_u32.saturating_pow(more))
            .min(LONGEST_WAIT),
        None => Duration::ZERO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KeyPair;
    use googletest::prelude::*;

    /// Each wait counts from the try before, and one that comes too early changes nothing.
    #[gtest]
    fn the_waits_grow_until_the_password_is_right() {
        let mut tries = PasswordTries::default();
        let [viewer, other] = [(); 2].map(|()| KeyPair::generate().public());
        let mut now = Instant::now();
        for _ in 0..5 {
            expect_that!(tries.begin(viewer, now), ok(eq(())));
        }
        for wait in [5, 10, 20, 40, 80, 160, 300, 300] {
            expect_that!(tries.begin(viewer, now), err(eq(wait)));
            // What is left of a second counts as a whole one.
            let almost = now + Duration::from_millis(wait * 1000 - 1);
            expect_that!(tries.begin(viewer, almost), err(eq(1)));
            now += Duration::from_secs(wait);
            expect_that!(tries.begin(viewer, now), ok(eq(())));
        }

        // Another key has a count of its own.
        expect_that!(tries.begin(other, now), ok(eq(())));

        tries.end(&viewer);
        for _ in 0..5 {
            expect_that!(tries.begin(viewer, now), ok(eq(())));
        }
        expect_that!(tries.begin(viewer, now), err(eq(5)));
    }
}

//! Turns local scroll input into reports for the target.

use jetkvm_desktop_client::hid::ClientMessage;
use winit::event::MouseScrollDelta;

/// The parts of a wheel's notch, as the systems and the reports count them.
const NOTCH: f64 = 120.0;

/// The parts of a notch that scroll as far as one logical pixel of a touchpad.
///
/// A notch scrolls about three lines on a typical desktop, which is roughly 40 pixels on a
/// touchpad.
const PIXEL: f64 = 3.0;

/// The signed distance still too small for a report, in parts of a notch.
#[derive(Debug, Default)]
pub struct Scroll {
    vertical: f64,
    horizontal: f64,
}

impl Scroll {
    /// Returns every complete step of this scroll, keeping the rest for the next one.
    ///
    /// Only a target that is `fine` takes less than a notch.
    pub fn add(
        &mut self,
        delta: MouseScrollDelta,
        scale_factor: f64,
        fine: bool,
    ) -> impl Iterator<Item = ClientMessage> + use<> {
        // The reports count to the right, and winit to the left.
        let (right, up) = match delta {
            // A Mac smooths wheel notches itself, so keep them apart from touchpad motion.
            MouseScrollDelta::LineDelta(x, y) if x.fract() == 0.0 && y.fract() == 0.0 => {
                return reports(f64::from(y), -f64::from(x), false);
            }
            MouseScrollDelta::LineDelta(x, y) => (-wheel_parts(x), wheel_parts(y)),
            MouseScrollDelta::PixelDelta(position) => {
                let parts = PIXEL / scale_factor;
                (-position.x * parts, position.y * parts)
            }
        };
        let step = if fine { 1.0 } else { NOTCH };
        self.vertical += up;
        self.horizontal += right;
        let steps = reports(self.vertical / step, self.horizontal / step, fine);
        self.vertical %= step;
        self.horizontal %= step;
        steps
    }

    /// Forgets what waits, for example when the pointer leaves the picture.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Recovers integer wheel parts only when they give back the original winit value.
fn wheel_parts(lines: f32) -> f64 {
    let parts = f64::from(lines) * NOTCH;
    let nearest = parts.round();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "compare at winit's precision"
    )]
    let recovered = (nearest / NOTCH) as f32;
    if recovered.to_bits() == lines.to_bits() {
        nearest
    } else {
        parts
    }
}

/// Splits a large turn across as many reports as it needs.
fn reports(up: f64, right: f64, fine: bool) -> impl Iterator<Item = ClientMessage> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "only complete steps go out"
    )]
    let (mut up, mut right) = (up as i32, right as i32);
    let (min, max) = if fine {
        (i32::from(i16::MIN), i32::from(i16::MAX))
    } else {
        (i32::from(i8::MIN), i32::from(i8::MAX))
    };
    std::iter::from_fn(move || {
        if up == 0 && right == 0 {
            return None;
        }
        let vertical = up.clamp(min, max);
        let horizontal = right.clamp(min, max);
        up -= vertical;
        right -= horizontal;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "clamped to the report range"
        )]
        let report = if fine {
            ClientMessage::Scroll {
                vertical: vertical as i16,
                horizontal: horizontal as i16,
            }
        } else {
            ClientMessage::Wheel {
                vertical: vertical as i8,
                horizontal: horizontal as i8,
            }
        };
        Some(report)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use winit::dpi::PhysicalPosition;

    fn wheel(x: f32, y: f32) -> MouseScrollDelta {
        MouseScrollDelta::LineDelta(x, y)
    }

    fn touchpad(x: f64, y: f64) -> MouseScrollDelta {
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(x, y))
    }

    /// Counts parts of a notch up and to the right.
    fn distance(reports: impl Iterator<Item = ClientMessage>) -> (i32, i32) {
        let (mut up, mut right) = (0, 0);
        for report in reports {
            match report {
                ClientMessage::Wheel {
                    vertical,
                    horizontal,
                } => {
                    up += i32::from(vertical) * 120;
                    right += i32::from(horizontal) * 120;
                }
                ClientMessage::Scroll {
                    vertical,
                    horizontal,
                } => {
                    up += i32::from(vertical);
                    right += i32::from(horizontal);
                }
                _ => add_failure!("unexpected report {report:?}"),
            }
        }
        (up, right)
    }

    /// The error stays below one step and the total travel never exceeds the hand's.
    #[gtest]
    fn a_target_scrolls_as_far_as_the_hand() {
        for (fine, step) in [(false, 120.0), (true, 1.0)] {
            let mut scroll = Scroll::default();
            let (mut up, mut right) = (0.0, 0.0);
            let (mut travel, mut sent) = (0.0, 0);
            for (x, y) in [
                (0.0, 40.0),
                (0.0, -39.0),
                (0.0, 6.25),
                (0.0, 35.0),
                (3.0, -20.5),
                (-90.0, 0.25),
                (0.0, 400.0),
                (12.0, -399.0),
                (0.0, -0.125),
                (200.0, -80.0),
            ] {
                let (vertical, horizontal) = distance(scroll.add(touchpad(x, y), 1.0, fine));
                up += y * 3.0 - f64::from(vertical);
                right -= x * 3.0 + f64::from(horizontal);
                travel += (x.abs() + y.abs()) * 3.0;
                sent += vertical.abs() + horizontal.abs();
                expect_that!(f64::from(sent), le(travel));
                expect_that!(up.abs(), lt(step));
                expect_that!(right.abs(), lt(step));
            }
        }
    }

    #[gtest]
    fn a_dense_screen_scrolls_no_further() {
        let mut scroll = Scroll::default();
        expect_that!(
            distance(scroll.add(touchpad(-8.0, 20.0), 2.0, true)),
            eq((30, 12))
        );
    }

    #[gtest]
    fn wheel_notches_leave_the_touchpad_remainder_alone() {
        for (fine, pixels) in [(false, 10.0), (true, 0.25)] {
            let mut scroll = Scroll::default();
            expect_that!(
                scroll.add(touchpad(-pixels, pixels), 1.0, fine).next(),
                none()
            );
            let turned = ClientMessage::Wheel {
                vertical: -2,
                horizontal: -1,
            };
            expect_that!(
                scroll.add(wheel(1.0, -2.0), 1.0, fine).collect::<Vec<_>>(),
                eq(&[turned])
            );
            let rest = 40.0 - pixels;
            expect_that!(
                distance(scroll.add(touchpad(-rest, rest), 1.0, fine)),
                eq((120, 120))
            );
        }
    }

    #[gtest]
    fn a_wheel_turns_by_parts_of_a_notch() {
        for parts in 1_u8..120 {
            let first = f32::from(parts) / 120.0;
            let rest = f32::from(120 - parts) / 120.0;
            let mut scroll = Scroll::default();
            let report = ClientMessage::Scroll {
                vertical: i16::from(parts),
                horizontal: 0,
            };
            expect_that!(
                scroll.add(wheel(0.0, first), 1.0, true).next(),
                some(eq(&report))
            );
            expect_that!(scroll.add(wheel(0.0, first), 1.0, false).next(), none());
            expect_that!(
                distance(scroll.add(wheel(0.0, rest), 1.0, false)),
                eq((120, 0))
            );
        }
    }

    #[gtest]
    fn fractional_wheel_turns_do_not_drift() {
        for (fine, step) in [(false, NOTCH), (true, 1.0)] {
            let mut scroll = Scroll::default();
            let (mut turned, mut sent) = (0.0, 0);
            for lines in [0.02_f32, -0.02] {
                for _ in 0..3000 {
                    let (up, _) = distance(scroll.add(wheel(0.0, lines), 1.0, fine));
                    turned += f64::from(lines) * NOTCH;
                    sent += up;
                    assert_that!((turned - f64::from(sent)).abs(), lt(step));
                }
            }
        }
    }

    #[gtest]
    fn a_large_turn_goes_out_in_full_at_once() {
        let mut scroll = Scroll::default();
        for fine in [false, true] {
            let reports = scroll.add(wheel(128.0, 128.0), 1.0, fine);
            expect_that!(
                reports.collect::<Vec<_>>(),
                eq(&[
                    ClientMessage::Wheel {
                        vertical: 127,
                        horizontal: -128
                    },
                    ClientMessage::Wheel {
                        vertical: 1,
                        horizontal: 0
                    },
                ])
            );
        }
        let reports = scroll.add(touchpad(11_000.0, 11_000.0), 1.0, true);
        expect_that!(
            reports.collect::<Vec<_>>(),
            eq(&[
                ClientMessage::Scroll {
                    vertical: 32767,
                    horizontal: -32768
                },
                ClientMessage::Scroll {
                    vertical: 233,
                    horizontal: -232
                },
            ])
        );
        expect_that!(scroll.add(touchpad(0.0, 0.0), 1.0, true).next(), none());
    }
}

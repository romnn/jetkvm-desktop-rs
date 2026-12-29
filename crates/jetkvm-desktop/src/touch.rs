//! A touch sequence belongs to the target or to local controls from its first contact.

use std::time::{Duration, Instant};

use jetkvm_desktop_client::hid::MouseButtons;
use jetkvm_desktop_client::reach::Reach;
use jetkvm_desktop_video::Viewport;
use winit::dpi::PhysicalPosition;
use winit::event::{Touch, TouchPhase};

type Point = PhysicalPosition<f64>;

const LONG_PRESS: Duration = Duration::from_millis(500);
const SLOP_POINTS: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Picture {
    pub viewport: Viewport,
    pub reach: Reach,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Picture(Picture),
    Wake,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Local,
    Ignore,
    Wake(Point),
    Click(Point, MouseButtons),
    Point(Point, MouseButtons),
    BeginDrag(Point, Point),
    Release,
    Scroll { at: Point, by: Point },
}

#[derive(Default)]
pub struct Touches {
    fingers: Vec<Touch>,
    owner: Owner,
}

#[derive(Default)]
enum Owner {
    #[default]
    Local,
    Picture(Picture, Gesture),
    Wake,
    Finished,
}

enum Gesture {
    Waiting { at: Point, due: Instant },
    Dragging,
    Scrolling { at: Point },
}

impl Touches {
    pub fn has_contacts(&self) -> bool {
        !self.fingers.is_empty()
    }

    pub fn owns_pointer(&self) -> bool {
        !matches!(self.owner, Owner::Local)
    }

    pub fn target(&self) -> Option<Target> {
        match self.owner {
            Owner::Picture(picture, _) => Some(Target::Picture(picture)),
            Owner::Wake => Some(Target::Wake),
            Owner::Local | Owner::Finished => None,
        }
    }

    pub fn cancel(&mut self) {
        if self.owns_pointer() {
            // These fingers still belong to the viewer until they lift.
            self.owner = Owner::Finished;
        }
    }

    pub fn due(&self) -> Option<Instant> {
        match self.owner {
            Owner::Picture(_, Gesture::Waiting { due, .. }) => Some(due),
            _ => None,
        }
    }

    pub fn long_press(&mut self, now: Instant) -> Option<Point> {
        let Owner::Picture(_, Gesture::Waiting { at, due }) = self.owner else {
            return None;
        };
        if now < due {
            return None;
        }
        self.owner = Owner::Finished;
        Some(at)
    }

    pub fn event(
        &mut self,
        touch: Touch,
        target: Option<Target>,
        scale: f64,
        now: Instant,
    ) -> Action {
        if touch.phase == TouchPhase::Started {
            return self.start(touch, target, now);
        }
        let Some((index, finger)) = self
            .fingers
            .iter_mut()
            .enumerate()
            .find(|(_, finger)| (finger.device_id, finger.id) == (touch.device_id, touch.id))
        else {
            return Action::Ignore;
        };
        let from = std::mem::replace(&mut finger.location, touch.location);
        let ended = matches!(touch.phase, TouchPhase::Ended | TouchPhase::Cancelled);
        let action = match &mut self.owner {
            Owner::Local => Action::Local,
            Owner::Finished => Action::Ignore,
            Owner::Wake => {
                if ended && index == 0 {
                    self.owner = Owner::Finished;
                }
                if touch.phase == TouchPhase::Moved && index == 0 && from != touch.location {
                    Action::Wake(touch.location)
                } else {
                    Action::Ignore
                }
            }
            Owner::Picture(_, gesture) => {
                let action = gesture.event(touch, from, index, scale, now);
                if ended && index < 2 {
                    self.owner = Owner::Finished;
                }
                action
            }
        };
        if ended {
            self.fingers.remove(index);
            if self.fingers.is_empty() {
                self.owner = Owner::Local;
            }
        }
        action
    }

    fn start(&mut self, touch: Touch, target: Option<Target>, now: Instant) -> Action {
        let action = match self.fingers.as_slice() {
            [] => match target {
                Some(Target::Picture(picture)) => {
                    self.owner = Owner::Picture(
                        picture,
                        Gesture::Waiting {
                            at: touch.location,
                            due: now + LONG_PRESS,
                        },
                    );
                    Action::Ignore
                }
                Some(Target::Wake) => {
                    self.owner = Owner::Wake;
                    Action::Wake(touch.location)
                }
                None => Action::Local,
            },
            [first] => match &mut self.owner {
                Owner::Picture(_, gesture) => {
                    *gesture = Gesture::Scrolling { at: first.location };
                    // A scroll needs a pointer on the display and ends any drag there first.
                    Action::Point(first.location, MouseButtons::default())
                }
                Owner::Local => Action::Local,
                Owner::Wake | Owner::Finished => Action::Ignore,
            },
            _ if self.owns_pointer() => Action::Ignore,
            _ => Action::Local,
        };
        self.fingers.push(touch);
        action
    }
}

impl Gesture {
    fn event(
        &mut self,
        touch: Touch,
        from: Point,
        index: usize,
        scale: f64,
        now: Instant,
    ) -> Action {
        let at = touch.location;
        match (&*self, touch.phase) {
            (Self::Waiting { at: start, .. }, TouchPhase::Moved)
                if (at.x - start.x).hypot(at.y - start.y) > SLOP_POINTS * scale =>
            {
                let start = *start;
                *self = Self::Dragging;
                Action::BeginDrag(start, at)
            }
            (Self::Waiting { at: start, due }, TouchPhase::Ended)
                if (at.x - start.x).hypot(at.y - start.y) <= SLOP_POINTS * scale =>
            {
                let button = if now < *due {
                    MouseButtons::PRIMARY
                } else {
                    MouseButtons::SECONDARY
                };
                Action::Click(*start, button)
            }
            (Self::Dragging, TouchPhase::Moved) => Action::Point(at, MouseButtons::PRIMARY),
            (Self::Dragging, TouchPhase::Ended) => Action::Point(at, MouseButtons::default()),
            (Self::Dragging, TouchPhase::Cancelled) => Action::Release,
            (Self::Scrolling { at: anchor }, TouchPhase::Moved | TouchPhase::Ended)
                if index < 2 && from != at =>
            {
                // Each finger accounts for half the motion of the midpoint.
                Action::Scroll {
                    at: *anchor,
                    by: Point::new((at.x - from.x) / 2.0, (at.y - from.y) / 2.0),
                }
            }
            _ => Action::Ignore,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::event::DeviceId;

    const PICTURE: Target = Target::Picture(Picture {
        viewport: Viewport {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        },
        reach: Reach::ALL,
    });
    const START: Point = Point::new(30.0, 40.0);
    const MOVED: Point = Point::new(50.0, 40.0);

    fn contact(id: u64, phase: TouchPhase, location: Point) -> Touch {
        Touch {
            device_id: DeviceId::dummy(),
            id,
            phase,
            location,
            force: None,
        }
    }

    #[test]
    fn small_movements_on_a_dense_screen_still_count_as_a_tap() {
        let now = Instant::now();
        let mut touches = Touches::default();
        let mut send = |phase, at| touches.event(contact(1, phase, at), Some(PICTURE), 2.0, now);
        assert_eq!(send(TouchPhase::Started, START), Action::Ignore);
        let slight = Point::new(42.0, 40.0);
        assert_eq!(send(TouchPhase::Moved, slight), Action::Ignore);
        assert_eq!(
            send(TouchPhase::Ended, slight),
            Action::Click(START, MouseButtons::PRIMARY)
        );
    }

    #[test]
    fn dragging_starts_at_the_contact_and_always_releases() {
        let now = Instant::now();
        let mut touches = Touches::default();
        let mut send = |phase, at| touches.event(contact(1, phase, at), Some(PICTURE), 1.0, now);
        for (phase, release) in [
            (
                TouchPhase::Ended,
                Action::Point(MOVED, MouseButtons::default()),
            ),
            (TouchPhase::Cancelled, Action::Release),
        ] {
            assert_eq!(send(TouchPhase::Started, START), Action::Ignore);
            assert_eq!(
                send(TouchPhase::Moved, MOVED),
                Action::BeginDrag(START, MOVED)
            );
            let outside = Point::new(104.0, 40.0);
            assert_eq!(
                send(TouchPhase::Moved, outside),
                Action::Point(outside, MouseButtons::PRIMARY)
            );
            assert_eq!(send(phase, MOVED), release);
        }
    }

    #[test]
    fn a_long_press_fires_at_the_contact_once() {
        let now = Instant::now();
        let mut touches = Touches::default();
        touches.event(
            contact(1, TouchPhase::Started, START),
            Some(PICTURE),
            1.0,
            now,
        );
        assert_eq!(touches.due(), Some(now + LONG_PRESS));
        assert_eq!(touches.long_press(now), None);
        let due = now + LONG_PRESS;
        assert_eq!(touches.long_press(due), Some(START));
        assert_eq!(touches.due(), None);
        assert_eq!(touches.long_press(due), None);
        assert_eq!(
            touches.event(contact(1, TouchPhase::Ended, START), None, 1.0, due),
            Action::Ignore
        );

        // A release can be delivered in the batch that wakes the timer.
        touches.event(
            contact(1, TouchPhase::Started, START),
            Some(PICTURE),
            1.0,
            now,
        );
        assert_eq!(
            touches.event(contact(1, TouchPhase::Ended, START), None, 1.0, due),
            Action::Click(START, MouseButtons::SECONDARY)
        );
    }

    #[test]
    fn the_second_finger_releases_a_drag_and_both_scroll() {
        let now = Instant::now();
        let mut touches = Touches::default();
        let mut send =
            |id, phase, at| touches.event(contact(id, phase, at), Some(PICTURE), 1.0, now);
        assert_eq!(send(1, TouchPhase::Started, START), Action::Ignore);
        assert_eq!(
            send(1, TouchPhase::Moved, MOVED),
            Action::BeginDrag(START, MOVED)
        );
        let second = Point::new(70.0, 40.0);
        assert_eq!(
            send(2, TouchPhase::Started, second),
            Action::Point(MOVED, MouseButtons::default())
        );

        let first = Point::new(50.0, 46.0);
        assert_eq!(
            send(1, TouchPhase::Moved, first),
            Action::Scroll {
                at: MOVED,
                by: Point::new(0.0, 3.0)
            }
        );
        let lower = Point::new(70.0, 42.0);
        assert_eq!(
            send(2, TouchPhase::Moved, lower),
            Action::Scroll {
                at: MOVED,
                by: Point::new(0.0, 1.0)
            }
        );
        assert_eq!(send(1, TouchPhase::Ended, first), Action::Ignore);
        assert_eq!(send(2, TouchPhase::Moved, MOVED), Action::Ignore);
        assert_eq!(send(2, TouchPhase::Ended, MOVED), Action::Ignore);
    }

    #[test]
    fn local_and_cancelled_contacts_keep_their_owner_until_they_lift() {
        let now = Instant::now();
        let mut touches = Touches::default();
        assert!(!touches.has_contacts());
        assert_eq!(
            touches.event(contact(1, TouchPhase::Started, START), None, 1.0, now),
            Action::Local
        );
        assert!(touches.has_contacts());
        assert!(!touches.owns_pointer());
        assert_eq!(
            touches.event(
                contact(2, TouchPhase::Started, MOVED),
                Some(PICTURE),
                1.0,
                now
            ),
            Action::Local
        );
        assert_eq!(
            touches.event(contact(1, TouchPhase::Ended, START), None, 1.0, now),
            Action::Local
        );
        assert!(touches.has_contacts());
        assert_eq!(
            touches.event(contact(2, TouchPhase::Ended, MOVED), None, 1.0, now),
            Action::Local
        );
        assert!(!touches.has_contacts());

        touches.event(
            contact(1, TouchPhase::Started, START),
            Some(PICTURE),
            1.0,
            now,
        );
        touches.cancel();
        assert!(touches.has_contacts());
        assert!(touches.owns_pointer());
        assert_eq!(touches.due(), None);
        assert_eq!(
            touches.event(contact(1, TouchPhase::Ended, START), None, 1.0, now),
            Action::Ignore
        );
        assert!(!touches.has_contacts());
        assert!(!touches.owns_pointer());
    }

    #[test]
    fn touching_a_sleeping_screen_wakes_on_contact_and_motion() {
        let now = Instant::now();
        let mut touches = Touches::default();
        assert_eq!(
            touches.event(
                contact(1, TouchPhase::Started, START),
                Some(Target::Wake),
                1.0,
                now
            ),
            Action::Wake(START)
        );
        assert!(touches.owns_pointer());
        assert_eq!(touches.target(), Some(Target::Wake));
        assert_eq!(
            touches.event(contact(1, TouchPhase::Moved, START), None, 1.0, now),
            Action::Ignore
        );
        assert_eq!(
            touches.event(contact(1, TouchPhase::Moved, MOVED), None, 1.0, now),
            Action::Wake(MOVED)
        );
        assert_eq!(
            touches.event(
                contact(2, TouchPhase::Started, START),
                Some(Target::Wake),
                1.0,
                now
            ),
            Action::Ignore
        );
        assert_eq!(
            touches.event(contact(2, TouchPhase::Moved, MOVED), None, 1.0, now),
            Action::Ignore
        );

        // Once a picture arrives, the waking contact stays ignored until every finger lifts.
        touches.cancel();
        assert_eq!(touches.target(), None);
        assert!(touches.owns_pointer());
        assert_eq!(
            touches.event(contact(1, TouchPhase::Moved, START), None, 1.0, now),
            Action::Ignore
        );
        assert_eq!(
            touches.event(contact(1, TouchPhase::Ended, START), None, 1.0, now),
            Action::Ignore
        );
        assert!(touches.owns_pointer());
        assert_eq!(
            touches.event(contact(2, TouchPhase::Ended, MOVED), None, 1.0, now),
            Action::Ignore
        );
        assert!(!touches.owns_pointer());
    }
}

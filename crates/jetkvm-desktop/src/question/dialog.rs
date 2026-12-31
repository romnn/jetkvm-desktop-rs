//! A question that stands in a window, with the work that its answer begins.

use std::sync::atomic::{AtomicU64, Ordering};

use egui::Id;
use jetkvm_desktop_client::pairing::{Password, PublicKey};
use tokio::sync::oneshot;
use tokio::sync::oneshot::error::TryRecvError;
use tokio::task::AbortHandle;

use super::{Answer, Question};
use crate::connection::brief;
use crate::pairing::{Forgotten, Keyring, PairFailure, PairOptions, PairedComputer};
use crate::side::theme::Palette;
use crate::tasks::Tasks;
use crate::{UserEvent, WindowProxy};

/// A question about one computer, until the user or the computer has decided it.
///
/// Its buttons and its work are its own and end with it, so no click and no result counts for another
/// one.
#[derive(Debug)]
pub struct Dialog {
    id: Id,
    /// What the user calls the computer.
    name: String,
    question: Question,
    work: Option<Work>,
}

/// What came of a [`Dialog`].
#[derive(Debug, Clone)]
pub enum Outcome {
    /// There is no more to ask, as the user cancelled or the computer is forgotten.
    Closed,
    /// This computer and this viewer know each other now.
    Paired(PairedComputer),
    /// The user wants the place of the viewer that is connected.
    TakeOver,
    /// The computer asks for this password.
    Password(Password),
}

/// What an answer has to be done for.
#[derive(Debug, Clone)]
pub enum Task {
    Pair(PairOptions),
    /// Forgets the computer with this key.
    Forget(PublicKey),
}

/// A [`Task`] that is being done.
#[derive(Debug)]
pub struct Work {
    task: AbortHandle,
    ended: oneshot::Receiver<Result<Done, PairFailure>>,
}

#[derive(Debug)]
enum Done {
    Paired(PairedComputer),
    Forgotten(Forgotten),
}

impl Drop for Work {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Work {
    /// Begins `task`, and wakes the window at its end.
    pub fn begin(task: Task, keyring: Keyring, tasks: &mut Tasks, window: WindowProxy) -> Self {
        let (end, ended) = oneshot::channel();
        let task = match task {
            Task::Pair(options) => tasks.spawn(async move {
                let outcome = keyring.pair(options).await;
                if end.send(outcome.map(Done::Paired)).is_ok() {
                    window.tell(UserEvent::Redraw);
                }
            }),
            Task::Forget(key) => tasks.spawn_blocking({
                let change = keyring.begin_change();
                move || {
                    let _change = change;
                    let outcome = keyring.forget(&key);
                    let outcome = outcome.map_err(|err| PairFailure::Other(brief(&err)));
                    // The list changes also when the user has left the question.
                    let _ = end.send(outcome.map(Done::Forgotten));
                    window.tell(UserEvent::Forgotten);
                }
            }),
        };
        Self { task, ended }
    }

    /// Returns how it ended, or `None` while it goes on.
    fn outcome(&mut self) -> Option<Result<Done, PairFailure>> {
        match self.ended.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Closed) => Some(Err(PairFailure::Other("it broke off".into()))),
        }
    }
}

impl Dialog {
    pub fn new(name: String, question: Question) -> Self {
        Self {
            id: fresh_id(),
            name,
            question,
            work: None,
        }
    }

    /// Asks this next, about the same computer.
    fn ask(&mut self, question: Question) {
        *self = Self::new(std::mem::take(&mut self.name), question);
    }

    /// Draws it in the colors of `palette`, and has `begin` do what the user answers; returns what came
    /// of it, once.
    pub fn show(
        &mut self,
        context: &egui::Context,
        palette: &Palette,
        begin: impl FnOnce(Task) -> Work,
    ) -> Option<Outcome> {
        if let Some(ended) = self.work.as_mut().and_then(Work::outcome) {
            self.work = None;
            let outcome = match ended {
                Ok(Done::Paired(computer)) => Some(Outcome::Paired(computer)),
                Ok(Done::Forgotten(Forgotten::Removed)) => Some(Outcome::Closed),
                Ok(Done::Forgotten(Forgotten::Settings { file })) => {
                    self.ask(Question::Declared { file });
                    None
                }
                Err(failure) => {
                    self.question.fail(failure);
                    None
                }
            };
            if outcome.is_some() {
                // This frame may stay for as long as the viewer takes to open, and no answer counts
                // any more.
                let _ = self.question.show(context, self.id, &self.name, palette);
                return outcome;
            }
        }
        match self.question.show(context, self.id, &self.name, palette)? {
            Answer::Cancel => return Some(Outcome::Closed),
            Answer::TakeOver => return Some(Outcome::TakeOver),
            Answer::Password(password) => return Some(Outcome::Password(password)),
            Answer::PairAgain(partner) => self.ask(Question::pair(partner, None)),
            Answer::Pair(options) => self.work = Some(begin(Task::Pair(options))),
            Answer::Forget(key) => self.work = Some(begin(Task::Forget(key))),
        }
        // What stands there now is to be drawn.
        context.request_repaint();
        None
    }
}

/// Returns an id that no question had before.
fn fresh_id() -> Id {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    Id::unique(("question", ASKED.fetch_add(1, Ordering::Relaxed)))
}

#[cfg(test)]
mod tests {
    use egui::{Event, Key, Pos2, Theme, pos2};
    use googletest::prelude::*;
    use jetkvm_desktop_client::pairing::{KeyPair, Name};

    use super::*;
    use crate::pairing::{Before, Partner, Reason};
    use crate::picker::preview::{Pages, partner, press};
    use crate::question::Forgetting;

    type End = oneshot::Sender<std::result::Result<Done, PairFailure>>;

    /// Where the left one of two buttons is.
    const GO_ON: Pos2 = pos2(110.0, 275.0);

    /// A window in which a dialog stands, and the work that it has begun.
    struct Window {
        pages: Pages,
        dialog: Dialog,
        begun: Vec<(Task, End)>,
    }

    impl Window {
        fn new(question: Question) -> Self {
            let mut window = Self {
                pages: Pages::new(),
                dialog: Dialog::new("office".into(), question),
                begun: Vec::new(),
            };
            for _ in 0..3 {
                window.show(vec![]);
            }
            window
        }

        fn show(&mut self, events: Vec<Event>) -> Option<Outcome> {
            let Self {
                pages,
                dialog,
                begun,
            } = self;
            pages.show(events, |ui| {
                let palette = Palette::of(Theme::Light);
                dialog.show(ui.ctx(), &palette, |task| {
                    let (end, ended) = oneshot::channel();
                    begun.push((task, end));
                    let task = tokio::spawn(std::future::pending::<()>()).abort_handle();
                    Work { task, ended }
                })
            })
        }

        fn enter(&mut self, code: &str) -> Option<Outcome> {
            self.show(vec![Event::Text(code.into())])
        }

        /// Clicks on the button that goes on.
        fn go_on(&mut self) -> Option<Outcome> {
            let button = |pressed| Event::PointerButton {
                pos: GO_ON,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            self.show(vec![button(true), button(false)])
        }

        /// Ends the work that was begun last, and returns what it was.
        fn end(&mut self, outcome: std::result::Result<Done, PairFailure>) -> Option<Task> {
            let (task, end) = self.begun.pop()?;
            end.send(outcome).ok()?;
            Some(task)
        }
    }

    /// Each code begins one pairing, a failure asks for another code, and a success is told once.
    #[gtest]
    #[tokio::test]
    async fn a_dialog_pairs_until_a_code_is_right() -> googletest::Result<()> {
        let partner = Partner {
            addresses: vec!["192.0.2.50:8080".parse()?, "office".parse()?],
            before: Before::Nothing,
        };
        let mut window = Window::new(Question::pair(partner, Some(Reason::Forgotten)));
        expect_that!(window.enter("11112222"), none());
        expect_that!(window.show(vec![]), none());
        expect_that!(window.begun, len(eq(1)));

        let at = "192.0.2.50:8080".parse()?;
        let wrong = window.end(Err(PairFailure::WrongCode { at }));
        let Some(Task::Pair(wrong)) = wrong else {
            return fail!("no code went out");
        };
        expect_that!(wrong.code.as_str(), eq("11112222"));
        expect_that!(window.show(vec![]), none());

        // The field takes the next code, which goes where the last one did not fit only at the end.
        window.show(vec![]);
        expect_that!(window.enter("33334444"), none());
        let computer = PairedComputer {
            name: Name::new("office")?,
            key: KeyPair::generate().public(),
            addresses: vec!["office".parse()?],
        };
        let Some(Task::Pair(right)) = window.end(Ok(Done::Paired(computer.clone()))) else {
            return fail!("no code went out");
        };
        expect_that!(right.code.as_str(), eq("33334444"));
        let addresses = right.partner.addresses.iter().map(ToString::to_string);
        expect_that!(
            addresses.collect::<Vec<_>>(),
            elements_are![eq("office"), eq("192.0.2.50:8080")]
        );
        expect_that!(
            window.show(vec![]),
            some(matches_pattern!(Outcome::Paired(eq(&computer))))
        );
        Ok(())
    }

    /// The second click of a double click is none on the question that has come in its place meanwhile,
    /// although its buttons are at the same place.
    #[gtest]
    #[tokio::test]
    async fn a_click_on_one_question_is_none_on_the_next() {
        let take_over = |by: &str| Question::TakeOver { by: by.into() };
        let mut window = Window::new(take_over("laptop"));
        window.show(vec![Event::PointerMoved(GO_ON)]);
        expect_that!(window.go_on(), some(matches_pattern!(Outcome::TakeOver)));

        window.dialog = Dialog::new("office".into(), take_over("studio"));
        expect_that!(window.go_on(), none());
        // It is placed by its size, which takes a frame.
        window.show(vec![]);
        expect_that!(window.go_on(), some(matches_pattern!(Outcome::TakeOver)));
    }

    fn forget() -> Question {
        Question::Forget {
            key: KeyPair::generate().public(),
            state: Forgetting::Asked,
        }
    }

    /// A computer is forgotten once, however often the user clicks, and the question says how that went.
    #[gtest]
    #[tokio::test]
    async fn a_computer_is_forgotten_once() {
        let mut window = Window::new(forget());
        window.show(vec![Event::PointerMoved(GO_ON)]);
        for _ in 0..3 {
            expect_that!(window.go_on(), none());
        }
        expect_that!(window.begun, len(eq(1)));

        // It goes on to be asked where that did not work.
        window.end(Err(PairFailure::Other("the disk is full".into())));
        window.show(vec![]);
        window.go_on();
        expect_that!(window.begun, len(eq(1)));

        let file = "config.toml".into();
        window.end(Ok(Done::Forgotten(Forgotten::Settings { file })));
        expect_that!(window.show(vec![]), none());
        expect_that!(
            window.dialog.question,
            matches_pattern!(Question::Declared { .. })
        );

        let mut window = Window::new(forget());
        window.show(vec![Event::PointerMoved(GO_ON)]);
        window.go_on();
        window.end(Ok(Done::Forgotten(Forgotten::Removed)));
        expect_that!(window.show(vec![]), some(matches_pattern!(Outcome::Closed)));
    }

    /// What comes of forgetting one computer is nothing to a question about another one.
    #[gtest]
    #[tokio::test]
    async fn a_result_is_only_for_its_own_question() {
        let mut window = Window::new(forget());
        window.show(vec![Event::PointerMoved(GO_ON)]);
        window.go_on();
        expect_that!(
            window.show(vec![press(Key::Escape)]),
            some(matches_pattern!(Outcome::Closed))
        );
        window.dialog = Dialog::new("studio".into(), Question::pair(partner(), None));
        let file = "config.toml".into();
        window.end(Ok(Done::Forgotten(Forgotten::Settings { file })));
        expect_that!(window.show(vec![]), none());
        expect_that!(window.dialog.question, matches_pattern!(Question::Pair(_)));
    }
}

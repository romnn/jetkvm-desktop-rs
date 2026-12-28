//! A question that stands in a window, with the pairing that the code in it begins.

use tokio::sync::oneshot;
use tokio::sync::oneshot::error::TryRecvError;
use tokio::task::AbortHandle;

use super::{Answer, Question};
use crate::pairing::{Keyring, PairFailure, PairOptions, PairedComputer, Partner};
use crate::side::theme::Palette;
use crate::{UserEvent, WindowProxy};

/// The computer that a question is about.
#[derive(Debug, Clone)]
pub struct About {
    /// What it is called there.
    pub name: String,
    /// How to pair with it.
    pub partner: Partner,
}

/// A question about one computer, until the user or the computer has decided it.
#[derive(Debug)]
pub struct Dialog {
    about: About,
    question: Question,
    exchange: Option<Exchange>,
}

/// What came of a [`Dialog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The user leaves everything as it is.
    Cancelled,
    /// This computer and this viewer know each other now.
    Paired(PairedComputer),
    /// The user wants the place of the viewer that is connected.
    TakeOver,
    /// The user wants the computer forgotten.
    Forget,
}

/// A pairing that goes on, which ends with this.
#[derive(Debug)]
pub struct Exchange {
    task: AbortHandle,
    ended: oneshot::Receiver<Result<PairedComputer, PairFailure>>,
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Exchange {
    /// Begins to pair, and wakes the window with [`UserEvent::PairingEnded`] at the end.
    pub fn begin(
        options: PairOptions,
        keyring: Keyring,
        runtime: &tokio::runtime::Handle,
        window: WindowProxy,
    ) -> Self {
        let (end, ended) = oneshot::channel();
        let task = runtime.spawn(async move {
            let outcome = keyring.pair(options).await;
            // Nobody waits for it once the user has cancelled.
            if end.send(outcome).is_ok() {
                window.tell(UserEvent::PairingEnded);
            }
        });
        Self {
            task: task.abort_handle(),
            ended,
        }
    }

    /// Returns how it ended, or `None` while it goes on.
    fn outcome(&mut self) -> Option<Result<PairedComputer, PairFailure>> {
        match self.ended.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Closed) => {
                Some(Err(PairFailure::Other("the pairing broke off".into())))
            }
        }
    }
}

impl Dialog {
    pub fn new(about: About, question: Question) -> Self {
        Self {
            about,
            question,
            exchange: None,
        }
    }

    /// Returns the computer that it is about.
    pub fn about(&self) -> &About {
        &self.about
    }

    /// Draws it in the colors of `palette`, and has `begin` pair with the code that the user enters;
    /// returns what came of it, once.
    pub fn show(
        &mut self,
        context: &egui::Context,
        palette: &Palette,
        begin: impl FnOnce(PairOptions) -> Exchange,
    ) -> Option<Outcome> {
        match self.exchange.as_mut().and_then(Exchange::outcome) {
            None => {}
            Some(Ok(computer)) => {
                self.exchange = None;
                // This frame may stay for as long as the viewer takes to open, and no answer counts
                // any more.
                let _ = self.question.show(context, &self.about.name, palette);
                return Some(Outcome::Paired(computer));
            }
            Some(Err(failure)) => {
                self.exchange = None;
                if let PairFailure::WrongCode { at } = &failure {
                    self.about.partner.leave_for_last(at.clone());
                }
                if let Question::Pair(pairing) = &mut self.question {
                    pairing.fail(failure);
                }
            }
        }
        match self.question.show(context, &self.about.name, palette)? {
            Answer::Cancel => return Some(Outcome::Cancelled),
            Answer::TakeOver => return Some(Outcome::TakeOver),
            Answer::Forget => return Some(Outcome::Forget),
            Answer::PairAgain => self.question = Question::pair(None),
            Answer::Pair(code) => {
                self.exchange = Some(begin(PairOptions {
                    partner: self.about.partner.clone(),
                    code,
                }));
            }
        }
        // What stands there now is to be drawn.
        context.request_repaint();
        None
    }
}

#[cfg(test)]
mod tests {
    use egui::{Event, Theme};
    use googletest::prelude::*;
    use jetkvm_desktop_client::pairing::{KeyPair, Name};

    use super::*;
    use crate::pairing::{Before, Reason};
    use crate::picker::preview::Pages;

    type End = oneshot::Sender<std::result::Result<PairedComputer, PairFailure>>;

    /// A window in which a dialog stands, and the pairings that it has begun.
    struct Window {
        pages: Pages,
        dialog: Dialog,
        begun: Vec<(PairOptions, End)>,
    }

    impl Window {
        fn new(question: Question) -> googletest::Result<Self> {
            let about = About {
                name: "office".into(),
                partner: Partner {
                    addresses: vec!["192.0.2.50:8080".parse()?, "office".parse()?],
                    before: Before::Nothing,
                },
            };
            let mut window = Self {
                pages: Pages::new(),
                dialog: Dialog::new(about, question),
                begun: Vec::new(),
            };
            for _ in 0..3 {
                window.show(vec![]);
            }
            Ok(window)
        }

        fn show(&mut self, events: Vec<Event>) -> Option<Outcome> {
            let Self {
                pages,
                dialog,
                begun,
            } = self;
            pages.show(events, |ui| {
                let palette = Palette::of(Theme::Light);
                dialog.show(ui.ctx(), &palette, |options| {
                    let (end, ended) = oneshot::channel();
                    begun.push((options, end));
                    let task = tokio::spawn(std::future::pending::<()>()).abort_handle();
                    Exchange { task, ended }
                })
            })
        }

        fn enter(&mut self, code: &str) -> Option<Outcome> {
            self.show(vec![Event::Text(code.into())])
        }

        /// Ends the pairing that was begun last, and returns how that was to be done.
        fn end(
            &mut self,
            outcome: std::result::Result<PairedComputer, PairFailure>,
        ) -> Option<PairOptions> {
            let (options, end) = self.begun.pop()?;
            end.send(outcome).ok()?;
            Some(options)
        }
    }

    /// Each code begins one pairing, a failure asks for another code, and a success is told once.
    #[gtest]
    #[tokio::test]
    async fn a_dialog_pairs_until_a_code_is_right() -> googletest::Result<()> {
        let mut window = Window::new(Question::pair(Some(Reason::Forgotten)))?;
        expect_that!(window.enter("11112222"), none());
        expect_that!(window.show(vec![]), none());
        expect_that!(window.begun, len(eq(1)));

        let at = "192.0.2.50:8080".parse()?;
        let wrong = window.end(Err(PairFailure::WrongCode { at })).or_fail()?;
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
        let right = window.end(Ok(computer.clone())).or_fail()?;
        expect_that!(right.code.as_str(), eq("33334444"));
        let addresses = right.partner.addresses.iter().map(ToString::to_string);
        expect_that!(
            addresses.collect::<Vec<_>>(),
            elements_are![eq("office"), eq("192.0.2.50:8080")]
        );
        expect_that!(window.show(vec![]), some(eq(&Outcome::Paired(computer))));
        Ok(())
    }
}

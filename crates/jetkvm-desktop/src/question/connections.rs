//! What the connections to one computer say, and the one question at a time that the viewer asks for them.

use zeroize::Zeroizing;

use super::{Dialog, Gate, Outcome, Password, Question, Task, Work};
use crate::connection::{Answer, Decision, Pending, Status};
use crate::pairing::PairedComputer;
use crate::side::theme::Palette;
use crate::ways::{ByWay, Way};

/// The connections as the viewer knows them.
pub struct Connections {
    statuses: ByWay<Status>,
    /// The way in use.
    pub in_use: Option<Way>,
    /// What the connection on this way asks the user.
    dialog: Option<(Way, Dialog)>,
    /// What stands in the question for the password of the JetKVM.
    password: Password,
}

/// What the user answered to a question.
pub enum Reply {
    /// The password of the JetKVM.
    LogIn(Zeroizing<String>),
    Decide(Outcome),
}

impl Connections {
    pub fn new() -> Self {
        Self {
            statuses: ByWay {
                direct: Status::Connecting { failure: None },
                jetkvm: Status::Connecting { failure: None },
            },
            in_use: None,
            dialog: None,
            password: Password::default(),
        }
    }

    pub fn status(&self, way: Way) -> &Status {
        self.statuses.of(way)
    }

    /// Returns the way whose state the viewer shows and whose questions it asks: the one in use, or else
    /// the JetKVM's, which always leads to the target.
    ///
    /// While somebody else is connected directly, the JetKVM's leads nowhere before the user has decided.
    pub fn shown_way(&self) -> Way {
        self.in_use.unwrap_or(match self.statuses.direct {
            Status::Asking(_) => Way::Direct,
            _ => Way::JetKvm,
        })
    }

    /// Returns how the connection on the way that the viewer shows is doing.
    pub fn shown(&self) -> &Status {
        self.status(self.shown_way())
    }

    /// Forgets why the connection on that way failed before, as its picture shows that it works.
    pub fn works(&mut self) {
        if let Status::Connected { failure } = self.statuses.of_mut(self.shown_way()) {
            *failure = None;
        }
    }

    /// Takes the `status` of the connection on `way`, and asks what that asks about the computer `name`.
    pub fn take(&mut self, way: Way, status: Status, name: &str) {
        if way == Way::JetKvm && !matches!(status, Status::Connecting { failure: None }) {
            self.password.checked();
        }
        self.dialog.take_if(|(asked, _)| *asked == way);
        if let Status::Asking(Pending { request, .. }) = &status {
            self.dialog = Some((way, Dialog::new(name.to_owned(), Question::of(request))));
        }
        *self.statuses.of_mut(way) = status;
    }

    /// Returns what the JetKVM says to a password, where the viewer asks for that.
    ///
    /// Once the user has begun to enter one, that question stays in front of all others, also where the direct
    /// way comes up meanwhile, or the rest of the password would go there.
    fn gate(&self) -> Option<Gate> {
        let is_shown = self.shown_way() == Way::JetKvm;
        match &self.statuses.jetkvm {
            Status::PasswordRequired { reason, password }
                if is_shown || self.password.has_begun() =>
            {
                let reason = reason.clone();
                Some(match password {
                    Some(_) => Gate::Open { reason },
                    None => Gate::Shut {
                        reason: reason.unwrap_or_default(),
                    },
                })
            }
            Status::Connecting { failure: None } if is_shown && self.password.is_checking() => {
                Some(Gate::Checking {
                    meanwhile: "Connecting…",
                })
            }
            _ => None,
        }
    }

    /// Whether the viewer asks for the password of the JetKVM.
    pub fn asks_password(&self) -> bool {
        self.gate().is_some()
    }

    /// Whether the viewer asks the user something, which has the whole window and all that they enter.
    pub fn is_asking(&self) -> bool {
        self.dialog.is_some() || self.asks_password()
    }

    /// Draws the question, if there is one, and has `begin` do what that takes; returns the user's reply.
    pub fn show(
        &mut self,
        context: &egui::Context,
        begin: impl FnOnce(Task) -> Work,
    ) -> Option<Reply> {
        let palette = Palette::of(egui::Theme::Dark);
        if let Some(gate) = self.gate() {
            // Without it, something else would be there.
            let can_cancel = self.shown_way() != Way::JetKvm;
            let entered = self.password.show(context, &gate, can_cancel, &palette);
            return entered.map(Reply::LogIn);
        }
        let (_, dialog) = self.dialog.as_mut()?;
        dialog.show(context, &palette, begin).map(Reply::Decide)
    }

    /// Hands the connection that asked what the user replied; returns the computer that they paired.
    pub fn answer(&mut self, reply: Reply) -> Option<PairedComputer> {
        let outcome = match reply {
            Reply::LogIn(entered) => {
                if let Status::PasswordRequired { password, .. } = &mut self.statuses.jetkvm {
                    answer(password, entered);
                }
                return None;
            }
            Reply::Decide(outcome) => outcome,
        };
        let (way, _) = self.dialog.take()?;
        let (decision, paired) = match outcome {
            Outcome::Closed => (Decision::Cancelled, None),
            Outcome::Paired(computer) => (Decision::Paired(computer.key), Some(computer)),
            Outcome::TakeOver => (Decision::TakeOver, None),
            Outcome::Password(password) => (Decision::Password(password), None),
        };
        if let Status::Asking(Pending { answer: to, .. }) = self.statuses.of_mut(way) {
            answer(to, decision);
        }
        paired
    }

    /// Has the connection on `way` try again after it stopped.
    pub fn reconnect(&mut self, way: Way) {
        if let Status::Stopped { reconnect, .. } = self.statuses.of_mut(way) {
            answer(reconnect, ());
        }
    }
}

/// Gives the connection the user's answer to what the status asks, once.
fn answer<T>(answer: &mut Answer<T>, value: T) {
    if let Some(sender) = answer.take()
        && sender.send(value).is_err()
    {
        tracing::debug!("the connection no longer waits for the answer");
    }
}

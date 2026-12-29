//! What a viewer had begun as the user left its computer.

use crate::UserEvent;
use crate::config::Saving;
use crate::guest::{self, Delivery, Transfer};
use crate::machine::Sent;

/// What the viewer of a computer had begun, whose end nobody has told the user yet.
///
/// Nothing of it is done again, at the next computer least of all.
#[derive(Default)]
pub struct Unfinished {
    /// What an earlier viewer left us to say before we could present anything.
    pub previous: Option<String>,
    /// An accepted drop whose files never started.
    pub dropped: bool,
    /// What the computer is called.
    pub name: String,
    /// The last drop can still get answers while the viewer closes.
    pub transfers: Vec<Transfer>,
    pub paste: Option<u64>,
    pub missed: Missed,
    /// The power action that was under way.
    pub action: Option<Sent>,
    pub saving: Saving,
}

/// Transfer problems the viewer has yet to show.
#[derive(Default)]
pub struct Missed {
    pub paste_failed: bool,
    failed: usize,
    unconfirmed: usize,
}

impl Missed {
    pub fn count(&mut self, transfers: &[Transfer]) {
        for file in transfers {
            match file.outcome {
                Some(Delivery::Saved(_)) => {}
                Some(Delivery::Failed(_)) => self.failed += 1,
                Some(Delivery::Unknown(_)) | None => self.unconfirmed += 1,
            }
        }
    }
}

impl Unfinished {
    /// Takes the last news of the viewer.
    pub fn take(&mut self, event: UserEvent) {
        match event {
            #[cfg(target_os = "linux")]
            UserEvent::Drop(crate::wayland_drops::News::Files(Ok(paths))) if paths.is_empty() => {
                // A browser link can offer a list without a single local file.
                self.dropped = false;
            }
            UserEvent::Paste(update)
                if self.paste == Some(update.id)
                    && matches!(update.outcome, Some(Delivery::Saved(_))) =>
            {
                self.paste = None;
            }
            UserEvent::Transfer(update) => {
                guest::update(&mut self.transfers, update);
            }
            UserEvent::PowerSent(outcome) => {
                if let Some(action) = &mut self.action {
                    action.outcome = Some(outcome);
                }
            }
            UserEvent::SettingsSaved(saved) => self.saving.reported(saved),
            _ => {}
        }
    }

    /// Returns what did not end well or is not known to have, once nothing is under way any more.
    pub fn message(self) -> Option<String> {
        let Self {
            previous,
            dropped,
            name,
            transfers,
            paste,
            mut missed,
            action,
            saving,
        } = self;
        let mut said = Vec::new();
        if let Some(Sent { label, outcome }) = action
            && !matches!(outcome, Some(Ok(())))
        {
            said.push(format!("The outcome of {label} is unknown."));
        }
        if paste.is_some() {
            said.push("The paste to this computer was interrupted.".into());
        }
        if missed.paste_failed {
            said.push("Files were not saved on this computer.".into());
        }
        if dropped {
            said.push("The dropped files were not sent.".into());
        }
        missed.count(&transfers);
        match missed.failed {
            0 => {}
            1 => said.push("1 file was not sent.".into()),
            many => said.push(format!("{many} files were not sent.")),
        }
        match missed.unconfirmed {
            0 => {}
            1 => said.push("1 file may not have arrived.".into()),
            many => said.push(format!("{many} files may not have arrived.")),
        }
        if saving.pending > 0 {
            said.push("The settings may not have been saved.".into());
        } else if saving.problem().is_some() {
            said.push("The settings were not saved.".into());
        }
        if said.is_empty() {
            return previous;
        }
        let message = format!("{name}: {}", said.join(" "));
        Some(match previous {
            Some(previous) => format!("{previous} {message}"),
            None => message,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest::TransferUpdate;
    use googletest::prelude::*;
    use jetkvm_desktop_client::guest::Progress;

    fn left(files: &[&str]) -> Unfinished {
        let files = files.iter().zip(0..);
        let mut saving = Saving::default();
        saving.queued(Ok(()));
        Unfinished {
            name: "office".into(),
            transfers: files
                .map(|(name, id)| Transfer {
                    id,
                    name: (*name).into(),
                    progress: Progress::default(),
                    outcome: None,
                })
                .collect(),
            action: Some(Sent {
                label: "Force Off".into(),
                outcome: None,
            }),
            saving,
            ..Unfinished::default()
        }
    }

    fn news(id: u64, outcome: Delivery) -> UserEvent {
        UserEvent::Transfer(TransferUpdate {
            id,
            progress: Progress::default(),
            outcome: Some(outcome),
        })
    }

    #[test]
    fn only_a_completed_paste_clears_the_interruption() {
        let mut left = Unfinished {
            paste: Some(3),
            ..Unfinished::default()
        };
        let saved = |id| {
            UserEvent::Paste(TransferUpdate {
                id,
                progress: Progress::default(),
                outcome: Some(Delivery::Saved("Files".into())),
            })
        };
        left.take(saved(2));
        assert_eq!(left.paste, Some(3));
        left.take(saved(3));
        assert!(left.message().is_none());
    }

    /// What ended well after all needs no word.
    #[gtest]
    fn nothing_is_said_of_what_ended_well() {
        let mut left = left(&["a", "b"]);
        for event in [
            news(0, Delivery::Saved("a".into())),
            UserEvent::SettingsSaved(Ok(())),
            UserEvent::PowerSent(Ok(())),
            news(1, Delivery::Saved("b".into())),
        ] {
            left.take(event);
        }
        expect_that!(left.message(), none());
    }

    #[gtest]
    fn a_pending_drop_and_an_unseen_report_survive_a_switch() {
        let left = Unfinished {
            previous: Some("Earlier report.".into()),
            dropped: true,
            name: "office".into(),
            ..Unfinished::default()
        };
        expect_that!(
            left.message(),
            some(eq(
                "Earlier report. office: The dropped files were not sent."
            ))
        );
    }

    #[cfg(target_os = "linux")]
    #[gtest]
    fn only_a_successfully_read_empty_drop_is_silent() {
        use crate::wayland_drops::News;

        let report = |result| {
            let mut left = Unfinished {
                dropped: true,
                name: "desk".into(),
                ..Unfinished::default()
            };
            left.take(UserEvent::Drop(News::Files(result)));
            left.message()
        };
        expect_that!(report(Ok(Vec::new())), none());
        let failure = color_eyre::eyre::eyre!("timed out");
        expect_that!(
            report(Err(failure)),
            some(eq("desk: The dropped files were not sent."))
        );
    }

    #[gtest]
    fn a_new_drop_cannot_replace_an_unseen_outcome() {
        use crate::notices::{Message, Notices};

        let mut notices = Notices::default();
        let mut left = left(&["first"]);
        left.take(news(0, Delivery::Unknown("no answer".into())));
        notices.delivery(Message::UNCONFIRMED, std::time::Instant::now());
        notices.finish_drop(&mut left.transfers);
        expect_that!(left.transfers, len(eq(0)));

        left.transfers
            .push(Transfer::refused(1, "second".as_ref(), "offline".into()));
        notices.delivery(Message::FILE_FAILED, std::time::Instant::now());
        notices.finish_drop(&mut left.transfers);
        left.missed = notices.missed();
        left.take(UserEvent::SettingsSaved(Ok(())));
        left.take(UserEvent::PowerSent(Ok(())));
        expect_that!(
            left.message(),
            some(eq(
                "office: 1 file was not sent. 1 file may not have arrived."
            ))
        );
    }

    #[gtest]
    fn an_earlier_reply_cannot_clear_a_refused_change() {
        let mut left = left(&[]);
        left.saving.queued(Err("busy".into()));
        left.take(UserEvent::SettingsSaved(Ok(())));
        left.take(UserEvent::PowerSent(Ok(())));
        expect_that!(
            left.message(),
            some(eq("office: The settings were not saved."))
        );
    }

    /// What did not is said once, and what nobody knows is said as that.
    #[gtest]
    fn what_did_not_end_well_is_said() {
        let mut unknown = left(&["a", "b", "c", "d"]);
        unknown.take(news(0, Delivery::Saved("a".into())));
        unknown.take(news(1, Delivery::Unknown("the channel closed".into())));
        let text = "office: The outcome of Force Off is unknown. 3 files may not have arrived. The settings may not have been saved.";
        expect_that!(unknown.message(), some(eq(text)));

        let mut failed = left(&["a"]);
        failed.take(news(0, Delivery::Failed("the disk is full".into())));
        failed.take(UserEvent::PowerSent(Ok(())));
        failed.take(UserEvent::SettingsSaved(Err("it is read-only".into())));
        let text = "office: 1 file was not sent. The settings were not saved.";
        expect_that!(failed.message(), some(eq(text)));
    }
}

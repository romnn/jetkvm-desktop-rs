//! What a viewer had begun as the user left its computer.

use std::collections::HashSet;

use winit::event::DropEvent;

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
    /// A drop that could not be sent.
    pub dropped: bool,
    /// Only the IDs survive the switch so no session stays open for a late reply.
    pub pending_drops: HashSet<u32>,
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
    /// An empty list cancels only its own warning, even if another drop has overtaken it.
    pub fn on_drop(&mut self, event: DropEvent) {
        match event {
            DropEvent::Began(id) => {
                self.pending_drops.insert(id);
            }
            DropEvent::Files(id, entries) => {
                if self.pending_drops.remove(&id) && !entries.is_some_and(|list| list.is_empty()) {
                    self.dropped = true;
                }
            }
        }
    }

    /// Takes the last news of the viewer.
    pub fn take(&mut self, event: UserEvent) {
        match event {
            #[cfg(target_os = "linux")]
            UserEvent::Drop(event) => self.on_drop(event),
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
            pending_drops,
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
        if dropped || !pending_drops.is_empty() {
            said.push(guest::DROPPED.into());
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

    #[gtest]
    fn only_a_successfully_read_empty_drop_is_silent() {
        let report = |result| {
            let mut left = Unfinished {
                name: "desk".into(),
                ..Unfinished::default()
            };
            left.on_drop(DropEvent::Began(1));
            left.on_drop(DropEvent::Files(1, result));
            left.message()
        };
        expect_that!(report(Some(Vec::new())), none());
        expect_that!(
            report(Some(vec![Err(b"/plain".to_vec())])),
            some(eq("desk: The dropped files were not sent."))
        );
        expect_that!(
            report(None),
            some(eq("desk: The dropped files were not sent."))
        );
    }

    #[gtest]
    fn an_empty_list_clears_only_its_own_drop() {
        let mut left = Unfinished {
            name: "desk".into(),
            pending_drops: HashSet::from([1]),
            ..Unfinished::default()
        };
        left.on_drop(DropEvent::Began(2));
        left.on_drop(DropEvent::Files(2, Some(Vec::new())));
        expect_that!(
            left.message(),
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

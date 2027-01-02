//! What the viewer can switch for this connection, and what each click would do.

use jetkvm_desktop_client::state::VideoState;

use super::microphone::{Light, MicrophoneId, MicrophoneView, Switch};
use super::{AudioStatus, Output};
use crate::Playback;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Change {
    Mute(bool),
    Record(MicrophoneId),
    Stop(MicrophoneId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    On(Change),
    Off(Change),
    Stopping,
    Denied(By),
    Unavailable,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Viewer,
    Computer,
    SignIn,
}

#[derive(Debug, Clone)]
pub struct Controls {
    pub sound: Control,
    pub microphone: Control,
    /// The device can still be closing after the session and its switch are gone.
    pub light: Light,
    pub sound_note: Option<String>,
    pub microphone_note: Option<String>,
}

impl Controls {
    /// Says what can be switched now, where `jetkvm_stands_in` for the direct connection that the user set up.
    pub fn new(
        playback: Playback,
        video: &VideoState,
        status: Option<&AudioStatus>,
        muted: bool,
        jetkvm_stands_in: bool,
        voice: MicrophoneView<'_>,
    ) -> Self {
        let sound_denied = denied(
            playback.allow_sound,
            video.guest_sound_allowed,
            video.before_sign_in,
        );
        let (sound, sound_note) = match (sound_denied, status) {
            (Some(by), _) => (Control::Denied(by), None),
            (None, None) => (Control::Missing, None),
            (None, Some(status)) => status.control(muted, jetkvm_stands_in),
        };
        let microphone = voice.control(playback, video);
        let microphone_note = match microphone {
            Control::Denied(_) => None,
            _ => voice.note.map(str::to_owned),
        };
        Self {
            sound,
            microphone,
            light: voice.light,
            sound_note,
            microphone_note,
        }
    }

    pub fn offers(&self, change: Change) -> bool {
        self.sound.change() == Some(change) || self.microphone.change() == Some(change)
    }

    pub fn restriction(&self) -> Option<String> {
        use Control::Denied;
        let (what, by) = match (self.sound, self.microphone) {
            (Denied(By::Viewer), Denied(voice)) if voice != By::Viewer => {
                return Some(format!("Sound off here, microphone {}.", voice.place()));
            }
            (Denied(sound), Denied(By::Viewer)) if sound != By::Viewer => {
                return Some(format!("Microphone off here, sound {}.", sound.place()));
            }
            (Denied(by), Denied(_)) => ("Sound and microphone", by),
            (Denied(by), _) => ("Sound", by),
            (_, Denied(by)) => ("Microphone", by),
            _ => return None,
        };
        Some(format!("{what} off {}.", by.place()))
    }
}

fn denied(local: bool, remote: Option<bool>, before_sign_in: bool) -> Option<By> {
    match (local, remote) {
        (false, _) => Some(By::Viewer),
        (_, Some(false)) if before_sign_in => Some(By::SignIn),
        (_, Some(false)) => Some(By::Computer),
        _ => None,
    }
}

impl MicrophoneView<'_> {
    pub fn control(&self, playback: Playback, video: &VideoState) -> Control {
        match denied(
            playback.allow_microphone,
            video.guest_microphone_allowed,
            video.before_sign_in,
        ) {
            Some(by) => Control::Denied(by),
            None => Control::microphone(self.switch, self.light),
        }
    }
}

impl By {
    fn place(self) -> &'static str {
        match self {
            Self::Viewer => "in this viewer",
            Self::Computer => "in OS Services",
            Self::SignIn => "until sign-in",
        }
    }
}

impl Control {
    pub fn microphone(switch: Switch, light: Light) -> Self {
        match (switch, light) {
            (Switch::Missing, _) => Self::Missing,
            (Switch::Blocked, _) => Self::Unavailable,
            (Switch::Offered(_), Light::Stopping) => Self::Stopping,
            (Switch::Offered(id), Light::On) => Self::On(Change::Stop(id)),
            (Switch::Offered(id), Light::Off) => Self::Off(Change::Record(id)),
        }
    }

    pub fn is_on(self) -> bool {
        matches!(self, Self::On(_))
    }

    pub fn change(self) -> Option<Change> {
        match self {
            Self::On(change) | Self::Off(change) => Some(change),
            Self::Stopping | Self::Denied(_) | Self::Unavailable | Self::Missing => None,
        }
    }
}

impl AudioStatus {
    fn control(&self, muted: bool, jetkvm_stands_in: bool) -> (Control, Option<String>) {
        let note = match &self.output {
            Output::Off(reason) => {
                return (
                    Control::Unavailable,
                    Some(format!("Audio is off for this connection: {reason}.")),
                );
            }
            Output::Silent(reason) => Some(format!("Audio is silent: {reason}.")),
            // The target may start sending later, so the user can mute it now.
            Output::Ready if self.enabled == Some(false) && self.codec.is_none() => Some(
                "The computer sends no audio. On a JetKVM, check Audio & Camera in the web interface."
                    .into(),
            ),
            // A JetKVM sends nothing also while the computer is quiet, so nobody can tell that it plays elsewhere.
            Output::Ready if jetkvm_stands_in => Some(
                "Through the JetKVM, you hear only what the computer plays to the JetKVM's sound card."
                    .into(),
            ),
            Output::Ready => None,
        };
        let switch = if muted {
            Control::Off(Change::Mute(false))
        } else {
            Control::On(Change::Mute(true))
        };
        (switch, note)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jetkvm_desktop_client::audio::AudioCodec;
    use jetkvm_desktop_video::Acceleration;

    #[test]
    fn sound_can_be_muted_before_the_target_starts_sending() {
        let mut status = AudioStatus {
            enabled: Some(false),
            codec: None,
            output: Output::Ready,
        };
        let (sound, note) = status.control(false, false);
        assert_eq!(sound, Control::On(Change::Mute(true)));
        assert!(note.is_some());
        let muted = Control::Off(Change::Mute(false));
        assert_eq!(status.control(true, false), (muted, note));

        status.codec = Some(AudioCodec::Opus);
        assert_eq!(status.control(true, false), (muted, None));
    }

    /// Only who set up the direct way expects the sound of it, and another reason for the silence comes first.
    #[test]
    fn the_sound_switch_says_that_the_jetkvm_stands_in() {
        let mut status = AudioStatus {
            enabled: Some(true),
            codec: None,
            output: Output::Ready,
        };
        let note = |status: &AudioStatus, stands_in| {
            let (_, note) = status.control(false, stands_in);
            note.unwrap_or_default()
        };
        assert_eq!(note(&status, false), "");
        assert!(note(&status, true).starts_with("Through the JetKVM"));
        status.enabled = Some(false);
        assert_eq!(note(&status, true), note(&status, false));
    }

    #[test]
    fn the_switches_explain_which_computer_refuses_each_direction() {
        let playback = Playback {
            acceleration: Acceleration::Hardware,
            allow_sound: true,
            allow_microphone: true,
            tearing: true,
        };
        let status = AudioStatus {
            enabled: Some(true),
            codec: None,
            output: Output::Ready,
        };
        let id = MicrophoneId(3);
        let voice = MicrophoneView {
            switch: Switch::Offered(id),
            ..MicrophoneView::default()
        };
        let controls = |settings, video: &VideoState| {
            Controls::new(settings, video, Some(&status), true, false, voice)
        };
        let mut video = VideoState::default();
        let allowed = controls(playback, &video);
        assert_eq!(allowed.sound, Control::Off(Change::Mute(false)));
        assert_eq!(allowed.microphone, Control::Off(Change::Record(id)));
        assert_eq!(allowed.restriction(), None);

        video.guest_sound_allowed = Some(false);
        let local = Playback {
            allow_microphone: false,
            ..playback
        };
        let mixed = controls(local, &video);
        assert_eq!(mixed.sound, Control::Denied(By::Computer));
        assert_eq!(mixed.microphone, Control::Denied(By::Viewer));
        assert!(!mixed.offers(Change::Mute(false)));
        assert!(!mixed.offers(Change::Record(id)));
        assert_eq!(mixed.sound_note, None);

        video.guest_microphone_allowed = Some(false);
        video.before_sign_in = true;
        let denied = Controls::new(
            playback,
            &video,
            None,
            false,
            false,
            MicrophoneView::default(),
        );
        assert_eq!(
            denied.restriction().as_deref(),
            Some("Sound and microphone off until sign-in.")
        );
    }
}

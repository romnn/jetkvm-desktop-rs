//! The desktop keeps one window focused even when another viewer gets the keys (ADR 88).
//! Only the focused viewer listens, and a pointer crossing starts one ordered conversation.

use std::io::{self, Read as _, Write as _};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant as Clock};

use jetkvm_desktop_client::hid::{KeyUsage, MouseButtons};
use jetkvm_desktop_client::state::GuestOs;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq as _;
use tempfile::NamedTempFile;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use winit::event::KeyEvent;
use winit::keyboard::ModifiersState;

use crate::clipboard::CopyArrival;
use crate::input::Stroke;
use crate::native::Facts;
use crate::tasks::Tasks;
use crate::{UserEvent, WindowProxy};

#[derive(Serialize, Deserialize)]
pub enum Message {
    Pointing(bool),
    MediaKeys(Option<GuestOs>),
    Grant(bool),
    ClipboardDone {
        turn: u64,
        copy: CopyArrival,
    },
    Finish,
    ExitFullScreen,
    Key {
        stroke: Stroke,
        repeat: bool,
    },
    CapsLock,
    #[cfg(target_os = "linux")]
    CancelSuper,
}

pub enum NativeKey {
    Window(KeyEvent, ModifiersState, bool),
    #[cfg(target_os = "macos")]
    Modifiers(ModifiersState),
    #[cfg(windows)]
    Captured(Stroke),
    CapsLock,
}

pub struct NativeHandover {
    pub held: Vec<KeyUsage>,
    pub keys: Vec<NativeKey>,
    pub deadline: Clock,
}

impl NativeHandover {
    pub fn new(held: Vec<KeyUsage>) -> Self {
        Self {
            held,
            keys: Vec::new(),
            deadline: Clock::now() + PATIENCE,
        }
    }

    pub fn push(&mut self, key: impl FnOnce() -> NativeKey) -> bool {
        if self.keys.len() == QUEUE_SIZE || Clock::now() >= self.deadline {
            return false;
        }
        self.keys.push(key());
        true
    }
}

pub struct Link {
    pub focused: bool,
    granted: bool,
    /// Both sides know whether the pointer is over the window without native focus.
    pub pointing: bool,
    /// The target OS that takes consumer media keys on the unfocused viewer.
    pub media_key_system: Option<GuestOs>,
    /// The focused viewer sent the last forwarded event, or its peer has consumed it.
    pub finished: bool,
    pub native: Option<NativeHandover>,
    /// Both viewers count grants in the sender's order so a late reply cannot settle a new grant.
    pub turn: u64,
    connected: Arc<AtomicBool>,
    incoming: mpsc::Receiver<Message>,
    outgoing: mpsc::Sender<Message>,
    task: AbortHandle,
    proxy: WindowProxy,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Link {
    pub fn start(focused: bool, tasks: &mut Tasks, proxy: WindowProxy) -> Self {
        Self::open(focused, tasks, proxy, desktop)
    }

    fn open(
        focused: bool,
        tasks: &mut Tasks,
        proxy: WindowProxy,
        desktop: impl FnOnce() -> io::Result<PathBuf> + Send + 'static,
    ) -> Self {
        let (outgoing, mut sent) = mpsc::channel(QUEUE_SIZE);
        let (received, incoming) = mpsc::channel(QUEUE_SIZE);
        let connected = Arc::new(AtomicBool::new(false));
        let task = tasks.spawn({
            let proxy = proxy.clone();
            let connected = Arc::clone(&connected);
            async move {
                let open = async {
                    let path = desktop()?;
                    if focused {
                        listen(&path).await
                    } else {
                        loop {
                            if let Ok(Ok(stream)) = timeout(PATIENCE, connect(&path)).await {
                                break Ok(stream);
                            }
                            sleep(Duration::from_millis(100)).await;
                        }
                    }
                };
                let result = match open.await {
                    Ok(stream) => {
                        connected.store(true, Ordering::Release);
                        exchange(stream, &mut sent, &received, &proxy).await
                    }
                    // Retry a failed listener on the next focus change.
                    Err(err) if focused => {
                        tracing::warn!(%err, "the keyboard cannot follow the mouse");
                        return;
                    }
                    Err(err) => Err(err),
                };
                if let Err(err) = result {
                    tracing::debug!(%err, "no other viewer for this keyboard");
                }
                drop(received);
                proxy.tell(UserEvent::Keyboard);
            }
        });
        Self {
            focused,
            granted: focused,
            pointing: false,
            media_key_system: None,
            finished: false,
            native: None,
            turn: 0,
            connected,
            incoming,
            outgoing,
            task,
            proxy,
        }
    }

    /// The focused window settles crossings even when it hears of the entry before the exit.
    pub fn follow(&mut self, here: bool, buttons: MouseButtons) -> bool {
        if !self.focused {
            if self.pointing != here {
                self.pointing = here;
                self.send(Message::Pointing(here));
            }
            return false;
        }
        let keep = here || !self.pointing || buttons != MouseButtons::default();
        if self.granted == keep {
            return false;
        }
        self.grant(keep);
        self.send(Message::Grant(!keep));
        true
    }

    pub fn sync_media_key_system(&mut self, system: Option<GuestOs>) {
        if !self.focused && !self.finished && self.media_key_system != system {
            self.media_key_system = system;
            self.send(Message::MediaKeys(system));
        }
    }

    pub fn grant(&mut self, here: bool) {
        self.granted = here;
        self.turn += 1;
    }

    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    pub fn awaiting_finish(&self, native_focus: bool) -> bool {
        native_focus && !self.focused && !self.finished && self.connected()
    }

    pub fn has_keyboard(&self) -> bool {
        self.granted && !self.finished
    }

    pub fn forwards_keys(&self) -> bool {
        self.focused && !self.finished && !self.granted
    }

    /// With a live grant, the click already belongs to this viewer when native focus arrives.
    pub fn on_native_focus(&self, facts: &mut Facts) {
        if !self.focused && self.has_keyboard() {
            facts.already_had_keyboard();
        }
    }

    pub fn acknowledge(&self, mut done: watch::Receiver<Option<CopyArrival>>, tasks: &mut Tasks) {
        let turn = self.turn;
        let outgoing = self.outgoing.clone();
        tasks.spawn(async move {
            let copy =
                match timeout(crate::guest::PASTE_PATIENCE, done.wait_for(Option::is_some)).await {
                    Ok(Ok(copy)) => copy.unwrap_or(CopyArrival::Failed),
                    _ => CopyArrival::Failed,
                };
            let _ = outgoing.send(Message::ClipboardDone { turn, copy }).await;
        });
    }

    /// The last forwarded stroke always precedes the end of native input here.
    pub fn finish(&mut self) {
        self.finished = true;
        self.send(Message::Finish);
    }

    pub fn send(&mut self, message: Message) {
        // A lost release would leave a key down until the next session.
        if self.outgoing.try_send(message).is_err() {
            self.incoming.close();
            self.task.abort();
            self.proxy.tell(UserEvent::Keyboard);
        }
    }

    pub fn next(&mut self) -> Result<Message, mpsc::error::TryRecvError> {
        self.incoming.try_recv()
    }
}

const PATIENCE: Duration = Duration::from_secs(1);
const QUEUE_SIZE: usize = 256;

async fn exchange(
    mut stream: TcpStream,
    sent: &mut mpsc::Receiver<Message>,
    received: &mpsc::Sender<Message>,
    proxy: &WindowProxy,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let (mut reader, mut writer) = stream.split();
    let read = async {
        let mut buffer = [0; 512];
        loop {
            let length = usize::from(reader.read_u16().await?);
            let frame = buffer.get_mut(..length).ok_or(io::ErrorKind::InvalidData)?;
            timeout(PATIENCE, reader.read_exact(frame)).await??;
            let message = serde_json::from_slice(frame)?;
            received
                .try_send(message)
                .map_err(|_| io::ErrorKind::WouldBlock)?;
            proxy.tell(UserEvent::Keyboard);
        }
    };
    let write = async {
        let mut finish_by = None;
        loop {
            let message = tokio::select! {
                message = sent.recv() => match message {
                    Some(message) => message,
                    None => return Ok(()),
                },
                () = async {
                    if let Some(deadline) = finish_by {
                        sleep_until(deadline).await;
                    }
                }, if finish_by.is_some() => return Ok(()),
            };
            if matches!(message, Message::Finish) {
                // The departure can still have a clipboard reply to send.
                finish_by = Some(Instant::now() + crate::guest::PASTE_PATIENCE);
            }
            let frame = serde_json::to_vec(&message)?;
            let length = u16::try_from(frame.len()).map_err(|_| io::ErrorKind::InvalidData)?;
            timeout(PATIENCE, async {
                writer.write_u16(length).await?;
                writer.write_all(&frame).await
            })
            .await??;
        }
    };
    tokio::select! {
        result = read => result,
        result = write => result,
    }
}

/// A loopback port belongs to the whole machine, including other logins.
/// Each end proves it read the private file before either accepts a key.
async fn listen(path: &Path) -> io::Result<TcpStream> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(directory)?;
    let mut file = NamedTempFile::new_in(directory)?;
    let mut viewer = [0; 32];
    let mut keyboard = [0; 32];
    getrandom::fill(&mut viewer).map_err(io::Error::other)?;
    getrandom::fill(&mut keyboard).map_err(io::Error::other)?;
    file.write_all(&listener.local_addr()?.port().to_be_bytes())?;
    file.write_all(&viewer)?;
    file.write_all(&keyboard)?;
    // After a crash the port in the file may belong to another program.
    file.as_file().try_lock_shared()?;
    // Windows refuses to replace an invitation while another viewer still holds it open.
    let deadline = Instant::now() + PATIENCE;
    let invitation = loop {
        match file.persist(path) {
            Ok(invitation) => break invitation,
            Err(err)
                if err.error.kind() == io::ErrorKind::PermissionDenied
                    && Instant::now() < deadline =>
            {
                file = err.file;
                sleep(Duration::from_millis(50)).await;
            }
            Err(err) => return Err(err.error),
        }
    };
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut proof = [0; 32];
        if matches!(
            timeout(PATIENCE, stream.read_exact(&mut proof)).await,
            Ok(Ok(_))
        ) && bool::from(viewer.ct_eq(&proof))
        {
            drop(invitation);
            stream.write_all(&keyboard).await?;
            return Ok(stream);
        }
    }
}

async fn connect(path: &Path) -> io::Result<TcpStream> {
    let mut file = std::fs::File::open(path)?;
    if !matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)) {
        return Err(io::ErrorKind::NotConnected.into());
    }
    let mut port = [0; 2];
    let mut viewer = [0; 32];
    let mut keyboard = [0; 32];
    file.read_exact(&mut port)?;
    file.read_exact(&mut viewer)?;
    file.read_exact(&mut keyboard)?;
    drop(file);
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, u16::from_be_bytes(port))).await?;
    stream.write_all(&viewer).await?;
    let mut proof = [0; 32];
    stream.read_exact(&mut proof).await?;
    if !bool::from(keyboard.ct_eq(&proof)) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(stream)
}

fn desktop() -> io::Result<PathBuf> {
    let directory = dirs::runtime_dir()
        .or_else(dirs::cache_dir)
        .ok_or(io::ErrorKind::NotFound)?;
    #[cfg(unix)]
    let session = {
        use std::hash::{DefaultHasher, Hash as _, Hasher as _};
        let mut hash = DefaultHasher::new();
        for name in ["XDG_SESSION_ID", "WAYLAND_DISPLAY", "DISPLAY"] {
            std::env::var_os(name).hash(&mut hash);
        }
        hash.finish()
    };
    #[cfg(windows)]
    let session = {
        use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        let mut id = 0;
        // SAFETY: the output is a writable session number for the current process.
        #[expect(
            unsafe_code,
            reason = "Windows supplies the login session through a C interface"
        )]
        unsafe { ProcessIdToSessionId(std::process::id(), &raw mut id) }
            .map_err(io::Error::other)?;
        id
    };
    Ok(directory
        .join(crate::NAME)
        .join(format!("keyboard-{session}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{
        Keys,
        tests::{deliver, stroke},
    };
    use color_eyre::eyre;
    use googletest::prelude::*;
    use jetkvm_desktop_client::hid::ClientMessage;
    use winit::event::ElementState::{Pressed, Released};
    use winit::event::{DeviceId, MouseButton, WindowEvent};
    use winit::keyboard::KeyCode::{KeyA, KeyB, ShiftLeft, ShiftRight};

    #[tokio::test]
    async fn two_viewers_share_one_keyboard_until_the_window_closes() -> eyre::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("keyboard");
        let proxy = WindowProxy::new(|_| Ok(()));
        let mut tasks = Tasks::new(tokio::runtime::Handle::current());
        let published = path.clone();
        let mut first = Link::open(true, &mut tasks, proxy.clone(), move || Ok(published));
        timeout(Duration::from_secs(5), async {
            while !path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await?;

        // Knowing the port alone cannot take the keyboard.
        let mut port = [0; 2];
        std::fs::File::open(&path)?.read_exact(&mut port)?;
        let mut stranger =
            TcpStream::connect((Ipv4Addr::LOCALHOST, u16::from_be_bytes(port))).await?;
        stranger.write_all(&[0; 32]).await?;
        assert_eq!(timeout(PATIENCE, stranger.read(&mut port)).await??, 0);

        let request = path.clone();
        let mut second = Link::open(false, &mut tasks, proxy, move || Ok(request));
        let up = MouseButtons::default();
        second.follow(true, up);
        assert!(matches!(
            timeout(PATIENCE, first.incoming.recv()).await?,
            Some(Message::Pointing(true))
        ));
        first.pointing = true;
        // The entry can arrive first, and a drag still belongs to the first picture.
        assert!(!first.follow(true, up));
        assert!(!first.follow(false, MouseButtons::PRIMARY));
        assert!(first.follow(false, up));
        assert!(!first.has_keyboard());
        first.send(Message::Key {
            stroke: stroke(KeyA, Pressed),
            repeat: false,
        });
        assert!(first.follow(true, up));
        first.send(Message::Key {
            stroke: stroke(KeyA, Released),
            repeat: false,
        });

        // The release travels on the same connection after the pointer has come back.
        for (grant, state) in [(true, Pressed), (false, Released)] {
            assert!(
                matches!(timeout(PATIENCE, second.incoming.recv()).await?, Some(Message::Grant(on)) if on == grant)
            );
            assert!(
                matches!(timeout(PATIENCE, second.incoming.recv()).await?, Some(Message::Key { stroke: key, repeat: false }) if key.code() == Some(KeyA) && key.state == state)
            );
        }
        drop(first);
        assert!(timeout(PATIENCE, second.incoming.recv()).await?.is_none());
        tasks.end().await;
        assert!(
            matches!(connect(&path).await, Err(err) if err.kind() == io::ErrorKind::NotConnected)
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_focusing_click_uses_a_live_grant_and_keeps_its_held_shift() -> eyre::Result<()> {
        let usage = |code| crate::keymap::usage(code).unwrap();
        let key = |stroke| Message::Key {
            stroke,
            repeat: false,
        };
        let up = |key| ClientMessage::Keypress {
            key,
            pressed: false,
        };
        for focus_first in [true, false] {
            let directory = tempfile::tempdir()?;
            let path = directory.path().join("keyboard");
            let proxy = WindowProxy::new(|_| Ok(()));
            let mut tasks = Tasks::new(tokio::runtime::Handle::current());
            let invitation = path.clone();
            let mut first = Link::open(true, &mut tasks, proxy.clone(), move || Ok(invitation));
            let mut second = Link::open(false, &mut tasks, proxy, move || Ok(path));
            second.follow(true, MouseButtons::default());
            assert!(matches!(
                timeout(PATIENCE, first.incoming.recv()).await?,
                Some(Message::Pointing(true))
            ));

            let mut keys = Keys::default();
            let mut facts = Facts::default();
            second.grant(true);
            let (shift_usage, right_shift_usage, held_usage) =
                (usage(ShiftLeft), usage(ShiftRight), usage(KeyB));
            for press in [
                stroke(ShiftLeft, Pressed),
                stroke(ShiftRight, Pressed),
                stroke(KeyB, Pressed),
            ] {
                first.send(key(press));
                let Some(Message::Key { stroke, .. }) =
                    timeout(PATIENCE, second.incoming.recv()).await?
                else {
                    eyre::bail!("missing forwarded press");
                };
                assert_eq!(deliver(&mut keys, stroke, &[]).len(), 1);
            }

            // Right Shift is released before native focus changes, while Left Shift and B stay down.
            first.send(key(stroke(ShiftRight, Released)));
            if focus_first {
                assert!(second.awaiting_finish(true));
                facts.take(&WindowEvent::Focused(true));
                second.on_native_focus(&mut facts);
                second.native = Some(NativeHandover::new(vec![shift_usage, held_usage]));
            }
            first.finish();
            let Some(Message::Key {
                stroke: release, ..
            }) = timeout(PATIENCE, second.incoming.recv()).await?
            else {
                eyre::bail!("missing forwarded release");
            };
            assert_eq!(deliver(&mut keys, release, &[]), [up(right_shift_usage)]);
            assert!(matches!(
                timeout(PATIENCE, second.incoming.recv()).await?,
                Some(Message::Finish)
            ));
            second.finished = true;
            assert!(!second.has_keyboard());
            assert!(!second.awaiting_finish(true));

            let native = second.native.take();
            let confirmed = native
                .as_ref()
                .map_or(&[][..], |native| native.held.as_slice());
            let releases = keys.release_unconfirmed(confirmed, &[]);
            if focus_first {
                assert_that!(releases, is_empty());
            } else {
                assert_eq!(releases, [up(shift_usage), up(held_usage)]);
                facts.take(&WindowEvent::Focused(true));
                second.on_native_focus(&mut facts);
            }
            let click = WindowEvent::MouseInput {
                device_id: DeviceId::dummy(),
                state: Pressed,
                button: MouseButton::Left,
            };
            facts.take(&click);
            assert_eq!(facts.can_press(false, true), focus_first);
            assert_that!(
                deliver(&mut keys, stroke(ShiftRight, Released), &[]),
                is_empty()
            );
            let native_shift_release = deliver(&mut keys, stroke(ShiftLeft, Released), &[]);
            let native_release = deliver(&mut keys, stroke(KeyB, Released), &[]);
            if focus_first {
                assert_eq!(native_shift_release, [up(shift_usage)]);
                assert_eq!(native_release, [up(held_usage)]);
            } else {
                assert_that!(native_shift_release, is_empty());
                assert_that!(native_release, is_empty());
            }
            assert!(!keys.has_presses());
            drop(second);
            drop(first);
            tasks.end().await;
        }
        Ok(())
    }

    #[test]
    fn a_stalled_peer_cannot_build_a_native_key_backlog() {
        let mut native = NativeHandover::new(Vec::new());
        for _ in 0..QUEUE_SIZE {
            assert!(native.push(|| NativeKey::CapsLock));
        }
        assert!(!native.push(|| NativeKey::CapsLock));
        native.keys.clear();
        native.deadline = Clock::now();
        assert!(!native.push(|| NativeKey::CapsLock));
    }

    #[test]
    fn each_release_follows_its_press_even_when_the_keys_overlap() {
        let mut first = Keys::default();
        let mut second = Keys::default();
        for (code, state, away, forwarded) in [
            (KeyA, Pressed, false, false),
            (KeyB, Pressed, true, true),
            (KeyA, Released, true, false),
            (KeyB, Released, false, true),
        ] {
            let event = stroke(code, state);
            assert_eq!(first.forward(event, false, away), forwarded);
            let owner = if forwarded { &mut second } else { &mut first };
            assert_eq!(
                deliver(owner, event, &[]),
                [ClientMessage::Keypress {
                    key: crate::keymap::usage(code).unwrap(),
                    pressed: state == Pressed
                }]
            );
        }
        assert!(!first.has_presses() && !second.has_presses());
    }

    #[test]
    fn losing_the_other_viewer_never_replays_its_key() {
        let mut keys = Keys::default();
        let down = stroke(KeyA, Pressed);
        assert!(keys.forward(down, false, true));
        assert!(keys.forward(down, true, false));
        // Releasing this target's keys for a clicked shortcut keeps forwarded releases intact.
        let _ = keys.release();
        assert!(keys.forward(stroke(KeyA, Released), false, false));
        assert!(keys.forward(down, false, true));
        keys.stop_forwarding();
        assert!(!keys.forward(down, false, true));
        assert_that!(deliver(&mut keys, down, &[]), is_empty());
        let up = stroke(KeyA, Released);
        assert!(!keys.forward(up, false, true));
        assert_that!(deliver(&mut keys, up, &[]), is_empty());
        assert!(keys.forward(down, false, true));
    }
}

//! A selection copied in the computer's file manager, over one ordered data channel.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::timeout;

use crate::discovery::Kind;
use crate::guest::Progress;
use crate::session::{ChannelMessage, DataChannel, Session};

const IDLE: Duration = Duration::from_secs(30);
const WINDOW: u64 = 512 * 1024;

/// Whether the current direct connection offers files from its clipboard.
#[must_use]
pub fn offered(session: &Session) -> bool {
    session.kind() == Kind::Computer
        && session
            .device_state()
            .borrow()
            .video
            .guest_file
            .is_some_and(|files| files.send)
}

/// Saves the selection in a new folder under Downloads, reporting bytes written across all files.
/// The file worker asks for the destination once the computer supplies the list.
/// Dropping the future closes the channel and discards the incomplete folder.
///
/// # Errors
///
/// Fails if the computer has no selection, a name or message is invalid, a disk operation fails or the transfer stalls.
pub async fn paste(
    session: &Session,
    downloads: fn() -> io::Result<PathBuf>,
    progress: impl FnMut(Progress) + Send + 'static,
) -> io::Result<PathBuf> {
    if !offered(session) {
        return Err(io::Error::other("the computer does not offer files"));
    }
    let channel = session
        .open_channel("guest-file-paste")
        .await
        .map_err(io::Error::other)?;
    // One blocking worker owns all the file handles, including their cleanup on cancellation.
    let (mut result, wait) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                biased;
                () = result.closed() => {}
                folder = receive(channel, downloads, progress) => drop(result.send(folder)),
            }
        });
    });
    Ok(wait.await.map_err(io::Error::other)??.keep())
}

#[derive(Deserialize)]
struct Entry {
    parent: usize,
    name: String,
    size: Option<u64>,
}

struct Incoming {
    id: u32,
    file: File,
    left: u64,
}

pub(crate) async fn receive(
    mut channel: DataChannel,
    downloads: impl FnOnce() -> io::Result<PathBuf>,
    mut report: impl FnMut(Progress),
) -> io::Result<TempDir> {
    let Control::Entries(entries) = control(&mut channel).await? else {
        return Err(io::Error::other("missing file list"));
    };
    let downloads = downloads()?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let folder = builder.prefix("Files ").tempdir_in(downloads)?;
    let files = prepare(folder.path(), entries)?;
    let size = files
        .iter()
        .try_fold(0u64, |sum, file| sum.checked_add(file.left))
        .ok_or_else(|| io::Error::other("selection too large"))?;
    let mut progress = Progress { sent: 0, size };
    report(progress);
    let mut credit = 0;
    for mut file in files {
        while file.left > 0 {
            if credit <= WINDOW * 3 / 4 && size - progress.sent > credit {
                grant(&channel, WINDOW - credit).await?;
                credit = WINDOW;
            }
            let ChannelMessage::Binary(bytes) = next(&mut channel).await? else {
                return Err(io::Error::other("file transfer interrupted"));
            };
            let written = file.chunk(&bytes, credit)?;
            credit -= written;
            progress.sent += written;
            report(progress);
        }
    }
    if !matches!(control(&mut channel).await?, Control::Done(true)) {
        return Err(io::Error::other("the computer did not finish the copy"));
    }
    Ok(folder)
}

/// Each parent names a folder we just created, by its one-based position in the list.
/// Nothing already in Downloads can become a parent or be overwritten.
fn prepare(root: &Path, entries: Vec<Entry>) -> io::Result<Vec<Incoming>> {
    if !(1..=256).contains(&entries.len()) {
        return Err(io::Error::other("expected 1 to 256 files and folders"));
    }
    let mut folders = vec![Some(root.to_owned())];
    let mut files = Vec::new();
    for (id, entry) in (1u32..).zip(entries) {
        let parent = folders
            .get(entry.parent)
            .and_then(Option::as_ref)
            .ok_or_else(|| io::Error::other("unknown folder"))?;
        if !valid(&entry.name) {
            return Err(io::Error::other("invalid file name"));
        }
        let path = parent.join(entry.name);
        if let Some(left) = entry.size {
            let file = File::create_new(&path)?;
            mark_download(&path);
            files.push(Incoming { id, file, left });
            folders.push(None);
        } else {
            fs::create_dir(&path)?;
            folders.push(Some(path));
        }
    }
    Ok(files)
}

fn valid(name: &str) -> bool {
    let forbidden = |c: char| {
        c.is_control()
            || matches!(c, '/' | '\\' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    !matches!(name, "" | "." | "..")
        && !name.contains(forbidden)
        && (!cfg!(windows) || windows_name(name))
}

fn windows_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let port = |prefix| {
        stem.strip_prefix(prefix)
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    };
    !matches!(
        stem.as_str(),
        "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
    ) && !port("COM")
        && !port("LPT")
        && !name.ends_with(['.', ' '])
        && !name.contains(|c| r#"<>:"|?*"#.contains(c))
}

// Some file systems cannot store the system's download mark.
#[cfg(windows)]
fn mark_download(path: &Path) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    drop(fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n"));
}

#[cfg(target_os = "macos")]
fn mark_download(path: &Path) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mark = format!("0081;{now:08x};jetkvm-desktop;");
    drop(xattr::set(path, "com.apple.quarantine", mark.as_bytes()));
}

#[cfg(not(any(windows, target_os = "macos")))]
fn mark_download(_: &Path) {}

impl Incoming {
    fn chunk(&mut self, bytes: &[u8], credit: u64) -> io::Result<u64> {
        let Some((id, data)) = bytes.split_first_chunk() else {
            return Err(io::Error::other("missing file number"));
        };
        let length = data.len() as u64;
        if u32::from_le_bytes(*id) != self.id
            || !(1..=65524).contains(&length)
            || length > self.left.min(credit)
        {
            return Err(io::Error::other("unexpected file data"));
        }
        self.file.write_all(data)?;
        self.left -= length;
        Ok(length)
    }
}

async fn grant(channel: &DataChannel, bytes: u64) -> io::Result<()> {
    timeout(IDLE, channel.send_text(json!({"bytes": bytes}).to_string()))
        .await?
        .map_err(io::Error::other)
}

async fn next(channel: &mut DataChannel) -> io::Result<ChannelMessage> {
    let delivery = timeout(IDLE, channel.recv())
        .await?
        .ok_or_else(|| io::Error::other("connection closed"))?;
    let (message, _) = delivery.into_parts();
    Ok(message)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Control {
    Entries(Vec<Entry>),
    Error(String),
    Done(bool),
}

async fn control(channel: &mut DataChannel) -> io::Result<Control> {
    let mut message = next(channel).await?;
    if message == ChannelMessage::Open {
        message = next(channel).await?;
    }
    let ChannelMessage::Text(text) = message else {
        return Err(io::Error::other("file transfer interrupted"));
    };
    match serde_json::from_str(&text)? {
        Control::Error(reason) => Err(io::Error::other(reason)),
        message => Ok(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::VideoState;

    #[test]
    fn only_a_new_service_offers_a_paste() {
        for (report, offered) in [
            (json!({"receive": true}), false),
            (json!({"receive": true, "send": true}), true),
        ] {
            let video = VideoState::parse(json!({"guestFile": report})).unwrap();
            let files = video.guest_file.unwrap();
            assert!(files.receive);
            assert_eq!(files.send, offered);
        }
    }

    #[test]
    fn folders_and_empty_files_keep_their_place() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let entries = serde_json::from_value(json!([
            {"name":"notes","parent":0,"size":null},
            {"name":"page","parent":1,"size":3},
            {"name":"empty","parent":1,"size":null},
            {"name":"page","parent":0,"size":0}
        ]))?;
        let mut files = prepare(root.path(), entries)?;
        assert_eq!(files.len(), 2);
        let page = &mut files[0];
        assert_eq!(page.chunk(b"\x02\0\0\0a", 1)?, 1);
        assert_eq!(page.chunk(b"\x02\0\0\0bc", 2)?, 2);
        assert_eq!(page.left, 0);
        assert!(root.path().join("notes/empty").is_dir());
        assert_eq!(fs::read(root.path().join("notes/page"))?, b"abc");
        assert_eq!(fs::metadata(root.path().join("page"))?.len(), 0);
        Ok(())
    }

    #[test]
    fn a_bad_chunk_never_reaches_disk() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("file");
        let mut file = Incoming {
            id: 1,
            left: 65525,
            file: File::create_new(&path)?,
        };
        let mut oversized = 1u32.to_le_bytes().to_vec();
        oversized.resize(65525 + 4, 0);
        assert!(file.chunk(&oversized, WINDOW).is_err());
        assert!(file.chunk(b"\x02\0\0\0a", WINDOW).is_err());
        assert!(file.chunk(b"\x01\0\0\0ab", 1).is_err());
        assert!(file.chunk(b"\x01\0", WINDOW).is_err());
        file.left = 1;
        assert!(file.chunk(b"\x01\0\0\0ab", WINDOW).is_err());
        assert_eq!(fs::metadata(path)?.len(), 0);
        Ok(())
    }

    #[test]
    fn no_path_can_leave_the_copy_or_replace_an_entry() -> io::Result<()> {
        for name in [
            "",
            ".",
            "..",
            "a/b",
            "/b",
            "a\\b",
            "a\n",
            "a\u{202e}",
            "\u{2067}",
        ] {
            assert!(!valid(name), "{name:?}");
        }
        for name in [
            "C:",
            "file:stream",
            "NUL.txt",
            "a.",
            "b ",
            "Com¹",
            "lpt2",
            "a?",
        ] {
            assert!(!windows_name(name), "{name:?}");
        }
        for second in [
            json!({"parent":0,"name":"file","size":2}),
            json!({"parent":1,"name":"child","size":2}),
            json!({"parent":2,"name":"child","size":2}),
            json!({"parent":0,"name":"../escape","size":2}),
        ] {
            let root = tempfile::tempdir()?;
            let entries =
                serde_json::from_value(json!([{"parent":0,"name":"file","size":0},second]))?;
            assert!(prepare(root.path(), entries).is_err());
        }
        Ok(())
    }
}

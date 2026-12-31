//! Copied files, pictures and long texts travel over ordered data channels on a direct connection.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::timeout;

use crate::discovery::Kind;
use crate::guest::{FILE_CHUNK_BYTES, Progress};
use crate::session::{ChannelMessage, DataChannel, Session};

const IDLE: Duration = Duration::from_secs(30);
const WINDOW: usize = 512 * 1024;

/// The limit is the clipboard crate's `LARGEST_COPY`.
const LARGEST_COPY: usize = 12 << 20;

/// What a copy is that goes over whole, each on a channel with a label of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copied {
    /// A PNG.
    Picture,
    /// A text with its formatting, as the clipboard crate's `CopiedText` has it in bytes.
    Text,
}

impl Copied {
    fn label(self) -> &'static str {
        match self {
            Self::Picture => "guest-clipboard-png",
            Self::Text => "guest-clipboard-text",
        }
    }
}

/// Fetches the copy at the target's clipboard change count.
///
/// # Errors
///
/// Fails if the copy changed, the transfer stalled or the target sent invalid data.
pub async fn read_copy(session: &Session, kind: Copied, count: u64) -> io::Result<Vec<u8>> {
    let mut channel = session
        .open_channel(kind.label())
        .await
        .map_err(io::Error::other)?;
    control_send(&channel, json!({"read": count})).await?;
    let size = control_number(&control_value(&mut channel).await?, "size")
        .filter(|size| (1..=LARGEST_COPY).contains(size))
        .ok_or_else(|| io::Error::other("invalid size of a copy"))?;
    let mut copy = Vec::with_capacity(size);
    while copy.len() < size {
        let mut credit = (size - copy.len()).min(WINDOW);
        grant(&channel, credit as u64).await?;
        while credit > 0 {
            let ChannelMessage::Binary(bytes) = next(&mut channel).await? else {
                return Err(io::Error::other("transfer interrupted"));
            };
            let data = chunk(&bytes, 1)
                .filter(|data| (1..=FILE_CHUNK_BYTES.min(credit)).contains(&data.len()))
                .ok_or_else(|| io::Error::other("unexpected data of a copy"))?;
            copy.extend_from_slice(data);
            credit -= data.len();
        }
    }
    if control_value(&mut channel)
        .await?
        .get("done")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        return Err(io::Error::other("transfer interrupted"));
    }
    Ok(copy)
}

/// Sends a copy at the given count and returns the new count, or `None` if the target refused it.
///
/// # Errors
///
/// Fails if the copy changed, the transfer stalled or the target did not confirm the write.
pub async fn write_copy(
    session: &Session,
    kind: Copied,
    count: u64,
    copy: &[u8],
) -> io::Result<Option<u64>> {
    if !(1..=LARGEST_COPY).contains(&copy.len()) {
        return Err(io::Error::other("invalid size of a copy"));
    }
    let mut channel = session
        .open_channel(kind.label())
        .await
        .map_err(io::Error::other)?;
    control_send(&channel, json!({"write": count, "size": copy.len()})).await?;
    let mut left = copy;
    while !left.is_empty() {
        let reply = control_value(&mut channel).await?;
        if reply
            .get("error")
            .and_then(serde_json::Value::as_str)
            .is_some()
        {
            return Ok(None);
        }
        let credit = control_number(&reply, "bytes")
            .filter(|bytes| (1..=WINDOW.min(left.len())).contains(bytes))
            .ok_or_else(|| io::Error::other("invalid credit"))?;
        let (window, rest) = left.split_at(credit);
        for data in window.chunks(FILE_CHUNK_BYTES) {
            let mut message = 1u32.to_le_bytes().to_vec();
            message.extend_from_slice(data);
            timeout(IDLE, channel.send_binary(message))
                .await?
                .map_err(io::Error::other)?;
        }
        left = rest;
    }
    let reply = control_value(&mut channel).await?;
    if reply
        .get("error")
        .and_then(serde_json::Value::as_str)
        .is_some()
    {
        return Ok(None);
    }
    reply
        .get("count")
        .and_then(serde_json::Value::as_u64)
        .filter(|written| *written != count)
        .map(Some)
        .ok_or_else(|| io::Error::other("the computer did not confirm the copy"))
}

fn control_number(value: &serde_json::Value, key: &str) -> Option<usize> {
    usize::try_from(value.get(key)?.as_u64()?).ok()
}

async fn control_value(channel: &mut DataChannel) -> io::Result<serde_json::Value> {
    Ok(serde_json::from_str(&control_text(channel).await?)?)
}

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
            if credit <= WINDOW as u64 * 3 / 4 && size - progress.sent > credit {
                grant(&channel, WINDOW as u64 - credit).await?;
                credit = WINDOW as u64;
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
        let data = chunk(bytes, self.id)
            .filter(|data| {
                (1..=65524).contains(&data.len()) && data.len() as u64 <= self.left.min(credit)
            })
            .ok_or_else(|| io::Error::other("unexpected file data"))?;
        let length = data.len() as u64;
        self.file.write_all(data)?;
        self.left -= length;
        Ok(length)
    }
}

fn chunk(bytes: &[u8], transfer: u32) -> Option<&[u8]> {
    let (id, data) = bytes.split_first_chunk()?;
    (u32::from_le_bytes(*id) == transfer).then_some(data)
}

async fn grant(channel: &DataChannel, bytes: u64) -> io::Result<()> {
    control_send(channel, json!({"bytes": bytes})).await
}

async fn control_send(channel: &DataChannel, value: serde_json::Value) -> io::Result<()> {
    timeout(IDLE, channel.send_text(value.to_string()))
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

async fn control_text(channel: &mut DataChannel) -> io::Result<String> {
    let mut message = next(channel).await?;
    if message == ChannelMessage::Open {
        message = next(channel).await?;
    }
    let ChannelMessage::Text(text) = message else {
        return Err(io::Error::other("file transfer interrupted"));
    };
    Ok(text)
}

async fn control(channel: &mut DataChannel) -> io::Result<Control> {
    match serde_json::from_str(&control_text(channel).await?)? {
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
        assert!(file.chunk(&oversized, WINDOW as u64).is_err());
        assert!(file.chunk(b"\x02\0\0\0a", WINDOW as u64).is_err());
        assert!(file.chunk(b"\x01\0\0\0ab", 1).is_err());
        assert!(file.chunk(b"\x01\0", WINDOW as u64).is_err());
        file.left = 1;
        assert!(file.chunk(b"\x01\0\0\0ab", WINDOW as u64).is_err());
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

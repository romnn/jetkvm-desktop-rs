//! Wayland's `data-control` and the offer checks it shares with the focused window.

use std::io::{ErrorKind, Read};
use std::os::fd::AsFd;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wl_clipboard_rs::paste::{ClipboardType, Seat};
use wl_clipboard_rs::watch::{ClipboardEvent, Watcher};

use super::{HTML, MARK, PATIENCE, PNG, URI_LIST, Watch, desktop};
use crate::{
    Error, Held, LARGEST_SECRET, MAX_BYTES, Offered, Png, classify_secret, classify_text,
    decode_html, png_held,
};

/// The types of a plain text, the best first.
pub(super) const PLAIN: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

/// Inspects offered MIME types from the current offer without opening any pipe.
pub fn peek(selection: ClipboardType) -> Result<Offered, Error> {
    let mut watcher = watcher(selection)?;
    // Its first event is what the clipboard holds now, and there is no waiting for another.
    watcher.cancel_handle().cancel();
    let event = watcher.next_event().map_err(desktop)?;
    let Some(ClipboardEvent::Changed { mime_types, .. }) = event else {
        return Ok(Offered::Nothing);
    };
    Ok(classify_types(&mime_types))
}

/// Takes one offer, which has the types and gives the content, so nothing can change in between.
pub fn read(selection: ClipboardType, secrets: bool) -> Result<Held, Error> {
    let mut watcher = watcher(selection)?;
    // Its first event is what the clipboard holds now, and there is no waiting for another.
    watcher.cancel_handle().cancel();
    let event = watcher.next_event().map_err(desktop)?;
    let Some(ClipboardEvent::Changed {
        mime_types,
        mut offer,
        ..
    }) = event
    else {
        return Ok(Held::Nothing);
    };
    let deadline = Instant::now() + PATIENCE;
    if mime_types.iter().any(|ty| ty == MARK) {
        if !secrets {
            return Ok(Held::Secret(None));
        }
        let plain = find_plain(&mime_types)
            .map(|format| {
                let mut pipe = offer.receive(format).map_err(desktop)?;
                read_text(&mut pipe, LARGEST_SECRET, deadline)
            })
            .transpose()?;
        return Ok(classify_secret(plain.and_then(BoundedText::into_string)));
    }
    if let Some(format) = find_plain(&mime_types) {
        let mut pipe = offer.receive(format).map_err(desktop)?;
        match read_text(&mut pipe, MAX_BYTES, deadline)? {
            BoundedText::TooLarge => return Ok(Held::TooLarge),
            BoundedText::Text(plain) if !plain.is_empty() => {
                let remaining = MAX_BYTES - plain.len();
                let html = find_mime(&mime_types, HTML)
                    .filter(|_| remaining > 0)
                    .and_then(|html_format| {
                        let mut pipe = offer.receive(html_format).ok()?;
                        // UTF-16 HTML can take twice as many raw bytes as its UTF-8 text.
                        let limit = remaining.saturating_mul(2).min(MAX_BYTES);
                        let bytes = read_from(&mut pipe, limit, deadline).ok()?;
                        (bytes.len() <= limit)
                            .then(|| decode_html(&bytes))
                            .flatten()
                    });
                return Ok(classify_text(plain, html));
            }
            BoundedText::Text(_) => {}
        }
    }
    if let Some(format) = offered_image(&mime_types) {
        let mut pipe = offer.receive(format).map_err(desktop)?;
        return read_png(&mut pipe, deadline);
    }
    Ok(Held::Other)
}

/// Classifies advertised MIME types without reading any payload bytes.
pub(super) fn classify_types(types: &[String]) -> Offered {
    if types.iter().any(|offered| offered == MARK) {
        return Offered::Secret;
    }
    if find_plain(types).is_some() {
        return Offered::Text {
            html: find_mime(types, HTML).is_some(),
        };
    }
    if offered_image(types).is_some() {
        return Offered::Image;
    }
    Offered::Other
}

/// Returns the offered PNG format unless the copy is marked secret or carries a file list.
pub(super) fn offered_image(types: &[String]) -> Option<&str> {
    if types.iter().any(|offered| offered == MARK) || find_mime(types, URI_LIST).is_some() {
        return None;
    }
    find_mime(types, PNG)
}

/// Both Wayland protocols must check the mark before asking the same offer for any data.
pub(super) fn offered<P>(
    types: &[String],
    secrets: bool,
    mut receive: impl FnMut(&str) -> Result<P, Error>,
) -> Result<Transfer<P>, Error> {
    if types.iter().any(|offered| offered == MARK) {
        let plain = if secrets {
            find_plain(types).map(&mut receive).transpose()?
        } else {
            None
        };
        return Ok(Transfer::Secret(plain));
    }
    if let Some(plain_format) = find_plain(types) {
        let plain = receive(plain_format)?;
        let html = find_mime(types, HTML).map(&mut receive).transpose()?;
        let has_image = offered_image(types).is_some();
        return Ok(Transfer::Text {
            plain,
            html,
            has_image,
        });
    }
    if let Some(png_format) = offered_image(types) {
        return Ok(Transfer::Image(receive(png_format)?));
    }
    Ok(Transfer::Other)
}

/// The owner can take seconds to write, so only the reader waits for the pipes.
pub(super) enum Transfer<P> {
    Secret(Option<P>),
    Text {
        plain: P,
        html: Option<P>,
        has_image: bool,
    },
    Image(P),
    Other,
}

impl<P: Read + AsFd> Transfer<P> {
    #[cfg(test)]
    pub(super) fn finish(self) -> Result<Held, Error> {
        self.finish_or_image(|| Ok(None))
    }

    pub(super) fn finish_or_image(
        self,
        receive_image: impl FnOnce() -> Result<Option<P>, Error>,
    ) -> Result<Held, Error> {
        let deadline = Instant::now() + PATIENCE;
        match self {
            Self::Secret(pipe) => {
                let plain = pipe
                    .map(|mut pipe| read_text(&mut pipe, LARGEST_SECRET, deadline))
                    .transpose()?;
                Ok(classify_secret(plain.and_then(BoundedText::into_string)))
            }
            Self::Text {
                mut plain,
                html,
                has_image,
            } => match read_text(&mut plain, MAX_BYTES, deadline)? {
                BoundedText::TooLarge => Ok(Held::TooLarge),
                BoundedText::Text(plain) if plain.is_empty() => {
                    drop(html);
                    if has_image && let Some(mut pipe) = receive_image()? {
                        return read_png(&mut pipe, deadline);
                    }
                    Ok(Held::Other)
                }
                BoundedText::Text(plain) => {
                    let remaining = MAX_BYTES - plain.len();
                    let html = html.filter(|_| remaining > 0).and_then(|mut pipe| {
                        // UTF-16 HTML can take twice as many raw bytes as its UTF-8 text.
                        let limit = remaining.saturating_mul(2).min(MAX_BYTES);
                        let bytes = read_from(&mut pipe, limit, deadline).ok()?;
                        (bytes.len() <= limit)
                            .then(|| decode_html(&bytes))
                            .flatten()
                    });
                    Ok(classify_text(plain, html))
                }
            },
            Self::Image(mut pipe) => read_png(&mut pipe, deadline),
            Self::Other => Ok(Held::Other),
        }
    }
}

fn read_png(pipe: &mut (impl Read + AsFd), deadline: Instant) -> Result<Held, Error> {
    let bytes = read_from(pipe, MAX_BYTES, deadline)?;
    if bytes.len() > MAX_BYTES {
        return Ok(Held::TooLarge);
    }
    png_held(Png::from_bytes(bytes))
}

pub fn watch(tell: impl Fn() + Send + 'static) -> Result<Watch, Error> {
    let mut watcher = watcher(ClipboardType::Regular)?;
    Ok(Box::new(move || {
        while let Ok(Some(_)) = watcher.next_event() {
            tell();
        }
    }))
}

/// Watches the clipboard of one seat, always the same one.
fn watcher(selection: ClipboardType) -> Result<Watcher, Error> {
    let seats = seats()?;
    let seat = match seats.chosen() {
        Some(name) => Seat::Specific(name),
        None => Seat::Unspecified,
    };
    Watcher::new(selection.into(), seat).map_err(desktop)
}

fn find_mime<'a>(types: &'a [String], wanted: &str) -> Option<&'a str> {
    types
        .iter()
        .find(|ty| ty.eq_ignore_ascii_case(wanted))
        .map(String::as_str)
}

fn find_plain(types: &[String]) -> Option<&str> {
    PLAIN
        .into_iter()
        .find_map(|wanted| find_mime(types, wanted))
}

enum BoundedText {
    Text(String),
    TooLarge,
}

impl BoundedText {
    fn into_string(self) -> Option<String> {
        match self {
            Self::Text(text) => Some(text),
            Self::TooLarge => None,
        }
    }
}

fn read_text(
    pipe: &mut (impl Read + AsFd),
    most: usize,
    deadline: Instant,
) -> Result<BoundedText, Error> {
    let bytes = read_from(pipe, most, deadline)?;
    if bytes.len() > most {
        return Ok(BoundedText::TooLarge);
    }
    String::from_utf8(bytes)
        .map(BoundedText::Text)
        .map_err(|_| Error::Damaged)
}

/// Reads up to `most` bytes, and one more if there are, as a program can write without end.
fn read_from(
    pipe: &mut (impl Read + AsFd),
    most: usize,
    deadline: Instant,
) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    let mut part = vec![0; 64 << 10];
    while bytes.len() <= most {
        let left = deadline.saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left).map_err(desktop)?;
        let ready = match poll(&mut [PollFd::new(pipe, PollFlags::IN)], Some(&left)) {
            Err(rustix::io::Errno::INTR) => continue,
            ready => ready.map_err(desktop)?,
        };
        if ready == 0 {
            return Err(Error::Silent);
        }
        let read = match pipe.read(&mut part) {
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            read => read.map_err(desktop)?,
        };
        if read == 0 {
            return Ok(bytes);
        }
        bytes.extend(part.iter().take(read));
    }
    bytes.truncate(most + 1);
    Ok(bytes)
}

/// The compositor's seats: how many there are, and the names of those that sent one.
#[derive(Default)]
struct Seats {
    count: usize,
    names: Vec<String>,
}

impl Seats {
    /// When several seats are available, choose the first by name so every read uses the same one.
    fn chosen(&self) -> Option<&str> {
        let several = self.count > 1;
        self.names
            .iter()
            .min()
            .filter(|_| several)
            .map(String::as_str)
    }
}

fn seats() -> Result<Seats, Error> {
    let connection = Connection::connect_to_env().map_err(desktop)?;
    let mut queue = connection.new_event_queue();
    connection.display().get_registry(&queue.handle(), ());
    let mut seats = Seats::default();
    // The first round trip lists the globals, the second the seats' names.
    queue.roundtrip(&mut seats).map_err(desktop)?;
    queue.roundtrip(&mut seats).map_err(desktop)?;
    Ok(seats)
}

impl Dispatch<wl_registry::WlRegistry, ()> for Seats {
    fn event(
        seats: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_seat"
        {
            seats.count += 1;
            // Seats have a name from version 2 on.
            if version >= 2 {
                registry.bind::<wl_seat::WlSeat, _, _>(name, 2, queue, ());
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Seats {
    fn event(
        seats: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Name { name } = event {
            seats.names.push(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Content;
    use googletest::prelude::*;
    use std::io::Write as _;

    fn tiny_png() -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[1, 2, 3, 255]).unwrap();
        }
        out
    }

    fn bomb_png_header() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        out.extend_from_slice(&(13u32).to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&100_000u32.to_be_bytes());
        out.extend_from_slice(&100_000u32.to_be_bytes());
        out.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut crc = u32::MAX;
        for &byte in &out[12..] {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        out.extend_from_slice(&(!crc).to_be_bytes());
        out
    }

    #[gtest]
    fn peek_classification_follows_priority_and_secret_rules() {
        let types = |list: &[&str]| list.iter().map(|&item| item.to_owned()).collect::<Vec<_>>();
        expect_that!(
            classify_types(&types(&["text/plain", "text/html", "image/png", MARK])),
            eq(Offered::Secret)
        );
        expect_that!(
            classify_types(&types(&["image/png", MARK])),
            eq(Offered::Secret)
        );
        expect_that!(
            classify_types(&types(&["text/plain", "image/png"])),
            eq(Offered::Text { html: false })
        );
        expect_that!(
            classify_types(&types(&["text/plain", "text/html", "image/png"])),
            eq(Offered::Text { html: true })
        );
        expect_that!(classify_types(&types(&["image/png"])), eq(Offered::Image));
        expect_that!(
            classify_types(&types(&["text/uri-list", "image/png"])),
            eq(Offered::Other)
        );
        expect_that!(
            classify_types(&types(&["application/pdf"])),
            eq(Offered::Other)
        );
    }

    /// The mark can come last, after text, HTML and picture formats.
    #[gtest]
    fn only_a_requested_secret_opens_a_plain_pipe() -> googletest::Result<()> {
        let types = [
            "text/plain",
            "text/plain;charset=UTF-8",
            "text/html",
            "image/png",
            MARK,
        ]
        .map(str::to_owned);
        let no_pipe = |_: &str| Err::<std::io::PipeReader, _>(Error::Unmarked);
        let hidden = offered(&types, false, no_pipe)?.finish()?;
        expect_that!(hidden == Held::Secret(None), eq(true));

        // Even with secrets requested, only the plain-text pipe is opened, never HTML or PNG.
        let copy = {
            let (reader, mut writer) = std::io::pipe()?;
            let mut opened = Vec::new();
            let copy = offered(&types, true, |format| {
                opened.push(format.to_owned());
                reader.try_clone().map_err(desktop)
            })?;
            expect_that!(opened, elements_are![eq("text/plain;charset=UTF-8")]);
            writer.write_all(b"private")?;
            copy
        };
        expect_that!(
            copy.finish()? == Held::Secret(Some("private".into())),
            eq(true)
        );

        // A secret picture never opens a pipe, even when secrets are requested.
        let secret_image = ["image/png", MARK].map(str::to_owned);
        let hidden = offered(&secret_image, true, no_pipe)?.finish()?;
        expect_that!(hidden == Held::Secret(None), eq(true));

        // A secret longer than 64 KiB never leaves the crate as text or as TooLarge.
        let copy = {
            let (reader, mut writer) = std::io::pipe()?;
            let mut reader = Some(reader);
            let copy = offered(&types, true, |_| reader.take().ok_or(Error::Unmarked))?;
            let writer_thread = std::thread::spawn(move || {
                let _ = writer.write_all(&vec![b's'; LARGEST_SECRET + 1024]);
            });
            let result = copy.finish()?;
            writer_thread.join().unwrap();
            result
        };
        expect_that!(copy == Held::Secret(None), eq(true));
        Ok(())
    }

    /// Unmarked text longer than 64 KiB succeeds up to `MAX_BYTES`.
    #[gtest]
    fn longer_plain_text_passes_over_wayland_pipe() -> googletest::Result<()> {
        let long = "x".repeat(LARGEST_SECRET + 4096);
        let payload = long.as_bytes().to_vec();
        let (reader, mut writer) = std::io::pipe()?;
        let mut reader = Some(reader);
        let copy = offered(&["text/plain".into()], false, |_| {
            reader.take().ok_or(Error::Unmarked)
        })?;
        let writer_thread = std::thread::spawn(move || {
            writer.write_all(&payload).unwrap();
        });
        let held = copy.finish()?;
        writer_thread.join().unwrap();
        expect_that!(held == Held::Content(Content::plain(long)), eq(true));
        Ok(())
    }

    /// Unmarked formatted text reads plain text and HTML together, including UTF-16LE HTML.
    #[gtest]
    fn formatted_text_reads_plain_and_html_pipes() -> googletest::Result<()> {
        let types = ["text/plain;charset=utf-8", "text/html"].map(str::to_owned);
        let (plain_r, mut plain_w) = std::io::pipe()?;
        let (html_r, mut html_w) = std::io::pipe()?;
        let mut plain_r = Some(plain_r);
        let mut html_r = Some(html_r);
        let transfer = offered(&types, false, |format| match format {
            "text/plain;charset=utf-8" => Ok(plain_r.take().unwrap()),
            "text/html" => Ok(html_r.take().unwrap()),
            _ => Err(Error::Unmarked),
        })?;
        plain_w.write_all(b"hello")?;
        let mut utf16_html = vec![0xff, 0xfe];
        for unit in "<b>hello</b>".encode_utf16() {
            utf16_html.extend_from_slice(&unit.to_le_bytes());
        }
        html_w.write_all(&utf16_html)?;
        let copy = {
            let _close = (plain_w, html_w);
            transfer
        };
        expect_that!(
            copy.finish()?
                == Held::Content(Content::Text {
                    plain: "hello".into(),
                    html: Some("<b>hello</b>".into()),
                }),
            eq(true)
        );
        Ok(())
    }

    /// Pictures validate PNG headers before allocating pixels and are ignored beside file lists.
    #[gtest]
    fn pictures_validate_headers_and_ignore_file_lists() -> googletest::Result<()> {
        // File lists suppress icons offered alongside them without opening a pipe.
        let no_pipe = |_: &str| Err::<std::io::PipeReader, _>(Error::Unmarked);
        let files = ["text/uri-list", "image/png"].map(str::to_owned);
        expect_that!(
            offered(&files, false, no_pipe)?.finish()? == Held::Other,
            eq(true)
        );

        // A valid PNG is returned untouched.
        let png = tiny_png();
        let copy = {
            let (reader, mut writer) = std::io::pipe()?;
            let mut reader = Some(reader);
            let copy = offered(&["image/png".into()], false, |_| {
                reader.take().ok_or(Error::Unmarked)
            })?;
            writer.write_all(&png)?;
            copy
        };
        let expected = Held::Content(Content::Image(Png::from_bytes(png)?));
        expect_that!(copy.finish()? == expected, eq(true));

        // A PNG claiming huge dimensions is refused as too large.
        let copy = {
            let (reader, mut writer) = std::io::pipe()?;
            let mut reader = Some(reader);
            let copy = offered(&["image/png".into()], false, |_| {
                reader.take().ok_or(Error::Unmarked)
            })?;
            writer.write_all(&bomb_png_header())?;
            copy
        };
        expect_that!(copy.finish()? == Held::TooLarge, eq(true));

        // Empty plain text alongside image/png falls through to the picture.
        let png = tiny_png();
        let types = ["text/plain", "image/png"].map(str::to_owned);
        let (plain_r, plain_w) = std::io::pipe()?;
        drop(plain_w);
        let mut plain_r = Some(plain_r);
        let transfer = offered(&types, false, |format| {
            expect_that!(format, eq("text/plain"));
            plain_r.take().ok_or(Error::Unmarked)
        })?;
        let held = transfer.finish_or_image(|| {
            let (png_r, mut png_w) = std::io::pipe().map_err(desktop)?;
            png_w.write_all(&png).map_err(desktop)?;
            Ok(Some(png_r))
        })?;
        expect_that!(
            held == Held::Content(Content::Image(Png::from_bytes(png)?)),
            eq(true)
        );

        // Empty plain text alongside text/uri-list and image/png does not fall through to the icon.
        let types = ["text/plain", "text/uri-list", "image/png"].map(str::to_owned);
        let (plain_r, plain_w) = std::io::pipe()?;
        drop(plain_w);
        let mut plain_r = Some(plain_r);
        let transfer = offered(&types, false, |_| plain_r.take().ok_or(Error::Unmarked))?;
        let held = transfer.finish_or_image(|| Err(Error::Unmarked))?;
        expect_that!(held == Held::Other, eq(true));
        Ok(())
    }

    #[gtest]
    fn invalid_text_is_never_pasted() -> googletest::Result<()> {
        let mut reader = Some({
            let (reader, mut writer) = std::io::pipe()?;
            writer.write_all(&[0xff])?;
            reader
        });
        let copy = offered(&["text/plain".into()], false, |_| {
            reader.take().ok_or(Error::Unmarked)
        })?;
        expect_that!(matches!(copy.finish(), Err(Error::Damaged)), eq(true));
        Ok(())
    }

    /// A program that writes without end, or never, does not hold the read up.
    #[gtest]
    fn a_read_ends_whatever_the_program_does() {
        let deadline = Instant::now() + PATIENCE;
        let endless = {
            let (mut reader, mut writer) = std::io::pipe().unwrap();
            let endless =
                std::thread::spawn(move || while writer.write_all(&[b'a'; 4096]).is_ok() {});
            expect_that!(
                read_from(&mut reader, 10_000, deadline).unwrap().len(),
                eq(10_001)
            );
            endless
        };
        endless.join().unwrap();

        let mut reader = {
            let (reader, mut writer) = std::io::pipe().unwrap();
            writer.write_all(b"text").unwrap();
            reader
        };
        expect_that!(read_from(&mut reader, 10, deadline).unwrap(), eq(b"text"));
    }

    /// Where a computer has several seats, every read is of the same one.
    #[gtest]
    fn several_seats_use_the_first_name() {
        let chosen = |count, names: &[&str]| {
            let names = names.iter().map(|&name| name.to_owned()).collect();
            Seats { count, names }.chosen().map(str::to_owned)
        };
        expect_that!(chosen(1, &["seat0"]), none());
        expect_that!(chosen(2, &["seat1", "seat0"]), some(eq("seat0")));
    }
}

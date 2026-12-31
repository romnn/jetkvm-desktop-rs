//! Wayland's `data-control`, which lets a program without a window at the clipboard.

use std::io::{ErrorKind, Read};
use std::os::fd::AsFd;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wl_clipboard_rs::paste::{ClipboardType, Seat};
use wl_clipboard_rs::watch::{ClipboardEvent, Watcher};

use super::{FILES, HTML, MARK, PATIENCE, PNG, Watch, desktop};
use crate::whole::LARGEST_WHOLE_TEXT;
use crate::{CapturedPicture, Error, Held, LARGEST_COPY, Reading, classify};

/// The types of a plain text, the best first.
const PLAIN: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

/// Takes one offer, which has the types and gives the content, so nothing can change in between.
pub fn read(selection: ClipboardType, read: Reading<'_>) -> Result<Held, Error> {
    let mut watcher = watcher(selection)?;
    // Its first event is what the clipboard holds now, and there is no waiting for another.
    watcher.cancel_handle().cancel();
    let event = watcher.next_event().map_err(desktop)?;
    let Some(ClipboardEvent::Changed {
        mime_types: types,
        mut offer,
        ..
    }) = event
    else {
        return Ok(Held::Nothing);
    };
    read_offer(&types, read, |format| {
        offer.receive(format).map_err(desktop)
    })
}

fn read_offer<P: Read + AsFd>(
    types: &[String],
    read: Reading<'_>,
    mut receive: impl FnMut(&str) -> Result<P, Error>,
) -> Result<Held, Error> {
    let marked = types.iter().any(|offered| offered == MARK);
    if marked && !read.secrets() {
        return Ok(Held::Secret(None));
    }
    let most = read.longest_text();
    let find = |wanted: &str| types.iter().find(|ty| ty.eq_ignore_ascii_case(wanted));
    let plain = PLAIN
        .into_iter()
        .find_map(find)
        .map(|format| receive(format).and_then(|pipe| text(pipe, most)))
        .transpose()?;
    match (classify(plain, marked, most), find(HTML), find(PNG)) {
        (Held::Text(text), Some(format), _) => {
            let html = || read_from(&mut receive(format)?, LARGEST_WHOLE_TEXT);
            Ok(read.formatted(text, html))
        }
        (Held::Other, _, Some(format)) if find(FILES).is_none() => read
            .picture(|| read_from(&mut receive(format)?, LARGEST_COPY).map(CapturedPicture::png)),
        (held, _, _) => Ok(held),
    }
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

fn text(mut pipe: impl Read + AsFd, most: usize) -> Result<String, Error> {
    let bytes = read_from(&mut pipe, most)?;
    // One byte more than fits tells that it is too long, whichever character that cuts.
    if bytes.len() > most {
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    String::from_utf8(bytes).map_err(|_| Error::Damaged)
}

/// Reads up to `most` bytes, and one more if there are, as a program can write without end.
fn read_from(pipe: &mut (impl Read + AsFd), most: usize) -> Result<Vec<u8>, Error> {
    let deadline = Instant::now() + PATIENCE;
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
        part.truncate(most + 1 - bytes.len());
        let read = match pipe.read(&mut part) {
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            read => read.map_err(desktop)?,
        };
        if read == 0 {
            return Ok(bytes);
        }
        bytes.extend(part.iter().take(read));
    }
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
    use googletest::prelude::*;
    use std::io::Write as _;

    /// The mark can come last, after all the text formats.
    #[gtest]
    fn only_a_requested_secret_opens_a_pipe() -> googletest::Result<()> {
        let types = ["text/plain", "text/plain;charset=UTF-8", MARK].map(str::to_owned);
        let no_pipe = |_: &str| Err::<std::io::PipeReader, _>(Error::Unmarked);
        let hidden = read_offer(&types, Reading::Held { secrets: false }, no_pipe)?;
        expect_that!(hidden == Held::Secret(None), eq(true));

        let picture = read_offer(&[PNG.into()], Reading::Held { secrets: false }, no_pipe)?;
        expect_that!(picture == Held::Picture, eq(true));
        let mut captured = None;
        let marked = read_offer(
            &[PNG.into(), MARK.into()],
            Reading::Picture(&mut captured),
            no_pipe,
        )?;
        expect_that!(marked == Held::Secret(None), eq(true));

        let reader = {
            let (reader, mut writer) = std::io::pipe()?;
            writer.write_all(b"private")?;
            reader
        };
        let mut reader = Some(reader);
        let secret = read_offer(&types, Reading::Held { secrets: true }, |format| {
            expect_that!(format, eq("text/plain;charset=UTF-8"));
            reader.take().ok_or(Error::Damaged)
        })?;
        expect_that!(secret == Held::Secret(Some("private".into())), eq(true));
        Ok(())
    }

    /// A look at the clipboard does not wait for formatting, and a picture from a web page stays one.
    #[gtest]
    fn formatting_is_only_read_on_request() -> googletest::Result<()> {
        let pipe = |format: &str| {
            let (reader, mut writer) = std::io::pipe().map_err(desktop)?;
            let content = if format == HTML {
                "<b>text</b>"
            } else {
                "text"
            };
            writer.write_all(content.as_bytes()).map_err(desktop)?;
            Ok(reader)
        };
        let types = ["text/plain", HTML].map(str::to_owned);
        let held = read_offer(&types, Reading::Held { secrets: false }, |format| {
            expect_that!(format, eq("text/plain"));
            pipe(format)
        })?;
        expect_that!(held == Held::Formatted("text".into()), eq(true));

        let mut html = None;
        read_offer(&types, Reading::Text(&mut html), pipe)?;
        expect_that!(html, some(eq("<b>text</b>")));

        let picture = [HTML, PNG].map(str::to_owned);
        let held = read_offer(&picture, Reading::Held { secrets: false }, pipe)?;
        expect_that!(held == Held::Picture, eq(true));
        Ok(())
    }

    #[gtest]
    fn invalid_text_is_never_pasted() -> googletest::Result<()> {
        let reader = {
            let (reader, mut writer) = std::io::pipe()?;
            writer.write_all(&[0xff])?;
            reader
        };
        let mut reader = Some(reader);
        let result = read_offer(
            &["text/plain".into()],
            Reading::Held { secrets: false },
            |_| reader.take().ok_or(Error::Damaged),
        );
        expect_that!(matches!(result, Err(Error::Damaged)), eq(true));
        Ok(())
    }

    /// A program that writes without end, or never, does not hold the read up.
    #[gtest]
    fn a_read_ends_whatever_the_program_does() {
        let endless = {
            let (mut reader, mut writer) = std::io::pipe().unwrap();
            let endless =
                std::thread::spawn(move || while writer.write_all(&[b'a'; 4096]).is_ok() {});
            expect_that!(read_from(&mut reader, 10_000).unwrap().len(), eq(10_001));
            endless
        };
        endless.join().unwrap();

        let mut reader = {
            let (reader, mut writer) = std::io::pipe().unwrap();
            writer.write_all(b"text").unwrap();
            reader
        };
        expect_that!(read_from(&mut reader, 10).unwrap(), eq(b"text"));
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

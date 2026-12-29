//! The X11 selection owner lists the types it offers.
//! The server tells us if the owner changed while this crate read the content.

use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wl_clipboard_rs::paste::ClipboardType;
use x11rb::connection::Connection as _;
use x11rb::errors::ReplyOrIdError;
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, Property, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

use super::{HTML, MARK, PATIENCE, PNG, URI_LIST, Watch, desktop};
use crate::{
    Error, Held, LARGEST_SECRET, MAX_BYTES, Offered, Png, classify_secret, classify_text,
    decode_html, png_held,
};

pub fn peek(kind: ClipboardType) -> Result<Offered, Error> {
    let owner = Owner::connect(kind)?;
    if !owner.has_owner()? {
        return Ok(Offered::Nothing);
    }
    let types = owner.types()?;
    Ok(classify_atoms(&owner.atoms, &types))
}

pub fn read(kind: ClipboardType, secrets: bool) -> Result<Held, Error> {
    let owner = Owner::connect(kind)?;
    if !owner.has_owner()? {
        return Ok(Held::Nothing);
    }
    let types = owner.types()?;
    let deadline = Instant::now() + PATIENCE;
    if types.contains(&owner.atoms.mark) {
        if !secrets {
            return Ok(Held::Secret(None));
        }
        let plain = owner.read_plain(&types, LARGEST_SECRET, deadline)?;
        owner.check_unchanged()?;
        return Ok(classify_secret(plain.and_then(PlainRead::into_string)));
    }
    if let Some(plain) = owner.read_plain(&types, MAX_BYTES, deadline)? {
        match plain {
            PlainRead::TooLarge => {
                owner.check_unchanged()?;
                return Ok(Held::TooLarge);
            }
            PlainRead::Text(plain) if !plain.is_empty() => {
                let remaining = MAX_BYTES - plain.len();
                let html = if remaining > 0 && types.contains(&owner.atoms.html) {
                    // UTF-16 HTML can take twice as many raw bytes as its UTF-8 text.
                    let limit = remaining.saturating_mul(2).min(MAX_BYTES);
                    match owner.read_target(owner.atoms.html, limit, deadline) {
                        Err(Error::Changed) => return Err(Error::Changed),
                        Ok(Some(TargetData::Bytes(bytes))) => decode_html(&bytes),
                        Ok(_) | Err(_) => None,
                    }
                } else {
                    None
                };
                owner.check_unchanged()?;
                return Ok(classify_text(plain, html));
            }
            PlainRead::Text(_) => {}
        }
    }
    if !types.contains(&owner.atoms.uri_list) && types.contains(&owner.atoms.png) {
        let image = owner.read_target(owner.atoms.png, MAX_BYTES, deadline)?;
        owner.check_unchanged()?;
        return match image {
            Some(TargetData::TooLarge) => Ok(Held::TooLarge),
            Some(TargetData::Bytes(bytes)) => png_held(Png::from_bytes(bytes)),
            None => Ok(Held::Other),
        };
    }
    owner.check_unchanged()?;
    Ok(Held::Other)
}

pub fn watch(tell: impl Fn() + Send + 'static) -> Result<Watch, Error> {
    let Owner { connection, .. } = Owner::connect(ClipboardType::Regular)?;
    Ok(Box::new(move || {
        while let Ok(event) = connection.wait_for_event() {
            if matches!(event, Event::XfixesSelectionNotify(_)) {
                tell();
            }
        }
    }))
}

/// Atoms needed to inspect and read an X11 selection.
struct Atoms {
    targets: Atom,
    incr: Atom,
    property: Atom,
    mark: Atom,
    plain: [Atom; 6],
    string: Atom,
    html: Atom,
    png: Atom,
    uri_list: Atom,
}

impl Atoms {
    fn intern(connection: &RustConnection) -> Result<Self, ReplyOrIdError> {
        let intern = |name: &[u8]| -> Result<Atom, ReplyOrIdError> {
            Ok(connection.intern_atom(false, name)?.reply()?.atom)
        };
        let string = Atom::from(AtomEnum::STRING);
        Ok(Self {
            targets: intern(b"TARGETS")?,
            incr: intern(b"INCR")?,
            property: intern(b"JETKVM_CLIPBOARD")?,
            mark: intern(MARK.as_bytes())?,
            plain: [
                intern(b"UTF8_STRING")?,
                intern(b"text/plain;charset=utf-8")?,
                intern(b"text/plain;charset=UTF-8")?,
                intern(b"text/plain")?,
                string,
                intern(b"TEXT")?,
            ],
            string,
            html: intern(HTML.as_bytes())?,
            png: intern(PNG.as_bytes())?,
            uri_list: intern(URI_LIST.as_bytes())?,
        })
    }
}

fn classify_atoms(atoms: &Atoms, types: &[Atom]) -> Offered {
    if types.contains(&atoms.mark) {
        return Offered::Secret;
    }
    if atoms.plain.iter().any(|atom| types.contains(atom)) {
        return Offered::Text {
            html: types.contains(&atoms.html),
        };
    }
    if types.contains(&atoms.png) && !types.contains(&atoms.uri_list) {
        return Offered::Image;
    }
    Offered::Other
}

enum TargetData {
    Bytes(Vec<u8>),
    TooLarge,
}

enum IncrStep {
    More,
    Done(TargetData),
}

/// Accumulates single-shot or `INCR` X11 property replies without exceeding `max_bytes`.
struct TransferBuffer {
    max_bytes: usize,
    bytes: Vec<u8>,
}

impl TransferBuffer {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            bytes: Vec::new(),
        }
    }

    fn remaining_words(&self) -> u32 {
        let remaining = self.max_bytes.saturating_sub(self.bytes.len());
        u32::try_from(remaining / 4 + 2).unwrap_or(u32::MAX / 4)
    }

    fn finish_single(self, bytes_after: u32, value: Vec<u8>) -> TargetData {
        if bytes_after > 0 || value.len() > self.max_bytes {
            return TargetData::TooLarge;
        }
        TargetData::Bytes(value)
    }

    fn push_incr_chunk(&mut self, value_len: u32, bytes_after: u32, value: &[u8]) -> IncrStep {
        if value_len == 0 {
            return IncrStep::Done(TargetData::Bytes(std::mem::take(&mut self.bytes)));
        }
        if bytes_after > 0 || self.bytes.len() + value.len() > self.max_bytes {
            return IncrStep::Done(TargetData::TooLarge);
        }
        self.bytes.extend_from_slice(value);
        IncrStep::More
    }
}

enum PlainRead {
    Text(String),
    TooLarge,
}

impl PlainRead {
    fn into_string(self) -> Option<String> {
        match self {
            Self::Text(text) => Some(text),
            Self::TooLarge => None,
        }
    }
}

fn decode_plain(bytes: Vec<u8>, latin1: bool) -> Result<String, Error> {
    if latin1 {
        Ok(bytes.into_iter().map(char::from).collect())
    } else {
        String::from_utf8(bytes).map_err(|_| Error::Damaged)
    }
}

/// The program that copied, of which the X server says when another one takes its place.
struct Owner {
    connection: RustConnection,
    /// A window that is never shown, for the answers and the events to go to.
    window: Window,
    /// The clipboard, among the selections of an X server.
    selection: Atom,
    atoms: Atoms,
}

impl Owner {
    fn connect(kind: ClipboardType) -> Result<Self, Error> {
        let (connection, screen) = x11rb::connect(None).map_err(desktop)?;
        let roots = &connection.setup().roots;
        let root = roots.get(screen).ok_or(Error::Unmarked)?.root;
        let create = || -> Result<_, ReplyOrIdError> {
            let selection = match kind {
                ClipboardType::Regular => {
                    connection.intern_atom(false, b"CLIPBOARD")?.reply()?.atom
                }
                ClipboardType::Primary => AtomEnum::PRIMARY.into(),
            };
            let window = connection.generate_id()?;
            // Subscribe to property changes so INCR chunks wake our read loop.
            let look = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &look,
                )?
                .check()?;
            connection.xfixes_query_version(5, 0)?.reply()?;
            let new_owner = SelectionEventMask::SET_SELECTION_OWNER;
            connection
                .xfixes_select_selection_input(window, selection, new_owner)?
                .check()?;
            let atoms = Atoms::intern(&connection)?;
            Ok((window, selection, atoms))
        };
        let (window, selection, atoms) = create().map_err(desktop)?;
        Ok(Self {
            connection,
            window,
            selection,
            atoms,
        })
    }

    fn has_owner(&self) -> Result<bool, Error> {
        let current = self
            .connection
            .get_selection_owner(self.selection)
            .map_err(desktop)?
            .reply()
            .map_err(desktop)?;
        Ok(current.owner != NONE)
    }

    /// Returns the types that the program lists.
    fn types(&self) -> Result<Vec<Atom>, Error> {
        let Self {
            connection,
            window,
            selection,
            atoms,
        } = self;
        connection
            .convert_selection(
                *window,
                *selection,
                atoms.targets,
                atoms.targets,
                CURRENT_TIME,
            )
            .map_err(desktop)?
            .check()
            .map_err(desktop)?;
        self.wait_for_targets()?;
        let list = connection
            .get_property(true, *window, atoms.targets, AtomEnum::ATOM, 0, 4096)
            .map_err(desktop)?
            .reply()
            .map_err(desktop)?;
        // A mark can be in the part that is missing.
        if list.type_ != Atom::from(AtomEnum::ATOM) || list.bytes_after != 0 {
            return Err(Error::Unmarked);
        }
        Ok(list.value32().ok_or(Error::Unmarked)?.collect())
    }

    fn next_event(&self, deadline: Instant) -> Result<Event, Error> {
        loop {
            if let Some(event) = self.connection.poll_for_event().map_err(desktop)? {
                return Ok(event);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Silent);
            }
            let left = Timespec::try_from(left).map_err(desktop)?;
            let ready = match poll(
                &mut [PollFd::new(self.connection.stream(), PollFlags::IN)],
                Some(&left),
            ) {
                Err(rustix::io::Errno::INTR) => continue,
                ready => ready.map_err(desktop)?,
            };
            if ready == 0 {
                return Err(Error::Silent);
            }
        }
    }

    fn wait_for_targets(&self) -> Result<(), Error> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            match self.next_event(deadline)? {
                Event::SelectionNotify(answer)
                    if answer.selection == self.selection
                        && answer.target == self.atoms.targets =>
                {
                    if answer.property == NONE {
                        return Err(Error::Unmarked);
                    }
                    return Ok(());
                }
                Event::XfixesSelectionNotify(_) => return Err(Error::Changed),
                _ => {}
            }
        }
    }

    fn read_plain(
        &self,
        types: &[Atom],
        max_bytes: usize,
        deadline: Instant,
    ) -> Result<Option<PlainRead>, Error> {
        for &atom in &self.atoms.plain {
            if !types.contains(&atom) {
                continue;
            }
            match self.read_target(atom, max_bytes, deadline)? {
                Some(TargetData::TooLarge) => return Ok(Some(PlainRead::TooLarge)),
                Some(TargetData::Bytes(bytes)) => {
                    let text = decode_plain(bytes, atom == self.atoms.string)?;
                    return Ok(Some(PlainRead::Text(text)));
                }
                None => {}
            }
        }
        Ok(None)
    }

    /// Reads one target atom, handling both direct and `INCR` transfers up to `max_bytes`.
    fn read_target(
        &self,
        target: Atom,
        max_bytes: usize,
        deadline: Instant,
    ) -> Result<Option<TargetData>, Error> {
        let Self {
            connection,
            window,
            selection,
            atoms,
        } = self;
        connection
            .delete_property(*window, atoms.property)
            .map_err(desktop)?;
        connection
            .convert_selection(*window, *selection, target, atoms.property, CURRENT_TIME)
            .map_err(desktop)?;
        connection.flush().map_err(desktop)?;

        let mut incr_property = None;
        let mut buffer = TransferBuffer::new(max_bytes);
        loop {
            match self.next_event(deadline)? {
                Event::XfixesSelectionNotify(_) => return Err(Error::Changed),
                Event::SelectionNotify(answer)
                    if answer.selection == *selection && answer.target == target =>
                {
                    if answer.property == NONE {
                        return Ok(None);
                    }
                    if incr_property.is_some() {
                        continue;
                    }
                    let reply = connection
                        .get_property(
                            true,
                            *window,
                            answer.property,
                            AtomEnum::ANY,
                            0,
                            buffer.remaining_words(),
                        )
                        .map_err(desktop)?
                        .reply()
                        .map_err(desktop)?;
                    if reply.type_ == atoms.incr {
                        // Delete explicitly if bytes remained so the owner starts sending chunks.
                        if reply.bytes_after > 0 {
                            connection
                                .delete_property(*window, answer.property)
                                .map_err(desktop)?;
                            connection.flush().map_err(desktop)?;
                        }
                        incr_property = Some(answer.property);
                        continue;
                    }
                    return Ok(Some(buffer.finish_single(reply.bytes_after, reply.value)));
                }
                Event::PropertyNotify(event)
                    if incr_property == Some(event.atom)
                        && event.window == *window
                        && event.state == Property::NEW_VALUE =>
                {
                    let reply = connection
                        .get_property(
                            true,
                            *window,
                            event.atom,
                            AtomEnum::ANY,
                            0,
                            buffer.remaining_words(),
                        )
                        .map_err(desktop)?
                        .reply()
                        .map_err(desktop)?;
                    if let IncrStep::Done(data) =
                        buffer.push_incr_chunk(reply.value_len, reply.bytes_after, &reply.value)
                    {
                        return Ok(Some(data));
                    }
                }
                _ => {}
            }
        }
    }

    /// Checks that nobody else copied anything up to now.
    fn check_unchanged(&self) -> Result<(), Error> {
        // The X server sends its answers and events in order.
        self.connection.sync().map_err(desktop)?;
        while let Some(event) = self.connection.poll_for_event().map_err(desktop)? {
            if let Event::XfixesSelectionNotify(_) = event {
                return Err(Error::Changed);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn fake_atoms() -> Atoms {
        Atoms {
            targets: 1,
            incr: 2,
            property: 3,
            mark: 4,
            plain: [10, 11, 12, 13, 14, 15],
            string: 14,
            html: 20,
            png: 21,
            uri_list: 22,
        }
    }

    #[gtest]
    fn x11_atom_classification_follows_priority_and_secret_rules() {
        let atoms = fake_atoms();
        expect_that!(
            classify_atoms(&atoms, &[atoms.plain[0], atoms.html, atoms.png, atoms.mark]),
            eq(Offered::Secret)
        );
        expect_that!(
            classify_atoms(&atoms, &[atoms.png, atoms.mark]),
            eq(Offered::Secret)
        );
        expect_that!(
            classify_atoms(&atoms, &[atoms.plain[0], atoms.png]),
            eq(Offered::Text { html: false })
        );
        expect_that!(
            classify_atoms(&atoms, &[atoms.plain[1], atoms.html, atoms.png]),
            eq(Offered::Text { html: true })
        );
        expect_that!(classify_atoms(&atoms, &[atoms.png]), eq(Offered::Image));
        expect_that!(
            classify_atoms(&atoms, &[atoms.uri_list, atoms.png]),
            eq(Offered::Other)
        );
        expect_that!(classify_atoms(&atoms, &[99]), eq(Offered::Other));
    }

    #[gtest]
    fn x11_plain_decoding_handles_utf8_and_latin1() -> googletest::Result<()> {
        expect_that!(decode_plain(b"a\xc3\xa9b".to_vec(), false)?, eq("aéb"));
        expect_that!(decode_plain(b"a\xe9b".to_vec(), true)?, eq("aéb"));
        expect_that!(
            matches!(decode_plain(vec![0xff], false), Err(Error::Damaged)),
            eq(true)
        );
        Ok(())
    }

    /// Single-shot and multi-chunk `INCR` transfers stay bounded at `max_bytes`.
    #[gtest]
    fn x11_transfer_buffer_handles_incr_and_enforces_limit() {
        // Exact single-shot transfer succeeds; trailing bytes or oversize fail closed.
        expect_that!(
            matches!(
                TransferBuffer::new(4).finish_single(0, b"abcd".to_vec()),
                TargetData::Bytes(ref data) if data == b"abcd"
            ),
            eq(true)
        );
        expect_that!(
            matches!(
                TransferBuffer::new(4).finish_single(1, b"abcd".to_vec()),
                TargetData::TooLarge
            ),
            eq(true)
        );

        // Multi-chunk INCR assembles chunks up to the exact limit and stops on an empty chunk.
        let mut buffer = TransferBuffer::new(6);
        expect_that!(
            matches!(buffer.push_incr_chunk(3, 0, b"abc"), IncrStep::More),
            eq(true)
        );
        expect_that!(
            matches!(buffer.push_incr_chunk(3, 0, b"def"), IncrStep::More),
            eq(true)
        );
        expect_that!(
            matches!(
                buffer.push_incr_chunk(0, 0, b""),
                IncrStep::Done(TargetData::Bytes(ref data)) if data == b"abcdef"
            ),
            eq(true)
        );

        // An INCR chunk that pushes total bytes past the limit stops immediately.
        let mut over = TransferBuffer::new(5);
        expect_that!(
            matches!(over.push_incr_chunk(3, 0, b"abc"), IncrStep::More),
            eq(true)
        );
        expect_that!(
            matches!(
                over.push_incr_chunk(3, 0, b"def"),
                IncrStep::Done(TargetData::TooLarge)
            ),
            eq(true)
        );
    }
}

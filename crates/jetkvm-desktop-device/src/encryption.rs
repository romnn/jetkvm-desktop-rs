//! What a session is encrypted with, as the two sides say it in the clear.

/// What the DTLS handshake of a session settled on, as the numbers that IANA gave them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Encryption {
    /// The cipher suite of DTLS itself, which encrypts the data channels.
    pub dtls: u16,
    /// The SRTP protection profile, which encrypts the video and the audio.
    pub srtp: u16,
}

impl Encryption {
    /// Reads it from a `datagram` that begins with a `ServerHello` of DTLS 1.2.
    pub(crate) fn of_server_hello(datagram: &[u8]) -> Option<Self> {
        // The headers of the record and of the handshake message
        let (headers, hello) = datagram.split_at_checked(25)?;
        if (headers.first(), headers.get(13)) != (Some(&22), Some(&2)) {
            return None;
        }
        // The version and the random number, then the session ID behind its length
        let (&session_id, rest) = hello.get(34..)?.split_first()?;
        let rest = rest.get(usize::from(session_id)..)?;
        let dtls = u16::from_be_bytes(*rest.first_chunk()?);
        // The extension `use_srtp` with its one profile and no key identifier (RFC 5764, section 4.1.1)
        let srtp = rest.windows(9).find_map(|bytes| match *bytes {
            [0, 14, 0, 5, 0, 2, high, low, 0] => Some(u16::from_be_bytes([high, low])),
            _ => None,
        })?;
        Some(Self { dtls, srtp })
    }
}

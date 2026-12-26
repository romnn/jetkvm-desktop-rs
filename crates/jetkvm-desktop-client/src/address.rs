//! The address a device is reached at.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::str::FromStr;

use tokio_tungstenite::tungstenite::http::uri::Authority;
use url::{ParseError, Url};

/// The port of a device's web server when the address names none.
const HTTP_PORT: u16 = 80;

/// A device's address: the host of its web server and the port it listens at.
///
/// It parses from a host name or IP address with an optional port, such as `jetkvm.local`,
/// `192.168.1.50:8080` or `2001:db8::1`, or from the URL of the device's web page, such as
/// `http://jetkvm.local/`, whose path it ignores.
///
/// It displays as a URL authority: the host, with the port only when it is not 80.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAddress {
    /// The host name or IP address, an IPv6 address in brackets.
    host: String,
    port: u16,
}

impl DeviceAddress {
    /// Returns the `host:port` to resolve or connect to.
    pub(crate) fn host_and_port(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

impl From<SocketAddr> for DeviceAddress {
    fn from(address: SocketAddr) -> Self {
        Self {
            host: match address.ip() {
                IpAddr::V4(ip) => ip.to_string(),
                IpAddr::V6(ip) => format!("[{ip}]"),
            },
            port: address.port(),
        }
    }
}

impl fmt::Display for DeviceAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.port == HTTP_PORT {
            formatter.write_str(&self.host)
        } else {
            write!(formatter, "{}:{}", self.host, self.port)
        }
    }
}

impl FromStr for DeviceAddress {
    type Err = AddressError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        // A URL names its scheme before `://`; a `://` inside a pasted path or query has a `/`,
        // `?` or `#` before it, which a scheme cannot hold.
        let (scheme, rest) = match text.split_once("://") {
            Some((scheme, rest))
                if !scheme.is_empty()
                    && scheme
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
            {
                (scheme.to_ascii_lowercase(), rest)
            }
            _ => ("http".to_owned(), text),
        };
        if scheme != "http" {
            return Err(AddressError::Scheme(scheme));
        }
        // The authority ends where the path, query or fragment starts; only it is parsed, so
        // nothing of a path becomes the host.
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.is_empty() {
            return Err(ParseError::EmptyHost.into());
        }
        // A URL writes an IPv6 address in brackets, which a bare one leaves out.
        let authority = if authority.parse::<Ipv6Addr>().is_ok() {
            format!("[{authority}]")
        } else {
            authority.to_owned()
        };
        // The url crate repairs text the way a browser does, skipping line breaks and control
        // characters and reading a backslash as a slash, so the authority must first hold only
        // what RFC 3986 allows, which none of those are.
        authority
            .parse::<Authority>()
            .map_err(|_| ParseError::InvalidDomainCharacter)?;
        let url = Url::parse(&format!("http://{authority}"))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(AddressError::Login);
        }
        // An http URL always has a host and a port, its own or the default.
        let host = url.host_str().ok_or(ParseError::EmptyHost)?;
        let address = Self {
            host: host.to_owned(),
            port: url.port().unwrap_or(HTTP_PORT),
        };
        // The url crate decodes a percent-encoded host, which can bring back a character, such
        // as `"`, that the requests to the device cannot carry.
        address
            .to_string()
            .parse::<Authority>()
            .map_err(|_| ParseError::InvalidDomainCharacter)?;
        Ok(address)
    }
}

/// Text that is no device address.
#[derive(Debug, thiserror::Error)]
pub enum AddressError {
    /// The text is neither a host with an optional port nor a URL.
    #[error("not a host name, IP address or URL")]
    Malformed(#[from] ParseError),
    /// The URL names a scheme other than `http`, the only one the client speaks.
    #[error("the client reaches devices over http, not {0}")]
    Scheme(String),
    /// The URL carries a user name or password, which the device does not take there.
    #[error("the device takes its password when the client logs in, not in the address")]
    Login,
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Whatever form an address is typed or pasted in, it names the same host and port and
    /// reads back as a URL authority.
    #[test]
    fn parses_hosts_and_urls() -> googletest::Result<()> {
        for (input, host_and_port, display) in [
            // Hosts
            ("192.168.1.50", "192.168.1.50:80", "192.168.1.50"),
            (
                "192.168.1.50:8080",
                "192.168.1.50:8080",
                "192.168.1.50:8080",
            ),
            ("jetkvm.local", "jetkvm.local:80", "jetkvm.local"),
            ("jetkvm.local/", "jetkvm.local:80", "jetkvm.local"),
            (" jetkvm.local\n", "jetkvm.local:80", "jetkvm.local"),
            (
                "jetkvm.local/?next=http://other",
                "jetkvm.local:80",
                "jetkvm.local",
            ),
            // IPv6
            ("::1", "[::1]:80", "[::1]"),
            ("2001:db8::1/", "[2001:db8::1]:80", "[2001:db8::1]"),
            ("[::1]", "[::1]:80", "[::1]"),
            ("[::1]:8080", "[::1]:8080", "[::1]:8080"),
            // URLs of the device's web page
            ("http://192.168.1.50", "192.168.1.50:80", "192.168.1.50"),
            ("HTTP://JetKVM.local/", "jetkvm.local:80", "jetkvm.local"),
            ("http://jetkvm.local:80/", "jetkvm.local:80", "jetkvm.local"),
            (
                "http://jetkvm.local:8080/settings?tab=1",
                "jetkvm.local:8080",
                "jetkvm.local:8080",
            ),
            ("http://[::1]:8080/", "[::1]:8080", "[::1]:8080"),
        ] {
            let address = input.parse::<DeviceAddress>()?;
            assert_that!(address.host_and_port(), eq(host_and_port), "{input:?}");
            assert_that!(address.to_string(), eq(display), "{input:?}");
        }
        Ok(())
    }

    /// Text the client cannot reach a device at is refused before any connection is tried,
    /// rather than read as something else, such as a mistyped port as port 80.
    #[test]
    fn refuses_what_is_no_device_address() {
        for input in [
            "",
            "http://",
            "jetkvm local",
            "https://jetkvm.local",
            "jetkvm.local:808O",
            "http://jetkvm.local:65536/",
            "http://[::1]typo/",
            "fe80::1%3",
            "admin:secret@jetkvm.local",
            "/settings",
            "jetkvm.local:80\t80",
            r#"jetkvm.local""#,
            r"jetkvm.local\:8080",
            "http://jetkvm.local:\u{1b}/",
            "jetkvm%22.local",
        ] {
            assert_that!(input.parse::<DeviceAddress>(), err(anything()), "{input:?}");
        }
    }
}

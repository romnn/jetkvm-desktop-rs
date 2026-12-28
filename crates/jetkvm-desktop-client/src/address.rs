//! The address a device is reached at.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::str::FromStr;

use tokio_tungstenite::tungstenite::http::uri::Authority;
use url::{ParseError, Url};

/// The port that an HTTP URL leaves out, where a JetKVM's web server listens.
pub(crate) const HTTP_PORT: u16 = 80;

/// The port that OS Services listens at for viewers, by its own instructions.
const OS_SERVICES_PORT: u16 = 8080;

/// Where a device can answer whose address names no port.
pub(crate) const PORTS: [u16; 2] = [HTTP_PORT, OS_SERVICES_PORT];

/// A device's address as the user gives it: the host of its web server, and its port if one is named.
///
/// It parses from a host name or IP address with an optional port, such as `office`,
/// `192.168.1.50:8080` or `2001:db8::1`, or from the URL of the device's web page, such as
/// `http://jetkvm.local/`, whose path it ignores.
/// It displays in the same way, with the port only when it names one.
///
/// A port that is named means that port alone.
/// Without one, the device is looked for at port 80, where a JetKVM listens, and at 8080, where OS
/// Services does, each time that something connects to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAddress {
    /// The host name or IP address, an IPv6 address in brackets.
    host: String,
    port: Option<u16>,
}

impl DeviceAddress {
    /// Reads an address that only OS Services can be at, which is port 8080 unless `text` names
    /// another.
    ///
    /// # Errors
    ///
    /// Returns [`AddressError`] for the same text as parsing does.
    pub fn of_os_services(text: &str) -> Result<Self, AddressError> {
        let Self { host, port } = text.parse()?;
        let port = port.or(Some(OS_SERVICES_PORT));
        Ok(Self { host, port })
    }

    /// Returns whether this address leads to the device that was found at `found`, which names its
    /// port.
    #[must_use]
    pub fn leads_to(&self, found: &Self) -> bool {
        self.host == found.host && (self.port.is_none() || self.port == found.port)
    }

    /// Returns the one place that the address names, or `None` when it leaves the port open.
    pub(crate) fn endpoint(&self) -> Option<Endpoint> {
        self.port.map(|port| self.at(port))
    }

    /// Returns every place where the device can answer.
    pub(crate) fn endpoints(&self) -> Vec<Endpoint> {
        match self.endpoint() {
            Some(endpoint) => vec![endpoint],
            None => PORTS.map(|port| self.at(port)).into(),
        }
    }

    fn at(&self, port: u16) -> Endpoint {
        Endpoint {
            host: self.host.clone(),
            port,
        }
    }
}

impl From<SocketAddr> for DeviceAddress {
    fn from(address: SocketAddr) -> Self {
        Self {
            host: match address.ip() {
                IpAddr::V4(ip) => ip.to_string(),
                IpAddr::V6(ip) => format!("[{ip}]"),
            },
            port: Some(address.port()),
        }
    }
}

impl fmt::Display for DeviceAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.port {
            Some(port) => write!(formatter, "{}:{port}", self.host),
            None => formatter.write_str(&self.host),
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
        // It also knows a port 80 that was named, which the url crate drops as the default.
        let port = authority
            .parse::<Authority>()
            .map_err(|_| ParseError::InvalidDomainCharacter)?
            .port_u16();
        let url = Url::parse(&format!("http://{authority}"))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(AddressError::Login);
        }
        // An http URL always has a host.
        let host = url.host_str().ok_or(ParseError::EmptyHost)?;
        let address = Self {
            host: host.to_owned(),
            port,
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

/// Where a device's web server is, to connect to.
///
/// It displays as the authority of the server's URLs, which leaves out port 80.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    host: String,
    port: u16,
}

impl Endpoint {
    /// Returns the `host:port` to resolve or connect to.
    pub(crate) fn host_and_port(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.port == HTTP_PORT {
            formatter.write_str(&self.host)
        } else {
            write!(formatter, "{}:{}", self.host, self.port)
        }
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

    /// Whatever form an address is typed or pasted in, it reads back as the host and the port that it
    /// names.
    #[test]
    fn parses_hosts_and_urls() -> googletest::Result<()> {
        for (input, display) in [
            // Hosts
            ("office", "office"),
            ("192.168.1.50", "192.168.1.50"),
            ("192.168.1.50:8080", "192.168.1.50:8080"),
            ("jetkvm.local:80", "jetkvm.local:80"),
            ("jetkvm.local/", "jetkvm.local"),
            (" jetkvm.local\n", "jetkvm.local"),
            ("jetkvm.local/?next=http://other", "jetkvm.local"),
            // IPv6
            ("::1", "[::1]"),
            ("2001:db8::1/", "[2001:db8::1]"),
            ("[::1]", "[::1]"),
            ("[::1]:80", "[::1]:80"),
            ("[::1]:8080", "[::1]:8080"),
            // URLs of the device's web page
            ("http://192.168.1.50", "192.168.1.50"),
            ("HTTP://JetKVM.local/", "jetkvm.local"),
            ("http://jetkvm.local:80/", "jetkvm.local:80"),
            (
                "http://jetkvm.local:8080/settings?tab=1",
                "jetkvm.local:8080",
            ),
            ("http://[::1]:8080/", "[::1]:8080"),
        ] {
            let address = input.parse::<DeviceAddress>()?;
            assert_that!(address.to_string(), eq(display), "{input:?}");
        }
        Ok(())
    }

    /// Without a port, a device can be a JetKVM or a computer; a port that is named is the only one,
    /// and only OS Services is where a direct connection goes.
    #[test]
    fn an_address_leads_to_the_ports_of_a_device() -> googletest::Result<()> {
        let places = |address: DeviceAddress| -> Vec<_> {
            let endpoints = address.endpoints();
            endpoints.iter().map(Endpoint::host_and_port).collect()
        };
        for (input, any, direct) in [
            ("office", vec!["office:80", "office:8080"], "office:8080"),
            ("office:80", vec!["office:80"], "office:80"),
            ("[::1]:9000", vec!["[::1]:9000"], "[::1]:9000"),
        ] {
            assert_that!(places(input.parse()?), eq(&any), "{input}");
            let of_os_services = DeviceAddress::of_os_services(input)?;
            assert_that!(places(of_os_services), eq(&[direct]), "{input}");
        }
        Ok(())
    }

    /// A machine is recognized by an address without a port wherever it was found, and by one with a
    /// port only there.
    #[test]
    fn an_address_leads_to_what_was_found() -> googletest::Result<()> {
        let found = "office:8080".parse()?;
        for (address, leads_there) in [
            ("office", true),
            ("office:8080", true),
            ("office:80", false),
            ("attic", false),
        ] {
            let address = address.parse::<DeviceAddress>()?;
            assert_that!(address.leads_to(&found), eq(leads_there), "{address}");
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

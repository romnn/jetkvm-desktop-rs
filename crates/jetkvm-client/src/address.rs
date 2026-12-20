//! The address a device is reached at.

use std::fmt;
use std::net::Ipv6Addr;
use std::str::FromStr;

use tokio_tungstenite::tungstenite::http::Uri;
use tokio_tungstenite::tungstenite::http::uri::InvalidUri;

/// The port of a device's web server when the address names none.
const HTTP_PORT: u16 = 80;

/// A device's address: the host of its web server and the port it listens at.
///
/// It parses from a host name or IP address with an optional port, such as `jetkvm.local`,
/// `192.168.1.50:8080` or `fe80::1`, or from the URL of the device's web page, such as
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
        // A URL writes an IPv6 address in brackets, which a bare address leaves out.
        let url = match text.parse::<Ipv6Addr>() {
            Ok(ip) => format!("http://[{ip}]"),
            Err(_) if text.contains("://") => text.to_owned(),
            Err(_) => format!("http://{text}"),
        };
        let uri = url
            .parse::<Uri>()
            .map_err(|source| AddressError::Malformed {
                address: text.to_owned(),
                source,
            })?;
        if let Some(scheme) = uri.scheme_str()
            && scheme != "http"
        {
            return Err(AddressError::Scheme {
                address: text.to_owned(),
                scheme: scheme.to_owned(),
            });
        }
        match uri.authority() {
            Some(authority) if !authority.host().is_empty() => Ok(Self {
                host: authority.host().to_owned(),
                port: authority.port_u16().unwrap_or(HTTP_PORT),
            }),
            _ => Err(AddressError::NoHost {
                address: text.to_owned(),
            }),
        }
    }
}

/// Text that is no device address.
#[derive(Debug, thiserror::Error)]
pub enum AddressError {
    /// The text is neither a host with an optional port nor a URL.
    #[error("{address} is not a host name, IP address or URL")]
    Malformed {
        /// The text as given.
        address: String,
        /// Why it does not parse.
        #[source]
        source: InvalidUri,
    },
    /// The URL names a scheme other than `http`, the only one the client speaks.
    #[error("{address} uses {scheme}, but the client reaches devices over http")]
    Scheme {
        /// The text as given.
        address: String,
        /// The URL's scheme.
        scheme: String,
    },
    /// The URL names no host.
    #[error("{address} names no host")]
    NoHost {
        /// The text as given.
        address: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Whatever form an address is typed or pasted in, it resolves at the same host and
    /// port and reads back as a URL authority.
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
            // IPv6
            ("::1", "[::1]:80", "[::1]"),
            ("[::1]", "[::1]:80", "[::1]"),
            ("[::1]:8080", "[::1]:8080", "[::1]:8080"),
            // URLs of the device's web page
            ("http://192.168.1.50", "192.168.1.50:80", "192.168.1.50"),
            ("http://jetkvm.local/", "jetkvm.local:80", "jetkvm.local"),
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

    /// A URL the client cannot speak to, or text that names no host, is refused before
    /// any connection is tried.
    #[test]
    fn refuses_what_is_no_device_address() {
        assert_that!(
            "https://jetkvm.local".parse::<DeviceAddress>(),
            err(matches_pattern!(AddressError::Scheme {
                scheme: eq("https"),
                ..
            }))
        );
        for input in ["", "http://", "http://:8080/"] {
            assert_that!(input.parse::<DeviceAddress>(), err(anything()), "{input:?}");
        }
        assert_that!(
            "jetkvm local".parse::<DeviceAddress>(),
            err(matches_pattern!(AddressError::Malformed { .. }))
        );
    }
}

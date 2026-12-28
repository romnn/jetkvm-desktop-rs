//! What the examples need to connect to a computer that asks for a key.

use std::sync::Arc;

use color_eyre::eyre;
use jetkvm_desktop_client::session::Acquaintance;

/// Reads the key pair of a viewer that the computer knows from the file `VIEWER_KEY`, and the public
/// key of the computer from `COMPUTER_KEY`.
///
/// A JetKVM needs neither.
pub fn acquaintance() -> eyre::Result<Acquaintance> {
    let mut acquaintance = Acquaintance::default();
    if let Ok(path) = std::env::var("VIEWER_KEY") {
        acquaintance.own = Some(Arc::new(std::fs::read_to_string(path)?.parse()?));
    }
    if let Ok(key) = std::env::var("COMPUTER_KEY") {
        acquaintance.known.push(key.parse()?);
    }
    Ok(acquaintance)
}

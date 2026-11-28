//! The LAN mirror bridge: a paired phone showing the live interview.
//!
//! The phone is a **second display**, not a second control surface. It receives
//! what the two overlays already render — the ticker line and the streaming
//! answers — and it can do nothing else. It cannot start a session, capture
//! anything, or reach any part of the application other than this module.
//!
//! Four properties are load-bearing, and each is enforced somewhere specific
//! rather than assumed:
//!
//! * **Off until asked.** No listener exists until the user enables it, and
//!   disabling it drops the socket and every connection. See `Config::enabled`.
//! * **Nothing leaves the local network.** The bridge is the only listener that
//!   accepts from off-machine, and there is no relay, no cloud, no account.
//! * **Redacted.** Provider names, model ids and latency numbers are stripped
//!   before a frame is built — `redact.rs`, with a test per frame type.
//! * **Gated.** Mirroring is a compliance capability like any other. A denied
//!   gate means no content frame is ever emitted, only a `hello` saying so.

pub mod commands;
pub mod fanout;
pub mod host;
pub mod identity;
pub mod pairing;
pub mod protocol;
pub mod redact;
pub mod server;

use serde::{Deserialize, Serialize};

pub use fanout::Fanout;
pub use pairing::PairedDevice;
pub use protocol::DEFAULT_PORT;

/// What the listener needs from the rest of the application.
///
/// A trait rather than a concrete handle so `server.rs` depends on pairing and
/// fanout alone -- not on `AppConfig`, not on Tauri, and not on the interview.
/// That is what lets the whole connection path be tested against a real socket
/// without starting an application.
pub trait Host: Send + Sync + std::fmt::Debug {
    /// Exchange a displayed pairing code for a device token, and persist the
    /// device. Errs when the code is wrong, expired or already used -- the
    /// listener does not distinguish them to the caller.
    fn pair(&self, presented: &str, label: &str) -> crate::error::Result<pairing::IssuedDevice>;

    /// The device holding this token, if it is still trusted by the identity
    /// currently in use.
    fn authenticate(&self, token: &str) -> Option<PairedDevice>;

    fn note_seen(&self, device_id: &str);

    fn fanout(&self) -> &Fanout;
}

/// The bridge's slice of `AppConfig`.
///
/// Devices live in the configuration rather than in a database of their own so
/// that pairing, revocation and every other change go through the existing
/// atomic configuration write, and so that a person can read and edit the list
/// of phones that can see their interview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Off on a fresh install and after migration. Nothing listens until this
    /// is switched on deliberately.
    pub enabled: bool,
    pub port: u16,
    /// Which local address the QR advertises, when the machine has more than
    /// one. `None` means "decide at enable time and ask if it is ambiguous".
    pub advertised_interface: Option<String>,
    pub devices: Vec<PairedDevice>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_PORT,
            advertised_interface: None,
            devices: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bridge_is_off_on_a_fresh_install() {
        // The whole design rests on this: a phone can only see an interview
        // because somebody deliberately turned the mirror on.
        let config = Config::default();
        assert!(!config.enabled);
        assert!(config.devices.is_empty());
    }

    #[test]
    fn the_default_port_is_clear_of_the_oauth_loopback() {
        // Those are registered redirect URIs bound to 127.0.0.1. Sharing one
        // with a listener that accepts from off-machine would let anything on
        // the network reach the callback server.
        assert!(!crate::auth::loopback::PORTS.contains(&Config::default().port));
    }

    #[test]
    fn a_config_round_trips_through_toml() {
        // It lands in config.toml, which a person reads and edits.
        let config = Config {
            enabled: true,
            port: 7850,
            advertised_interface: Some("192.168.1.42".to_owned()),
            devices: Vec::new(),
        };
        let text = toml::to_string(&config).expect("serialise");
        let back: Config = toml::from_str(&text).expect("deserialise");
        assert_eq!(back, config);
    }

    #[test]
    fn an_older_config_section_gains_defaults_rather_than_failing() {
        // `serde(default)` on the section: a config.toml written before a
        // field existed must still load, or an upgrade becomes a startup
        // error for a feature the user never turned on.
        let back: Config = toml::from_str("enabled = true").expect("deserialise");
        assert!(back.enabled);
        assert_eq!(back.port, DEFAULT_PORT);
    }
}

//! The bridge as the application sees it: lifecycle, persistence, and the gate.
//!
//! `server.rs` and `fanout.rs` know nothing about `AppConfig`, Tauri or the
//! compliance authority. This is where those meet, and it is deliberately the
//! only place, so that the listener can be tested against a real socket without
//! starting an application.
//!
//! Three responsibilities:
//!
//! * **Lifecycle.** Enabling mints or loads an identity, binds a listener and
//!   subscribes to the desktop events the mirror carries. Disabling drops the
//!   socket and every connection with it.
//! * **Persistence.** Paired devices live in `AppConfig`, so pairing and
//!   revocation go through the existing atomic configuration write.
//! * **The gate.** `Capability::MirrorSession` is re-evaluated whenever
//!   compliance state could have changed, and the fanout is told. A denied
//!   session emits no content frame at all.

use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Listener as _, Manager as _};

use crate::bridge::pairing::{IssuedDevice, PendingPairing, Registry};
use crate::bridge::protocol::ByeReason;
use crate::bridge::{identity, redact, server, Fanout, Host, PairedDevice};
use crate::compliance::{Capability, ComplianceGate};
use crate::error::{AppError, Result};
use crate::state::AppState;

/// A running listener and everything it owns.
#[derive(Debug)]
struct Running {
    shutdown: tokio::sync::oneshot::Sender<()>,
    /// Tauri event subscriptions, unlistened when the mirror stops.
    subscriptions: Vec<tauri::EventId>,
    address: String,
    port: u16,
    fingerprint: String,
}

/// The bridge's application-facing handle.
///
/// Held in `AppState`. Everything on it is inert until `enable` is called, and
/// `enable` is only ever called from an IPC command a person triggered.
#[derive(Debug)]
pub struct Bridge {
    fanout: Arc<Fanout>,
    running: Mutex<Option<Running>>,
    pending: Mutex<Option<PendingPairing>>,
    /// The devices as last read from configuration.
    registry: Mutex<Registry>,
    /// Device-list writes, drained by a task that owns the app handle.
    ///
    /// A channel rather than a stored `AppHandle`, and not only for tidiness:
    /// an `AppHandle` is `AppHandle<Wry>`, and holding one in a struct
    /// instantiates the webview runtime's `Debug` and `Drop` glue. In the
    /// application that costs nothing -- the webview is already there -- but
    /// the lib unit-test binary has no WebView2 beside it, and the resulting
    /// imports cannot be resolved at load time. The whole test binary then
    /// dies with `STATUS_ENTRYPOINT_NOT_FOUND` before a single test runs,
    /// which reads as a corrupt build rather than as a line of code.
    ///
    /// Taking an `AppHandle` as a *parameter* is fine, which is what every
    /// other module here does. Only storing one is a problem.
    ///
    /// Queueing the writes also removes a race the first version had: two
    /// pairings in quick succession spawned two independent
    /// read-modify-write tasks against the same configuration.
    persist: Mutex<Option<tokio::sync::mpsc::UnboundedSender<Vec<PairedDevice>>>>,
}

impl Bridge {
    pub fn new(app_version: impl Into<String>) -> Self {
        Self {
            fanout: Arc::new(Fanout::new(app_version)),
            running: Mutex::new(None),
            pending: Mutex::new(None),
            registry: Mutex::new(Registry::default()),
            persist: Mutex::new(None),
        }
    }

    pub fn fanout(&self) -> &Fanout {
        &self.fanout
    }

    pub fn is_running(&self) -> bool {
        self.running.lock().is_ok_and(|guard| guard.is_some())
    }

    /// Where a phone should point, and what pin it should expect.
    pub fn endpoint(&self) -> Option<(String, u16, String)> {
        self.running.lock().ok()?.as_ref().map(|running| {
            (
                running.address.clone(),
                running.port,
                running.fingerprint.clone(),
            )
        })
    }
}

/// The local IPv4 addresses a phone could reach, most likely first.
///
/// Deliberately not mDNS or a broadcast: the QR carries the address, so nothing
/// has to be discoverable, and a machine that announces itself on the network is
/// a machine that announces itself on the network.
pub fn local_addresses() -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for target in PROBES {
        let Some(address) = address_reaching(target) else {
            continue;
        };
        if !found.contains(&address) {
            found.push(address);
        }
    }
    found
}

/// Where to pretend to send, to find out which address we would send *from*.
///
/// Ordered by what a phone is most likely to be on, because the first entry is
/// what pairing advertises when nobody has chosen an interface.
///
/// The default route comes first: on an ordinary home network that is the whole
/// answer, and it is the only probe that can find an address on a subnet nobody
/// thought to list here.
///
/// The rest are the gateways of networks a phone is part of *itself*, and they
/// are here because of the case the default route cannot answer: tethering.
/// Sharing a connection puts the desktop on the phone's network, and the phone
/// is then reachable only over that interface — which is very often not the one
/// carrying the default route. A laptop on an office LAN and tethered to a
/// phone at the same time has both, and the interface the phone can reach is
/// precisely the one *not* facing the internet. Probing only the default route
/// returns the office address, the pairing code carries it, and the phone tries
/// to reach a network it is not on.
const PROBES: &[&str] = &[
    // The default route, whatever it happens to be.
    "8.8.8.8:53",
    // Android USB tethering.
    "192.168.42.1:9",
    // Android Wi-Fi hotspot.
    "192.168.43.1:9",
    // iPhone personal hotspot.
    "172.20.10.1:9",
    // Ordinary home and office LANs, for a machine with no default route.
    "192.168.0.1:9",
    "192.168.1.1:9",
    "10.0.0.1:9",
];

/// The local address the OS would send from, to reach `target`.
///
/// A UDP socket that is never sent on. Connecting one is a question for the
/// routing table rather than a network operation: no packet leaves, the target
/// need not exist or answer, and what comes back is which interface would carry
/// it — which is the interface a phone on that network can reach us on.
///
/// The alternative, enumerating adapters, returns them in an order that has
/// nothing to do with reachability; on a machine with a VPN or a virtual switch
/// the first one is routinely wrong.
///
/// A target with no route of its own falls back to the default route and
/// returns the same address as the first probe, which the caller drops as a
/// duplicate. Probing therefore costs nothing when there is nothing to find.
fn address_reaching(target: &str) -> Option<String> {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect(target).ok()?;
    let address = probe.local_addr().ok()?;
    (!address.ip().is_unspecified() && !address.ip().is_loopback())
        .then(|| address.ip().to_string())
}

/// The addresses to advertise, given what was chosen and what exists.
///
/// A chosen interface wins, but only while the machine still has it. It used to
/// win unconditionally, and that is a trap with a delay on it: somebody picks
/// an address on the office Wi-Fi, the choice is written to configuration, and
/// a week later they are tethering in a hotel. The saved address belongs to a
/// network this machine is no longer on, so the pairing code carries somewhere
/// unreachable — and nothing says so, because binding is on `0.0.0.0` and
/// succeeds regardless. The phone simply never connects.
///
/// So a stale choice is dropped rather than honoured. Discovery is the
/// fallback, which is the same thing that would have happened had nobody chosen
/// at all.
///
/// The chosen address goes first and the rest are kept behind it: the phone is
/// told one address, but the certificate covers every one of them, so switching
/// networks later does not need a fresh identity — and a fresh identity would
/// invalidate every pairing on it.
fn advertisable(chosen: Option<String>, discovered: Vec<String>) -> Vec<String> {
    let Some(chosen) = chosen else {
        return discovered;
    };
    if !discovered.contains(&chosen) {
        // Not an error. The machine moved networks, which is an ordinary thing
        // to do, and the right response is to advertise where it is now.
        tracing::info!(
            target: "bridge",
            %chosen,
            "the chosen mirror interface is not on this machine any more; using what is"
        );
        return discovered;
    }
    let mut ordered = vec![chosen.clone()];
    ordered.extend(discovered.into_iter().filter(|address| *address != chosen));
    ordered
}

/// The name a phone shows for this machine, so somebody with two paired
/// desktops can tell which one they are looking at.
pub fn advertised_name() -> String {
    machine_name()
}

fn machine_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "JBWhisper".to_owned())
}

impl Host for Bridge {
    fn pair(&self, presented: &str, label: &str) -> Result<IssuedDevice> {
        // Taken, not borrowed: the code is consumed whether or not it matched,
        // so a wrong guess costs the whole code rather than buying another try.
        let code = self
            .pending
            .lock()
            .map_err(|_| AppError::Config("the pairing state is unusable".to_owned()))?
            .take()
            .ok_or_else(|| {
                AppError::Config("no pairing code is showing on the desktop".to_owned())
            })?;

        let issued = {
            let mut registry = self
                .registry
                .lock()
                .map_err(|_| AppError::Config("the device registry is unusable".to_owned()))?;
            registry.pair(&code, presented, label, std::time::SystemTime::now())?
        };

        self.persist_devices();
        tracing::info!(
            target: "bridge",
            device = %issued.device.id,
            label = %issued.device.label,
            "a phone paired"
        );
        Ok(issued)
    }

    fn authenticate(&self, token: &str) -> Option<PairedDevice> {
        let fingerprint = self.endpoint().map(|(_, _, pin)| pin)?;
        self.registry
            .lock()
            .ok()?
            .authenticate(token, &fingerprint)
            .cloned()
    }

    fn note_seen(&self, device_id: &str) {
        if let Ok(mut registry) = self.registry.lock() {
            registry.note_seen(device_id);
        }
        self.persist_devices();
    }

    fn fanout(&self) -> &Fanout {
        &self.fanout
    }
}

impl Bridge {
    /// Write the device list back into configuration.
    ///
    /// Spawned rather than awaited: the callers are `Host` methods, which run
    /// on the listener's own task and must not be async -- a connection is not
    /// worth holding open for a disk write. Best-effort for the same reason:
    /// failing to record a `last_seen` must not fail a connection, and a real
    /// write failure surfaces on the next settings command.
    fn persist_devices(&self) {
        let Ok(registry) = self.registry.lock() else {
            return;
        };
        let devices = registry.devices().to_vec();
        drop(registry);

        let Ok(persist) = self.persist.lock() else {
            return;
        };
        if let Some(sender) = persist.as_ref() {
            // Fails only when the mirror has stopped and the writer is gone,
            // which is exactly when there is nothing worth recording.
            let _ = sender.send(devices);
        }
    }

    /// Show a new pairing code, replacing any code already on screen.
    pub fn show_pairing_code(&self) -> Result<(String, u64)> {
        let (_, _, fingerprint) = self
            .endpoint()
            .ok_or_else(|| AppError::validation("Turn the phone mirror on first."))?;
        let pending = PendingPairing::issue(&fingerprint)?;
        let token = pending.token().to_owned();
        let remaining = pending.remaining_secs(std::time::SystemTime::now());
        *self
            .pending
            .lock()
            .map_err(|_| AppError::Config("the pairing state is unusable".to_owned()))? =
            Some(pending);
        Ok((token, remaining))
    }

    /// Withdraw whatever code is on screen.
    pub fn clear_pairing_code(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            *pending = None;
        }
    }

    pub fn devices(&self) -> Vec<PairedDevice> {
        self.registry
            .lock()
            .map(|registry| registry.devices().to_vec())
            .unwrap_or_default()
    }

    pub fn revoke(&self, device_id: &str) -> bool {
        let removed = self
            .registry
            .lock()
            .is_ok_and(|mut registry| registry.revoke(device_id));
        if removed {
            self.persist_devices();
            // Anything currently connected on that token is dropped when the
            // fanout closes; revocation must not wait for the next request.
            self.disconnect_all(ByeReason::Revoked);
        }
        removed
    }

    pub fn revoke_all(&self) -> usize {
        let count = self
            .registry
            .lock()
            .map_or(0, |mut registry| registry.revoke_all());
        if count > 0 {
            self.persist_devices();
            self.disconnect_all(ByeReason::Revoked);
        }
        count
    }

    /// Tell every connected phone to go away, then let them reconnect and be
    /// refused if they are no longer trusted.
    fn disconnect_all(&self, reason: ByeReason) {
        let envelope = self.fanout.bye(reason);
        let _ = self.fanout.publish(envelope.frame);
    }

    /// Re-ask the compliance gate and tell the fanout.
    ///
    /// Called when the mirror starts, when a session's authorisation changes,
    /// and whenever compliance state is written. A denial takes effect on the
    /// next frame rather than the next connection.
    pub async fn refresh_gate(&self, app: &AppHandle) {
        let decision = ComplianceGate::evaluate(app, Capability::MirrorSession).await;
        let reason = if decision.allowed {
            None
        } else {
            Some(decision.message())
        };
        let was = self.fanout.is_allowed();
        self.fanout.set_allowed(decision.allowed, reason);

        if was && !decision.allowed {
            tracing::info!(
                target: "bridge",
                "mirroring was withdrawn mid-session; connected phones are being told"
            );
            self.disconnect_all(ByeReason::NotAuthorised);
        }
    }
}

/// Start the listener and subscribe to the events the mirror carries.
pub async fn enable(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let bridge = &state.bridge;

    if bridge.is_running() {
        return Ok(());
    }

    let config = state.config().await;
    let port = config.bridge.port;
    let addresses = advertisable(
        config.bridge.advertised_interface.clone(),
        local_addresses(),
    );
    let address = addresses.first().cloned().ok_or_else(|| {
        AppError::validation(
            "This machine has no local network address, so a phone has nothing to connect to. \
             Join a Wi-Fi network and try again.",
        )
    })?;

    let data_dir = state.paths.data_dir.clone();
    let identity = identity::load_or_mint(&data_dir, &machine_name(), &addresses)?;
    let fingerprint = identity.fingerprint().to_owned();
    let acceptor = server::acceptor(&identity)?;

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .map_err(|error| {
            AppError::validation(format!(
                "Could not open port {port} for the phone mirror: {error}. Another program may \
                 already be using it."
            ))
        })?;

    // The devices this machine already trusts.
    if let Ok(mut registry) = bridge.registry.lock() {
        *registry = Registry::new(config.bridge.devices.clone());
    }
    // One writer task, owning the app handle, draining device-list changes in
    // the order they happened.
    let (persist_tx, mut persist_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<PairedDevice>>();
    let writer_app = app.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(devices) = persist_rx.recv().await {
            let state = writer_app.state::<AppState>();
            let written = state
                .update_config(move |config| {
                    config.bridge.devices = devices;
                })
                .await;
            if let Err(error) = written {
                tracing::warn!(target: "bridge", %error, "could not persist paired devices");
            }
        }
    });
    if let Ok(mut persist) = bridge.persist.lock() {
        *persist = Some(persist_tx);
    }

    // A new run: sequence numbers restart, so every phone must resync.
    bridge.fanout.restart();
    bridge.refresh_gate(app).await;

    // Subscribe to exactly the events the mirror carries. Nothing is added to
    // the interview path: these are the same events the two overlays receive.
    let mut subscriptions = Vec::new();
    for event in redact::MIRRORED_EVENTS {
        let fanout = Arc::clone(&bridge.fanout);
        let name = (*event).to_owned();
        subscriptions.push(app.listen(*event, move |received| {
            fanout.publish_event(&name, received.payload());
        }));
    }

    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
    let host: Arc<dyn Host> = Arc::clone(bridge) as Arc<dyn Host>;
    tokio::spawn(server::serve(host, listener, acceptor, shutdown_rx));

    if let Ok(mut running) = bridge.running.lock() {
        *running = Some(Running {
            shutdown,
            subscriptions,
            address: address.clone(),
            port,
            fingerprint,
        });
    }

    tracing::info!(target: "bridge", %address, port, "the phone mirror is listening");
    Ok(())
}

/// Stop the listener and drop every connection.
pub fn disable(app: &AppHandle) {
    let state = app.state::<AppState>();
    let bridge = &state.bridge;

    bridge.clear_pairing_code();

    let Ok(mut running) = bridge.running.lock() else {
        return;
    };
    let Some(running) = running.take() else {
        return;
    };

    for subscription in running.subscriptions {
        app.unlisten(subscription);
    }
    // Dropping the sender ends the writer task.
    if let Ok(mut persist) = bridge.persist.lock() {
        *persist = None;
    }
    // Dropping the sender is what the accept loop is waiting on.
    let _ = running.shutdown.send(());
    tracing::info!(target: "bridge", "the phone mirror stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A chosen interface is honoured only while the machine still has it.
    ///
    /// This is the half of the tethering failure that has a delay on it. The
    /// choice is written to configuration, so it outlives the network it was
    /// made on, and `enable` used to take it unconditionally. Nothing reports
    /// the mistake: the listener binds `0.0.0.0` and succeeds either way, the
    /// desktop looks healthy, and the pairing code carries an address on a
    /// network this machine left.
    #[test]
    fn an_interface_that_is_no_longer_on_this_machine_is_not_advertised() {
        let discovered = vec!["192.168.42.63".to_owned(), "10.1.14.7".to_owned()];

        // The office address, saved last week, on a machine now tethered.
        assert_eq!(
            advertisable(Some("192.168.1.24".to_owned()), discovered.clone()),
            discovered,
            "a stale choice was advertised instead of where the machine is"
        );
    }

    #[test]
    fn a_chosen_interface_that_still_exists_is_advertised_first() {
        // Choosing is how somebody resolves a machine with several networks,
        // so the choice has to win when it can be honoured -- and the others
        // have to stay, because the certificate is minted over all of them and
        // re-minting would invalidate every existing pairing.
        let ordered = advertisable(
            Some("10.1.14.7".to_owned()),
            vec!["192.168.42.63".to_owned(), "10.1.14.7".to_owned()],
        );

        assert_eq!(ordered.first().map(String::as_str), Some("10.1.14.7"));
        assert!(ordered.contains(&"192.168.42.63".to_owned()));
        assert_eq!(ordered.len(), 2, "an address was dropped or duplicated");
    }

    #[test]
    fn nothing_chosen_leaves_discovery_in_its_own_order() {
        let discovered = vec!["192.168.42.63".to_owned(), "10.1.14.7".to_owned()];
        assert_eq!(advertisable(None, discovered.clone()), discovered);
    }

    /// Every address a phone might be reachable on gets its own probe.
    ///
    /// The list is the whole of the fix for tethering, and it is a list of
    /// constants that is easy to trim by accident. Each entry is the gateway of
    /// a network a phone creates itself, and losing one puts the desktop back
    /// to advertising an office address to a phone on a hotspot.
    #[test]
    fn the_networks_a_phone_makes_are_all_probed() {
        for (gateway, what) in [
            ("8.8.8.8:53", "the default route"),
            ("192.168.42.1:9", "Android USB tethering"),
            ("192.168.43.1:9", "an Android Wi-Fi hotspot"),
            ("172.20.10.1:9", "an iPhone personal hotspot"),
        ] {
            assert!(
                PROBES.contains(&gateway),
                "{what} is no longer probed, so a phone on it cannot be reached"
            );
        }
        // The default route first: it is what pairing advertises when nobody
        // has chosen, and on an ordinary network it is the right answer.
        assert_eq!(PROBES.first(), Some(&"8.8.8.8:53"));
    }

    #[test]
    fn discovery_never_offers_an_address_a_phone_could_not_dial() {
        // Loopback and `0.0.0.0` are the two that would look like success and
        // be unreachable from anywhere else. Runs on whatever network the test
        // machine happens to have, including none.
        for address in local_addresses() {
            assert_ne!(address, "0.0.0.0");
            assert!(
                !address.starts_with("127."),
                "loopback was offered to a phone: {address}"
            );
        }
    }

    #[test]
    fn discovery_reports_each_interface_once() {
        // Most probes fall back to the default route and return the address the
        // first one already found. Without de-duplication the picker would list
        // the same address up to seven times.
        let found = local_addresses();
        let mut unique = found.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(found.len(), unique.len(), "an address was listed twice");
    }

    #[test]
    fn a_fresh_bridge_is_not_running_and_has_no_endpoint() {
        let bridge = Bridge::new("0.1.0");
        assert!(!bridge.is_running());
        assert!(bridge.endpoint().is_none());
        assert!(bridge.devices().is_empty());
    }

    #[test]
    fn a_pairing_code_cannot_be_shown_before_the_mirror_is_on() {
        // There would be no certificate to bind it to, so a phone that scanned
        // it would be pinning nothing.
        let bridge = Bridge::new("0.1.0");
        assert!(bridge.show_pairing_code().is_err());
    }

    #[test]
    fn pairing_is_refused_when_no_code_is_showing() {
        // Closing the panel withdraws the code. A phone that scanned it a
        // minute ago must not still be able to use it.
        let bridge = Bridge::new("0.1.0");
        assert!(bridge.pair("anything", "Pixel 8").is_err());
    }

    #[test]
    fn revoking_nothing_reports_nothing() {
        let bridge = Bridge::new("0.1.0");
        assert!(!bridge.revoke("no-such-device"));
        assert_eq!(bridge.revoke_all(), 0);
    }

    #[test]
    fn a_local_address_is_never_loopback_or_unspecified() {
        // A QR carrying 127.0.0.1 sends the phone to itself, and one carrying
        // 0.0.0.0 sends it nowhere. Both look like a working code.
        for address in local_addresses() {
            assert_ne!(address, "127.0.0.1");
            assert_ne!(address, "0.0.0.0");
        }
    }

    #[test]
    fn a_machine_always_has_a_name_to_put_in_a_certificate() {
        assert!(!machine_name().is_empty());
    }
}

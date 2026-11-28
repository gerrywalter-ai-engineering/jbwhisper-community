//! The IPC surface for the phone mirror.
//!
//! In its own module rather than in `ipc.rs` because every one of these is
//! about a listener that accepts from off-machine, and keeping them together
//! makes that surface one thing to review.
//!
//! Note what is not here. There is no command to send a frame, no command to
//! reach a paired phone, and no command that takes a device token: the phone is
//! a display, and the renderer's only powers over it are turning the mirror on,
//! showing a code, and taking a device's access away.

use serde::Serialize;
use tauri::{AppHandle, Manager as _, State};

use crate::bridge::{host, PairedDevice};
use crate::compliance::{Capability, ComplianceGate, GateDecision};
use crate::error::Result;
use crate::state::AppState;

/// Published to the panel when a device connects, pairs or is revoked.
pub const STATUS_EVENT: &str = "bridge://status";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeStatus {
    pub enabled: bool,
    /// The address a phone should connect to, once listening.
    pub address: Option<String>,
    pub port: u16,
    /// The SPKI pin a phone will hold. Shown so somebody can compare it with
    /// what their phone reports, which is the only way to check a pairing by
    /// hand.
    pub fingerprint: Option<String>,
    /// Every local address the machine could advertise, for the picker.
    pub available_addresses: Vec<String>,
    pub devices: Vec<PairedDevice>,
    /// What the compliance gate currently says about `MirrorSession`.
    pub decision: GateDecision,
    /// The gate's own sentence when it refuses, rendered here rather than in
    /// the renderer. `COMPLIANCE_GATE.md`: React displays state, Rust decides
    /// it -- and a second copy of the policy wording in TypeScript is a second
    /// thing to drift.
    pub denied_reason: Option<String>,
}

/// A pairing code, in both the form a camera reads and the form a person types.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCode {
    /// The compact payload the QR encodes.
    pub payload: String,
    /// The QR as a grid of booleans, so the panel draws it without an image
    /// encoder and without a data URL in the renderer's CSP.
    pub modules: Vec<Vec<bool>>,
    /// The same values, for a phone that cannot scan.
    pub address: String,
    pub port: u16,
    pub fingerprint: String,
    pub token: String,
    pub expires_in_secs: u64,
}

async fn status_for(app: &AppHandle) -> Result<BridgeStatus> {
    let state = app.state::<AppState>();
    let config = state.config().await;
    let endpoint = state.bridge.endpoint();
    let decision = ComplianceGate::evaluate(app, Capability::MirrorSession).await;

    let denied_reason = if decision.allowed {
        None
    } else {
        Some(decision.message())
    };

    Ok(BridgeStatus {
        enabled: state.bridge.is_running(),
        address: endpoint.as_ref().map(|(address, _, _)| address.clone()),
        port: config.bridge.port,
        fingerprint: endpoint.as_ref().map(|(_, _, pin)| pin.clone()),
        available_addresses: host::local_addresses(),
        devices: state.bridge.devices(),
        decision,
        denied_reason,
    })
}

fn publish(app: &AppHandle, status: &BridgeStatus) {
    use tauri::Emitter as _;
    let _ = app.emit(STATUS_EVENT, status);
}

#[tauri::command]
pub async fn bridge_status(app: AppHandle) -> Result<BridgeStatus> {
    status_for(&app).await
}

/// Turn the mirror on or off.
///
/// The one command that opens a listener. It is deliberately not implied by
/// anything else: starting an interview does not start the mirror, and neither
/// does pairing a phone.
#[tauri::command]
pub async fn set_bridge_enabled(app: AppHandle, enabled: bool) -> Result<BridgeStatus> {
    if enabled {
        require_phone(&app).await?;
        host::enable(&app).await?;
    } else {
        host::disable(&app);
    }

    // Remember the choice, so a restart comes back the way it was left.
    let state = app.state::<AppState>();
    state
        .update_config(move |config| {
            config.bridge.enabled = enabled;
        })
        .await?;

    let status = status_for(&app).await?;
    publish(&app, &status);
    Ok(status)
}

/// Choose which local address the QR advertises.
#[tauri::command]
pub async fn set_bridge_interface(app: AppHandle, address: Option<String>) -> Result<BridgeStatus> {
    require_phone(&app).await?;
    let state = app.state::<AppState>();
    let was_running = state.bridge.is_running();
    state
        .update_config(move |config| {
            config.bridge.advertised_interface = address;
        })
        .await?;

    // The address is baked into the certificate's SAN and into every pairing
    // code, so a running listener is restarted rather than left advertising
    // an address it is no longer reachable on.
    if was_running {
        host::disable(&app);
        host::enable(&app).await?;
    }

    let status = status_for(&app).await?;
    publish(&app, &status);
    Ok(status)
}

/// Show a fresh pairing code.
///
/// Single-use and short-lived, because it is on a screen that may be shared —
/// which for this application is not a hypothetical.
#[tauri::command]
pub async fn bridge_pairing_code(app: AppHandle) -> Result<PairingCode> {
    require_phone(&app).await?;
    let state = app.state::<AppState>();
    let (address, port, fingerprint) = state.bridge.endpoint().ok_or_else(|| {
        crate::error::AppError::validation("Turn the phone mirror on before pairing a device.")
    })?;

    let (token, expires_in_secs) = state.bridge.show_pairing_code()?;

    // Compact keys: a QR's error correction is what makes it readable at an
    // angle in bad light, and every byte saved buys some of it back.
    let payload = serde_json::json!({
        "v": 1,
        "h": address,
        "p": port,
        "f": fingerprint,
        "t": token,
        "n": crate::bridge::host::advertised_name(),
    })
    .to_string();

    let modules = render_qr(&payload)?;

    Ok(PairingCode {
        payload,
        modules,
        address,
        port,
        fingerprint,
        token,
        expires_in_secs,
    })
}

/// Withdraw whatever code is on screen.
#[tauri::command]
pub async fn clear_bridge_pairing_code(app: AppHandle) -> Result<()> {
    app.state::<AppState>().bridge.clear_pairing_code();
    Ok(())
}

#[tauri::command]
pub async fn bridge_devices(state: State<'_, AppState>) -> Result<Vec<PairedDevice>> {
    Ok(state.bridge.devices())
}

#[tauri::command]
pub async fn revoke_bridge_device(app: AppHandle, device_id: String) -> Result<BridgeStatus> {
    app.state::<AppState>().bridge.revoke(&device_id);
    let status = status_for(&app).await?;
    publish(&app, &status);
    Ok(status)
}

#[tauri::command]
pub async fn revoke_all_bridge_devices(app: AppHandle) -> Result<BridgeStatus> {
    app.state::<AppState>().bridge.revoke_all();
    let status = status_for(&app).await?;
    publish(&app, &status);
    Ok(status)
}

/// Mint a new identity, invalidating every pairing.
///
/// The panel says so before calling this. A new key is a new machine as far as
/// every paired phone is concerned, and that is the correct meaning rather than
/// an inconvenience to work around.
#[tauri::command]
pub async fn rotate_bridge_identity(app: AppHandle) -> Result<BridgeStatus> {
    require_phone(&app).await?;
    let state = app.state::<AppState>();
    let was_running = state.bridge.is_running();

    host::disable(&app);
    state.bridge.revoke_all();
    crate::bridge::identity::forget(&state.paths.data_dir)?;

    if was_running {
        host::enable(&app).await?;
    }

    let status = status_for(&app).await?;
    publish(&app, &status);
    Ok(status)
}

/// The pairing code as a grid the panel can draw.
///
/// A grid of booleans rather than an image: the renderer's CSP forbids remote
/// images, and generating a data URL would mean either widening it or shipping
/// a PNG encoder to produce something the panel can draw with divs anyway.
fn render_qr(payload: &str) -> Result<Vec<Vec<bool>>> {
    use qrcode::{EcLevel, QrCode};

    // Medium correction: the code is read from a monitor at arm's length, not
    // from a printed label, so the extra redundancy of a higher level buys
    // little and makes the modules smaller.
    let code =
        QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M).map_err(|error| {
            crate::error::AppError::Config(format!("could not build a pairing code: {error}"))
        })?;

    let width = code.width();
    let colours = code.into_colors();
    Ok(colours
        .chunks(width)
        .map(|row| {
            row.iter()
                .map(|colour| *colour == qrcode::Color::Dark)
                .collect()
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pairing_payload_renders_to_a_square_grid() {
        let payload = r#"{"v":1,"h":"192.168.1.42","p":7850,"f":"abc","t":"def","n":"PC"}"#;
        let modules = render_qr(payload).expect("a grid");

        assert!(!modules.is_empty());
        let width = modules.len();
        for row in &modules {
            assert_eq!(row.len(), width, "the grid must be square");
        }
        // A QR always has a finder pattern in the top-left corner.
        assert!(modules[0][0]);
    }

    #[test]
    fn a_realistic_payload_still_fits_a_code() {
        // Full-length values: a 43-character fingerprint and a 43-character
        // token. If this ever stops fitting, the payload is too fat to scan.
        let payload = serde_json::json!({
            "v": 1,
            "h": "192.168.100.200",
            "p": 7850,
            "f": "x".repeat(43),
            "t": "y".repeat(43),
            "n": "SOME-LONG-MACHINE-NAME",
        })
        .to_string();

        let modules = render_qr(&payload).expect("a grid");
        // Version 10 is 57 modules; past roughly this a phone camera starts
        // needing to be held still, which is not what you want mid-interview.
        assert!(
            modules.len() <= 65,
            "the pairing payload has grown too large to scan comfortably: {} modules",
            modules.len()
        );
    }

    #[test]
    fn the_pairing_window_is_short_enough_to_matter() {
        // The code sits on a screen that may be shared. Two minutes is enough
        // to unlock a phone and aim it; an hour would make it a password.
        assert!(crate::bridge::pairing::PAIRING_TTL.as_secs() <= 300);
    }
}

/// Phone Connection is a Premium feature: every command that opens, pairs or
/// re-keys the mirror asks the JobBlynt entitlements first. Hiding the button
/// is not the boundary; this is. Turning it off and revoking devices stay open
/// to everybody, so nobody is ever stuck with a mirror they cannot close.
async fn require_phone(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    if !state.auth.is_enabled() {
        return Ok(());
    }
    state.entitlements.require(app, "phone.connect").await
}

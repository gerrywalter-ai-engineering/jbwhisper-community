//! Does the desktop's device proof actually satisfy the billing service?
//!
//! The canonical string is implemented twice, in two crates that ship
//! separately: `src-tauri/src/billing/device.rs` here, and
//! `billing-service/src/proof.rs` there. Both have unit tests, and both can
//! pass while disagreeing — a unit test proves an implementation matches its
//! own idea of the format, not that two implementations match each other.
//!
//! A disagreement of one character fails every billing call with
//! `device_proof_invalid`, which reads like a broken key and sends you to look
//! at the wrong thing entirely. This is the test that catches it: a real
//! Ed25519 signature from the real client code, verified by the real server.
//!
//! Ignored by default, because it needs a deployed service and a real Keycloak
//! token. To run it:
//!
//! ```powershell
//! $env:SB_PROOF_TEST_TOKEN = Get-Content access-token.txt
//! cargo test --test billing_device_proof -- --ignored --nocapture
//! ```
//!
//! `SB_PROOF_TEST_BASE_URL` overrides the host; it defaults to staging. The
//! token is read from the environment and never printed.

use sb_interviewer_lib::billing::client::new_uuid;
use sb_interviewer_lib::billing::device::{DeviceKey, Identity, ProofRequest};

const DEFAULT_BASE_URL: &str = "https://billing-staging.qendryx.com";

fn base_url() -> String {
    std::env::var("SB_PROOF_TEST_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.to_owned())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

/// Enroll this machine against the live service.
///
/// Device activation is the right call to prove it with: it is the one that
/// binds the proof to the public key rather than to a device ID, so it needs
/// no prior state on the server, and it exercises the whole path — bearer
/// verification, audience, canonical string, signature, and nonce recording.
#[tokio::test]
#[ignore = "needs a deployed billing service and a real Keycloak token"]
async fn a_real_device_proof_is_accepted_by_the_live_service() {
    let Ok(token) = std::env::var("SB_PROOF_TEST_TOKEN") else {
        panic!("set SB_PROOF_TEST_TOKEN to a Keycloak access token for sb-desktop");
    };

    let identity = Identity::from_access_token(&token).expect("the token should carry iss/sub/azp");
    println!("identity issuer : {}", identity.issuer);
    println!("identity azp    : {}", identity.azp);

    let key = DeviceKey::load_or_create().expect("a device key");
    let public_key = key.public_key_b64();

    let body = serde_json::to_vec(&serde_json::json!({
        "publicKey": public_key,
        "requestId": new_uuid(),
    }))
    .unwrap();

    let proof = key
        .sign(
            &identity,
            &ProofRequest {
                method: "POST",
                origin_form: "/v1/devices/activate",
                body: &body,
                // Enrollment binds to the key, because the server has no device
                // record to look up yet — this call is what creates one.
                binding: &public_key,
                device_id: None,
            },
            unix_now(),
        )
        .expect("signing");

    let response = reqwest::Client::new()
        .post(format!("{}/v1/devices/activate", base_url()))
        .bearer_auth(&token)
        .header("content-type", "application/json")
        .header("x-sb-device-timestamp", proof.timestamp.to_string())
        .header("x-sb-device-nonce", &proof.nonce)
        .header("x-sb-device-signature", &proof.signature)
        .body(body)
        .send()
        .await
        .expect("the billing service should be reachable");

    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    println!("HTTP {status}: {text}");

    assert!(
        status.is_success(),
        "the service rejected a proof this client produced. \
         If the code is `device_proof_invalid`, the two canonical strings have \
         drifted — compare src/billing/device.rs against \
         billing-service/src/proof.rs. Response: {status} {text}"
    );

    let parsed: serde_json::Value = serde_json::from_str(&text).expect("a JSON body");
    assert!(
        parsed
            .get("deviceId")
            .and_then(serde_json::Value::as_str)
            .is_some(),
        "activation should return a deviceId: {text}"
    );
    assert_eq!(
        parsed.get("state").and_then(serde_json::Value::as_str),
        Some("active")
    );

    // The other binding mode. Activation binds the proof to the public key
    // because no device record exists yet; every call after it binds to the
    // device ID instead. That is a different canonical string, so it can drift
    // independently — and it is the one every ordinary billing call uses.
    let device_id = parsed["deviceId"].as_str().unwrap();
    let empty: &[u8] = b"";
    let proof = key
        .sign(
            &identity,
            &ProofRequest {
                method: "GET",
                origin_form: "/v1/billing/status",
                body: empty,
                binding: device_id,
                device_id: Some(device_id),
            },
            unix_now(),
        )
        .expect("signing");

    let response = reqwest::Client::new()
        .get(format!("{}/v1/billing/status", base_url()))
        .bearer_auth(&token)
        .header("x-sb-device-id", device_id)
        .header("x-sb-device-timestamp", proof.timestamp.to_string())
        .header("x-sb-device-nonce", &proof.nonce)
        .header("x-sb-device-signature", &proof.signature)
        .send()
        .await
        .expect("reachable");

    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    println!("status HTTP {status}: {text}");
    assert!(
        status.is_success(),
        "a device-ID-bound proof was rejected: {status} {text}"
    );
    // No plan has been bought, so the honest answer is no tier and inactive.
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("a JSON body");
    assert_eq!(
        parsed.get("deviceId").and_then(serde_json::Value::as_str),
        Some(device_id),
        "status should report the device that asked"
    );
}

/// The same request with one byte of the body changed must be refused.
///
/// Without this, the test above would still pass if the server verified the
/// signature against something other than the body it received — which would
/// let an intercepted request be rewritten in flight.
#[tokio::test]
#[ignore = "needs a deployed billing service and a real Keycloak token"]
async fn a_proof_that_does_not_cover_the_body_is_refused() {
    let Ok(token) = std::env::var("SB_PROOF_TEST_TOKEN") else {
        panic!("set SB_PROOF_TEST_TOKEN to a Keycloak access token for sb-desktop");
    };
    let identity = Identity::from_access_token(&token).unwrap();
    let key = DeviceKey::load_or_create().unwrap();
    let public_key = key.public_key_b64();

    let signed_body = serde_json::to_vec(&serde_json::json!({
        "publicKey": public_key,
        "requestId": new_uuid(),
    }))
    .unwrap();
    let proof = key
        .sign(
            &identity,
            &ProofRequest {
                method: "POST",
                origin_form: "/v1/devices/activate",
                body: &signed_body,
                binding: &public_key,
                device_id: None,
            },
            unix_now(),
        )
        .unwrap();

    // A different requestId: valid JSON, valid signature — for another body.
    let sent_body = serde_json::to_vec(&serde_json::json!({
        "publicKey": public_key,
        "requestId": new_uuid(),
    }))
    .unwrap();

    let response = reqwest::Client::new()
        .post(format!("{}/v1/devices/activate", base_url()))
        .bearer_auth(&token)
        .header("content-type", "application/json")
        .header("x-sb-device-timestamp", proof.timestamp.to_string())
        .header("x-sb-device-nonce", &proof.nonce)
        .header("x-sb-device-signature", &proof.signature)
        .body(sent_body)
        .send()
        .await
        .expect("reachable");

    let status = response.status();
    println!("HTTP {status} (a tampered body must not be accepted)");
    assert!(
        status.is_client_error(),
        "the service accepted a proof that does not cover the body it received"
    );
}

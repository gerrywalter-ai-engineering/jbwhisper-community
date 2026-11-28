//! Can this build actually reach the account service?
//!
//! `#[ignore]`d, because it talks to the real internet and a test suite that
//! fails when the Wi-Fi drops is a test suite people stop trusting. Run it
//! deliberately, when the app says it cannot reach the account service:
//!
//! ```text
//! cargo test --test auth_reachability -- --ignored --nocapture
//! ```
//!
//! It exists because "the URL works in my browser" and "the URL works in
//! PowerShell" answer a different question from "this binary can fetch it".
//! The app pins `rustls-tls-webpki-roots`: a bundled root store, and no AIA
//! fetching of missing intermediates. Windows fetches them; this does not. So
//! the only honest test is the one that uses the same client the app does.

use std::time::Duration;

use sb_interviewer_lib::config::{DEFAULT_AUTH_CLIENT_ID, DEFAULT_AUTH_ISSUER};

fn issuer() -> String {
    // Same precedence the app uses: an explicit override wins.
    std::env::var("SB_AUTH_ISSUER").unwrap_or_else(|_| DEFAULT_AUTH_ISSUER.to_owned())
}

/// The client the app builds, feature for feature.
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(concat!(
            "SecondBrainAIInterviewer/",
            env!("CARGO_PKG_VERSION")
        ))
        .build()
        .expect("a TLS backend")
}

#[tokio::test]
#[ignore = "talks to the real account service"]
async fn the_discovery_document_is_reachable() {
    let issuer = issuer().trim_end_matches('/').to_owned();
    let url = format!("{issuer}/.well-known/openid-configuration");
    println!("\n  issuer:    {issuer}");
    println!("  client_id: {DEFAULT_AUTH_CLIENT_ID}");
    println!("  GET {url}");

    let response = match client().get(&url).send().await {
        Ok(response) => response,
        Err(error) => {
            // The whole point: say *why*, rather than repeating the app's one
            // sentence back. A TLS failure, a DNS failure and a timeout all
            // reach the user as "couldn't reach the account service".
            println!("\n  FAILED: {error}");
            if error.is_timeout() {
                println!("  -> timed out. A firewall or proxy is likely eating it.");
            }
            if error.is_connect() {
                println!("  -> could not connect. DNS, firewall, or the host is down.");
            }
            let mut source: Option<&dyn std::error::Error> = std::error::Error::source(&error);
            while let Some(inner) = source {
                println!("  caused by: {inner}");
                source = inner.source();
            }
            panic!("the account service is unreachable from this build");
        }
    };

    println!("  HTTP {}", response.status());
    assert!(
        response.status().is_success(),
        "discovery answered {}",
        response.status()
    );

    let body: serde_json::Value = response.json().await.expect("discovery is JSON");
    for field in [
        "issuer",
        "authorization_endpoint",
        "token_endpoint",
        "jwks_uri",
    ] {
        let value = body.get(field).and_then(serde_json::Value::as_str);
        println!("  {field}: {}", value.unwrap_or("<missing>"));
        assert!(value.is_some(), "discovery is missing {field}");
    }

    // The issuer in the document must equal the one configured, byte for byte.
    // Every token is checked against it, so a mismatch means nothing signs in.
    assert_eq!(
        body["issuer"].as_str().unwrap_or_default(),
        issuer,
        "the realm's issuer does not match the configured one"
    );
}

#[tokio::test]
#[ignore = "talks to the real account service"]
async fn the_signing_keys_are_reachable() {
    // Discovery succeeding is not enough: sign-in also fetches JWKS to verify
    // the ID token, and that is a second host path which can fail on its own.
    let issuer = issuer().trim_end_matches('/').to_owned();
    let discovery: serde_json::Value = client()
        .get(format!("{issuer}/.well-known/openid-configuration"))
        .send()
        .await
        .expect("discovery reachable")
        .json()
        .await
        .expect("discovery is JSON");

    let jwks_uri = discovery["jwks_uri"].as_str().expect("a jwks_uri");
    println!("\n  GET {jwks_uri}");

    let keys: serde_json::Value = client()
        .get(jwks_uri)
        .send()
        .await
        .expect("jwks reachable")
        .json()
        .await
        .expect("jwks is JSON");

    let count = keys["keys"].as_array().map_or(0, Vec::len);
    println!("  signing keys published: {count}");
    assert!(count > 0, "the realm publishes no signing keys");
}

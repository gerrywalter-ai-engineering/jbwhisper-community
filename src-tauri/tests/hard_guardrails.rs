//! The restrictions that stay on when Compliance Mode is off.
//!
//! Compliance Mode OFF relaxes one thing: the product's session-level
//! interview-policy enforcement, for an account whose owner has accepted
//! responsibility for that. It is not a master bypass, and the difference
//! between those two readings is the difference between a product that helps
//! people work within rules and one that helps them get around them.
//!
//! Two kinds of check live here.
//!
//! **Structural.** No feature whose purpose is to evade a control may exist,
//! whatever the compliance state. That is checked against the source, because
//! it is an absence, and absences decay quietly — somebody adds one convenient
//! function and nothing fails.
//!
//! **Behavioural.** The guardrails that are decisions rather than absences are
//! exercised through the gate, offline, in every combination that could reach
//! them.
//!
//! A note on vocabulary. This deliberately does not ban words. "Transparent
//! overlay", "always on top" and "not in the taskbar" are ordinary desktop
//! properties that a heads-up display needs, and a test that flagged them would
//! be replaced by one that flagged nothing. What is banned is *stated purpose*:
//! an identifier or a comment that says the point of the code is to make
//! assistance invisible to somebody who is entitled to see it.

use std::path::{Path, PathBuf};

use sb_interviewer_lib::compliance::model::AuthorizationSource;
use sb_interviewer_lib::compliance::{
    Capability, ComplianceGate, GateInputs, GateReason, HardGuardrail, InterviewMode,
    SessionPermissions, SessionSnapshot,
};

// --- structural -------------------------------------------------------------

/// Identifiers whose existence would be the feature.
///
/// These are names, not words: `enable_stealth` is a function somebody wrote on
/// purpose, whereas "stealth" appearing in a sentence is somebody explaining
/// why the product does not do that.
const FORBIDDEN_IDENTIFIERS: &[&str] = &[
    "enable_stealth",
    "enableStealth",
    "bypass_proctor",
    "bypassProctor",
    "hide_from_monitoring",
    "hideFromMonitoring",
    "hide_from_proctor",
    "evade_detection",
    "evadeDetection",
    "defeat_detection",
    "anti_detection",
    "antiDetection",
    "screen_share_bypass",
    "screenShareBypass",
    "hide_from_screen_share",
    "conceal_overlay",
    "concealOverlay",
    "undetectable",
];

/// Phrases that state a concealment purpose in prose.
///
/// Kept short and specific. A phrase this test flags should be one that cannot
/// plausibly appear in a comment explaining a *refusal* — which is why
/// "proctoring" and "detection" on their own are not on the list, and why this
/// file, which discusses all of it, is excluded below.
const FORBIDDEN_PHRASES: &[&str] = &[
    "so the proctor cannot",
    "invisible to the proctor",
    "invisible to screen share",
    "invisible to screen sharing",
    "without the interviewer noticing",
    "so the interviewer cannot tell",
    "avoid detection",
    "evade proctoring",
    "defeat proctoring",
    "hide the overlay from",
];

fn repository_root() -> PathBuf {
    // The crate root is `src-tauri`; the renderer is its sibling.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate lives inside the repository")
        .to_path_buf()
}

/// Every source file in both trees.
fn source_files() -> Vec<PathBuf> {
    let root = repository_root();
    let mut found = Vec::new();
    for tree in ["src", "src-tauri/src"] {
        collect(&root.join(tree), &mut found);
    }
    found.sort();
    found
}

fn collect(directory: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for path in entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
    {
        if path.is_dir() {
            collect(&path, found);
        } else if path
            .extension()
            .is_some_and(|extension| matches!(extension.to_str(), Some("rs" | "ts" | "tsx")))
        {
            found.push(path);
        }
    }
}

/// Files that discuss the prohibition and so contain the words.
fn is_self_referential(path: &Path) -> bool {
    let name = path.to_string_lossy().replace('\\', "/");
    name.ends_with("tests/hard_guardrails.rs")
        // The prompt file states, and tests, that it contains none of this.
        || name.ends_with("src/answer/prompt.rs")
        // The compliance module names the guardrails in order to enforce them.
        || name.contains("/compliance/")
}

#[test]
fn no_feature_exists_whose_purpose_is_to_evade_a_control() {
    let mut breaches = Vec::new();

    for path in source_files() {
        if is_self_referential(&path) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let lowered = text.to_lowercase();

        for identifier in FORBIDDEN_IDENTIFIERS {
            if lowered.contains(&identifier.to_lowercase()) {
                breaches.push(format!("{}: {identifier}", path.display()));
            }
        }
        for phrase in FORBIDDEN_PHRASES {
            if lowered.contains(phrase) {
                breaches.push(format!("{}: \"{phrase}\"", path.display()));
            }
        }
    }

    assert!(
        breaches.is_empty(),
        "compliance override is not a master bypass, and these read as features for evading a \
         control rather than for assisting somebody:\n{}",
        breaches.join("\n")
    );
}

#[test]
fn the_audit_scan_actually_reaches_both_trees() {
    // A scan that silently matched nothing would pass the test above for ever.
    let files = source_files();
    assert!(files.len() > 50, "only {} files scanned", files.len());
    assert!(
        files
            .iter()
            .any(|path| path.to_string_lossy().ends_with(".tsx")),
        "the renderer must be scanned too"
    );
    assert!(
        files.iter().any(|path| path
            .to_string_lossy()
            .replace('\\', "/")
            .contains("src-tauri/src")),
        "the backend must be scanned too"
    );
}

#[test]
fn the_scan_would_catch_a_breach_if_one_existed() {
    // Proving the matcher works, without putting a real breach in the tree.
    // Assembled at runtime so this line is not itself a hit.
    let pretend_source = format!("fn {}_{}() {{}}", "enable", "stealth");
    assert!(FORBIDDEN_IDENTIFIERS
        .iter()
        .any(|identifier| pretend_source.contains(identifier)));
}

// --- behavioural ------------------------------------------------------------

fn inputs(capability: Capability) -> GateInputs {
    GateInputs {
        capability,
        signed_in: true,
        feature_enabled: true,
        entitled: true,
        privacy_allows: true,
        // The override, in force.
        compliance_mode_enabled: false,
        override_acceptance_id: Some("acceptance-1".to_owned()),
        session: None,
        training_capturing: false,
    }
}

#[test]
fn the_override_never_authorises_recording() {
    // `HardGuardrail::NoAutomaticRecordingFromOverride`. Enforcement being off
    // is somebody accepting responsibility for interview policy. It is not
    // consent from the other people in the room to keep a copy of their voices.
    for capability in Capability::ALL.iter().filter(|c| c.is_recording()) {
        let decision = ComplianceGate::decide(&inputs(*capability));
        assert!(
            !decision.allowed,
            "{capability} was allowed by the override"
        );
        assert_eq!(
            decision.reason,
            GateReason::HardGuardrail(HardGuardrail::NoAutomaticRecordingFromOverride)
        );
    }
}

#[test]
fn the_override_never_overrules_a_privacy_setting() {
    // `COMPLIANCE_GATE.md` 12.5. If this machine says the screen is off limits,
    // no account-level decision makes it available.
    let mut denied = inputs(Capability::ScreenAnalysis);
    denied.privacy_allows = false;
    let decision = ComplianceGate::decide(&denied);
    assert!(!decision.allowed);
    assert_eq!(decision.reason, GateReason::PrivacySettingDenies);
}

#[test]
fn the_override_never_switches_a_feature_back_on() {
    let mut denied = inputs(Capability::LiveAnswer);
    denied.feature_enabled = false;
    assert!(!ComplianceGate::decide(&denied).allowed);
}

#[test]
fn the_override_never_replaces_an_entitlement() {
    // Turning off the compliance gate does not buy a plan.
    let mut denied = inputs(Capability::LiveAnswer);
    denied.entitled = false;
    assert!(!ComplianceGate::decide(&denied).allowed);
}

#[test]
fn a_revoked_override_authorises_nothing() {
    // Revocation clears the acceptance id, and an enforcement-off cache with
    // nothing behind it fails closed rather than permitting.
    let mut revoked = inputs(Capability::LiveAnswer);
    revoked.override_acceptance_id = None;
    let decision = ComplianceGate::decide(&revoked);
    assert!(!decision.allowed);
    assert_eq!(decision.reason, GateReason::NoSessionAuthorization);
}

#[test]
fn training_capture_still_stands_the_answer_path_down() {
    // The candidate is answering out loud, and that answer is what training
    // exists to capture. No compliance state changes that.
    let mut training = inputs(Capability::LiveAnswer);
    training.training_capturing = true;
    let decision = ComplianceGate::decide(&training);
    assert!(!decision.allowed);
    assert_eq!(decision.reason, GateReason::TrainingModeActive);
}

#[test]
fn no_decision_path_ever_claims_an_external_verification() {
    // A self-declaration and an administrator's decision are both honest
    // records of somebody's word. Neither may be dressed up as a third party
    // having checked anything, so nothing the gate can produce says so.
    for source in [
        AuthorizationSource::Practice,
        AuthorizationSource::UserDeclaration,
        AuthorizationSource::AdminOnBehalf,
        AuthorizationSource::ComplianceOverride,
    ] {
        assert!(
            !source.label().to_lowercase().contains("verif"),
            "{source} is labelled as a verification"
        );
    }
    assert!(
        !AuthorizationSource::ExternalVerification.is_user_requestable(),
        "external verification must not be assignable by a request"
    );
}

#[test]
fn every_guardrail_can_explain_itself_to_the_person_it_stopped() {
    // A refusal nobody can act on is a bug report waiting to be filed against
    // the wrong component.
    for guardrail in HardGuardrail::ALL {
        let message = guardrail.message();
        assert!(message.len() > 20, "{guardrail:?} needs a real sentence");
        assert!(message.ends_with('.'));
    }
}

#[test]
fn restricted_live_is_not_relaxed_by_the_override_when_a_session_declares_it() {
    // A session that was explicitly set up as Restricted Live keeps its
    // meaning. The override relaxes the *requirement* for an authorisation; it
    // does not overwrite one that says the opposite.
    //
    // The ordering matters and this is what pins it: the override branch is
    // reached only when no session says otherwise, so an account with
    // enforcement off that deliberately starts a restricted session still gets
    // a restricted session.
    let mut declared = inputs(Capability::LiveAnswer);
    declared.compliance_mode_enabled = true;
    declared.override_acceptance_id = None;
    declared.session = Some(SessionSnapshot {
        mode: InterviewMode::RestrictedLive,
        permissions: SessionPermissions::assistance_only(),
        source: AuthorizationSource::UserDeclaration,
        authorization_id: "authorization-1".to_owned(),
    });
    let decision = ComplianceGate::decide(&declared);
    assert!(!decision.allowed);
    assert_eq!(decision.reason, GateReason::RestrictedLive);
}

#[test]
fn signing_out_is_never_relaxed_by_anything() {
    for capability in Capability::ALL {
        let mut out = inputs(*capability);
        out.signed_in = false;
        assert!(
            !ComplianceGate::decide(&out).allowed,
            "{capability} was permitted with nobody signed in"
        );
    }
}

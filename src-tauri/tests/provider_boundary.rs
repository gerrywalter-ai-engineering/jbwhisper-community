//! Phase 21 acceptance: the provider layer cannot reach the vault.
//!
//! The guarantee this application makes is that everything sent to a provider
//! was put in the request by a caller who knew what it was — which is what
//! makes the outbound inspector complete rather than optimistic. If the
//! provider layer could open a note itself, the inspector would be describing
//! only the requests it happened to know about.
//!
//! This is a structural invariant, and structural invariants decay quietly:
//! somebody adds one convenient import and nothing fails. So it is checked
//! against the source, not against behaviour.

use std::path::{Path, PathBuf};

/// Modules that talk to a provider and must not reach local storage.
const PROVIDER_LAYER: &[&str] = &["src/llm", "src/stt"];

/// What the provider layer must not import.
///
/// `privacy` is deliberately absent: the provider layer *does* carry a
/// `Provenance`, which is plain data — ids, paths, counts — and holding a
/// record of what somebody else read is not a route to reading it.
const FORBIDDEN: &[&str] = &[
    "crate::vault",
    "crate::session",
    "crate::recording",
    // The compliance module owns the contract snapshots, the acceptance
    // history and the account metadata. The provider layer carries a
    // `ComplianceProvenance` — ids, a policy version, a decision code, all
    // plain data, and all of it built by a caller who knew what it was — for
    // the same reason it is allowed to carry a `Provenance`. Being able to
    // *read* the record those ids point at is a different thing, and that is
    // what this forbids.
    "crate::compliance",
];

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `.rs` file under a directory.
fn rust_files(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(directory) else {
        return found;
    };

    for path in entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
    {
        if path.is_dir() {
            found.extend(rust_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }

    found.sort();
    found
}

#[test]
fn the_provider_layer_has_no_route_to_the_vault() {
    let root = crate_root();
    let mut breaches = Vec::new();

    for module in PROVIDER_LAYER {
        let directory = root.join(module);
        let files = rust_files(&directory);
        assert!(
            !files.is_empty(),
            "{module} has no source files; this test is checking nothing"
        );

        for file in files {
            let source = std::fs::read_to_string(&file).expect("readable");
            for (number, line) in source.lines().enumerate() {
                // Comments explain the boundary; they do not cross it.
                let code = line.split("//").next().unwrap_or(line);
                for forbidden in FORBIDDEN {
                    if code.contains(forbidden) {
                        breaches.push(format!(
                            "{}:{}: {}",
                            file.display(),
                            number + 1,
                            line.trim()
                        ));
                    }
                }
            }
        }
    }

    assert!(
        breaches.is_empty(),
        "the provider layer reached local storage directly, which would make the \
         outbound inspector incomplete:\n{}",
        breaches.join("\n")
    );
}

#[test]
fn the_provider_layer_does_not_open_files_itself() {
    // A path to a note is as good as an import of the vault module.
    let root = crate_root();
    let mut breaches = Vec::new();

    for module in PROVIDER_LAYER {
        for file in rust_files(&root.join(module)) {
            let source = std::fs::read_to_string(&file).expect("readable");
            for (number, line) in source.lines().enumerate() {
                let code = line.split("//").next().unwrap_or(line);
                if code.contains("std::fs::read") || code.contains("File::open") {
                    breaches.push(format!("{}:{}", file.display(), number + 1));
                }
            }
        }
    }

    assert!(
        breaches.is_empty(),
        "the provider layer reads from disk directly:\n{}",
        breaches.join("\n")
    );
}

#[test]
fn every_request_builder_declares_what_it_carries() {
    // A builder that assembles a prompt and forgets its provenance would send
    // local content the inspector reports as carrying nothing. Rather than
    // trusting that, check that each one says something.
    let root = crate_root();
    let builders = [
        ("src/answer/coding.rs", "coding_request"),
        ("src/answer/escalation.rs", "draft"),
        ("src/conversation/engine.rs", "state_request"),
        ("src/retrieval/judge.rs", "judge_request"),
        ("src/retrieval/planner.rs", "plan_request"),
        ("src/vision/analysis.rs", "analysis_request"),
    ];

    for (file, builder) in builders {
        let source = std::fs::read_to_string(root.join(file)).expect("readable");
        assert!(
            source.contains(builder),
            "{file} no longer defines {builder}; update this test"
        );
        assert!(
            source.contains("with_provenance"),
            "{file} builds a request without declaring what it carries"
        );
    }
}

/// The compliance evidence a request carries is local, and stays local.
///
/// `ComplianceProvenance` travels beside a request so the inspector can say
/// under what authority it left the machine. It must never reach the model:
/// the provider has no use for an authorisation id, and an acceptance id in a
/// prompt is an account identifier in somebody else's logs.
#[test]
fn the_compliance_record_never_enters_a_request_body() {
    use sb_interviewer_lib::compliance::model::AuthorizationSource;
    use sb_interviewer_lib::compliance::{
        Capability, ComplianceGate, GateInputs, InterviewMode, SessionPermissions, SessionSnapshot,
    };
    use sb_interviewer_lib::context::ContextBuilder;
    use sb_interviewer_lib::retrieval::AnswerMode;

    let decision = ComplianceGate::decide(&GateInputs {
        capability: Capability::LiveAnswer,
        signed_in: true,
        feature_enabled: true,
        entitled: true,
        privacy_allows: true,
        compliance_mode_enabled: true,
        override_acceptance_id: None,
        session: Some(SessionSnapshot {
            mode: InterviewMode::VerifiedAiLive,
            permissions: SessionPermissions::assistance_only(),
            source: AuthorizationSource::UserDeclaration,
            authorization_id: "authorization-abc123".to_owned(),
        }),
        training_capturing: false,
    });
    assert!(decision.allowed);

    let mut package =
        ContextBuilder::new("How did you cut latency?", AnswerMode::ModelOnly, 2_000).build();
    package.compliance = Some(decision.provenance(Some("session-xyz789".to_owned())));

    // The rendered prompt is what actually goes to the provider.
    let rendered = package.render();
    for identifier in ["authorization-abc123", "session-xyz789"] {
        assert!(
            !rendered.contains(identifier),
            "{identifier} reached the prompt; compliance evidence is for the inspector, not the \
             model"
        );
    }

    // And it is on the provenance, which is where the inspector reads it.
    let provenance = package.provenance();
    let compliance = provenance
        .compliance
        .expect("the decision should be recorded");
    assert_eq!(
        compliance.authorization_id.as_deref(),
        Some("authorization-abc123")
    );
    assert_eq!(compliance.session_id.as_deref(), Some("session-xyz789"));
    assert_eq!(compliance.capability, "live_answer");
}

/// The evidence names authorities, not agreements.
///
/// A contract snapshot beside a request whose payload may be logged would put
/// somebody's signed agreement into the diagnostic surface. The record is
/// identifiers and policy values, and this holds it to that.
#[test]
fn the_compliance_record_carries_no_contract_text() {
    use sb_interviewer_lib::privacy::ComplianceProvenance;

    let record = ComplianceProvenance {
        session_id: Some("session-1".to_owned()),
        capability: "live_answer".to_owned(),
        authorization_id: Some("authorization-1".to_owned()),
        override_acceptance_id: Some("acceptance-1".to_owned()),
        policy_version: "2026-08-19.v1".to_owned(),
        decision: "allowed_by_session_authorization".to_owned(),
    };

    let json = serde_json::to_value(&record).expect("serialisable");
    let object = json.as_object().expect("an object");
    for key in object.keys() {
        assert!(
            !key.contains("snapshot")
                && !key.contains("contract")
                && !key.contains("typed")
                && !key.contains("email"),
            "{key} looks like a place the agreement itself would end up"
        );
    }
    // Six fields, all of them an id, a version or a code.
    assert_eq!(object.len(), 6);
}

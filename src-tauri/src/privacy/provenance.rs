//! What local context an outbound request carried.
//!
//! The question the inspector has to answer is not "how big was the request"
//! but "which of my notes just left this machine". So provenance is recorded as
//! identity — the note paths, the chunk ids, whether a screenshot went with it —
//! rather than as a byte count that could describe anything.
//!
//! It is built at the point the context is assembled, not guessed at from the
//! serialised messages afterwards. Reconstructing what a prompt contained by
//! parsing the prompt is how an inspector ends up confidently wrong.

//! This type is deliberately plain data — ids, paths, counts. It imports
//! nothing from the vault or the retrieval layer, so the provider layer can
//! carry one without that being a route to anything. Building it from a context
//! package is the package's job, in [`ContextPackage::provenance`].
//!
//! [`ContextPackage::provenance`]: crate::context::ContextPackage::provenance

use serde::Serialize;

/// What a request took from this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provenance {
    /// Vault chunk ids, in the order they appeared in the prompt.
    pub vault_chunks: Vec<String>,
    /// The notes those chunks came from, deduplicated. This is the line most
    /// people actually want to read.
    pub vault_paths: Vec<String>,
    /// Turns of this interview's transcript that were included.
    pub session_turns: usize,
    /// Chunks quoted from earlier in this session.
    pub session_chunks: usize,
    /// Typed bounded specialist reports fused as reasoning context. These are
    /// never counted as candidate evidence.
    pub specialist_reports: usize,
    /// Bounded metadata for local tool results sent back to a model. Tool
    /// content is excluded unless outbound payload logging is explicitly on.
    pub tool_outputs: Vec<ToolOutputProvenance>,
    /// Set when a screenshot or a description of one was attached.
    pub screen: Option<ScreenProvenance>,
    /// Evidence that was found but dropped to fit the budget. Reported so the
    /// inspector shows what was left out rather than implying everything fitted.
    pub dropped_evidence: usize,
    /// Style examples the request carried.
    ///
    /// Counted separately from evidence and never added to it, because they are
    /// a different kind of thing: de-factualised sentences the candidate once
    /// said, sent to shape the wording of an answer rather than to support a
    /// claim in it. They are still the candidate's own words leaving the
    /// machine, which is why the inspector is told about them at all.
    pub voice_examples: usize,
    /// Whether the request carried a description of how the candidate speaks.
    pub voice_profile: bool,
    /// Under what authority this request was permitted to leave the machine.
    ///
    /// `None` for anything that did not go through a capability gate — a
    /// benchmark, a diagnostic, an internal routing call. Present on every
    /// interview-bound request, which is the set anybody auditing this actually
    /// cares about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compliance: Option<ComplianceProvenance>,
}

/// The compliance decision one outbound request was made under.
///
/// Identifiers and policy values only. There is deliberately no field here for
/// the contract text, the acknowledgements, the typed name or anything else
/// from the account record: this travels beside a request whose payload may be
/// logged, and the agreement somebody signed is not part of what an inspector
/// needs in order to answer "why was this allowed".
///
/// It is local evidence. Nothing here is sent to the provider — the request
/// carries it for the inspector and the audit log, not in its body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComplianceProvenance {
    /// The interview this belonged to.
    pub session_id: Option<String>,
    /// Which capability was required.
    pub capability: String,
    /// The session authorisation that permitted it, when one did.
    pub authorization_id: Option<String>,
    /// The override acceptance that permitted it, when that is what did.
    pub override_acceptance_id: Option<String>,
    pub policy_version: String,
    /// The machine-readable reason, matching the gate decision.
    pub decision: String,
}

/// What of the screen went out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenProvenance {
    /// True when the pixels themselves were attached, false when only a
    /// description written from them was. The difference matters to anyone
    /// deciding whether this is acceptable.
    pub image_attached: bool,
    pub display: Option<String>,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

impl Provenance {
    /// Whether anything from this machine's own files went out.
    ///
    /// A request with no local context is a model answering from what it knows,
    /// which is a materially different thing to explain to somebody.
    pub fn carries_local_context(&self) -> bool {
        !self.vault_chunks.is_empty()
            || self.session_turns > 0
            || self.session_chunks > 0
            || self.specialist_reports > 0
            || !self.tool_outputs.is_empty()
            || self.screen.is_some()
            || self.voice_examples > 0
            || self.voice_profile
    }

    /// Note an attached image.
    #[must_use]
    pub fn with_image(mut self, display: &str, width: u32, height: u32, bytes: usize) -> Self {
        self.screen = Some(ScreenProvenance {
            image_attached: true,
            display: Some(display.to_owned()),
            width,
            height,
            bytes,
        });
        self
    }

    /// Record the authority this request went out under.
    #[must_use]
    pub fn with_compliance(mut self, compliance: ComplianceProvenance) -> Self {
        self.compliance = Some(compliance);
        self
    }

    /// Note a *description* of the screen rather than the screen itself.
    #[must_use]
    pub fn with_screen_description(mut self, chars: usize) -> Self {
        self.screen = Some(ScreenProvenance {
            image_attached: false,
            display: None,
            width: 0,
            height: 0,
            bytes: chars,
        });
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutputProvenance {
    pub tool: String,
    pub source: String,
    pub items: usize,
    pub chars: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_carrying_nothing_local_says_so() {
        // A model answering from what it knows is a materially different thing
        // to explain to somebody than one reading their notes.
        let provenance = Provenance::default();

        assert!(!provenance.carries_local_context());
        assert!(provenance.vault_paths.is_empty());
        assert!(provenance.screen.is_none());
    }

    #[test]
    fn a_single_note_makes_a_request_carry_local_context() {
        let provenance = Provenance {
            vault_chunks: vec!["vc_1".into()],
            vault_paths: vec!["Notes/Runtime.md".into()],
            ..Provenance::default()
        };

        assert!(provenance.carries_local_context());
    }

    #[test]
    fn a_style_example_counts_as_local_context() {
        // Section 22: voice data goes out under the same disclosure as
        // everything else. A request carrying nothing but the candidate's own
        // de-factualised sentences is still a request carrying their words.
        let provenance = Provenance {
            voice_examples: 2,
            voice_profile: true,
            ..Provenance::default()
        };

        assert!(provenance.carries_local_context());
    }

    #[test]
    fn transcript_turns_alone_count_as_local_context() {
        // The interview's own words are local content too.
        let provenance = Provenance {
            session_turns: 1,
            ..Provenance::default()
        };

        assert!(provenance.carries_local_context());
    }

    #[test]
    fn an_attached_image_records_which_display_and_how_big() {
        let provenance = Provenance::default().with_image("DISPLAY1", 1_280, 720, 96_000);
        let screen = provenance.screen.clone().expect("screen noted");

        assert!(screen.image_attached);
        assert_eq!(screen.display.as_deref(), Some("DISPLAY1"));
        assert_eq!(screen.width, 1_280);
        assert_eq!(screen.bytes, 96_000);
        assert!(provenance.carries_local_context());
    }

    #[test]
    fn a_screen_description_is_not_recorded_as_an_attached_image() {
        // The difference matters to anyone deciding whether this is acceptable:
        // one sends pixels, the other sends a sentence written from them.
        let screen = Provenance::default()
            .with_screen_description(120)
            .screen
            .expect("screen noted");

        assert!(!screen.image_attached);
        assert!(screen.display.is_none());
        assert_eq!(screen.bytes, 120);
    }
}

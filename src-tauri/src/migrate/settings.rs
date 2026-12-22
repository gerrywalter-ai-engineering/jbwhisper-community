//! Settings and model-configuration migrations.
//!
//! The rule this exists to protect is the one the configuration loader has had
//! since phase 1: a file we cannot understand is a startup error, never a
//! silent reset. Losing somebody's model routing and vault path because a field
//! was renamed would be worse than refusing to start — they would find out
//! mid-interview.
//!
//! So migration is explicit and additive. Each step takes the raw TOML, does
//! one named thing to it, and says what it did. A file from a version we do not
//! have a step for is an error with the version in it, not a guess.
//!
//! Migrations run on the parsed *document*, before it becomes an `AppConfig`.
//! Deserialising first would mean serde had already applied defaults and
//! discarded whatever the old field was called, which is exactly the
//! information a migration needs.

use serde::Serialize;
use toml::Value;

use crate::error::{AppError, Result};

/// The schema this build writes.
///
/// Bump it in the same commit as the step that reaches it, or a file written by
/// the new build will be migrated by the next one.
pub const CURRENT_VERSION: u32 = 13;

/// What a migration run did, for the log and the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Migration {
    pub from: u32,
    pub to: u32,
    /// One line per change, in the order they happened.
    pub changes: Vec<String>,
    /// Where the file was copied before anything touched it.
    pub backup: Option<String>,
}

impl Migration {
    pub fn is_noop(&self) -> bool {
        self.from == self.to && self.changes.is_empty()
    }
}

/// Model identifiers that have been renamed by their providers.
///
/// A configuration naming a retired model would otherwise fail every request
/// for that role until somebody worked out why. The old name is only replaced
/// when it matches exactly — a substring rule would rewrite `gpt-4o-mini` into
/// something nobody asked for.
const RENAMED_MODELS: &[(&str, &str)] = &[
    // Retired during phase 3: the beta realtime transcription models were
    // replaced by the GA one, which takes a different session shape. Left on
    // the realtime socket they connect but transcribe badly — laggy, and
    // dropping most of what was said.
    ("gpt-4o-realtime-preview", "gpt-live-transcribe"),
    ("gpt-4o-mini-realtime-preview", "gpt-live-transcribe"),
    ("gpt-4o-transcribe", "gpt-live-transcribe"),
    ("gpt-4o-mini-transcribe", "gpt-live-transcribe"),
];

/// Read the schema version a document claims.
///
/// An absent version is 0: every file written before versioning existed.
fn version_of(document: &Value) -> u32 {
    document
        .get("schema_version")
        .and_then(Value::as_integer)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(0)
}

/// Bring a configuration document up to [`CURRENT_VERSION`].
///
/// Returns the migrated document and what changed. A document already at the
/// current version is returned untouched with no changes, so callers can tell
/// "nothing to do" from "migrated silently".
pub fn migrate(mut document: Value) -> Result<(Value, Migration)> {
    let from = version_of(&document);

    if from > CURRENT_VERSION {
        // Written by a newer build. Guessing at fields we do not know would
        // quietly discard them; saying so lets somebody install the right
        // version instead.
        return Err(AppError::Config(format!(
            "this configuration was written by a newer version of the app \
             (schema {from}, this build understands {CURRENT_VERSION}). Install \
             the newer version, or move config.toml aside to start fresh."
        )));
    }

    let mut changes = Vec::new();
    let mut version = from;

    while version < CURRENT_VERSION {
        match version {
            0 => {
                changes.extend(rename_retired_models(&mut document));
                changes.push("stamped the configuration with a schema version".to_owned());
            }
            // Step 0 walked `models.profiles` and `models.overrides`. There is
            // no `models.profiles` — the profiles are `models.best`,
            // `models.balanced` and `models.fast` — so the rename reached
            // nothing and every configuration kept its retired transcription
            // model. This step is the same rename against the whole `models`
            // table, and exists as its own version so configurations already
            // stamped 1 get the fix rather than being considered done.
            1 => changes.extend(rename_retired_models(&mut document)),
            // Run01 adds a dedicated orchestration role. Existing profiles
            // must gain it before typed validation; clone each user's current
            // retrieval-planner route so migration preserves their provider,
            // model, fallback, and timeout choices rather than replacing them
            // with today's defaults.
            2 => changes.extend(add_understanding_orchestrator(&mut document)),
            // Understanding sits on the critical path of every question, and
            // the gpt-4.1 family it was routed to costs roughly two and a half
            // seconds per turn. Move existing configurations onto the faster
            // reasoning model rather than leaving the improvement to people who
            // install fresh.
            3 => changes.extend(speed_up_conversation_intelligence(&mut document)),
            // Everything between a question being asked and an answer being
            // read moves to one fast model. Schema 3 moved understanding only,
            // which left the answer itself — the part the candidate waits on —
            // on gpt-4.1 and o4-mini.
            4 => changes.extend(speed_up_the_answer_path(&mut document)),
            // A four-second first-token budget cannot fit a vault search and
            // an evidence judgement, so every question the notes covered was
            // answered without them. Existing configurations get the room too.
            5 => changes.extend(give_retrieval_time_to_finish(&mut document)),
            // Compliance Mode arrives switched on for everybody, including
            // people who have been running live interviews for months. Having
            // used the product is not consent to anything, so there is no
            // version of this step that reads a previous setting and infers
            // permission from it — it writes the safe state and says so.
            6 => changes.extend(enable_compliance_mode(&mut document)),
            // Local models arrive with a first-token cost the hosted budget was
            // never written for. Serde would fill the new fields from defaults
            // on its own; this exists so the change appears in the migration
            // report, where somebody looking for why a deadline moved will
            // find it.
            7 => changes.extend(give_local_models_room(&mut document)),
            // The Android mirror arrives switched off, with no paired devices.
            // Serde would fill the section from defaults on its own; this step
            // exists so that "a phone can now be paired to this machine"
            // appears in the migration report rather than happening silently.
            // An upgrade must never be the reason a second device can see an
            // interview.
            8 => changes.extend(add_the_mirror_bridge(&mut document)),
            // Answers can now be followed by a diagram, which is a dedicated
            // role because it is the only model call nobody waits for. Existing
            // profiles must gain it before typed validation, or every
            // configuration written before this build fails to load.
            9 => changes.extend(add_diagram_role(&mut document)),
            // Understanding on the fast profile had a two-second budget, which
            // is under the round trip of any connection worse than office
            // broadband. On a phone tether every reading failed, and the error
            // said "provider unavailable" — so the transcript was never read
            // and nothing was ever answered.
            10 => changes.extend(widen_the_understanding_budget(&mut document)),
            // The Candidate Voice Profile arrives able to learn and unable to
            // speak: nothing is captured until a training answer is saved, and
            // the voice an interview is answered in stays Neutral until either
            // a profile clears its thresholds or somebody chooses otherwise.
            // Serde would fill the section from defaults on its own; this step
            // exists so "this build can now learn how you speak" appears in the
            // migration report rather than happening silently.
            11 => changes.extend(add_candidate_voice(&mut document)),
            // GPT-Live 1.2: the prompts no longer carry gpt-live-1's
            // `<|SpawnThinking|>` wording, so a session still pinned to an
            // older Live model would misread them. Every Live model field that
            // names a retired model moves to the current one; any other choice
            // is kept.
            12 => changes.extend(move_live_to_current_model(&mut document)),
            // Unreachable while the loop bound is CURRENT_VERSION, but explicit
            // so adding a version without a step fails here rather than looping.
            other => {
                return Err(AppError::Config(format!(
                    "no migration exists from schema {other}; this is a bug in \
                     the migration chain"
                )));
            }
        }
        version += 1;
    }

    if let Some(table) = document.as_table_mut() {
        table.insert(
            "schema_version".to_owned(),
            Value::Integer(i64::from(CURRENT_VERSION)),
        );
    }

    Ok((
        document,
        Migration {
            from,
            to: CURRENT_VERSION,
            changes,
            backup: None,
        },
    ))
}

/// Move `[live]` model fields that name a retired GPT-Live model to the
/// current one. Exact matches only, like [`RENAMED_MODELS`].
fn move_live_to_current_model(document: &mut Value) -> Vec<String> {
    let Some(live) = document.get_mut("live").and_then(Value::as_table_mut) else {
        return Vec::new();
    };
    let mut changes = Vec::new();
    for field in ["model", "interviewer_model", "answerer_model"] {
        let Some(Value::String(model)) = live.get(field) else {
            continue;
        };
        if crate::config::RETIRED_LIVE_MODELS.contains(&model.trim()) {
            changes.push(format!(
                "live.{field}: {model} -> {}",
                crate::config::LIVE_MODEL
            ));
            live.insert(
                field.to_owned(),
                Value::String(crate::config::LIVE_MODEL.to_owned()),
            );
        }
    }
    changes
}

/// Add the mirror bridge section, disabled and with no devices.
///
/// Writes the safe state explicitly rather than leaving it to serde, for the
/// same reason the compliance step does: a setting that governs who can see an
/// interview should appear in the migration report.
fn add_the_mirror_bridge(document: &mut Value) -> Vec<String> {
    let Some(table) = document.as_table_mut() else {
        return Vec::new();
    };
    if table.contains_key("bridge") {
        return Vec::new();
    }
    let mut bridge = toml::map::Map::new();
    bridge.insert("enabled".to_owned(), Value::Boolean(false));
    bridge.insert(
        "port".to_owned(),
        Value::Integer(i64::from(crate::bridge::DEFAULT_PORT)),
    );
    bridge.insert("devices".to_owned(), Value::Array(Vec::new()));
    table.insert("bridge".to_owned(), Value::Table(bridge));

    vec!["added the phone mirror, switched off, with no paired devices".to_owned()]
}

fn add_candidate_voice(document: &mut Value) -> Vec<String> {
    let Some(table) = document.as_table_mut() else {
        return Vec::new();
    };
    if table.contains_key("voice") {
        return Vec::new();
    }
    let defaults = crate::config::VoiceConfig::default();
    let mut voice = toml::map::Map::new();
    voice.insert("enabled".to_owned(), Value::Boolean(defaults.enabled));
    voice.insert(
        "min_samples".to_owned(),
        Value::Integer(i64::try_from(defaults.min_samples).unwrap_or(8)),
    );
    voice.insert(
        "max_prompt_examples".to_owned(),
        Value::Integer(i64::try_from(defaults.max_prompt_examples).unwrap_or(3)),
    );
    // No `answer_voice` key. Its absence is what means "nobody has chosen", and
    // writing one here would decide on somebody's behalf that their interviews
    // are answered in a voice they have never heard.
    table.insert("voice".to_owned(), Value::Table(voice));

    vec![
        "added the candidate voice profile: answers keep the neutral voice until you choose          otherwise, and nothing is learned until a training answer is saved"
            .to_owned(),
    ]
}

fn add_understanding_orchestrator(document: &mut Value) -> Vec<String> {
    let Some(models) = document.get_mut("models").and_then(Value::as_table_mut) else {
        // A missing models section is filled from ModelsConfig::default by
        // serde. There is no user routing to preserve in that case.
        return Vec::new();
    };
    let mut changes = Vec::new();
    for profile_name in ["best", "balanced", "fast"] {
        let Some(profile) = models.get_mut(profile_name).and_then(Value::as_table_mut) else {
            continue;
        };
        if profile.contains_key("understanding_orchestrator") {
            continue;
        }
        let Some(route) = profile.get("retrieval_planner").cloned() else {
            continue;
        };
        profile.insert("understanding_orchestrator".to_owned(), route);
        changes.push(format!(
            "added models.{profile_name}.understanding_orchestrator from the existing retrieval planner route"
        ));
    }
    changes
}

/// Give understanding enough time to answer on a slow link.
///
/// Only the fast profile, and only where the budget is still the old two
/// seconds: a value somebody chose themselves is theirs to keep, and this is
/// meant to lift a default that turned out to be wrong rather than to overrule
/// a decision.
fn widen_the_understanding_budget(document: &mut Value) -> Vec<String> {
    /// What `defaults::fast_profile` now ships.
    const WIDER_MS: i64 = 4_000;
    /// The value being replaced. Anything else was chosen deliberately.
    const TOO_TIGHT_MS: i64 = 2_000;

    let Some(route) = document
        .get_mut("models")
        .and_then(Value::as_table_mut)
        .and_then(|models| models.get_mut("fast"))
        .and_then(Value::as_table_mut)
        .and_then(|fast| fast.get_mut("conversation_intelligence"))
        .and_then(Value::as_table_mut)
    else {
        return Vec::new();
    };
    if route.get("timeout_ms").and_then(Value::as_integer) != Some(TOO_TIGHT_MS) {
        return Vec::new();
    }
    route.insert("timeout_ms".to_owned(), Value::Integer(WIDER_MS));
    vec![format!(
        "widened models.fast.conversation_intelligence.timeout_ms from {TOO_TIGHT_MS} to {WIDER_MS} ms, so understanding survives a slow connection"
    )]
}

/// Give every profile a diagram route.
///
/// Cloned from the person's own conversation-intelligence route, for the same
/// reason step 2 cloned the retrieval planner: whoever moved that off the
/// default — onto a local model, onto OpenRouter — chose it, and a migration
/// that replaced it with today's default would quietly undo the choice.
///
/// The timeout is the one field deliberately *not* preserved. Conversation
/// intelligence runs on the critical path with a two-second budget; a diagram
/// runs after the answer is already on screen, and inheriting that budget would
/// mean almost every diagram was cut off mid-draw and discarded. The route is
/// theirs, the deadline is the one the work actually needs.
fn add_diagram_role(document: &mut Value) -> Vec<String> {
    /// Matches `defaults::balanced_profile`, which is what a configuration with
    /// no models section gets from serde anyway.
    const DIAGRAM_TIMEOUT_MS: i64 = 10_000;

    let Some(models) = document.get_mut("models").and_then(Value::as_table_mut) else {
        // No models section: serde fills the whole thing, diagram route
        // included, and there is no routing here to preserve.
        return Vec::new();
    };
    let mut changes = Vec::new();
    for profile_name in ["best", "balanced", "fast"] {
        let Some(profile) = models.get_mut(profile_name).and_then(Value::as_table_mut) else {
            continue;
        };
        if profile.contains_key("diagram") {
            continue;
        }
        let Some(mut route) = profile.get("conversation_intelligence").cloned() else {
            continue;
        };
        if let Some(table) = route.as_table_mut() {
            table.insert("timeout_ms".to_owned(), Value::Integer(DIAGRAM_TIMEOUT_MS));
        }
        profile.insert("diagram".to_owned(), route);
        changes.push(format!(
            "added models.{profile_name}.diagram from the existing conversation route, with a {DIAGRAM_TIMEOUT_MS} ms budget"
        ));
    }
    changes
}

/// Repoint understanding at the faster reasoning model.
///
/// Only routes still sitting on the OpenAI gpt-4.1 family are moved: a route
/// pointing anywhere else was chosen deliberately and is left alone. The model
/// being replaced becomes the fallback, so a configuration that migrates keeps
/// its old route as the safety net rather than losing it.
fn speed_up_conversation_intelligence(document: &mut Value) -> Vec<String> {
    const SUPERSEDED: &str = "gpt-4.1";
    const FASTER: &str = "gpt-5-mini";

    let Some(models) = document.get_mut("models").and_then(Value::as_table_mut) else {
        return Vec::new();
    };
    let mut changes = Vec::new();
    for profile_name in ["best", "balanced", "fast"] {
        let Some(route) = models
            .get_mut(profile_name)
            .and_then(Value::as_table_mut)
            .and_then(|profile| profile.get_mut("conversation_intelligence"))
            .and_then(Value::as_table_mut)
        else {
            continue;
        };
        if route.get("provider").and_then(Value::as_str) != Some("openai") {
            continue;
        }
        let Some(current) = route.get("model").and_then(Value::as_str) else {
            continue;
        };
        if !current.starts_with(SUPERSEDED) {
            continue;
        }
        let previous = current.to_owned();
        route.insert("model".to_owned(), Value::String(FASTER.to_owned()));
        route.insert(
            "fallback_provider".to_owned(),
            Value::String("openai".to_owned()),
        );
        route.insert("fallback_model".to_owned(), Value::String(previous.clone()));
        changes.push(format!(
            "moved models.{profile_name}.conversation_intelligence from {previous} to \
             {FASTER}, keeping {previous} as the fallback"
        ));
    }
    changes
}

/// Move every role on the answer path to the fast model.
///
/// Schema 3 moved understanding and stopped there, so the answer the candidate
/// actually reads was still written by gpt-4.1, and any escalation by o4-mini.
/// These are the roles that sit between a question being asked and an answer
/// appearing; the ones that do not — vision, coding, transcription — are left
/// where they are, because nobody is waiting on them mid-sentence.
///
/// Only OpenAI routes still on the superseded families are moved. Anything
/// else was chosen deliberately. The replaced model becomes the fallback, so a
/// migrated role never ends up with fewer routes than it had.
fn speed_up_the_answer_path(document: &mut Value) -> Vec<String> {
    const SUPERSEDED: [&str; 3] = ["gpt-4.1", "gpt-5-mini", "o4-mini"];
    const FASTER: &str = "gpt-5.4-mini";
    const ROLES: [&str; 6] = [
        "conversation_intelligence",
        "understanding_orchestrator",
        "retrieval_planner",
        "evidence_judge",
        "interview_answer",
        "deep_reasoning",
    ];

    let Some(models) = document.get_mut("models").and_then(Value::as_table_mut) else {
        return Vec::new();
    };
    let mut changes = Vec::new();
    for profile_name in ["best", "balanced", "fast"] {
        let Some(profile) = models.get_mut(profile_name).and_then(Value::as_table_mut) else {
            continue;
        };
        for role_name in ROLES {
            let Some(route) = profile.get_mut(role_name).and_then(Value::as_table_mut) else {
                continue;
            };
            if route.get("provider").and_then(Value::as_str) != Some("openai") {
                continue;
            }
            let Some(current) = route.get("model").and_then(Value::as_str) else {
                continue;
            };
            if current == FASTER || !SUPERSEDED.iter().any(|old| current.starts_with(old)) {
                continue;
            }
            let previous = current.to_owned();
            route.insert("model".to_owned(), Value::String(FASTER.to_owned()));
            route.insert(
                "fallback_provider".to_owned(),
                Value::String("openai".to_owned()),
            );
            route.insert(
                "fallback_model".to_owned(),
                Value::String("gpt-4.1-mini".to_owned()),
            );
            changes.push(format!(
                "moved models.{profile_name}.{role_name} from {previous} to {FASTER}"
            ));
        }
    }
    changes
}

/// Give retrieval enough of the budget to actually retrieve.
///
/// The first-token target doubles as the deadline the vault search runs under.
/// At four seconds it could not fit a planning call, a search and an evidence
/// judgement, so a question the candidate's notes covered was answered from
/// general knowledge — the one outcome this application exists to avoid.
///
/// Only budgets still at the old default are moved; anything a user tuned is
/// theirs. The hard deadline moves with it so the ordering stays valid.
fn give_retrieval_time_to_finish(document: &mut Value) -> Vec<String> {
    const OLD_TTFT: i64 = 4_000;
    const NEW_TTFT: i64 = 7_000;
    const OLD_HARD: i64 = 12_000;
    const NEW_HARD: i64 = 15_000;

    let Some(latency) = document.get_mut("latency").and_then(Value::as_table_mut) else {
        // No latency section: serde fills it from the new defaults.
        return Vec::new();
    };
    let mut changes = Vec::new();
    if latency.get("ttft_target_ms").and_then(Value::as_integer) == Some(OLD_TTFT) {
        latency.insert("ttft_target_ms".to_owned(), Value::Integer(NEW_TTFT));
        changes.push(format!(
            "raised latency.ttft_target_ms from {OLD_TTFT} to {NEW_TTFT} so a vault search can finish"
        ));
    }
    if latency
        .get("hard_run_deadline_ms")
        .and_then(Value::as_integer)
        == Some(OLD_HARD)
    {
        latency.insert("hard_run_deadline_ms".to_owned(), Value::Integer(NEW_HARD));
        changes.push(format!(
            "raised latency.hard_run_deadline_ms from {OLD_HARD} to {NEW_HARD}, keeping it above the first-token target"
        ));
    }
    changes
}

/// Turn Compliance Mode on for every account this installation knows about.
///
/// Deliberately one-directional. There is no branch here that looks at what the
/// user had switched on before and preserves it: the whole point of the
/// migration is that previous usage is not evidence that anybody authorised
/// anything, and a step that carried a prior state forward would be inferring
/// exactly the consent this layer exists to stop inferring.
///
/// Serde would default a missing `compliance` table to enforcement on by
/// itself. This step exists anyway, for two reasons: a file written by a build
/// that had the field but a different default must be corrected rather than
/// trusted, and the migration report is where somebody finds out their
/// installation changed.
fn enable_compliance_mode(document: &mut Value) -> Vec<String> {
    let Some(users) = document.get_mut("users").and_then(Value::as_table_mut) else {
        // Nobody has signed in on this installation yet, so there is no profile
        // to correct. The default applies to whoever signs in first.
        return vec!["compliance mode is on for this installation".to_owned()];
    };

    let mut corrected = 0;
    for (_subject, profile) in users.iter_mut() {
        let Some(profile) = profile.as_table_mut() else {
            continue;
        };
        let compliance = profile
            .entry("compliance".to_owned())
            .or_insert_with(|| Value::Table(toml::map::Map::new()));
        let Some(compliance) = compliance.as_table_mut() else {
            continue;
        };
        if compliance.get("mode_enabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        compliance.insert("mode_enabled".to_owned(), Value::Boolean(true));
        // An override that was never accepted through the contract flow cannot
        // be left pointing at an acceptance, or a later read would treat a
        // dangling id as authority.
        compliance.remove("active_acceptance_id");
        corrected += 1;
    }

    if corrected == 0 {
        vec!["compliance mode is on for this installation".to_owned()]
    } else {
        vec![format!(
            "switched compliance mode on for {corrected} account(s); previous product usage is              not treated as permission"
        )]
    }
}

/// Give a locally answered run its own deadline.
///
/// Measured on an Intel Iris Xe running a 1B model: 24.6s to first token on a
/// cold start, then about ten tokens a second. The hosted budget of 7s and 15s
/// expires during the warm-up, so the first answer of every interview failed
/// with "Answer generation exceeded the 15 second deadline" — a message about a
/// deadline rather than about the machine it was written for.
///
/// Only the local pair is added. The hosted numbers are untouched: an answer
/// from a data centre that takes 24 seconds is broken, and widening its budget
/// would hide that.
fn give_local_models_room(document: &mut Value) -> Vec<String> {
    let Some(latency) = document.get_mut("latency").and_then(Value::as_table_mut) else {
        // No latency section: serde fills the whole thing from defaults, which
        // already carry the local pair.
        return vec!["local answers get their own, longer deadline".to_owned()];
    };

    let mut changes = Vec::new();
    for (key, value) in [
        ("local_ttft_target_ms", 60_000_i64),
        ("local_hard_run_deadline_ms", 150_000_i64),
    ] {
        if !latency.contains_key(key) {
            latency.insert(key.to_owned(), Value::Integer(value));
            changes.push(format!(
                "added latency.{key} = {value} for locally answered runs"
            ));
        }
    }
    if changes.is_empty() {
        changes.push("local answer deadlines were already configured".to_owned());
    }
    changes
}

/// Replace model names their provider has retired.
fn rename_retired_models(document: &mut Value) -> Vec<String> {
    let mut changes = Vec::new();

    let Some(models) = document.get_mut("models") else {
        return changes;
    };

    // The whole `models` table, not a list of named sections.
    //
    // The first version of this walked `models.profiles` and
    // `models.overrides`. There is no `models.profiles`: the profiles are
    // `models.best`, `models.balanced` and `models.fast`, siblings of
    // `models.overrides`. Naming sections meant the rename silently reached
    // nothing, and the accompanying test invented the same wrong shape, so it
    // passed while doing exactly nothing.
    //
    // Walking everything under `models` cannot miss a profile that gets added
    // later either. It is safe because `rename_within` only touches `model` and
    // `fallback_model` values, and only on an exact match.
    rename_within(models, &mut changes);
    changes
}

/// Walk a TOML subtree replacing `model` and `fallback_model` values.
fn rename_within(value: &mut Value, changes: &mut Vec<String>) {
    match value {
        Value::Table(table) => {
            for (key, entry) in table.iter_mut() {
                if matches!(key.as_str(), "model" | "fallback_model") {
                    if let Some(text) = entry.as_str() {
                        if let Some((_, replacement)) =
                            RENAMED_MODELS.iter().find(|(retired, _)| *retired == text)
                        {
                            changes.push(format!(
                                "replaced retired model `{text}` with `{replacement}`"
                            ));
                            *entry = Value::String((*replacement).to_owned());
                        }
                    }
                } else {
                    rename_within(entry, changes);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                rename_within(item, changes);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(raw: &str) -> Value {
        raw.parse::<Value>().expect("valid toml")
    }

    #[test]
    fn a_file_from_before_versioning_is_migrated_and_stamped() {
        let (migrated, report) =
            migrate(document("[vault]\npath = 'C:/notes'\n")).expect("migrated");

        assert_eq!(report.from, 0);
        assert_eq!(report.to, CURRENT_VERSION);
        assert_eq!(version_of(&migrated), CURRENT_VERSION);
        assert!(!report.is_noop());
    }

    #[test]
    fn nothing_is_lost_that_the_migration_did_not_touch() {
        // The whole point: somebody's vault path and their overrides survive.
        let (migrated, _) = migrate(document(
            "schema_version = 0\n\
             [vault]\npath = 'C:/notes'\nmax_file_bytes = 999\n\
             [audio]\ntarget_sample_rate = 16000\n",
        ))
        .expect("migrated");

        assert_eq!(
            migrated["vault"]["path"].as_str(),
            Some("C:/notes"),
            "the vault path was lost"
        );
        assert_eq!(migrated["vault"]["max_file_bytes"].as_integer(), Some(999));
        assert_eq!(
            migrated["audio"]["target_sample_rate"].as_integer(),
            Some(16_000)
        );
    }

    #[test]
    fn a_file_already_current_is_left_exactly_as_it_was() {
        // Built from the constant, not a literal: pinning the version here is
        // how a new migration step silently stops being exercised.
        let original = document(&format!(
            "schema_version = {CURRENT_VERSION}\n[vault]\npath = 'C:/notes'\n"
        ));
        let (migrated, report) = migrate(original.clone()).expect("migrated");

        assert!(report.is_noop(), "a current file was migrated anyway");
        assert_eq!(migrated, original);
    }

    #[test]
    fn a_file_from_a_newer_build_is_refused_rather_than_guessed_at() {
        // Guessing would quietly discard fields we do not know about.
        let error = migrate(document("schema_version = 99\n")).expect_err("refused");
        let message = error.to_string();

        assert!(message.contains("newer version"));
        assert!(message.contains("99"), "the version is named: {message}");
        assert!(
            message.contains("config.toml"),
            "and there is a way out: {message}"
        );
    }

    #[test]
    fn a_retired_model_name_is_replaced_in_every_profile() {
        // Against the layout the application actually writes. The first version
        // of this test hand-wrote `models.profiles.fast.*` — a shape that has
        // never existed — so it passed while the migration reached nothing, and
        // a retired transcription model stayed configured, connecting happily
        // to the realtime socket and transcribing badly.
        let mut document = real_config_document();
        for profile in ["best", "balanced", "fast"] {
            set_model(&mut document, profile, "model", "gpt-4o-transcribe");
            set_model(
                &mut document,
                profile,
                "fallback_model",
                "gpt-4o-mini-transcribe",
            );
        }
        document["schema_version"] = Value::Integer(0);

        let (migrated, report) = migrate(document).expect("migrated");

        for profile in ["best", "balanced", "fast"] {
            assert_eq!(
                migrated["models"][profile]["realtime_stt"]["model"].as_str(),
                Some("gpt-live-transcribe"),
                "`models.{profile}` kept a retired model"
            );
            assert_eq!(
                migrated["models"][profile]["realtime_stt"]["fallback_model"].as_str(),
                Some("gpt-live-transcribe")
            );
        }
        assert!(report
            .changes
            .iter()
            .any(|change| change.contains("gpt-4o-transcribe")));
    }

    #[test]
    fn the_profiles_are_where_this_migration_thinks_they_are() {
        // The assumption the first version got wrong. If the layout ever moves,
        // this fails here rather than silently migrating nothing.
        let document = real_config_document();
        let models = document.get("models").expect("a models table");

        for profile in ["best", "balanced", "fast"] {
            assert!(
                models.get(profile).is_some(),
                "`models.{profile}` is not where the migration walks"
            );
        }
        assert!(
            models.get("profiles").is_none(),
            "there is no `models.profiles`; walking it is what caused this bug"
        );
    }

    #[test]
    fn a_configuration_already_stamped_one_still_gets_the_rename() {
        // Why this needed a second version. Configurations written by the build
        // that shipped the broken step are stamped 1, and would otherwise be
        // considered done — keeping their retired model forever.
        let mut document = real_config_document();
        document["schema_version"] = Value::Integer(1);
        document["models"]["best"]["realtime_stt"]["model"] =
            Value::String("gpt-4o-transcribe".to_owned());

        let (migrated, report) = migrate(document).expect("migrated");

        assert_eq!(
            migrated["models"]["best"]["realtime_stt"]["model"].as_str(),
            Some("gpt-live-transcribe")
        );
        assert!(!report.is_noop());
    }

    #[test]
    fn schema_two_profiles_gain_the_dedicated_orchestrator_without_losing_routing() {
        let mut document = real_config_document();
        document["schema_version"] = Value::Integer(2);
        document
            .as_table_mut()
            .expect("root table")
            .remove("orchestration");
        for profile in ["best", "balanced", "fast"] {
            document["models"][profile]
                .as_table_mut()
                .expect("profile table")
                .remove("understanding_orchestrator");
        }
        document["models"]["balanced"]["retrieval_planner"]["model"] =
            Value::String("user-selected-planner".to_owned());

        let (migrated, report) = migrate(document).expect("migrated");

        assert_eq!(
            migrated["models"]["balanced"]["understanding_orchestrator"]["model"].as_str(),
            Some("user-selected-planner")
        );
        assert_eq!(report.from, 2);
        assert_eq!(report.to, CURRENT_VERSION);
        assert_eq!(
            report
                .changes
                .iter()
                .filter(|change| change.contains("understanding_orchestrator"))
                .count(),
            3
        );

        let typed: crate::config::AppConfig = migrated
            .try_into()
            .expect("migrated configuration is typed");
        assert!(!typed.orchestration.enabled);
        assert!(!typed.orchestration.hosted_multi_agent_beta);
    }

    #[test]
    fn schema_nine_profiles_gain_a_diagram_route_without_losing_routing() {
        let mut document = real_config_document();
        document["schema_version"] = Value::Integer(9);
        for profile in ["best", "balanced", "fast"] {
            document["models"][profile]
                .as_table_mut()
                .expect("profile table")
                .remove("diagram");
        }
        document["models"]["balanced"]["conversation_intelligence"]["model"] =
            Value::String("user-selected-conversation".to_owned());
        document["models"]["balanced"]["conversation_intelligence"]["timeout_ms"] =
            Value::Integer(2_000);

        let (migrated, report) = migrate(document).expect("migrated");

        // Their route, kept.
        assert_eq!(
            migrated["models"]["balanced"]["diagram"]["model"].as_str(),
            Some("user-selected-conversation")
        );
        // Their deadline, not kept. Two seconds is the budget for a call on the
        // critical path; a diagram drawn under it would be cut off every time.
        assert_eq!(
            migrated["models"]["balanced"]["diagram"]["timeout_ms"].as_integer(),
            Some(10_000)
        );
        assert_eq!(
            migrated["models"]["balanced"]["conversation_intelligence"]["timeout_ms"].as_integer(),
            Some(2_000),
            "the route it was cloned from must not be edited"
        );
        assert_eq!(report.from, 9);
        assert_eq!(report.to, CURRENT_VERSION);
        assert_eq!(
            report
                .changes
                .iter()
                .filter(|change| change.contains("diagram"))
                .count(),
            3
        );

        // The assertion that actually matters: typed validation requires every
        // role to resolve, so a configuration written before this build has to
        // come out of the migration answering for the new one.
        let typed: crate::config::AppConfig = migrated
            .try_into()
            .expect("migrated configuration is typed");
        assert!(typed
            .models
            .resolve(crate::config::ModelRole::Diagram)
            .is_ok());
    }

    #[test]
    fn a_configuration_that_already_has_a_diagram_route_keeps_it() {
        // Re-running a migration must not overwrite a choice somebody made
        // after upgrading.
        let mut document = real_config_document();
        document["schema_version"] = Value::Integer(9);
        document["models"]["fast"]["diagram"]["model"] = Value::String("chosen".to_owned());

        let (migrated, _) = migrate(document).expect("migrated");

        assert_eq!(
            migrated["models"]["fast"]["diagram"]["model"].as_str(),
            Some("chosen")
        );
    }

    #[test]
    fn an_existing_fast_profile_gains_room_for_a_slow_connection() {
        let mut document = real_config_document();
        document["schema_version"] = Value::Integer(10);
        document["models"]["fast"]["conversation_intelligence"]["timeout_ms"] =
            Value::Integer(2_000);

        let (migrated, report) = migrate(document).expect("migrated");

        assert_eq!(
            migrated["models"]["fast"]["conversation_intelligence"]["timeout_ms"].as_integer(),
            Some(4_000)
        );
        assert!(report
            .changes
            .iter()
            .any(|change| change.contains("timeout_ms")));
    }

    #[test]
    fn a_deadline_somebody_chose_themselves_is_not_overruled() {
        // The step lifts a default that turned out to be wrong. A value nobody
        // else picked is a decision, and migrations do not make those.
        let mut document = real_config_document();
        document["schema_version"] = Value::Integer(10);
        document["models"]["fast"]["conversation_intelligence"]["timeout_ms"] =
            Value::Integer(9_500);

        let (migrated, _) = migrate(document).expect("migrated");

        assert_eq!(
            migrated["models"]["fast"]["conversation_intelligence"]["timeout_ms"].as_integer(),
            Some(9_500)
        );
    }

    #[test]
    fn the_default_configuration_names_no_retired_model() {
        // The defaults this build ships must not need migrating. If one does,
        // the constant in config.rs is what to fix, not the migration.
        let (_, report) = migrate(real_config_document()).expect("migrated");

        assert!(
            !report
                .changes
                .iter()
                .any(|change| change.contains("replaced retired model")),
            "the shipped defaults name a retired model: {:?}",
            report.changes
        );
    }

    /// Point a profile's transcription role at a named model.
    ///
    /// Reaches into the document by hand rather than by indexing so a missing
    /// key says which one, instead of panicking with "index not found".
    fn set_model(document: &mut Value, profile: &str, field: &str, model: &str) {
        let role = document
            .get_mut("models")
            .and_then(|models| models.get_mut(profile))
            .and_then(|profile| profile.get_mut("realtime_stt"))
            .unwrap_or_else(|| panic!("`models.{profile}.realtime_stt` is missing"))
            .as_table_mut()
            .expect("the role is a table");

        role.insert(field.to_owned(), Value::String(model.to_owned()));
    }

    /// A configuration in the shape this application actually writes.
    ///
    /// Serialised from `AppConfig` rather than hand-written, so it cannot drift
    /// from the real layout the way the original fixture did.
    fn real_config_document() -> Value {
        let raw = toml::to_string_pretty(&crate::config::AppConfig::default())
            .expect("the default configuration serialises");
        raw.parse().expect("valid toml")
    }

    #[test]
    fn an_existing_configuration_moves_understanding_off_the_slow_model() {
        // The gap this closes: changing the default only helps fresh installs,
        // so an existing config kept answering questions through gpt-4.1-mini
        // long after the faster route shipped.
        let mut document = real_config_document();
        document["schema_version"] = Value::Integer(3);
        let route = &mut document["models"]["balanced"]["conversation_intelligence"];
        route["provider"] = Value::String("openai".to_owned());
        route["model"] = Value::String("gpt-4.1-mini".to_owned());

        let (migrated, report) = migrate(document).expect("migrated");
        let route = &migrated["models"]["balanced"]["conversation_intelligence"];

        // Schema 3 moved it off gpt-4.1-mini and schema 5 moved the whole
        // answer path on again, so a configuration migrated all the way lands
        // on the current fast model rather than the intermediate one.
        assert_eq!(route["model"].as_str(), Some("gpt-5.4-mini"));
        // The replaced model survives as the fallback, so a migration never
        // leaves the role with fewer routes than it had. These are the flat
        // keys ModelRoleConfig actually serialises; a nested `fallback` table
        // would round-trip into nothing.
        assert_eq!(route["fallback_model"].as_str(), Some("gpt-4.1-mini"));
        assert_eq!(route["fallback_provider"].as_str(), Some("openai"));
        // The real guard: what migration writes has to load back as typed
        // configuration, which is what the application does with it next.
        let typed: crate::config::AppConfig = migrated
            .clone()
            .try_into()
            .expect("the migrated document is still a valid configuration");
        let role = typed
            .models
            .balanced
            .get(&crate::config::ModelRole::ConversationIntelligence)
            .expect("the role is routed");
        assert_eq!(role.model, "gpt-5.4-mini");
        assert_eq!(role.fallback_model.as_deref(), Some("gpt-4.1-mini"));
        assert!(
            report
                .changes
                .iter()
                .any(|change| change.contains("conversation_intelligence")),
            "the move is reported: {:?}",
            report.changes
        );
    }

    #[test]
    fn a_deliberately_chosen_understanding_model_survives_the_move() {
        let mut document = real_config_document();
        document["schema_version"] = Value::Integer(3);
        let route = &mut document["models"]["balanced"]["conversation_intelligence"];
        route["provider"] = Value::String("anthropic".to_owned());
        route["model"] = Value::String("claude-sonnet-4-5".to_owned());

        let (migrated, _) = migrate(document).expect("migrated");

        assert_eq!(
            migrated["models"]["balanced"]["conversation_intelligence"]["model"].as_str(),
            Some("claude-sonnet-4-5"),
            "a route the user picked is not overwritten by a speed migration"
        );
    }

    #[test]
    fn a_retired_model_is_replaced_in_the_overrides_too() {
        // A rename that reaches only the profiles leaves the override dead.
        let (migrated, _) = migrate(document(
            "[models.overrides.realtime_stt]\n\
             provider = 'openai'\n\
             model = 'gpt-4o-transcribe'\n\
             fallback_model = 'gpt-4o-realtime-preview'\n",
        ))
        .expect("migrated");

        let role = &migrated["models"]["overrides"]["realtime_stt"];
        assert_eq!(role["model"].as_str(), Some("gpt-live-transcribe"));
        assert_eq!(role["fallback_model"].as_str(), Some("gpt-live-transcribe"));
    }

    #[test]
    fn a_model_that_merely_contains_a_retired_name_is_left_alone() {
        // A substring rule would rewrite names nobody asked about.
        let (migrated, report) = migrate(document(
            "[models.overrides.coding]\nmodel = 'gpt-4o-transcribe-experimental'\n",
        ))
        .expect("migrated");

        assert_eq!(
            migrated["models"]["overrides"]["coding"]["model"].as_str(),
            Some("gpt-4o-transcribe-experimental")
        );
        assert!(!report
            .changes
            .iter()
            .any(|change| change.contains("replaced retired model")));
    }

    #[test]
    fn a_configuration_with_no_models_section_migrates_without_complaint() {
        let (_, report) = migrate(document("[vault]\npath = 'C:/notes'\n")).expect("migrated");
        assert!(!report
            .changes
            .iter()
            .any(|change| change.contains("replaced retired model")));
    }

    #[test]
    fn every_change_is_named_rather_than_counted() {
        // "Migrated 3 things" tells nobody what happened to their settings.
        let (_, report) = migrate(document(
            "[models.overrides.realtime_stt]\nmodel = 'gpt-4o-transcribe'\n",
        ))
        .expect("migrated");

        assert!(report.changes.iter().all(|change| change.len() > 10));
        assert!(report
            .changes
            .iter()
            .any(|change| change.contains("gpt-live-transcribe")));
    }

    #[test]
    fn an_existing_installation_gains_a_voice_that_is_not_used_yet() {
        // An upgrade must never be the reason somebody's interviews start being
        // answered in a voice they have never heard. The section arrives, the
        // learning is on, and the *selection* is deliberately absent — which is
        // what "nobody has chosen" looks like on disk, and what makes the next
        // interview read exactly as the last one did.
        let (migrated, report) = migrate(document(
            "schema_version = 11
             [vault]
             path = 'C:/notes'
",
        ))
        .expect("migrated");

        let voice = migrated["voice"].as_table().expect("a voice table");
        assert_eq!(voice["enabled"].as_bool(), Some(true));
        assert!(
            !voice.contains_key("answer_voice"),
            "an upgrade must not choose somebody's answer voice for them"
        );
        assert!(report
            .changes
            .iter()
            .any(|change| change.contains("candidate voice profile")));
        // And the rest of the file is untouched.
        assert_eq!(migrated["vault"]["path"].as_str(), Some("C:/notes"));
    }

    #[test]
    fn a_retired_live_model_moves_to_the_current_one_and_other_choices_stay() {
        let (migrated, report) = migrate(document(
            "schema_version = 12
             [live]
             model = 'gpt-live-1'
             interviewer_model = 'gpt-live-1.1'
             answerer_model = 'my-pinned-live'
",
        ))
        .expect("migrated");

        let live = &migrated["live"];
        assert_eq!(live["model"].as_str(), Some(crate::config::LIVE_MODEL));
        assert_eq!(live["interviewer_model"].as_str(), Some(crate::config::LIVE_MODEL));
        assert_eq!(live["answerer_model"].as_str(), Some("my-pinned-live"));
        assert_eq!(report.changes.len(), 2, "{:?}", report.changes);
    }

    #[test]
    fn a_configuration_without_a_live_section_needs_no_live_move() {
        let (migrated, _) = migrate(document("schema_version = 12\n")).expect("migrated");
        assert!(migrated.get("live").is_none());
    }

    #[test]
    fn a_configuration_that_already_names_a_voice_keeps_its_choice() {
        // Somebody who has already chosen must not have that choice replaced by
        // a migration running for an unrelated reason.
        let (migrated, _) = migrate(document(
            "schema_version = 11
             [voice]
             enabled = true
             answer_voice = 'my_voice'
",
        ))
        .expect("migrated");

        assert_eq!(migrated["voice"]["answer_voice"].as_str(), Some("my_voice"));
    }

    #[test]
    fn an_existing_installation_arrives_with_compliance_mode_on() {
        // Having used the product for months is not consent to anything, so
        // there is no path through this migration that reads a previous
        // setting and infers permission from it.
        let (migrated, report) = migrate(document(
            "schema_version = 6
             [users.'keycloak-sub-1']
             vault_path = 'C:/notes'
             [users.'keycloak-sub-1'.compliance]
             mode_enabled = false
             active_acceptance_id = 'acc-from-nowhere'
",
        ))
        .expect("migrated");

        let compliance = migrated["users"]["keycloak-sub-1"]["compliance"]
            .as_table()
            .expect("a compliance table");
        assert_eq!(compliance["mode_enabled"].as_bool(), Some(true));
        assert!(
            !compliance.contains_key("active_acceptance_id"),
            "an override that never went through the contract flow must not be left pointing at              an acceptance"
        );
        assert!(report
            .changes
            .iter()
            .any(|change| change.contains("compliance mode on")));
    }

    #[test]
    fn the_migration_keeps_the_rest_of_a_profile() {
        let (migrated, _) = migrate(document(
            "schema_version = 6
             [users.'keycloak-sub-1']
             vault_path = 'C:/notes'
",
        ))
        .expect("migrated");

        assert_eq!(
            migrated["users"]["keycloak-sub-1"]["vault_path"].as_str(),
            Some("C:/notes")
        );
        assert_eq!(
            migrated["users"]["keycloak-sub-1"]["compliance"]["mode_enabled"].as_bool(),
            Some(true)
        );
    }

    #[test]
    fn an_installation_nobody_has_signed_into_still_reports_the_default() {
        // No profile to correct, but somebody reading the migration report
        // should still learn that this build enforces compliance.
        let (_, report) = migrate(document(
            "schema_version = 6
",
        ))
        .expect("migrated");
        assert!(report
            .changes
            .iter()
            .any(|change| change.contains("compliance mode is on")));
    }

    #[test]
    fn a_profile_already_holding_the_safe_state_is_left_alone() {
        let (migrated, _) = migrate(document(
            "schema_version = 6
             [users.'keycloak-sub-1'.compliance]
             mode_enabled = true
             active_acceptance_id = 'acc-1'
",
        ))
        .expect("migrated");

        // Enforcement was already on, so this is a real acceptance record on an
        // account that re-enabled. Clearing the pointer would lose the history.
        assert_eq!(
            migrated["users"]["keycloak-sub-1"]["compliance"]["active_acceptance_id"].as_str(),
            Some("acc-1")
        );
    }

    #[test]
    fn an_existing_install_gains_the_local_deadlines() {
        // Somebody who had tuned the hosted budget keeps their numbers: the
        // local pair is additive, not a reset.
        let (migrated, report) = migrate(document(
            "schema_version = 7
             [latency]
             preparation_bound_ms = 1500
             ttft_target_ms = 9000
             hard_run_deadline_ms = 20000
",
        ))
        .expect("migrated");

        let latency = migrated["latency"].as_table().expect("a latency table");
        assert_eq!(latency["ttft_target_ms"].as_integer(), Some(9_000));
        assert_eq!(latency["hard_run_deadline_ms"].as_integer(), Some(20_000));
        assert_eq!(latency["local_ttft_target_ms"].as_integer(), Some(60_000));
        assert_eq!(
            latency["local_hard_run_deadline_ms"].as_integer(),
            Some(150_000)
        );
        assert!(report
            .changes
            .iter()
            .any(|change| change.contains("locally answered")));
    }

    #[test]
    fn the_local_deadlines_are_not_overwritten_when_already_set() {
        let (migrated, _) = migrate(document(
            "schema_version = 7
             [latency]
             local_ttft_target_ms = 30000
             local_hard_run_deadline_ms = 90000
",
        ))
        .expect("migrated");

        let latency = migrated["latency"].as_table().expect("a latency table");
        assert_eq!(latency["local_ttft_target_ms"].as_integer(), Some(30_000));
        assert_eq!(
            latency["local_hard_run_deadline_ms"].as_integer(),
            Some(90_000)
        );
    }

    #[test]
    fn the_hosted_deadlines_are_left_exactly_alone() {
        // An answer from a data centre that takes 24 seconds is broken.
        // Widening its budget would hide that, so this step must not touch it.
        let (migrated, _) = migrate(document(
            "schema_version = 7
",
        ))
        .expect("migrated");
        let latency = migrated.get("latency").and_then(Value::as_table);
        // Absent stays absent: serde fills it from defaults, which are the
        // hosted numbers unchanged.
        if let Some(latency) = latency {
            assert!(!latency.contains_key("ttft_target_ms"));
            assert!(!latency.contains_key("hard_run_deadline_ms"));
        }
    }
}

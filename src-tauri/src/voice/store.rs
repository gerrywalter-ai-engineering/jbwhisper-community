//! Where the profile lives, and what is allowed into it.
//!
//! Two responsibilities, and the second is the one with teeth.
//!
//! Persistence is ordinary: one JSON document under the application data
//! directory, written to a sibling and renamed so an interrupted write leaves
//! the previous profile intact, versioned so a future schema can migrate rather
//! than guess, and replaced with an empty profile — the bad file moved aside
//! rather than deleted — when it cannot be read at all. A voice profile is not
//! worth failing to start over.
//!
//! Admission is the part that carries the specification's safety rule. Section
//! 11 forbids the loop where a generated answer becomes training, becomes
//! style, and makes the next generated answer more model-like still. The only
//! way into this store is [`VoiceStore::add_sample`], and it refuses anything
//! whose source needs an explicit human yes and has not had one. Nothing in the
//! answer path calls it at all.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use serde::Serialize;

use crate::benchmark::{Benchmarks, Stage};
use crate::config::{ReadinessConfig, VoiceConfig};
use crate::error::{AppError, Result};
use crate::training::readiness::{level_for, ReadinessLevel};

use super::extractor;
use super::profile::{
    now_ms, AnswerVoice, CandidateVoiceProfile, SpeechPace, VoiceCategory, VoiceExample,
    VoiceSampleSource, PROFILE_VERSION,
};

/// The file the profile is kept in, under the voice directory.
const PROFILE_FILE: &str = "profile.json";

/// What the training panel shows about the voice profile.
///
/// A projection rather than the profile itself: the panel needs counts,
/// confidence and a tone label, and does not need every stored sample on every
/// status poll.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceProfileSummary {
    pub enabled: bool,
    /// Whether the feature is switched on in configuration at all.
    pub available: bool,
    pub language: String,
    pub tone: String,
    pub tone_description: String,
    pub confidence: f32,
    /// The same number on the ladder of specification §12.
    ///
    /// Carried rather than left to the renderer to derive. The thresholds live
    /// in `[training.readiness]`, which a renderer cannot see, so a copy of the
    /// mapping in TypeScript would be a copy that quietly disagrees with the
    /// category readiness beside it the first time somebody retunes them.
    pub confidence_level: ReadinessLevel,
    pub directness: f32,
    pub formality: f32,
    pub technical_density: f32,
    pub sample_count: usize,
    pub approved_sample_count: usize,
    /// Samples added since the profile was last derived.
    pub pending_samples: usize,
    pub preferred_sentences: usize,
    pub preferred_sentence_words: usize,
    /// Usable samples per category, in the panel's display order.
    pub categories: Vec<VoiceCategoryCount>,
    pub explanation_patterns: Vec<String>,
    pub preferred_phrases: Vec<String>,
    /// Whether this profile has met the threshold to be somebody's default.
    pub ready: bool,
    /// The voice answers are currently generated in.
    pub answer_voice: AnswerVoice,
    /// Whether the candidate has overruled the measured answer length.
    pub answer_length: super::profile::AnswerLength,
    /// How the candidate is paced, once anything with timings has been
    /// captured. `None` until then, and never inferred from the text.
    pub pace: Option<SpeechPace>,
    pub last_updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceCategoryCount {
    pub category: VoiceCategory,
    pub label: String,
    pub count: usize,
}

/// The stored profile, and the only door into it.
#[derive(Debug)]
pub struct VoiceStore {
    directory: PathBuf,
    profile: RwLock<CandidateVoiceProfile>,
    /// Where the profile-rebuild timing goes, when the application wired a
    /// recorder in.
    ///
    /// `None` in a test, which is what makes this optional rather than
    /// required: a store opened to check an admission rule has no business
    /// needing a benchmark recorder to exist. Specification §18 asks for
    /// "profile rebuild duration", and the rebuild is triggered from inside
    /// [`Self::add_sample`] as often as it is asked for by hand — so timing it
    /// at the call sites would miss the common case entirely.
    benchmarks: Option<Arc<Benchmarks>>,
}

impl VoiceStore {
    /// Open the store, reading whatever is on disk.
    ///
    /// Never fails. A missing profile is an empty one, and an unreadable
    /// profile is an empty one with the damaged file renamed beside it — which
    /// is the right trade for a file that only ever affects how an answer is
    /// worded. Compare [`crate::compliance::ComplianceStore`], which refuses to
    /// guess, because there the file records what somebody agreed to.
    pub fn open(directory: impl Into<PathBuf>) -> Self {
        let directory = directory.into();
        let profile = load(&directory).unwrap_or_else(|error| {
            tracing::warn!(
                target: "voice",
                %error,
                "the candidate voice profile could not be read; starting from an empty one"
            );
            CandidateVoiceProfile::default()
        });

        Self {
            directory,
            profile: RwLock::new(profile),
            benchmarks: None,
        }
    }

    /// Report rebuild timings to this recorder.
    #[must_use]
    pub fn measured_by(mut self, benchmarks: Arc<Benchmarks>) -> Self {
        self.benchmarks = Some(benchmarks);
        self
    }

    /// The file the profile is written to.
    pub fn path(&self) -> PathBuf {
        self.directory.join(PROFILE_FILE)
    }

    /// A copy of the current profile.
    pub fn profile(&self) -> CandidateVoiceProfile {
        self.read().clone()
    }

    /// What the panel shows.
    pub fn summary(
        &self,
        config: &VoiceConfig,
        readiness: &ReadinessConfig,
    ) -> VoiceProfileSummary {
        let profile = self.read();
        // Resolved from the guard already held. Calling `answer_voice` here
        // would take a second read lock while this one is open, which is a
        // deadlock the moment a writer is queued between them.
        let answer_voice = selected_voice(&profile, config);
        VoiceProfileSummary {
            enabled: profile.enabled,
            available: config.enabled,
            language: profile.language.clone(),
            tone: profile.tone.as_str().to_owned(),
            tone_description: profile.tone.describe().to_owned(),
            confidence: profile.confidence,
            confidence_level: level_for(profile.confidence, readiness),
            directness: profile.directness,
            formality: profile.formality,
            technical_density: profile.technical_density,
            sample_count: profile.examples.len(),
            approved_sample_count: profile.usable_examples(config.min_example_words).count(),
            pending_samples: profile.pending_samples(),
            preferred_sentences: profile.preferred_answer_sentences.preferred,
            preferred_sentence_words: profile.preferred_sentence_words.preferred,
            categories: profile
                .category_counts(config.min_example_words)
                .into_iter()
                .map(|(category, count)| VoiceCategoryCount {
                    category,
                    label: category.label().to_owned(),
                    count,
                })
                .collect(),
            explanation_patterns: profile.explanation_patterns.clone(),
            preferred_phrases: profile.preferred_phrases.clone(),
            ready: profile.is_ready(config.min_samples, config.min_profile_confidence),
            answer_voice,
            answer_length: config.answer_length,
            pace: profile.pace,
            last_updated_at_ms: profile.last_updated_at_ms,
        }
    }

    /// Every stored sample, newest first.
    ///
    /// The review list. Rejected samples are included: somebody reviewing their
    /// voice needs to see what they turned down, and a rejection that vanishes
    /// looks like a bug.
    pub fn examples(&self) -> Vec<VoiceExample> {
        let mut examples = self.read().examples.clone();
        examples.sort_by_key(|example| std::cmp::Reverse(example.created_at_ms));
        examples
    }

    /// Add one sample, if it is allowed in.
    ///
    /// Returns `Ok(false)` when the sample is a duplicate of one already stored
    /// — the same exchange arriving twice is ordinary, not an error — and an
    /// error when it is refused. The refusals are the specification's rules,
    /// enforced here rather than at each of the four call sites, because a
    /// fifth call site added later must not be able to bypass them.
    pub fn add_sample(&self, sample: VoiceExample, config: &VoiceConfig) -> Result<bool> {
        admit(&sample, config)?;

        {
            let mut profile = self.write();
            if profile.examples.iter().any(|kept| kept.id == sample.id) {
                return Ok(false);
            }
            profile.examples.push(sample);
            profile.sample_count = profile.examples.len();
            profile.approved_sample_count =
                profile.usable_examples(config.min_example_words).count();
            profile.last_updated_at_ms = now_ms();
        }

        // Rebuilding is what makes a new sample change anything. Doing it on a
        // threshold rather than on every sample keeps a training session with
        // twenty exchanges from deriving the profile twenty times.
        let pending = self.read().pending_samples();
        if pending >= config.profile_rebuild_after_new_samples.max(1) {
            self.rebuild(config)?;
        } else {
            self.persist()?;
        }
        Ok(true)
    }

    /// Fold one capture's timings into the profile.
    ///
    /// Separate from [`Self::add_sample`] on purpose, and both are called for
    /// the same capture. A sample is *words*, and it is refused when there are
    /// too few of them to show a shape; a pace is *milliseconds*, and a short
    /// answer is as good a measurement of how fast somebody talks as a long
    /// one. Tying the two together would mean the profile only ever learned the
    /// pace of long answers.
    ///
    /// Never rebuilds. Pace is not derived from the examples, so nothing about
    /// the profile changes shape when it moves, and rebuilding on every closed
    /// capture would derive the whole profile once per answer.
    pub fn record_pace(&self, pace: SpeechPace) -> Result<()> {
        if !pace.is_sound() {
            return Err(AppError::validation(
                "that capture produced no usable timings",
            ));
        }
        {
            let mut profile = self.write();
            profile.pace = Some(profile.pace.map_or(pace, |kept| kept.merged(pace)));
        }
        self.persist()
    }

    /// Approve or reject one stored sample.
    pub fn set_approved(&self, id: &str, approved: bool, config: &VoiceConfig) -> Result<()> {
        {
            let mut profile = self.write();
            let Some(example) = profile.examples.iter_mut().find(|example| example.id == id) else {
                return Err(AppError::validation(format!("no voice sample `{id}`")));
            };
            example.approved = approved;
        }
        self.rebuild(config)?;
        Ok(())
    }

    /// Delete one stored sample outright.
    pub fn remove_sample(&self, id: &str, config: &VoiceConfig) -> Result<()> {
        {
            let mut profile = self.write();
            let before = profile.examples.len();
            profile.examples.retain(|example| example.id != id);
            if profile.examples.len() == before {
                return Err(AppError::validation(format!("no voice sample `{id}`")));
            }
            // The build baseline has to come down with it, or removing a sample
            // would make the profile look permanently rebuilt.
            profile.built_from_sample_count =
                profile.built_from_sample_count.min(profile.examples.len());
        }
        self.rebuild(config)?;
        Ok(())
    }

    /// Turn personal voice on or off without losing what was learned.
    ///
    /// Distinct from [`Self::reset`] on purpose. "Stop sounding like me for a
    /// while" and "forget how I sound" are different requests, and offering
    /// only the second makes people answer the first by deleting things.
    pub fn set_enabled(&self, enabled: bool) -> Result<()> {
        self.write().enabled = enabled;
        self.persist()
    }

    /// Derive the profile from its samples again.
    pub fn rebuild(&self, config: &VoiceConfig) -> Result<CandidateVoiceProfile> {
        let timing = self
            .benchmarks
            .as_ref()
            .map(|benchmarks| benchmarks.start(Stage::VoiceProfileRebuild));
        let rebuilt = {
            let current = self.read().clone();
            let mut rebuilt = extractor::rebuild(&current, config);
            rebuilt.built_from_sample_count = rebuilt.examples.len();
            rebuilt
        };
        *self.write() = rebuilt.clone();
        self.persist()?;
        if let Some(timing) = timing {
            timing.finish();
        }

        tracing::info!(
            target: "voice",
            samples = rebuilt.examples.len(),
            approved = rebuilt.approved_sample_count,
            confidence = rebuilt.confidence,
            tone = rebuilt.tone.as_str(),
            "candidate voice profile rebuilt"
        );
        Ok(rebuilt)
    }

    /// Forget everything: the profile and every sample behind it.
    ///
    /// Section 22 asks for this to be real deletion rather than a flag, because
    /// the samples are the candidate's own words and "off" is not the same
    /// promise as "gone". The file is removed, not truncated.
    pub fn reset(&self) -> Result<CandidateVoiceProfile> {
        *self.write() = CandidateVoiceProfile::default();
        let path = self.path();
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(AppError::io(&path, error)),
        }
        tracing::info!(target: "voice", "candidate voice profile and samples deleted");
        Ok(self.profile())
    }

    /// The profile as portable JSON.
    pub fn export(&self) -> Result<String> {
        serde_json::to_string_pretty(&self.profile())
            .map_err(|error| AppError::internal(format!("candidate voice profile: {error}")))
    }

    /// Replace the profile with one exported from elsewhere.
    ///
    /// Validated before it is adopted, and rebuilt afterwards so the derived
    /// characteristics belong to this build's extractor rather than to whatever
    /// wrote the file.
    pub fn import(&self, json: &str, config: &VoiceConfig) -> Result<CandidateVoiceProfile> {
        let imported: CandidateVoiceProfile = serde_json::from_str(json).map_err(|error| {
            AppError::validation(format!("that is not a candidate voice profile: {error}"))
        })?;
        imported.validate()?;
        *self.write() = imported;
        self.rebuild(config)
    }

    /// The voice section for one question, or `None`.
    ///
    /// The whole of the live path's contact with this subsystem, and it is
    /// deliberately one synchronous call: a read lock, a bounded scan of the
    /// example list, some string formatting. No model call, no await, nothing
    /// that can fail slowly while somebody waits to speak — section 17 is
    /// explicit that the answer path stays a single generation pass, and a
    /// style layer that could block would be the obvious way to break that
    /// without anybody noticing until an interview.
    pub fn context_for(
        &self,
        category: VoiceCategory,
        config: &VoiceConfig,
    ) -> Option<super::profile::VoiceContext> {
        let profile = self.read();
        let voice = selected_voice(&profile, config);
        super::renderer::context(&profile, voice, category, config)
    }

    /// Which voice answers are generated in right now.
    ///
    /// The configured selection is honoured as chosen — somebody who picks My
    /// Voice for a profile that is still thin gets My Voice, and the rendered
    /// section says it is thin. What the threshold gates is the *default*, in
    /// [`Self::default_answer_voice`], because a default is a decision made on
    /// somebody's behalf.
    pub fn answer_voice(&self, config: &VoiceConfig) -> AnswerVoice {
        selected_voice(&self.read(), config)
    }

    /// What the start-of-interview dialog offers before anybody chooses.
    pub fn default_answer_voice(&self, config: &VoiceConfig) -> AnswerVoice {
        default_voice(&self.read(), config)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, CandidateVoiceProfile> {
        self.profile.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, CandidateVoiceProfile> {
        self.profile.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn persist(&self) -> Result<()> {
        let profile = self.profile();
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| AppError::io(&self.directory, error))?;

        let json = serde_json::to_string_pretty(&profile)
            .map_err(|error| AppError::internal(format!("candidate voice profile: {error}")))?;
        let path = self.path();
        // Sibling then rename, so an interrupted write leaves the previous
        // profile rather than a half-written one the loader would reject.
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, json).map_err(|error| AppError::io(&temporary, error))?;
        std::fs::rename(&temporary, &path).map_err(|error| AppError::io(&path, error))?;
        Ok(())
    }
}

/// The voice a profile is answered in, given the configuration.
///
/// A free function rather than a method so every caller can pass a guard it
/// already holds. Two nested read locks on the same `RwLock` deadlock as soon
/// as a writer queues between them, and the paths that need this — the panel
/// summary and the live answer path — both already have the profile open.
fn selected_voice(profile: &CandidateVoiceProfile, config: &VoiceConfig) -> AnswerVoice {
    if !config.enabled {
        return AnswerVoice::Neutral;
    }
    config
        .answer_voice
        .unwrap_or_else(|| default_voice(profile, config))
}

fn default_voice(profile: &CandidateVoiceProfile, config: &VoiceConfig) -> AnswerVoice {
    if config.enabled && profile.is_ready(config.min_samples, config.min_profile_confidence) {
        AnswerVoice::MyVoice
    } else {
        AnswerVoice::Neutral
    }
}

/// Whether a sample may be stored at all.
///
/// The four rules from sections 10 and 11 of the specification, in one place:
///
/// 1. generated text needs an explicit yes and never arrives without one,
/// 2. a harvested exchange needs the harvester to have been confident,
/// 3. a sample too short to show a shape is not a sample,
/// 4. an empty question or answer is not an exchange.
pub fn admit(sample: &VoiceExample, config: &VoiceConfig) -> Result<()> {
    if sample.question.trim().is_empty() || sample.answer.trim().is_empty() {
        return Err(AppError::validation(
            "a voice sample needs both a question and an answer",
        ));
    }
    if sample.source.requires_explicit_approval() && !sample.approved {
        return Err(AppError::validation(
            "a generated answer can only become a voice sample when the candidate explicitly \
             approves it; it never becomes one automatically",
        ));
    }
    if sample.source == VoiceSampleSource::HarvestedInterview
        && f64::from(sample.confidence) < config.harvest_confidence
    {
        return Err(AppError::validation(format!(
            "the harvested exchange was only {:.0}% confident, below the {:.0}% needed to learn \
             a voice from it",
            f64::from(sample.confidence) * 100.0,
            config.harvest_confidence * 100.0
        )));
    }
    if sample.answer_words() < config.min_example_words {
        return Err(AppError::validation(format!(
            "that answer is {} words, below the {} needed to show how somebody speaks",
            sample.answer_words(),
            config.min_example_words
        )));
    }
    Ok(())
}

/// Build a sample from a question and an answer the candidate produced.
///
/// The id is derived from the question and the source, so the same exchange
/// captured twice is one sample rather than two — which matters because a
/// training session that is stopped and restarted re-files what it already had.
pub fn sample(
    category: VoiceCategory,
    question: &str,
    answer: &str,
    source: VoiceSampleSource,
    confidence: f32,
) -> VoiceExample {
    let key = format!("{}#{}#{}", source.as_str(), question.trim(), answer.trim());
    VoiceExample {
        id: format!("vx_{}", &blake3::hash(key.as_bytes()).to_hex()[..16]),
        category,
        question: question.trim().to_owned(),
        answer: answer.trim().to_owned(),
        source,
        // Everything the candidate authored is approved on arrival; generated
        // text reaches this function only from the approval command, which
        // passes the source that says so.
        approved: true,
        confidence: confidence.clamp(0.0, 1.0),
        created_at_ms: now_ms(),
    }
}

/// Read the profile from disk, moving an unreadable one aside.
fn load(directory: &Path) -> Result<CandidateVoiceProfile> {
    let path = directory.join(PROFILE_FILE);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(CandidateVoiceProfile::default());
    };

    let parsed = serde_json::from_str::<CandidateVoiceProfile>(&raw)
        .map_err(|error| AppError::validation(format!("{}: {error}", path.display())))
        .and_then(|profile| migrate(profile).map(|profile| (profile.validate(), profile)));

    match parsed {
        Ok((Ok(()), profile)) => Ok(profile),
        Ok((Err(error), _)) | Err(error) => {
            let aside = path.with_extension("json.unreadable");
            let _ = std::fs::rename(&path, &aside);
            Err(error)
        }
    }
}

/// Bring an older stored profile up to [`PROFILE_VERSION`].
///
/// One version so far, so this only has to refuse the future. It exists now
/// rather than later because the alternative — adding migration when the second
/// version lands — means the first upgrade is the one with no migration path.
fn migrate(profile: CandidateVoiceProfile) -> Result<CandidateVoiceProfile> {
    if profile.version > PROFILE_VERSION {
        return Err(AppError::validation(format!(
            "the stored candidate voice profile was written by a newer build (version {}, this \
             build understands {PROFILE_VERSION})",
            profile.version
        )));
    }
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_store() -> (tempfile::TempDir, VoiceStore) {
        let temporary = tempfile::tempdir().expect("temp dir");
        let store = VoiceStore::open(temporary.path().join("voice"));
        (temporary, store)
    }

    fn spoken(question: &str, answer: &str) -> VoiceExample {
        sample(
            VoiceCategory::Experience,
            question,
            answer,
            VoiceSampleSource::SpokenTraining,
            0.9,
        )
    }

    const LONG_ANSWER: &str = "We split the write path from the read path first, because the \
                               reporting queries were what fell over under load and they did not \
                               need to be consistent.";

    #[test]
    fn a_generated_answer_cannot_be_stored_without_an_explicit_yes() {
        // Acceptance criterion 4, at the only door into the store.
        let (_temporary, store) = open_store();
        let config = VoiceConfig::default();

        let unapproved = VoiceExample {
            approved: false,
            source: VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer,
            ..spoken("How do you scale reads?", LONG_ANSWER)
        };

        let error = store
            .add_sample(unapproved, &config)
            .expect_err("an unapproved generated answer must be refused");
        assert_eq!(error.kind(), "validation");
        assert!(error
            .to_string()
            .contains("never becomes one automatically"));
        assert_eq!(store.profile().examples.len(), 0);
    }

    #[test]
    fn an_approved_generated_answer_is_stored_with_the_weaker_source() {
        let (_temporary, store) = open_store();
        let config = VoiceConfig::default();

        let approved = VoiceExample {
            source: VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer,
            ..spoken("How do you scale reads?", LONG_ANSWER)
        };
        assert!(store.add_sample(approved, &config).expect("stored"));

        let stored = store.profile().examples;
        assert_eq!(stored.len(), 1);
        assert_eq!(
            stored[0].source,
            VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer
        );
        assert!(stored[0].source.weight() < VoiceSampleSource::SpokenTraining.weight());
    }

    #[test]
    fn a_low_confidence_harvested_exchange_is_refused() {
        let (_temporary, store) = open_store();
        let config = VoiceConfig::default();

        let uncertain = VoiceExample {
            source: VoiceSampleSource::HarvestedInterview,
            confidence: 0.4,
            ..spoken("How do you scale reads?", LONG_ANSWER)
        };

        let error = store
            .add_sample(uncertain, &config)
            .expect_err("an uncertain pairing must be refused");
        assert!(error.to_string().contains("confident"));
    }

    #[test]
    fn a_short_answer_is_not_a_voice_sample() {
        let (_temporary, store) = open_store();
        assert!(store
            .add_sample(
                spoken("Did that work?", "Yes it did."),
                &VoiceConfig::default()
            )
            .is_err());
    }

    #[test]
    fn the_same_exchange_captured_twice_is_one_sample() {
        let (_temporary, store) = open_store();
        let config = VoiceConfig::default();

        assert!(store
            .add_sample(spoken("How do you scale reads?", LONG_ANSWER), &config)
            .expect("first"));
        assert!(!store
            .add_sample(spoken("How do you scale reads?", LONG_ANSWER), &config)
            .expect("second"));
        assert_eq!(store.profile().examples.len(), 1);
    }

    #[test]
    fn a_profile_survives_a_restart() {
        let temporary = tempfile::tempdir().expect("temp dir");
        let directory = temporary.path().join("voice");
        let config = VoiceConfig::default();

        {
            let store = VoiceStore::open(&directory);
            store
                .add_sample(spoken("How do you scale reads?", LONG_ANSWER), &config)
                .expect("stored");
            store.rebuild(&config).expect("rebuilt");
        }

        let reopened = VoiceStore::open(&directory);
        assert_eq!(reopened.profile().examples.len(), 1);
        assert!(reopened.profile().last_updated_at_ms > 0);
    }

    #[test]
    fn an_unreadable_profile_is_moved_aside_rather_than_failing_the_launch() {
        let temporary = tempfile::tempdir().expect("temp dir");
        let directory = temporary.path().join("voice");
        std::fs::create_dir_all(&directory).expect("dir");
        std::fs::write(directory.join(PROFILE_FILE), "{ this is not json").expect("write");

        let store = VoiceStore::open(&directory);

        assert_eq!(store.profile(), CandidateVoiceProfile::default());
        assert!(directory.join("profile.json.unreadable").exists());
    }

    #[test]
    fn a_profile_from_a_newer_build_is_not_adopted() {
        let temporary = tempfile::tempdir().expect("temp dir");
        let directory = temporary.path().join("voice");
        std::fs::create_dir_all(&directory).expect("dir");
        let future = CandidateVoiceProfile {
            version: PROFILE_VERSION + 1,
            ..CandidateVoiceProfile::default()
        };
        std::fs::write(
            directory.join(PROFILE_FILE),
            serde_json::to_string(&future).expect("json"),
        )
        .expect("write");

        let store = VoiceStore::open(&directory);
        assert_eq!(store.profile().version, PROFILE_VERSION);
    }

    #[test]
    fn a_write_leaves_no_temporary_file_behind() {
        let (temporary, store) = open_store();
        store
            .add_sample(
                spoken("How do you scale reads?", LONG_ANSWER),
                &VoiceConfig::default(),
            )
            .expect("stored");

        let directory = temporary.path().join("voice");
        assert!(directory.join(PROFILE_FILE).exists());
        assert!(!directory.join("profile.json.tmp").exists());
    }

    #[test]
    fn reset_deletes_the_file_as_well_as_the_profile() {
        // Section 22: "off" and "gone" are different promises, and this is the
        // one that has to be gone.
        let (temporary, store) = open_store();
        store
            .add_sample(
                spoken("How do you scale reads?", LONG_ANSWER),
                &VoiceConfig::default(),
            )
            .expect("stored");

        store.reset().expect("reset");

        assert!(store.profile().examples.is_empty());
        assert!(!temporary.path().join("voice").join(PROFILE_FILE).exists());
    }

    #[test]
    fn disabling_voice_keeps_the_samples() {
        let (_temporary, store) = open_store();
        store
            .add_sample(
                spoken("How do you scale reads?", LONG_ANSWER),
                &VoiceConfig::default(),
            )
            .expect("stored");

        store.set_enabled(false).expect("disabled");

        assert!(!store.profile().enabled);
        assert_eq!(store.profile().examples.len(), 1);
    }

    #[test]
    fn a_profile_round_trips_through_export_and_import() {
        let (_temporary, store) = open_store();
        let config = VoiceConfig::default();
        store
            .add_sample(spoken("How do you scale reads?", LONG_ANSWER), &config)
            .expect("stored");

        let exported = store.export().expect("exported");

        let (_elsewhere, other) = open_store();
        let imported = other.import(&exported, &config).expect("imported");

        assert_eq!(imported.examples.len(), 1);
        assert_eq!(imported.examples[0].answer, LONG_ANSWER);
    }

    #[test]
    fn importing_something_that_is_not_a_profile_is_refused() {
        let (_temporary, store) = open_store();
        let error = store
            .import("{\"nonsense\": true}", &VoiceConfig::default())
            .expect_err("must be refused");
        assert_eq!(error.kind(), "validation");
    }

    #[test]
    fn the_profile_is_rebuilt_once_enough_new_samples_have_arrived() {
        let (_temporary, store) = open_store();
        let config = VoiceConfig {
            profile_rebuild_after_new_samples: 2,
            ..VoiceConfig::default()
        };

        store
            .add_sample(spoken("How do you scale reads?", LONG_ANSWER), &config)
            .expect("stored");
        assert_eq!(store.profile().pending_samples(), 1);

        store
            .add_sample(
                spoken(
                    "How do you keep the cache warm?",
                    "We warmed it from the previous generation before cutting over, so the first \
                     request after a deploy was not the one that paid for it.",
                ),
                &config,
            )
            .expect("stored");

        assert_eq!(store.profile().pending_samples(), 0);
        assert!(store.profile().confidence > 0.0);
    }

    #[test]
    fn my_voice_is_not_the_default_until_the_threshold_is_met() {
        // Section 19: My Voice becomes the default only once there is enough
        // behind it. Before that the offer is Neutral, which is what the
        // application did before this feature existed.
        let (_temporary, store) = open_store();
        let config = VoiceConfig::default();

        assert_eq!(store.default_answer_voice(&config), AnswerVoice::Neutral);
        assert_eq!(store.answer_voice(&config), AnswerVoice::Neutral);
    }

    #[test]
    fn an_explicit_selection_is_honoured_even_for_a_thin_profile() {
        let (_temporary, store) = open_store();
        let config = VoiceConfig {
            answer_voice: Some(AnswerVoice::MyVoice),
            ..VoiceConfig::default()
        };
        assert_eq!(store.answer_voice(&config), AnswerVoice::MyVoice);
    }

    #[test]
    fn the_feature_switched_off_forces_the_neutral_voice() {
        let (_temporary, store) = open_store();
        let config = VoiceConfig {
            enabled: false,
            answer_voice: Some(AnswerVoice::MyVoice),
            ..VoiceConfig::default()
        };
        assert_eq!(store.answer_voice(&config), AnswerVoice::Neutral);
    }

    #[test]
    fn a_rejected_sample_stops_counting_but_is_still_listed() {
        let (_temporary, store) = open_store();
        let config = VoiceConfig::default();
        store
            .add_sample(spoken("How do you scale reads?", LONG_ANSWER), &config)
            .expect("stored");
        let id = store.profile().examples[0].id.clone();

        store.set_approved(&id, false, &config).expect("rejected");

        assert_eq!(
            store
                .summary(&config, &ReadinessConfig::default())
                .approved_sample_count,
            0
        );
        assert_eq!(store.examples().len(), 1);
    }

    #[test]
    fn a_removed_sample_is_gone_from_the_profile() {
        let (_temporary, store) = open_store();
        let config = VoiceConfig::default();
        store
            .add_sample(spoken("How do you scale reads?", LONG_ANSWER), &config)
            .expect("stored");
        let id = store.profile().examples[0].id.clone();

        store.remove_sample(&id, &config).expect("removed");

        assert!(store.examples().is_empty());
        assert!(store.remove_sample(&id, &config).is_err());
    }
}

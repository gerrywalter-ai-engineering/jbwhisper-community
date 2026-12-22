//! Local configuration.
//!
//! The entire application is configuration-driven. In particular **no model
//! identifier may be hard-coded into business logic** — every capability asks
//! the router for a [`ModelRole`] and receives whatever the active quality
//! profile (or an explicit override) maps it to.
//!
//! The file lives at `<data_dir>/config.toml` and is written back whenever the
//! UI changes a setting. It never contains credentials; those come from the
//! environment in development and from Windows credential storage in
//! production. See [`crate::secrets`].

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::audio::AudioSource;
use crate::error::{AppError, Result};
use crate::macros::string_enum;
use crate::migrate::{self, Migration};
use crate::paths::AppPaths;

string_enum! {
    /// Inference providers.
    ///
    /// Two families, and the difference is where the words go. `OpenAi` and
    /// `OpenRouter` are the *only* destinations that leave this machine;
    /// `Lizard`, `Ollama` and `LlamaCpp` are loopback servers, so choosing one
    /// means an interview is answered without a single byte of it being sent
    /// anywhere. That distinction drives entitlement, compliance and the
    /// outbound inspector, so it is on the type rather than inferred from a URL.
    Provider {
        OpenAi => "openai",
        OpenRouter => "openrouter",
        Lizard => "lizard",
        Ollama => "ollama",
        LlamaCpp => "llama_cpp",
    }
}

impl Provider {
    /// Environment variable holding this provider's key in development.
    ///
    /// The local three have one for symmetry and for the rare case of a server
    /// put behind a reverse proxy that does want a token. Nothing requires it:
    /// see [`Self::needs_credential`].
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::OpenAi => "OPENAI_API_KEY",
            Self::OpenRouter => "OPENROUTER_API_KEY",
            Self::Lizard => "LIZARD_API_KEY",
            Self::Ollama => "OLLAMA_API_KEY",
            Self::LlamaCpp => "LLAMA_CPP_API_KEY",
        }
    }

    pub const fn default_base_url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            // `lizard-llm serve --model active`. Caterpillar, its newer engine,
            // serves the same API on 8014.
            // 8013, which is the **API** server — `lizard-llm serve`, backed by
            // the native worker. Lizard runs two servers and confusing them
            // wastes an afternoon: 7817 is the desktop app and dashboard, an
            // auth-gated web UI that never serves a completion, and its
            // `DEFAULT_APP_PORT` is what a search of the source turns up first.
            // The inference API is documented in Lizard's own README as
            // `http://127.0.0.1:8013/v1/chat/completions`, and 8014/8015 are
            // the same API on its Caterpillar and Ostrich runtimes.
            Self::Lizard => "http://127.0.0.1:8013/v1",
            // Ollama's own OpenAI-compatible surface, which is what makes it a
            // drop-in here rather than a second client.
            Self::Ollama => "http://127.0.0.1:11434/v1",
            // `llama-server` from llama.cpp.
            Self::LlamaCpp => "http://127.0.0.1:8080/v1",
        }
    }

    /// The environment variable that overrides this provider's base URL.
    pub const fn base_url_env_var(self) -> &'static str {
        match self {
            Self::OpenAi => "OPENAI_BASE_URL",
            Self::OpenRouter => "OPENROUTER_BASE_URL",
            Self::Lizard => "LIZARD_BASE_URL",
            Self::Ollama => "OLLAMA_BASE_URL",
            Self::LlamaCpp => "LLAMA_CPP_BASE_URL",
        }
    }

    /// Whether this provider runs on the user's own machine.
    ///
    /// The question the rest of the application actually asks. A local provider
    /// changes what leaving the machine means: there is no outbound request to
    /// inspect, no third party processing the interview, and no per-token cost.
    pub const fn is_local(self) -> bool {
        matches!(self, Self::Lizard | Self::Ollama | Self::LlamaCpp)
    }

    /// Whether a request to this provider needs an API key to be configured.
    ///
    /// The local servers ignore the value but the OpenAI client shape requires
    /// one, so a placeholder is sent rather than the header being omitted —
    /// omitting it makes some proxies answer 401 with no useful message.
    pub const fn needs_credential(self) -> bool {
        !self.is_local()
    }

    /// What to send as the bearer token for a local server.
    ///
    /// Deliberately a fixed, obviously-not-secret string. It is never read by
    /// the server and must never be confused for something worth protecting.
    pub const LOCAL_PLACEHOLDER_KEY: &'static str = "lizard-local";

    /// The health endpoint, relative to the base URL's origin.
    ///
    /// `None` where the provider has no cheap liveness check and the model list
    /// is the only probe available.
    pub const fn health_path(self) -> Option<&'static str> {
        match self {
            Self::Lizard | Self::LlamaCpp => Some("/health"),
            // Ollama answers a plain GET at the root with "Ollama is running".
            Self::Ollama => Some("/"),
            Self::OpenAi | Self::OpenRouter => None,
        }
    }

    /// Where Lizard's desktop app answers, as opposed to its API server.
    ///
    /// Two servers, two ports, and only one of them can answer a completion.
    /// This one is the web UI — the window somebody signs into. Knowing it is
    /// up is what lets the probe say "the app is running, the API is not"
    /// instead of "nothing is listening", which are the same observation on
    /// port 8013 and have completely different fixes.
    pub const fn companion_app_url(self) -> Option<&'static str> {
        match self {
            Self::Lizard => Some("http://127.0.0.1:7817/api/auth/status"),
            _ => None,
        }
    }

    /// The ports this provider's own API server binds.
    ///
    /// Lizard's `serve` command picks one per runtime — 8013 for the native
    /// worker, 8014 for Caterpillar, 8015 for Ostrich. Used to decide whether a
    /// dead port is a server that has not been started or an address that was
    /// mistyped: starting the API fixes the first and does nothing for the
    /// second, so guessing between them gives the wrong instruction half the
    /// time.
    pub const fn api_ports(self) -> &'static [u16] {
        match self {
            Self::Lizard => &[8013, 8014, 8015],
            _ => &[],
        }
    }

    /// Whether using this provider needs a Lifetime entitlement.
    ///
    /// Lizard is the local engine this product ships against, and it is
    /// available on every tier — a pay-as-you-go account can run an entire
    /// interview locally, which is the point of it being here.
    ///
    /// The other two local runtimes are not. Supporting somebody else's
    /// runtime is a different promise: llama.cpp and Ollama have their own
    /// versions, their own model formats and their own failure modes, and the
    /// support cost of "it worked in Ollama and not here" lands on us either
    /// way. That is a Lifetime feature.
    ///
    /// The frontier providers are unchanged and deliberately not on this list.
    /// Pay-as-you-go is metered by the minute precisely so it can reach them,
    /// and moving them behind Lifetime would remove what those accounts are
    /// already paying for.
    pub const fn requires_lifetime(self) -> bool {
        matches!(self, Self::Ollama | Self::LlamaCpp)
    }

    /// What to call this in the UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::OpenRouter => "OpenRouter",
            Self::Lizard => "Lizard",
            Self::Ollama => "Ollama",
            Self::LlamaCpp => "llama.cpp",
        }
    }
}

string_enum! {
    /// Every capability the application routes to a model.
    ModelRole {
        RealtimeStt => "realtime_stt",
        ConversationIntelligence => "conversation_intelligence",
        UnderstandingOrchestrator => "understanding_orchestrator",
        RetrievalPlanner => "retrieval_planner",
        EvidenceJudge => "evidence_judge",
        InterviewAnswer => "interview_answer",
        DeepReasoning => "deep_reasoning",
        Vision => "vision",
        Coding => "coding",
        /// Draws the diagram an answer is describing, after the answer is
        /// already on screen. Its own role because it is the only model call
        /// that nobody is waiting for: it can afford a budget the answer path
        /// could never spend, and routing it with understanding would either
        /// starve it or slow every question down.
        Diagram => "diagram",
        /// Writes the interview questions a training session puts to the
        /// candidate.
        ///
        /// Its own role, taken off `ConversationIntelligence` where it used to
        /// sit. That role is the hottest call in the application — it re-reads
        /// the conversation every time the transcript moves — and it is tuned
        /// against a deadline this one does not have. A batch of four questions
        /// is written while nobody is speaking, so it can spend a budget the
        /// live path never could, and it must not be retuned by anything done
        /// for the sake of latency there.
        TrainingQuestion => "training_question",
        Fallback => "fallback",
    }
}

string_enum! {
    /// Swaps the whole role mapping at once.
    QualityProfile {
        Best => "best",
        Balanced => "balanced",
        Fast => "fast",
    }
}

string_enum! {
    /// How the root model coordinates optional specialist work.
    OrchestrationMode {
        BoundedFanout => "bounded_fanout",
        HostedMultiAgentBeta => "hosted_multi_agent_beta",
    }
}

pub type RoleMap = BTreeMap<ModelRole, ModelRoleConfig>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRoleConfig {
    pub provider: Provider,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_provider: Option<Provider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,
    /// Per-request timeout. `0` means "no timeout", which is what a persistent
    /// realtime transcription socket wants.
    #[serde(default = "defaults::timeout_ms")]
    pub timeout_ms: u64,
    /// Explicit capability declaration for the OpenAI Responses Multi-agent
    /// beta. Routing code never infers this from a model-name prefix.
    #[serde(default)]
    pub supports_responses_multi_agent: bool,
}

impl ModelRoleConfig {
    fn new(provider: Provider, model: &str, timeout_ms: u64) -> Self {
        Self {
            provider,
            model: model.to_owned(),
            fallback_provider: None,
            fallback_model: None,
            timeout_ms,
            supports_responses_multi_agent: false,
        }
    }

    fn with_fallback(mut self, provider: Provider, model: &str) -> Self {
        self.fallback_provider = Some(provider);
        self.fallback_model = Some(model.to_owned());
        self
    }

    /// The fallback pair, when both halves are configured.
    pub fn fallback(&self) -> Option<(Provider, &str)> {
        match (self.fallback_provider, self.fallback_model.as_deref()) {
            (Some(provider), Some(model)) => Some((provider, model)),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Root
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// The schema this file was written for.
    ///
    /// Absent means "before versioning existed", which the migration chain
    /// treats as 0. Kept first so it is the first thing anyone reading the file
    /// sees.
    pub schema_version: u32,
    pub vault: VaultConfig,
    pub audio: AudioConfig,
    pub transcription: TranscriptionConfig,
    pub models: ModelsConfig,
    pub retrieval: RetrievalConfig,
    pub latency: LatencyConfig,
    pub orchestration: AgentOrchestrationConfig,
    pub privacy: PrivacyConfig,
    pub recording: RecordingConfig,
    pub training: TrainingConfig,
    /// How the candidate's own speaking style is learned and applied.
    ///
    /// Style only. Nothing under this section can widen what an answer may
    /// claim about the candidate — see [`crate::voice`].
    #[serde(default)]
    pub voice: VoiceConfig,
    pub overlay: OverlayConfig,
    pub features: FeatureFlags,
    pub logging: LoggingConfig,
    pub auth: AuthConfig,
    pub billing: BillingConfig,
    /// The LAN mirror. Off until deliberately enabled; see `bridge::Config`.
    #[serde(default)]
    pub bridge: crate::bridge::Config,
    /// GPT-Live: the full-duplex voice model as an alternative answer path.
    ///
    /// Off by default. The classic pipeline — transcription, understanding,
    /// retrieval, a streamed answer — is untouched either way; choosing GPT-Live
    /// only changes who writes into the answer box. See [`crate::live`].
    #[serde(default)]
    pub live: LiveConfig,
    /// Per-person settings, keyed by Keycloak subject.
    ///
    /// A map rather than a single profile because one installation can be
    /// signed into by more than one person over its life, and the second one
    /// must not inherit the first one's vault.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub users: BTreeMap<String, UserProfile>,
}

impl Default for AppConfig {
    /// A fresh configuration is stamped with the current schema.
    ///
    /// Deriving this would give `schema_version: 0`, and a file this build just
    /// wrote would be migrated by the next start — which would look, in the
    /// log, exactly like a real upgrade.
    fn default() -> Self {
        Self {
            schema_version: migrate::CURRENT_VERSION,
            vault: VaultConfig::default(),
            audio: AudioConfig::default(),
            transcription: TranscriptionConfig::default(),
            models: ModelsConfig::default(),
            retrieval: RetrievalConfig::default(),
            latency: LatencyConfig::default(),
            orchestration: AgentOrchestrationConfig::default(),
            privacy: PrivacyConfig::default(),
            recording: RecordingConfig::default(),
            training: TrainingConfig::default(),
            voice: VoiceConfig::default(),
            overlay: OverlayConfig::default(),
            features: FeatureFlags::default(),
            logging: LoggingConfig::default(),
            auth: AuthConfig::default(),
            billing: BillingConfig::default(),
            bridge: crate::bridge::Config::default(),
            live: LiveConfig::default(),
            users: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    /// The vault settings for a given person.
    ///
    /// Everything except the path is a machine-wide preference — glob filters,
    /// size limits, which embedding model — and is shared. Only the path is
    /// personal, because only the path says whose notes these are.
    ///
    /// **The unclaimed legacy path is adopted by the first person to sign in.**
    /// This install already had a vault configured before vaults were personal,
    /// and dropping it on the floor would mean the person who has been using it
    /// opens the app one day to an empty index. Once somebody has claimed it,
    /// nobody else inherits it — a second person signing in gets nothing and
    /// chooses their own, which is the point.
    #[must_use]
    pub fn vault_for(&self, subject: Option<&str>) -> VaultConfig {
        if let Some(vault) = subject
            .and_then(|s| self.users.get(s))
            .and_then(|p| p.vault.as_ref())
        {
            return vault.clone();
        }
        let mut vault = self.vault.clone();
        vault.path = subject.and_then(|subject| self.vault_path_for(subject));
        if vault.path != self.vault.path {
            // Machine-level identity/storage overrides belong only to their root.
            vault.id.clear();
            vault.index_path = None;
            vault.name = "Test vault".into();
            vault.environment = "test".into();
        }
        vault
    }

    fn vault_path_for(&self, subject: &str) -> Option<PathBuf> {
        if let Some(profile) = self.users.get(subject) {
            return profile
                .vault
                .as_ref()
                .and_then(|v| v.path.clone())
                .or_else(|| profile.vault_path.clone());
        }
        // No profile yet. The legacy path is theirs only if nobody else holds
        // one — otherwise this install is already in multi-person use and an
        // inherited vault would be somebody else's notes.
        let claimed = self.users.values().any(|profile| {
            profile.vault_path.is_some() || profile.vault.as_ref().is_some_and(|v| v.path.is_some())
        });
        if claimed {
            None
        } else {
            self.vault.path.clone()
        }
    }

    /// Point a person at a vault.
    ///
    /// Clears the legacy machine-wide path at the same time. Leaving it behind
    /// would let the next person to sign in adopt a folder the previous one had
    /// deliberately moved away from.
    pub fn set_vault_for(&mut self, subject: &str, path: Option<PathBuf>) {
        let mut vault = self.vault_for(Some(subject));
        if vault.path != path {
            vault.id.clear();
            vault.name = "Test vault".into();
            vault.environment = "test".into();
            vault.index_path = None;
        }
        vault.path.clone_from(&path);
        let profile = self.users.entry(subject.to_owned()).or_default();
        profile.vault_path = path;
        profile.vault = Some(vault);
        self.vault.path = None;
    }

    /// This person's cached compliance state.
    ///
    /// Somebody with no profile — a fresh install, or an account signing in
    /// here for the first time — gets the default, which is enforcement **on**.
    /// There is no inheritance from whoever used this machine before: one
    /// person's decision to accept responsibility is not another person's.
    pub fn compliance_for(&self, subject: Option<&str>) -> UserComplianceState {
        subject
            .and_then(|subject| self.users.get(subject))
            .map(|profile| profile.compliance.clone())
            .unwrap_or_default()
    }

    /// Write this person's cached compliance state back.
    pub fn set_compliance_for(&mut self, subject: &str, state: UserComplianceState) {
        self.users.entry(subject.to_owned()).or_default().compliance = state;
    }

    /// Whether this person has asked for their own provider keys to be used.
    ///
    /// No inheritance from whoever used this machine before, for the same
    /// reason the vault has none: this decides whose account pays for the
    /// inference, and defaulting somebody into spending their own credit
    /// because a previous user chose to would be indefensible.
    #[must_use]
    pub fn prefers_own_provider_keys(&self, subject: Option<&str>) -> bool {
        subject
            .and_then(|subject| self.users.get(subject))
            .is_some_and(|profile| profile.prefer_own_provider_keys)
    }

    /// Record which keys this person wants used.
    pub fn set_prefers_own_provider_keys(&mut self, subject: &str, prefer: bool) {
        self.users
            .entry(subject.to_owned())
            .or_default()
            .prefer_own_provider_keys = prefer;
    }

    /// Read `config.toml`, creating it from defaults when absent.
    ///
    /// A malformed file is an error rather than a silent reset — losing a user's
    /// model routing because of a stray character would be worse than refusing
    /// to start.
    pub fn load_or_create(paths: &AppPaths) -> Result<Self> {
        Self::load_or_create_reporting(paths).map(|(config, _)| config)
    }

    /// Load, migrating if the file was written by an older build.
    ///
    /// Returns what the migration did, so startup can log it and the UI can say
    /// so. A migration that changed nothing reports [`Migration::is_noop`].
    pub fn load_or_create_reporting(paths: &AppPaths) -> Result<(Self, Migration)> {
        let file = &paths.config_file;
        let unchanged = Migration {
            from: migrate::CURRENT_VERSION,
            to: migrate::CURRENT_VERSION,
            changes: Vec::new(),
            backup: None,
        };

        if !file.exists() {
            let config = Self::default();
            config.save(paths)?;
            return Ok((config, unchanged));
        }

        let raw = std::fs::read_to_string(file).map_err(|source| AppError::io(file, source))?;

        // Migrate the document, not the struct: deserialising first would let
        // serde apply defaults over whatever the old field was called, which is
        // exactly the information a migration needs.
        let document: toml::Value = raw
            .parse()
            .map_err(|error| AppError::Config(format!("{}: {error}", file.display())))?;

        let (migrated, mut report) = migrate::migrate(document)?;

        if !report.is_noop() {
            // Copied aside before anything is written, so a migration that
            // turns out wrong is recoverable by hand.
            report.backup = migrate::back_up(file, report.from)
                .map(|path| path.display().to_string())
                .ok();
        }

        let mut config: Self = migrated
            .try_into()
            .map_err(|error| AppError::Config(format!("{}: {error}", file.display())))?;
        let repaired_models = config.models.fill_missing_roles_from_defaults();
        config.validate()?;

        if !repaired_models.is_empty() {
            if report.backup.is_none() {
                report.backup = migrate::back_up(file, report.from)
                    .map(|path| path.display().to_string())
                    .ok();
            }
            report.changes.extend(repaired_models);
        }

        if !report.is_noop() {
            // Persist only after it has validated: a migration that produces an
            // invalid configuration must not overwrite the one that worked.
            config.save(paths)?;
            for change in &report.changes {
                tracing::info!(target: "migrate", from = report.from, to = report.to, "{change}");
            }
        }

        Ok((config, report))
    }

    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        self.validate()?;
        let file = &paths.config_file;
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|source| AppError::io(parent, source))?;
        }
        let serialised = toml::to_string_pretty(self)
            .map_err(|error| AppError::Config(format!("could not serialise config: {error}")))?;
        std::fs::write(file, serialised).map_err(|source| AppError::io(file, source))
    }

    /// Reject configurations that would misbehave at runtime.
    pub fn validate(&self) -> Result<()> {
        if let Some(path) = &self.vault.path {
            if !path.is_dir() {
                return Err(AppError::validation(format!(
                    "vault path `{}` is not a directory",
                    path.display()
                )));
            }
        }

        if self.retrieval.max_tool_calls == 0 {
            return Err(AppError::validation(
                "retrieval.max_tool_calls must be at least 1",
            ));
        }
        if self.retrieval.max_final_chunks == 0 {
            return Err(AppError::validation(
                "retrieval.max_final_chunks must be at least 1",
            ));
        }
        if self.retrieval.max_raw_chunks < self.retrieval.max_final_chunks {
            return Err(AppError::validation(
                "retrieval.max_raw_chunks must be at least retrieval.max_final_chunks",
            ));
        }
        if self.retrieval.evidence_token_budget == 0 {
            return Err(AppError::validation(
                "retrieval.evidence_token_budget must be greater than 0",
            ));
        }

        if self.orchestration.max_specialists == 0
            || self.orchestration.max_specialists > AgentOrchestrationConfig::MAX_SPECIALISTS
        {
            return Err(AppError::validation(
                "orchestration.max_specialists must be between 1 and 3",
            ));
        }

        // Out of order these stop meaning anything: a preparation bound past
        // the first-token deadline spends the whole budget before the answer
        // starts, and a first-token deadline past the hard one can never be
        // reached, so no specialist would ever be abandoned in time.
        if self.latency.preparation_bound_ms == 0
            || self.latency.preparation_bound_ms >= self.latency.ttft_target_ms
        {
            return Err(AppError::validation(
                "latency.preparation_bound_ms must be greater than 0 and below latency.ttft_target_ms",
            ));
        }
        if self.latency.ttft_target_ms >= self.latency.hard_run_deadline_ms {
            return Err(AppError::validation(
                "latency.ttft_target_ms must be below latency.hard_run_deadline_ms",
            ));
        }

        if self.audio.target_sample_rate == 0 {
            return Err(AppError::validation(
                "audio.target_sample_rate must be greater than 0",
            ));
        }
        if self.audio.frame_ms == 0 || self.audio.ring_buffer_ms < self.audio.frame_ms {
            return Err(AppError::validation(
                "audio.ring_buffer_ms must be at least audio.frame_ms, and both greater than 0",
            ));
        }
        if self.audio.vad.speech_threshold_dbfs <= self.audio.vad.silence_threshold_dbfs {
            return Err(AppError::validation(
                "audio.vad.speech_threshold_dbfs must be above audio.vad.silence_threshold_dbfs",
            ));
        }
        if !(150..=300).contains(&self.audio.vad.pre_roll_ms) {
            return Err(AppError::validation(
                "audio.vad.pre_roll_ms must be between 150 and 300",
            ));
        }
        if self.audio.vad.max_span_ms <= self.audio.frame_ms {
            return Err(AppError::validation(
                "audio.vad.max_span_ms must be longer than audio.frame_ms",
            ));
        }
        if self.transcription.batch_ms == 0 {
            return Err(AppError::validation(
                "transcription.batch_ms must be greater than 0",
            ));
        }

        if !(0.0..=1.0).contains(&self.training.auto_save_confidence) {
            return Err(AppError::validation(
                "training.auto_save_confidence must be between 0.0 and 1.0",
            ));
        }
        if !(0.0..=1.0).contains(&self.training.min_speaker_confidence) {
            return Err(AppError::validation(
                "training.min_speaker_confidence must be between 0.0 and 1.0",
            ));
        }
        // A zero settle window closes an answer on the first gap between two
        // words, which turns one reply into a dozen entries; a zero cap means an
        // answer turn never closes at all.
        if self.training.answer_settle_ms == 0 || self.training.max_answer_ms == 0 {
            return Err(AppError::validation(
                "training.answer_settle_ms and training.max_answer_ms must be greater than 0",
            ));
        }
        if self.training.max_answer_ms <= self.training.answer_settle_ms {
            return Err(AppError::validation(
                "training.max_answer_ms must be longer than training.answer_settle_ms",
            ));
        }
        // The folder is what tells a captured answer from a generated one, and
        // that distinction decides whether the answer model may say "I built".
        // Letting them collide would launder generated text into the candidate's
        // own history, which is the one thing this application must never do.
        let folder = self.training.folder.trim();
        if folder.is_empty() {
            return Err(AppError::validation("training.folder must not be empty"));
        }
        if crate::context::is_generated_answer(folder) {
            return Err(AppError::validation(
                "training.folder must not be the folder generated answers are written to; \
                 captured answers are the candidate's own words and generated ones are not",
            ));
        }
        // An empty folder name would write every session's files loose in the
        // training directory, where the next release's own files will be; a
        // name with a separator or a `..` in it would write them outside the
        // data directory altogether, which is the one boundary this
        // application promises.
        let sessions_folder = self.training.sessions_folder.trim();
        if sessions_folder.is_empty() {
            return Err(AppError::validation(
                "training.sessions_folder must not be empty",
            ));
        }
        if sessions_folder.contains(['/', '\\']) || matches!(sessions_folder, "." | "..") {
            return Err(AppError::validation(
                "training.sessions_folder must be a single folder name inside the training \
                 directory, with no path separators",
            ));
        }
        self.training.readiness.validate()?;

        // A voice section is style, so a wrong value here cannot produce a
        // wrong claim — but it can produce a prompt with no examples in it, or
        // one that eats the evidence budget, and both fail silently.
        if self.voice.min_samples == 0 {
            return Err(AppError::validation("voice.min_samples must be at least 1"));
        }
        if self.voice.min_example_words == 0 {
            return Err(AppError::validation(
                "voice.min_example_words must be at least 1",
            ));
        }
        if self.voice.max_prompt_examples > VoiceConfig::MAX_PROMPT_EXAMPLES {
            return Err(AppError::validation(format!(
                "voice.max_prompt_examples must be at most {}",
                VoiceConfig::MAX_PROMPT_EXAMPLES
            )));
        }
        if !(0.0..=1.0).contains(&self.voice.harvest_confidence) {
            return Err(AppError::validation(
                "voice.harvest_confidence must be between 0.0 and 1.0",
            ));
        }
        if !(0.0..=1.0).contains(&self.voice.min_profile_confidence) {
            return Err(AppError::validation(
                "voice.min_profile_confidence must be between 0.0 and 1.0",
            ));
        }
        if self.voice.max_profile_chars == 0 || self.voice.max_example_chars == 0 {
            return Err(AppError::validation(
                "voice.max_profile_chars and voice.max_example_chars must be greater than 0",
            ));
        }
        // Drift compares a window of recent samples against the whole profile.
        // A window of one is a reading of the last answer, and a window of zero
        // divides by nothing — both would report a state rather than admitting
        // there is nothing to compare.
        if self.voice.drift_recent_samples < 2 {
            return Err(AppError::validation(
                "voice.drift_recent_samples must be at least 2",
            ));
        }
        if !(0.0..=1.0).contains(&self.voice.drift_minor_change)
            || !(0.0..=1.0).contains(&self.voice.drift_update_change)
        {
            return Err(AppError::validation(
                "voice.drift_minor_change and voice.drift_update_change must be between 0.0 and \
                 1.0",
            ));
        }
        if self.voice.drift_minor_change > self.voice.drift_update_change {
            return Err(AppError::validation(
                "voice.drift_minor_change must not exceed voice.drift_update_change",
            ));
        }

        // An overlay faded past this is unreadable over a video call, and a
        // locked click-through window at 0 opacity is invisible *and*
        // unclickable — an easy way to lose a window for good.
        for kind in OverlayKind::ALL {
            let slot = self.overlay.slot(*kind);
            if !(0.15..=1.0).contains(&slot.opacity) {
                return Err(AppError::validation(format!(
                    "overlay.{kind}.opacity must be between 0.15 and 1.0"
                )));
            }
        }

        self.live.validate()?;

        // Every role must resolve, otherwise a capability would fail mid-interview.
        for role in ModelRole::ALL {
            self.models.resolve(*role)?;
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// GPT-Live
// ---------------------------------------------------------------------------

string_enum! {
    /// Who writes into the answer box.
    AnswerEngineKind {
        /// Transcription, understanding, retrieval and a streamed text answer.
        /// Everything this application did before GPT-Live existed.
        Classic => "classic",
        /// A full-duplex GPT-Live session hears the interviewer directly and
        /// starts answering while the classic pipeline is still transcribing.
        /// Its spoken reply is shown as text; the audio is not played.
        GptLive => "gpt_live",
    }
}

string_enum! {
    /// Where GPT-Live sends work it cannot do in conversation.
    LiveDelegation {
        /// This application answers delegations itself, from the vault. The
        /// candidate's notes never leave the machine except as the few
        /// excerpts a delegation actually needed.
        Client => "client",
        /// OpenAI runs a hosted Responses model as the backend.
        Responses => "responses",
    }
}

string_enum! {
    /// Which of the application's own audio sources a GPT-Live agent speaks
    /// into during training.
    ///
    /// Fed in-process: the agent's voice becomes that source's frames, so
    /// transcription, understanding and the answer path hear it exactly as they
    /// would hear a person, with no loopback cable. While it feeds a source,
    /// that source's real capture is muted so the two never mix.
    AgentFeed {
        Nothing => "nothing",
        System => "system",
        Microphone => "microphone",
    }
}

impl AgentFeed {
    pub const fn source(self) -> Option<AudioSource> {
        match self {
            Self::Nothing => None,
            Self::System => Some(AudioSource::System),
            Self::Microphone => Some(AudioSource::Microphone),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveConfig {
    /// Who writes into the answer box. `classic` unless somebody chooses.
    pub answer_engine: AnswerEngineKind,
    /// The Live model, [`LIVE_MODEL`] by default.
    pub model: String,
    /// Agent 01's model. Empty uses `model`; a role can be pinned to another
    /// Live model to compare them without moving every session at once.
    pub interviewer_model: String,
    /// The answering side's model (Agent 02, the interview answerer and the
    /// avatar's spare). Empty uses `model`.
    pub answerer_model: String,
    /// How readily Agent 01 starts a reply during a pause. `low` lets the
    /// candidate think before the interviewer jumps in, like a calm human one.
    pub interviewer_eagerness: SpeechEagerness,
    /// How readily the answering side replies: `high`, because its whole point
    /// is the first words while the question is still ending.
    pub answerer_eagerness: SpeechEagerness,
    /// Short drill exchanges. Not read by a GPT-Live session yet (drills run on
    /// the classic path); kept here so the setting exists where the others are.
    pub drill_eagerness: SpeechEagerness,
    /// How GPT-Live sessions travel: WebRTC (media in the window, control over
    /// a sideband socket) or the WebSocket that carries everything. WebRTC
    /// falls back to the WebSocket by itself when the window cannot carry it.
    pub transport: LiveTransport,
    /// Standby (WebRTC only): the spare and the interview answerer go back to
    /// standby after this many seconds without a transcript, 5-60.
    pub standby_idle_s: u8,
    /// Superseded by `answerer_voice`: the interview answerer is Agent 02 and
    /// speaks with its voice. Kept so older configuration files still load.
    pub voice: String,
    pub delegation: LiveDelegation,
    /// Backend model for `responses` delegation.
    pub backend_model: String,
    /// Output silence after which an answer is considered finished.
    ///
    /// GPT-Live has no output-done event, so the end of an answer is inferred
    /// from its transcript going quiet. Short enough that the next question
    /// gets a fresh box; long enough that a breath mid-answer does not split it.
    pub answer_settle_ms: u64,
    /// Vault excerpts returned for one delegation.
    pub max_delegation_excerpts: usize,
    /// Grounding the answering agent: hybrid search is used if it is back
    /// within this; otherwise good keyword hits are used without waiting.
    pub grounding_target_ms: u64,
    /// Grounding never waits longer than this, even with nothing found yet.
    pub grounding_max_ms: u64,
    /// Training: the voice the simulated interviewer speaks with.
    pub interviewer_voice: String,
    /// Training: the role the simulated interviewer is hiring for.
    pub interview_role: String,
    /// Training: where the simulated interviewer is played, so the ordinary
    /// capture hears it as system audio. `None` keeps it in-process only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interviewer_output_device: Option<String>,
    /// Training: play the answering voice too.
    pub play_candidate: bool,
    /// Training: the voice of Agent 02, the separate GPT-Live answerer.
    pub answerer_voice: String,
    /// Training: where Agent 02 is played when `play_candidate` is on. `None`
    /// is the default output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answerer_output_device: Option<String>,
    /// Training: what Agent 01, the interviewer, says first, word for word.
    /// Empty lets it open however it likes.
    pub opening_line: String,
    /// Training: the source Agent 01 speaks into. System audio by default,
    /// because the interviewer is whoever the machine plays.
    pub agent01_feeds: AgentFeed,
    /// Training: the source Agent 02 speaks into. The microphone by default,
    /// because the candidate is whoever speaks into it.
    pub agent02_feeds: AgentFeed,
    /// The evidence gate, in hundredths: a note whose semantic score reaches
    /// this is a strong match and is shown first as the grounded answer.
    #[serde(default = "default_evidence_min_percent")]
    pub evidence_min_percent: u8,
    /// The four live switches, as last set. Read at start-up; a change during
    /// an interview applies from the next turn without a restart.
    #[serde(default)]
    pub switches: crate::session::workspace::LiveSwitches,
    /// The answer window's language switch: "auto" follows the question,
    /// "en" or "de" answers in that language.
    #[serde(default = "default_answer_language")]
    pub answer_language: String,
    /// Experimental: the live avatar Agent 02 can answer through in Practice.
    #[serde(default)]
    pub avatar: AvatarConfig,
}

/// Which renderer draws the live avatar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AvatarProvider {
    /// The built-in photo puppet: offline, free, no account.
    #[default]
    Photo,
    /// Simli's real-time API, on the person's own (free-plan) key.
    Simli,
    /// MuseTalk with the person's own face, on a worker wherever
    /// [`MusetalkHost`] says. Stored as `musetalk`; `worker` is the old name.
    #[serde(rename = "musetalk", alias = "worker")]
    Worker,
}

/// Where the MuseTalk worker runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MusetalkHost {
    /// A free Kaggle GPU, started by `tools/live-avatar-worker/kaggle`; its
    /// tunnel address arrives in the data folder by itself.
    #[default]
    Kaggle,
    /// A free Google Colab GPU; the notebook prints the address to paste.
    Colab,
    /// This PC (needs an NVIDIA GPU, or the CPU mock for testing).
    Local,
    /// Any other server or cloud GPU (RunPod, Vast.ai, Modal, …).
    Custom,
}

/// Experimental lip-sync enhancement parts for MuseTalk (see
/// docs/live-avatar-enhancement/spec.md). Only used while
/// [`AvatarConfig::enhance`] is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnhanceParts {
    /// MuseTalk's own full face decoder instead of the fast one (sharper; the
    /// worker drops it by itself when the GPUs cannot keep real time).
    pub sharp: bool,
    /// Skin and stubble texture from the real frame where the face matches.
    pub detail: bool,
    /// Sharper scaling, a light sharpening and a higher JPEG quality.
    pub crisp: bool,
    /// Less lip flicker between frames.
    pub smooth: bool,
}

impl Default for EnhanceParts {
    fn default() -> Self {
        // "sharp" stays off: MuseTalk's full decoder needs 263 % of real time
        // on Kaggle's T4 x2 (bench 2026-11-22); detail and crisp carry it.
        Self {
            sharp: false,
            detail: true,
            crisp: true,
            smooth: false,
        }
    }
}

/// Experimental live avatar settings. Nothing here is on by default: the
/// avatar only runs when Practice is started with "Agent 02 answers with live
/// avatar".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AvatarConfig {
    pub provider: AvatarProvider,
    /// The portrait the photo puppet animates. `None` draws a neutral face.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub photo_path: Option<String>,
    /// Simli face. Empty uses the default test face.
    pub simli_face_id: String,
    /// The worker's WebSocket URL for Colab and custom hosts, e.g. a
    /// `wss://….trycloudflare.com` tunnel to a notebook GPU.
    pub worker_url: String,
    /// Where MuseTalk runs.
    pub musetalk_host: MusetalkHost,
    /// The prepared MuseTalk avatar (the person's own face) to use.
    pub musetalk_avatar_id: String,
    /// The Kaggle notebook that runs the worker, `user/slug`. Shown only.
    pub kaggle_kernel: String,
    /// Also offer the avatar as a system camera ("JBWhisper Avatar").
    pub camera: bool,
    /// The longest the worker's video may take before GPT-Live's voice plays
    /// anyway. Normally the voice starts with the answer's first frame.
    pub worker_delay_ms: u32,
    /// Experimental: the MuseTalk lip-sync enhancement (off: the avatar runs
    /// exactly as without it). Switched live, from the Live Avatar tab or the
    /// avatar window.
    pub enhance: bool,
    /// Which parts the enhancement uses.
    pub enhance_parts: EnhanceParts,
    /// Experimental (MuseTalk, Training): Agent 02's answers are spoken in the
    /// person's own voice - the answer model's text, voiced from their own
    /// recordings (never GPT-Live audio), lip-synced by MuseTalk. GPT-Live's
    /// Agent 02 stays quiet. Off: Agent 02 is GPT-Live, exactly as before.
    pub own_voice: bool,
    /// Experimental own cloud GPU: the vast.ai instance JBWhisper starts when
    /// it opens and stops (never destroys) when it closes. Used with the
    /// "own server" host; empty: a plain own server.
    pub cloud_instance: String,
    /// The private relay topic the instance posts its worker address to.
    pub cloud_relay: String,
    /// The audio-file test (Start dialog, "Test with recorded questions"):
    /// the interviewer's questions, one each, spoken by the Windows voices.
    pub test_questions: Vec<String>,
    /// Seconds of silence after each test question (the interviewer waits).
    pub test_pause_secs: u32,
}

impl Default for AvatarConfig {
    fn default() -> Self {
        Self {
            provider: AvatarProvider::Photo,
            photo_path: None,
            simli_face_id: crate::avatar::SIMLI_DEFAULT_FACE.into(),
            worker_url: String::new(),
            musetalk_host: MusetalkHost::Kaggle,
            musetalk_avatar_id: "me".into(),
            kaggle_kernel: String::new(),
            camera: false,
            worker_delay_ms: 1500,
            enhance: false,
            enhance_parts: EnhanceParts::default(),
            own_voice: false,
            cloud_instance: String::new(),
            cloud_relay: String::new(),
            test_questions: crate::live::audio_test::default_questions(),
            test_pause_secs: 30,
        }
    }
}

const fn default_evidence_min_percent() -> u8 {
    45
}

fn default_answer_language() -> String {
    "auto".to_owned()
}

impl LiveConfig {
    /// The evidence gate as a score.
    pub fn evidence_min_score(&self) -> f64 {
        f64::from(self.evidence_min_percent) / 100.0
    }

    /// Agent 01's Live model.
    pub fn interviewer_model(&self) -> &str {
        non_empty_or(&self.interviewer_model, &self.model)
    }

    /// The answering side's Live model.
    pub fn answerer_model(&self) -> &str {
        non_empty_or(&self.answerer_model, &self.model)
    }
}

fn non_empty_or<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.trim().is_empty() {
        fallback.trim()
    } else {
        value.trim()
    }
}

/// The GPT-Live model this build is written for. The one place it is named.
pub const LIVE_MODEL: &str = "gpt-live-1.2";

/// Earlier GPT-Live models a saved configuration may still name. They are
/// moved to [`LIVE_MODEL`] by the settings migration: the prompts are written
/// for 1.2 (no `<|SpawnThinking|>`), so an old model would misread them.
pub const RETIRED_LIVE_MODELS: &[&str] = &["gpt-live-1", "gpt-live-1.1"];

/// How readily GPT-Live starts a reply during a pause (`speech_eagerness`).
/// Fixed at session start; changing it needs a new session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpeechEagerness {
    Low,
    #[default]
    Medium,
    High,
}

impl SpeechEagerness {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Tolerant reading of the value a server echoes back.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// How a GPT-Live session travels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LiveTransport {
    /// Media in the window's `RTCPeerConnection`, control over a sideband
    /// WebSocket. Needed for video and standby.
    #[default]
    WebRtc,
    /// Everything on one WebSocket: audio as base64 PCM. Audio only. The
    /// fallback, and what the mock-server tests speak.
    WebSocket,
}

impl LiveTransport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebRtc => "webrtc",
            Self::WebSocket => "websocket",
        }
    }
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            answer_engine: AnswerEngineKind::Classic,
            model: LIVE_MODEL.into(),
            interviewer_model: String::new(),
            answerer_model: String::new(),
            interviewer_eagerness: SpeechEagerness::Low,
            answerer_eagerness: SpeechEagerness::High,
            drill_eagerness: SpeechEagerness::High,
            transport: LiveTransport::WebRtc,
            standby_idle_s: 20,
            voice: "marin".into(),
            delegation: LiveDelegation::Client,
            backend_model: "gpt-5.6-luna".into(),
            answer_settle_ms: 900,
            max_delegation_excerpts: 4,
            grounding_target_ms: 300,
            grounding_max_ms: 900,
            interviewer_voice: "meridian".into(),
            interview_role: "Senior software engineer".into(),
            interviewer_output_device: None,
            play_candidate: false,
            answerer_voice: "marin".into(),
            answerer_output_device: None,
            opening_line: "Hello, how are you doing?".into(),
            agent01_feeds: AgentFeed::System,
            agent02_feeds: AgentFeed::Microphone,
            evidence_min_percent: default_evidence_min_percent(),
            switches: crate::session::workspace::LiveSwitches::default(),
            answer_language: default_answer_language(),
            avatar: AvatarConfig::default(),
        }
    }
}

impl LiveConfig {
    pub fn validate(&self) -> Result<()> {
        if self.model.trim().is_empty() {
            return Err(AppError::validation("live.model must name a JB-Live model"));
        }
        if self.voice.trim().is_empty()
            || self.interviewer_voice.trim().is_empty()
            || self.answerer_voice.trim().is_empty()
        {
            return Err(AppError::validation(
                "live.voice, live.interviewer_voice and live.answerer_voice must name a voice",
            ));
        }
        if self.agent01_feeds != AgentFeed::Nothing && self.agent01_feeds == self.agent02_feeds {
            return Err(AppError::validation(
                "Agent 01 and Agent 02 cannot speak into the same source",
            ));
        }
        if self.opening_line.chars().count() > 300 {
            return Err(AppError::validation(
                "live.opening_line must be at most 300 characters",
            ));
        }
        if self.delegation == LiveDelegation::Responses && self.backend_model.trim().is_empty() {
            return Err(AppError::validation(
                "live.backend_model is required for responses delegation",
            ));
        }
        if !(200..=10_000).contains(&self.answer_settle_ms) {
            return Err(AppError::validation(
                "live.answer_settle_ms must be between 200 and 10000",
            ));
        }
        if !(50..=2_000).contains(&self.grounding_target_ms)
            || !(self.grounding_target_ms..=5_000).contains(&self.grounding_max_ms)
        {
            return Err(AppError::validation(
                "live.grounding_target_ms must be 50-2000 and live.grounding_max_ms between it \
                 and 5000",
            ));
        }
        if self.max_delegation_excerpts == 0 || self.max_delegation_excerpts > 16 {
            return Err(AppError::validation(
                "live.max_delegation_excerpts must be between 1 and 16",
            ));
        }
        // OpenAI's documented range for `idle_timeout_s`.
        if !(5..=60).contains(&self.standby_idle_s) {
            return Err(AppError::validation(
                "live.standby_idle_s must be between 5 and 60",
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultConfig {
    pub id: String,
    pub name: String,
    pub environment: String,
    pub attachment_dir: PathBuf,
    pub index_path: Option<PathBuf>,
    pub embedding_model_version: String,
    /// Root of the Obsidian vault. `None` until the user selects one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub include_globs: Vec<String>,
    pub exclude_globs: Vec<String>,
    /// Files larger than this are skipped by the indexer.
    pub max_file_bytes: u64,
    /// Where embeddings come from.
    ///
    /// This is the one place vault content leaves the machine; see
    /// `vault/embed.rs`. Semantic search is simply unavailable when the
    /// provider has no credential, and keyword search carries on.
    pub embedding_provider: Provider,
    pub embedding_model: String,
}

impl VaultConfig {
    pub fn effective_id(&self) -> Result<String> {
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| AppError::validation("no vault configured"))?;
        let canonical = std::fs::canonicalize(path).map_err(|source| AppError::io(path, source))?;
        if !self.id.is_empty() {
            if !self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(AppError::validation(
                    "vault id must contain only letters, digits, hyphens or underscores",
                ));
            }
            return Ok(self.id.clone());
        }
        Ok(format!(
            "vault_{}",
            &blake3::hash(canonical.to_string_lossy().as_bytes()).to_hex()[..24]
        ))
    }
}

impl Default for VaultConfig {
    fn default() -> Self {
        Self {
            path: None,
            id: String::new(),
            name: "Test vault".into(),
            environment: "test".into(),
            attachment_dir: PathBuf::from("attachments"),
            index_path: None,
            embedding_model_version: "provider-managed".into(),
            include_globs: vec!["**/*.md".into()],
            exclude_globs: vec![
                ".obsidian/**".into(),
                ".trash/**".into(),
                "**/node_modules/**".into(),
            ],
            max_file_bytes: 2 * 1024 * 1024,
            embedding_provider: Provider::OpenAi,
            embedding_model: "text-embedding-3-small".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Windows output device captured through WASAPI loopback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub microphone_device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aux_device: Option<String>,
    pub capture_system: bool,
    pub capture_microphone: bool,
    pub capture_aux: bool,
    /// Which capture source carries the questions being answered.
    ///
    /// System audio during a real interview: it is whatever the machine is
    /// playing, which is the person on the call. Nothing else can be, because
    /// the microphone is the candidate and answering the candidate would mean
    /// answering their own answers.
    ///
    /// Moving it to the microphone is practice mode — rehearsing against your
    /// own vault with nobody on the other end. It is deliberately the same
    /// setting rather than a separate flag: there is one question source, and
    /// two ways of naming it would eventually disagree.
    ///
    /// `None` means nobody has chosen, and practice mode is then free to move
    /// it to the microphone. `Some(_)` is a decision and is never overridden --
    /// which is what the interview-mode dialog has always promised and, until
    /// this became an `Option`, did not do. There was no way to tell a
    /// deliberate `system` from the default `system`, so choosing the source an
    /// interviewer actually arrives on was silently undone the moment a
    /// practice session started, and the candidate's own microphone was treated
    /// as the interviewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions_from: Option<AudioSource>,
    /// Everything is resampled to this before transcription.
    pub target_sample_rate: u32,
    pub frame_ms: u32,
    pub ring_buffer_ms: u32,
    pub vad: VadConfig,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            system_device: None,
            microphone_device: None,
            aux_device: None,
            capture_system: true,
            capture_microphone: true,
            capture_aux: false,
            // Unchosen. `questions_for` resolves it, and a fresh install gets
            // system audio unless practice mode says otherwise.
            questions_from: None,
            target_sample_rate: 16_000,
            frame_ms: 20,
            ring_buffer_ms: 4_000,
            vad: VadConfig::default(),
        }
    }
}

/// Voice activity detection. Signal processing only — it may say *whether*
/// somebody is speaking and never *what it means*.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VadBackendKind {
    Energy,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VadConfig {
    pub enabled: bool,
    pub backend: VadBackendKind,
    pub speech_threshold_dbfs: f32,
    pub silence_threshold_dbfs: f32,
    pub min_speech_ms: u32,
    pub hangover_ms: u32,
    pub pre_roll_ms: u32,
    pub max_span_ms: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            backend: VadBackendKind::Energy,
            speech_threshold_dbfs: -38.0,
            silence_threshold_dbfs: -45.0,
            min_speech_ms: 120,
            hangover_ms: 420,
            pre_roll_ms: 240,
            max_span_ms: 8_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscriptionConfig {
    /// BCP-47 hint. `None` lets the provider detect, which is what a
    /// multilingual interview wants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Domain vocabulary — company names, frameworks, acronyms — that the
    /// provider would otherwise mishear.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Silence the provider treats as the end of an utterance.
    pub silence_duration_ms: u32,
    /// Audio batched per upload. Smaller is lower latency and more messages.
    pub batch_ms: u32,
    pub max_reconnect_backoff_ms: u64,
}

impl Default for TranscriptionConfig {
    fn default() -> Self {
        Self {
            language: None,
            prompt: None,
            silence_duration_ms: 500,
            // Five 20 ms frames. Well inside the latency budget, and a fifth of
            // the WebSocket messages that per-frame uploads would cost.
            batch_ms: 100,
            max_reconnect_backoff_ms: 8_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelsConfig {
    pub active_profile: QualityProfile,
    pub best: RoleMap,
    pub balanced: RoleMap,
    pub fast: RoleMap,
    /// Applied on top of the active profile, per role.
    pub overrides: RoleMap,
}

impl ModelsConfig {
    /// Resolve the model for a capability: override first, then active profile.
    pub fn resolve(&self, role: ModelRole) -> Result<&ModelRoleConfig> {
        if let Some(config) = self.overrides.get(&role) {
            return Ok(config);
        }
        self.profile(self.active_profile).get(&role).ok_or_else(|| {
            AppError::validation(format!(
                "profile `{}` has no model for role `{role}`",
                self.active_profile
            ))
        })
    }

    pub fn profile(&self, profile: QualityProfile) -> &RoleMap {
        match profile {
            QualityProfile::Best => &self.best,
            QualityProfile::Balanced => &self.balanced,
            QualityProfile::Fast => &self.fast,
        }
    }

    fn profile_mut(&mut self, profile: QualityProfile) -> &mut RoleMap {
        match profile {
            QualityProfile::Best => &mut self.best,
            QualityProfile::Balanced => &mut self.balanced,
            QualityProfile::Fast => &mut self.fast,
        }
    }

    fn fill_missing_roles_from_defaults(&mut self) -> Vec<String> {
        let defaults = Self::default();
        let mut changes = Vec::new();

        for profile in QualityProfile::ALL {
            for role in ModelRole::ALL {
                if self.profile(*profile).contains_key(role) {
                    continue;
                }
                let Some(route) = defaults.profile(*profile).get(role).cloned() else {
                    continue;
                };
                self.profile_mut(*profile).insert(*role, route);
                changes.push(format!(
                    "added missing models.{profile}.{role} from the shipped defaults"
                ));
            }
        }

        changes
    }
}

impl Default for ModelsConfig {
    fn default() -> Self {
        Self {
            active_profile: QualityProfile::Balanced,
            best: defaults::best_profile(),
            balanced: defaults::balanced_profile(),
            fast: defaults::fast_profile(),
            overrides: RoleMap::new(),
        }
    }
}

/// Resource limits for the agentic retrieval loop. These constrain cost and
/// latency; they never make a semantic decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetrievalConfig {
    pub max_tool_calls: u8,
    pub max_raw_chunks: usize,
    pub max_final_chunks: usize,
    pub evidence_token_budget: usize,
    pub fts_candidates: usize,
    pub vector_candidates: usize,
    /// Reciprocal rank fusion constant.
    pub rrf_k: u32,
    pub tool_timeout_ms: u64,
    pub answer_time_budget_ms: u64,
}

/// The three waits a run is allowed to spend, in milliseconds.
///
/// Every field here changes something that actually happens: the first bounds
/// how long a completed question waits for preparation that started while it
/// was forming, the second when unfinished specialists are abandoned and
/// synthesis proceeds on what returned, and the third when the run is given up
/// on entirely. A setting that did not move one of those would be a dial
/// connected to nothing, which is worse than no dial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LatencyConfig {
    pub preparation_bound_ms: u64,
    pub ttft_target_ms: u64,
    pub hard_run_deadline_ms: u64,
    /// The same two budgets, for an answer coming from this machine.
    ///
    /// A local model is not a slower hosted model; it has a different shape.
    /// A frontier provider runs prefill on hardware built for it and starts
    /// streaming in a few hundred milliseconds. A small model on an integrated
    /// GPU spends most of its wall clock *before the first token*, reading the
    /// prompt — and then generates at a rate that is perfectly usable.
    ///
    /// Measured on this machine — Lizard running llama-3.2-1b-q8 on an Intel
    /// Iris Xe — and the two measurements disagree in a way that matters:
    ///
    /// * **cold**, the first request after `serve` starts: 24.6s to first
    ///   token;
    /// * **warm**, a 979-token prompt: 0.10s to first token, then ~10 tokens a
    ///   second — 91 tokens in 9.3s.
    ///
    /// So the warm path is not slow; prefill is fast once the weights are
    /// resident. Two things still overrun the hosted budget. The cold start
    /// exceeds 15s on its own, and it lands on the *first answer of an
    /// interview* — the worst moment to spend it. And at ten tokens a second a
    /// full spoken answer of 150 tokens takes 15s of generation alone, so even
    /// warm the hosted deadline is a coin flip on answer length.
    ///
    /// That is what "Answer generation exceeded the 15 second deadline" was
    /// reporting: not a stall, but a budget written for hardware that prefills
    /// in a data centre.
    ///
    /// Applied only when the answer role actually resolves to a local
    /// provider. A hosted answer that takes 24 seconds *is* broken, and giving
    /// it this budget would hide a real fault behind a number chosen for a
    /// different one.
    pub local_ttft_target_ms: u64,
    pub local_hard_run_deadline_ms: u64,
}

impl Default for LatencyConfig {
    fn default() -> Self {
        Self {
            preparation_bound_ms: 1_500,
            // Four seconds could not fit a grounded answer, and quietly chose
            // the ungrounded one instead. Measured on a question the vault
            // covered: the planner returned at 1.5s, the search and the
            // evidence judge needed roughly two more, and the deadline fired
            // first — "retrieval outran the first-token deadline", every time,
            // so the candidate's own notes never reached an answer.
            //
            // The budget is meant to stop a run wandering, not to decide
            // between fast and grounded. For this application that trade only
            // has one right answer: a second of extra wait buys the difference
            // between a textbook reply and the candidate's own experience.
            ttft_target_ms: 7_000,
            hard_run_deadline_ms: 15_000,
            // Past the slowest cold start measured here — 50.6s, gemma-4-e2b on
            // an integrated GPU — with room for a larger model. Warm runs reach
            // first token in about a second and never approach it.
            //
            // This bounds retrieval rather than the run, so a generous value
            // costs nothing: a vault search finishes in well under a second and
            // never spends the budget it is given.
            local_ttft_target_ms: 90_000,
            // The worst measured case with room to spare. gemma-4-e2b cold:
            // 50.6s to first token and 4.2 tokens a second, so a 300-token
            // answer is about 122s. Warm it is 72s, and most answers are
            // shorter than that.
            //
            // Sessions pre-warm the model at Start, so the cold path should be
            // paid before the first question rather than during it — this
            // covers the case where that did not happen or did not finish.
            //
            // Long, and deliberately finite. A run that reaches this is stuck
            // rather than thinking, and somebody mid-interview needs to be told
            // that rather than left watching a cursor.
            local_hard_run_deadline_ms: 180_000,
        }
    }
}

impl ModelsConfig {
    /// Whether an answer would be generated on this machine.
    ///
    /// The union of the roles that can produce one, not just `InterviewAnswer`.
    /// Escalation picks between the answer, deep-reasoning and coding roles
    /// *after* the run has started and its deadlines are already fixed, so the
    /// question has to be answered before it is known which of the three will
    /// run.
    ///
    /// Erring towards "local" is the safe direction here. The only cost is that
    /// a stuck hosted run on a mixed configuration waits longer before being
    /// given up on; the cost the other way is every local answer dying at a
    /// deadline written for a data centre.
    #[must_use]
    pub fn answer_path_is_local(&self) -> bool {
        [
            ModelRole::InterviewAnswer,
            ModelRole::DeepReasoning,
            ModelRole::Coding,
        ]
        .iter()
        .filter_map(|role| self.resolve(*role).ok())
        .any(|resolved| resolved.provider.is_local())
    }
}

impl LatencyConfig {
    /// The budgets for an answer coming from `local`.
    ///
    /// One function so the choice cannot be made differently in two places, and
    /// so the deadline a run was killed by is the same number the message
    /// quotes.
    #[must_use]
    pub const fn for_locality(&self, local: bool) -> (u64, u64) {
        if local {
            (self.local_ttft_target_ms, self.local_hard_run_deadline_ms)
        } else {
            (self.ttft_target_ms, self.hard_run_deadline_ms)
        }
    }
}

/// Resource and rollout policy for dynamic answer specialists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentOrchestrationConfig {
    pub enabled: bool,
    pub mode: OrchestrationMode,
    /// Application-enforced ceiling for explicit specialists. Hosted mode also
    /// receives this as a concurrency setting, which is not a total-agent cap.
    pub max_specialists: u8,
    /// Separate experimental gate. Selecting hosted mode without this flag
    /// safely uses bounded fan-out.
    pub hosted_multi_agent_beta: bool,
}

impl AgentOrchestrationConfig {
    pub const MAX_SPECIALISTS: u8 = 3;
}

impl Default for AgentOrchestrationConfig {
    fn default() -> Self {
        Self {
            // Rollout is opt-in until Phase 7 gates pass.
            enabled: false,
            mode: OrchestrationMode::BoundedFanout,
            max_specialists: Self::MAX_SPECIALISTS,
            hosted_multi_agent_beta: false,
        }
    }
}

impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            max_tool_calls: 4,
            max_raw_chunks: 60,
            max_final_chunks: 8,
            evidence_token_budget: 2_400,
            fts_candidates: 30,
            vector_candidates: 30,
            rrf_k: 60,
            tool_timeout_ms: 4_000,
            answer_time_budget_ms: 25_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacyConfig {
    /// Record what each outbound request contained, for the inspector UI.
    pub outbound_inspector: bool,
    /// Include the full payload in the inspector. Off by default: payloads
    /// contain interview content.
    pub log_outbound_payloads: bool,
    pub redact_secrets: bool,
    pub allow_screen_capture: bool,
    pub allow_vault_access: bool,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            outbound_inspector: true,
            log_outbound_payloads: false,
            redact_secrets: true,
            allow_screen_capture: true,
            allow_vault_access: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingConfig {
    pub enabled: bool,
    pub record_system_audio: bool,
    pub record_microphone: bool,
    pub record_screen: bool,
    pub segment_seconds: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_dir: Option<PathBuf>,
    /// Segments are never removed without asking.
    pub confirm_before_cleanup: bool,
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            record_system_audio: true,
            record_microphone: true,
            record_screen: false,
            segment_seconds: 60,
            output_dir: None,
            confirm_before_cleanup: true,
        }
    }
}

/// Training Mode: capturing what the candidate actually said.
///
/// Every default here is chosen so that leaving this section alone is safe. The
/// feature being enabled only means the tab exists; nothing is captured until a
/// training session is started, and nothing reaches the vault without either
/// crossing the confidence threshold or being approved by hand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrainingConfig {
    pub enabled: bool,
    /// At or above this, a pair is filed without review.
    ///
    /// Below it, the pair waits in the review queue. The brief's rule is that an
    /// uncertain pairing is shown to a person rather than silently saved as
    /// knowledge, so this is a gate on automation, never on capture.
    pub auto_save_confidence: f64,
    /// Microphone silence that closes an answer.
    ///
    /// Long enough to survive the pause somebody leaves mid-sentence — which is
    /// exactly what local VAD reports as silence — and short enough to close
    /// before the next question arrives.
    pub answer_settle_ms: u64,
    /// Shorter answers than this are never filed automatically.
    ///
    /// "Yes", "that's right" and "mm" are real transcript segments and useless
    /// as trained knowledge.
    pub min_answer_words: usize,
    /// How sure we have to be of *who spoke* before a capture may be kept.
    ///
    /// Specification §17's first quality gate. Distinct from
    /// [`Self::auto_save_confidence`], which is about the question and the
    /// answer belonging together: a perfectly paired exchange spoken by the
    /// interviewer is not this candidate's knowledge and is not their voice.
    ///
    /// In every live mode the attribution is certain, because it comes from
    /// the microphone channel rather than from any reading of the words. A
    /// harvested transcript carries a model's confidence instead, and a
    /// reviewer saying who spoke takes it back to certain — which is what
    /// makes "please review the speaker before saving it" an instruction that
    /// leads somewhere.
    pub min_speaker_confidence: f64,
    /// A single answer turn is closed after this however it is going.
    pub max_answer_ms: u64,
    /// The vault folder trained answers are written into.
    ///
    /// Configurable because it is somebody's vault, but it must never collide
    /// with the folder generated answers use — `validate` refuses that.
    pub folder: String,
    /// Rank a matching trained answer above an equally-scoring ordinary note.
    pub prefer_trained_answers: bool,
    /// Whether a captured answer may be written to the vault at all.
    ///
    /// The trainer's factual-evidence switch. On by default, because capturing
    /// what somebody actually said is what the mode is for; off is for the
    /// session that is about voice and nothing else. It gates the kinds that
    /// *could* be evidence and cannot promote the ones that never can — see
    /// [`crate::training::kinds::evidence_eligible`].
    pub capture_evidence: bool,
    /// Whether a warm-up answer counts as evidence.
    ///
    /// Specification §7 step 2: a warm-up exists to settle the microphone and
    /// the speaker, so its content is excluded by default and still teaches
    /// voice.
    pub warm_up_is_evidence: bool,
    /// Whether the audio of a training session is kept on disk.
    ///
    /// Off by default, and specification §11.3 and acceptance criterion 16 both
    /// require that it stays off until somebody chooses otherwise. With it off
    /// no `audio/` directory is created at all, so "was anything recorded" is
    /// answerable by looking rather than by trusting a flag.
    pub retain_raw_audio: bool,
    /// Days a training session is kept before it may be removed. `0` keeps
    /// everything, which is the default: this is somebody's own speech, and an
    /// upgrade must never be the reason it disappeared.
    pub session_retention_days: u32,
    /// The folder under `<data_dir>/training` that sessions are written to.
    ///
    /// Configurable for the same reason the vault folder is — it is the user's
    /// data directory — and validated non-empty, because an empty name would
    /// write a session's files directly into the training directory beside
    /// whatever else lives there.
    pub sessions_folder: String,
    /// How many questions of a guided session are warm-ups.
    ///
    /// Specification §7 step 2 asks for "one or two low-pressure questions",
    /// and one is enough for the thing they are actually for: the microphone
    /// level, the speaking rate and the transcription confidence are all
    /// baselined by the first answer, and the second warm-up costs a real
    /// question. Configurable because a nervous candidate may want two.
    pub warm_up_questions: usize,
    /// How readiness is computed from what has been captured.
    pub readiness: ReadinessConfig,
}

impl Default for TrainingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_save_confidence: 0.75,
            answer_settle_ms: 2_500,
            min_answer_words: 8,
            // Below the auto-save threshold on purpose. A harvested exchange
            // confident enough to file on its own is already well above this;
            // what this refuses is the reading that was a coin toss, and the
            // remedy for one of those is a person, not a lower number.
            min_speaker_confidence: 0.6,
            max_answer_ms: 180_000,
            folder: crate::context::TRAINED_ANSWERS_FOLDER.to_owned(),
            prefer_trained_answers: true,
            capture_evidence: true,
            warm_up_is_evidence: false,
            retain_raw_audio: false,
            session_retention_days: 0,
            sessions_folder: "sessions".to_owned(),
            warm_up_questions: 1,
            readiness: ReadinessConfig::default(),
        }
    }
}

/// What "ready" means for one interview category.
///
/// Design decision D3 and specification §6. Readiness is the product of five
/// factors, each in `0..=1`:
///
/// ```text
/// readiness = coverage × quality × consistency × confidence × recency
/// ```
///
/// A product rather than a weighted sum, deliberately: these are conditions
/// rather than contributions, and eight excellent answers all given a year ago
/// are not two-thirds ready. Every number below is a threshold or a target that
/// somebody could reasonably disagree with, which is why none of them is
/// written into the arithmetic — see [`crate::training::readiness`].
///
/// None of this is a model call. It is counting, averaging and one decay curve
/// over measurements that already exist, so it costs nothing and returns the
/// same answer twice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadinessConfig {
    /// Usable answers a category needs before its coverage factor reaches 1.
    ///
    /// Specification §13 phase C asks for two to four answers per category and
    /// twenty to thirty overall; six is the point past which another answer in
    /// the same category teaches less than the first answer in an untouched
    /// one.
    pub target_samples: usize,
    /// Words an answer needs before its length stops holding quality down.
    pub target_answer_words: usize,
    /// Capture confidence an answer needs before it stops holding quality down.
    pub min_confidence: f64,
    /// How much of the quality factor is answer length, and how much is how
    /// sure we were of the capture. Normalised, so only their ratio matters.
    pub length_weight: f32,
    /// The other half of quality. See [`Self::length_weight`].
    pub confidence_weight: f32,
    /// Days after which a category's recency factor has halved.
    pub recency_half_life_days: f32,
    /// Recency below which a category is called stale.
    ///
    /// With the default half-life this is a month without training the
    /// category, which is roughly when somebody's answers to it stop matching
    /// what they would say today.
    pub stale_below: f32,
    /// Distinct questions a category's answers must cover, as a fraction of
    /// the answers themselves.
    ///
    /// Specification §7 step 3: ten near-identical questions are worth less
    /// than three varied ones, and without this the sample count alone would
    /// reward asking the same thing again.
    pub min_distinct_ratio: f32,

    /// Readiness at which a category stops being untrained.
    pub starting_at: f32,
    pub basic_at: f32,
    pub usable_at: f32,
    pub strong_at: f32,
    pub well_calibrated_at: f32,

    /// The most answers `suggested_questions` will ever ask for.
    ///
    /// A category that cannot reach the next level however many answers are
    /// added — because its consistency or its confidence is what is holding it
    /// back — reports this rather than a number that would not work.
    pub max_suggested_questions: usize,
    /// Categories in one training plan. Specification §9.1 shows four.
    pub max_plan_items: usize,
    /// Questions one plan item may ask for.
    pub max_plan_questions: usize,
    /// How far a stale category is pulled up the plan.
    pub stale_priority_lift: f32,
    /// How far a category the target role cares about is pulled up the plan.
    ///
    /// Below [`Self::stale_priority_lift`] on purpose: a role makes a category
    /// worth training sooner, and staleness makes it worth training *again*,
    /// which is the more perishable of the two.
    pub role_priority_lift: f32,
    /// How long one question takes when nothing has been measured yet.
    ///
    /// Used only until the voice profile has a pace: an estimate built from
    /// somebody's own answer durations is worth more than any constant here.
    pub default_answer_seconds: u32,
}

impl Default for ReadinessConfig {
    fn default() -> Self {
        Self {
            target_samples: 6,
            target_answer_words: 60,
            min_confidence: 0.70,
            length_weight: 0.5,
            confidence_weight: 0.5,
            recency_half_life_days: 30.0,
            stale_below: 0.5,
            min_distinct_ratio: 0.75,
            starting_at: 0.05,
            basic_at: 0.20,
            usable_at: 0.40,
            strong_at: 0.60,
            well_calibrated_at: 0.80,
            max_suggested_questions: 20,
            max_plan_items: 4,
            max_plan_questions: 4,
            stale_priority_lift: 0.25,
            role_priority_lift: 0.15,
            default_answer_seconds: 90,
        }
    }
}

impl ReadinessConfig {
    /// The level thresholds, lowest first.
    ///
    /// One list rather than five fields read separately, because the ordering
    /// between them is the whole of what makes them a ladder.
    pub const fn thresholds(&self) -> [f32; 5] {
        [
            self.starting_at,
            self.basic_at,
            self.usable_at,
            self.strong_at,
            self.well_calibrated_at,
        ]
    }

    /// Refuse a section whose numbers cannot mean what they say.
    ///
    /// Every check here is one that would otherwise fail silently rather than
    /// loudly: a zero target divides, a ladder out of order makes a category
    /// jump two levels at once, and two zero weights make the quality factor a
    /// division by nothing — none of which is visible in a percentage.
    pub fn validate(&self) -> Result<()> {
        if self.target_samples == 0 || self.target_answer_words == 0 {
            return Err(AppError::validation(
                "training.readiness.target_samples and target_answer_words must be greater than 0",
            ));
        }
        if !(0.0..=1.0).contains(&self.min_confidence) {
            return Err(AppError::validation(
                "training.readiness.min_confidence must be between 0.0 and 1.0",
            ));
        }
        for (name, value) in [
            ("length_weight", self.length_weight),
            ("confidence_weight", self.confidence_weight),
            ("stale_priority_lift", self.stale_priority_lift),
            ("role_priority_lift", self.role_priority_lift),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(AppError::validation(format!(
                    "training.readiness.{name} must be a number at or above 0.0"
                )));
            }
        }
        if self.length_weight + self.confidence_weight <= 0.0 {
            return Err(AppError::validation(
                "training.readiness.length_weight and confidence_weight cannot both be 0.0; the \
                 quality factor would have nothing to measure",
            ));
        }
        if !self.recency_half_life_days.is_finite() || self.recency_half_life_days <= 0.0 {
            return Err(AppError::validation(
                "training.readiness.recency_half_life_days must be greater than 0.0",
            ));
        }
        for (name, value) in [
            ("stale_below", self.stale_below),
            ("min_distinct_ratio", self.min_distinct_ratio),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(AppError::validation(format!(
                    "training.readiness.{name} must be between 0.0 and 1.0"
                )));
            }
        }
        // The ladder. Strictly increasing, inside the unit interval, and
        // starting above zero — a category with nothing in it scores exactly
        // 0.0, and must read as not trained rather than as the first rung.
        let thresholds = self.thresholds();
        if thresholds[0] <= 0.0 {
            return Err(AppError::validation(
                "training.readiness.starting_at must be greater than 0.0, or a category with no \
                 samples would not read as untrained",
            ));
        }
        for window in thresholds.windows(2) {
            let [lower, higher] = window else {
                unreachable!("windows(2) yields pairs")
            };
            if !lower.is_finite() || !higher.is_finite() || lower >= higher || *higher > 1.0 {
                return Err(AppError::validation(
                    "training.readiness thresholds must increase strictly from starting_at to \
                     well_calibrated_at and stay at or below 1.0",
                ));
            }
        }
        if self.max_suggested_questions == 0
            || self.max_plan_items == 0
            || self.max_plan_questions == 0
        {
            return Err(AppError::validation(
                "training.readiness.max_suggested_questions, max_plan_items and \
                 max_plan_questions must be greater than 0",
            ));
        }
        if self.default_answer_seconds == 0 {
            return Err(AppError::validation(
                "training.readiness.default_answer_seconds must be greater than 0",
            ));
        }
        Ok(())
    }
}

/// The Candidate Voice Profile.
///
/// Every default here is chosen so that leaving the section alone changes
/// nothing about how answers read. The feature being enabled means a profile
/// may be *learned*; it is only applied once `answer_voice` selects it, and
/// until a profile clears `min_samples` and `min_profile_confidence` the
/// selection offered is Neutral — which is exactly the behaviour the answer
/// path had before this section existed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    pub enabled: bool,
    /// Usable samples before My Voice may be offered as the default.
    pub min_samples: usize,
    /// The hard cap on style examples in one request.
    ///
    /// A cap rather than a target: examples are the expensive part of the voice
    /// section, and three of the right ones beat eight of the nearest ones.
    pub max_prompt_examples: usize,
    /// Shorter answers than this show no shape and are not kept as samples.
    pub min_example_words: usize,
    /// How sure the harvester must be that a transcript exchange was paired
    /// correctly before its answer may teach anything about voice.
    pub harvest_confidence: f64,
    /// New samples that trigger a rebuild.
    ///
    /// Rebuilding on every sample would derive the profile twenty times during
    /// one training session for twenty near-identical results.
    pub profile_rebuild_after_new_samples: usize,
    /// Characters the rendered characteristics may occupy.
    pub max_profile_chars: usize,
    /// Characters one rendered style example may occupy.
    pub max_example_chars: usize,
    /// Confidence a profile needs before My Voice is offered as the default.
    ///
    /// Not in the specification's configuration sketch, and required by what it
    /// asks for: section 19 gates the default on "a minimum profile
    /// confidence/sample threshold", and `min_samples` is only half of that.
    pub min_profile_confidence: f32,
    /// The voice answers are generated in.
    ///
    /// `None` means nobody has chosen, so the store decides from the profile —
    /// which is Neutral until the thresholds above are met.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer_voice: Option<crate::voice::AnswerVoice>,
    /// How long an answer should be, when the candidate wants to overrule what
    /// was measured.
    ///
    /// Defaults to the measurement. Section 18 puts an explicit setting above
    /// voice style, and this is the one place the two can actually disagree.
    #[serde(default)]
    pub answer_length: crate::voice::AnswerLength,
    /// How many of the newest samples [`crate::voice::drift`] measures.
    ///
    /// Also the floor: fewer than this many recent samples is
    /// `insufficient_recent_data` rather than a reading, because a comparison
    /// over two answers describes the last two questions rather than the
    /// speaker. Five is roughly one training sitting, which is the smallest
    /// unit of "recently" that means anything here.
    pub drift_recent_samples: usize,
    /// A change on any one axis at or past this is worth mentioning.
    pub drift_minor_change: f32,
    /// A change on any one axis at or past this is worth acting on.
    ///
    /// The axes are `0..=1`, so this is eighteen points of directness,
    /// formality or technical density — a difference somebody would notice
    /// reading two answers side by side, rather than the wobble of asking five
    /// system-design questions in a row.
    pub drift_update_change: f32,
}

impl VoiceConfig {
    /// The most style examples one request may carry.
    ///
    /// Four is already past the point where another example teaches the model
    /// anything new about how somebody talks; past that it is evidence budget
    /// spent on rhythm.
    pub const MAX_PROMPT_EXAMPLES: usize = 4;
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_samples: 8,
            max_prompt_examples: 3,
            min_example_words: 12,
            harvest_confidence: 0.80,
            profile_rebuild_after_new_samples: 5,
            max_profile_chars: 3_000,
            max_example_chars: 900,
            min_profile_confidence: 0.45,
            answer_voice: None,
            answer_length: crate::voice::AnswerLength::AsMeasured,
            drift_recent_samples: 5,
            drift_minor_change: 0.08,
            drift_update_change: 0.18,
        }
    }
}

string_enum! {
    /// The transparent, always-on-top windows.
    OverlayKind {
        Ticker => "ticker",
        Answer => "answer",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub ticker: OverlayWindowConfig,
    pub answer: OverlayWindowConfig,
    /// At launch, lay the windows out on the main window's display: the app on
    /// the left, the ticker over the answer on the right, filling the work
    /// area. On by default; Devices → Overlays turns it off.
    pub arrange_at_start: bool,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            ticker: OverlayWindowConfig::default(),
            answer: OverlayWindowConfig::default(),
            arrange_at_start: true,
        }
    }
}

impl OverlayConfig {
    pub fn slot(&self, kind: OverlayKind) -> &OverlayWindowConfig {
        match kind {
            OverlayKind::Ticker => &self.ticker,
            OverlayKind::Answer => &self.answer,
        }
    }

    pub fn slot_mut(&mut self, kind: OverlayKind) -> &mut OverlayWindowConfig {
        match kind {
            OverlayKind::Ticker => &mut self.ticker,
            OverlayKind::Answer => &mut self.answer,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayWindowConfig {
    pub visible: bool,
    /// Locked overlays ignore the mouse entirely (click-through).
    pub locked: bool,
    pub opacity: f64,
    pub blur: bool,
    /// Display the overlay is currently on, by monitor name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    /// Remembered geometry per display, so moving an overlay to a second
    /// monitor and back restores where it used to sit on each.
    pub placements: BTreeMap<String, Placement>,
}

impl OverlayWindowConfig {
    /// Geometry remembered for a display, if any.
    pub fn placement(&self, display: &str) -> Option<&Placement> {
        self.placements.get(display)
    }

    pub fn remember(&mut self, display: String, placement: Placement) {
        self.display = Some(display.clone());
        self.placements.insert(display, placement);
    }
}

impl Default for OverlayWindowConfig {
    fn default() -> Self {
        Self {
            visible: false,
            locked: false,
            opacity: 0.92,
            blur: true,
            display: None,
            placements: BTreeMap::new(),
        }
    }
}

/// Physical geometry, in the coordinate space Windows reports.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeatureFlags {
    pub speculative_retrieval: bool,
    pub session_memory: bool,
    pub vision: bool,
    pub recording: bool,
    pub difficult_question_escalation: bool,
    /// Off until it demonstrates a measurable quality win (phase 19).
    pub multi_model_deliberation: bool,
}

impl Default for FeatureFlags {
    fn default() -> Self {
        Self {
            speculative_retrieval: true,
            session_memory: true,
            vision: true,
            recording: false,
            difficult_question_escalation: true,
            multi_model_deliberation: false,
        }
    }
}

/// Settings that belong to a person rather than to this machine.
///
/// Keyed by the Keycloak subject in [`AppConfig::users`]. The subject rather
/// than the email address, because an address can be changed or reassigned and
/// the subject cannot — it is what every other identity decision in this
/// application already uses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct UserProfile {
    /// Complete per-account vault configuration; legacy vault_path remains readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<VaultConfig>,
    /// The vault this person reads. `None` until they choose one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_path: Option<PathBuf>,
    /// The compact compliance state for this person.
    ///
    /// A cache, not the record. The immutable acceptance — including the exact
    /// agreement text that was shown — lives in
    /// `<data_dir>/compliance/<hash>.json`, because this file is rewritten
    /// whole every time anybody changes a setting and an append-only record
    /// must not live somewhere that is routinely rewritten.
    pub compliance: UserComplianceState,
    /// Whether this person wants their own provider keys used.
    ///
    /// A preference, not an entitlement. Whether they *may* is billing's answer
    /// and is re-derived on every status call; this is what they chose, and it
    /// survives a lapse so somebody who renews finds the app set up the way
    /// they left it.
    ///
    /// Defaults to false, so a Lifetime account that has just pasted a key does
    /// not silently start spending their own credit. Turning it on is one
    /// click, and it is a click they take deliberately.
    #[serde(default)]
    pub prefer_own_provider_keys: bool,
}

/// What this machine remembers about one person's compliance mode.
///
/// Every field is a pointer or a flag. The one thing it deliberately does not
/// hold is the agreement text: a copy here would be a second source of truth
/// for something that must have exactly one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct UserComplianceState {
    /// Product-level enforcement. `true` on a fresh install, after migration,
    /// and for any person who has never chosen otherwise.
    pub mode_enabled: bool,
    /// The acceptance that switched it off, when it is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_acceptance_id: Option<String>,
    /// The contract version and hash that acceptance was made under, so a build
    /// with a changed agreement can tell that it needs accepting again without
    /// opening the history file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contract_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contract_hash_sha256: Option<String>,
    /// When the entitlement behind the override was last confirmed with the
    /// account service.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_verified_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_changed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_changed_by_subject: Option<String>,
}

impl Default for UserComplianceState {
    /// On, and holding no override.
    ///
    /// Derived would give `false`, which would make every person who has never
    /// opened the compliance screen — including everybody on a fresh install —
    /// start with enforcement off. The default has to be the safe state, and it
    /// has to be written out rather than derived so that it stays that way.
    fn default() -> Self {
        Self {
            mode_enabled: true,
            active_acceptance_id: None,
            contract_version: None,
            contract_hash_sha256: None,
            last_verified_at: None,
            last_changed_at: None,
            last_changed_by_subject: None,
        }
    }
}

/// Where billing lives, and whether it exists at all.
///
/// `base_url` is empty by default and that is the shipping default until the
/// service is deployed and verified. Empty means billing is switched off
/// entirely: no network calls, no gate, and the plan panel hides itself. A
/// billing check that failed closed against a service that does not answer
/// would lock people out of an application they are already using, so "not
/// configured" has to mean "not enforced" rather than "denied".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BillingConfig {
    /// The origin of the billing service, e.g. `https://billing.qendryx.com`.
    /// Empty switches billing off.
    pub base_url: String,
}

impl BillingConfig {
    /// Environment first, then `config.toml` — the same precedence as
    /// [`AuthConfig::resolved`], and for the same reason.
    #[must_use]
    pub fn resolved(&self) -> Self {
        Self {
            base_url: env_or("SB_BILLING_BASE_URL", &self.base_url),
        }
    }

    /// Refuses anything that is not HTTPS.
    ///
    /// A bearer token and a device proof over plain HTTP would be readable by
    /// anything on the path. `http://localhost` is allowed because that is how
    /// the service is exercised before it is deployed, and it does not leave
    /// the machine.
    #[must_use]
    pub fn usable_base_url(&self) -> String {
        let resolved = self.resolved();
        let url = resolved.base_url.trim();
        if url.is_empty() {
            return String::new();
        }
        let local = url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost");
        if url.starts_with("https://") || local {
            url.to_owned()
        } else {
            tracing::error!(
                target: "billing",
                "the billing base URL is not https; billing stays off"
            );
            String::new()
        }
    }
}

/// The account service that decides who may open the app.
///
/// Both values have compiled-in defaults, so an ordinary installation needs no
/// configuration at all. They exist to be overridden in development, when a
/// throwaway realm is easier to break than the real one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    /// The OIDC issuer. Every token is checked against this exact string, so a
    /// mismatch here means nothing signs in rather than something signing in
    /// wrongly.
    pub issuer: String,
    pub client_id: String,
}

/// Where the account service lives: JBWhisper signs in with a JobBlynt account.
pub const DEFAULT_AUTH_ISSUER: &str = "https://jb.qendryx.com/jb-auth";
/// The account service earlier builds used. A `config.toml` written by one of
/// them still names it, and is moved to [`DEFAULT_AUTH_ISSUER`] when read.
pub const LEGACY_AUTH_ISSUER: &str = "https://auth.qendryx.com/realms/secondbrain";
/// A public client: a desktop app cannot keep a secret, so it does not pretend
/// to have one. PKCE is what protects the exchange.
pub const DEFAULT_AUTH_CLIENT_ID: &str = "sb-desktop";

impl Default for AuthConfig {
    /// Environment first, then the compiled-in default.
    ///
    /// Matching `SecretStore`: an explicitly exported value is somebody
    /// overriding for this run, and a stored one quietly beating it would be
    /// baffling.
    fn default() -> Self {
        Self {
            issuer: env_or("SB_AUTH_ISSUER", DEFAULT_AUTH_ISSUER),
            client_id: env_or("SB_AUTH_CLIENT_ID", DEFAULT_AUTH_CLIENT_ID),
        }
    }
}

impl AuthConfig {
    /// The issuer and client to actually use, with the environment on top.
    ///
    /// Precedence is environment, then `config.toml`, then the compiled-in
    /// default — the same order [`crate::secrets::SecretStore`] uses, and for
    /// the same reason: exporting a variable in a shell is how somebody points
    /// a build at a throwaway realm for one run, and a file quietly winning
    /// would be baffling.
    ///
    /// `serde(default)` alone does not achieve this. It fills in the
    /// environment only when the field is *absent*, and the field stops being
    /// absent the moment the app writes `config.toml` for the first time —
    /// after which the override silently does nothing.
    #[must_use]
    pub fn resolved(&self) -> Self {
        // An install that saved the old default keeps working after the move:
        // only the retired default is replaced, never an issuer somebody chose.
        let stored = if self.issuer.trim_end_matches('/') == LEGACY_AUTH_ISSUER {
            DEFAULT_AUTH_ISSUER
        } else {
            self.issuer.as_str()
        };
        Self {
            issuer: env_or("SB_AUTH_ISSUER", stored),
            client_id: env_or("SB_AUTH_CLIENT_ID", &self.client_id),
        }
    }

    /// Whether the sign-in gate is enforced.
    ///
    /// `SB_AUTH_DISABLED=1` turns it off, and is compiled out of release builds
    /// entirely — a shipped binary has no bypass switch to find.
    pub fn enforced(&self) -> bool {
        // Community Edition: no JobBlynt account, ever.
        if crate::edition::COMMUNITY {
            return false;
        }

        #[cfg(debug_assertions)]
        {
            !matches!(
                std::env::var("SB_AUTH_DISABLED").as_deref(),
                Ok("1" | "true")
            )
        }

        #[cfg(not(debug_assertions))]
        {
            true
        }
    }
}

#[cfg(test)]
mod auth_config_tests {
    use super::AuthConfig;

    /// The override has to beat a value already written to `config.toml`,
    /// which is the only state that matters — after first run, that is every
    /// installation.
    #[test]
    fn the_environment_beats_a_persisted_issuer() {
        let stored = AuthConfig {
            issuer: "https://auth.example.com/realms/persisted".to_owned(),
            client_id: "persisted-client".to_owned(),
        };

        std::env::set_var("SB_AUTH_ISSUER", "https://localhost:8443/realms/scratch");
        std::env::set_var("SB_AUTH_CLIENT_ID", "scratch-client");
        let resolved = stored.resolved();
        std::env::remove_var("SB_AUTH_ISSUER");
        std::env::remove_var("SB_AUTH_CLIENT_ID");

        assert_eq!(resolved.issuer, "https://localhost:8443/realms/scratch");
        assert_eq!(resolved.client_id, "scratch-client");
        // Without the variables the stored values stand.
        assert_eq!(stored.resolved().issuer, stored.issuer);

        // Checked here rather than in a test of its own, because the variables
        // above are process-wide and a parallel test would race them. The
        // retired Keycloak default moves to JobBlynt; nothing else is touched.
        let legacy = AuthConfig {
            issuer: super::LEGACY_AUTH_ISSUER.to_owned(),
            client_id: "sb-desktop".to_owned(),
        };
        assert_eq!(legacy.resolved().issuer, super::DEFAULT_AUTH_ISSUER);
    }
}

fn env_or(name: &str, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    /// `tracing-subscriber` filter, overridden by the `SB_LOG` env var.
    pub filter: String,
    pub to_file: bool,
    pub json: bool,
    pub max_files: usize,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            filter: "sb_interviewer_lib=debug,info".into(),
            to_file: true,
            json: false,
            max_files: 14,
        }
    }
}

// ---------------------------------------------------------------------------
// Default model routing
// ---------------------------------------------------------------------------

/// Default role mappings.
///
/// These are starting points, not commitments: point them at whatever is
/// currently strongest from the Models tab. Nothing outside this module knows a
/// model name.
mod defaults {
    use super::{ModelRole, ModelRoleConfig, Provider, RoleMap};

    pub const fn timeout_ms() -> u64 {
        30_000
    }

    fn map(entries: Vec<(ModelRole, ModelRoleConfig)>) -> RoleMap {
        entries.into_iter().collect()
    }

    pub fn best_profile() -> RoleMap {
        map(vec![
            (
                ModelRole::RealtimeStt,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-live-transcribe", 0)
                    .with_fallback(Provider::OpenAi, "gpt-4o-transcribe"),
            ),
            (
                ModelRole::ConversationIntelligence,
                // The hottest role in the application: it re-reads the
                // conversation every time the transcript moves. Measured on
                // that exact request, `gpt-5-mini` at minimal reasoning effort
                // is as quick as `gpt-4.1-mini` and steadier — 1415/1521ms
                // against 1219/2001ms — with a larger context to read into.
                // The fallback stays on the older model: a second opinion from
                // the same family would fail the same way.
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5-mini", 4_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::UnderstandingOrchestrator,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 8_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::RetrievalPlanner,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 8_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::EvidenceJudge,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 10_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::InterviewAnswer,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 30_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::DeepReasoning,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 60_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::Vision,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-4.1", 30_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::Coding,
                ModelRoleConfig::new(Provider::OpenAi, "o4-mini", 60_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1"),
            ),
            (
                ModelRole::Diagram,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 12_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::TrainingQuestion,
                // Through OpenRouter, by request. The fallback is the same
                // model on its first-party route rather than a different one:
                // what fails here is a gateway, and a second opinion from
                // another family would write questions that read differently
                // from the ones this candidate has been training against.
                //
                // Twenty seconds. Nobody is waiting on this the way they wait
                // on an answer — it is written between questions — and a batch
                // abandoned on a slow link costs the session its next four
                // questions.
                ModelRoleConfig::new(Provider::OpenRouter, "openai/gpt-5-mini", 20_000)
                    .with_fallback(Provider::OpenAi, "gpt-5-mini"),
            ),
            (
                ModelRole::Fallback,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-4.1-mini", 30_000),
            ),
        ])
    }

    pub fn balanced_profile() -> RoleMap {
        map(vec![
            (
                ModelRole::RealtimeStt,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-live-transcribe", 0)
                    .with_fallback(Provider::OpenAi, "gpt-4o-transcribe"),
            ),
            (
                ModelRole::ConversationIntelligence,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 3_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::UnderstandingOrchestrator,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 6_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::RetrievalPlanner,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 6_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::EvidenceJudge,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 8_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::InterviewAnswer,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 25_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::DeepReasoning,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 45_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::Vision,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-4.1", 25_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::Coding,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-4.1", 40_000)
                    .with_fallback(Provider::OpenAi, "o4-mini"),
            ),
            (
                ModelRole::Diagram,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 10_000)
                    .with_fallback(Provider::OpenAi, "gpt-4.1-mini"),
            ),
            (
                ModelRole::TrainingQuestion,
                // Through OpenRouter, by request. The fallback is the same
                // model on its first-party route rather than a different one:
                // what fails here is a gateway, and a second opinion from
                // another family would write questions that read differently
                // from the ones this candidate has been training against.
                //
                // Twenty seconds. Nobody is waiting on this the way they wait
                // on an answer — it is written between questions — and a batch
                // abandoned on a slow link costs the session its next four
                // questions.
                ModelRoleConfig::new(Provider::OpenRouter, "openai/gpt-5-mini", 20_000)
                    .with_fallback(Provider::OpenAi, "gpt-5-mini"),
            ),
            (
                ModelRole::Fallback,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-4.1-mini", 25_000),
            ),
        ])
    }

    /// The everyday profile: GPT-5.4 with reasoning off.
    ///
    /// gpt-5.4-mini for everything on the live path: the answers, code and
    /// screens, the orchestrator (it writes the answer in the hosted path, so it
    /// is an answer model, not a helper), the question reader, the retrieval
    /// planner and the evidence check (both run before an answer can start; on
    /// nano four 8k-token judgements ran the 15 s run deadline out). gpt-5.4-nano
    /// only off that path: diagrams and the last-resort fallback. Not the plain gpt-5 family: even
    /// at "minimal" it thinks first. Measured answer start: gpt-5.4-mini 0.8-2.9 s,
    /// gpt-5.4-nano 5-7 s, gpt-5-nano 10-25 s; above about 6 s Agent 02 speaks
    /// without its prepared answer. Voice stays on GPT-Live.
    pub fn fast_profile() -> RoleMap {
        map(vec![
            (
                ModelRole::RealtimeStt,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-live-transcribe", 0),
            ),
            (
                ModelRole::ConversationIntelligence,
                // Four seconds, not two.
                //
                // A timeout is a ceiling, not a cost: a reply that arrives in
                // 900 ms still arrives in 900 ms, and the only thing a wider
                // budget changes is whether a slow link gets abandoned. Two
                // seconds was tuned on a fast connection and fell over on a
                // phone tether, where this same call measured 0.8-1.5 s and
                // every reading failed four times over before the transcript
                // was ever read.
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 4_000)
                    .with_fallback(Provider::OpenAi, "gpt-5.4-nano"),
            ),
            (
                ModelRole::UnderstandingOrchestrator,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 4_000)
                    .with_fallback(Provider::OpenAi, "gpt-5.4-nano"),
            ),
            (
                ModelRole::RetrievalPlanner,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 4_000)
                    .with_fallback(Provider::OpenAi, "gpt-5.4-nano"),
            ),
            (
                ModelRole::EvidenceJudge,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 5_000)
                    .with_fallback(Provider::OpenAi, "gpt-5.4-nano"),
            ),
            (
                ModelRole::InterviewAnswer,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 15_000)
                    .with_fallback(Provider::OpenAi, "gpt-5.4-nano"),
            ),
            (
                ModelRole::DeepReasoning,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 25_000)
                    .with_fallback(Provider::OpenAi, "gpt-5.4-nano"),
            ),
            (
                ModelRole::Vision,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 15_000),
            ),
            (
                ModelRole::Coding,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-mini", 30_000),
            ),
            (
                ModelRole::Diagram,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-nano", 8_000),
            ),
            (
                ModelRole::TrainingQuestion,
                // Through OpenRouter, by request. The fallback is the same
                // model on its first-party route rather than a different one:
                // what fails here is a gateway, and a second opinion from
                // another family would write questions that read differently
                // from the ones this candidate has been training against.
                //
                // Twenty seconds. Nobody is waiting on this the way they wait
                // on an answer — it is written between questions — and a batch
                // abandoned on a slow link costs the session its next four
                // questions.
                ModelRoleConfig::new(Provider::OpenRouter, "openai/gpt-5-mini", 20_000)
                    .with_fallback(Provider::OpenAi, "gpt-5-mini"),
            ),
            (
                ModelRole::Fallback,
                ModelRoleConfig::new(Provider::OpenAi, "gpt-5.4-nano", 20_000),
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        AppConfig::default().validate().expect("defaults are valid");
    }

    #[test]
    fn dynamic_orchestration_rollout_is_opt_in() {
        let config = AppConfig::default();
        assert!(!config.orchestration.enabled);
        assert!(!config.orchestration.hosted_multi_agent_beta);
        assert_eq!(config.orchestration.mode, OrchestrationMode::BoundedFanout);
    }

    #[test]
    fn specialist_cap_cannot_exceed_three() {
        let mut config = AppConfig::default();
        config.orchestration.max_specialists = 4;
        assert!(config.validate().is_err());
    }

    #[test]
    fn every_role_resolves_in_every_profile() {
        let models = ModelsConfig::default();
        for profile in QualityProfile::ALL {
            for role in ModelRole::ALL {
                assert!(
                    models.profile(*profile).contains_key(role),
                    "profile {profile} is missing role {role}"
                );
            }
        }
    }

    /// One hosted key is enough to run everything.
    ///
    /// This used to say "every role is on OpenAI", which was a proxy for the
    /// property that actually matters and stopped being the same thing when
    /// `TrainingQuestion` went to OpenRouter. What must stay true is that
    /// somebody who has signed up once, with one provider, finds nothing in the
    /// application dead — which is what [`crate::ipc::health_check`] tests when
    /// it decides whether a role is unusable, and it accepts either route.
    ///
    /// So a role may sit on a second hosted provider only if its fallback comes
    /// back to the first-party one. A role on OpenRouter with no way home would
    /// be a role that silently needs a second account.
    #[test]
    fn one_hosted_key_is_enough_for_every_role_in_every_profile() {
        let models = ModelsConfig::default();
        for profile in QualityProfile::ALL {
            for role in ModelRole::ALL {
                let config = models.profile(*profile).get(role).expect("role exists");
                let fallback = config.fallback().map(|(provider, _)| provider);
                let reachable =
                    config.provider == Provider::OpenAi || fallback == Some(Provider::OpenAi);

                assert!(
                    reachable,
                    "default {profile}.{role} is on {}, with no route home to OpenAI",
                    config.provider
                );
            }
        }
    }

    /// And the one role that takes the exception, named.
    ///
    /// Pinned rather than left to the rule above, because "some role is on
    /// another provider" is exactly the kind of thing that grows quietly. A
    /// second one arriving should have to come and change this test and say
    /// why.
    #[test]
    fn training_questions_are_the_only_role_off_the_first_party_route() {
        let models = ModelsConfig::default();
        for profile in QualityProfile::ALL {
            let elsewhere: Vec<ModelRole> = ModelRole::ALL
                .iter()
                .filter(|role| {
                    models
                        .profile(*profile)
                        .get(*role)
                        .expect("role exists")
                        .provider
                        != Provider::OpenAi
                })
                .copied()
                .collect();

            assert_eq!(
                elsewhere,
                vec![ModelRole::TrainingQuestion],
                "profile {profile} routes {elsewhere:?} off OpenAI"
            );
        }
    }

    #[test]
    fn overrides_win_over_the_active_profile() {
        let mut models = ModelsConfig::default();
        models.overrides.insert(
            ModelRole::InterviewAnswer,
            ModelRoleConfig::new(Provider::OpenRouter, "some/other-model", 1_000),
        );

        let resolved = models
            .resolve(ModelRole::InterviewAnswer)
            .expect("resolves");
        assert_eq!(resolved.provider, Provider::OpenRouter);
        assert_eq!(resolved.model, "some/other-model");

        // Untouched roles still come from the profile.
        let planner = models
            .resolve(ModelRole::RetrievalPlanner)
            .expect("resolves");
        assert_eq!(planner.provider, Provider::OpenAi);
    }

    #[test]
    fn roles_round_trip_through_toml_as_table_keys() {
        let original = AppConfig::default();
        let text = toml::to_string_pretty(&original).expect("serialises");
        assert!(
            text.contains("interview_answer"),
            "role keys are plain strings"
        );

        let parsed: AppConfig = toml::from_str(&text).expect("deserialises");
        assert_eq!(parsed, original);
    }

    #[test]
    fn unknown_role_name_is_rejected_with_a_helpful_message() {
        let error = "interview_answr".parse::<ModelRole>().unwrap_err();
        assert!(error.contains("interview_answr"));
        assert!(error.contains("interview_answer"));
    }

    #[test]
    fn zero_tool_call_budget_is_rejected() {
        let mut config = AppConfig::default();
        config.retrieval.max_tool_calls = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn vad_thresholds_must_be_ordered() {
        let mut config = AppConfig::default();
        config.audio.vad.speech_threshold_dbfs = -50.0;
        config.audio.vad.silence_threshold_dbfs = -45.0;

        let error = config
            .validate()
            .expect_err("refuses inverted VAD thresholds");
        assert_eq!(error.kind(), "validation");
        assert!(error.to_string().contains("speech_threshold_dbfs"));
    }

    #[test]
    fn vad_preroll_stays_within_the_phase_two_window() {
        for invalid in [149, 301] {
            let mut config = AppConfig::default();
            config.audio.vad.pre_roll_ms = invalid;

            let error = config.validate().expect_err("refuses invalid VAD pre-roll");
            assert_eq!(error.kind(), "validation");
            assert!(error.to_string().contains("pre_roll_ms"));
        }
    }

    #[test]
    fn vad_max_span_must_exceed_one_frame() {
        let mut config = AppConfig::default();
        config.audio.frame_ms = 20;
        config.audio.vad.max_span_ms = 20;

        let error = config
            .validate()
            .expect_err("refuses a zero-frame span cap");
        assert_eq!(error.kind(), "validation");
        assert!(error.to_string().contains("max_span_ms"));
    }

    #[test]
    fn raw_chunk_pool_must_not_be_smaller_than_the_final_selection() {
        let mut config = AppConfig::default();
        config.retrieval.max_raw_chunks = 4;
        config.retrieval.max_final_chunks = 8;
        assert!(config.validate().is_err());
    }

    #[test]
    fn load_or_create_writes_defaults_then_reads_them_back() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path());

        let created = AppConfig::load_or_create(&paths).expect("creates");
        assert!(paths.config_file.exists());

        let reloaded = AppConfig::load_or_create(&paths).expect("reads");
        assert_eq!(created, reloaded);
    }

    #[test]
    fn load_or_create_repairs_missing_model_roles() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path());
        let mut config = AppConfig::default();
        config.models.active_profile = QualityProfile::Fast;
        config.models.fast.remove(&ModelRole::TrainingQuestion);
        let text = toml::to_string_pretty(&config).expect("serialises");
        std::fs::write(&paths.config_file, text).expect("write");

        let loaded = AppConfig::load_or_create(&paths).expect("repairs");
        assert!(loaded
            .models
            .fast
            .contains_key(&ModelRole::TrainingQuestion));

        let persisted = std::fs::read_to_string(&paths.config_file).expect("read");
        assert!(
            persisted.contains("[models.fast.training_question]"),
            "the repaired role is written back to disk"
        );
    }

    #[test]
    fn a_malformed_config_is_an_error_not_a_silent_reset() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path());
        std::fs::write(&paths.config_file, "this is not = valid toml [[[").expect("write");

        let error = AppConfig::load_or_create(&paths).expect_err("refuses to start");
        assert_eq!(error.kind(), "config");
    }

    #[test]
    fn no_default_config_contains_anything_key_shaped() {
        // Cheap guard against a credential ever being written into config.toml.
        let text = toml::to_string_pretty(&AppConfig::default()).expect("serialises");
        assert!(!text.contains("sk-"));
        assert!(!text.to_lowercase().contains("api_key"));
    }

    #[test]
    fn a_fresh_install_answers_in_the_neutral_voice() {
        // The default that keeps this feature safe to ship switched on. Voice
        // may be *learned* from the start; it is not *used* until either a
        // profile clears its thresholds or somebody chooses it, and until then
        // an answer reads exactly as it did before the feature existed.
        let config = AppConfig::default();

        assert!(config.voice.enabled, "learning is on");
        assert!(
            config.voice.answer_voice.is_none(),
            "nobody has chosen, so the store decides — and it says Neutral"
        );
    }

    #[test]
    fn the_voice_section_round_trips_through_toml() {
        // The selection is written to config.toml, so a serialisation that
        // cannot be read back would lose somebody's chosen voice on restart —
        // silently, and only for the person who had changed it.
        let mut config = AppConfig::default();
        config.voice.answer_voice = Some(crate::voice::AnswerVoice::MyVoice);
        config.voice.max_prompt_examples = 2;

        let text = toml::to_string_pretty(&config).expect("serialises");
        let parsed: AppConfig = toml::from_str(&text).expect("parses");

        assert_eq!(
            parsed.voice.answer_voice,
            Some(crate::voice::AnswerVoice::MyVoice)
        );
        assert_eq!(parsed.voice.max_prompt_examples, 2);
        // An unchosen voice writes no key at all, which is what "nobody has
        // chosen" has to look like on disk.
        assert!(!toml::to_string_pretty(&AppConfig::default())
            .expect("serialises")
            .contains("answer_voice"));
    }

    #[test]
    fn a_configuration_that_would_produce_a_silent_voice_section_is_refused() {
        for broken in [
            VoiceConfig {
                min_samples: 0,
                ..VoiceConfig::default()
            },
            VoiceConfig {
                min_example_words: 0,
                ..VoiceConfig::default()
            },
            VoiceConfig {
                max_prompt_examples: 99,
                ..VoiceConfig::default()
            },
            VoiceConfig {
                harvest_confidence: 1.4,
                ..VoiceConfig::default()
            },
            VoiceConfig {
                min_profile_confidence: -0.2,
                ..VoiceConfig::default()
            },
            VoiceConfig {
                max_example_chars: 0,
                ..VoiceConfig::default()
            },
            // Drift compares a window of recent samples against the whole
            // profile. A window of one is a reading of the last answer.
            VoiceConfig {
                drift_recent_samples: 1,
                ..VoiceConfig::default()
            },
            VoiceConfig {
                drift_update_change: 1.6,
                ..VoiceConfig::default()
            },
            // Minor above update would make the two states unreachable in the
            // order they are meant to arrive in.
            VoiceConfig {
                drift_minor_change: 0.4,
                drift_update_change: 0.2,
                ..VoiceConfig::default()
            },
        ] {
            let config = AppConfig {
                voice: broken.clone(),
                ..AppConfig::default()
            };
            assert!(
                config.validate().is_err(),
                "this configuration must be refused: {broken:?}"
            );
        }
    }

    #[test]
    fn a_readiness_section_whose_numbers_cannot_mean_anything_is_refused() {
        // Every one of these fails silently rather than loudly: a zero target
        // divides, a ladder out of order lets a category jump two levels at
        // once, and two zero weights make the quality factor a division by
        // nothing. None of it is visible in a percentage.
        for broken in [
            ReadinessConfig {
                target_samples: 0,
                ..ReadinessConfig::default()
            },
            ReadinessConfig {
                target_answer_words: 0,
                ..ReadinessConfig::default()
            },
            ReadinessConfig {
                min_confidence: 1.5,
                ..ReadinessConfig::default()
            },
            ReadinessConfig {
                length_weight: 0.0,
                confidence_weight: 0.0,
                ..ReadinessConfig::default()
            },
            ReadinessConfig {
                recency_half_life_days: 0.0,
                ..ReadinessConfig::default()
            },
            ReadinessConfig {
                stale_below: -0.1,
                ..ReadinessConfig::default()
            },
            // A category with nothing in it scores exactly 0.0 and must read
            // as untrained rather than as the first rung.
            ReadinessConfig {
                starting_at: 0.0,
                ..ReadinessConfig::default()
            },
            // Out of order: usable below basic.
            ReadinessConfig {
                basic_at: 0.5,
                usable_at: 0.3,
                ..ReadinessConfig::default()
            },
            ReadinessConfig {
                well_calibrated_at: 1.4,
                ..ReadinessConfig::default()
            },
            ReadinessConfig {
                max_plan_items: 0,
                ..ReadinessConfig::default()
            },
            ReadinessConfig {
                default_answer_seconds: 0,
                ..ReadinessConfig::default()
            },
        ] {
            let config = AppConfig {
                training: TrainingConfig {
                    readiness: broken.clone(),
                    ..TrainingConfig::default()
                },
                ..AppConfig::default()
            };
            assert!(
                config.validate().is_err(),
                "this readiness configuration must be refused: {broken:?}"
            );
        }

        // And the shipped one is a ladder.
        let shipped = ReadinessConfig::default();
        shipped.validate().expect("the defaults are valid");
        for rungs in shipped.thresholds().windows(2) {
            assert!(rungs[0] < rungs[1], "the ladder must climb: {rungs:?}");
        }
    }

    #[test]
    fn a_fresh_install_enforces_compliance() {
        // The single most important default in this feature. Deriving it would
        // give `false`, which would ship the product with enforcement off for
        // everybody who has never opened the compliance screen.
        assert!(AppConfig::default().compliance_for(None).mode_enabled);
        assert!(
            AppConfig::default()
                .compliance_for(Some("nobody-has-signed-in"))
                .mode_enabled
        );
        assert!(UserComplianceState::default().mode_enabled);
        assert!(UserProfile::default().compliance.mode_enabled);
    }

    #[test]
    fn one_persons_override_is_not_another_persons() {
        let mut config = AppConfig::default();
        config.set_compliance_for(
            "keycloak-sub-1",
            UserComplianceState {
                mode_enabled: false,
                active_acceptance_id: Some("acc-1".to_owned()),
                ..UserComplianceState::default()
            },
        );

        assert!(!config.compliance_for(Some("keycloak-sub-1")).mode_enabled);
        assert!(
            config.compliance_for(Some("keycloak-sub-2")).mode_enabled,
            "accepting responsibility is personal; it must not be inherited by whoever signs in              next on the same machine"
        );
    }

    #[test]
    fn the_compliance_cache_survives_a_save_and_load() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path());
        let mut config = AppConfig::default();
        config.set_compliance_for(
            "keycloak-sub-1",
            UserComplianceState {
                mode_enabled: false,
                active_acceptance_id: Some("acc-1".to_owned()),
                contract_version: Some("2026-08-19.v1".to_owned()),
                contract_hash_sha256: Some("a".repeat(64)),
                last_verified_at: Some("2026-08-19T09:00:00Z".to_owned()),
                last_changed_at: Some("2026-08-19T09:00:00Z".to_owned()),
                last_changed_by_subject: Some("keycloak-sub-1".to_owned()),
            },
        );
        config.save(&paths).expect("saved");

        let loaded = AppConfig::load_or_create(&paths).expect("loaded");
        let state = loaded.compliance_for(Some("keycloak-sub-1"));
        assert!(!state.mode_enabled);
        assert_eq!(state.active_acceptance_id.as_deref(), Some("acc-1"));
        assert_eq!(state.contract_version.as_deref(), Some("2026-08-19.v1"));
        assert_eq!(state.contract_hash_sha256.map(|hash| hash.len()), Some(64));
    }

    #[test]
    fn the_compliance_cache_holds_no_agreement_text() {
        // One source of truth for the contract. A copy here would be a second.
        let mut config = AppConfig::default();
        config.set_compliance_for("keycloak-sub-1", UserComplianceState::default());
        let text = toml::to_string_pretty(&config).expect("serialises");
        assert!(!text.contains("Acknowledgement"));
        assert!(!text.contains("I agree"));
    }

    #[test]
    fn a_local_answer_path_gets_the_local_budget() {
        let latency = LatencyConfig::default();

        let (hosted_ttft, hosted_hard) = latency.for_locality(false);
        assert_eq!(hosted_ttft, 7_000);
        assert_eq!(hosted_hard, 15_000);

        let (local_ttft, local_hard) = latency.for_locality(true);
        // Past the measured 24.6s cold start, so the first answer of an
        // interview is not the one that fails.
        assert!(local_ttft > 24_600, "a cold start would still overrun");
        assert!(local_hard > local_ttft);
        assert!(local_hard > hosted_hard);
    }

    #[test]
    fn a_hosted_answer_keeps_the_tight_budget() {
        // The point of separating them. A hosted answer that takes 24 seconds
        // is broken, and lending it the local budget would hide a real fault
        // behind a number chosen for a different one.
        let (ttft, hard) = LatencyConfig::default().for_locality(false);
        assert_eq!((ttft, hard), (7_000, 15_000));
    }

    #[test]
    fn the_answer_path_is_local_when_any_answer_role_is() {
        // Escalation chooses between these three after the deadlines are
        // already fixed, so the question is asked of all of them.
        let mut config = AppConfig::default();
        assert!(!config.models.answer_path_is_local());

        for role in [
            ModelRole::InterviewAnswer,
            ModelRole::DeepReasoning,
            ModelRole::Coding,
        ] {
            let mut one = config.clone();
            one.models.overrides.insert(
                role,
                ModelRoleConfig {
                    provider: Provider::Lizard,
                    model: "llama-3-2-1b-instruct-gguf-q8_0".to_owned(),
                    fallback_provider: None,
                    fallback_model: None,
                    timeout_ms: 60_000,
                    supports_responses_multi_agent: false,
                },
            );
            assert!(
                one.models.answer_path_is_local(),
                "{role} routed locally should widen the budget"
            );
        }

        // A role that does not produce an answer must not.
        config.models.overrides.insert(
            ModelRole::EvidenceJudge,
            ModelRoleConfig {
                provider: Provider::Ollama,
                model: "llama3.2:3b".to_owned(),
                fallback_provider: None,
                fallback_model: None,
                timeout_ms: 60_000,
                supports_responses_multi_agent: false,
            },
        );
        assert!(
            !config.models.answer_path_is_local(),
            "judging evidence locally does not change where the answer comes from"
        );
    }

    #[test]
    fn the_local_budget_is_generous_but_finite() {
        // A run that reaches this is stuck rather than thinking, and somebody
        // mid-interview has to be told rather than left watching a cursor.
        let (_, hard) = LatencyConfig::default().for_locality(true);
        assert!(hard <= 300_000, "no answer is worth five minutes");
    }
}

#[cfg(test)]
mod vault_profile_regression {
    use super::*;
    #[test]
    fn production_profile_keeps_complete_configuration() {
        let raw = r"[users.alice.vault]
path = 'C:\Production'
id = 'official'
name = 'Official knowledge'
environment = 'production'
attachment_dir = 'attachments'
index_path = 'C:\Indexes\official.sqlite'
";
        let config: AppConfig = toml::from_str(raw).unwrap();
        let vault = config.vault_for(Some("alice"));
        assert_eq!(vault.id, "official");
        assert_eq!(vault.environment, "production");
        assert!(vault.index_path.is_some());
        assert!(config.vault_for(Some("bob")).path.is_none());
    }
}

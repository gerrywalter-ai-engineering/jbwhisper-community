//! Provider credentials.
//!
//! Credentials live here and nowhere else. In particular:
//!
//! * no IPC command returns a key, or anything derived from one;
//! * [`SecretStore`]'s `Debug` implementation prints presence, never value;
//! * the renderer can ask *whether* a provider is configured, and that is all.
//!
//! Two sources, and the precedence between them is deliberate. The environment
//! wins over Windows Credential Manager, because setting `OPENAI_API_KEY` in a
//! shell is how somebody overrides a key for one run — a stored credential
//! silently beating an explicitly exported one would be baffling. Everything
//! else prefers the OS vault: it is encrypted under the user's logon secret and
//! does not sit in a plaintext file that ends up in backups, screen shares and
//! commits.
//!
//! [`SecretSource`] records which one a key came from, so the UI can say.

pub mod vault;

use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;

use crate::config::Provider;
use crate::error::{AppError, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretSource {
    /// Process environment, typically populated from a development `.env`.
    ///
    /// This is the *product's* key rather than the user's. Pay-as-you-go work
    /// runs on it, which is what those accounts are paying by the minute for.
    Environment,
    /// Windows Credential Manager.
    ///
    /// A key the person pasted in themselves, stored under their own subject.
    CredentialManager,
    /// Leased from the billing service for the length of one period.
    ///
    /// The product's key, held in memory only and never written anywhere. This
    /// is how a pay-as-you-go account on a shipped installer has a key at all:
    /// there is no `.env` beside the binary, and a key compiled into one is a
    /// key every customer already has.
    Leased,
    /// The JobBlynt gateway, with the signed-in account's access token.
    ///
    /// No provider key is on this machine at all: the gateway decides, per
    /// call, whether the plan's base keys or the account's own stored key
    /// serves it, and meters the first. Wins over every other source while
    /// somebody is signed in.
    Hosted,
}

/// Where cloud model calls go while a JobBlynt account is signed in.
#[derive(Clone)]
pub struct HostedRoute {
    /// The account's access token. Short-lived, replaced as it is refreshed.
    pub token: String,
    /// The accounts service, e.g. `https://jb.qendryx.com/jb-auth`.
    pub base: String,
}

impl fmt::Debug for HostedRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostedRoute")
            .field("base", &self.base)
            .field("token", &"<in memory>")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialStatus {
    pub provider: Provider,
    pub configured: bool,
    /// Where the key that would actually be used came from. `None` when there
    /// is none to use.
    pub source: Option<SecretSource>,
    /// The variable to set when it is missing. Never the value.
    pub env_var: &'static str,
    pub base_url: String,
    /// Whether this account has a key of its own stored for this provider.
    ///
    /// Separate from `source` because the two answer different questions. A
    /// pay-as-you-go account can have its own key stored from when it held
    /// Lifetime, and it is not the one in use — the UI has to be able to say
    /// "you have one, and it is not being used" rather than pretending it is
    /// not there.
    pub has_own_key: bool,
    /// Whether this account may use a key of its own at all.
    pub own_key_allowed: bool,
    /// Whether this account has asked for its own keys to be used.
    ///
    /// Account-level rather than per-provider, reported on every entry because
    /// that is the shape this list has. Both this and `own_key_allowed` must be
    /// true before an own key is used.
    pub prefers_own_keys: bool,
    /// Whether the product is currently lending this account a key here.
    ///
    /// Distinct from `source` being `Leased`, in the same way `has_own_key` is
    /// distinct from `source` being the vault: a Lifetime account that also
    /// held a lease would use its own key and still be holding one. Saying so
    /// is better than a screen that implies the other is absent.
    pub has_leased_key: bool,
}

struct Credential {
    value: String,
    source: SecretSource,
}

/// Holds one credential per provider plus any endpoint overrides.
///
/// The credentials sit behind a lock so the set can be swapped when the signed
/// in person changes, without every holder of a `&SecretStore` having to know.
/// Base URLs are process-wide configuration and do not change with the session.
pub struct SecretStore {
    /// The key that would be used right now, per provider.
    credentials: std::sync::RwLock<BTreeMap<Provider, Credential>>,
    /// The product's own keys, read from the environment once at load.
    ///
    /// Held rather than re-read on every resolution. Re-reading would make the
    /// answer depend on process environment at the moment somebody happened to
    /// sign in, and would make a fixture that supplies keys directly behave
    /// differently from one that exports them — which is a difference nobody
    /// wants to discover from a test that passes for the wrong reason.
    product: BTreeMap<Provider, String>,
    /// What this account has stored for itself, whether or not it may use it.
    ///
    /// Kept apart from the resolved set so that losing Lifetime stops a key
    /// being *used* without deleting it. Somebody who lapses and renews should
    /// find their key still there rather than have to paste it again — and,
    /// more importantly, this application should not quietly destroy a
    /// credential because a subscription state changed.
    own: std::sync::RwLock<BTreeMap<Provider, String>>,
    /// Whether the signed-in account may use its own keys.
    ///
    /// Lifetime only, and billing's answer rather than the user's. A
    /// pay-as-you-go account runs on the product's keys, which is what the
    /// metered minute pays for.
    own_allowed: std::sync::atomic::AtomicBool,
    /// Whether they have asked for their own keys to be used.
    ///
    /// Kept apart from `own_allowed` because they answer different questions
    /// and change for different reasons. *May* is an entitlement, re-derived
    /// from billing on every status call. *Want* is a choice, stored per person
    /// and untouched by a lapse.
    ///
    /// Both must be true. A Lifetime account that has pasted a key but not
    /// turned the selector on keeps running on the product's keys, which is
    /// the safe default: nobody starts spending their own credit by accident.
    prefer_own: std::sync::atomic::AtomicBool,
    /// The product's keys, leased from the billing service.
    ///
    /// Memory only, deliberately. Writing a leased key to the credential vault
    /// would make it outlive the lease, survive a sign-out, and quietly become
    /// the thing the service's rotation was supposed to be able to replace. It
    /// is dropped when the process ends and when the account signs out, which
    /// is what a lease means.
    leased: std::sync::RwLock<BTreeMap<Provider, String>>,
    /// The JobBlynt gateway route, while an account is signed in.
    hosted: std::sync::RwLock<Option<HostedRoute>>,
    base_urls: BTreeMap<Provider, String>,
}

impl SecretStore {
    fn read_credentials(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<Provider, Credential>> {
        // A poisoned lock here means a panic while swapping credentials. The
        // map is still structurally sound and refusing to start work over it
        // would be worse than carrying on with what is there.
        self.credentials
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Read a provider key for one person, falling back to the unscoped entry.
///
/// The legacy entry predates keys being personal. The first person to sign in
/// inherits it — the same rule the vault uses, and for the same reason: this
/// install already has keys configured and silently ignoring them would look
/// like the application had lost them. It is claimed on the next write, which
/// stores under the subject and clears the unscoped one.
fn read_stored(subject: Option<&str>, provider: Provider) -> Option<String> {
    let scoped = subject.and_then(|subject| {
        vault::read_at(&vault::user_target_name(subject, provider))
            .map_err(|error| {
                tracing::warn!(%provider, %error, "could not read the credential vault");
            })
            .ok()
            .flatten()
    });
    if scoped.is_some() {
        return scoped;
    }
    vault::read(provider)
        .map_err(|error| {
            tracing::warn!(%provider, %error, "could not read the credential vault");
        })
        .ok()
        .flatten()
}

impl SecretStore {
    /// Read credentials from the environment.
    ///
    /// `.env` is loaded first when present; real environment variables win over
    /// file entries, which is what `dotenvy` does by default.
    pub fn load() -> Self {
        Self::load_for(None)
    }

    /// Load the credentials belonging to one signed-in person.
    ///
    /// `None` is the signed-out or gate-disabled case: environment variables
    /// and the legacy unscoped entries only, which is what a development build
    /// and a fresh install both want.
    pub fn load_for(subject: Option<&str>) -> Self {
        match dotenvy::dotenv() {
            Ok(path) => tracing::debug!(path = %path.display(), "loaded .env"),
            Err(error) if error.not_found() => {}
            Err(error) => tracing::warn!(%error, "could not read .env"),
        }

        let mut own = BTreeMap::new();
        let mut product = BTreeMap::new();
        let mut base_urls = BTreeMap::new();

        for provider in Provider::ALL {
            if let Some(value) = read_stored(subject, *provider) {
                own.insert(*provider, value);
            }
            if let Some(value) = non_empty_env(provider.env_var()) {
                product.insert(*provider, value);
            }
            let base_url = non_empty_env(provider.base_url_env_var())
                .unwrap_or_else(|| provider.default_base_url().to_owned());
            base_urls.insert(*provider, base_url);
        }

        let store = Self {
            credentials: std::sync::RwLock::new(BTreeMap::new()),
            product,
            own: std::sync::RwLock::new(own),
            // Closed until an entitlement says otherwise. A store that
            // permitted personal keys before billing had answered would spend
            // somebody's own credit for the moments between launch and the
            // first status call.
            own_allowed: std::sync::atomic::AtomicBool::new(false),
            prefer_own: std::sync::atomic::AtomicBool::new(false),
            leased: std::sync::RwLock::new(BTreeMap::new()),
            base_urls,
            hosted: std::sync::RwLock::new(None),
        };
        store.resolve();
        store
    }

    /// Recompute which key each provider would actually use.
    ///
    /// # The rule
    ///
    /// A Lifetime account's own key wins. Everything else falls back to the
    /// product's key from the environment.
    ///
    /// This is the opposite precedence to the one this store started with, and
    /// the reason is that the two keys stopped meaning the same thing. When
    /// both were "a key somebody configured", the exported one winning was
    /// right: it is the more explicit act. Now the environment holds the
    /// *product's* key — the one pay-as-you-go minutes are billed against —
    /// and the stored one belongs to the person. Somebody who pastes their own
    /// key expects their own key to be used, and letting the shipped one
    /// quietly win would bill the product for work they meant to pay for
    /// themselves.
    fn resolve(&self) {
        // Allowed *and* asked for. See `prefer_own`.
        let own_allowed = self.own_key_allowed() && self.prefers_own_keys();
        let own = self
            .own
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let leased = self
            .leased
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        // The order is the commercial arrangement, written out.
        //
        // A key the person supplied wins, because they supplied it and they are
        // paying the provider for it. Then a lease, because a metered account
        // bought inference as part of the minute. The environment is last and
        // is the development path: a `.env` on a workstation, never present in
        // a shipped install.
        let hosted = self
            .hosted
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let mut resolved = BTreeMap::new();
        for provider in Provider::ALL {
            // Signed in to JobBlynt: the cloud providers go through its gateway,
            // which picks the plan's base keys or the account's own stored key
            // and meters them. Nothing on this machine can take that decision
            // away from the server — not a key in the vault, not one in `.env`.
            if let (Some(route), true) = (hosted.as_ref(), Self::via_gateway(*provider)) {
                resolved.insert(
                    *provider,
                    Credential {
                        value: route.token.clone(),
                        source: SecretSource::Hosted,
                    },
                );
                continue;
            }
            let personal = own_allowed.then(|| own.get(provider)).flatten();
            let found = personal
                .map(|value| Credential {
                    value: value.clone(),
                    source: SecretSource::CredentialManager,
                })
                .or_else(|| {
                    leased.get(provider).map(|value| Credential {
                        value: value.clone(),
                        source: SecretSource::Leased,
                    })
                })
                .or_else(|| {
                    self.product.get(provider).map(|value| Credential {
                        value: value.clone(),
                        source: SecretSource::Environment,
                    })
                });
            if let Some(credential) = found {
                resolved.insert(*provider, credential);
            }
        }

        tracing::info!(
            configured = ?resolved.keys().map(|provider| provider.as_str()).collect::<Vec<_>>(),
            own_allowed,
            own_keys = own.len(),
            leased_keys = leased.len(),
            "provider credentials resolved"
        );
        drop(leased);
        drop(own);

        let mut held = self
            .credentials
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *held = resolved;
    }

    /// Replace every leased key with what the billing service just handed over.
    ///
    /// A whole-set replacement rather than a merge, so a provider whose key the
    /// service has stopped leasing stops being usable here too. Merging would
    /// leave a withdrawn key in place indefinitely, which is the one thing a
    /// lease must not do.
    pub fn set_leased_keys(&self, keys: BTreeMap<Provider, String>) {
        {
            let mut held = self
                .leased
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *held == keys {
                // Nothing changed, which is the ordinary case on renewal. Skip
                // the log line and the resolution rather than announcing a
                // credential change every period.
                return;
            }
            *held = keys;
        }
        self.resolve();
    }

    /// Drop every leased key.
    ///
    /// Called on sign-out and when the entitlement goes away. A lease outliving
    /// the entitlement it was granted for is the failure this exists to
    /// prevent — the account stops paying and the key keeps working.
    pub fn clear_leased_keys(&self) {
        let had_any = {
            let mut held = self
                .leased
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let had_any = !held.is_empty();
            held.clear();
            had_any
        };
        if had_any {
            tracing::info!("leased provider keys dropped");
            self.resolve();
        }
    }

    /// Whether a leased key is currently held for this provider.
    pub fn has_leased_key(&self, provider: Provider) -> bool {
        self.leased
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&provider)
    }

    /// Whether this person has asked for their own keys to be used.
    pub fn prefers_own_keys(&self) -> bool {
        // Community Edition: the person's own key is the only key there is.
        crate::edition::COMMUNITY || self.prefer_own.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Record the choice and put it into effect.
    ///
    /// Re-resolves only on a change, so the settings screen polling this cannot
    /// churn the credential map or fill the log with a credential change that
    /// did not happen.
    pub fn set_prefers_own_keys(&self, prefer: bool) {
        let previous = self
            .prefer_own
            .swap(prefer, std::sync::atomic::Ordering::SeqCst);
        if previous != prefer {
            tracing::info!(prefer, "provider key preference changed");
            self.resolve();
        }
    }

    /// Whether the signed-in account may use keys of its own.
    pub fn own_key_allowed(&self) -> bool {
        crate::edition::COMMUNITY || self.own_allowed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Record whether this account is entitled to use its own keys.
    ///
    /// Called when the entitlement is known or changes. Losing the entitlement
    /// stops the key being *used* and does not delete it: somebody who lapses
    /// and renews should find it still there, and an application that destroys
    /// a credential because a subscription state changed is one nobody should
    /// trust with the next one.
    pub fn set_own_key_allowed(&self, allowed: bool) {
        let previous = self
            .own_allowed
            .swap(allowed, std::sync::atomic::Ordering::SeqCst);
        if previous != allowed {
            tracing::info!(allowed, "personal provider keys are now in use or not");
            self.resolve();
        }
    }

    /// Whether this account has a key of its own stored for `provider`.
    ///
    /// Regardless of whether it may be used, so the UI can say "you have one,
    /// and it is not being used" rather than pretending it is absent.
    pub fn has_own_key(&self, provider: Provider) -> bool {
        self.own
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&provider)
    }

    /// Swap in the credentials of whoever is now signed in.
    ///
    /// Called on every auth status change. Signing out drops the keys from
    /// memory as well as from use, so the next person neither sees them nor
    /// spends against them.
    ///
    /// The entitlement flag is deliberately cleared here rather than carried
    /// over. It belongs to the account that just left, and the next status call
    /// sets it for whoever arrived — until then the product's keys are used,
    /// which is the safe direction.
    pub fn reload_for(&self, subject: Option<&str>) {
        // Only the personal half is swapped. The product's keys belong to the
        // installation rather than to whoever is signed in, and re-reading them
        // here would let a `.env` edited mid-session take effect at a moment
        // nobody chose.
        let next = Self::load_for(subject);
        let replacement = next
            .own
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let mut held = self
                .own
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *held = replacement;
        }
        self.own_allowed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.resolve();
    }

    /// Construct a store directly, without touching the environment.
    ///
    /// Used by the test suites, which need a store pointing at a local server
    /// rather than at a real provider.
    pub fn from_pairs(pairs: impl IntoIterator<Item = (Provider, String)>) -> Self {
        // A fixture supplies the *product's* keys — the pay-as-you-go case, and
        // the one most tests are about. A test that needs a personal key stores
        // one and grants the entitlement.
        let product: BTreeMap<Provider, String> = pairs.into_iter().collect();
        let base_urls = Provider::ALL
            .iter()
            .map(|provider| (*provider, provider.default_base_url().to_owned()))
            .collect();
        let store = Self {
            credentials: std::sync::RwLock::new(BTreeMap::new()),
            product,
            own: std::sync::RwLock::new(BTreeMap::new()),
            own_allowed: std::sync::atomic::AtomicBool::new(false),
            prefer_own: std::sync::atomic::AtomicBool::new(false),
            leased: std::sync::RwLock::new(BTreeMap::new()),
            base_urls,
            hosted: std::sync::RwLock::new(None),
        };
        store.resolve();
        store
    }

    /// Seed a personal key without touching the OS credential vault.
    ///
    /// Tests need the resolution rule, not Windows Credential Manager — and a
    /// suite that wrote real vault entries would fight the credential-store
    /// tests that already serialise against it.
    #[cfg(test)]
    pub(crate) fn set_own_key_for_test(&self, provider: Provider, value: &str) {
        self.own
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(provider, value.to_owned());
        self.resolve();
    }

    /// Point a provider at a different base URL.
    #[must_use]
    pub fn with_base_url(mut self, provider: Provider, base_url: impl Into<String>) -> Self {
        self.base_urls.insert(provider, base_url.into());
        self
    }

    /// Returns an owned key rather than a borrow.
    ///
    /// The credentials live behind a lock so they can be swapped when the
    /// session changes, and a value behind a lock cannot be lent out past the
    /// guard. Callers were already cloning at four of the six call sites.
    pub fn api_key(&self, provider: Provider) -> Result<String> {
        if let Some(credential) = self.read_credentials().get(&provider) {
            return Ok(credential.value.clone());
        }
        // A local server ignores the value, but the OpenAI request shape wants
        // the header present — omitting it makes some reverse proxies answer
        // 401 with nothing useful in the body. So a fixed, obviously
        // not-secret placeholder goes out rather than an error, and the user
        // is never asked for a key that does not exist.
        //
        // Only when nothing was configured: somebody who *has* put a real
        // token in front of their local server keeps it.
        if !provider.needs_credential() {
            return Ok(Provider::LOCAL_PLACEHOLDER_KEY.to_owned());
        }
        Err(AppError::MissingCredential {
            provider: provider.as_str(),
            env_var: provider.env_var(),
        })
    }

    pub fn base_url(&self, provider: Provider) -> String {
        let routed = self
            .read_credentials()
            .get(&provider)
            .is_some_and(|credential| credential.source == SecretSource::Hosted);
        if routed {
            if let Some(route) = self
                .hosted
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
            {
                return format!(
                    "{}/jbw/ai/{}/v1",
                    route.base.trim_end_matches('/'),
                    provider.as_str()
                );
            }
        }
        self.base_urls
            .get(&provider)
            .map_or_else(|| provider.default_base_url().to_owned(), Clone::clone)
    }

    /// Whether a provider's calls go through the JobBlynt gateway when an
    /// account is signed in. The local providers never leave the machine.
    pub const fn via_gateway(provider: Provider) -> bool {
        matches!(provider, Provider::OpenAi | Provider::OpenRouter)
    }

    /// Route the cloud providers through the gateway with this access token,
    /// or stop doing so (`None`, on sign-out). Re-resolves only on a change.
    pub fn set_hosted(&self, route: Option<HostedRoute>) {
        {
            let mut held = self
                .hosted
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let same = match (&*held, &route) {
                (Some(a), Some(b)) => a.token == b.token && a.base == b.base,
                (None, None) => true,
                _ => false,
            };
            if same {
                return;
            }
            *held = route;
        }
        self.resolve();
    }

    pub fn is_hosted(&self) -> bool {
        self.hosted
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Whether this provider can be used.
    ///
    /// A local server needs no key, so it is always "configured": there is
    /// nothing for the user to paste, and reporting it as unconfigured would
    /// send them looking for a key that does not exist. Whether it is
    /// *reachable* is a different question, answered by probing it.
    pub fn is_configured(&self, provider: Provider) -> bool {
        !provider.needs_credential() || self.read_credentials().contains_key(&provider)
    }

    /// Presence report for the settings UI. Contains no secret material.
    pub fn status(&self) -> Vec<CredentialStatus> {
        Provider::ALL
            .iter()
            .map(|provider| CredentialStatus {
                provider: *provider,
                configured: self.is_configured(*provider),
                source: self
                    .read_credentials()
                    .get(provider)
                    .map(|credential| credential.source),
                env_var: provider.env_var(),
                base_url: self.base_url(*provider),
                has_own_key: self.has_own_key(*provider),
                own_key_allowed: self.own_key_allowed(),
                has_leased_key: self.has_leased_key(*provider),
                prefers_own_keys: self.prefers_own_keys(),
            })
            .collect()
    }

    /// Replace occurrences of any known credential in `text` with a marker.
    ///
    /// Used before anything reaches a log file or the outbound inspector.
    pub fn redact(&self, text: &str) -> String {
        let mut redacted = text.to_owned();
        for credential in self.read_credentials().values() {
            if credential.value.len() >= 8 {
                redacted = redacted.replace(&credential.value, "[redacted]");
            }
        }
        redacted
    }
}

/// Deliberately prints presence only.
impl fmt::Debug for SecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut builder = f.debug_struct("SecretStore");
        for provider in Provider::ALL {
            builder.field(
                provider.as_str(),
                if self.is_configured(*provider) {
                    &"<set>"
                } else {
                    &"<unset>"
                },
            );
        }
        builder.finish()
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> SecretStore {
        SecretStore::from_pairs([(Provider::OpenAi, "sk-test-abcdefghijklmnop".to_owned())])
    }

    /// Signed in to JobBlynt, the cloud providers go through its gateway with
    /// the account's token — whatever keys this machine holds — and the base
    /// URL follows the credential. Local providers never do.
    #[test]
    fn a_signed_in_account_routes_cloud_calls_through_the_gateway() {
        let store =
            SecretStore::from_pairs([(Provider::OpenAi, "sk-env-key-abcdefghijk".to_owned())]);
        store.set_own_key_for_test(Provider::OpenRouter, "sk-or-own-key-abcdefghijk");
        store.set_own_key_allowed(true);
        store.set_prefers_own_keys(true);

        store.set_hosted(Some(HostedRoute {
            token: "access-token-123456".to_owned(),
            base: "https://jb.example/jb-auth/".to_owned(),
        }));
        for provider in [Provider::OpenAi, Provider::OpenRouter] {
            assert_eq!(
                store.api_key(provider).expect("a key"),
                "access-token-123456"
            );
            assert_eq!(
                store.base_url(provider),
                format!("https://jb.example/jb-auth/jbw/ai/{}/v1", provider.as_str())
            );
        }
        assert_eq!(
            store.base_url(Provider::Ollama),
            Provider::Ollama.default_base_url()
        );
        let status = store.status();
        assert!(status
            .iter()
            .filter(|s| SecretStore::via_gateway(s.provider))
            .all(|s| s.source == Some(SecretSource::Hosted)));
        assert!(!serde_json::to_string(&status)
            .unwrap()
            .contains("access-token-123456"));
        assert_eq!(
            store.redact("Bearer access-token-123456"),
            "Bearer [redacted]"
        );

        // Signing out puts everything back the way it was.
        store.set_hosted(None);
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-env-key-abcdefghijk"
        );
        assert_eq!(
            store.base_url(Provider::OpenAi),
            "https://api.openai.com/v1"
        );
    }

    #[test]
    fn debug_output_never_contains_the_value() {
        let rendered = format!("{:?}", store());
        assert!(!rendered.contains("sk-test"));
        assert!(rendered.contains("<set>"));
        assert!(rendered.contains("<unset>"));
    }

    #[test]
    fn missing_credential_error_names_the_variable_to_set() {
        let error = store()
            .api_key(Provider::OpenRouter)
            .expect_err("not configured");
        assert_eq!(error.kind(), "missing_credential");
        assert!(error.to_string().contains("OPENROUTER_API_KEY"));
    }

    #[test]
    fn status_reports_presence_without_leaking_anything() {
        let statuses = store().status();
        let json = serde_json::to_string(&statuses).expect("serialises");
        assert!(!json.contains("sk-test"));
        assert!(json.contains("\"envVar\":\"OPENAI_API_KEY\""));
        assert!(json.contains("\"configured\":true"));
        assert!(json.contains("\"configured\":false"));
    }

    #[test]
    fn redaction_removes_known_keys_from_text() {
        let text = "Authorization: Bearer sk-test-abcdefghijklmnop";
        let redacted = store().redact(text);
        assert_eq!(redacted, "Authorization: Bearer [redacted]");
    }

    #[test]
    fn base_url_falls_back_to_the_provider_default() {
        assert_eq!(
            store().base_url(Provider::OpenAi),
            "https://api.openai.com/v1"
        );
    }

    /// A Lifetime account's own key is the one used.
    ///
    /// The precedence that matters: somebody who pastes their own key expects
    /// it to be used, and letting the shipped one quietly win would bill the
    /// product for work they meant to pay for themselves.
    #[test]
    #[ignore = "Community Edition: the own key is always allowed and preferred"]
    fn an_own_key_wins_over_the_products_when_it_is_allowed() {
        let store = SecretStore::from_pairs([(Provider::OpenAi, "sk-product-key".to_owned())]);
        store.set_own_key_for_test(Provider::OpenAi, "sk-my-own-key");

        // Not entitled yet: the product pays.
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-product-key"
        );
        assert_eq!(store.status()[0].source, Some(SecretSource::Environment));

        // Entitled, and asked for. Both are required — see the test below.
        store.set_own_key_allowed(true);
        store.set_prefers_own_keys(true);
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-my-own-key"
        );
        assert_eq!(
            store
                .status()
                .iter()
                .find(|entry| entry.provider == Provider::OpenAi)
                .expect("openai")
                .source,
            Some(SecretSource::CredentialManager)
        );
    }

    /// Being allowed to use your own key is not the same as choosing to.
    ///
    /// The selector a Lifetime account gets. Both tiers start on the product's
    /// keys; Lifetime can switch, and until it does, a key sitting in the vault
    /// changes nothing. The failure this prevents is somebody pasting a key to
    /// see whether it is accepted and silently starting to spend their own
    /// credit.
    #[test]
    #[ignore = "Community Edition: the own key is always allowed and preferred"]
    fn an_entitled_account_that_has_not_asked_stays_on_the_products_key() {
        let store = SecretStore::from_pairs([(Provider::OpenAi, "sk-product-key".to_owned())]);
        store.set_own_key_for_test(Provider::OpenAi, "sk-my-own-key");
        store.set_own_key_allowed(true);

        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-product-key"
        );
        // ...and the screen can say the key is there and unused, rather than
        // implying it was not saved.
        assert!(store.has_own_key(Provider::OpenAi));
        assert!(store.own_key_allowed());
        assert!(!store.prefers_own_keys());
    }

    /// The selector switches back, too.
    #[test]
    #[ignore = "Community Edition: the own key is always allowed and preferred"]
    fn turning_the_selector_off_returns_to_the_products_key() {
        let store = SecretStore::from_pairs([(Provider::OpenAi, "sk-product-key".to_owned())]);
        store.set_own_key_for_test(Provider::OpenAi, "sk-my-own-key");
        store.set_own_key_allowed(true);
        store.set_prefers_own_keys(true);
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-my-own-key"
        );

        store.set_prefers_own_keys(false);
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-product-key"
        );
        // The key itself is untouched. A selector is not a delete button.
        assert!(store.has_own_key(Provider::OpenAi));
    }

    /// Choosing your own keys without holding one falls back per provider.
    ///
    /// Somebody with an OpenAI key and no OpenRouter key gets their own for the
    /// first and the product's for the second. The alternative — refusing every
    /// provider they have not personally configured — would turn one pasted key
    /// into a broken application.
    #[test]
    fn preferring_own_keys_falls_back_where_there_is_none() {
        let store = SecretStore::from_pairs([]);
        store.set_leased_keys(
            [
                (Provider::OpenAi, "sk-leased-openai".to_owned()),
                (Provider::OpenRouter, "sk-leased-openrouter".to_owned()),
            ]
            .into_iter()
            .collect(),
        );
        store.set_own_key_for_test(Provider::OpenAi, "sk-my-own-openai");
        store.set_own_key_allowed(true);
        store.set_prefers_own_keys(true);

        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-my-own-openai"
        );
        assert_eq!(
            store.api_key(Provider::OpenRouter).expect("a key"),
            "sk-leased-openrouter"
        );
    }

    /// A shipped installer has no `.env`, and a lease is what fills the gap.
    ///
    /// This is the case pay-as-you-go could not ship without. `from_pairs` with
    /// nothing in it is a real install: no environment file beside the binary,
    /// and no key compiled into it.
    #[test]
    fn a_lease_is_the_only_key_a_shipped_install_has() {
        let store = SecretStore::from_pairs([]);
        assert!(store.api_key(Provider::OpenAi).is_err());

        store.set_leased_keys(
            [(Provider::OpenAi, "sk-leased-key".to_owned())]
                .into_iter()
                .collect(),
        );
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-leased-key"
        );
        assert_eq!(
            store
                .status()
                .iter()
                .find(|entry| entry.provider == Provider::OpenAi)
                .expect("openai")
                .source,
            Some(SecretSource::Leased)
        );
    }

    /// An own key still wins over a lease.
    ///
    /// The two do not normally coexist — leases are metered-only and own keys
    /// are Lifetime-only — but the order has to be right anyway. Somebody who
    /// pasted a key expects it used, and the resolution rule should not depend
    /// on two entitlement checks agreeing.
    #[test]
    fn an_own_key_still_wins_over_a_lease() {
        let store = SecretStore::from_pairs([]);
        store.set_leased_keys(
            [(Provider::OpenAi, "sk-leased-key".to_owned())]
                .into_iter()
                .collect(),
        );
        store.set_own_key_for_test(Provider::OpenAi, "sk-my-own-key");
        store.set_own_key_allowed(true);
        store.set_prefers_own_keys(true);

        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-my-own-key"
        );
        // And the screen can say both things are true rather than implying the
        // lease is absent.
        assert!(store.has_leased_key(Provider::OpenAi));
        assert!(store.has_own_key(Provider::OpenAi));
    }

    /// A lease beats the environment.
    ///
    /// The environment is the development path. On a workstation that has both,
    /// the leased key is the one the service is rotating and the one whose use
    /// it can account for — so it is the one to use.
    #[test]
    fn a_lease_wins_over_a_development_env_file() {
        let store = SecretStore::from_pairs([(Provider::OpenAi, "sk-dev-env-key".to_owned())]);
        store.set_leased_keys(
            [(Provider::OpenAi, "sk-leased-key".to_owned())]
                .into_iter()
                .collect(),
        );
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-leased-key"
        );
    }

    /// Signing out drops the lease.
    ///
    /// The failure this prevents: an account stops paying, or somebody else
    /// signs in on the same machine, and the previous lease is still sitting in
    /// memory spending the product's money.
    #[test]
    fn clearing_leases_stops_them_being_used() {
        let store = SecretStore::from_pairs([]);
        store.set_leased_keys(
            [(Provider::OpenAi, "sk-leased-key".to_owned())]
                .into_iter()
                .collect(),
        );
        assert!(store.api_key(Provider::OpenAi).is_ok());

        store.clear_leased_keys();
        assert!(store.api_key(Provider::OpenAi).is_err());
        assert!(!store.has_leased_key(Provider::OpenAi));
    }

    /// A withdrawn provider stops being usable, rather than lingering.
    ///
    /// `set_leased_keys` replaces the whole set on purpose. Merging would leave
    /// a key the service has stopped handing out in place indefinitely, which
    /// is the one thing a lease must not do.
    #[test]
    fn a_lease_that_stops_being_offered_stops_being_held() {
        let store = SecretStore::from_pairs([]);
        store.set_leased_keys(
            [
                (Provider::OpenAi, "sk-openai".to_owned()),
                (Provider::OpenRouter, "sk-openrouter".to_owned()),
            ]
            .into_iter()
            .collect(),
        );
        assert!(store.has_leased_key(Provider::OpenRouter));

        // The next lease offers only OpenAI.
        store.set_leased_keys(
            [(Provider::OpenAi, "sk-openai".to_owned())]
                .into_iter()
                .collect(),
        );
        assert!(store.has_leased_key(Provider::OpenAi));
        assert!(!store.has_leased_key(Provider::OpenRouter));
        assert!(store.api_key(Provider::OpenRouter).is_err());
    }

    /// A leased key is redacted from anything it might be logged into.
    ///
    /// It is a live credential in process memory, and the inspector and the log
    /// both pass through `redact`. A key that arrived over the network rather
    /// than from the vault must not be the one that slips through.
    #[test]
    fn a_leased_key_is_redacted_like_any_other() {
        let store = SecretStore::from_pairs([]);
        store.set_leased_keys(
            [(Provider::OpenAi, "sk-leased-secret-value".to_owned())]
                .into_iter()
                .collect(),
        );
        let redacted = store.redact("Authorization: Bearer sk-leased-secret-value");
        assert!(!redacted.contains("sk-leased-secret-value"), "{redacted}");
    }

    /// Pay-as-you-go runs on the product's key even when one of its own exists.
    ///
    /// An account can hold a key from when it had Lifetime. It must not be used
    /// while the account is metered — that is what the minute is buying.
    #[test]
    #[ignore = "Community Edition: the own key is always allowed and preferred"]
    fn a_metered_account_uses_the_products_key_despite_having_its_own() {
        let store = SecretStore::from_pairs([(Provider::OpenAi, "sk-product-key".to_owned())]);
        store.set_own_key_for_test(Provider::OpenAi, "sk-my-own-key");
        store.set_own_key_allowed(false);

        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-product-key"
        );
        // ...and the UI can still say the key is there, rather than pretending
        // it is not.
        assert!(store.has_own_key(Provider::OpenAi));
        assert!(!store.own_key_allowed());
    }

    /// Losing the entitlement stops a key being used and does not delete it.
    ///
    /// Somebody who lapses and renews should find it still there. An
    /// application that destroys a credential because a subscription state
    /// changed is one nobody should trust with the next one.
    #[test]
    #[ignore = "Community Edition: the own key is always allowed and preferred"]
    fn losing_the_entitlement_keeps_the_key_and_stops_using_it() {
        let store = SecretStore::from_pairs([(Provider::OpenAi, "sk-product-key".to_owned())]);
        store.set_own_key_for_test(Provider::OpenAi, "sk-my-own-key");

        // Chosen once, and the choice outlives the entitlement below.
        store.set_prefers_own_keys(true);
        store.set_own_key_allowed(true);
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-my-own-key"
        );

        store.set_own_key_allowed(false);
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-product-key"
        );
        assert!(store.has_own_key(Provider::OpenAi), "the key was deleted");

        store.set_own_key_allowed(true);
        assert_eq!(
            store.api_key(Provider::OpenAi).expect("a key"),
            "sk-my-own-key",
            "renewing should not require pasting it again, or choosing again"
        );
        assert!(
            store.prefers_own_keys(),
            "a lapse must not silently reset the choice"
        );
    }

    /// With no product key, an unentitled account has nothing to fall back to.
    #[test]
    #[ignore = "Community Edition: the own key is always allowed and preferred"]
    fn without_a_product_key_a_metered_account_has_none() {
        let store = SecretStore::from_pairs([]);
        store.set_own_key_for_test(Provider::OpenAi, "sk-my-own-key");
        store.set_own_key_allowed(false);

        assert!(store.api_key(Provider::OpenAi).is_err());
        assert!(!store.is_configured(Provider::OpenAi));
    }

    /// A local runtime is unaffected by any of this.
    ///
    /// It needs no key from anybody, so entitlement cannot make it unusable.
    #[test]
    fn a_local_runtime_needs_no_entitlement() {
        let store = SecretStore::from_pairs([]);
        store.set_own_key_allowed(false);

        assert!(store.is_configured(Provider::Lizard));
        assert_eq!(
            store.api_key(Provider::Lizard).expect("a placeholder"),
            Provider::LOCAL_PLACEHOLDER_KEY
        );
    }

    /// The store starts closed.
    ///
    /// A store that permitted personal keys before billing had answered would
    /// spend somebody's own credit for the moments between launch and the first
    /// status call.
    #[test]
    #[ignore = "Community Edition: the own key is always allowed and preferred"]
    fn personal_keys_are_not_used_until_something_says_so() {
        let store = SecretStore::from_pairs([(Provider::OpenAi, "sk-product-key".to_owned())]);
        assert!(!store.own_key_allowed());
    }
}

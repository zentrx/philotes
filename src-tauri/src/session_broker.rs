use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

/// Supported authentication service pools in Philotes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Google,
    Nytimes,
}

impl ProviderId {
    pub const ALL: [ProviderId; 2] = [ProviderId::Google, ProviderId::Nytimes];

    pub const fn as_str(&self) -> &'static str {
        match self {
            ProviderId::Google => "google",
            ProviderId::Nytimes => "nytimes",
        }
    }

    pub const fn display_name(&self) -> &'static str {
        match self {
            ProviderId::Google => "Google",
            ProviderId::Nytimes => "NYTimes",
        }
    }
}

impl FromStr for ProviderId {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "google" => Ok(ProviderId::Google),
            "nytimes" => Ok(ProviderId::Nytimes),
            other => Err(format!("unsupported provider pool: {other}")),
        }
    }
}

/// Explicit authentication state tracked by the session broker.
/// Never derived from localized web UI labels.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AuthState {
    #[default]
    SignedOut,
    PendingAuth,
    Authenticated,
    AuthError {
        reason: String,
    },
}

/// Account card / session record coordinated by the lightweight session broker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionRecord {
    pub account_id: String,
    pub provider: ProviderId,
    pub display_name: String,
    pub username: String,
    pub profile_id: String,
    pub active: bool,
    pub default: bool,
    #[serde(default)]
    pub auth_state: AuthState,
    pub created_at_ms: u64,
}

/// Request payload for creating a new swappable Auth Card in a service pool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewSessionAccount {
    pub provider: ProviderId,
    pub display_name: String,
    pub username: String,
    pub profile_id: Option<String>,
}

/// Result of switching the active account in a provider pool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountSwitchOutcome {
    pub provider: ProviderId,
    pub previous_active_id: Option<String>,
    pub current_active: Option<SessionRecord>,
}

/// Read-only pool snapshot exposed to the shell Settings UI and Supervisor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServicePoolSnapshot {
    pub provider: ProviderId,
    pub display_name: String,
    pub active_account_id: Option<String>,
    pub default_account_id: Option<String>,
    pub accounts: Vec<SessionRecord>,
}

/// Aggregate session broker snapshot across all provider pools.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionBrokerSnapshot {
    pub storage_root: Option<String>,
    pub pools: Vec<ServicePoolSnapshot>,
    pub total_accounts: usize,
}

/// Filesystem paths owned by a persistent SessionBroker instance.
#[derive(Debug, Clone)]
pub struct SessionPaths {
    pub root_dir: PathBuf,
    pub accounts_file: PathBuf,
    pub settings_file: PathBuf,
    pub profiles_dir: PathBuf,
}

impl SessionPaths {
    pub fn from_root(root_dir: PathBuf) -> Self {
        let accounts_file = root_dir.join("accounts.json");
        let settings_file = root_dir.join("settings.json");
        let profiles_dir = root_dir.join("profiles");
        Self {
            root_dir,
            accounts_file,
            settings_file,
            profiles_dir,
        }
    }

    /// Resolves the default isolated Tauri rewrite configuration directory.
    ///
    /// Uses `PHILOTES_CONFIG_DIR` when explicitly set, otherwise defaults to
    /// `<config_dir>/philotes-tauri` so existing pre-rewrite `~/.config/philotes/`
    /// profiles and tokens are never modified or overwritten.
    pub fn resolve_default() -> Self {
        if let Ok(explicit) = std::env::var("PHILOTES_CONFIG_DIR") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                return Self::from_root(PathBuf::from(trimmed));
            }
        }

        let base = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("philotes-tauri");
        Self::from_root(base)
    }

    pub fn profile_dir(&self, profile_id: &str) -> PathBuf {
        self.profiles_dir.join(profile_id)
    }

    pub fn profile_webview_data_dir(&self, profile_id: &str) -> PathBuf {
        self.profile_dir(profile_id).join("webview-data")
    }

    pub fn default_profile_symlink(&self, provider: ProviderId) -> PathBuf {
        self.profiles_dir
            .join(format!("{}-default", provider.as_str()))
    }
}

#[derive(Debug, Default)]
struct BrokerInner {
    sessions: HashMap<String, SessionRecord>,
    sequence: u64,
}

/// Lightweight session broker coordinating provider pools, swappable accounts,
/// auth state, and isolated profile storage paths without embedding a web runtime.
#[derive(Debug, Clone)]
pub struct SessionBroker {
    inner: Arc<Mutex<BrokerInner>>,
    paths: Option<SessionPaths>,
}

impl Default for SessionBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionBroker {
    /// Creates an in-memory session broker (ideal for isolated unit tests).
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(BrokerInner::default())),
            paths: None,
        }
    }

    /// Opens a persistent session broker rooted at `root_dir`.
    /// Loads saved accounts, enforces startup default-as-active rules, and syncs
    /// provider default profile symlinks.
    pub fn open(root_dir: PathBuf) -> Result<Self, String> {
        let paths = SessionPaths::from_root(root_dir);
        fs::create_dir_all(&paths.profiles_dir).map_err(|err| {
            format!(
                "failed to create session profiles directory {}: {err}",
                paths.profiles_dir.display()
            )
        })?;

        let loaded: Vec<SessionRecord> = if paths.accounts_file.exists() {
            let raw = fs::read_to_string(&paths.accounts_file).map_err(|err| {
                format!(
                    "failed to read accounts file {}: {err}",
                    paths.accounts_file.display()
                )
            })?;
            serde_json::from_str(&raw).map_err(|err| {
                format!(
                    "failed to parse accounts file {}: {err}",
                    paths.accounts_file.display()
                )
            })?
        } else {
            Vec::new()
        };

        let mut inner = BrokerInner::default();
        for record in loaded {
            inner.sessions.insert(record.account_id.clone(), record);
        }

        let broker = Self {
            inner: Arc::new(Mutex::new(inner)),
            paths: Some(paths),
        };
        broker.apply_defaults_on_load()?;
        Ok(broker)
    }

    pub fn paths(&self) -> Option<&SessionPaths> {
        self.paths.as_ref()
    }

    /// Registers a caller-constructed `SessionRecord`, enforcing per-pool single-active
    /// and default invariants.
    pub fn register(&self, mut record: SessionRecord) -> Result<SessionRecord, String> {
        validate_non_empty(&record.account_id, "account_id")?;
        validate_non_empty(&record.username, "username")?;

        let mut inner = lock_unpoison(&self.inner);
        if inner.sessions.contains_key(&record.account_id) {
            return Err(format!("account already registered: {}", record.account_id));
        }

        record.profile_id = unique_profile_id(
            record.provider,
            if record.profile_id.trim().is_empty() {
                &record.username
            } else {
                &record.profile_id
            },
            &inner.sessions,
        );
        if record.created_at_ms == 0 {
            inner.sequence += 1;
            record.created_at_ms = now_ms().saturating_add(inner.sequence);
        }

        let provider = record.provider;
        let has_existing_in_pool = inner
            .sessions
            .values()
            .any(|existing| existing.provider == provider);

        // Rule: newly created card becomes active in its provider pool.
        for existing in inner.sessions.values_mut() {
            if existing.provider == provider {
                existing.active = false;
            }
        }
        record.active = true;

        // Rule: first card in a pool becomes default; subsequent cards preserve the current default
        // unless explicitly requested and no default exists yet.
        if !has_existing_in_pool {
            record.default = true;
        } else if record.default {
            for existing in inner.sessions.values_mut() {
                if existing.provider == provider {
                    existing.default = false;
                }
            }
        } else if !inner
            .sessions
            .values()
            .any(|existing| existing.provider == provider && existing.default)
        {
            record.default = true;
        }

        inner
            .sessions
            .insert(record.account_id.clone(), record.clone());
        self.persist_locked(&inner)?;
        self.ensure_profile_layout_locked(&inner, provider)?;
        Ok(record)
    }

    /// Creates and registers a new swappable account card in the given service pool.
    pub fn add_account(&self, request: NewSessionAccount) -> Result<SessionRecord, String> {
        let username = request.username.trim();
        validate_non_empty(username, "username")?;
        let display_name = if request.display_name.trim().is_empty() {
            username.to_string()
        } else {
            request.display_name.trim().to_string()
        };

        let (account_id, created_at_ms) = {
            let mut inner = lock_unpoison(&self.inner);
            inner.sequence += 1;
            let ts = now_ms();
            let id = format!("{}_{}_{}", request.provider.as_str(), ts, inner.sequence);
            (id, ts.saturating_add(inner.sequence))
        };

        let record = SessionRecord {
            account_id,
            provider: request.provider,
            display_name,
            username: username.to_string(),
            profile_id: request.profile_id.unwrap_or_default(),
            active: true,
            default: false,
            auth_state: AuthState::PendingAuth,
            created_at_ms,
        };
        self.register(record)
    }

    pub fn resolve(&self, account_id: &str) -> Option<SessionRecord> {
        lock_unpoison(&self.inner).sessions.get(account_id).cloned()
    }

    /// Returns the currently active account card for a provider pool, or `None`
    /// if the pool has zero accounts (triggering Splash View in the shell).
    pub fn active_for_provider(&self, provider: ProviderId) -> Option<SessionRecord> {
        let inner = lock_unpoison(&self.inner);
        let pool_accounts = sorted_pool_accounts(&inner.sessions, provider);
        pool_accounts
            .iter()
            .find(|card| card.active)
            .or_else(|| pool_accounts.iter().find(|card| card.default))
            .or_else(|| pool_accounts.first())
            .cloned()
    }

    pub fn default_for_provider(&self, provider: ProviderId) -> Option<SessionRecord> {
        let inner = lock_unpoison(&self.inner);
        sorted_pool_accounts(&inner.sessions, provider)
            .into_iter()
            .find(|card| card.default)
    }

    /// Activates the specified card within its provider pool, deactivating all other
    /// cards in that pool without affecting other provider pools.
    pub fn set_active(&self, account_id: &str) -> Result<AccountSwitchOutcome, String> {
        let mut inner = lock_unpoison(&self.inner);
        let provider = inner
            .sessions
            .get(account_id)
            .map(|rec| rec.provider)
            .ok_or_else(|| format!("account not found: {account_id}"))?;

        let previous_active_id = inner
            .sessions
            .values()
            .find(|rec| rec.provider == provider && rec.active)
            .map(|rec| rec.account_id.clone());

        for rec in inner.sessions.values_mut() {
            if rec.provider == provider {
                rec.active = rec.account_id == account_id;
            }
        }

        let current_active = inner.sessions.get(account_id).cloned();
        self.persist_locked(&inner)?;
        Ok(AccountSwitchOutcome {
            provider,
            previous_active_id,
            current_active,
        })
    }

    /// Marks the specified card as default for its provider pool and refreshes the
    /// `<provider>-default` profile symlink.
    pub fn set_default(&self, account_id: &str) -> Result<SessionRecord, String> {
        let mut inner = lock_unpoison(&self.inner);
        let provider = inner
            .sessions
            .get(account_id)
            .map(|rec| rec.provider)
            .ok_or_else(|| format!("account not found: {account_id}"))?;

        for rec in inner.sessions.values_mut() {
            if rec.provider == provider {
                rec.default = rec.account_id == account_id;
            }
        }

        let updated = inner.sessions.get(account_id).cloned().unwrap();
        self.persist_locked(&inner)?;
        self.ensure_profile_layout_locked(&inner, provider)?;
        Ok(updated)
    }

    /// Updates explicit authentication status for an account card.
    pub fn set_auth_state(
        &self,
        account_id: &str,
        auth_state: AuthState,
    ) -> Result<SessionRecord, String> {
        let mut inner = lock_unpoison(&self.inner);
        let record = inner
            .sessions
            .get_mut(account_id)
            .ok_or_else(|| format!("account not found: {account_id}"))?;
        record.auth_state = auth_state;
        let cloned = record.clone();
        self.persist_locked(&inner)?;
        Ok(cloned)
    }

    /// Removes an account card, promoting the oldest remaining card in its provider
    /// pool to default when the deleted card was default, and promoting a fallback
    /// active card if the deleted card was active.
    pub fn remove(&self, account_id: &str) -> Result<(SessionRecord, AccountSwitchOutcome), String> {
        let mut inner = lock_unpoison(&self.inner);
        let removed = inner
            .sessions
            .remove(account_id)
            .ok_or_else(|| format!("account not found: {account_id}"))?;
        let provider = removed.provider;

        let remaining_ids: Vec<String> = sorted_pool_accounts(&inner.sessions, provider)
            .into_iter()
            .map(|card| card.account_id)
            .collect();

        if removed.default {
            if let Some(oldest_id) = remaining_ids.first() {
                if let Some(card) = inner.sessions.get_mut(oldest_id) {
                    card.default = true;
                }
            }
        }

        let previous_active_id = if removed.active {
            Some(removed.account_id.clone())
        } else {
            inner
                .sessions
                .values()
                .find(|card| card.provider == provider && card.active)
                .map(|card| card.account_id.clone())
        };

        if removed.active {
            let next_active_id = inner
                .sessions
                .values()
                .find(|card| card.provider == provider && card.default)
                .map(|card| card.account_id.clone())
                .or_else(|| remaining_ids.first().cloned());

            if let Some(next_id) = next_active_id {
                if let Some(card) = inner.sessions.get_mut(&next_id) {
                    card.active = true;
                }
            }
        }

        let current_active = sorted_pool_accounts(&inner.sessions, provider)
            .into_iter()
            .find(|card| card.active);

        self.persist_locked(&inner)?;
        self.ensure_profile_layout_locked(&inner, provider)?;

        Ok((
            removed,
            AccountSwitchOutcome {
                provider,
                previous_active_id,
                current_active,
            },
        ))
    }

    /// Resolves (and creates if backed by disk) the persistent WebView data directory
    /// shared across all tools using this account's profile.
    pub fn profile_webview_data_dir(&self, record: &SessionRecord) -> Result<Option<PathBuf>, String> {
        let Some(paths) = &self.paths else {
            return Ok(None);
        };
        let dir = paths.profile_webview_data_dir(&record.profile_id);
        fs::create_dir_all(&dir).map_err(|err| {
            format!(
                "failed to create webview data dir {}: {err}",
                dir.display()
            )
        })?;
        Ok(Some(dir))
    }

    pub fn count(&self) -> usize {
        lock_unpoison(&self.inner).sessions.len()
    }

    pub fn snapshot(&self) -> SessionBrokerSnapshot {
        let inner = lock_unpoison(&self.inner);
        let pools = ProviderId::ALL
            .into_iter()
            .map(|provider| {
                let accounts = sorted_pool_accounts(&inner.sessions, provider);
                let active_account_id = accounts
                    .iter()
                    .find(|card| card.active)
                    .map(|card| card.account_id.clone());
                let default_account_id = accounts
                    .iter()
                    .find(|card| card.default)
                    .map(|card| card.account_id.clone());
                ServicePoolSnapshot {
                    provider,
                    display_name: provider.display_name().to_string(),
                    active_account_id,
                    default_account_id,
                    accounts,
                }
            })
            .collect();

        SessionBrokerSnapshot {
            storage_root: self
                .paths
                .as_ref()
                .map(|p| p.root_dir.to_string_lossy().into_owned()),
            pools,
            total_accounts: inner.sessions.len(),
        }
    }

    fn apply_defaults_on_load(&self) -> Result<(), String> {
        let mut inner = lock_unpoison(&self.inner);
        let mut modified = false;

        for provider in ProviderId::ALL {
            let pool = sorted_pool_accounts(&inner.sessions, provider);
            if pool.is_empty() {
                continue;
            }

            let default_id = pool
                .iter()
                .find(|card| card.default)
                .map(|card| card.account_id.clone())
                .unwrap_or_else(|| pool[0].account_id.clone());

            for card in inner.sessions.values_mut() {
                if card.provider == provider {
                    let should_be_default = card.account_id == default_id;
                    let should_be_active = card.account_id == default_id;
                    if card.default != should_be_default || card.active != should_be_active {
                        card.default = should_be_default;
                        card.active = should_be_active;
                        modified = true;
                    }
                }
            }
        }

        if modified {
            self.persist_locked(&inner)?;
        }
        for provider in ProviderId::ALL {
            self.ensure_profile_layout_locked(&inner, provider)?;
        }
        Ok(())
    }

    fn persist_locked(&self, inner: &BrokerInner) -> Result<(), String> {
        let Some(paths) = &self.paths else {
            return Ok(());
        };
        fs::create_dir_all(&paths.root_dir).map_err(|err| {
            format!(
                "failed to create config directory {}: {err}",
                paths.root_dir.display()
            )
        })?;

        let mut records: Vec<&SessionRecord> = inner.sessions.values().collect();
        records.sort_by(|a, b| {
            a.provider
                .cmp(&b.provider)
                .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
                .then_with(|| a.account_id.cmp(&b.account_id))
        });

        let payload = serde_json::to_string_pretty(&records)
            .map_err(|err| format!("failed to serialize session accounts: {err}"))?;
        atomic_write(&paths.accounts_file, payload.as_bytes())
    }

    fn ensure_profile_layout_locked(
        &self,
        inner: &BrokerInner,
        provider: ProviderId,
    ) -> Result<(), String> {
        let Some(paths) = &self.paths else {
            return Ok(());
        };

        let pool = sorted_pool_accounts(&inner.sessions, provider);
        for card in &pool {
            let dir = paths.profile_webview_data_dir(&card.profile_id);
            fs::create_dir_all(&dir).map_err(|err| {
                format!(
                    "failed to ensure profile directory {}: {err}",
                    dir.display()
                )
            })?;
        }

        let default_card = pool.iter().find(|card| card.default);
        sync_default_symlink(paths, provider, default_card)?;
        Ok(())
    }
}

fn sorted_pool_accounts(
    sessions: &HashMap<String, SessionRecord>,
    provider: ProviderId,
) -> Vec<SessionRecord> {
    let mut cards: Vec<SessionRecord> = sessions
        .values()
        .filter(|card| card.provider == provider)
        .cloned()
        .collect();
    cards.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.account_id.cmp(&b.account_id))
    });
    cards
}

fn validate_non_empty(value: &str, field: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        Err(format!("{field} must not be empty"))
    } else {
        Ok(())
    }
}

fn unique_profile_id(
    provider: ProviderId,
    seed: &str,
    existing: &HashMap<String, SessionRecord>,
) -> String {
    let local_part = seed.split('@').next().unwrap_or(seed);
    let sanitized: String = local_part
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    let slug = if trimmed.is_empty() { "user" } else { trimmed };

    let prefix = format!("{}-", provider.as_str());
    let base = if slug.starts_with(&prefix) {
        slug.to_string()
    } else {
        format!("{prefix}{slug}")
    };

    if !existing.values().any(|rec| rec.profile_id == base) {
        return base;
    }

    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !existing.values().any(|rec| rec.profile_id == candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn atomic_write(path: &Path, content: &[u8]) -> Result<(), String> {
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, content)
        .map_err(|err| format!("failed to write temp file {}: {err}", tmp_path.display()))?;
    fs::rename(&tmp_path, path).map_err(|err| {
        format!(
            "failed to rename {} to {}: {err}",
            tmp_path.display(),
            path.display()
        )
    })
}

#[cfg(unix)]
fn sync_default_symlink(
    paths: &SessionPaths,
    provider: ProviderId,
    default_card: Option<&SessionRecord>,
) -> Result<(), String> {
    use std::os::unix::fs::symlink;

    let link_path = paths.default_profile_symlink(provider);
    if link_path.symlink_metadata().is_ok() {
        fs::remove_file(&link_path).map_err(|err| {
            format!(
                "failed to replace default symlink {}: {err}",
                link_path.display()
            )
        })?;
    }

    if let Some(card) = default_card {
        let target = PathBuf::from(&card.profile_id);
        symlink(&target, &link_path).map_err(|err| {
            format!(
                "failed to symlink {} -> {}: {err}",
                link_path.display(),
                target.display()
            )
        })?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn sync_default_symlink(
    _paths: &SessionPaths,
    _provider: ProviderId,
    _default_card: Option<&SessionRecord>,
) -> Result<(), String> {
    // Non-Unix default profile pointer strategy is deferred with Windows QA.
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Normalizes a pasted NYTimes `NYT-S` session cookie value.
///
/// Accepts either a raw `NYT-S` token value or a `NYT-S=...` cookie snippet
/// (including multi-cookie `Cookie:` header pastes) and rejects empty or control characters.
pub fn normalize_nytimes_session_cookie(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("NYT-S cookie value cannot be empty".to_string());
    }

    let extracted = if let Some(idx) = trimmed.find("NYT-S=") {
        let after = &trimmed[idx + "NYT-S=".len()..];
        after.split(';').next().unwrap_or("").trim()
    } else {
        trimmed.split(';').next().unwrap_or("").trim()
    };

    let unquoted = extracted.trim_matches('"').trim_matches('\'').trim();
    if unquoted.is_empty() {
        return Err("NYT-S cookie value cannot be empty".to_string());
    }
    if unquoted.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err("NYT-S cookie value must not contain whitespace or control characters".to_string());
    }

    Ok(unquoted.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_test_dir(label: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "philotes-broker-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_record(id: &str, provider: ProviderId, username: &str, created_at_ms: u64) -> SessionRecord {
        SessionRecord {
            account_id: id.to_string(),
            provider,
            display_name: username.to_string(),
            username: username.to_string(),
            profile_id: String::new(),
            active: true,
            default: false,
            auth_state: AuthState::Authenticated,
            created_at_ms,
        }
    }

    #[test]
    fn registration_resolution_and_removal() {
        let broker = SessionBroker::new();
        let record = sample_record("account-1", ProviderId::Google, "alice@gmail.com", 100);

        let registered = broker.register(record.clone()).unwrap();
        assert_eq!(broker.count(), 1);
        assert!(registered.active);
        assert!(registered.default);
        assert_eq!(registered.profile_id, "google-alice");
        assert_eq!(broker.resolve("account-1"), Some(registered.clone()));
        assert!(broker.register(record).is_err());

        let (removed, outcome) = broker.remove("account-1").unwrap();
        assert_eq!(removed.account_id, "account-1");
        assert_eq!(outcome.current_active, None);
        assert_eq!(broker.count(), 0);
    }

    #[test]
    fn enforces_single_active_card_per_pool_and_isolates_providers() {
        let broker = SessionBroker::new();
        let g1 = broker
            .register(sample_record("g-1", ProviderId::Google, "work@example.com", 10))
            .unwrap();
        let g2 = broker
            .register(sample_record("g-2", ProviderId::Google, "home@example.com", 20))
            .unwrap();
        let n1 = broker
            .register(sample_record("n-1", ProviderId::Nytimes, "reader@example.com", 30))
            .unwrap();

        // Newly added g2 became active; g1 remained default; n1 is unaffected.
        assert_eq!(
            broker.active_for_provider(ProviderId::Google).map(|r| r.account_id),
            Some(g2.account_id.clone())
        );
        assert_eq!(
            broker.default_for_provider(ProviderId::Google).map(|r| r.account_id),
            Some(g1.account_id.clone())
        );
        assert_eq!(
            broker.active_for_provider(ProviderId::Nytimes).map(|r| r.account_id),
            Some(n1.account_id.clone())
        );

        let switch = broker.set_active("g-1").unwrap();
        assert_eq!(switch.previous_active_id.as_deref(), Some("g-2"));
        assert_eq!(
            switch.current_active.as_ref().map(|r| r.account_id.as_str()),
            Some("g-1")
        );
        assert!(!broker.resolve("g-2").unwrap().active);
        assert!(broker.resolve("n-1").unwrap().active);
    }

    #[test]
    fn deleting_default_promotes_oldest_remaining_and_updates_symlink() {
        let dir = temp_test_dir("promote");
        let broker = SessionBroker::open(dir.clone()).unwrap();

        broker
            .register(sample_record("g-1", ProviderId::Google, "first@example.com", 100))
            .unwrap();
        broker
            .register(sample_record("g-2", ProviderId::Google, "second@example.com", 200))
            .unwrap();
        broker
            .register(sample_record("g-3", ProviderId::Google, "third@example.com", 300))
            .unwrap();

        #[cfg(unix)]
        {
            let link = broker
                .paths()
                .unwrap()
                .default_profile_symlink(ProviderId::Google);
            assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("google-first"));
        }

        // Deleting default g-1 must promote g-2 (oldest remaining).
        broker.remove("g-1").unwrap();
        assert_eq!(
            broker.default_for_provider(ProviderId::Google).map(|r| r.account_id),
            Some("g-2".to_string())
        );

        #[cfg(unix)]
        {
            let link = broker
                .paths()
                .unwrap()
                .default_profile_symlink(ProviderId::Google);
            assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("google-second"));
        }

        // Re-opening from disk loads default card as active.
        let reloaded = SessionBroker::open(dir.clone()).unwrap();
        assert_eq!(
            reloaded.active_for_provider(ProviderId::Google).map(|r| r.account_id),
            Some("g-2".to_string())
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitizes_profile_ids_against_path_traversal() {
        let broker = SessionBroker::new();
        let rec = broker
            .add_account(NewSessionAccount {
                provider: ProviderId::Google,
                display_name: "Test".to_string(),
                username: "../evil/user@example.com".to_string(),
                profile_id: Some("../../escape".to_string()),
            })
            .unwrap();

        assert!(!rec.profile_id.contains(".."));
        assert!(!rec.profile_id.contains('/'));
        assert!(rec.profile_id.starts_with("google-"));
    }

    #[test]
    fn normalizes_raw_and_header_formatted_nyt_s_cookies() {
        assert_eq!(
            normalize_nytimes_session_cookie("  0^abc123.xyz  ").unwrap(),
            "0^abc123.xyz"
        );
        assert_eq!(
            normalize_nytimes_session_cookie("NYT-S=0^tok456; Path=/; Secure").unwrap(),
            "0^tok456"
        );
        assert_eq!(
            normalize_nytimes_session_cookie("nyt-a=foo; NYT-S=\"0^quoted789\"; datadome=bar")
                .unwrap(),
            "0^quoted789"
        );
        assert!(normalize_nytimes_session_cookie("   ").is_err());
        assert!(normalize_nytimes_session_cookie("NYT-S=").is_err());
        assert!(normalize_nytimes_session_cookie("bad\nvalue").is_err());
    }
}

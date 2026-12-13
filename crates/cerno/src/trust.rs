use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use cerno_kernel::authority::{
    Authority, ModelGrant, ProviderKind, TrustBoundary, VerifiedRepoTrust,
};
use cerno_kernel::primitives::ModelPin;
use serde::Deserialize;
use thiserror::Error;

use crate::backend::is_valid_loopback_endpoint;

const DEFAULT_MAX_REQUESTS: u32 = 200;
const DEFAULT_MAX_MICRO_USD: u64 = 500_000;
const DEFAULT_MAX_INPUT_BYTES: usize = 65_536;

#[derive(Debug, Error)]
pub enum TrustError {
    #[error("authority config path must live outside the target repository")]
    ConfigInsideRepository,
    #[error("failed to read out-of-repo authority config")]
    ReadFailed,
    #[error("invalid out-of-repo authority config")]
    InvalidConfig,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ConfigProvider {
    Gemini,
    Typesafe,
}

impl From<ConfigProvider> for ProviderKind {
    fn from(p: ConfigProvider) -> Self {
        match p {
            ConfigProvider::Gemini => Self::Gemini,
            ConfigProvider::Typesafe => Self::TypeSafe,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDefaults {
    #[serde(default = "default_max_requests")]
    max_requests: u32,
    #[serde(default = "default_max_micro_usd")]
    max_micro_usd: u64,
    #[serde(default = "default_max_input_bytes")]
    max_input_bytes: usize,
}

impl Default for RawDefaults {
    fn default() -> Self {
        Self {
            max_requests: DEFAULT_MAX_REQUESTS,
            max_micro_usd: DEFAULT_MAX_MICRO_USD,
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
        }
    }
}

const fn default_max_requests() -> u32 {
    DEFAULT_MAX_REQUESTS
}
const fn default_max_micro_usd() -> u64 {
    DEFAULT_MAX_MICRO_USD
}
const fn default_max_input_bytes() -> usize {
    DEFAULT_MAX_INPUT_BYTES
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLocalModels {
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_loopback_only")]
    loopback_only: bool,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

const fn default_loopback_only() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPersonalWorkspace {
    root_dir: PathBuf,
    remote_host: String,
    remote_owner: String,
    provider: ConfigProvider,
    model: String,
    paid_tier_confirmed: bool,
    #[serde(default)]
    max_requests: Option<u32>,
    #[serde(default)]
    max_micro_usd: Option<u64>,
    #[serde(default)]
    max_input_bytes: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRepoGrant {
    repo_path: PathBuf,
    provider: ConfigProvider,
    model: String,
    paid_tier_confirmed: bool,
    #[serde(default)]
    max_requests: Option<u32>,
    #[serde(default)]
    max_micro_usd: Option<u64>,
    #[serde(default)]
    max_input_bytes: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAuthorityConfig {
    #[serde(default)]
    defaults: RawDefaults,
    #[serde(default)]
    local_models: Option<RawLocalModels>,
    #[serde(default)]
    personal_workspaces: Vec<RawPersonalWorkspace>,
    #[serde(default)]
    repo_grants: Vec<RawRepoGrant>,
}

/// Active backend target authorized by out-of-repo `authority.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizedTarget {
    pub grant: ModelGrant,
    /// Present only for `ProviderKind::LocalSystemOne` (loopback URL verified at load time).
    pub local_endpoint: Option<String>,
}

/// Result of resolving out-of-repo user trust against a specific repository.
#[derive(Clone, Debug)]
pub struct ResolvedTrust {
    pub authority: Authority,
    pub active_target: Option<AuthorizedTarget>,
}

impl ResolvedTrust {
    pub fn offline_default() -> Self {
        Self {
            authority: Authority::offline_default(),
            active_target: None,
        }
    }
}

/// Parses `(host, owner)` from strict SSH (`git@host:owner/repo.git`, `ssh://git@host/owner/repo.git`)
/// or HTTPS (`https://host/owner/repo.git`) Git remote URLs.
/// Rejects untrusted schemes, path traversal (`..`), percent-encoding, query/fragment, and malformed paths.
pub fn parse_remote_host_owner(raw_url: &str) -> Option<(String, String)> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        || trimmed.contains(['\\', '?', '#', '%'])
    {
        return None;
    }

    // SCP-like SSH syntax: `git@github.com:Owner/repo.git`
    if !trimmed.contains("://") {
        let (left, right) = trimmed.split_once(':')?;
        if left.contains('/') || right.starts_with('/') {
            return None;
        }
        let host_raw = if left.contains('@') {
            if left.matches('@').count() != 1 {
                return None;
            }
            let (user, host) = left.split_once('@')?;
            if !is_valid_remote_user(user) {
                return None;
            }
            host
        } else {
            // Without `user@`, require a dotted hostname so drive prefixes like `C:foo/bar` never match.
            if !left.contains('.') {
                return None;
            }
            left
        };
        let host = validate_remote_host(host_raw)?;
        let owner = extract_owner_from_repo_path(right)?;
        return Some((host, owner));
    }

    // Standard URL syntax: `https://github.com/Owner/repo.git` or `ssh://git@github.com:22/Owner/repo`
    let (scheme, after_scheme) = trimmed.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("ssh") {
        return None;
    }
    let (authority_part, path_part) = after_scheme.split_once('/')?;
    if authority_part.is_empty() || authority_part.matches('@').count() > 1 {
        return None;
    }
    let host_port = if let Some((user, hp)) = authority_part.split_once('@') {
        if !is_valid_remote_user(user) {
            return None;
        }
        hp
    } else {
        authority_part
    };
    let host_raw = if let Some((h, port)) = host_port.split_once(':') {
        if port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().is_err()
        {
            return None;
        }
        h
    } else {
        host_port
    };
    let host = validate_remote_host(host_raw)?;
    let owner = extract_owner_from_repo_path(path_part)?;
    Some((host, owner))
}

fn is_valid_remote_user(user: &str) -> bool {
    !user.is_empty()
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn validate_remote_host(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.starts_with('.') || raw.ends_with('.') || raw.contains("..") {
        return None;
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
    {
        return None;
    }
    Some(raw.to_ascii_lowercase())
}

fn extract_owner_from_repo_path(raw_path: &str) -> Option<String> {
    let trimmed = raw_path.strip_suffix('/').unwrap_or(raw_path);
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return None;
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments.len() < 2 {
        return None;
    }
    for seg in &segments {
        if seg.is_empty()
            || *seg == "."
            || *seg == ".."
            || seg.contains([':', '@'])
            || seg.starts_with('-')
        {
            return None;
        }
    }
    Some(segments[0].to_string())
}

fn default_authority_config_path(home_dir: Option<&Path>) -> Option<PathBuf> {
    home_dir.map(|h| h.join(".config").join("cerno").join("authority.toml"))
}

fn canonicalize_if_exists(p: &Path) -> Option<PathBuf> {
    fs::canonicalize(p).ok()
}

// `fs::canonicalize` already resolves symlinks/junctions and exact NTFS on-disk casing via
// `GetFinalPathNameByHandleW` on Windows, so component-wise `Path` comparison avoids conflating
// distinct case-sensitive directories while still matching mixed-case references on standard NTFS.
fn path_is_inside_dir(child: &Path, parent: &Path) -> bool {
    child == parent || child.starts_with(parent)
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    a == b
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct EffectiveBudget {
    max_requests: u32,
    max_micro_usd: u64,
    max_input_bytes: usize,
}

impl EffectiveBudget {
    fn from_entry(
        defaults: &RawDefaults,
        max_requests: Option<u32>,
        max_micro_usd: Option<u64>,
        max_input_bytes: Option<usize>,
    ) -> Self {
        Self {
            max_requests: max_requests.unwrap_or(defaults.max_requests),
            max_micro_usd: max_micro_usd.unwrap_or(defaults.max_micro_usd),
            max_input_bytes: max_input_bytes.unwrap_or(defaults.max_input_bytes),
        }
    }

    const fn min_with(self, other: Self) -> Self {
        Self {
            max_requests: if self.max_requests < other.max_requests {
                self.max_requests
            } else {
                other.max_requests
            },
            max_micro_usd: if self.max_micro_usd < other.max_micro_usd {
                self.max_micro_usd
            } else {
                other.max_micro_usd
            },
            max_input_bytes: if self.max_input_bytes < other.max_input_bytes {
                self.max_input_bytes
            } else {
                other.max_input_bytes
            },
        }
    }
}

struct MatchedExternal {
    target: AuthorizedTarget,
    budget: EffectiveBudget,
}

/// Loads and evaluates out-of-repo `~/.config/cerno/authority.toml` (ADR-0005 §5).
///
/// - Missing default file -> returns `Authority::offline_default()` (zero egress).
/// - Config path inside `repo_root` -> rejected (`ConfigInsideRepository`, Exit 2).
/// - Relative `root_dir` / `repo_path` entries -> rejected (`InvalidConfig`, Exit 2).
/// - `[[personal_workspaces]]` requires BOTH canonical local `root_dir` containment AND
///   `origin` remote `(host, owner)` match AND `paid_tier_confirmed = true`.
/// - `[[repo_grants]]` requires canonical `repo_path == repo_root` AND `paid_tier_confirmed = true`.
/// - `[local_models]` is evaluated on an independent `LocalLoopback` trust boundary.
pub fn resolve_user_trust(
    repo_root: &Path,
    origin_remote_url: Option<&str>,
    explicit_config_path: Option<&Path>,
    home_dir: Option<&Path>,
    preferred_provider: Option<ProviderKind>,
) -> Result<ResolvedTrust, TrustError> {
    let Some(canon_repo) = canonicalize_if_exists(repo_root) else {
        return Err(TrustError::ReadFailed);
    };

    let (config_path, explicit) = match explicit_config_path {
        Some(p) => (p.to_path_buf(), true),
        None => match default_authority_config_path(home_dir) {
            Some(p) => (p, false),
            None => return Ok(ResolvedTrust::offline_default()),
        },
    };

    if !config_path.exists() {
        return if explicit {
            Err(TrustError::ReadFailed)
        } else {
            Ok(ResolvedTrust::offline_default())
        };
    }

    let canon_cfg = fs::canonicalize(&config_path).map_err(|_| TrustError::ReadFailed)?;
    if path_is_inside_dir(&canon_cfg, &canon_repo) {
        return Err(TrustError::ConfigInsideRepository);
    }

    let raw_text = fs::read_to_string(&canon_cfg).map_err(|_| TrustError::ReadFailed)?;
    let cfg: RawAuthorityConfig =
        toml::from_str(&raw_text).map_err(|_| TrustError::InvalidConfig)?;

    let parsed_remote = origin_remote_url.and_then(parse_remote_host_owner);

    let mut grants: BTreeSet<ModelGrant> = BTreeSet::new();
    let mut external_matches: Vec<MatchedExternal> = Vec::new();
    let mut local_candidate: Option<AuthorizedTarget> = None;
    let mut external_enabled = false;
    let mut local_enabled = false;

    for ws in &cfg.personal_workspaces {
        if !ws.root_dir.is_absolute()
            || ws.remote_host.trim().is_empty()
            || ws.remote_owner.trim().is_empty()
        {
            return Err(TrustError::InvalidConfig);
        }
        let pin = ModelPin::try_new(&ws.model).map_err(|_| TrustError::InvalidConfig)?;
        let grant =
            ModelGrant::try_new(ws.provider.into(), pin, TrustBoundary::ExternalPaidProvider)
                .map_err(|_| TrustError::InvalidConfig)?;

        let Some(canon_root) = canonicalize_if_exists(&ws.root_dir) else {
            continue;
        };
        let local_contained = path_is_inside_dir(&canon_repo, &canon_root);
        let remote_matches = parsed_remote.as_ref().is_some_and(|(h, o)| {
            h.eq_ignore_ascii_case(ws.remote_host.trim())
                && o.eq_ignore_ascii_case(ws.remote_owner.trim())
        });

        if local_contained && remote_matches && ws.paid_tier_confirmed {
            external_enabled = true;
            grants.insert(grant.clone());
            external_matches.push(MatchedExternal {
                target: AuthorizedTarget {
                    grant,
                    local_endpoint: None,
                },
                budget: EffectiveBudget::from_entry(
                    &cfg.defaults,
                    ws.max_requests,
                    ws.max_micro_usd,
                    ws.max_input_bytes,
                ),
            });
        }
    }

    for rg in &cfg.repo_grants {
        if !rg.repo_path.is_absolute() {
            return Err(TrustError::InvalidConfig);
        }
        let pin = ModelPin::try_new(&rg.model).map_err(|_| TrustError::InvalidConfig)?;
        let grant =
            ModelGrant::try_new(rg.provider.into(), pin, TrustBoundary::ExternalPaidProvider)
                .map_err(|_| TrustError::InvalidConfig)?;

        let Some(canon_target) = canonicalize_if_exists(&rg.repo_path) else {
            continue;
        };
        if paths_equal(&canon_repo, &canon_target) && rg.paid_tier_confirmed {
            external_enabled = true;
            grants.insert(grant.clone());
            external_matches.push(MatchedExternal {
                target: AuthorizedTarget {
                    grant,
                    local_endpoint: None,
                },
                budget: EffectiveBudget::from_entry(
                    &cfg.defaults,
                    rg.max_requests,
                    rg.max_micro_usd,
                    rg.max_input_bytes,
                ),
            });
        }
    }

    // Sort deterministically by `ModelGrant` so entry order in `authority.toml` never changes
    // active target selection or budget resolution.
    external_matches.sort_by(|a, b| a.target.grant.cmp(&b.target.grant));

    if let Some(local) = &cfg.local_models
        && local.enabled
    {
        if !local.loopback_only {
            return Err(TrustError::InvalidConfig);
        }
        let endpoint = local
            .endpoint
            .as_deref()
            .filter(|u| is_valid_loopback_endpoint(u))
            .ok_or(TrustError::InvalidConfig)?;
        let model_str = local.model.as_deref().ok_or(TrustError::InvalidConfig)?;
        let pin = ModelPin::try_new(model_str).map_err(|_| TrustError::InvalidConfig)?;
        let grant = ModelGrant::try_new(
            ProviderKind::LocalSystemOne,
            pin,
            TrustBoundary::LocalLoopback,
        )
        .map_err(|_| TrustError::InvalidConfig)?;
        local_enabled = true;
        grants.insert(grant.clone());
        local_candidate = Some(AuthorizedTarget {
            grant,
            local_endpoint: Some(endpoint.to_string()),
        });
    }

    let external_targets: Vec<AuthorizedTarget> =
        external_matches.iter().map(|m| m.target.clone()).collect();
    let active_target = select_active_target(
        &external_targets,
        local_candidate.as_ref(),
        preferred_provider,
    );

    let default_budget = EffectiveBudget::from_entry(&cfg.defaults, None, None, None);
    let effective_budget = match active_target.as_ref() {
        Some(active) if active.grant.provider() != ProviderKind::LocalSystemOne => external_matches
            .iter()
            .filter(|m| m.target.grant.provider() == active.grant.provider())
            .map(|m| m.budget)
            .reduce(EffectiveBudget::min_with)
            .unwrap_or(default_budget),
        _ => default_budget,
    };

    let trust = VerifiedRepoTrust {
        repo_label: canon_repo.display().to_string(),
        local_path_verified: external_enabled,
        remote_corroborated: external_enabled,
    };

    let authority = Authority::from_user_grant(
        &trust,
        external_enabled,
        local_enabled,
        grants,
        effective_budget.max_requests,
        effective_budget.max_micro_usd,
        effective_budget.max_input_bytes,
    );

    Ok(ResolvedTrust {
        authority,
        active_target,
    })
}

fn select_active_target(
    externals: &[AuthorizedTarget],
    local: Option<&AuthorizedTarget>,
    preferred: Option<ProviderKind>,
) -> Option<AuthorizedTarget> {
    if let Some(pref) = preferred {
        if pref == ProviderKind::LocalSystemOne {
            return local.cloned();
        }
        return externals
            .iter()
            .find(|t| t.grant.provider() == pref)
            .cloned();
    }
    // ADR-0006 priority: Gemini primary, then TypeSafe secondary, then Local loopback.
    externals
        .iter()
        .find(|t| t.grant.provider() == ProviderKind::Gemini)
        .or_else(|| {
            externals
                .iter()
                .find(|t| t.grant.provider() == ProviderKind::TypeSafe)
        })
        .or(local)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_ssh_and_https_git_remote_owners_and_rejects_traversal_or_bad_schemes() {
        assert_eq!(
            parse_remote_host_owner("git@github.com:Maru32768/cerno.git"),
            Some(("github.com".into(), "Maru32768".into()))
        );
        assert_eq!(
            parse_remote_host_owner("https://github.com/Maru32768/cerno.git"),
            Some(("github.com".into(), "Maru32768".into()))
        );
        assert_eq!(
            parse_remote_host_owner("ssh://git@github.com:22/Maru32768/cerno"),
            Some(("github.com".into(), "Maru32768".into()))
        );
        for bad in [
            "",
            "http://github.com/Maru32768/cerno.git",
            "file:///github.com/Maru32768/cerno.git",
            "https://github.com/Maru32768/../other/repo.git",
            "git@github.com:Maru32768/../other/repo.git",
            "https://github.com/Maru32768/%2e%2e/other/repo.git",
            "https://github.com/Maru32768",
            "https://github.com/Maru32768//repo.git",
            "https://github.com/Maru32768/repo.git?x=1",
            "C:Maru32768/repo.git",
            "C:\\work\\cerno",
            "git@github.com:/Maru32768/cerno.git",
        ] {
            assert_eq!(
                parse_remote_host_owner(bad),
                None,
                "expected invalid remote URL to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn rejects_relative_paths_in_authority_config() {
        let repo = TempDir::new().unwrap();
        let cfg_dir = TempDir::new().unwrap();

        let rel_repo_cfg = cfg_dir.path().join("rel-repo.toml");
        fs::write(
            &rel_repo_cfg,
            r#"
[[repo_grants]]
repo_path = "."
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
"#,
        )
        .unwrap();
        assert!(matches!(
            resolve_user_trust(repo.path(), None, Some(&rel_repo_cfg), None, None).unwrap_err(),
            TrustError::InvalidConfig
        ));

        let rel_ws_cfg = cfg_dir.path().join("rel-ws.toml");
        fs::write(
            &rel_ws_cfg,
            r#"
[[personal_workspaces]]
root_dir = "work"
remote_host = "github.com"
remote_owner = "Maru32768"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
"#,
        )
        .unwrap();
        assert!(matches!(
            resolve_user_trust(
                repo.path(),
                Some("https://github.com/Maru32768/cerno.git"),
                Some(&rel_ws_cfg),
                None,
                None
            )
            .unwrap_err(),
            TrustError::InvalidConfig
        ));
    }

    #[test]
    fn budget_resolution_is_order_independent_and_scoped_to_active_provider() {
        let repo = TempDir::new().unwrap();
        let cfg_dir = TempDir::new().unwrap();
        let repo_esc = repo.path().display().to_string().replace('\\', "/");

        let cfg_a_then_b = cfg_dir.path().join("a-b.toml");
        fs::write(
            &cfg_a_then_b,
            format!(
                r#"
[defaults]
max_requests = 10

[[repo_grants]]
repo_path = "{repo_esc}"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
max_requests = 100

[[repo_grants]]
repo_path = "{repo_esc}"
provider = "typesafe"
model = "jev-1.14.0"
paid_tier_confirmed = true
"#
            ),
        )
        .unwrap();

        let cfg_b_then_a = cfg_dir.path().join("b-a.toml");
        fs::write(
            &cfg_b_then_a,
            format!(
                r#"
[defaults]
max_requests = 10

[[repo_grants]]
repo_path = "{repo_esc}"
provider = "typesafe"
model = "jev-1.14.0"
paid_tier_confirmed = true

[[repo_grants]]
repo_path = "{repo_esc}"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
max_requests = 100
"#
            ),
        )
        .unwrap();

        let ab_gemini =
            resolve_user_trust(repo.path(), None, Some(&cfg_a_then_b), None, None).unwrap();
        let ba_gemini =
            resolve_user_trust(repo.path(), None, Some(&cfg_b_then_a), None, None).unwrap();
        assert_eq!(ab_gemini.authority.max_requests(), 100);
        assert_eq!(ba_gemini.authority.max_requests(), 100);

        let ab_ts = resolve_user_trust(
            repo.path(),
            None,
            Some(&cfg_a_then_b),
            None,
            Some(ProviderKind::TypeSafe),
        )
        .unwrap();
        let ba_ts = resolve_user_trust(
            repo.path(),
            None,
            Some(&cfg_b_then_a),
            None,
            Some(ProviderKind::TypeSafe),
        )
        .unwrap();
        assert_eq!(ab_ts.authority.max_requests(), 10);
        assert_eq!(ba_ts.authority.max_requests(), 10);

        // Two grants for the SAME provider take order-independent `min(100, default 10) == 10`.
        let same_ab = cfg_dir.path().join("same-ab.toml");
        fs::write(
            &same_ab,
            format!(
                r#"
[defaults]
max_requests = 10

[[repo_grants]]
repo_path = "{repo_esc}"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
max_requests = 100

[[repo_grants]]
repo_path = "{repo_esc}"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
"#
            ),
        )
        .unwrap();
        let same_ba = cfg_dir.path().join("same-ba.toml");
        fs::write(
            &same_ba,
            format!(
                r#"
[defaults]
max_requests = 10

[[repo_grants]]
repo_path = "{repo_esc}"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true

[[repo_grants]]
repo_path = "{repo_esc}"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
max_requests = 100
"#
            ),
        )
        .unwrap();
        assert_eq!(
            resolve_user_trust(repo.path(), None, Some(&same_ab), None, None)
                .unwrap()
                .authority
                .max_requests(),
            10
        );
        assert_eq!(
            resolve_user_trust(repo.path(), None, Some(&same_ba), None, None)
                .unwrap()
                .authority
                .max_requests(),
            10
        );
    }

    #[test]
    fn rejects_spoofed_remote_outside_trusted_root_dir() {
        let trusted_root = TempDir::new().unwrap();
        let untrusted_repo = TempDir::new().unwrap();
        let cfg_dir = TempDir::new().unwrap();
        let cfg_path = cfg_dir.path().join("authority.toml");

        let root_escaped = trusted_root.path().display().to_string().replace('\\', "/");
        fs::write(
            &cfg_path,
            format!(
                r#"
[[personal_workspaces]]
root_dir = "{root_escaped}"
remote_host = "github.com"
remote_owner = "Maru32768"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
"#
            ),
        )
        .unwrap();

        // Spoofed remote matches owner, but repo lives OUTSIDE `trusted_root` -> offline!
        let res = resolve_user_trust(
            untrusted_repo.path(),
            Some("https://github.com/Maru32768/spoofed.git"),
            Some(&cfg_path),
            None,
            None,
        )
        .unwrap();
        assert!(!res.authority.egress_enabled());
        assert!(res.active_target.is_none());

        // Repo inside `trusted_root` WITH matching owner -> authorized!
        let real_repo = trusted_root.path().join("cerno");
        fs::create_dir_all(&real_repo).unwrap();
        let ok = resolve_user_trust(
            &real_repo,
            Some("git@github.com:Maru32768/cerno.git"),
            Some(&cfg_path),
            None,
            None,
        )
        .unwrap();
        assert!(ok.authority.egress_enabled());
        assert_eq!(
            ok.active_target.unwrap().grant.provider(),
            ProviderKind::Gemini
        );
    }

    #[test]
    fn rejects_authority_config_located_inside_target_repository() {
        let repo = TempDir::new().unwrap();
        let in_repo_cfg = repo.path().join("authority.toml");
        fs::write(&in_repo_cfg, "").unwrap();

        let err =
            resolve_user_trust(repo.path(), None, Some(&in_repo_cfg), None, None).unwrap_err();
        assert!(matches!(err, TrustError::ConfigInsideRepository));
    }

    #[cfg(windows)]
    #[test]
    fn windows_junction_pointing_outside_trusted_root_does_not_bypass_containment() {
        use std::process::Command;

        let trusted_root = TempDir::new().unwrap();
        let outside_dir = TempDir::new().unwrap();
        let outside_repo = outside_dir.path().join("outside-repo");
        fs::create_dir_all(&outside_repo).unwrap();

        let junction = trusted_root.path().join("linked-repo");
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                junction.to_str().unwrap(),
                outside_repo.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(status.status.success(), "mklink /J should succeed");

        let cfg_dir = TempDir::new().unwrap();
        let cfg_path = cfg_dir.path().join("authority.toml");
        let root_escaped = trusted_root.path().display().to_string().replace('\\', "/");
        fs::write(
            &cfg_path,
            format!(
                r#"
[[personal_workspaces]]
root_dir = "{root_escaped}"
remote_host = "github.com"
remote_owner = "Maru32768"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
"#
            ),
        )
        .unwrap();

        let res = resolve_user_trust(
            &junction,
            Some("https://github.com/Maru32768/cerno.git"),
            Some(&cfg_path),
            None,
            None,
        )
        .unwrap();
        assert!(!res.authority.egress_enabled());
        assert!(res.active_target.is_none());
    }
}

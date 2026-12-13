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

/// Parses `(host, owner)` from SSH (`git@host:owner/repo.git`, `ssh://git@host/owner/repo.git`)
/// or HTTPS (`https://host/owner/repo.git`) Git remote URLs.
pub fn parse_remote_host_owner(raw_url: &str) -> Option<(String, String)> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }

    // SCP-like SSH syntax: `git@github.com:Owner/repo.git`
    if !trimmed.contains("://")
        && let Some((left, right)) = trimmed.split_once(':')
    {
        let host = left
            .rsplit_once('@')
            .map_or(left, |(_, h)| h)
            .trim()
            .to_ascii_lowercase();
        let owner = right.trim_start_matches('/').split('/').next()?.trim();
        if !host.is_empty() && !owner.is_empty() {
            return Some((host, owner.to_string()));
        }
        return None;
    }

    // Standard URL syntax: `https://github.com/Owner/repo.git` or `ssh://git@github.com:22/Owner/repo`
    let after_scheme = trimmed.split_once("://")?.1;
    let (authority_part, path_part) = after_scheme.split_once('/')?;
    let host_port = authority_part
        .rsplit_once('@')
        .map_or(authority_part, |(_, hp)| hp);
    let host = host_port
        .split_once(':')
        .map_or(host_port, |(h, _)| h)
        .trim()
        .to_ascii_lowercase();
    let owner = path_part.split('/').next()?.trim();
    if host.is_empty() || owner.is_empty() {
        return None;
    }
    Some((host, owner.to_string()))
}

fn default_authority_config_path(home_dir: Option<&Path>) -> Option<PathBuf> {
    home_dir.map(|h| h.join(".config").join("cerno").join("authority.toml"))
}

fn canonicalize_if_exists(p: &Path) -> Option<PathBuf> {
    fs::canonicalize(p).ok()
}

fn path_is_inside_dir(child: &Path, parent: &Path) -> bool {
    if cfg!(windows) {
        let c = child.to_string_lossy().to_ascii_lowercase();
        let p = parent.to_string_lossy().to_ascii_lowercase();
        let p_trimmed = p.trim_end_matches(['\\', '/']);
        if c == p_trimmed {
            return true;
        }
        c.strip_prefix(p_trimmed)
            .is_some_and(|rest| rest.starts_with('\\') || rest.starts_with('/'))
    } else {
        child == parent || child.starts_with(parent)
    }
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_ascii_lowercase() == b.to_string_lossy().to_ascii_lowercase()
    } else {
        a == b
    }
}

/// Loads and evaluates out-of-repo `~/.config/cerno/authority.toml` (ADR-0005 §5).
///
/// - Missing default file -> returns `Authority::offline_default()` (zero egress).
/// - Config path inside `repo_root` -> rejected (`ConfigInsideRepository`, Exit 2).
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
    let mut external_candidates: Vec<AuthorizedTarget> = Vec::new();
    let mut local_candidate: Option<AuthorizedTarget> = None;
    let mut external_enabled = false;
    let mut local_enabled = false;
    let mut max_requests = cfg.defaults.max_requests;
    let mut max_micro_usd = cfg.defaults.max_micro_usd;
    let mut max_input_bytes = cfg.defaults.max_input_bytes;
    let mut any_external_matched = false;

    for ws in &cfg.personal_workspaces {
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
            external_candidates.push(AuthorizedTarget {
                grant,
                local_endpoint: None,
            });
            if !any_external_matched {
                any_external_matched = true;
                max_requests = ws.max_requests.unwrap_or(cfg.defaults.max_requests);
                max_micro_usd = ws.max_micro_usd.unwrap_or(cfg.defaults.max_micro_usd);
                max_input_bytes = ws.max_input_bytes.unwrap_or(cfg.defaults.max_input_bytes);
            } else {
                if let Some(v) = ws.max_requests {
                    max_requests = max_requests.min(v);
                }
                if let Some(v) = ws.max_micro_usd {
                    max_micro_usd = max_micro_usd.min(v);
                }
                if let Some(v) = ws.max_input_bytes {
                    max_input_bytes = max_input_bytes.min(v);
                }
            }
        }
    }

    for rg in &cfg.repo_grants {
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
            external_candidates.push(AuthorizedTarget {
                grant,
                local_endpoint: None,
            });
            if !any_external_matched {
                any_external_matched = true;
                max_requests = rg.max_requests.unwrap_or(cfg.defaults.max_requests);
                max_micro_usd = rg.max_micro_usd.unwrap_or(cfg.defaults.max_micro_usd);
                max_input_bytes = rg.max_input_bytes.unwrap_or(cfg.defaults.max_input_bytes);
            } else {
                if let Some(v) = rg.max_requests {
                    max_requests = max_requests.min(v);
                }
                if let Some(v) = rg.max_micro_usd {
                    max_micro_usd = max_micro_usd.min(v);
                }
                if let Some(v) = rg.max_input_bytes {
                    max_input_bytes = max_input_bytes.min(v);
                }
            }
        }
    }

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
        max_requests,
        max_micro_usd,
        max_input_bytes,
    );

    let active_target = select_active_target(
        &external_candidates,
        local_candidate.as_ref(),
        preferred_provider,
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
    fn parses_ssh_and_https_git_remote_owners() {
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
        assert_eq!(parse_remote_host_owner(""), None);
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
}

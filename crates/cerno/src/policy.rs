use cerno_kernel::authority::Restrictions;
use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PolicyError {
    #[error("in-repo cerno.toml is not valid UTF-8")]
    InvalidUtf8,
    #[error("in-repo cerno.toml failed to parse")]
    InvalidToml,
}

/// Repository-local narrowing policy (`<repo>/cerno.toml`).
/// By construction, this type can ONLY narrow `Authority` via `Restrictions` and add extra
/// sensitive-path deny patterns; it can NEVER enable external egress or raise ceilings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoPolicy {
    pub restrictions: Option<Restrictions>,
    pub extra_deny_patterns: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRepoPolicy {
    #[serde(default)]
    force_offline: bool,
    #[serde(default)]
    disable_local_models: bool,
    #[serde(default)]
    max_requests: Option<u32>,
    #[serde(default)]
    max_micro_usd: Option<u64>,
    #[serde(default)]
    max_input_bytes: Option<usize>,
    #[serde(default)]
    deny_paths: Vec<String>,
}

impl RepoPolicy {
    pub fn parse(bytes: Option<&[u8]>) -> Result<Self, PolicyError> {
        let Some(raw) = bytes else {
            return Ok(Self::default());
        };
        let text = std::str::from_utf8(raw).map_err(|_| PolicyError::InvalidUtf8)?;
        let parsed: RawRepoPolicy = toml::from_str(text).map_err(|_| PolicyError::InvalidToml)?;

        let mut extra_deny_patterns = Vec::new();
        for pat in parsed.deny_paths {
            let trimmed = pat.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                extra_deny_patterns.push(trimmed);
            }
        }

        let restrictions = Restrictions {
            force_offline: parsed.force_offline,
            disable_local_models: parsed.disable_local_models,
            max_requests: parsed.max_requests,
            max_micro_usd: parsed.max_micro_usd,
            max_input_bytes: parsed.max_input_bytes,
        };

        Ok(Self {
            restrictions: Some(restrictions),
            extra_deny_patterns,
        })
    }

    pub fn is_extra_denied(&self, repo_rel_path: &str) -> bool {
        if self.extra_deny_patterns.is_empty() {
            return false;
        }
        let lower = repo_rel_path.to_ascii_lowercase();
        self.extra_deny_patterns
            .iter()
            .any(|pat| matches_simple_glob(pat, &lower))
    }
}

/// Minimal deterministic glob matcher supporting `*` and exact prefix/substring matching without
/// introducing a regex engine dependency on untrusted repo config.
fn matches_simple_glob(pattern: &str, text: &str) -> bool {
    if !pattern.contains('*') {
        return text == pattern
            || text.starts_with(&format!("{pattern}/"))
            || text.ends_with(&format!("/{pattern}"));
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = text;
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            if let Some(after) = rest.strip_prefix(part) {
                rest = after;
            } else {
                return false;
            }
        } else if idx == parts.len() - 1 {
            return rest.ends_with(part);
        } else if let Some(pos) = rest.find(part) {
            rest = &rest[pos + part.len()..];
        } else {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_narrowing_policy_and_rejects_unknown_fields() {
        let ok_toml = br#"
            force_offline = false
            max_requests = 5
            max_micro_usd = 10000
            deny_paths = ["internal/*", "*.cert"]
        "#;
        let pol = RepoPolicy::parse(Some(ok_toml)).unwrap();
        let r = pol.restrictions.as_ref().unwrap();
        assert_eq!(r.max_requests, Some(5));
        assert_eq!(r.max_micro_usd, Some(10_000));
        assert!(pol.is_extra_denied("internal/keys.rs"));
        assert!(pol.is_extra_denied("tls/server.cert"));
        assert!(!pol.is_extra_denied("src/lib.rs"));

        // Unknown fields attempting to widen trust (e.g. `egress_enabled = true`) are rejected.
        let bad_toml = b"egress_enabled = true\n";
        assert!(RepoPolicy::parse(Some(bad_toml)).is_err());
    }
}

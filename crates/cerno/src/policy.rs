use cerno_kernel::authority::Restrictions;
use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PolicyError {
    #[error("in-repo cerno.toml is not valid UTF-8")]
    InvalidUtf8,
    #[error("in-repo cerno.toml failed to parse")]
    InvalidToml,
    #[error("in-repo cerno.toml contains an invalid or unsupported deny_paths pattern")]
    InvalidDenyPattern,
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

fn normalize_deny_pattern(raw: &str) -> Result<String, PolicyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err(PolicyError::InvalidDenyPattern);
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '?' | '[' | ']' | '{' | '}'))
    {
        return Err(PolicyError::InvalidDenyPattern);
    }

    let mut normalized = trimmed.replace('\\', "/").to_ascii_lowercase();
    if normalized.starts_with('/') {
        return Err(PolicyError::InvalidDenyPattern);
    }
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    while normalized.ends_with('/') {
        normalized.pop();
    }
    if normalized.is_empty() {
        return Err(PolicyError::InvalidDenyPattern);
    }
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(PolicyError::InvalidDenyPattern);
        }
    }
    Ok(normalized)
}

impl RepoPolicy {
    pub fn parse(bytes: Option<&[u8]>) -> Result<Self, PolicyError> {
        let Some(raw) = bytes else {
            return Ok(Self::default());
        };
        let text = std::str::from_utf8(raw).map_err(|_| PolicyError::InvalidUtf8)?;
        let parsed: RawRepoPolicy = toml::from_str(text).map_err(|_| PolicyError::InvalidToml)?;

        let mut extra_deny_patterns = Vec::with_capacity(parsed.deny_paths.len());
        for pat in parsed.deny_paths {
            extra_deny_patterns.push(normalize_deny_pattern(&pat)?);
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
            .any(|pat| matches_deny_pattern(pat, &lower))
    }
}

/// Linear-time glob matcher supporting `*`, `**/`, and exact directory prefixes without regex
/// backtracking on untrusted repository config.
fn matches_deny_pattern(pattern: &str, text: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix("**/") {
        return matches_deny_pattern(suffix, text)
            || text
                .match_indices('/')
                .any(|(idx, _)| matches_deny_pattern(suffix, &text[idx + 1..]));
    }
    if !pattern.contains('*') {
        if text == pattern || text.starts_with(&format!("{pattern}/")) {
            return true;
        }
        if !pattern.contains('/') {
            return text.ends_with(&format!("/{pattern}"))
                || text.contains(&format!("/{pattern}/"));
        }
        return false;
    }
    // Expand `/**/` to also match zero intermediate directories (e.g. `a/**/b` matches `a/b`).
    if let Some((left, right)) = pattern.split_once("/**/")
        && matches_deny_pattern(&format!("{left}/{right}"), text)
    {
        return true;
    }
    wildcard_match(pattern.as_bytes(), text.as_bytes())
}

fn wildcard_match(pat: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while t < text.len() {
        if p < pat.len() && pat[p] == b'*' {
            star_idx = Some(p);
            match_idx = t;
            p += 1;
        } else if p < pat.len() && pat[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some(s) = star_idx {
            p = s + 1;
            match_idx += 1;
            t = match_idx;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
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

    #[test]
    fn normalizes_deny_patterns_and_rejects_unsupported_syntax() {
        let ok_toml = br#"
            deny_paths = [
                "internal/",
                "./secrets/*",
                "certs\\*.pem",
                "**/vault.rs",
                "a/**/b.rs",
            ]
        "#;
        let pol = RepoPolicy::parse(Some(ok_toml)).unwrap();
        assert!(pol.is_extra_denied("internal/vault.rs"));
        assert!(pol.is_extra_denied("pkg/internal/vault.rs"));
        assert!(pol.is_extra_denied("secrets/token.rs"));
        assert!(pol.is_extra_denied("certs/root.pem"));
        assert!(pol.is_extra_denied("vault.rs"));
        assert!(pol.is_extra_denied("deep/nested/vault.rs"));
        assert!(pol.is_extra_denied("a/b.rs"));
        assert!(pol.is_extra_denied("a/x/y/b.rs"));
        assert!(!pol.is_extra_denied("src/lib.rs"));

        for bad in [
            "deny_paths = [\"\"]\n",
            "deny_paths = [\"/etc/passwd\"]\n",
            "deny_paths = [\"../escape.rs\"]\n",
            "deny_paths = [\"src/?.rs\"]\n",
            "deny_paths = [\"src/[a-z].rs\"]\n",
            "deny_paths = [\"src/{a,b}.rs\"]\n",
            "deny_paths = [\"a//b.rs\"]\n",
        ] {
            let err = RepoPolicy::parse(Some(bad.as_bytes())).unwrap_err();
            assert!(
                matches!(err, PolicyError::InvalidDenyPattern),
                "expected InvalidDenyPattern for {bad}"
            );
        }
    }
}

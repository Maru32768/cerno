use alloc::vec::Vec;

use crate::gate::RiskFeature;
use crate::primitives::{Digest256, RuleId, normalize_newlines_lf};

/// Computes the canonical resolution premise digest (ADR-0005 §3).
/// Any byte change in rule definition, comment text, anchor code, or declared context invalidates reuse.
pub fn compute_premise_digest(
    rule_id: &RuleId,
    rule_digest: Digest256,
    comment: &str,
    anchor: &str,
    context_digest: Digest256,
) -> Digest256 {
    let norm_comment = normalize_newlines_lf(comment);
    let norm_anchor = normalize_newlines_lf(anchor);
    Digest256::from_parts(
        "cerno.premise.v1",
        &[
            rule_id.as_str().as_bytes(),
            rule_digest.as_bytes(),
            norm_comment.as_bytes(),
            norm_anchor.as_bytes(),
            context_digest.as_bytes(),
        ],
    )
}

/// Detects Unicode bidirectional control characters and zero-width invisible characters (Trojan Source).
pub fn has_invisible_control_chars(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{E0000}'..='\u{E007F}'
        )
    })
}

/// Detects deterministic references to external specifications, upstream issues, or safety invariants
/// so automated `Flag` is demoted to `Escalate` for independent verification.
pub fn has_external_authority_ref(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("rfc ")
        || lower.contains("rfc-")
        || lower.contains("safety:")
        || lower.contains("cve-")
    {
        return true;
    }
    // Check issue reference pattern like `#123` (hash followed by ASCII digit).
    let bytes = lower.as_bytes();
    for win in bytes.windows(2) {
        if win[0] == b'#' && win[1].is_ascii_digit() {
            return true;
        }
    }
    false
}

/// Extracts deterministic risk features from comment and anchor text.
pub fn extract_risk_features(comment: &str, anchor: &str) -> Vec<RiskFeature> {
    let mut out = Vec::new();
    if has_invisible_control_chars(comment) || has_invisible_control_chars(anchor) {
        out.push(RiskFeature::InvisibleControlChars);
    }
    if has_external_authority_ref(comment) {
        out.push(RiskFeature::ExternalAuthorityRef);
    }
    out
}

/// High-confidence secret pattern detector used to block external egress unconditionally (ADR-0004).
pub fn contains_suspected_secret(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "-----BEGIN PRIVATE KEY-----",
        "-----BEGIN RSA PRIVATE KEY-----",
        "-----BEGIN EC PRIVATE KEY-----",
        "-----BEGIN OPENSSH PRIVATE KEY-----",
        "ghp_",
        "github_pat_",
        "AIza",
        "sk-or-v1-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xoxs-",
    ];
    if PREFIXES.iter().any(|p| text.contains(p)) {
        return true;
    }
    // AWS Access Key ID: `AKIA` followed by 16 uppercase alphanumeric characters.
    let bytes = text.as_bytes();
    if bytes.len() >= 20 {
        for i in 0..=bytes.len() - 20 {
            if &bytes[i..i + 4] == b"AKIA"
                && bytes[i + 4..i + 20]
                    .iter()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

/// Checks repository-relative paths against default sensitive deny patterns (ADR-0004).
pub fn is_denied_secret_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    file_name == ".env"
        || file_name.starts_with(".env.")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
        || file_name.ends_with(".p12")
        || file_name.ends_with(".pfx")
        || file_name.ends_with(".tfvars")
        || file_name.contains("id_rsa")
        || file_name.contains("id_ed25519")
        || file_name.contains("credentials")
        || file_name.contains("secret")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_bidi_and_external_refs_and_secrets() {
        assert!(has_invisible_control_chars("normal \u{202E} hidden"));
        assert!(!has_invisible_control_chars("normal ASCII text"));

        assert!(has_external_authority_ref(
            "Workaround for https://example.com/issue"
        ));
        assert!(has_external_authority_ref("Per RFC 9110 section 5"));
        assert!(has_external_authority_ref("See #42 before changing"));
        assert!(!has_external_authority_ref("Increments counter by 1"));

        assert!(contains_suspected_secret("key = \"AKIAIOSFODNN7EXAMPLE\""));
        assert!(contains_suspected_secret("-----BEGIN PRIVATE KEY-----"));
        assert!(!contains_suspected_secret("AKIA_short_non_key"));

        assert!(is_denied_secret_path("config/.env.local"));
        assert!(is_denied_secret_path("certs/server.pem"));
        assert!(!is_denied_secret_path("src/lib.rs"));
    }
}

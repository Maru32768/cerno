use std::collections::{BTreeMap, BTreeSet};

use cerno_extract::TextSpan;
use cerno_kernel::diag::DiagCode;
use cerno_kernel::exit::UnjudgeablePolicy;
use cerno_kernel::gate::{Basis, Cause, Judgment, ResolutionKind, Severity, UnitOutcome};
use cerno_kernel::primitives::{Digest256, normalize_newlines_lf};
use serde::Serialize;

use crate::check::{CaseReport, CheckReport};
use crate::rules::RuleSpec;

pub const SARIF_SCHEMA_URI: &str = "https://json.schemastore.org/sarif-2.1.0.json";
pub const SARIF_VERSION: &str = "2.1.0";

/// Percent-encodes a repository-relative `/`-separated path into a valid RFC 3986 relative URI
/// for SARIF `artifactLocation.uri` (preserving path separators and unreserved characters).
pub fn encode_sarif_artifact_uri(repo_rel: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(repo_rel.len());
    for &b in repo_rel.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 0x0f)] as char);
        }
    }
    out
}

/// Strips ASCII control characters from untrusted strings before emitting into human/SARIF text
/// to prevent terminal escape or markup injection (`S19`).
pub fn sanitize_untrusted_text(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() || c == ' ')
        .collect()
}

/// Computes the set of 1-based line numbers in `after` touched by edits, additions, or deletions
/// relative to `before`. Pure deletions between `after` lines `a` and `a + 1` mark the adjacent
/// surviving line so PR diff annotations still attach to a valid line inside the changed anchor.
pub fn compute_changed_after_lines(before: Option<&[u8]>, after: &[u8]) -> BTreeSet<u32> {
    let Ok(after_str) = std::str::from_utf8(after) else {
        return BTreeSet::new();
    };
    let after_lf = normalize_newlines_lf(after_str);
    let after_lines: Vec<&str> = after_lf.split('\n').collect();
    let after_count = after_lines.len();
    if after_count == 0 {
        return BTreeSet::new();
    }

    let Some(before_bytes) = before else {
        return (1..=u32::try_from(after_count).unwrap_or(u32::MAX)).collect();
    };
    let Ok(before_str) = std::str::from_utf8(before_bytes) else {
        return (1..=u32::try_from(after_count).unwrap_or(u32::MAX)).collect();
    };
    let before_lf = normalize_newlines_lf(before_str);
    let before_lines: Vec<&str> = before_lf.split('\n').collect();

    // Trim identical prefix and suffix first so common localized edits stay O(window^2).
    let mut prefix = 0usize;
    let min_len = before_lines.len().min(after_lines.len());
    while prefix < min_len && before_lines[prefix] == after_lines[prefix] {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (min_len - prefix)
        && before_lines[before_lines.len() - 1 - suffix]
            == after_lines[after_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let b_mid = &before_lines[prefix..before_lines.len() - suffix];
    let a_mid = &after_lines[prefix..after_lines.len() - suffix];

    let mut changed = BTreeSet::new();
    if b_mid.is_empty() && a_mid.is_empty() {
        return changed;
    }
    if a_mid.is_empty() {
        // Pure deletion inside the file: anchor the deletion to the adjacent surviving line.
        let line_no = if prefix > 0 {
            u32::try_from(prefix).unwrap_or(u32::MAX)
        } else {
            1
        };
        changed.insert(line_no);
        return changed;
    }

    // For very large changed windows, avoid O(m*n) memory by pairing identical lines via
    // deterministic multiset counts so untouched comments outside edits are not falsely marked changed.
    if b_mid.len().saturating_mul(a_mid.len()) > 200_000 {
        let mut before_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for &line in b_mid {
            *before_counts.entry(line).or_insert(0) += 1;
        }
        for (offset, &line) in a_mid.iter().enumerate() {
            if let Some(cnt) = before_counts.get_mut(line)
                && *cnt > 0
            {
                *cnt -= 1;
                continue;
            }
            let line_no = u32::try_from(prefix + offset + 1).unwrap_or(u32::MAX);
            changed.insert(line_no);
        }
        if changed.is_empty() && !b_mid.is_empty() {
            let near = if prefix > 0 {
                prefix
            } else {
                1
            };
            changed.insert(u32::try_from(near.min(after_count)).unwrap_or(u32::MAX));
        }
        return changed;
    }

    // Standard LCS DP over the trimmed middle window to isolate exact changed/deleted lines.
    let m = b_mid.len();
    let n = a_mid.len();
    let mut dp = vec![vec![0u32; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if b_mid[i] == a_mid[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    let (mut i, mut j) = (0usize, 0usize);
    while i < m || j < n {
        if i < m && j < n && b_mid[i] == a_mid[j] {
            i += 1;
            j += 1;
        } else if j < n && (i == m || dp[i][j + 1] >= dp[i + 1][j]) {
            let line_no = u32::try_from(prefix + j + 1).unwrap_or(u32::MAX);
            changed.insert(line_no);
            j += 1;
        } else {
            // Pure deletion from `before`: mark the nearest surviving line in `after`.
            let near = if prefix + j > 0 {
                prefix + j
            } else {
                1
            };
            changed.insert(u32::try_from(near.min(after_count)).unwrap_or(u32::MAX));
            i += 1;
        }
    }

    changed
}

/// Chooses the SARIF primary location span for a subject:
/// - If any line of the comment itself changed, returns `None` (comment span is already primary).
/// - If the comment is unchanged but its associated code anchor has diff-touched lines (L2 stale
///   comment case), returns `Some((run_start, run_end))` covering the first contiguous run of
///   changed lines inside the anchor so distant edits never include unchanged lines in the region.
pub fn select_pr_primary_span(
    comment_span: TextSpan,
    anchor_span: Option<TextSpan>,
    changed_lines: &BTreeSet<u32>,
) -> Option<(u32, u32)> {
    let comment_touched = changed_lines
        .range(comment_span.start_line..=comment_span.end_line)
        .next()
        .is_some();
    if comment_touched {
        return None;
    }
    let anchor = anchor_span?;
    let mut touched = changed_lines.range(anchor.start_line..=anchor.end_line);
    let run_start = *touched.next()?;
    let mut run_end = run_start;
    for &line in touched {
        if line == run_end.saturating_add(1) {
            run_end = line;
        } else {
            break;
        }
    }
    Some((run_start, run_end))
}

#[derive(Serialize)]
struct SarifLog {
    #[serde(rename = "$schema")]
    schema: &'static str,
    version: &'static str,
    runs: Vec<SarifRun>,
}

#[derive(Serialize)]
struct SarifRun {
    tool: SarifTool,
    invocations: Vec<SarifInvocation>,
    results: Vec<SarifResult>,
}

#[derive(Serialize)]
struct SarifTool {
    driver: SarifDriver,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifDriver {
    name: &'static str,
    version: &'static str,
    information_uri: &'static str,
    rules: Vec<SarifRuleDescriptor>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifRuleDescriptor {
    id: String,
    short_description: SarifMessage,
    full_description: SarifMessage,
    help: SarifMessage,
    default_configuration: SarifDefaultConfig,
    properties: SarifRuleProperties,
}

#[derive(Serialize)]
struct SarifDefaultConfig {
    level: &'static str,
}

#[derive(Serialize)]
struct SarifRuleProperties {
    precision: &'static str,
    tags: Vec<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifInvocation {
    execution_successful: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_execution_notifications: Vec<SarifNotification>,
}

#[derive(Serialize)]
struct SarifNotification {
    descriptor: SarifNotificationDescriptor,
    level: &'static str,
    message: SarifMessage,
}

#[derive(Serialize)]
struct SarifNotificationDescriptor {
    id: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifResult {
    rule_id: String,
    level: &'static str,
    message: SarifMessage,
    locations: Vec<SarifLocation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    related_locations: Vec<SarifRelatedLocation>,
    partial_fingerprints: SarifPartialFingerprints,
    properties: SarifResultProperties,
}

#[derive(Serialize)]
struct SarifPartialFingerprints {
    #[serde(rename = "cernoSubject/v1")]
    cerno_subject_v1: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifResultProperties {
    cerno_outcome: &'static str,
    cerno_severity: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cerno_basis: Option<&'static str>,
    cerno_premise_digest: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifLocation {
    physical_location: SarifPhysicalLocation,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifRelatedLocation {
    id: u32,
    physical_location: SarifPhysicalLocation,
    message: SarifMessage,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifPhysicalLocation {
    artifact_location: SarifArtifactLocation,
    region: SarifRegion,
}

#[derive(Serialize)]
struct SarifArtifactLocation {
    uri: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifRegion {
    start_line: u32,
    end_line: u32,
}

#[derive(Serialize)]
struct SarifMessage {
    text: String,
}

fn severity_label(s: Severity) -> &'static str {
    match s {
        Severity::Advisory => "Advisory",
        Severity::Standard => "Standard",
        Severity::High => "High",
    }
}

fn level_for_blocking_severity(s: Severity) -> &'static str {
    match s {
        Severity::Advisory => "warning",
        Severity::Standard | Severity::High => "error",
    }
}

fn basis_label(b: Basis) -> &'static str {
    match b {
        Basis::Band => "Band",
        Basis::RiskVeto(_) => "RiskVeto",
        Basis::AutomationCapped => "AutomationCapped",
    }
}

fn short_description_for_rule(rule_id: &str) -> &'static str {
    match rule_id {
        "comment/contradicts-code" => "Comment contradicts associated code behavior",
        "comment/restates-code" => "Comment merely restates obvious code",
        _ => "Semantic comment quality finding",
    }
}

fn case_to_sarif_result(
    case: &CaseReport,
    on_unjudgeable: UnjudgeablePolicy,
) -> Option<SarifResult> {
    let (level, cerno_outcome, cerno_severity, cerno_basis, headline) = match case.outcome {
        UnitOutcome::Judged {
            judgment: Judgment::Flag,
            basis,
            severity,
            ..
        } => (
            level_for_blocking_severity(severity),
            "Flag",
            severity,
            Some(basis_label(basis)),
            "Comment flagged for semantic defect.",
        ),
        UnitOutcome::Judged {
            judgment: Judgment::Escalate,
            basis,
            severity,
            ..
        } => (
            // Emit Escalate as `level: "note"` (default `kind: "fail"`) so GitHub Code Scanning
            // displays it as a review note rather than dropping `kind: "review"`/`level: "none"` (U-6).
            "note",
            "Escalate",
            severity,
            Some(basis_label(basis)),
            "Comment requires independent blank-context review (System 2).",
        ),
        UnitOutcome::Resolved {
            kind: ResolutionKind::Confirmed,
            severity,
        } => (
            level_for_blocking_severity(severity),
            "ResolvedConfirmed",
            severity,
            None,
            "Confirmed semantic defect recorded in resolution ledger.",
        ),
        UnitOutcome::Resolved {
            kind: ResolutionKind::Unresolved,
            severity,
        } => (
            if severity == Severity::High {
                "error"
            } else {
                "warning"
            },
            "ResolvedUnresolved",
            severity,
            None,
            "Unresolved review case awaiting human decision.",
        ),
        UnitOutcome::Indeterminate {
            cause: Cause::Unjudgeable(_),
            severity,
        } if on_unjudgeable == UnjudgeablePolicy::Fail => (
            "warning",
            "Unjudgeable",
            severity,
            None,
            "Comment could not be automatically judged under strict unjudgeable policy.",
        ),
        // Never emit Pass, Resolved(Dismissed), non-failing Unjudgeable, Transient, or Defect as alerts (D-27/D-28).
        UnitOutcome::Judged {
            judgment: Judgment::Pass,
            ..
        }
        | UnitOutcome::Resolved {
            kind: ResolutionKind::Dismissed,
            ..
        }
        | UnitOutcome::Indeterminate { .. } => return None,
    };

    let encoded_uri = encode_sarif_artifact_uri(case.path.as_str());
    let (primary_start, primary_end, related_locations) = if let Some((ds, de)) =
        case.primary_diff_span
        && (ds, de) != (case.start_line, case.end_line)
    {
        let rel = SarifRelatedLocation {
            id: 1,
            physical_location: SarifPhysicalLocation {
                artifact_location: SarifArtifactLocation {
                    uri: encoded_uri.clone(),
                },
                region: SarifRegion {
                    start_line: case.start_line.max(1),
                    end_line: case.end_line.max(case.start_line.max(1)),
                },
            },
            message: SarifMessage {
                text: "Associated comment span.".to_string(),
            },
        };
        (ds.max(1), de.max(ds.max(1)), vec![rel])
    } else {
        let s = case.start_line.max(1);
        let e = case.end_line.max(s);
        (s, e, Vec::new())
    };

    let symbol_suffix = case
        .owner_symbol
        .as_deref()
        .map(sanitize_untrusted_text)
        .filter(|s| !s.is_empty())
        .map_or(String::new(), |sym| format!(" (symbol: {sym})"));

    let message_text = if related_locations.is_empty() {
        format!("{headline}{symbol_suffix} {}", case.remediation_hint)
    } else {
        format!(
            "{headline}{symbol_suffix} See [associated comment](1). {}",
            case.remediation_hint
        )
    };

    let digest_hex = case.premise_digest.to_hex();
    // Scope SARIF partialFingerprint by (rule_id, path, premise_digest) so identical snippets
    // in distinct files receive distinct GitHub Code Scanning fingerprints (D-27).
    let sarif_fp = Digest256::from_parts(
        "cerno.sarif_fp.v1",
        &[
            case.rule_id.as_str().as_bytes(),
            case.path.as_str().as_bytes(),
            case.premise_digest.as_bytes(),
        ],
    )
    .to_hex();

    Some(SarifResult {
        rule_id: case.rule_id.as_str().to_string(),
        level,
        message: SarifMessage { text: message_text },
        locations: vec![SarifLocation {
            physical_location: SarifPhysicalLocation {
                artifact_location: SarifArtifactLocation { uri: encoded_uri },
                region: SarifRegion {
                    start_line: primary_start,
                    end_line: primary_end,
                },
            },
        }],
        related_locations,
        partial_fingerprints: SarifPartialFingerprints {
            cerno_subject_v1: sarif_fp,
        },
        properties: SarifResultProperties {
            cerno_outcome,
            cerno_severity: severity_label(cerno_severity),
            cerno_basis,
            cerno_premise_digest: digest_hex,
        },
    })
}

/// Renders a SARIF 2.1.0 document suitable for GitHub Code Scanning (`upload-sarif`),
/// omitting raw source snippets and recording incomplete runs via `executionSuccessful: false` (D-27/D-28).
pub fn render_sarif(
    report: &CheckReport,
    rules: &[RuleSpec],
    on_unjudgeable: UnjudgeablePolicy,
    diag: Option<DiagCode>,
) -> Result<String, serde_json::Error> {
    let sarif_rules: Vec<SarifRuleDescriptor> = rules
        .iter()
        .map(|r| SarifRuleDescriptor {
            id: r.id.as_str().to_string(),
            short_description: SarifMessage {
                text: short_description_for_rule(r.id.as_str()).to_string(),
            },
            full_description: SarifMessage {
                text: r.question.to_string(),
            },
            help: SarifMessage {
                text: r.remediation_hint.to_string(),
            },
            default_configuration: SarifDefaultConfig {
                level: level_for_blocking_severity(r.severity),
            },
            properties: SarifRuleProperties {
                precision: if r.severity == Severity::Advisory {
                    "medium"
                } else {
                    "high"
                },
                tags: vec!["maintainability", "comments"],
            },
        })
        .collect();

    let mut notifications = Vec::new();
    if !report.complete {
        let code = diag.unwrap_or(DiagCode::InternalDefect);
        notifications.push(SarifNotification {
            descriptor: SarifNotificationDescriptor { id: code.id() },
            level: "error",
            message: SarifMessage {
                text: code.as_static_str().to_string(),
            },
        });
    }

    let results: Vec<SarifResult> = report
        .cases
        .iter()
        .filter_map(|c| case_to_sarif_result(c, on_unjudgeable))
        .collect();

    let log = SarifLog {
        schema: SARIF_SCHEMA_URI,
        version: SARIF_VERSION,
        runs: vec![SarifRun {
            tool: SarifTool {
                driver: SarifDriver {
                    name: "cerno",
                    version: env!("CARGO_PKG_VERSION"),
                    information_uri: "https://github.com/Maru32768/cerno",
                    rules: sarif_rules,
                },
            },
            invocations: vec![SarifInvocation {
                execution_successful: report.complete,
                tool_execution_notifications: notifications,
            }],
            results,
        }],
    };

    serde_json::to_string_pretty(&log)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_deletion_under_unchanged_comment_selects_changed_anchor_line() {
        let before = b"/// Retries 3 times.\npub fn run() {\n    retry(3);\n}\n";
        let after = b"/// Retries 3 times.\npub fn run() {\n}\n";
        let changed = compute_changed_after_lines(Some(before), after);
        // Line 1 (comment) did not change; deletion occurred after line 2 (`pub fn run() {`).
        assert!(!changed.contains(&1));
        assert!(changed.contains(&2));

        let comment_span = TextSpan {
            start_byte: 0,
            end_byte: 20,
            start_line: 1,
            end_line: 1,
        };
        let anchor_span = TextSpan {
            start_byte: 21,
            end_byte: 38,
            start_line: 2,
            end_line: 3,
        };
        assert_eq!(
            select_pr_primary_span(comment_span, Some(anchor_span), &changed),
            Some((2, 2))
        );
    }

    #[test]
    fn sanitize_untrusted_text_strips_ansi_and_control_chars() {
        let hostile = "foo\x1b[31mbar\r\nbaz\x07";
        assert_eq!(sanitize_untrusted_text(hostile), "foo[31mbarbaz");
    }

    #[test]
    fn distant_edits_and_large_diffs_keep_contiguous_primary_span_and_untouched_comments() {
        let changed: BTreeSet<u32> = [4, 5, 40].into_iter().collect();
        let comment_span = TextSpan {
            start_byte: 0,
            end_byte: 10,
            start_line: 1,
            end_line: 1,
        };
        let anchor_span = TextSpan {
            start_byte: 11,
            end_byte: 500,
            start_line: 2,
            end_line: 45,
        };
        assert_eq!(
            select_pr_primary_span(comment_span, Some(anchor_span), &changed),
            Some((4, 5))
        );

        let mut before_lines = vec!["/// Unchanged doc.".to_string()];
        let mut after_lines = vec!["/// Unchanged doc.".to_string()];
        for i in 0..500u32 {
            before_lines.push(format!("let b_{i} = {i};"));
            after_lines.push(format!("let a_{i} = {i};"));
        }
        let b_str = before_lines.join("\n");
        let a_str = after_lines.join("\n");
        let large_changed = compute_changed_after_lines(Some(b_str.as_bytes()), a_str.as_bytes());
        assert!(!large_changed.contains(&1));
        assert!(large_changed.contains(&2));
    }

    #[test]
    fn sarif_uri_percent_encodes_reserved_characters() {
        assert_eq!(
            encode_sarif_artifact_uri("src/my dir/file#1?v=2%a.rs"),
            "src/my%20dir/file%231%3Fv%3D2%25a.rs"
        );
    }
}

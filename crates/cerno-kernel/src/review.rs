use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::gate::{ResolutionKind, Severity};
use crate::primitives::{Digest256, RepoRelPath, RuleId};

/// Why a case was handed off to an independent blank-context reviewer (System 2).
/// Deliberately omits System 1 scores, thresholds, verdicts, and implementer objection rationale.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HandoffTrigger {
    NeedsIndependentReview,
    UnjudgeableAlternativeReview,
}

/// Structurally blind review packet handed to a blank-context independent subagent (O3).
/// By construction, this type has NO fields for System 1 score, System 1 judgment, thresholds,
/// or implementer reasoning/objection text, preventing anchoring bias on initial review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPacket {
    pub premise_digest: Digest256,
    pub rule_id: RuleId,
    pub severity: Severity,
    pub trigger: HandoffTrigger,
    pub path: RepoRelPath,
    pub start_line: u32,
    pub end_line: u32,
    pub rule_question: String,
    pub criteria: Vec<String>,
    pub target_snippet: String,
    pub related_context: String,
    pub diff_excerpt: Option<String>,
    pub spec_refs: Vec<RepoRelPath>,
}

/// Reviewer role allowed to author a `ResolutionRecord`.
/// The implementer role is structurally excluded so implementers cannot override findings themselves (O3).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawReviewerRole", into = "RawReviewerRole")]
pub enum ReviewerRole {
    IndependentAgent,
    Human,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawReviewerRole {
    IndependentAgent,
    Human,
    Implementer,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ResolutionError {
    #[error(
        "implementer self-override is forbidden; independent review or human approval required"
    )]
    ImplementerSelfOverrideForbidden,
    #[error("resolution rationale must not be empty")]
    EmptyRationale,
}

impl TryFrom<RawReviewerRole> for ReviewerRole {
    type Error = ResolutionError;

    fn try_from(raw: RawReviewerRole) -> Result<Self, Self::Error> {
        match raw {
            RawReviewerRole::IndependentAgent => Ok(Self::IndependentAgent),
            RawReviewerRole::Human => Ok(Self::Human),
            RawReviewerRole::Implementer => Err(ResolutionError::ImplementerSelfOverrideForbidden),
        }
    }
}

impl From<ReviewerRole> for RawReviewerRole {
    fn from(role: ReviewerRole) -> Self {
        match role {
            ReviewerRole::IndependentAgent => Self::IndependentAgent,
            ReviewerRole::Human => Self::Human,
        }
    }
}

/// Durable resolution produced by System 2 (independent subagent) or human review.
/// Bound to `premise_digest` (target + related context + rule): any change automatically invalidates reuse.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawResolutionRecord")]
pub struct ResolutionRecord {
    pub premise_digest: Digest256,
    pub rule_id: RuleId,
    pub path: RepoRelPath,
    pub kind: ResolutionKind,
    pub reviewer: ReviewerRole,
    pub rationale: String,
    pub evidence_refs: Vec<String>,
}

#[derive(Deserialize)]
struct RawResolutionRecord {
    premise_digest: Digest256,
    rule_id: RuleId,
    path: RepoRelPath,
    kind: ResolutionKind,
    reviewer: ReviewerRole,
    rationale: String,
    evidence_refs: Vec<String>,
}

impl TryFrom<RawResolutionRecord> for ResolutionRecord {
    type Error = ResolutionError;

    fn try_from(raw: RawResolutionRecord) -> Result<Self, Self::Error> {
        Self::try_new(
            raw.premise_digest,
            raw.rule_id,
            raw.path,
            raw.kind,
            raw.reviewer,
            raw.rationale,
            raw.evidence_refs,
        )
    }
}

impl ResolutionRecord {
    pub fn try_new(
        premise_digest: Digest256,
        rule_id: RuleId,
        path: RepoRelPath,
        kind: ResolutionKind,
        reviewer: ReviewerRole,
        rationale: String,
        evidence_refs: Vec<String>,
    ) -> Result<Self, ResolutionError> {
        if rationale.trim().is_empty() {
            return Err(ResolutionError::EmptyRationale);
        }
        Ok(Self {
            premise_digest,
            rule_id,
            path,
            kind,
            reviewer,
            rationale,
            evidence_refs,
        })
    }

    pub fn matches_premise(&self, current_premise: Digest256) -> bool {
        self.premise_digest == current_premise
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn review_packet_json_never_contains_s1_score_or_judgment_fields() {
        let packet = ReviewPacket {
            premise_digest: Digest256::from_parts("premise", &[b"a"]),
            rule_id: RuleId::try_new("comment/contradicts-code").unwrap(),
            severity: Severity::Standard,
            trigger: HandoffTrigger::NeedsIndependentReview,
            path: RepoRelPath::try_new("src/lib.rs").unwrap(),
            start_line: 10,
            end_line: 14,
            rule_question: "Does this comment contradict the code it describes?".into(),
            criteria: vec!["Check observable behavior only.".into()],
            target_snippet: "// retries 3 times\nfn run() {}".into(),
            related_context: "fn run() {}".into(),
            diff_excerpt: Some("- retry(3)".into()),
            spec_refs: vec![RepoRelPath::try_new("AGENTS.md").unwrap()],
        };
        let json = serde_json::to_string(&packet).unwrap();
        for forbidden in [
            "\"score\"",
            "\"judgment\"",
            "\"flag_at\"",
            "\"pass_below\"",
            "\"implementer\"",
            "\"objection\"",
        ] {
            assert!(
                !json.contains(forbidden),
                "leaked field {forbidden} in {json}"
            );
        }
    }

    #[test]
    fn resolution_record_rejects_implementer_self_override_on_deserialize() {
        let bad = r#"{
            "premise_digest": [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
            "rule_id": "comment/contradicts-code",
            "path": "src/lib.rs",
            "kind": "Dismissed",
            "reviewer": "implementer",
            "rationale": "looks fine to me",
            "evidence_refs": []
        }"#;
        let parsed: Result<ResolutionRecord, _> = serde_json::from_str(bad);
        assert!(parsed.is_err());
    }

    #[test]
    fn resolution_record_rejects_blank_rationale_on_deserialize() {
        let bad = r#"{
            "premise_digest": [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
            "rule_id": "comment/contradicts-code",
            "path": "src/lib.rs",
            "kind": "Dismissed",
            "reviewer": "independent_agent",
            "rationale": "   ",
            "evidence_refs": []
        }"#;
        let parsed: Result<ResolutionRecord, _> = serde_json::from_str(bad);
        assert!(parsed.is_err());
    }

    #[test]
    fn resolution_invalidates_when_premise_changes() {
        let p1 = Digest256::from_parts("premise", &[b"comment", b"code-v1", b"rule-v1"]);
        let p2 = Digest256::from_parts("premise", &[b"comment", b"code-v2", b"rule-v1"]);
        let rec = ResolutionRecord::try_new(
            p1,
            RuleId::try_new("comment/contradicts-code").unwrap(),
            RepoRelPath::try_new("src/lib.rs").unwrap(),
            ResolutionKind::Dismissed,
            ReviewerRole::IndependentAgent,
            "Verified behavior matches comment.".into(),
            vec![],
        )
        .unwrap();
        assert!(rec.matches_premise(p1));
        assert!(!rec.matches_premise(p2));
    }
}

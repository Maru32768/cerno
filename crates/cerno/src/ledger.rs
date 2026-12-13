use std::collections::BTreeMap;

use cerno_kernel::gate::ResolutionKind;
use cerno_kernel::primitives::{Digest256, RepoRelPath, RuleId};
use cerno_kernel::review::ResolutionRecord;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LedgerError {
    #[error("resolution ledger is not valid UTF-8")]
    InvalidUtf8,
    #[error("invalid resolution record on line {line}")]
    InvalidRecord { line: usize },
    #[error("conflicting resolution records for the same premise and rule on line {line}")]
    ConflictingResolution { line: usize },
}

/// Read-only index of `.cerno/resolutions.jsonl`.
/// Enforces conflict detection across `(premise_digest, rule_id)` while preserving per-path
/// resolution entries so identical snippets in distinct files resolve deterministically.
#[derive(Clone, Debug, Default)]
pub struct ResolutionLedger {
    entries: BTreeMap<(Digest256, RuleId, RepoRelPath), ResolutionRecord>,
}

impl ResolutionLedger {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Parses JSONL resolution records, deduplicating identical outcomes and rejecting
    /// malformed records, `implementer` self-overrides, or conflicting resolutions (ADR-0005 §3).
    pub fn parse(bytes: Option<&[u8]>) -> Result<Self, LedgerError> {
        let Some(raw) = bytes else {
            return Ok(Self::empty());
        };
        let text = std::str::from_utf8(raw).map_err(|_| LedgerError::InvalidUtf8)?;
        let mut kind_by_premise_rule: BTreeMap<(Digest256, RuleId), ResolutionKind> =
            BTreeMap::new();
        let mut entries: BTreeMap<(Digest256, RuleId, RepoRelPath), ResolutionRecord> =
            BTreeMap::new();

        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let line_no = idx + 1;
            let rec: ResolutionRecord = serde_json::from_str(trimmed)
                .map_err(|_| LedgerError::InvalidRecord { line: line_no })?;
            let conflict_key = (rec.premise_digest, rec.rule_id.clone());
            if let Some(&existing_kind) = kind_by_premise_rule.get(&conflict_key) {
                if existing_kind != rec.kind {
                    return Err(LedgerError::ConflictingResolution { line: line_no });
                }
            } else {
                kind_by_premise_rule.insert(conflict_key, rec.kind);
            }

            let entry_key = (rec.premise_digest, rec.rule_id.clone(), rec.path.clone());
            entries.entry(entry_key).or_insert(rec);
        }

        Ok(Self { entries })
    }

    pub fn lookup(
        &self,
        premise_digest: Digest256,
        rule_id: &RuleId,
        path: &RepoRelPath,
    ) -> Option<&ResolutionRecord> {
        let rec = self
            .entries
            .get(&(premise_digest, rule_id.clone(), path.clone()))?;
        if rec.matches_premise(premise_digest) {
            Some(rec)
        } else {
            None
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerno_kernel::review::ReviewerRole;

    fn sample_line_for_path(path: &str, kind: ResolutionKind, reviewer: ReviewerRole) -> String {
        let digest = Digest256::from_parts("test.premise", &[b"hello"]);
        let rec = ResolutionRecord::try_new(
            digest,
            RuleId::try_new("comment/contradicts-code").unwrap(),
            RepoRelPath::try_new(path).unwrap(),
            kind,
            reviewer,
            "Verified directly against code.".into(),
            vec![format!("{path}:10")],
        )
        .unwrap();
        serde_json::to_string(&rec).unwrap()
    }

    #[test]
    fn deduplicates_identical_resolution_rows_idempotently() {
        let line = sample_line_for_path(
            "src/lib.rs",
            ResolutionKind::Dismissed,
            ReviewerRole::IndependentAgent,
        );
        let body = format!("{line}\n\n{line}\n");
        let ledger = ResolutionLedger::parse(Some(body.as_bytes())).unwrap();
        assert_eq!(ledger.len(), 1);
    }

    #[test]
    fn preserves_distinct_paths_sharing_premise_digest_regardless_of_row_order() {
        let a = sample_line_for_path(
            "src/a.rs",
            ResolutionKind::Dismissed,
            ReviewerRole::IndependentAgent,
        );
        let b = sample_line_for_path(
            "src/b.rs",
            ResolutionKind::Dismissed,
            ReviewerRole::IndependentAgent,
        );
        let digest = Digest256::from_parts("test.premise", &[b"hello"]);
        let rule = RuleId::try_new("comment/contradicts-code").unwrap();
        let path_a = RepoRelPath::try_new("src/a.rs").unwrap();
        let path_b = RepoRelPath::try_new("src/b.rs").unwrap();

        for body in [format!("{a}\n{b}\n"), format!("{b}\n{a}\n")] {
            let ledger = ResolutionLedger::parse(Some(body.as_bytes())).unwrap();
            assert_eq!(ledger.len(), 2);
            assert!(ledger.lookup(digest, &rule, &path_a).is_some());
            assert!(ledger.lookup(digest, &rule, &path_b).is_some());
        }
    }

    #[test]
    fn rejects_conflicting_resolutions_for_same_premise_and_rule() {
        let a = sample_line_for_path(
            "src/a.rs",
            ResolutionKind::Dismissed,
            ReviewerRole::IndependentAgent,
        );
        let b = sample_line_for_path("src/b.rs", ResolutionKind::Confirmed, ReviewerRole::Human);
        let body = format!("{a}\n{b}\n");
        let err = ResolutionLedger::parse(Some(body.as_bytes())).unwrap_err();
        assert!(matches!(
            err,
            LedgerError::ConflictingResolution { line: 2 }
        ));
    }

    #[test]
    fn rejects_implementer_self_override_row() {
        let bad = r#"{"premise_digest":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],"rule_id":"comment/contradicts-code","path":"src/lib.rs","kind":"Dismissed","reviewer":"implementer","rationale":"fine","evidence_refs":[]}"#;
        let err = ResolutionLedger::parse(Some(bad.as_bytes())).unwrap_err();
        assert!(matches!(err, LedgerError::InvalidRecord { line: 1 }));
    }
}

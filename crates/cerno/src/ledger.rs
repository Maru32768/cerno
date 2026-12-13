use std::collections::BTreeMap;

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

/// Read-only index of `.cerno/resolutions.jsonl` keyed by `(premise_digest, rule_id)`.
#[derive(Clone, Debug, Default)]
pub struct ResolutionLedger {
    entries: BTreeMap<(Digest256, RuleId), ResolutionRecord>,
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
        let mut entries: BTreeMap<(Digest256, RuleId), ResolutionRecord> = BTreeMap::new();

        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let line_no = idx + 1;
            let rec: ResolutionRecord = serde_json::from_str(trimmed)
                .map_err(|_| LedgerError::InvalidRecord { line: line_no })?;
            let key = (rec.premise_digest, rec.rule_id.clone());
            if let Some(existing) = entries.get(&key) {
                if existing.kind != rec.kind {
                    return Err(LedgerError::ConflictingResolution { line: line_no });
                }
                // Identical outcome rows are deduplicated idempotently.
                continue;
            }
            entries.insert(key, rec);
        }

        Ok(Self { entries })
    }

    pub fn lookup(
        &self,
        premise_digest: Digest256,
        rule_id: &RuleId,
        path: &RepoRelPath,
    ) -> Option<&ResolutionRecord> {
        let rec = self.entries.get(&(premise_digest, rule_id.clone()))?;
        if rec.path == *path && rec.matches_premise(premise_digest) {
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
    use cerno_kernel::gate::ResolutionKind;
    use cerno_kernel::review::ReviewerRole;

    fn sample_line(kind: ResolutionKind, reviewer: ReviewerRole) -> String {
        let digest = Digest256::from_parts("test.premise", &[b"hello"]);
        let rec = ResolutionRecord::try_new(
            digest,
            RuleId::try_new("comment/contradicts-code").unwrap(),
            RepoRelPath::try_new("src/lib.rs").unwrap(),
            kind,
            reviewer,
            "Verified directly against code.".into(),
            vec!["src/lib.rs:10".into()],
        )
        .unwrap();
        serde_json::to_string(&rec).unwrap()
    }

    #[test]
    fn deduplicates_identical_resolution_rows_idempotently() {
        let line = sample_line(ResolutionKind::Dismissed, ReviewerRole::IndependentAgent);
        let body = format!("{line}\n\n{line}\n");
        let ledger = ResolutionLedger::parse(Some(body.as_bytes())).unwrap();
        assert_eq!(ledger.len(), 1);
    }

    #[test]
    fn rejects_conflicting_resolutions_for_same_premise_and_rule() {
        let a = sample_line(ResolutionKind::Dismissed, ReviewerRole::IndependentAgent);
        let b = sample_line(ResolutionKind::Confirmed, ReviewerRole::Human);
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

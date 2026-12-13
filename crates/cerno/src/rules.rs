use cerno_kernel::gate::Severity;
use cerno_kernel::primitives::{Digest256, RuleId, RuleIdError};

/// Immutable definition of a semantic quality rule evaluated on extracted subjects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleSpec {
    pub id: RuleId,
    pub severity: Severity,
    pub question: &'static str,
    pub criteria: &'static [&'static str],
    pub remediation_hint: &'static str,
    pub rule_digest: Digest256,
}

impl RuleSpec {
    fn try_build(
        id: &'static str,
        severity: Severity,
        question: &'static str,
        criteria: &'static [&'static str],
        remediation_hint: &'static str,
    ) -> Result<Self, RuleIdError> {
        let rule_id = RuleId::try_new(id)?;
        let mut parts: Vec<&[u8]> = Vec::with_capacity(2 + criteria.len());
        parts.push(rule_id.as_str().as_bytes());
        parts.push(question.as_bytes());
        for c in criteria {
            parts.push(c.as_bytes());
        }
        let rule_digest = Digest256::from_parts("cerno.rule.v1", &parts);
        Ok(Self {
            id: rule_id,
            severity,
            question,
            criteria,
            remediation_hint,
            rule_digest,
        })
    }
}

/// Built-in MVP comment rules. Shipped as `Advisory` until calibrated and promoted (ADR-0005 §1).
pub fn builtin_comment_rules() -> Result<Vec<RuleSpec>, RuleIdError> {
    Ok(vec![
        RuleSpec::try_build(
            "comment/contradicts-code",
            Severity::Advisory,
            "Does this comment make a factual claim about behavior, invariants, parameters, return values, or side effects that contradicts the associated code?",
            &[
                "Compare observable code behavior against concrete claims stated in the comment.",
                "Flag only factual contradictions or stale behavioral claims, not style preferences.",
                "If correctness depends on external specifications or unshown callers, do not guess.",
            ],
            "Update the comment to match current behavior or fix the code if the comment states the intended invariant.",
        )?,
        RuleSpec::try_build(
            "comment/restates-code",
            Severity::Advisory,
            "Does this comment merely restate what the immediately associated code obviously does without explaining non-obvious rationale, constraints, or invariants?",
            &[
                "Preserve comments that explain WHY, hidden constraints, workarounds, safety invariants, or public API contracts.",
                "Flag comments that only paraphrase syntax or identifier names already obvious from the code.",
            ],
            "Remove the redundant narration or rewrite it to state the non-obvious constraint or rationale.",
        )?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_rules_build_deterministically_with_advisory_default() {
        let r1 = builtin_comment_rules().unwrap();
        let r2 = builtin_comment_rules().unwrap();
        assert_eq!(r1, r2);
        assert_eq!(r1.len(), 2);
        assert!(r1.iter().all(|r| r.severity == Severity::Advisory));
    }
}

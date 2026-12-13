use alloc::collections::BTreeMap;
use serde::{Deserialize, Serialize};

use crate::gate::{Cause, DefectCause, Judgment, ResolutionKind, Severity, UnitOutcome};

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ExcludeReason {
    Unchanged,
    ExcludedGlob,
    GeneratedOrVendor,
    LicenseHeader,
    Directive,
    EmptyOrDivider,
    BinaryOrTooLarge,
    Submodule,
    UnsupportedLanguage,
}

/// Level 1 accounting (comment-unit denominator): `enumerated == sum(excluded) + unbound + selected`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentTally {
    pub enumerated: u64,
    pub excluded: BTreeMap<ExcludeReason, u64>,
    pub unbound: u64,
    pub selected: u64,
}

impl CommentTally {
    pub fn empty() -> Self {
        Self {
            enumerated: 0,
            excluded: BTreeMap::new(),
            unbound: 0,
            selected: 0,
        }
    }

    pub fn verify_identity(&self) -> Result<(), DefectCause> {
        let excluded_sum = self
            .excluded
            .values()
            .try_fold(0u64, |acc, &v| acc.checked_add(v))
            .ok_or(DefectCause::InvariantBroken)?;
        let accounted = excluded_sum
            .checked_add(self.unbound)
            .and_then(|v| v.checked_add(self.selected))
            .ok_or(DefectCause::InvariantBroken)?;
        if accounted == self.enumerated {
            Ok(())
        } else {
            Err(DefectCause::InvariantBroken)
        }
    }
}

/// Level 2 accounting (case denominator):
/// `expected_cases == resolved + flag + pass + escalate + transient + unjudgeable + defect`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseTally {
    pub expected_cases: u64,
    pub resolved_confirmed: u64,
    pub resolved_dismissed: u64,
    pub resolved_unresolved_normal: u64,
    pub resolved_unresolved_high: u64,
    pub flag_advisory: u64,
    pub flag_blocking: u64,
    pub pass: u64,
    pub escalate: u64,
    pub transient: u64,
    pub unjudgeable: u64,
    pub defect: u64,
}

impl CaseTally {
    pub const fn new(expected_cases: u64) -> Self {
        Self {
            expected_cases,
            resolved_confirmed: 0,
            resolved_dismissed: 0,
            resolved_unresolved_normal: 0,
            resolved_unresolved_high: 0,
            flag_advisory: 0,
            flag_blocking: 0,
            pass: 0,
            escalate: 0,
            transient: 0,
            unjudgeable: 0,
            defect: 0,
        }
    }

    pub fn record(&mut self, outcome: UnitOutcome) {
        match outcome {
            UnitOutcome::Resolved { kind, severity } => match kind {
                ResolutionKind::Confirmed => {
                    self.resolved_confirmed += 1;
                    match severity {
                        Severity::Advisory => self.flag_advisory += 1,
                        Severity::Standard | Severity::High => self.flag_blocking += 1,
                    }
                }
                ResolutionKind::Dismissed => self.resolved_dismissed += 1,
                ResolutionKind::Unresolved => match severity {
                    Severity::High => self.resolved_unresolved_high += 1,
                    Severity::Advisory | Severity::Standard => self.resolved_unresolved_normal += 1,
                },
            },
            UnitOutcome::Judged {
                judgment, severity, ..
            } => match judgment {
                Judgment::Flag => match severity {
                    Severity::Advisory => self.flag_advisory += 1,
                    Severity::Standard | Severity::High => self.flag_blocking += 1,
                },
                Judgment::Pass => self.pass += 1,
                Judgment::Escalate => self.escalate += 1,
            },
            UnitOutcome::Indeterminate { cause, .. } => match cause {
                Cause::Transient(_) => self.transient += 1,
                Cause::Unjudgeable(_) => self.unjudgeable += 1,
                Cause::Defect(_) => self.defect += 1,
            },
        }
    }

    pub fn verify_identity(&self) -> Result<(), DefectCause> {
        // Confirmed resolutions are also counted in `flag_advisory`/`flag_blocking` for exit decisions,
        // so subtract `resolved_confirmed` once to avoid double-counting in the case partition sum.
        let flags_from_judged = self
            .flag_advisory
            .checked_add(self.flag_blocking)
            .and_then(|v| v.checked_sub(self.resolved_confirmed))
            .ok_or(DefectCause::InvariantBroken)?;

        let total = [
            self.resolved_confirmed,
            self.resolved_dismissed,
            self.resolved_unresolved_normal,
            self.resolved_unresolved_high,
            flags_from_judged,
            self.pass,
            self.escalate,
            self.transient,
            self.unjudgeable,
            self.defect,
        ]
        .into_iter()
        .try_fold(0u64, u64::checked_add)
        .ok_or(DefectCause::InvariantBroken)?;

        if total == self.expected_cases {
            Ok(())
        } else {
            Err(DefectCause::InvariantBroken)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::{Basis, TransientCause, UnjudgeableReason};
    use crate::primitives::Score;
    use proptest::prelude::*;

    fn arb_outcome() -> impl Strategy<Value = UnitOutcome> {
        prop_oneof![
            Just(UnitOutcome::Resolved {
                kind: ResolutionKind::Confirmed,
                severity: Severity::High,
            }),
            Just(UnitOutcome::Resolved {
                kind: ResolutionKind::Dismissed,
                severity: Severity::Standard,
            }),
            Just(UnitOutcome::Resolved {
                kind: ResolutionKind::Unresolved,
                severity: Severity::Standard,
            }),
            Just(UnitOutcome::Resolved {
                kind: ResolutionKind::Unresolved,
                severity: Severity::High,
            }),
            Just(UnitOutcome::Judged {
                judgment: Judgment::Flag,
                basis: Basis::Band,
                score: Score::ONE,
                severity: Severity::Standard,
            }),
            Just(UnitOutcome::Judged {
                judgment: Judgment::Flag,
                basis: Basis::Band,
                score: Score::ONE,
                severity: Severity::Advisory,
            }),
            Just(UnitOutcome::Judged {
                judgment: Judgment::Pass,
                basis: Basis::Band,
                score: Score::ZERO,
                severity: Severity::Standard,
            }),
            Just(UnitOutcome::Judged {
                judgment: Judgment::Escalate,
                basis: Basis::Band,
                score: Score::try_from_ppm(500_000).unwrap(),
                severity: Severity::Standard,
            }),
            Just(UnitOutcome::Indeterminate {
                cause: Cause::Transient(TransientCause::Offline),
                severity: Severity::Standard,
            }),
            Just(UnitOutcome::Indeterminate {
                cause: Cause::Unjudgeable(UnjudgeableReason::SecretSuspected),
                severity: Severity::Standard,
            }),
            Just(UnitOutcome::Indeterminate {
                cause: Cause::Defect(DefectCause::Panic),
                severity: Severity::High,
            }),
        ]
    }

    proptest! {
        #[test]
        fn case_tally_identity_holds_for_any_outcome_stream(outcomes in prop::collection::vec(arb_outcome(), 0..50)) {
            let mut tally = CaseTally::new(outcomes.len() as u64);
            for o in outcomes {
                tally.record(o);
            }
            prop_assert_eq!(tally.verify_identity(), Ok(()));
        }

        #[test]
        fn comment_tally_detects_dropped_items(
            exc in 0u64..100,
            unbound in 0u64..100,
            selected in 0u64..100,
        ) {
            let mut t = CommentTally::empty();
            t.excluded.insert(ExcludeReason::Unchanged, exc);
            t.unbound = unbound;
            t.selected = selected;
            t.enumerated = exc + unbound + selected;
            prop_assert_eq!(t.verify_identity(), Ok(()));

            t.enumerated += 1;
            prop_assert_eq!(t.verify_identity(), Err(DefectCause::InvariantBroken));
        }
    }
}

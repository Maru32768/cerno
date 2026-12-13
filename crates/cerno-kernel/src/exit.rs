use serde::{Deserialize, Serialize};

use crate::tally::CaseTally;

/// Provisional exit-code contract (subject to refinement in O3 detailed ADR).
/// Priority: UsageOrConfig (2) > Internal (4) > Findings (1) > Incomplete (3) > Ok (0).
#[repr(u8)]
#[must_use]
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ExitStatus {
    Ok = 0,
    Findings = 1,
    UsageOrConfig = 2,
    Incomplete = 3,
    Internal = 4,
}

impl ExitStatus {
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// Policy knob for deterministic per-unit `Unjudgeable` cases (exact default settled in O3 ADR).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UnjudgeablePolicy {
    Fail,
    ReportOnly,
}

/// Single authoritative function mapping a verified `CaseTally` to an `ExitStatus`.
pub fn exit_of(tally: &CaseTally, on_unjudgeable: UnjudgeablePolicy) -> ExitStatus {
    if tally.defect > 0 || tally.verify_identity().is_err() {
        return ExitStatus::Internal;
    }
    let unjudgeable_blocks = match on_unjudgeable {
        UnjudgeablePolicy::Fail => tally.unjudgeable > 0,
        UnjudgeablePolicy::ReportOnly => false,
    };
    if tally.flag_blocking > 0 || tally.resolved_unresolved_high > 0 || unjudgeable_blocks {
        return ExitStatus::Findings;
    }
    if tally.transient > 0 {
        return ExitStatus::Incomplete;
    }
    ExitStatus::Ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::{
        Cause, DefectCause, Judgment, ResolutionKind, Severity, TransientCause, UnitOutcome,
    };
    use crate::primitives::Score;

    #[test]
    fn defect_takes_precedence_over_findings_and_transient() {
        let mut t = CaseTally::new(3);
        t.record(UnitOutcome::Indeterminate {
            cause: Cause::Transient(TransientCause::Offline),
            severity: Severity::Standard,
        });
        t.record(UnitOutcome::Judged {
            judgment: Judgment::Flag,
            basis: crate::gate::Basis::Band,
            score: Score::ONE,
            severity: Severity::High,
        });
        t.record(UnitOutcome::Indeterminate {
            cause: Cause::Defect(DefectCause::Panic),
            severity: Severity::High,
        });
        assert_eq!(exit_of(&t, UnjudgeablePolicy::Fail), ExitStatus::Internal);
    }

    #[test]
    fn unresolved_stop_depends_on_severity() {
        let mut low = CaseTally::new(1);
        low.record(UnitOutcome::Resolved {
            kind: ResolutionKind::Unresolved,
            severity: Severity::Standard,
        });
        assert_eq!(exit_of(&low, UnjudgeablePolicy::Fail), ExitStatus::Ok);

        let mut high = CaseTally::new(1);
        high.record(UnitOutcome::Resolved {
            kind: ResolutionKind::Unresolved,
            severity: Severity::High,
        });
        assert_eq!(
            exit_of(&high, UnjudgeablePolicy::Fail),
            ExitStatus::Findings
        );
    }
}

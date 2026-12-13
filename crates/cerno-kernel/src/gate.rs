use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::primitives::{PpmDelta, Score, ScoreRange};

/// Rule impact tier orthogonal to System 1 confidence (`Judgment`).
/// Concrete tier names and stop matrices remain provisional until finalized in detailed ADR.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Severity {
    Advisory,
    Standard,
    High,
}

/// Core quality judgment produced by the Pure Gate. Intentionally does NOT implement `Default`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Judgment {
    Flag,
    Pass,
    Escalate,
}

/// Deterministic risk features that protect high-risk cases from automated `Flag`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RiskFeature {
    ExternalAuthorityRef,
    InvisibleControlChars,
}

/// Why the Pure Gate emitted a given `Judgment`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Basis {
    Band,
    RiskVeto(RiskFeature),
    AutomationCapped,
}

/// Retryable environmental or runtime failure (eligible for `jigu` `ENV_BLOCKED`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TransientCause {
    Unreachable,
    RateLimited,
    AuthRejected,
    Offline,
    BudgetExhausted,
    DeadlineExceeded,
}

/// Deterministic per-unit unjudgeable reason (reproduces on identical input; never Exit 3).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum UnjudgeableReason {
    SecretSuspected,
    DenyGlob,
    ContextExceeded,
    Unparseable,
    ProviderDeclined,
    TooLarge,
    TooDeep,
    Untracked,
}

/// Internal `cerno` bug or invariant break (never retried as an environment issue).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DefectCause {
    Panic,
    InvariantBroken,
    RequestRejected,
}

/// Exhaustive 3-class failure algebra separating transient, deterministic unjudgeable, and defects.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Cause {
    Transient(TransientCause),
    Unjudgeable(UnjudgeableReason),
    Defect(DefectCause),
}

/// Outcome recorded by an independent System 2 reviewer or human in the resolution ledger.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ResolutionKind {
    Confirmed,
    Dismissed,
    Unresolved,
}

/// Outcome of a single `(subject, rule)` case. Intentionally excludes comment-level `Excluded`.
#[must_use]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UnitOutcome {
    Resolved {
        kind: ResolutionKind,
        severity: Severity,
    },
    Judged {
        judgment: Judgment,
        basis: Basis,
        score: Score,
        severity: Severity,
    },
    Indeterminate {
        cause: Cause,
        severity: Severity,
    },
}

/// Startup-validated effective threshold band for a `(rule, backend)` pair.
/// Intentionally does NOT implement `Deserialize`: construct exclusively via `GateBand::new`.
/// Eliminates runtime arithmetic and prevents unreachable bands on clamped models (e.g. Gemini `0.01..=0.99`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct GateBand {
    pass_below_eff: Option<Score>,
    flag_at_eff: Option<Score>,
    automation_capped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum BandError {
    #[error("effective pass_below ({pass_below_eff}) is not strictly above model floor ({floor})")]
    PassUnreachable { pass_below_eff: u32, floor: u32 },
    #[error(
        "effective band crosses: pass_below_eff ({pass_below_eff}) > flag_at_eff ({flag_at_eff})"
    )]
    CrossedBand {
        pass_below_eff: u32,
        flag_at_eff: u32,
    },
    #[error("raw pass_below ({pass_below}) exceeds raw flag_at ({flag_at})")]
    RawThresholdsInverted { pass_below: u32, flag_at: u32 },
}

impl GateBand {
    /// Builds a validated `GateBand` once at startup/calibration bind time.
    ///
    /// - If `flag_at + wobble > range.ceil()`, normalizes `flag_at_eff = None` with
    ///   `automation_capped = true` so saturated bands are surfaced explicitly instead of
    ///   silently collapsing into `Basis::Band`.
    /// - If `pass_below` is supplied, requires `pass_below - wobble > range.floor()` so `Pass`
    ///   remains reachable within `range`.
    pub fn new(
        pass_below: Option<Score>,
        flag_at: Option<Score>,
        wobble: PpmDelta,
        range: ScoreRange,
    ) -> Result<Self, BandError> {
        if let (Some(lo), Some(hi)) = (pass_below, flag_at)
            && lo.ppm() > hi.ppm()
        {
            return Err(BandError::RawThresholdsInverted {
                pass_below: lo.ppm(),
                flag_at: hi.ppm(),
            });
        }

        let pass_below_eff = match pass_below {
            Some(lo) => {
                let eff = lo.ppm().saturating_sub(wobble.ppm());
                if eff <= range.floor().ppm() {
                    return Err(BandError::PassUnreachable {
                        pass_below_eff: eff,
                        floor: range.floor().ppm(),
                    });
                }
                let eff_score = Score::try_from_ppm(eff.min(range.ceil().ppm())).map_err(|_| {
                    BandError::PassUnreachable {
                        pass_below_eff: eff,
                        floor: range.floor().ppm(),
                    }
                })?;
                Some(eff_score)
            }
            None => None,
        };

        let (flag_at_eff, automation_capped) = match flag_at {
            Some(hi) => {
                let eff = hi.ppm().saturating_add(wobble.ppm());
                if eff > range.ceil().ppm() {
                    (None, true)
                } else {
                    let eff_score =
                        Score::try_from_ppm(eff).map_err(|_| BandError::CrossedBand {
                            pass_below_eff: pass_below_eff.map_or(0, Score::ppm),
                            flag_at_eff: eff,
                        })?;
                    (Some(eff_score), false)
                }
            }
            None => (None, true),
        };

        if let (Some(lo), Some(hi)) = (pass_below_eff, flag_at_eff)
            && lo.ppm() > hi.ppm()
        {
            return Err(BandError::CrossedBand {
                pass_below_eff: lo.ppm(),
                flag_at_eff: hi.ppm(),
            });
        }

        Ok(Self {
            pass_below_eff,
            flag_at_eff,
            automation_capped,
        })
    }

    pub const fn pass_below_eff(&self) -> Option<Score> {
        self.pass_below_eff
    }

    pub const fn flag_at_eff(&self) -> Option<Score> {
        self.flag_at_eff
    }

    pub const fn is_automation_capped(&self) -> bool {
        self.automation_capped
    }
}

/// Pure, total, monotonic Gate function. Performs zero arithmetic; compares only against validated `GateBand`.
pub fn evaluate_gate(
    observed: Result<Score, Cause>,
    band: &GateBand,
    severity: Severity,
    risk_veto: Option<RiskFeature>,
) -> UnitOutcome {
    let score = match observed {
        Ok(s) => s,
        Err(cause) => return UnitOutcome::Indeterminate { cause, severity },
    };

    if band.flag_at_eff.is_some_and(|hi| score >= hi) {
        return match risk_veto {
            Some(feature) => UnitOutcome::Judged {
                judgment: Judgment::Escalate,
                basis: Basis::RiskVeto(feature),
                score,
                severity,
            },
            None => UnitOutcome::Judged {
                judgment: Judgment::Flag,
                basis: Basis::Band,
                score,
                severity,
            },
        };
    }

    if band.pass_below_eff.is_some_and(|lo| score < lo) {
        return UnitOutcome::Judged {
            judgment: Judgment::Pass,
            basis: Basis::Band,
            score,
            severity,
        };
    }

    let basis = if band.automation_capped && band.flag_at_eff.is_none() {
        Basis::AutomationCapped
    } else {
        Basis::Band
    };
    UnitOutcome::Judged {
        judgment: Judgment::Escalate,
        basis,
        score,
        severity,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn gemini_clamped_upper_overflow_normalizes_to_automation_capped() {
        // flag_at 0.95 + wobble 0.08 = 1.03 > Gemini ceil 0.99 => AutomationCapped (never silent Band)
        let band = GateBand::new(
            Some(Score::try_from_ppm(200_000).unwrap()),
            Some(Score::try_from_ppm(950_000).unwrap()),
            PpmDelta::try_new(80_000).unwrap(),
            ScoreRange::GEMINI_DECISION_1,
        )
        .unwrap();
        assert!(band.is_automation_capped());
        assert_eq!(band.flag_at_eff(), None);

        let out = evaluate_gate(
            Ok(Score::try_from_ppm(990_000).unwrap()),
            &band,
            Severity::Standard,
            None,
        );
        assert_eq!(
            out,
            UnitOutcome::Judged {
                judgment: Judgment::Escalate,
                basis: Basis::AutomationCapped,
                score: Score::try_from_ppm(990_000).unwrap(),
                severity: Severity::Standard,
            }
        );
    }

    #[test]
    fn unreachable_pass_below_floor_is_rejected_at_startup() {
        let err = GateBand::new(
            Some(Score::try_from_ppm(50_000).unwrap()),
            Some(Score::try_from_ppm(800_000).unwrap()),
            PpmDelta::try_new(80_000).unwrap(),
            ScoreRange::GEMINI_DECISION_1,
        )
        .unwrap_err();
        assert!(matches!(err, BandError::PassUnreachable { .. }));
    }

    #[test]
    fn risk_veto_only_demotes_flag_and_leaves_pass_untouched() {
        let band = GateBand::new(
            Some(Score::try_from_ppm(200_000).unwrap()),
            Some(Score::try_from_ppm(800_000).unwrap()),
            PpmDelta::try_new(20_000).unwrap(),
            ScoreRange::GEMINI_DECISION_1,
        )
        .unwrap();

        let pass = evaluate_gate(
            Ok(Score::try_from_ppm(50_000).unwrap()),
            &band,
            Severity::Standard,
            Some(RiskFeature::ExternalAuthorityRef),
        );
        assert!(matches!(
            pass,
            UnitOutcome::Judged {
                judgment: Judgment::Pass,
                ..
            }
        ));

        let vetoed = evaluate_gate(
            Ok(Score::try_from_ppm(900_000).unwrap()),
            &band,
            Severity::Standard,
            Some(RiskFeature::ExternalAuthorityRef),
        );
        assert!(matches!(
            vetoed,
            UnitOutcome::Judged {
                judgment: Judgment::Escalate,
                basis: Basis::RiskVeto(RiskFeature::ExternalAuthorityRef),
                ..
            }
        ));
    }

    proptest! {
        #[test]
        fn valid_band_guarantees_reachability_and_monotonicity(
            lo in 20_000u32..400_000u32,
            hi in 500_000u32..950_000u32,
            wobble in 0u32..40_000u32,
            s1 in 10_000u32..=990_000u32,
            s2 in 10_000u32..=990_000u32,
        ) {
            let range = ScoreRange::GEMINI_DECISION_1;
            let Ok(band) = GateBand::new(
                Some(Score::try_from_ppm(lo).unwrap()),
                Some(Score::try_from_ppm(hi).unwrap()),
                PpmDelta::try_new(wobble).unwrap(),
                range,
            ) else {
                return Ok(());
            };

            // Floor must always be able to reach Pass when pass_below_eff is Some.
            if band.pass_below_eff().is_some() {
                let floor_out = evaluate_gate(Ok(range.floor()), &band, Severity::Standard, None);
                let is_pass = matches!(
                    floor_out,
                    UnitOutcome::Judged { judgment: Judgment::Pass, .. }
                );
                prop_assert!(is_pass);
            }

            // Ceil must always be able to reach Flag when flag_at_eff is Some and no veto.
            if band.flag_at_eff().is_some() {
                let ceil_out = evaluate_gate(Ok(range.ceil()), &band, Severity::Standard, None);
                let is_flag = matches!(
                    ceil_out,
                    UnitOutcome::Judged { judgment: Judgment::Flag, .. }
                );
                prop_assert!(is_flag);
            }

            // Monotonicity: rank(Pass) <= rank(Escalate) <= rank(Flag) as score increases.
            let (low_s, high_s) = if s1 <= s2 { (s1, s2) } else { (s2, s1) };
            let rank = |s: u32| -> u8 {
                match evaluate_gate(Ok(Score::try_from_ppm(s).unwrap()), &band, Severity::Standard, None) {
                    UnitOutcome::Judged { judgment: Judgment::Pass, .. } => 0,
                    UnitOutcome::Judged { judgment: Judgment::Escalate, .. } => 1,
                    UnitOutcome::Judged { judgment: Judgment::Flag, .. } => 2,
                    UnitOutcome::Resolved { .. } | UnitOutcome::Indeterminate { .. } => 99,
                }
            };
            prop_assert!(rank(low_s) <= rank(high_s));
        }

        #[test]
        fn failure_never_produces_pass(sev_idx in 0u8..3u8) {
            let sev = match sev_idx {
                0 => Severity::Advisory,
                1 => Severity::Standard,
                _ => Severity::High,
            };
            let band = GateBand::new(
                Some(Score::try_from_ppm(200_000).unwrap()),
                Some(Score::try_from_ppm(800_000).unwrap()),
                PpmDelta::ZERO,
                ScoreRange::SYSTEM_ONE,
            ).unwrap();
            let causes = [
                Cause::Transient(TransientCause::Offline),
                Cause::Unjudgeable(UnjudgeableReason::SecretSuspected),
                Cause::Defect(DefectCause::Panic),
            ];
            for cause in causes {
                let out = evaluate_gate(Err(cause), &band, sev, None);
                let is_pass = matches!(
                    out,
                    UnitOutcome::Judged { judgment: Judgment::Pass, .. }
                );
                prop_assert!(!is_pass);
            }
        }
    }
}

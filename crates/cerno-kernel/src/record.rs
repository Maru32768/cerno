use alloc::string::String;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::authority::ProviderKind;
use crate::gate::Cause;
use crate::primitives::{Digest256, ModelPin, RuleId, Score, ScoreError};

/// Independent evaluation record owned by `cerno-eval` (O4: decoupled from daily CLI runtime).
/// Preserves per-run raw observations, failure causes, and reserved System 2 selection fields
/// so threshold/policy Replay works offline with zero API calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalRecord {
    pub schema_version: u16,
    pub case_id: String,
    pub rule_id: RuleId,
    pub request_digest: Digest256,
    pub provider: ProviderKind,
    pub requested_model: ModelPin,
    pub reported_model: Option<String>,
    pub model_epoch: u32,
    pub run_index: u8,
    pub outcome: EvalObservation,
    pub input_tokens: u32,
    /// Reserved for Post-MVP System 2 selection-bias analysis (O4/R01 D27).
    pub s2_selection_reason: Option<String>,
    pub s2_propensity_ppm: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ObservationError {
    #[error("raw decimal probability failed to parse: {0}")]
    InvalidDecimal(#[from] ScoreError),
    #[error("raw_decimal parsed to {parsed_ppm} ppm but recorded score is {recorded_ppm} ppm")]
    DecimalScoreMismatch { parsed_ppm: u32, recorded_ppm: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    try_from = "RawEvalObservation",
    tag = "status",
    rename_all = "snake_case"
)]
pub enum EvalObservation {
    Score { raw_decimal: String, score: Score },
    Failed { cause: Cause },
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum RawEvalObservation {
    Score { raw_decimal: String, score: Score },
    Failed { cause: Cause },
}

impl TryFrom<RawEvalObservation> for EvalObservation {
    type Error = ObservationError;

    fn try_from(raw: RawEvalObservation) -> Result<Self, Self::Error> {
        match raw {
            RawEvalObservation::Score { raw_decimal, score } => {
                let parsed = Score::parse_decimal_text(&raw_decimal)?;
                if parsed != score {
                    return Err(ObservationError::DecimalScoreMismatch {
                        parsed_ppm: parsed.ppm(),
                        recorded_ppm: score.ppm(),
                    });
                }
                Ok(Self::Score { raw_decimal, score })
            }
            RawEvalObservation::Failed { cause } => Ok(Self::Failed { cause }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_record_json_roundtrip() {
        let rec = EvalRecord {
            schema_version: 1,
            case_id: "rust/sample#1".into(),
            rule_id: RuleId::try_new("comment/contradicts-code").unwrap(),
            request_digest: Digest256::from_parts("req", &[b"payload"]),
            provider: ProviderKind::Gemini,
            requested_model: ModelPin::try_new("gemini-decision-1").unwrap(),
            reported_model: None,
            model_epoch: 1,
            run_index: 0,
            outcome: EvalObservation::Score {
                raw_decimal: "0.91".into(),
                score: Score::try_from_ppm(910_000).unwrap(),
            },
            input_tokens: 420,
            s2_selection_reason: None,
            s2_propensity_ppm: None,
        };
        let json = serde_json::to_string(&rec).unwrap();
        let back: EvalRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(rec, back);
    }

    #[test]
    fn eval_observation_rejects_raw_decimal_and_ppm_mismatch() {
        let bad = r#"{"status":"score","raw_decimal":"0.01","score":990000}"#;
        let parsed: Result<EvalObservation, _> = serde_json::from_str(bad);
        assert!(parsed.is_err());
    }
}

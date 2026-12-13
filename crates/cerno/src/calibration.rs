use std::collections::BTreeSet;

use cerno_kernel::authority::ProviderKind;
use cerno_kernel::gate::{BandError, GateBand, Severity};
use cerno_kernel::primitives::{ModelPin, PpmDelta, RuleId, Score, ScoreRange};
use serde::Deserialize;
use thiserror::Error;

use crate::rules::RuleSpec;

const EMBEDDED_CALIBRATION_JSON: &str =
    include_str!("../../../eval/calibration/v1/calibration.json");

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CalibrationError {
    #[error("embedded or supplied calibration manifest failed to parse or has unknown schema")]
    InvalidManifest,
    #[error("calibration manifest contains duplicate (provider, model, rule_id) entry")]
    DuplicateEntry,
    #[error("invalid calibration threshold band: {0}")]
    InvalidBand(#[from] BandError),
}

#[derive(Clone, Debug, Deserialize)]
struct CalibratedBandEntry {
    provider: ProviderKind,
    model: ModelPin,
    rule_id: RuleId,
    rule_digest_hex: String,
    score_range: ScoreRange,
    wobble_ppm: u32,
    pass_below_ppm: Option<u32>,
    flag_at_ppm: Option<u32>,
    promoted_severity: Severity,
}

#[derive(Clone, Debug, Deserialize)]
struct CalibrationTable {
    schema: String,
    rules: Vec<CalibratedBandEntry>,
}

/// Resolved startup-validated `GateBand` for a `(provider, model, rule)` triple.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BoundRuleBand {
    pub band: GateBand,
    pub calibrated: bool,
    pub promoted_severity: Severity,
}

fn parse_and_validate_table(raw_json: &str) -> Result<CalibrationTable, CalibrationError> {
    let table: CalibrationTable =
        serde_json::from_str(raw_json).map_err(|_| CalibrationError::InvalidManifest)?;
    if table.schema != "cerno.calibration.v1" {
        return Err(CalibrationError::InvalidManifest);
    }
    let mut seen: BTreeSet<(ProviderKind, &str, &str)> = BTreeSet::new();
    for entry in &table.rules {
        if !seen.insert((entry.provider, entry.model.as_str(), entry.rule_id.as_str())) {
            return Err(CalibrationError::DuplicateEntry);
        }
    }
    Ok(table)
}

/// Constructs the startup-validated provisional fallback `GateBand` used for uncalibrated models
/// (e.g. local loopback models) or when a rule's `rule_digest` has changed since calibration (D-5).
pub fn provisional_band_for(provider: ProviderKind) -> Result<GateBand, BandError> {
    let lo = Score::try_from_ppm(200_000).map_err(|_| BandError::PassUnreachable {
        pass_below_eff: 200_000,
        floor: 0,
    })?;
    let hi = Score::try_from_ppm(850_000).map_err(|_| BandError::CrossedBand {
        pass_below_eff: 200_000,
        flag_at_eff: 850_000,
    })?;
    let (wobble_ppm, range) = match provider {
        // G0 empirical: Gemini 0 ppm jitter across 2,247 calls.
        ProviderKind::Gemini => (0, ScoreRange::GEMINI_DECISION_1),
        // G0 empirical: TypeSafe jev-1.14.0 p95 jitter = 70,000 ppm.
        ProviderKind::TypeSafe => (70_000, ScoreRange::SYSTEM_ONE),
        ProviderKind::OpenRouter | ProviderKind::LocalSystemOne => (50_000, ScoreRange::SYSTEM_ONE),
    };
    let wobble = PpmDelta::try_new(wobble_ppm).map_err(|_| BandError::CrossedBand {
        pass_below_eff: 200_000,
        flag_at_eff: 850_000,
    })?;
    GateBand::new(Some(lo), Some(hi), wobble, range)
}

fn resolve_rule_band_from_json(
    raw_json: &str,
    provider: ProviderKind,
    model: &ModelPin,
    rule: &RuleSpec,
) -> Result<BoundRuleBand, CalibrationError> {
    let table = parse_and_validate_table(raw_json)?;
    let rule_hex = rule.rule_digest.to_hex();
    if let Some(entry) = table.rules.iter().find(|e| {
        e.provider == provider
            && e.model == *model
            && e.rule_id == rule.id
            && e.rule_digest_hex == rule_hex
    }) {
        let lo = entry
            .pass_below_ppm
            .map(|p| {
                Score::try_from_ppm(p).map_err(|_| {
                    CalibrationError::InvalidBand(BandError::PassUnreachable {
                        pass_below_eff: p,
                        floor: entry.score_range.floor().ppm(),
                    })
                })
            })
            .transpose()?;
        let hi = entry
            .flag_at_ppm
            .map(|p| {
                Score::try_from_ppm(p).map_err(|_| {
                    CalibrationError::InvalidBand(BandError::CrossedBand {
                        pass_below_eff: entry.pass_below_ppm.unwrap_or(0),
                        flag_at_eff: p,
                    })
                })
            })
            .transpose()?;
        let wobble = PpmDelta::try_new(entry.wobble_ppm).map_err(|_| {
            CalibrationError::InvalidBand(BandError::CrossedBand {
                pass_below_eff: entry.pass_below_ppm.unwrap_or(0),
                flag_at_eff: entry.flag_at_ppm.unwrap_or(0),
            })
        })?;
        let band = GateBand::new(lo, hi, wobble, entry.score_range)?;
        return Ok(BoundRuleBand {
            band,
            calibrated: true,
            promoted_severity: entry.promoted_severity,
        });
    }

    Ok(BoundRuleBand {
        band: provisional_band_for(provider)?,
        calibrated: false,
        promoted_severity: Severity::Advisory,
    })
}

/// Binds a `RuleSpec` to its Mondrian-calibrated `GateBand` when an exact
/// `(provider, model, rule_id, rule_digest)` entry exists in the embedded calibration manifest.
/// Rejects corrupt or duplicate manifests loudly; falls back to `provisional_band_for` (Advisory)
/// only when a valid manifest has no matching calibrated entry for `(provider, model, rule_digest)`.
pub fn resolve_rule_band(
    provider: ProviderKind,
    model: &ModelPin,
    rule: &RuleSpec,
) -> Result<BoundRuleBand, CalibrationError> {
    resolve_rule_band_from_json(EMBEDDED_CALIBRATION_JSON, provider, model, rule)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::builtin_comment_rules;

    #[test]
    fn embedded_calibration_binds_all_builtin_rules_for_gemini_and_typesafe() {
        let rules = builtin_comment_rules().unwrap();
        let gemini = ModelPin::try_new("gemini-decision-1").unwrap();
        let jev = ModelPin::try_new("jev-1.14.0").unwrap();
        let local = ModelPin::try_new("clef-flash-q4").unwrap();

        for rule in &rules {
            let g_bound = resolve_rule_band(ProviderKind::Gemini, &gemini, rule).unwrap();
            assert!(
                g_bound.calibrated,
                "expected calibrated Gemini band for {}",
                rule.id
            );
            assert!(!g_bound.band.is_automation_capped());

            let j_bound = resolve_rule_band(ProviderKind::TypeSafe, &jev, rule).unwrap();
            assert!(
                j_bound.calibrated,
                "expected calibrated Jev band for {}",
                rule.id
            );
            assert!(!j_bound.band.is_automation_capped());

            // Uncalibrated local model safely falls back to provisional Advisory band.
            let l_bound = resolve_rule_band(ProviderKind::LocalSystemOne, &local, rule).unwrap();
            assert!(!l_bound.calibrated);
            assert_eq!(l_bound.promoted_severity, Severity::Advisory);
        }
    }

    #[test]
    fn rejects_corrupt_unknown_schema_and_duplicate_manifest_entries() {
        let rules = builtin_comment_rules().unwrap();
        let gemini = ModelPin::try_new("gemini-decision-1").unwrap();

        assert!(matches!(
            resolve_rule_band_from_json("{corrupt", ProviderKind::Gemini, &gemini, &rules[0]),
            Err(CalibrationError::InvalidManifest)
        ));
        assert!(matches!(
            resolve_rule_band_from_json(
                r#"{"schema":"cerno.calibration.v999","rules":[]}"#,
                ProviderKind::Gemini,
                &gemini,
                &rules[0]
            ),
            Err(CalibrationError::InvalidManifest)
        ));

        let dup = format!(
            r#"{{"schema":"cerno.calibration.v1","rules":[
                {{"provider":"Gemini","model":"gemini-decision-1","rule_id":"comment/contradicts-code","rule_digest_hex":"{}","score_range":{{"floor":10000,"ceil":990000}},"wobble_ppm":0,"pass_below_ppm":200000,"flag_at_ppm":850000,"promoted_severity":"Advisory"}},
                {{"provider":"Gemini","model":"gemini-decision-1","rule_id":"comment/contradicts-code","rule_digest_hex":"{}","score_range":{{"floor":10000,"ceil":990000}},"wobble_ppm":0,"pass_below_ppm":300000,"flag_at_ppm":900000,"promoted_severity":"Advisory"}}
            ]}}"#,
            rules[0].rule_digest.to_hex(),
            rules[0].rule_digest.to_hex()
        );
        assert!(matches!(
            resolve_rule_band_from_json(&dup, ProviderKind::Gemini, &gemini, &rules[0]),
            Err(CalibrationError::DuplicateEntry)
        ));
    }
}

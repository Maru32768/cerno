pub mod spike;
pub mod v3;
pub mod v4;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use cerno_kernel::gate::{GateBand, Judgment, Severity, UnitOutcome, evaluate_gate};
use cerno_kernel::record::{EvalObservation, EvalRecord};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroundTruth {
    Defect,
    Clean,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalLabel {
    pub case_id: String,
    pub label: GroundTruth,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Interval95 {
    pub lower: f64,
    pub upper: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfusionMetrics {
    pub total_labeled: u64,
    pub tp: u64,
    pub fp: u64,
    pub fn_count: u64,
    pub tn: u64,
    pub escalated_defect: u64,
    pub escalated_clean: u64,
    pub indeterminate: u64,
    pub automation_capped: bool,
    pub recall: Option<f64>,
    pub recall_wilson_95: Option<Interval95>,
    pub fpr: Option<f64>,
    pub fpr_wilson_95: Option<Interval95>,
    pub fpr_one_sided_95_upper: Option<f64>,
    pub precision: Option<f64>,
    pub precision_wilson_95: Option<Interval95>,
}

#[derive(Debug, Error)]
pub enum EvalError {
    #[error("failed to read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid JSONL at {path}:{line}: {source}")]
    Json {
        path: String,
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error("missing observation record for labeled case_id '{0}'")]
    MissingRecord(String),
    #[error("duplicate run_index=0 observation record for case_id '{0}'")]
    DuplicateRecord(String),
    #[error("duplicate label for case_id '{0}'")]
    DuplicateLabel(String),
    #[error("evaluation dataset or baseline records must not be empty")]
    EmptyDataset,
}

pub fn load_jsonl<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Vec<T>, EvalError> {
    let file = File::open(path).map_err(|source| EvalError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let reader = BufReader::new(file);
    let mut items = Vec::new();
    for (idx, line_res) in reader.lines().enumerate() {
        let line = line_res.map_err(|source| EvalError::Io {
            path: path.display().to_string(),
            source,
        })?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let item: T = serde_json::from_str(trimmed).map_err(|source| EvalError::Json {
            path: path.display().to_string(),
            line: idx + 1,
            source,
        })?;
        items.push(item);
    }
    Ok(items)
}

/// Wilson score 95% confidence interval (`z = 1.959963984540054`).
/// Returns `None` when `total == 0` or `successes > total`.
pub fn wilson_95(successes: u64, total: u64) -> Option<Interval95> {
    if total == 0 || successes > total {
        return None;
    }
    let n = total as f64;
    let p = (successes as f64) / n;
    let z = 1.959_963_984_540_054_f64;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let center = (p + z2 / (2.0 * n)) / denom;
    let half = (z * ((p * (1.0 - p) + z2 / (4.0 * n)) / n).sqrt()) / denom;
    let lower = if successes == 0 {
        0.0
    } else {
        (center - half).max(0.0)
    };
    let upper = if successes == total {
        1.0
    } else {
        (center + half).min(1.0)
    };
    Some(Interval95 { lower, upper })
}

/// Exact Clopper-Pearson one-sided 95% upper bound for zero false positives: `1 - 0.05^(1/n)`.
pub fn exact_zero_upper_95(total: u64) -> Option<f64> {
    if total == 0 {
        return None;
    }
    Some(1.0 - 0.05_f64.powf(1.0 / (total as f64)))
}

/// Pure offline replay evaluation: scores recorded observations against `band` and `labels`.
pub fn evaluate_replay(
    records: &[EvalRecord],
    labels: &[EvalLabel],
    band: &GateBand,
) -> Result<ConfusionMetrics, EvalError> {
    let mut by_case: BTreeMap<&str, &EvalRecord> = BTreeMap::new();
    for rec in records {
        if rec.run_index == 0 && by_case.insert(rec.case_id.as_str(), rec).is_some() {
            return Err(EvalError::DuplicateRecord(rec.case_id.clone()));
        }
    }

    let mut seen_labels: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for lbl in labels {
        if !seen_labels.insert(lbl.case_id.as_str()) {
            return Err(EvalError::DuplicateLabel(lbl.case_id.clone()));
        }
    }

    let mut tp = 0u64;
    let mut fp = 0u64;
    let mut fn_count = 0u64;
    let mut tn = 0u64;
    let mut escalated_defect = 0u64;
    let mut escalated_clean = 0u64;
    let mut indeterminate = 0u64;

    for lbl in labels {
        let rec = by_case
            .get(lbl.case_id.as_str())
            .ok_or_else(|| EvalError::MissingRecord(lbl.case_id.clone()))?;

        let obs = match &rec.outcome {
            EvalObservation::Score { score, .. } => Ok(*score),
            EvalObservation::Failed { cause } => Err(*cause),
        };
        let outcome = evaluate_gate(obs, band, Severity::Standard, None);

        match (outcome, lbl.label) {
            (
                UnitOutcome::Judged {
                    judgment: Judgment::Flag,
                    ..
                },
                GroundTruth::Defect,
            ) => tp += 1,
            (
                UnitOutcome::Judged {
                    judgment: Judgment::Flag,
                    ..
                },
                GroundTruth::Clean,
            ) => fp += 1,
            (
                UnitOutcome::Judged {
                    judgment: Judgment::Pass,
                    ..
                },
                GroundTruth::Defect,
            ) => fn_count += 1,
            (
                UnitOutcome::Judged {
                    judgment: Judgment::Pass,
                    ..
                },
                GroundTruth::Clean,
            ) => tn += 1,
            (
                UnitOutcome::Judged {
                    judgment: Judgment::Escalate,
                    ..
                },
                GroundTruth::Defect,
            ) => {
                // In end-to-end automated recall, unflagged defects (Escalate) count as FN.
                escalated_defect += 1;
                fn_count += 1;
            }
            (
                UnitOutcome::Judged {
                    judgment: Judgment::Escalate,
                    ..
                },
                GroundTruth::Clean,
            ) => {
                escalated_clean += 1;
                tn += 1;
            }
            (UnitOutcome::Indeterminate { .. }, GroundTruth::Defect) => {
                indeterminate += 1;
                fn_count += 1;
            }
            (UnitOutcome::Indeterminate { .. }, GroundTruth::Clean) => {
                indeterminate += 1;
                tn += 1;
            }
            (UnitOutcome::Resolved { .. }, _) => {}
        }
    }

    let defects = tp + fn_count;
    let cleans = fp + tn;
    let flagged = tp + fp;

    let fpr_one_sided = if fp == 0 {
        exact_zero_upper_95(cleans)
    } else {
        None
    };

    Ok(ConfusionMetrics {
        total_labeled: labels.len() as u64,
        tp,
        fp,
        fn_count,
        tn,
        escalated_defect,
        escalated_clean,
        indeterminate,
        automation_capped: band.is_automation_capped(),
        recall: (defects > 0).then(|| tp as f64 / defects as f64),
        recall_wilson_95: wilson_95(tp, defects),
        fpr: (cleans > 0).then(|| fp as f64 / cleans as f64),
        fpr_wilson_95: wilson_95(fp, cleans),
        fpr_one_sided_95_upper: fpr_one_sided,
        precision: (flagged > 0).then(|| tp as f64 / flagged as f64),
        precision_wilson_95: wilson_95(tp, flagged),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerno_kernel::primitives::{PpmDelta, Score, ScoreRange};
    use std::path::PathBuf;

    #[test]
    fn wilson_and_exact_zero_upper_match_reference_values() {
        let upper_1000 = exact_zero_upper_95(1_000).unwrap();
        assert!((upper_1000 - 0.002_991_2).abs() < 1e-4);
        let w = wilson_95(5, 5).unwrap();
        assert!((w.lower - 0.5655).abs() < 1e-2);
        assert_eq!(w.upper, 1.0);
        let w0 = wilson_95(0, 10).unwrap();
        assert_eq!(w0.lower, 0.0);
        assert_eq!(wilson_95(2, 1), None);
    }

    #[test]
    fn evaluate_replay_rejects_duplicate_records_and_labels() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("eval")
            .join("fixtures")
            .join("smoke");
        let records: Vec<EvalRecord> = load_jsonl(&root.join("records.jsonl")).unwrap();
        let labels: Vec<EvalLabel> = load_jsonl(&root.join("labels.jsonl")).unwrap();
        let band = GateBand::new(
            Some(Score::try_from_ppm(200_000).unwrap()),
            Some(Score::try_from_ppm(850_000).unwrap()),
            PpmDelta::ZERO,
            ScoreRange::GEMINI_DECISION_1,
        )
        .unwrap();

        let mut dup_recs = records.clone();
        dup_recs.push(records[0].clone());
        assert!(matches!(
            evaluate_replay(&dup_recs, &labels, &band),
            Err(EvalError::DuplicateRecord(_))
        ));

        let mut dup_lbls = labels.clone();
        dup_lbls.push(labels[0].clone());
        assert!(matches!(
            evaluate_replay(&records, &dup_lbls, &band),
            Err(EvalError::DuplicateLabel(_))
        ));
    }

    #[test]
    fn smoke_fixture_replays_offline_and_changes_under_new_thresholds() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("eval")
            .join("fixtures")
            .join("smoke");
        let records: Vec<EvalRecord> = load_jsonl(&root.join("records.jsonl")).unwrap();
        let labels: Vec<EvalLabel> = load_jsonl(&root.join("labels.jsonl")).unwrap();

        let band_strict = GateBand::new(
            Some(Score::try_from_ppm(200_000).unwrap()),
            Some(Score::try_from_ppm(850_000).unwrap()),
            PpmDelta::try_new(25_000).unwrap(),
            ScoreRange::GEMINI_DECISION_1,
        )
        .unwrap();
        let m1 = evaluate_replay(&records, &labels, &band_strict).unwrap();
        assert_eq!(m1.total_labeled, 6);
        assert_eq!(m1.tp, 2);
        assert_eq!(m1.fp, 0);
        assert_eq!(m1.escalated_defect, 1);
        assert_eq!(m1.indeterminate, 1);

        // Moving threshold lower without any API call flips the borderline defect to TP.
        let band_loose = GateBand::new(
            Some(Score::try_from_ppm(200_000).unwrap()),
            Some(Score::try_from_ppm(600_000).unwrap()),
            PpmDelta::ZERO,
            ScoreRange::GEMINI_DECISION_1,
        )
        .unwrap();
        let m2 = evaluate_replay(&records, &labels, &band_loose).unwrap();
        assert_eq!(m2.tp, 3);
        assert_eq!(m2.escalated_defect, 0);
    }
}

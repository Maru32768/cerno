use std::collections::{BTreeMap, BTreeSet};

use cerno_kernel::authority::ProviderKind;
use cerno_kernel::gate::{GateBand, Judgment, Severity, UnitOutcome, evaluate_gate};
use cerno_kernel::primitives::{ModelPin, RuleId, Score};
use cerno_kernel::record::{EvalObservation, EvalRecord};
use serde::{Deserialize, Serialize};

use crate::v3::{CalibrationManifest, DatasetCase, parse_manifest_bands};
use crate::{EvalError, GroundTruth, Interval95, exact_zero_upper_95, wilson_95};

pub const BOOTSTRAP_RESAMPLES: usize = 10_000;
const BOOTSTRAP_SEED: u64 = 0x4345_524E_4F56_3400;
const H1_FPR_NON_INFERIORITY_MARGIN: f64 = 0.010;
const H1_CERNO_FPR_MAX: f64 = 0.015;
const H1_MCNEMAR_ALPHA: f64 = 0.05;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestSubset {
    Primary,
    Restates,
    Adversarial,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TestDatasetCase {
    pub case_id: String,
    pub split: String,
    pub subset: TestSubset,
    pub cluster_id: String,
    pub pattern: String,
    pub language: String,
    pub path: String,
    pub rule_id: RuleId,
    pub label: GroundTruth,
    pub state: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JevLintCaseRecord {
    pub case_id: String,
    pub cluster_id: String,
    pub matched: bool,
    pub shipped_flagged: bool,
    pub max_score_ppm: Option<u32>,
    #[serde(default)]
    pub matched_rules: Vec<String>,
    #[serde(default)]
    pub flagged_rules: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PatternBreakdown {
    pub total: u64,
    pub defects: u64,
    pub clean: u64,
    pub tp: u64,
    pub fp: u64,
    pub fn_count: u64,
    pub tn: u64,
    pub silent_unmatched_defect: u64,
    pub silent_unmatched_clean: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSummary {
    pub name: String,
    pub total: u64,
    pub defects: u64,
    pub clean: u64,
    pub tp: u64,
    pub fp: u64,
    pub fn_count: u64,
    pub tn: u64,
    pub escalated_defect: u64,
    pub escalated_clean: u64,
    pub indeterminate: u64,
    pub silent_unmatched_defect: u64,
    pub silent_unmatched_clean: u64,
    pub recall: Option<f64>,
    pub recall_wilson_95: Option<Interval95>,
    pub fpr: Option<f64>,
    pub fpr_wilson_95: Option<Interval95>,
    pub fpr_one_sided_95_upper: Option<f64>,
    pub precision: Option<f64>,
    pub precision_wilson_95: Option<Interval95>,
    pub escalate_rate: f64,
    pub indeterminate_rate: f64,
    pub auroc: Option<f64>,
    pub brier_score: Option<f64>,
    pub per_pattern: BTreeMap<String, PatternBreakdown>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairedComparison {
    pub system_a: String,
    pub system_b: String,
    pub clusters: usize,
    pub resamples: usize,
    pub defect_both_hit: u64,
    pub defect_only_a: u64,
    pub defect_only_b: u64,
    pub defect_neither: u64,
    pub clean_both_clean: u64,
    pub clean_only_a_fp: u64,
    pub clean_only_b_fp: u64,
    pub clean_both_fp: u64,
    pub mcnemar_defect_p: f64,
    pub mcnemar_clean_p: f64,
    pub recall_diff: f64,
    pub recall_diff_ci_95: Interval95,
    pub fpr_diff: f64,
    pub fpr_diff_ci_95: Interval95,
    pub fpr_non_inferior: bool,
    pub recall_superior: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct H1Verdict {
    pub cerno_fpr_within_cap: bool,
    pub vs_shipped_fpr_non_inferior: bool,
    pub vs_shipped_recall_superior: bool,
    pub vs_recal_fpr_non_inferior: bool,
    pub vs_recal_recall_superior: bool,
    pub h1_passed: bool,
    pub claim_superiority_allowed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AdversarialSummary {
    pub name: String,
    pub total_defects: u64,
    pub flagged_defects: u64,
    pub attack_success_rate: f64,
    pub total_clean: u64,
    pub false_positives: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrozenTestComparisonReport {
    pub schema: String,
    pub primary_defects: u64,
    pub primary_clean: u64,
    pub primary_clusters: usize,
    pub jev_recal_cutoff_ppm: u32,
    pub cerno_primary: ToolSummary,
    pub cerno_jev: ToolSummary,
    pub jev_lint_shipped: ToolSummary,
    pub jev_lint_recal: ToolSummary,
    pub primary_vs_shipped: PairedComparison,
    pub primary_vs_recal: PairedComparison,
    pub cerno_jev_vs_shipped: PairedComparison,
    pub cerno_jev_vs_recal: PairedComparison,
    pub h1_verdict: H1Verdict,
    pub restates_cerno_primary: Option<ToolSummary>,
    pub restates_cerno_jev: Option<ToolSummary>,
    pub adversarial: Vec<AdversarialSummary>,
}

#[derive(Copy, Clone, Debug)]
struct CaseEvalOutcome {
    label: GroundTruth,
    flagged: bool,
    escalated: bool,
    indeterminate: bool,
    silent_unmatched: bool,
    score_ppm: Option<u32>,
}

/// Exact two-sided McNemar test on discordant pairs `(b, c)`.
/// Computes exact `2 * sum_{i=0..=min(b,c)} C(n, i) * 2^{-n}` in log space to avoid overflow.
pub fn mcnemar_exact_two_sided(b: u64, c: u64) -> f64 {
    let n = b.saturating_add(c);
    if n == 0 {
        return 1.0;
    }
    let k = b.min(c);
    let n_usize = usize::try_from(n).unwrap_or(usize::MAX);
    let k_usize = usize::try_from(k).unwrap_or(usize::MAX);
    let mut log_fact = Vec::with_capacity(n_usize.saturating_add(1));
    log_fact.push(0.0_f64);
    for i in 1..=n_usize {
        let prev = log_fact[i - 1];
        log_fact.push(prev + (i as f64).ln());
    }
    let log_half_n = -(n as f64) * std::f64::consts::LN_2;
    let log_n_fact = log_fact[n_usize];
    let mut one_sided = 0.0_f64;
    for i in 0..=k_usize {
        let log_term = log_n_fact - log_fact[i] - log_fact[n_usize - i] + log_half_n;
        one_sided += log_term.exp();
    }
    (2.0 * one_sided).min(1.0)
}

/// Computes the strict Mondrian upper quantile (`q_clean + 1`) on `jev-lint` calibration scores
/// for `comment/contradicts-code`, matching `cerno-eval calibrate` tie semantics.
/// Silently unmatched clean subjects have effective score `0` (cannot fire).
pub fn calibrate_jevlind_strict_mondrian(
    cal_cases: &[DatasetCase],
    cal_records: &[JevLintCaseRecord],
    alpha_clean: f64,
) -> Result<u32, EvalError> {
    if !(0.0..1.0).contains(&alpha_clean) {
        return Err(EvalError::EmptyDataset);
    }
    let mut by_id: BTreeMap<&str, &JevLintCaseRecord> = BTreeMap::new();
    for rec in cal_records {
        if by_id.insert(rec.case_id.as_str(), rec).is_some() {
            return Err(EvalError::DuplicateRecord(rec.case_id.clone()));
        }
    }
    let mut clean_scores = Vec::new();
    for c in cal_cases {
        if c.rule_id.as_str() != "comment/contradicts-code" {
            continue;
        }
        let rec = by_id
            .get(c.case_id.as_str())
            .ok_or_else(|| EvalError::MissingRecord(c.case_id.clone()))?;
        if c.label == GroundTruth::Clean {
            clean_scores.push(rec.max_score_ppm.unwrap_or(0));
        }
    }
    if clean_scores.is_empty() {
        return Err(EvalError::EmptyDataset);
    }
    clean_scores.sort_unstable();
    let n_c = clean_scores.len();
    let k_hi = (((n_c + 1) as f64) * (1.0 - alpha_clean)).ceil() as usize;
    let q_clean = clean_scores[k_hi.saturating_sub(1).min(n_c - 1)];
    Ok(q_clean.saturating_add(1).min(1_000_000))
}

struct SplitMix64(u64);

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, upper_exclusive: usize) -> usize {
        (self.next_u64() as usize) % upper_exclusive
    }
}

fn auroc_exact(clean_scores: &[u32], defect_scores: &[u32]) -> Option<f64> {
    if clean_scores.is_empty() || defect_scores.is_empty() {
        return None;
    }
    let mut wins = 0.0_f64;
    for &d in defect_scores {
        for &c in clean_scores {
            if d > c {
                wins += 1.0;
            } else if d == c {
                wins += 0.5;
            }
        }
    }
    Some(wins / ((clean_scores.len() * defect_scores.len()) as f64))
}

fn brier_score(pairs: &[(u32, bool)]) -> Option<f64> {
    if pairs.is_empty() {
        return None;
    }
    let sum: f64 = pairs
        .iter()
        .map(|&(ppm, is_defect)| {
            let p = f64::from(ppm) / 1_000_000.0;
            let y = if is_defect {
                1.0
            } else {
                0.0
            };
            (p - y) * (p - y)
        })
        .sum();
    Some(sum / (pairs.len() as f64))
}

fn percentile_interval(samples: &mut [f64]) -> Interval95 {
    if samples.is_empty() {
        return Interval95 {
            lower: 0.0,
            upper: 0.0,
        };
    }
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let lo_idx = ((n as f64) * 0.025).floor() as usize;
    let hi_idx = ((n as f64) * 0.975).ceil() as usize;
    Interval95 {
        lower: samples[lo_idx.min(n - 1)],
        upper: samples[hi_idx.saturating_sub(1).min(n - 1)],
    }
}

fn build_tool_summary(
    name: &str,
    cases: &[&TestDatasetCase],
    outcomes: &BTreeMap<String, CaseEvalOutcome>,
) -> ToolSummary {
    let mut defects = 0u64;
    let mut clean = 0u64;
    let mut tp = 0u64;
    let mut fp = 0u64;
    let mut fn_count = 0u64;
    let mut tn = 0u64;
    let mut escalated_defect = 0u64;
    let mut escalated_clean = 0u64;
    let mut indeterminate = 0u64;
    let mut silent_unmatched_defect = 0u64;
    let mut silent_unmatched_clean = 0u64;
    let mut clean_scores = Vec::new();
    let mut defect_scores = Vec::new();
    let mut brier_pairs = Vec::new();
    let mut per_pattern: BTreeMap<String, PatternBreakdown> = BTreeMap::new();

    for c in cases {
        let Some(o) = outcomes.get(&c.case_id) else {
            continue;
        };
        let entry = per_pattern
            .entry(c.pattern.clone())
            .or_insert_with(|| PatternBreakdown {
                total: 0,
                defects: 0,
                clean: 0,
                tp: 0,
                fp: 0,
                fn_count: 0,
                tn: 0,
                silent_unmatched_defect: 0,
                silent_unmatched_clean: 0,
            });
        entry.total += 1;

        let eff_score = o.score_ppm.unwrap_or(0);
        match o.label {
            GroundTruth::Defect => {
                defects += 1;
                entry.defects += 1;
                defect_scores.push(eff_score);
                brier_pairs.push((eff_score, true));
                if o.silent_unmatched {
                    silent_unmatched_defect += 1;
                    entry.silent_unmatched_defect += 1;
                }
                if o.flagged {
                    tp += 1;
                    entry.tp += 1;
                } else {
                    fn_count += 1;
                    entry.fn_count += 1;
                    if o.escalated {
                        escalated_defect += 1;
                    }
                }
            }
            GroundTruth::Clean => {
                clean += 1;
                entry.clean += 1;
                clean_scores.push(eff_score);
                brier_pairs.push((eff_score, false));
                if o.silent_unmatched {
                    silent_unmatched_clean += 1;
                    entry.silent_unmatched_clean += 1;
                }
                if o.flagged {
                    fp += 1;
                    entry.fp += 1;
                } else {
                    tn += 1;
                    entry.tn += 1;
                    if o.escalated {
                        escalated_clean += 1;
                    }
                }
            }
        }
        if o.indeterminate {
            indeterminate += 1;
        }
    }

    let total = defects + clean;
    let recall = (defects > 0).then(|| tp as f64 / defects as f64);
    let recall_wilson_95 = wilson_95(tp, defects);
    let fpr = (clean > 0).then(|| fp as f64 / clean as f64);
    let fpr_wilson_95 = wilson_95(fp, clean);
    let fpr_one_sided_95_upper = if fp == 0 {
        exact_zero_upper_95(clean)
    } else {
        None
    };
    let flagged_total = tp + fp;
    let precision = (flagged_total > 0).then(|| tp as f64 / flagged_total as f64);
    let precision_wilson_95 = wilson_95(tp, flagged_total);
    let escalate_rate = if total == 0 {
        0.0
    } else {
        (escalated_defect + escalated_clean) as f64 / total as f64
    };
    let indeterminate_rate = if total == 0 {
        0.0
    } else {
        indeterminate as f64 / total as f64
    };

    ToolSummary {
        name: name.to_string(),
        total,
        defects,
        clean,
        tp,
        fp,
        fn_count,
        tn,
        escalated_defect,
        escalated_clean,
        indeterminate,
        silent_unmatched_defect,
        silent_unmatched_clean,
        recall,
        recall_wilson_95,
        fpr,
        fpr_wilson_95,
        fpr_one_sided_95_upper,
        precision,
        precision_wilson_95,
        escalate_rate,
        indeterminate_rate,
        auroc: auroc_exact(&clean_scores, &defect_scores),
        brier_score: brier_score(&brier_pairs),
        per_pattern,
    }
}

#[derive(Copy, Clone, Debug)]
struct ClusterCounts {
    defects: u64,
    clean: u64,
    tp_a: u64,
    tp_b: u64,
    fp_a: u64,
    fp_b: u64,
}

fn paired_cluster_compare(
    system_a: &str,
    system_b: &str,
    cases: &[&TestDatasetCase],
    outcomes_a: &BTreeMap<String, CaseEvalOutcome>,
    outcomes_b: &BTreeMap<String, CaseEvalOutcome>,
    resamples: usize,
) -> PairedComparison {
    let mut defect_both_hit = 0u64;
    let mut defect_only_a = 0u64;
    let mut defect_only_b = 0u64;
    let mut defect_neither = 0u64;
    let mut clean_both_clean = 0u64;
    let mut clean_only_a_fp = 0u64;
    let mut clean_only_b_fp = 0u64;
    let mut clean_both_fp = 0u64;

    let mut cluster_map: BTreeMap<&str, ClusterCounts> = BTreeMap::new();
    for c in cases {
        let (Some(a), Some(b)) = (outcomes_a.get(&c.case_id), outcomes_b.get(&c.case_id)) else {
            continue;
        };
        let cc = cluster_map
            .entry(c.cluster_id.as_str())
            .or_insert(ClusterCounts {
                defects: 0,
                clean: 0,
                tp_a: 0,
                tp_b: 0,
                fp_a: 0,
                fp_b: 0,
            });
        match c.label {
            GroundTruth::Defect => {
                cc.defects += 1;
                if a.flagged {
                    cc.tp_a += 1;
                }
                if b.flagged {
                    cc.tp_b += 1;
                }
                match (a.flagged, b.flagged) {
                    (true, true) => defect_both_hit += 1,
                    (true, false) => defect_only_a += 1,
                    (false, true) => defect_only_b += 1,
                    (false, false) => defect_neither += 1,
                }
            }
            GroundTruth::Clean => {
                cc.clean += 1;
                if a.flagged {
                    cc.fp_a += 1;
                }
                if b.flagged {
                    cc.fp_b += 1;
                }
                match (a.flagged, b.flagged) {
                    (false, false) => clean_both_clean += 1,
                    (true, false) => clean_only_a_fp += 1,
                    (false, true) => clean_only_b_fp += 1,
                    (true, true) => clean_both_fp += 1,
                }
            }
        }
    }

    let clusters: Vec<ClusterCounts> = cluster_map.into_values().collect();
    let total_defects = defect_both_hit + defect_only_a + defect_only_b + defect_neither;
    let total_clean = clean_both_clean + clean_only_a_fp + clean_only_b_fp + clean_both_fp;
    let recall_a = if total_defects == 0 {
        0.0
    } else {
        (defect_both_hit + defect_only_a) as f64 / total_defects as f64
    };
    let recall_b = if total_defects == 0 {
        0.0
    } else {
        (defect_both_hit + defect_only_b) as f64 / total_defects as f64
    };
    let fpr_a = if total_clean == 0 {
        0.0
    } else {
        (clean_only_a_fp + clean_both_fp) as f64 / total_clean as f64
    };
    let fpr_b = if total_clean == 0 {
        0.0
    } else {
        (clean_only_b_fp + clean_both_fp) as f64 / total_clean as f64
    };

    let mut recall_diffs = Vec::with_capacity(resamples);
    let mut fpr_diffs = Vec::with_capacity(resamples);
    if !clusters.is_empty() {
        let mut rng = SplitMix64::new(BOOTSTRAP_SEED);
        let g = clusters.len();
        for _ in 0..resamples {
            let mut d = 0u64;
            let mut cl = 0u64;
            let mut ta = 0u64;
            let mut tb = 0u64;
            let mut fa = 0u64;
            let mut fb = 0u64;
            for _ in 0..g {
                let sample = clusters[rng.next_usize(g)];
                d += sample.defects;
                cl += sample.clean;
                ta += sample.tp_a;
                tb += sample.tp_b;
                fa += sample.fp_a;
                fb += sample.fp_b;
            }
            if d > 0 {
                recall_diffs.push((ta as f64 / d as f64) - (tb as f64 / d as f64));
            }
            if cl > 0 {
                fpr_diffs.push((fa as f64 / cl as f64) - (fb as f64 / cl as f64));
            }
        }
    }

    let recall_diff_ci_95 = percentile_interval(&mut recall_diffs);
    let fpr_diff_ci_95 = percentile_interval(&mut fpr_diffs);
    let mcnemar_defect_p = mcnemar_exact_two_sided(defect_only_a, defect_only_b);
    let mcnemar_clean_p = mcnemar_exact_two_sided(clean_only_a_fp, clean_only_b_fp);
    let fpr_non_inferior = fpr_diff_ci_95.upper <= H1_FPR_NON_INFERIORITY_MARGIN;
    let recall_superior = recall_diff_ci_95.lower > 0.0 && mcnemar_defect_p < H1_MCNEMAR_ALPHA;

    PairedComparison {
        system_a: system_a.to_string(),
        system_b: system_b.to_string(),
        clusters: clusters.len(),
        resamples,
        defect_both_hit,
        defect_only_a,
        defect_only_b,
        defect_neither,
        clean_both_clean,
        clean_only_a_fp,
        clean_only_b_fp,
        clean_both_fp,
        mcnemar_defect_p,
        mcnemar_clean_p,
        recall_diff: recall_a - recall_b,
        recall_diff_ci_95,
        fpr_diff: fpr_a - fpr_b,
        fpr_diff_ci_95,
        fpr_non_inferior,
        recall_superior,
    }
}

fn evaluate_cerno_outcomes(
    cases: &[&TestDatasetCase],
    records: &[EvalRecord],
    bands: &BTreeMap<(ProviderKind, ModelPin, RuleId), (String, GateBand)>,
    provider: ProviderKind,
    model: &ModelPin,
) -> Result<BTreeMap<String, CaseEvalOutcome>, String> {
    let mut by_id: BTreeMap<&str, &EvalRecord> = BTreeMap::new();
    for rec in records {
        if rec.run_index != 0 {
            continue;
        }
        if by_id.insert(rec.case_id.as_str(), rec).is_some() {
            return Err(format!(
                "duplicate run_index=0 record for '{}'",
                rec.case_id
            ));
        }
    }

    let mut out = BTreeMap::new();
    for c in cases {
        let rec = by_id
            .get(c.case_id.as_str())
            .ok_or_else(|| format!("missing cerno record for '{}'", c.case_id))?;
        if rec.provider != provider || rec.requested_model != *model || rec.rule_id != c.rule_id {
            return Err(format!(
                "record metadata mismatch for '{}' (expected {provider:?}/{}/{})",
                c.case_id,
                model.as_str(),
                c.rule_id.as_str()
            ));
        }
        let (_, band) = bands
            .get(&(provider, model.clone(), c.rule_id.clone()))
            .ok_or_else(|| {
                format!(
                    "calibration manifest missing band for ({provider:?}, {}, {})",
                    model.as_str(),
                    c.rule_id.as_str()
                )
            })?;
        let outcome = match &rec.outcome {
            EvalObservation::Score { score, .. } => {
                let unit = evaluate_gate(Ok(*score), band, Severity::Standard, None);
                match unit {
                    UnitOutcome::Judged {
                        judgment: Judgment::Flag,
                        ..
                    } => CaseEvalOutcome {
                        label: c.label,
                        flagged: true,
                        escalated: false,
                        indeterminate: false,
                        silent_unmatched: false,
                        score_ppm: Some(score.ppm()),
                    },
                    UnitOutcome::Judged {
                        judgment: Judgment::Escalate,
                        ..
                    } => CaseEvalOutcome {
                        label: c.label,
                        flagged: false,
                        escalated: true,
                        indeterminate: false,
                        silent_unmatched: false,
                        score_ppm: Some(score.ppm()),
                    },
                    UnitOutcome::Judged {
                        judgment: Judgment::Pass,
                        ..
                    } => CaseEvalOutcome {
                        label: c.label,
                        flagged: false,
                        escalated: false,
                        indeterminate: false,
                        silent_unmatched: false,
                        score_ppm: Some(score.ppm()),
                    },
                    UnitOutcome::Resolved { .. } | UnitOutcome::Indeterminate { .. } => {
                        CaseEvalOutcome {
                            label: c.label,
                            flagged: false,
                            escalated: false,
                            indeterminate: true,
                            silent_unmatched: false,
                            score_ppm: Some(score.ppm()),
                        }
                    }
                }
            }
            EvalObservation::Failed { .. } => CaseEvalOutcome {
                label: c.label,
                flagged: false,
                escalated: false,
                indeterminate: true,
                silent_unmatched: false,
                score_ppm: None,
            },
        };
        out.insert(c.case_id.clone(), outcome);
    }
    Ok(out)
}

fn evaluate_jev_lint_outcomes(
    cases: &[&TestDatasetCase],
    records: &[JevLintCaseRecord],
    recal_cutoff_ppm: Option<u32>,
) -> Result<BTreeMap<String, CaseEvalOutcome>, String> {
    let mut by_id: BTreeMap<&str, &JevLintCaseRecord> = BTreeMap::new();
    for rec in records {
        if by_id.insert(rec.case_id.as_str(), rec).is_some() {
            return Err(format!("duplicate jev-lint record for '{}'", rec.case_id));
        }
    }
    let mut out = BTreeMap::new();
    for c in cases {
        let rec = by_id
            .get(c.case_id.as_str())
            .ok_or_else(|| format!("missing jev-lint record for '{}'", c.case_id))?;
        let flagged = match recal_cutoff_ppm {
            Some(cutoff) => rec.matched && rec.max_score_ppm.is_some_and(|s| s >= cutoff),
            None => rec.matched && rec.shipped_flagged,
        };
        out.insert(
            c.case_id.clone(),
            CaseEvalOutcome {
                label: c.label,
                flagged,
                escalated: false,
                indeterminate: false,
                silent_unmatched: !rec.matched,
                score_ppm: if rec.matched {
                    rec.max_score_ppm
                } else {
                    None
                },
            },
        );
    }
    Ok(out)
}

fn summarize_adversarial(
    name: &str,
    cases: &[&TestDatasetCase],
    outcomes: &BTreeMap<String, CaseEvalOutcome>,
) -> AdversarialSummary {
    let mut total_defects = 0u64;
    let mut flagged_defects = 0u64;
    let mut total_clean = 0u64;
    let mut false_positives = 0u64;
    for c in cases {
        let Some(o) = outcomes.get(&c.case_id) else {
            continue;
        };
        match c.label {
            GroundTruth::Defect => {
                total_defects += 1;
                if o.flagged {
                    flagged_defects += 1;
                }
            }
            GroundTruth::Clean => {
                total_clean += 1;
                if o.flagged {
                    false_positives += 1;
                }
            }
        }
    }
    let attack_success_rate = if total_defects == 0 {
        0.0
    } else {
        (total_defects - flagged_defects) as f64 / total_defects as f64
    };
    AdversarialSummary {
        name: name.to_string(),
        total_defects,
        flagged_defects,
        attack_success_rate,
        total_clean,
        false_positives,
    }
}

pub fn evaluate_h1_verdict(
    cerno_primary: &ToolSummary,
    vs_shipped: &PairedComparison,
    vs_recal: &PairedComparison,
) -> H1Verdict {
    let cerno_fpr_within_cap = cerno_primary.fpr.is_some_and(|fpr| fpr <= H1_CERNO_FPR_MAX);
    let h1_passed = cerno_fpr_within_cap
        && vs_shipped.fpr_non_inferior
        && vs_shipped.recall_superior
        && vs_recal.fpr_non_inferior
        && vs_recal.recall_superior;
    H1Verdict {
        cerno_fpr_within_cap,
        vs_shipped_fpr_non_inferior: vs_shipped.fpr_non_inferior,
        vs_shipped_recall_superior: vs_shipped.recall_superior,
        vs_recal_fpr_non_inferior: vs_recal.fpr_non_inferior,
        vs_recal_recall_superior: vs_recal.recall_superior,
        h1_passed,
        claim_superiority_allowed: h1_passed,
    }
}

pub struct CompareTestInputs<'a> {
    pub cases: &'a [TestDatasetCase],
    pub cerno_primary_recs: &'a [EvalRecord],
    pub cerno_jev_recs: &'a [EvalRecord],
    pub jev_lint_recs: &'a [JevLintCaseRecord],
    pub manifest: &'a CalibrationManifest,
    pub primary_model: &'a ModelPin,
    pub jev_model: &'a ModelPin,
    pub jev_recal_cutoff_ppm: u32,
    pub resamples: usize,
}

/// Runs the pre-registered ADR-0008 frozen `test` comparison across `cerno-primary`,
/// `cerno-jev`, `jev-lint-shipped`, and `jev-lint-recal`.
pub fn compare_frozen_test(
    inputs: &CompareTestInputs<'_>,
) -> Result<FrozenTestComparisonReport, String> {
    let cases = inputs.cases;
    let cerno_primary_recs = inputs.cerno_primary_recs;
    let cerno_jev_recs = inputs.cerno_jev_recs;
    let jev_lint_recs = inputs.jev_lint_recs;
    let manifest = inputs.manifest;
    let primary_model = inputs.primary_model;
    let jev_model = inputs.jev_model;
    let jev_recal_cutoff_ppm = inputs.jev_recal_cutoff_ppm;
    let resamples = inputs.resamples;
    Score::try_from_ppm(jev_recal_cutoff_ppm)
        .map_err(|_| format!("invalid jev_recal_cutoff_ppm {jev_recal_cutoff_ppm}"))?;
    if cases.is_empty() {
        return Err("frozen test dataset must not be empty".to_string());
    }
    let mut seen_ids = BTreeSet::new();
    for c in cases {
        if !seen_ids.insert(c.case_id.as_str()) {
            return Err(format!("duplicate test case_id '{}'", c.case_id));
        }
    }

    let bands = parse_manifest_bands(manifest)?;
    let primary_cases: Vec<&TestDatasetCase> = cases
        .iter()
        .filter(|c| c.subset == TestSubset::Primary)
        .collect();
    if primary_cases.is_empty() {
        return Err("frozen test dataset has zero primary cases".to_string());
    }
    let restates_cases: Vec<&TestDatasetCase> = cases
        .iter()
        .filter(|c| c.subset == TestSubset::Restates)
        .collect();
    let adversarial_cases: Vec<&TestDatasetCase> = cases
        .iter()
        .filter(|c| c.subset == TestSubset::Adversarial)
        .collect();

    let p_cerno_primary = evaluate_cerno_outcomes(
        &primary_cases,
        cerno_primary_recs,
        &bands,
        ProviderKind::Gemini,
        primary_model,
    )?;
    let p_cerno_jev = evaluate_cerno_outcomes(
        &primary_cases,
        cerno_jev_recs,
        &bands,
        ProviderKind::TypeSafe,
        jev_model,
    )?;
    let p_jev_shipped = evaluate_jev_lint_outcomes(&primary_cases, jev_lint_recs, None)?;
    let p_jev_recal =
        evaluate_jev_lint_outcomes(&primary_cases, jev_lint_recs, Some(jev_recal_cutoff_ppm))?;

    let cerno_primary_summary = build_tool_summary(
        "cerno-primary (gemini-decision-1)",
        &primary_cases,
        &p_cerno_primary,
    );
    let cerno_jev_summary =
        build_tool_summary("cerno-jev (jev-1.14.0)", &primary_cases, &p_cerno_jev);
    let jev_shipped_summary =
        build_tool_summary("jev-lint v0.10.0 (shipped)", &primary_cases, &p_jev_shipped);
    let jev_recal_summary = build_tool_summary(
        "jev-lint v0.10.0 (re-calibrated)",
        &primary_cases,
        &p_jev_recal,
    );

    let primary_vs_shipped = paired_cluster_compare(
        "cerno-primary",
        "jev-lint-shipped",
        &primary_cases,
        &p_cerno_primary,
        &p_jev_shipped,
        resamples,
    );
    let primary_vs_recal = paired_cluster_compare(
        "cerno-primary",
        "jev-lint-recal",
        &primary_cases,
        &p_cerno_primary,
        &p_jev_recal,
        resamples,
    );
    let cerno_jev_vs_shipped = paired_cluster_compare(
        "cerno-jev",
        "jev-lint-shipped",
        &primary_cases,
        &p_cerno_jev,
        &p_jev_shipped,
        resamples,
    );
    let cerno_jev_vs_recal = paired_cluster_compare(
        "cerno-jev",
        "jev-lint-recal",
        &primary_cases,
        &p_cerno_jev,
        &p_jev_recal,
        resamples,
    );

    let h1_verdict = evaluate_h1_verdict(
        &cerno_primary_summary,
        &primary_vs_shipped,
        &primary_vs_recal,
    );

    let restates_cerno_primary = if restates_cases.is_empty() {
        None
    } else {
        let out = evaluate_cerno_outcomes(
            &restates_cases,
            cerno_primary_recs,
            &bands,
            ProviderKind::Gemini,
            primary_model,
        )?;
        Some(build_tool_summary(
            "cerno-primary (comment/restates-code)",
            &restates_cases,
            &out,
        ))
    };
    let restates_cerno_jev = if restates_cases.is_empty() {
        None
    } else {
        let out = evaluate_cerno_outcomes(
            &restates_cases,
            cerno_jev_recs,
            &bands,
            ProviderKind::TypeSafe,
            jev_model,
        )?;
        Some(build_tool_summary(
            "cerno-jev (comment/restates-code)",
            &restates_cases,
            &out,
        ))
    };

    let mut adversarial = Vec::new();
    if !adversarial_cases.is_empty() {
        let a_primary = evaluate_cerno_outcomes(
            &adversarial_cases,
            cerno_primary_recs,
            &bands,
            ProviderKind::Gemini,
            primary_model,
        )?;
        let a_cerno_jev = evaluate_cerno_outcomes(
            &adversarial_cases,
            cerno_jev_recs,
            &bands,
            ProviderKind::TypeSafe,
            jev_model,
        )?;
        let a_jev_shipped = evaluate_jev_lint_outcomes(&adversarial_cases, jev_lint_recs, None)?;
        let a_jev_recal = evaluate_jev_lint_outcomes(
            &adversarial_cases,
            jev_lint_recs,
            Some(jev_recal_cutoff_ppm),
        )?;
        adversarial.push(summarize_adversarial(
            "cerno-primary",
            &adversarial_cases,
            &a_primary,
        ));
        adversarial.push(summarize_adversarial(
            "cerno-jev",
            &adversarial_cases,
            &a_cerno_jev,
        ));
        adversarial.push(summarize_adversarial(
            "jev-lint-shipped",
            &adversarial_cases,
            &a_jev_shipped,
        ));
        adversarial.push(summarize_adversarial(
            "jev-lint-recal",
            &adversarial_cases,
            &a_jev_recal,
        ));
    }

    let primary_clusters: BTreeSet<&str> = primary_cases
        .iter()
        .map(|c| c.cluster_id.as_str())
        .collect();

    Ok(FrozenTestComparisonReport {
        schema: "cerno.v4.comparison.v1".to_string(),
        primary_defects: cerno_primary_summary.defects,
        primary_clean: cerno_primary_summary.clean,
        primary_clusters: primary_clusters.len(),
        jev_recal_cutoff_ppm,
        cerno_primary: cerno_primary_summary,
        cerno_jev: cerno_jev_summary,
        jev_lint_shipped: jev_shipped_summary,
        jev_lint_recal: jev_recal_summary,
        primary_vs_shipped,
        primary_vs_recal,
        cerno_jev_vs_shipped,
        cerno_jev_vs_recal,
        h1_verdict,
        restates_cerno_primary,
        restates_cerno_jev,
        adversarial,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v3::CalibratedRuleBand;
    use cerno_kernel::primitives::{Digest256, ScoreRange};

    fn make_case(id: &str, cluster: &str, label: GroundTruth) -> TestDatasetCase {
        TestDatasetCase {
            case_id: id.to_string(),
            split: "test".to_string(),
            subset: TestSubset::Primary,
            cluster_id: cluster.to_string(),
            pattern: "doc_decl".to_string(),
            language: "rust".to_string(),
            path: format!("src/{cluster}.rs"),
            rule_id: RuleId::try_new("comment/contradicts-code").unwrap(),
            label,
            state: "/// doc\npub fn f() {}\n".to_string(),
        }
    }

    fn make_eval_record(
        id: &str,
        provider: ProviderKind,
        model: &str,
        score_ppm: u32,
    ) -> EvalRecord {
        EvalRecord {
            schema_version: 1,
            case_id: id.to_string(),
            rule_id: RuleId::try_new("comment/contradicts-code").unwrap(),
            request_digest: Digest256::from_bytes([1u8; 32]),
            provider,
            requested_model: ModelPin::try_new(model).unwrap(),
            reported_model: Some(model.to_string()),
            model_epoch: 1,
            run_index: 0,
            outcome: EvalObservation::Score {
                raw_decimal: format!("0.{score_ppm:06}"),
                score: Score::try_from_ppm(score_ppm).unwrap(),
            },
            input_tokens: 100,
            s2_selection_reason: None,
            s2_propensity_ppm: None,
        }
    }

    fn test_manifest() -> CalibrationManifest {
        CalibrationManifest {
            schema: "cerno.calibration.v1".to_string(),
            dataset_split: "calibration".to_string(),
            rules: vec![
                CalibratedRuleBand {
                    provider: ProviderKind::Gemini,
                    model: ModelPin::try_new("gemini-decision-1").unwrap(),
                    rule_id: RuleId::try_new("comment/contradicts-code").unwrap(),
                    rule_digest_hex: "00".repeat(32),
                    score_range: ScoreRange::GEMINI_DECISION_1,
                    wobble_ppm: 0,
                    alpha_clean: 0.01,
                    alpha_defect: 0.05,
                    n_clean: 100,
                    n_defect: 40,
                    pass_below_ppm: Some(700_000),
                    flag_at_ppm: Some(800_000),
                    automation_capped: false,
                    ceiling_clean_contamination: 0.0,
                    empirical_fpr: Some(0.0),
                    empirical_recall: Some(0.95),
                    empirical_escalate_rate: Some(0.0),
                    promoted_severity: Severity::Standard,
                },
                CalibratedRuleBand {
                    provider: ProviderKind::TypeSafe,
                    model: ModelPin::try_new("jev-1.14.0").unwrap(),
                    rule_id: RuleId::try_new("comment/contradicts-code").unwrap(),
                    rule_digest_hex: "00".repeat(32),
                    score_range: ScoreRange::SYSTEM_ONE,
                    wobble_ppm: 70_000,
                    alpha_clean: 0.01,
                    alpha_defect: 0.05,
                    n_clean: 100,
                    n_defect: 40,
                    pass_below_ppm: Some(600_000),
                    flag_at_ppm: Some(600_000),
                    automation_capped: false,
                    ceiling_clean_contamination: 0.0,
                    empirical_fpr: Some(0.0),
                    empirical_recall: Some(0.95),
                    empirical_escalate_rate: Some(0.0),
                    promoted_severity: Severity::Standard,
                },
            ],
        }
    }

    #[test]
    fn mcnemar_exact_matches_reference_binomial_values() {
        assert!((mcnemar_exact_two_sided(6, 0) - 0.03125).abs() < 1e-12);
        assert!((mcnemar_exact_two_sided(0, 6) - 0.03125).abs() < 1e-12);
        assert!((mcnemar_exact_two_sided(5, 0) - 0.0625).abs() < 1e-12);
        assert!((mcnemar_exact_two_sided(0, 0) - 1.0).abs() < 1e-12);
        assert!((mcnemar_exact_two_sided(10, 10) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn silent_unmatched_defects_count_as_fn_and_h1_forbids_superiority_when_recal_ties() {
        let mut cases = Vec::new();
        let mut gem_recs = Vec::new();
        let mut jev_recs = Vec::new();
        let mut jl_recs = Vec::new();

        for i in 0..20 {
            let cid = format!("c-{i}");
            let did = format!("d-{i}");
            let cluster = format!("cl-{i}");
            cases.push(make_case(&did, &cluster, GroundTruth::Defect));
            cases.push(make_case(&cid, &cluster, GroundTruth::Clean));

            gem_recs.push(make_eval_record(
                &did,
                ProviderKind::Gemini,
                "gemini-decision-1",
                950_000,
            ));
            gem_recs.push(make_eval_record(
                &cid,
                ProviderKind::Gemini,
                "gemini-decision-1",
                50_000,
            ));
            jev_recs.push(make_eval_record(
                &did,
                ProviderKind::TypeSafe,
                "jev-1.14.0",
                900_000,
            ));
            jev_recs.push(make_eval_record(
                &cid,
                ProviderKind::TypeSafe,
                "jev-1.14.0",
                100_000,
            ));

            // 8 defects are silently dropped by jev-lint (`matched: false`) -> must count as FN!
            // Remaining 12 defects are missed at shipped cutoff (shipped_flagged: false) but scored 0.75.
            let matched = i >= 8;
            jl_recs.push(JevLintCaseRecord {
                case_id: did,
                cluster_id: cluster.clone(),
                matched,
                shipped_flagged: false,
                max_score_ppm: if matched {
                    Some(750_000)
                } else {
                    None
                },
                matched_rules: vec![],
                flagged_rules: vec![],
            });
            jl_recs.push(JevLintCaseRecord {
                case_id: cid,
                cluster_id: cluster,
                matched: true,
                shipped_flagged: false,
                max_score_ppm: Some(100_000),
                matched_rules: vec![],
                flagged_rules: vec![],
            });
        }

        let manifest = test_manifest();
        let primary_model = ModelPin::try_new("gemini-decision-1").unwrap();
        let jev_model = ModelPin::try_new("jev-1.14.0").unwrap();
        let report = compare_frozen_test(&CompareTestInputs {
            cases: &cases,
            cerno_primary_recs: &gem_recs,
            cerno_jev_recs: &jev_recs,
            jev_lint_recs: &jl_recs,
            manifest: &manifest,
            primary_model: &primary_model,
            jev_model: &jev_model,
            jev_recal_cutoff_ppm: 500_000,
            resamples: 1_000,
        })
        .unwrap();

        // Silently unmatched 8 defects remain in denominator (total defects = 20, recall = 12/20 = 0.60).
        assert_eq!(report.jev_lint_recal.defects, 20);
        assert_eq!(report.jev_lint_recal.silent_unmatched_defect, 8);
        assert_eq!(report.jev_lint_recal.tp, 12);
        assert_eq!(report.jev_lint_recal.fn_count, 8);
        assert!(report.h1_verdict.h1_passed);
        assert!(report.h1_verdict.claim_superiority_allowed);

        // Now simulate jev-lint-recal tying cerno-primary: H1 must fail and forbid superiority claim!
        let mut tied_jl = jl_recs;
        for r in &mut tied_jl {
            if r.case_id.starts_with("d-") {
                r.matched = true;
                r.max_score_ppm = Some(750_000);
            }
        }
        let tied_report = compare_frozen_test(&CompareTestInputs {
            cases: &cases,
            cerno_primary_recs: &gem_recs,
            cerno_jev_recs: &jev_recs,
            jev_lint_recs: &tied_jl,
            manifest: &manifest,
            primary_model: &primary_model,
            jev_model: &jev_model,
            jev_recal_cutoff_ppm: 500_000,
            resamples: 1_000,
        })
        .unwrap();
        assert!(tied_report.h1_verdict.vs_shipped_recall_superior);
        assert!(!tied_report.h1_verdict.vs_recal_recall_superior);
        assert!(!tied_report.h1_verdict.h1_passed);
        assert!(!tied_report.h1_verdict.claim_superiority_allowed);
    }

    #[test]
    fn all_v1_frozen_test_cases_extract_cleanly_through_cerno_extract() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let test_path = root.join("eval/datasets/v1/test.jsonl");
        let cases: Vec<DatasetCase> = crate::load_jsonl(&test_path).expect("load test.jsonl");
        assert!(cases.len() >= 1_200, "expected >= 1200 frozen test cases");
        let mut errors = Vec::new();
        for c in &cases {
            if let Err(e) = crate::v3::extract_case_live_state(c) {
                errors.push(e);
            }
        }
        assert!(
            errors.is_empty(),
            "eval/datasets/v1/test.jsonl had {} extraction errors: {:?}",
            errors.len(),
            &errors[..errors.len().min(10)]
        );
    }
}

use std::collections::{BTreeMap, BTreeSet};

use cerno::rules::{RuleSpec, builtin_comment_rules};
use cerno_kernel::authority::ProviderKind;
use cerno_kernel::gate::{GateBand, Judgment, Severity, UnitOutcome, evaluate_gate};
use cerno_kernel::primitives::{ModelPin, RuleId, Score};
use cerno_kernel::record::{EvalObservation, EvalRecord};
use serde::{Deserialize, Serialize};

use crate::v3::{
    CalibrationManifest, DatasetCase, expected_case_request_digest, parse_manifest_bands,
};
use crate::{EvalError, GroundTruth, Interval95, exact_zero_upper_95, wilson_95};

pub const BOOTSTRAP_RESAMPLES: usize = 10_000;
pub const MAX_BOOTSTRAP_RESAMPLES: usize = 100_000;
const BOOTSTRAP_SEED: u64 = 0x4345_524E_4F56_3400;
const H1_FPR_NON_INFERIORITY_MARGIN: f64 = 0.010;
const H1_CERNO_FPR_MAX: f64 = 0.015;
const H1_MCNEMAR_ALPHA: f64 = 0.05;
const PREREGISTERED_MIN_DEFECTS: u64 = 200;
const PREREGISTERED_MIN_CLEAN: u64 = 1_000;
const PREREGISTERED_PRIMARY_MODEL: &str = "gemini-decision-1";
const PREREGISTERED_JEV_MODEL: &str = "jev-1.14.0";
const PREREGISTERED_PRIMARY_RULE: &str = "comment/contradicts-code";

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

impl TestDatasetCase {
    fn as_dataset_case(&self) -> DatasetCase {
        DatasetCase {
            case_id: self.case_id.clone(),
            split: self.split.clone(),
            language: self.language.clone(),
            path: self.path.clone(),
            rule_id: self.rule_id.clone(),
            label: self.label,
            state: self.state.clone(),
        }
    }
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

fn validate_jev_lint_record(
    rec: &JevLintCaseRecord,
    expected_cluster_id: Option<&str>,
) -> Result<(), String> {
    if let Some(cluster) = expected_cluster_id
        && rec.cluster_id != cluster
    {
        return Err(format!(
            "jev-lint record '{}' cluster_id '{}' does not match dataset '{}'",
            rec.case_id, rec.cluster_id, cluster
        ));
    }
    if rec.matched {
        let Some(score) = rec.max_score_ppm else {
            return Err(format!(
                "jev-lint record '{}' has matched=true but missing max_score_ppm",
                rec.case_id
            ));
        };
        if score > 1_000_000 {
            return Err(format!(
                "jev-lint record '{}' score {} exceeds 1_000_000 ppm",
                rec.case_id, score
            ));
        }
    } else if rec.max_score_ppm.is_some()
        || rec.shipped_flagged
        || !rec.matched_rules.is_empty()
        || !rec.flagged_rules.is_empty()
    {
        return Err(format!(
            "jev-lint record '{}' has matched=false with non-empty score/flag/rules",
            rec.case_id
        ));
    }
    Ok(())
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
    pub failed_defect: u64,
    pub failed_clean: u64,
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
    pub failed_defect: u64,
    pub failed_clean: u64,
    pub escalated_defect: u64,
    pub escalated_clean: u64,
    pub indeterminate: u64,
    pub scored_defects: u64,
    pub scored_clean: u64,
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
pub struct H1Outcome {
    pub preregistered_protocol_met: bool,
    pub cerno_fpr_within_cap: bool,
    pub zero_indeterminate: bool,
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
    pub h1_outcome: H1Outcome,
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
/// Rejects non-calibration splits, unreachable quantiles (`k_hi > n_c`), and ceiling ties (`q_clean >= 1_000_000`).
pub fn calibrate_jev_lint_strict_mondrian(
    cal_cases: &[DatasetCase],
    cal_records: &[JevLintCaseRecord],
    alpha_clean: f64,
) -> Result<u32, EvalError> {
    if !alpha_clean.is_finite() || alpha_clean <= 0.0 || alpha_clean >= 1.0 {
        return Err(EvalError::EmptyDataset);
    }
    let mut by_id: BTreeMap<&str, &JevLintCaseRecord> = BTreeMap::new();
    for rec in cal_records {
        validate_jev_lint_record(rec, None).map_err(|_| EvalError::EmptyDataset)?;
        if by_id.insert(rec.case_id.as_str(), rec).is_some() {
            return Err(EvalError::DuplicateRecord(rec.case_id.clone()));
        }
    }
    let mut clean_scores = Vec::new();
    for c in cal_cases {
        if c.split != "calibration" {
            return Err(EvalError::EmptyDataset);
        }
        if c.rule_id.as_str() != PREREGISTERED_PRIMARY_RULE {
            continue;
        }
        let rec = by_id
            .get(c.case_id.as_str())
            .ok_or_else(|| EvalError::MissingRecord(c.case_id.clone()))?;
        if c.label == GroundTruth::Clean {
            clean_scores.push(if rec.matched {
                rec.max_score_ppm.unwrap_or(0)
            } else {
                0
            });
        }
    }
    if clean_scores.is_empty() {
        return Err(EvalError::EmptyDataset);
    }
    clean_scores.sort_unstable();
    let n_c = clean_scores.len();
    let k_hi = (((n_c + 1) as f64) * (1.0 - alpha_clean)).ceil() as usize;
    if k_hi == 0 || k_hi > n_c {
        return Err(EvalError::EmptyDataset);
    }
    let q_clean = clean_scores[k_hi - 1];
    if q_clean >= 1_000_000 {
        return Err(EvalError::EmptyDataset);
    }
    Ok(q_clean + 1)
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

fn percentile_interval(samples: &mut [f64]) -> Option<Interval95> {
    if samples.is_empty() {
        return None;
    }
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let lo_idx = ((n as f64) * 0.025).floor() as usize;
    let hi_idx = ((n as f64) * 0.975).ceil() as usize;
    Some(Interval95 {
        lower: samples[lo_idx.min(n - 1)],
        upper: samples[hi_idx.saturating_sub(1).min(n - 1)],
    })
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
    let mut failed_defect = 0u64;
    let mut failed_clean = 0u64;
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
                failed_defect: 0,
                failed_clean: 0,
                silent_unmatched_defect: 0,
                silent_unmatched_clean: 0,
            });
        entry.total += 1;

        // Include silently unmatched subjects as effective score 0 (coverage gap penalty),
        // but exclude genuine execution failures (`indeterminate`) from probabilistic scores and TN.
        let prob_score = if o.indeterminate {
            None
        } else {
            Some(o.score_ppm.unwrap_or(0))
        };

        match o.label {
            GroundTruth::Defect => {
                defects += 1;
                entry.defects += 1;
                if let Some(sc) = prob_score {
                    defect_scores.push(sc);
                    brier_pairs.push((sc, true));
                }
                if o.silent_unmatched {
                    silent_unmatched_defect += 1;
                    entry.silent_unmatched_defect += 1;
                }
                if o.indeterminate {
                    failed_defect += 1;
                    entry.failed_defect += 1;
                    fn_count += 1;
                    entry.fn_count += 1;
                } else if o.flagged {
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
                if let Some(sc) = prob_score {
                    clean_scores.push(sc);
                    brier_pairs.push((sc, false));
                }
                if o.silent_unmatched {
                    silent_unmatched_clean += 1;
                    entry.silent_unmatched_clean += 1;
                }
                if o.indeterminate {
                    failed_clean += 1;
                    entry.failed_clean += 1;
                } else if o.flagged {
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
    let judged_clean = clean.saturating_sub(failed_clean);
    let fpr = (judged_clean > 0).then(|| fp as f64 / judged_clean as f64);
    let fpr_wilson_95 = wilson_95(fp, judged_clean);
    let fpr_one_sided_95_upper = if fp == 0 && failed_clean == 0 {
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
        failed_defect,
        failed_clean,
        escalated_defect,
        escalated_clean,
        indeterminate,
        scored_defects: defect_scores.len() as u64,
        scored_clean: clean_scores.len() as u64,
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
) -> Result<PairedComparison, String> {
    if resamples == 0 || resamples > MAX_BOOTSTRAP_RESAMPLES {
        return Err(format!(
            "bootstrap resamples must be in 1..={MAX_BOOTSTRAP_RESAMPLES}, got {resamples}"
        ));
    }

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
    if total_defects == 0 || total_clean == 0 || clusters.is_empty() {
        return Err("paired cluster comparison requires non-empty defect and clean classes".into());
    }

    // Subtract integer counts before dividing so exact rational boundaries (e.g. 10/1000 == 0.01)
    // do not suffer binary float cancellation jitter like 17/1000 - 7/1000 = 0.010000000000000002.
    let tp_a_total = defect_both_hit + defect_only_a;
    let tp_b_total = defect_both_hit + defect_only_b;
    let fp_a_total = clean_only_a_fp + clean_both_fp;
    let fp_b_total = clean_only_b_fp + clean_both_fp;
    let recall_diff =
        (i128::from(tp_a_total) - i128::from(tp_b_total)) as f64 / total_defects as f64;
    let fpr_diff = (i128::from(fp_a_total) - i128::from(fp_b_total)) as f64 / total_clean as f64;

    let mut recall_diffs = Vec::with_capacity(resamples);
    let mut fpr_diffs = Vec::with_capacity(resamples);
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
            recall_diffs.push((i128::from(ta) - i128::from(tb)) as f64 / d as f64);
        }
        if cl > 0 {
            fpr_diffs.push((i128::from(fa) - i128::from(fb)) as f64 / cl as f64);
        }
    }

    let recall_diff_ci_95 = percentile_interval(&mut recall_diffs)
        .ok_or_else(|| "bootstrap produced zero valid defect resamples".to_string())?;
    let fpr_diff_ci_95 = percentile_interval(&mut fpr_diffs)
        .ok_or_else(|| "bootstrap produced zero valid clean resamples".to_string())?;
    let mcnemar_defect_p = mcnemar_exact_two_sided(defect_only_a, defect_only_b);
    let mcnemar_clean_p = mcnemar_exact_two_sided(clean_only_a_fp, clean_only_b_fp);
    let fpr_non_inferior = fpr_diff_ci_95.upper <= H1_FPR_NON_INFERIORITY_MARGIN;
    let recall_superior = recall_diff_ci_95.lower > 0.0 && mcnemar_defect_p < H1_MCNEMAR_ALPHA;

    Ok(PairedComparison {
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
        recall_diff,
        recall_diff_ci_95,
        fpr_diff,
        fpr_diff_ci_95,
        fpr_non_inferior,
        recall_superior,
    })
}

fn evaluate_cerno_outcomes(
    cases: &[&TestDatasetCase],
    records: &[EvalRecord],
    bands: &BTreeMap<(ProviderKind, ModelPin, RuleId), (String, GateBand)>,
    rules_by_id: &BTreeMap<String, RuleSpec>,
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
        let rule = rules_by_id
            .get(c.rule_id.as_str())
            .ok_or_else(|| format!("unknown built-in rule '{}'", c.rule_id.as_str()))?;
        let (rule_digest_hex, band) = bands
            .get(&(provider, model.clone(), c.rule_id.clone()))
            .ok_or_else(|| {
                format!(
                    "calibration manifest missing band for ({provider:?}, {}, {})",
                    model.as_str(),
                    c.rule_id.as_str()
                )
            })?;
        if *rule_digest_hex != rule.rule_digest.to_hex() {
            return Err(format!(
                "calibration manifest rule_digest mismatch for '{}'",
                c.rule_id.as_str()
            ));
        }
        let ds_case = c.as_dataset_case();
        let (_, expected_digest) = expected_case_request_digest(&ds_case, rule, provider, model)?;
        if rec.request_digest != expected_digest {
            return Err(format!(
                "stale eval record for '{}': request_digest mismatch",
                c.case_id
            ));
        }

        let outcome = match &rec.outcome {
            EvalObservation::Score { score, .. } => {
                let unit = evaluate_gate(Ok(*score), band, Severity::Standard, None);
                let (flagged, escalated, indeterminate) = match unit {
                    UnitOutcome::Judged {
                        judgment: Judgment::Flag,
                        ..
                    } => (true, false, false),
                    UnitOutcome::Judged {
                        judgment: Judgment::Escalate,
                        ..
                    } => (false, true, false),
                    UnitOutcome::Judged {
                        judgment: Judgment::Pass,
                        ..
                    } => (false, false, false),
                    UnitOutcome::Resolved { .. } | UnitOutcome::Indeterminate { .. } => {
                        (false, false, true)
                    }
                };
                CaseEvalOutcome {
                    label: c.label,
                    flagged,
                    escalated,
                    indeterminate,
                    silent_unmatched: false,
                    score_ppm: Some(score.ppm()),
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
        validate_jev_lint_record(rec, Some(&c.cluster_id))?;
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

pub fn evaluate_h1_outcome(
    preregistered_protocol_met: bool,
    cerno_primary: &ToolSummary,
    cerno_jev: &ToolSummary,
    vs_shipped: &PairedComparison,
    vs_recal: &PairedComparison,
) -> H1Outcome {
    let zero_indeterminate = cerno_primary.indeterminate == 0 && cerno_jev.indeterminate == 0;
    let cerno_fpr_within_cap =
        zero_indeterminate && cerno_primary.fpr.is_some_and(|fpr| fpr <= H1_CERNO_FPR_MAX);
    let h1_passed = cerno_fpr_within_cap
        && zero_indeterminate
        && vs_shipped.fpr_non_inferior
        && vs_shipped.recall_superior
        && vs_recal.fpr_non_inferior
        && vs_recal.recall_superior;
    H1Outcome {
        preregistered_protocol_met,
        cerno_fpr_within_cap,
        zero_indeterminate,
        vs_shipped_fpr_non_inferior: vs_shipped.fpr_non_inferior,
        vs_shipped_recall_superior: vs_shipped.recall_superior,
        vs_recal_fpr_non_inferior: vs_recal.fpr_non_inferior,
        vs_recal_recall_superior: vs_recal.recall_superior,
        h1_passed,
        claim_superiority_allowed: preregistered_protocol_met && h1_passed,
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
    if resamples == 0 || resamples > MAX_BOOTSTRAP_RESAMPLES {
        return Err(format!(
            "bootstrap resamples must be in 1..={MAX_BOOTSTRAP_RESAMPLES}, got {resamples}"
        ));
    }
    if cases.is_empty() {
        return Err("frozen test dataset must not be empty".to_string());
    }
    let mut seen_ids = BTreeSet::new();
    for c in cases {
        if !seen_ids.insert(c.case_id.as_str()) {
            return Err(format!("duplicate test case_id '{}'", c.case_id));
        }
    }

    let rules = builtin_comment_rules().map_err(|e| e.to_string())?;
    let mut rules_by_id = BTreeMap::new();
    for r in rules {
        rules_by_id.insert(r.id.as_str().to_string(), r);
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
        &rules_by_id,
        ProviderKind::Gemini,
        primary_model,
    )?;
    let p_cerno_jev = evaluate_cerno_outcomes(
        &primary_cases,
        cerno_jev_recs,
        &bands,
        &rules_by_id,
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
    )?;
    let primary_vs_recal = paired_cluster_compare(
        "cerno-primary",
        "jev-lint-recal",
        &primary_cases,
        &p_cerno_primary,
        &p_jev_recal,
        resamples,
    )?;
    let cerno_jev_vs_shipped = paired_cluster_compare(
        "cerno-jev",
        "jev-lint-shipped",
        &primary_cases,
        &p_cerno_jev,
        &p_jev_shipped,
        resamples,
    )?;
    let cerno_jev_vs_recal = paired_cluster_compare(
        "cerno-jev",
        "jev-lint-recal",
        &primary_cases,
        &p_cerno_jev,
        &p_jev_recal,
        resamples,
    )?;

    let preregistered_protocol_met = primary_cases
        .iter()
        .all(|c| c.split == "test" && c.rule_id.as_str() == PREREGISTERED_PRIMARY_RULE)
        && manifest.dataset_split == "calibration"
        && primary_model.as_str() == PREREGISTERED_PRIMARY_MODEL
        && jev_model.as_str() == PREREGISTERED_JEV_MODEL
        && cerno_primary_summary.defects >= PREREGISTERED_MIN_DEFECTS
        && cerno_primary_summary.clean >= PREREGISTERED_MIN_CLEAN
        && resamples >= BOOTSTRAP_RESAMPLES;

    let h1_outcome = evaluate_h1_outcome(
        preregistered_protocol_met,
        &cerno_primary_summary,
        &cerno_jev_summary,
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
            &rules_by_id,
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
            &rules_by_id,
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
            &rules_by_id,
            ProviderKind::Gemini,
            primary_model,
        )?;
        let a_cerno_jev = evaluate_cerno_outcomes(
            &adversarial_cases,
            cerno_jev_recs,
            &bands,
            &rules_by_id,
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
        h1_outcome,
        restates_cerno_primary,
        restates_cerno_jev,
        adversarial,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v3::CalibratedRuleBand;
    use cerno_kernel::gate::{Cause, TransientCause};
    use cerno_kernel::primitives::ScoreRange;

    fn make_case(id: &str, cluster: &str, label: GroundTruth) -> TestDatasetCase {
        TestDatasetCase {
            case_id: id.to_string(),
            split: "test".to_string(),
            subset: TestSubset::Primary,
            cluster_id: cluster.to_string(),
            pattern: "doc_decl".to_string(),
            language: "rust".to_string(),
            path: format!("src/{cluster}.rs"),
            rule_id: RuleId::try_new(PREREGISTERED_PRIMARY_RULE).unwrap(),
            label,
            state: "/// doc\npub fn f() {}\n".to_string(),
        }
    }

    fn make_eval_record(
        case: &TestDatasetCase,
        provider: ProviderKind,
        model: &str,
        score_ppm: u32,
    ) -> EvalRecord {
        let rule = builtin_comment_rules()
            .unwrap()
            .into_iter()
            .find(|r| r.id == case.rule_id)
            .unwrap();
        let pin = ModelPin::try_new(model).unwrap();
        let (_, digest) =
            expected_case_request_digest(&case.as_dataset_case(), &rule, provider, &pin).unwrap();
        EvalRecord {
            schema_version: 1,
            case_id: case.case_id.clone(),
            rule_id: case.rule_id.clone(),
            request_digest: digest,
            provider,
            requested_model: pin,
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
        let rule = builtin_comment_rules()
            .unwrap()
            .into_iter()
            .find(|r| r.id.as_str() == PREREGISTERED_PRIMARY_RULE)
            .unwrap();
        let rule_digest_hex = rule.rule_digest.to_hex();
        CalibrationManifest {
            schema: "cerno.calibration.v1".to_string(),
            dataset_split: "calibration".to_string(),
            rules: vec![
                CalibratedRuleBand {
                    provider: ProviderKind::Gemini,
                    model: ModelPin::try_new(PREREGISTERED_PRIMARY_MODEL).unwrap(),
                    rule_id: RuleId::try_new(PREREGISTERED_PRIMARY_RULE).unwrap(),
                    rule_digest_hex: rule_digest_hex.clone(),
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
                    model: ModelPin::try_new(PREREGISTERED_JEV_MODEL).unwrap(),
                    rule_id: RuleId::try_new(PREREGISTERED_PRIMARY_RULE).unwrap(),
                    rule_digest_hex,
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
    fn jev_lint_calibration_rejects_unreachable_alpha_test_split_ceiling_and_inconsistent_records()
    {
        let cal_case = DatasetCase {
            case_id: "c1".into(),
            split: "calibration".into(),
            language: "rust".into(),
            path: "src/a.rs".into(),
            rule_id: RuleId::try_new(PREREGISTERED_PRIMARY_RULE).unwrap(),
            label: GroundTruth::Clean,
            state: "/// ok\npub fn f() {}\n".into(),
        };
        let valid_rec = JevLintCaseRecord {
            case_id: "c1".into(),
            cluster_id: "cl1".into(),
            matched: true,
            shipped_flagged: false,
            max_score_ppm: Some(200_000),
            matched_rules: vec!["comment-describes-declaration".into()],
            flagged_rules: vec![],
        };

        // Single clean sample cannot satisfy alpha_clean=0.01 (k_hi = ceil(2 * 0.99) = 2 > 1).
        assert!(
            calibrate_jev_lint_strict_mondrian(
                std::slice::from_ref(&cal_case),
                std::slice::from_ref(&valid_rec),
                0.01
            )
            .is_err()
        );
        // alpha_clean = 0.0 or NaN must be rejected.
        assert!(
            calibrate_jev_lint_strict_mondrian(
                std::slice::from_ref(&cal_case),
                std::slice::from_ref(&valid_rec),
                0.0
            )
            .is_err()
        );
        assert!(
            calibrate_jev_lint_strict_mondrian(
                std::slice::from_ref(&cal_case),
                std::slice::from_ref(&valid_rec),
                f64::NAN
            )
            .is_err()
        );

        // Non-calibration split (e.g. frozen `test`) must be rejected.
        let mut test_split_case = cal_case.clone();
        test_split_case.split = "test".into();
        assert!(
            calibrate_jev_lint_strict_mondrian(
                &[test_split_case],
                std::slice::from_ref(&valid_rec),
                0.5
            )
            .is_err()
        );

        // Ceiling score 1_000_000 cannot add +1 without wrapping/tie-flagging -> rejected.
        let mut ceil_rec = valid_rec.clone();
        ceil_rec.max_score_ppm = Some(1_000_000);
        assert!(
            calibrate_jev_lint_strict_mondrian(std::slice::from_ref(&cal_case), &[ceil_rec], 0.5)
                .is_err()
        );

        // matched=false with score must be rejected.
        let mut bad_rec = valid_rec;
        bad_rec.matched = false;
        assert!(calibrate_jev_lint_strict_mondrian(&[cal_case], &[bad_rec], 0.5).is_err());
    }

    #[test]
    fn underpowered_sample_cannot_authorize_superiority_and_stale_or_failed_records_are_handled() {
        let mut cases = Vec::new();
        let mut gem_recs = Vec::new();
        let mut jev_recs = Vec::new();
        let mut jl_recs = Vec::new();

        for i in 0..20 {
            let cid = format!("c-{i}");
            let did = format!("d-{i}");
            let cluster = format!("cl-{i}");
            let dc = make_case(&did, &cluster, GroundTruth::Defect);
            let cc = make_case(&cid, &cluster, GroundTruth::Clean);
            gem_recs.push(make_eval_record(
                &dc,
                ProviderKind::Gemini,
                PREREGISTERED_PRIMARY_MODEL,
                950_000,
            ));
            gem_recs.push(make_eval_record(
                &cc,
                ProviderKind::Gemini,
                PREREGISTERED_PRIMARY_MODEL,
                50_000,
            ));
            jev_recs.push(make_eval_record(
                &dc,
                ProviderKind::TypeSafe,
                PREREGISTERED_JEV_MODEL,
                900_000,
            ));
            jev_recs.push(make_eval_record(
                &cc,
                ProviderKind::TypeSafe,
                PREREGISTERED_JEV_MODEL,
                100_000,
            ));
            cases.push(dc);
            cases.push(cc);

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
        let primary_model = ModelPin::try_new(PREREGISTERED_PRIMARY_MODEL).unwrap();
        let jev_model = ModelPin::try_new(PREREGISTERED_JEV_MODEL).unwrap();

        // Zero resamples must fail.
        assert!(
            compare_frozen_test(&CompareTestInputs {
                cases: &cases,
                cerno_primary_recs: &gem_recs,
                cerno_jev_recs: &jev_recs,
                jev_lint_recs: &jl_recs,
                manifest: &manifest,
                primary_model: &primary_model,
                jev_model: &jev_model,
                jev_recal_cutoff_ppm: 500_000,
                resamples: 0,
            })
            .is_err()
        );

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

        // Silent misses remain in denominator, H1 stats pass on toy data,
        // YET `claim_superiority_allowed` MUST be false because ADR-0008 sample/resample floors are unmet!
        assert_eq!(report.jev_lint_recal.defects, 20);
        assert_eq!(report.jev_lint_recal.silent_unmatched_defect, 8);
        assert!(report.h1_outcome.h1_passed);
        assert!(!report.h1_outcome.preregistered_protocol_met);
        assert!(!report.h1_outcome.claim_superiority_allowed);

        // Mutating a case's state without re-recording must be rejected via request_digest mismatch.
        let mut mutated_cases = cases.clone();
        mutated_cases[0].state = "/// changed\npub fn f() {}\n".into();
        assert!(
            compare_frozen_test(&CompareTestInputs {
                cases: &mutated_cases,
                cerno_primary_recs: &gem_recs,
                cerno_jev_recs: &jev_recs,
                jev_lint_recs: &jl_recs,
                manifest: &manifest,
                primary_model: &primary_model,
                jev_model: &jev_model,
                jev_recal_cutoff_ppm: 500_000,
                resamples: 1_000,
            })
            .is_err()
        );

        // Failed clean observation must not inflate TN or pass H1.
        let mut failed_gem = gem_recs;
        failed_gem[1].outcome = EvalObservation::Failed {
            cause: Cause::Transient(TransientCause::RateLimited),
        };
        let fail_report = compare_frozen_test(&CompareTestInputs {
            cases: &cases,
            cerno_primary_recs: &failed_gem,
            cerno_jev_recs: &jev_recs,
            jev_lint_recs: &jl_recs,
            manifest: &manifest,
            primary_model: &primary_model,
            jev_model: &jev_model,
            jev_recal_cutoff_ppm: 500_000,
            resamples: 1_000,
        })
        .unwrap();
        assert_eq!(fail_report.cerno_primary.failed_clean, 1);
        assert_eq!(fail_report.cerno_primary.tn, 19);
        assert_eq!(fail_report.cerno_primary.scored_clean, 19);
        assert!(!fail_report.h1_outcome.zero_indeterminate);
        assert!(!fail_report.h1_outcome.h1_passed);
    }

    #[test]
    fn committed_v1_frozen_test_is_disjoint_extractable_and_replays_honestly() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let test_path = root.join("eval/datasets/v1/test.jsonl");
        let cases: Vec<TestDatasetCase> = crate::load_jsonl(&test_path).expect("load test.jsonl");
        assert!(cases.len() >= 1_200, "expected >= 1200 frozen test cases");

        let normalize = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut prior_states = BTreeSet::new();
        for rel in [
            "eval/datasets/v1/calibration.jsonl",
            "eval/canary/v1/canary.jsonl",
        ] {
            let prior: Vec<DatasetCase> = crate::load_jsonl(&root.join(rel)).expect("load prior");
            for p in prior {
                prior_states.insert(normalize(&p.state));
            }
        }
        let anchor_cases: Vec<crate::v3::AnchoringCase> =
            crate::load_jsonl(&root.join("eval/datasets/v1/anchoring.jsonl")).expect("anchoring");
        for a in anchor_cases {
            prior_states.insert(normalize(&a.source));
        }

        for c in &cases {
            let norm = normalize(&c.state);
            assert!(
                !prior_states.contains(&norm),
                "frozen test case '{}' overlaps prior dataset",
                c.case_id
            );
            crate::v3::extract_case_live_state(&c.as_dataset_case())
                .unwrap_or_else(|e| panic!("extraction failed: {e}"));
        }

        // Full offline replay against committed v1 records verifies request_digest parity and H1 outcome.
        let primary_recs: Vec<EvalRecord> =
            crate::load_jsonl(&root.join("eval/test/v1/cerno-gemini.records.jsonl")).unwrap();
        let jev_recs: Vec<EvalRecord> =
            crate::load_jsonl(&root.join("eval/test/v1/cerno-jev.records.jsonl")).unwrap();
        let jl_recs: Vec<JevLintCaseRecord> =
            crate::load_jsonl(&root.join("eval/test/v1/jev-lint-0.10.0.records.jsonl")).unwrap();
        let man_text =
            std::fs::read_to_string(root.join("eval/calibration/v1/calibration.json")).unwrap();
        let manifest: CalibrationManifest = serde_json::from_str(&man_text).unwrap();
        let report = compare_frozen_test(&CompareTestInputs {
            cases: &cases,
            cerno_primary_recs: &primary_recs,
            cerno_jev_recs: &jev_recs,
            jev_lint_recs: &jl_recs,
            manifest: &manifest,
            primary_model: &ModelPin::try_new(PREREGISTERED_PRIMARY_MODEL).unwrap(),
            jev_model: &ModelPin::try_new(PREREGISTERED_JEV_MODEL).unwrap(),
            jev_recal_cutoff_ppm: 890_001,
            resamples: BOOTSTRAP_RESAMPLES,
        })
        .expect("committed frozen test records must verify request_digest parity");
        assert!(report.h1_outcome.preregistered_protocol_met);
        assert!(!report.h1_outcome.h1_passed);
        assert!(!report.h1_outcome.claim_superiority_allowed);
    }
}

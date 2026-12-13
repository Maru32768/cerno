use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use cerno_kernel::authority::PermittedRequest;
use cerno_kernel::gate::{Cause, DefectCause, TransientCause, UnjudgeableReason};
use cerno_kernel::primitives::{Score, ScoreRange};
use serde::Deserialize;
use serde_json::value::RawValue;
use ureq::Agent;
use ureq::config::Config;
use ureq::http::Uri;

use crate::backend::{BackendCallError, RawBatchObservation, RawObservation};

pub(crate) fn build_agent(timeout: Duration, disable_proxy: bool) -> Agent {
    let mut builder = Config::builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout));
    if disable_proxy {
        builder = builder.proxy(None);
    }
    builder.build().new_agent()
}

pub(crate) fn remaining_timeout(deadline: Instant) -> Result<Duration, Cause> {
    let now = Instant::now();
    match deadline.checked_duration_since(now) {
        Some(d) if !d.is_zero() => Ok(d),
        _ => Err(Cause::Transient(TransientCause::DeadlineExceeded)),
    }
}

/// Strictly validates an HTTP loopback URI using `http::Uri`, rejecting userinfo (`@`),
/// non-loopback hosts, missing ports, and non-HTTP schemes.
pub(crate) fn is_loopback_http_url(url: &str) -> bool {
    let Ok(uri) = url.parse::<Uri>() else {
        return false;
    };
    if uri.scheme_str() != Some("http") {
        return false;
    }
    let Some(authority) = uri.authority() else {
        return false;
    };
    if authority.as_str().contains('@') {
        return false;
    }
    if authority.port_u16().is_none() {
        return false;
    }
    matches!(
        authority.host(),
        "127.0.0.1" | "[::1]" | "::1" | "localhost"
    )
}

#[derive(Deserialize)]
struct RequestEnvelope {
    model: String,
    questions: BTreeMap<String, Box<RawValue>>,
}

fn is_valid_wire_question_id(qid: &str) -> bool {
    (1..=64).contains(&qid.len())
        && qid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Verifies that the JSON payload's `model` matches the authorized `ModelGrant` and extracts
/// the exact set of requested question IDs before any bytes leave the process.
pub(crate) fn validate_request_envelope(
    request: &PermittedRequest,
) -> Result<BTreeSet<String>, Cause> {
    let parsed: RequestEnvelope = serde_json::from_slice(request.body())
        .map_err(|_| Cause::Defect(DefectCause::InvariantBroken))?;
    if parsed.model != request.grant().model().as_str() || parsed.questions.is_empty() {
        return Err(Cause::Defect(DefectCause::InvariantBroken));
    }
    let mut qids = BTreeSet::new();
    for k in parsed.questions.into_keys() {
        // Gemini Decisions API strictly enforces `1..=64` chars matching `[A-Za-z0-9_-]+`.
        if !is_valid_wire_question_id(&k) {
            return Err(Cause::Defect(DefectCause::InvariantBroken));
        }
        qids.insert(k);
    }
    Ok(qids)
}

#[derive(Deserialize)]
struct ErrorCodeEnvelope {
    #[serde(default)]
    code: Option<Box<RawValue>>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    error: Option<InnerErrorCode>,
}

#[derive(Deserialize)]
struct InnerErrorCode {
    #[serde(default)]
    code: Option<Box<RawValue>>,
    #[serde(default)]
    status: Option<String>,
}

fn is_safety_code_token(raw: &str) -> bool {
    let trimmed = raw.trim().trim_matches('"').to_ascii_lowercase();
    matches!(
        trimmed.as_str(),
        "safety" | "prohibited_content" | "blocklist" | "content_blocked" | "image_safety"
    )
}

fn body_has_structured_safety_block(body: &str) -> bool {
    let Ok(env) = serde_json::from_str::<ErrorCodeEnvelope>(body) else {
        return false;
    };
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(c) = &env.code {
        candidates.push(c.get());
    }
    if let Some(s) = &env.status {
        candidates.push(s.as_str());
    }
    if let Some(inner) = &env.error {
        if let Some(c) = &inner.code {
            candidates.push(c.get());
        }
        if let Some(s) = &inner.status {
            candidates.push(s.as_str());
        }
    }
    candidates.into_iter().any(is_safety_code_token)
}

pub(crate) fn classify_non_2xx_before_body(
    status: u16,
    request: PermittedRequest,
) -> Result<PermittedRequest, BackendCallError> {
    match status {
        401 | 403 => Err(BackendCallError::Terminal {
            cause: Cause::Transient(TransientCause::AuthRejected),
        }),
        429 => Err(BackendCallError::Retryable {
            cause: Cause::Transient(TransientCause::RateLimited),
            request,
        }),
        408 | 500..=599 => Err(BackendCallError::Retryable {
            cause: Cause::Transient(TransientCause::Unreachable),
            request,
        }),
        400 | 422 => Ok(request),
        _ => Err(BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::RequestRejected),
        }),
    }
}

pub(crate) fn execute_json_post(
    endpoint: &str,
    auth_header: Option<(&str, &str)>,
    request: PermittedRequest,
    deadline: Instant,
) -> Result<(BTreeSet<String>, String), BackendCallError> {
    let expected_qids = match validate_request_envelope(&request) {
        Ok(q) => q,
        Err(cause) => return Err(BackendCallError::Terminal { cause }),
    };

    let timeout = match remaining_timeout(deadline) {
        Ok(d) => d,
        Err(cause) => return Err(BackendCallError::Terminal { cause }),
    };

    let disable_proxy = is_loopback_http_url(endpoint);
    let agent = build_agent(timeout, disable_proxy);
    let mut req_builder = agent
        .post(endpoint)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json");
    if let Some((name, val)) = auth_header {
        req_builder = req_builder.header(name, val);
    }

    let response = match req_builder.send(request.body()) {
        Ok(r) => r,
        Err(ureq::Error::Timeout(_)) => {
            return Err(BackendCallError::Terminal {
                cause: Cause::Transient(TransientCause::DeadlineExceeded),
            });
        }
        Err(_) => {
            if Instant::now() >= deadline {
                return Err(BackendCallError::Terminal {
                    cause: Cause::Transient(TransientCause::DeadlineExceeded),
                });
            }
            return Err(BackendCallError::Retryable {
                cause: Cause::Transient(TransientCause::Unreachable),
                request,
            });
        }
    };

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        // Classify 401/403/429/5xx/3xx strictly from HTTP status before reading the body so
        // body-read I/O failures can never turn 401/403 into retryable `Unreachable`.
        let _req = classify_non_2xx_before_body(status, request)?;
        let body_text = response.into_body().read_to_string().unwrap_or_default();
        if body_has_structured_safety_block(&body_text) {
            return Err(BackendCallError::Terminal {
                cause: Cause::Unjudgeable(UnjudgeableReason::ProviderDeclined),
            });
        }
        return Err(BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::RequestRejected),
        });
    }

    let body_text = match response.into_body().read_to_string() {
        Ok(text) => text,
        Err(ureq::Error::Timeout(_)) => {
            return Err(BackendCallError::Terminal {
                cause: Cause::Transient(TransientCause::DeadlineExceeded),
            });
        }
        Err(_) => {
            if Instant::now() >= deadline {
                return Err(BackendCallError::Terminal {
                    cause: Cause::Transient(TransientCause::DeadlineExceeded),
                });
            }
            return Err(BackendCallError::Retryable {
                cause: Cause::Transient(TransientCause::Unreachable),
                request,
            });
        }
    };

    Ok((expected_qids, body_text))
}

#[derive(Deserialize)]
pub(crate) struct RawNoulAnswer {
    #[serde(rename = "type", default)]
    pub(crate) qtype: Option<String>,
    #[serde(default)]
    pub(crate) noul: Option<Box<RawValue>>,
}

pub(crate) fn parse_noul_answers(
    raw_answers: BTreeMap<String, RawNoulAnswer>,
    expected_qids: &BTreeSet<String>,
    score_range: ScoreRange,
    reported_model: Option<String>,
    input_tokens: u32,
) -> Result<RawBatchObservation, BackendCallError> {
    if expected_qids.is_empty() || raw_answers.len() != expected_qids.len() {
        return Err(BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::InvariantBroken),
        });
    }
    let mut answers = BTreeMap::new();
    for qid in expected_qids {
        let Some(ans) = raw_answers.get(qid) else {
            return Err(BackendCallError::Terminal {
                cause: Cause::Defect(DefectCause::InvariantBroken),
            });
        };
        match ans.qtype.as_deref() {
            Some("refusal") => {
                return Err(BackendCallError::Terminal {
                    cause: Cause::Unjudgeable(UnjudgeableReason::ProviderDeclined),
                });
            }
            Some("noul") => {}
            _ => {
                return Err(BackendCallError::Terminal {
                    cause: Cause::Defect(DefectCause::InvariantBroken),
                });
            }
        }
        let Some(raw_val) = &ans.noul else {
            return Err(BackendCallError::Terminal {
                cause: Cause::Defect(DefectCause::InvariantBroken),
            });
        };
        let raw_decimal = raw_val.get().trim().to_string();
        let Ok(score) = Score::parse_decimal_text(&raw_decimal) else {
            return Err(BackendCallError::Terminal {
                cause: Cause::Defect(DefectCause::InvariantBroken),
            });
        };
        if score < score_range.floor() || score > score_range.ceil() {
            return Err(BackendCallError::Terminal {
                cause: Cause::Defect(DefectCause::InvariantBroken),
            });
        }
        answers.insert(qid.clone(), (raw_decimal, score));
    }

    Ok(RawBatchObservation {
        answers,
        reported_model,
        input_tokens,
    })
}

pub(crate) fn into_single_observation(
    batch: RawBatchObservation,
) -> Result<RawObservation, BackendCallError> {
    if batch.answers.len() != 1 {
        return Err(BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::InvariantBroken),
        });
    }
    let Some((_, (raw_decimal, score))) = batch.answers.into_iter().next() else {
        return Err(BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::InvariantBroken),
        });
    };
    Ok(RawObservation {
        raw_decimal,
        score,
        reported_model: batch.reported_model,
        input_tokens: batch.input_tokens,
    })
}

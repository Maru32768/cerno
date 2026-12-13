use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use cerno_kernel::authority::PermittedRequest;
use cerno_kernel::gate::{Cause, DefectCause, TransientCause, UnjudgeableReason};
use cerno_kernel::primitives::Score;
use serde::Deserialize;
use serde_json::value::RawValue;
use ureq::Agent;
use ureq::config::Config;

use crate::backend::{BackendCallError, RawBatchObservation, RawObservation};

pub(crate) fn build_agent(timeout: Duration) -> Agent {
    let config = Config::builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .build();
    config.new_agent()
}

pub(crate) fn remaining_timeout(deadline: Instant) -> Result<Duration, Cause> {
    let now = Instant::now();
    match deadline.checked_duration_since(now) {
        Some(d) if !d.is_zero() => Ok(d),
        _ => Err(Cause::Transient(TransientCause::DeadlineExceeded)),
    }
}

pub(crate) fn is_loopback_http_url(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://[::1]:")
        || url.starts_with("http://localhost:")
}

pub(crate) fn classify_http_error(
    status: u16,
    body_preview: &str,
    request: PermittedRequest,
) -> BackendCallError {
    match status {
        401 | 403 => BackendCallError::Terminal {
            cause: Cause::Transient(TransientCause::AuthRejected),
        },
        429 => BackendCallError::Retryable {
            cause: Cause::Transient(TransientCause::RateLimited),
            request,
        },
        408 | 500..=599 => BackendCallError::Retryable {
            cause: Cause::Transient(TransientCause::Unreachable),
            request,
        },
        400 | 422 => {
            let lower = body_preview.to_ascii_lowercase();
            if lower.contains("safety")
                || lower.contains("prohibited_content")
                || lower.contains("blocklist")
                || lower.contains("content_blocked")
                || lower.contains("image_safety")
            {
                BackendCallError::Terminal {
                    cause: Cause::Unjudgeable(UnjudgeableReason::ProviderDeclined),
                }
            } else {
                BackendCallError::Terminal {
                    cause: Cause::Defect(DefectCause::RequestRejected),
                }
            }
        }
        _ => BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::RequestRejected),
        },
    }
}

pub(crate) fn execute_json_post(
    endpoint: &str,
    auth_header: Option<(&str, &str)>,
    request: PermittedRequest,
    deadline: Instant,
) -> Result<(u16, String), BackendCallError> {
    let timeout = match remaining_timeout(deadline) {
        Ok(d) => d,
        Err(cause) => return Err(BackendCallError::Terminal { cause }),
    };

    let agent = build_agent(timeout);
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
        Err(_) => {
            return Err(BackendCallError::Retryable {
                cause: Cause::Transient(TransientCause::Unreachable),
                request,
            });
        }
    };

    let status = response.status().as_u16();
    let Ok(body_text) = response.into_body().read_to_string() else {
        return Err(BackendCallError::Retryable {
            cause: Cause::Transient(TransientCause::Unreachable),
            request,
        });
    };

    if !(200..300).contains(&status) {
        return Err(classify_http_error(status, &body_text, request));
    }

    Ok((status, body_text))
}

#[derive(Deserialize)]
pub(crate) struct RawNoulAnswer {
    pub(crate) noul: Option<Box<RawValue>>,
}

pub(crate) fn parse_noul_answers(
    raw_answers: BTreeMap<String, RawNoulAnswer>,
    reported_model: Option<String>,
    input_tokens: u32,
) -> Result<RawBatchObservation, BackendCallError> {
    if raw_answers.is_empty() {
        return Err(BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::InvariantBroken),
        });
    }
    let mut answers = BTreeMap::new();
    for (qid, ans) in raw_answers {
        let Some(raw_val) = ans.noul else {
            return Err(BackendCallError::Terminal {
                cause: Cause::Unjudgeable(UnjudgeableReason::ProviderDeclined),
            });
        };
        let raw_decimal = raw_val.get().trim().to_string();
        let Ok(score) = Score::parse_decimal_text(&raw_decimal) else {
            return Err(BackendCallError::Terminal {
                cause: Cause::Defect(DefectCause::InvariantBroken),
            });
        };
        answers.insert(qid, (raw_decimal, score));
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

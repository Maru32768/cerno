use std::collections::BTreeMap;
use std::time::Instant;

use cerno_kernel::authority::{PermittedRequest, ProviderKind};
use cerno_kernel::gate::{Cause, DefectCause};
use cerno_kernel::primitives::{ModelPin, ScoreRange};
use serde::{Deserialize, Serialize};

use crate::backend::http::{
    RawNoulAnswer, execute_json_post, into_single_observation, is_loopback_http_url,
    parse_noul_answers,
};
use crate::backend::secret::Secret;
use crate::backend::{BackendCallError, DecisionBackend, RawBatchObservation, RawObservation};

pub const GEMINI_DECISIONS_ENDPOINT: &str =
    "https://generativelanguage.googleapis.com/v1beta/decisions";

#[derive(Serialize)]
struct GeminiQuestion<'a> {
    #[serde(rename = "type")]
    qtype: &'static str,
    instructions: &'a str,
}

#[derive(Serialize)]
struct GeminiRequest<'a> {
    model: &'a str,
    input: &'a str,
    questions: BTreeMap<&'a str, GeminiQuestion<'a>>,
}

#[derive(Deserialize)]
struct GeminiUsage {
    #[serde(default)]
    total_input_tokens: Option<u32>,
    #[serde(default)]
    total_tokens: Option<u32>,
}

#[derive(Deserialize)]
struct GeminiResponse {
    answers: BTreeMap<String, RawNoulAnswer>,
    #[serde(default)]
    usage: Option<GeminiUsage>,
}

/// Builds a canonical Gemini Decisions API (`POST /v1beta/decisions`) JSON body.
pub fn build_gemini_request_body(
    model: &ModelPin,
    input: &str,
    questions: &BTreeMap<String, String>,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut qmap = BTreeMap::new();
    for (k, v) in questions {
        qmap.insert(
            k.as_str(),
            GeminiQuestion {
                qtype: "noul",
                instructions: v.as_str(),
            },
        );
    }
    let body = GeminiRequest {
        model: model.as_str(),
        input,
        questions: qmap,
    };
    serde_json::to_vec(&body)
}

/// First-class adapter for Google Gemini Decisions API (`gemini-decision-1`).
/// Production construction pins the host to `generativelanguage.googleapis.com` at compile time.
pub struct GeminiDecisionAdapter {
    endpoint: String,
    api_key: Secret,
}

impl GeminiDecisionAdapter {
    pub fn production(api_key: Secret) -> Self {
        Self {
            endpoint: GEMINI_DECISIONS_ENDPOINT.to_string(),
            api_key,
        }
    }

    /// Loopback-only constructor for offline mock-HTTP tests. Rejects any non-loopback endpoint.
    pub fn try_loopback_for_test(endpoint: String, api_key: Secret) -> Option<Self> {
        if !is_loopback_http_url(&endpoint) {
            return None;
        }
        Some(Self { endpoint, api_key })
    }

    pub fn ask_batch(
        &self,
        request: PermittedRequest,
        deadline: Instant,
    ) -> Result<RawBatchObservation, BackendCallError> {
        if request.grant().provider() != ProviderKind::Gemini {
            return Err(BackendCallError::Terminal {
                cause: Cause::Defect(DefectCause::InvariantBroken),
            });
        }
        let (expected_qids, body_text) = execute_json_post(
            &self.endpoint,
            Some(("x-goog-api-key", self.api_key.expose_str())),
            request,
            deadline,
        )?;
        let parsed: GeminiResponse =
            serde_json::from_str(&body_text).map_err(|_| BackendCallError::Terminal {
                cause: Cause::Defect(DefectCause::InvariantBroken),
            })?;
        let input_tokens = parsed
            .usage
            .and_then(|u| u.total_input_tokens.or(u.total_tokens))
            .unwrap_or(0);
        parse_noul_answers(
            parsed.answers,
            &expected_qids,
            ScoreRange::GEMINI_DECISION_1,
            None,
            input_tokens,
        )
    }
}

impl DecisionBackend for GeminiDecisionAdapter {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Gemini
    }

    fn score_range(&self) -> ScoreRange {
        ScoreRange::GEMINI_DECISION_1
    }

    fn ask(
        &self,
        request: PermittedRequest,
        deadline: Instant,
    ) -> Result<RawObservation, BackendCallError> {
        let batch = self.ask_batch(request, deadline)?;
        into_single_observation(batch)
    }
}

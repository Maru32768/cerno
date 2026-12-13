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

pub const TYPESAFE_SYSTEMONE_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";

#[derive(Serialize)]
struct SystemOneQuestion<'a> {
    #[serde(rename = "type")]
    qtype: &'static str,
    instructions: &'a str,
}

#[derive(Serialize)]
struct SystemOneRequest<'a> {
    model: &'a str,
    state: &'a str,
    questions: BTreeMap<&'a str, SystemOneQuestion<'a>>,
}

#[derive(Deserialize)]
struct SystemOneUsage {
    #[serde(default)]
    input_tokens: u32,
}

#[derive(Deserialize)]
struct SystemOneResponse {
    #[serde(default)]
    model: Option<String>,
    answers: BTreeMap<String, RawNoulAnswer>,
    #[serde(default)]
    usage: Option<SystemOneUsage>,
}

/// Builds a canonical System One API (`POST /v1/systemone`) JSON body compatible with
/// TypeSafe Jev, OpenRouter `/api/v1/systemone`, llama.cpp, and Ollama.
pub fn build_systemone_request_body(
    model: &ModelPin,
    state: &str,
    questions: &BTreeMap<String, String>,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut qmap = BTreeMap::new();
    for (k, v) in questions {
        qmap.insert(
            k.as_str(),
            SystemOneQuestion {
                qtype: "noul",
                instructions: v.as_str(),
            },
        );
    }
    let body = SystemOneRequest {
        model: model.as_str(),
        state,
        questions: qmap,
    };
    serde_json::to_vec(&body)
}

/// Unified adapter for the System One API (`POST /v1/systemone`), supporting TypeSafe Jev
/// (compile-time pinned host) and loopback local servers (`llama.cpp` / `Ollama`).
pub struct SystemOneAdapter {
    provider: ProviderKind,
    endpoint: String,
    api_key: Option<Secret>,
}

impl SystemOneAdapter {
    pub fn typesafe(api_key: Secret) -> Self {
        Self {
            provider: ProviderKind::TypeSafe,
            endpoint: TYPESAFE_SYSTEMONE_ENDPOINT.to_string(),
            api_key: Some(api_key),
        }
    }

    pub fn try_local_loopback(endpoint: String) -> Option<Self> {
        if !is_loopback_http_url(&endpoint) {
            return None;
        }
        Some(Self {
            provider: ProviderKind::LocalSystemOne,
            endpoint,
            api_key: None,
        })
    }

    /// Loopback-only constructor for offline mock-HTTP tests against `ProviderKind::TypeSafe`.
    pub fn try_typesafe_loopback_for_test(endpoint: String, api_key: Secret) -> Option<Self> {
        if !is_loopback_http_url(&endpoint) {
            return None;
        }
        Some(Self {
            provider: ProviderKind::TypeSafe,
            endpoint,
            api_key: Some(api_key),
        })
    }

    pub fn ask_batch(
        &self,
        request: PermittedRequest,
        deadline: Instant,
    ) -> Result<RawBatchObservation, BackendCallError> {
        if request.grant().provider() != self.provider {
            return Err(BackendCallError::Terminal {
                cause: Cause::Defect(DefectCause::InvariantBroken),
            });
        }
        let expected_model = request.grant().model().as_str().to_string();
        let bearer = self
            .api_key
            .as_ref()
            .map(|k| format!("Bearer {}", k.expose_str()));
        let auth_header = bearer.as_deref().map(|v| ("Authorization", v));
        let (expected_qids, body_text) =
            execute_json_post(&self.endpoint, auth_header, request, deadline)?;
        let parsed: SystemOneResponse =
            serde_json::from_str(&body_text).map_err(|_| BackendCallError::Terminal {
                cause: Cause::Defect(DefectCause::InvariantBroken),
            })?;
        // Reject silent model drift or missing model pin on TypeSafe responses before scoring.
        match (self.provider, parsed.model.as_deref()) {
            (ProviderKind::TypeSafe, None) => {
                return Err(BackendCallError::Terminal {
                    cause: Cause::Defect(DefectCause::InvariantBroken),
                });
            }
            (_, Some(reported)) if reported != expected_model => {
                return Err(BackendCallError::Terminal {
                    cause: Cause::Defect(DefectCause::InvariantBroken),
                });
            }
            _ => {}
        }
        let input_tokens = parsed.usage.map_or(0, |u| u.input_tokens);
        parse_noul_answers(
            parsed.answers,
            &expected_qids,
            ScoreRange::SYSTEM_ONE,
            parsed.model,
            input_tokens,
        )
    }
}

impl DecisionBackend for SystemOneAdapter {
    fn kind(&self) -> ProviderKind {
        self.provider
    }

    fn score_range(&self) -> ScoreRange {
        ScoreRange::SYSTEM_ONE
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

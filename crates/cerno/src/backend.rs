use std::time::Instant;

use cerno_kernel::authority::{PermittedRequest, ProviderKind};
use cerno_kernel::gate::Cause;
use cerno_kernel::primitives::{Score, ScoreRange};
use thiserror::Error;

/// Raw answer returned by a System 1 backend adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawObservation {
    pub raw_decimal: String,
    pub score: Score,
    pub reported_model: Option<String>,
    pub input_tokens: u32,
}

/// Typed backend failure preserving the non-Clone `PermittedRequest` when a call is retryable.
#[derive(Debug, Error)]
pub enum BackendCallError {
    #[error("transient backend failure")]
    Retryable {
        cause: Cause,
        request: PermittedRequest,
    },
    #[error("non-retryable backend failure")]
    Terminal { cause: Cause },
}

/// Only active Seam in MVP (O4: no speculative cache/store traits).
pub trait DecisionBackend: Send + Sync {
    fn kind(&self) -> ProviderKind;
    fn score_range(&self) -> ScoreRange;
    fn ask(
        &self,
        request: PermittedRequest,
        deadline: Instant,
    ) -> Result<RawObservation, BackendCallError>;
}

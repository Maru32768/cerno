use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::gate::{Cause, TransientCause, UnjudgeableReason};
use crate::primitives::ModelPin;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ProviderKind {
    Gemini,
    TypeSafe,
    OpenRouter,
    LocalSystemOne,
}

/// Separate trust boundary for local loopback models vs external cloud providers (O5).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TrustBoundary {
    LocalLoopback,
    ExternalPaidProvider,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum GrantError {
    #[error("provider {provider:?} cannot use trust boundary {boundary:?}")]
    ProviderBoundaryMismatch {
        provider: ProviderKind,
        boundary: TrustBoundary,
    },
}

/// Explicitly approved `(provider, model, boundary)` tuple declared only in out-of-repo user config.
/// Validates that cloud providers always bind to `ExternalPaidProvider` and local providers to `LocalLoopback`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawModelGrant")]
pub struct ModelGrant {
    provider: ProviderKind,
    model: ModelPin,
    boundary: TrustBoundary,
}

#[derive(Deserialize)]
struct RawModelGrant {
    provider: ProviderKind,
    model: ModelPin,
    boundary: TrustBoundary,
}

impl ModelGrant {
    pub fn try_new(
        provider: ProviderKind,
        model: ModelPin,
        boundary: TrustBoundary,
    ) -> Result<Self, GrantError> {
        let valid = match (provider, boundary) {
            (ProviderKind::LocalSystemOne, TrustBoundary::LocalLoopback)
            | (
                ProviderKind::Gemini | ProviderKind::TypeSafe | ProviderKind::OpenRouter,
                TrustBoundary::ExternalPaidProvider,
            ) => true,
            (ProviderKind::LocalSystemOne, TrustBoundary::ExternalPaidProvider)
            | (
                ProviderKind::Gemini | ProviderKind::TypeSafe | ProviderKind::OpenRouter,
                TrustBoundary::LocalLoopback,
            ) => false,
        };
        if !valid {
            return Err(GrantError::ProviderBoundaryMismatch { provider, boundary });
        }
        Ok(Self {
            provider,
            model,
            boundary,
        })
    }

    pub const fn provider(&self) -> ProviderKind {
        self.provider
    }

    pub fn model(&self) -> &ModelPin {
        &self.model
    }

    pub const fn boundary(&self) -> TrustBoundary {
        self.boundary
    }
}

impl TryFrom<RawModelGrant> for ModelGrant {
    type Error = GrantError;

    fn try_from(raw: RawModelGrant) -> Result<Self, Self::Error> {
        Self::try_new(raw.provider, raw.model, raw.boundary)
    }
}

/// Out-of-repo trust authority. Defaults to completely offline (`egress_enabled = false`, empty grants).
/// Repo config and CLI flags can ONLY narrow `Authority` via `narrowed_by`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Authority {
    egress_enabled: bool,
    allow_local_models: bool,
    allowed_models: BTreeSet<ModelGrant>,
    max_requests: u32,
    max_micro_usd: u64,
    max_input_bytes: usize,
}

/// Repo- or CLI-supplied narrowing constraints. Never widens any permission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restrictions {
    pub force_offline: bool,
    pub disable_local_models: bool,
    pub max_requests: Option<u32>,
    pub max_micro_usd: Option<u64>,
    pub max_input_bytes: Option<usize>,
}

/// Per-run budget accumulator mutated strictly inside `Authority::permit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BudgetState {
    pub used_requests: u32,
    pub used_micro_usd: u64,
}

impl BudgetState {
    pub const fn new() -> Self {
        Self {
            used_requests: 0,
            used_micro_usd: 0,
        }
    }
}

impl Default for BudgetState {
    fn default() -> Self {
        Self::new()
    }
}

/// Non-Clone proof token constructible ONLY by `Authority::permit`.
/// Transport adapters accept only `PermittedRequest`, making uninspected egress unrepresentable.
#[derive(Debug)]
pub struct PermittedRequest {
    grant: ModelGrant,
    body: Vec<u8>,
    estimated_micro_usd: u64,
}

impl PermittedRequest {
    pub fn grant(&self) -> &ModelGrant {
        &self.grant
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub const fn estimated_micro_usd(&self) -> u64 {
        self.estimated_micro_usd
    }
}

/// Provenance check proving a repo's identity was established via out-of-repo user trust
/// (e.g. canonical local workspace root containment + remote/OID corroboration, never raw remote URL alone).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRepoTrust {
    pub repo_label: String,
    pub local_path_verified: bool,
    pub remote_corroborated: bool,
}

impl Authority {
    /// Safe offline default (O5): zero egress, zero grants.
    pub fn offline_default() -> Self {
        Self {
            egress_enabled: false,
            allow_local_models: false,
            allowed_models: BTreeSet::new(),
            max_requests: 0,
            max_micro_usd: 0,
            max_input_bytes: 0,
        }
    }

    /// Constructs an out-of-repo user authority. External egress is enabled ONLY when
    /// `repo_trust.local_path_verified` is true (raw remote URL self-assertion alone is rejected).
    pub fn from_user_grant(
        repo_trust: &VerifiedRepoTrust,
        enable_external_egress: bool,
        allow_local_models: bool,
        allowed_models: BTreeSet<ModelGrant>,
        max_requests: u32,
        max_micro_usd: u64,
        max_input_bytes: usize,
    ) -> Self {
        let egress_enabled = enable_external_egress && repo_trust.local_path_verified;
        Self {
            egress_enabled,
            allow_local_models,
            allowed_models,
            max_requests,
            max_micro_usd,
            max_input_bytes,
        }
    }

    /// Monotonically narrows permissions and ceilings. Repo config and CLI flags pass through here.
    #[must_use]
    pub fn narrowed_by(mut self, r: &Restrictions) -> Self {
        if r.force_offline {
            self.egress_enabled = false;
        }
        if r.disable_local_models {
            self.allow_local_models = false;
        }
        if let Some(cap) = r.max_requests {
            self.max_requests = self.max_requests.min(cap);
        }
        if let Some(cap) = r.max_micro_usd {
            self.max_micro_usd = self.max_micro_usd.min(cap);
        }
        if let Some(cap) = r.max_input_bytes {
            self.max_input_bytes = self.max_input_bytes.min(cap);
        }
        self
    }

    pub const fn egress_enabled(&self) -> bool {
        self.egress_enabled
    }

    pub const fn allow_local_models(&self) -> bool {
        self.allow_local_models
    }

    pub const fn max_requests(&self) -> u32 {
        self.max_requests
    }

    pub const fn max_micro_usd(&self) -> u64 {
        self.max_micro_usd
    }

    pub const fn max_input_bytes(&self) -> usize {
        self.max_input_bytes
    }

    /// Pure egress & budget gate. Returns a non-Clone `PermittedRequest` only when all checks pass.
    pub fn permit(
        &self,
        grant: &ModelGrant,
        body: Vec<u8>,
        path_denied: bool,
        contains_secret: bool,
        estimated_micro_usd: u64,
        budget: &mut BudgetState,
    ) -> Result<PermittedRequest, Cause> {
        // Deny-glob and secret protection hold unconditionally for external providers (O5 / ADR-0004).
        if grant.boundary == TrustBoundary::ExternalPaidProvider {
            if path_denied {
                return Err(Cause::Unjudgeable(UnjudgeableReason::DenyGlob));
            }
            if contains_secret {
                return Err(Cause::Unjudgeable(UnjudgeableReason::SecretSuspected));
            }
        }

        match grant.boundary {
            TrustBoundary::ExternalPaidProvider => {
                if !self.egress_enabled {
                    return Err(Cause::Transient(TransientCause::Offline));
                }
            }
            TrustBoundary::LocalLoopback => {
                if !self.allow_local_models {
                    return Err(Cause::Transient(TransientCause::Offline));
                }
            }
        }

        if !self.allowed_models.contains(grant) {
            return Err(Cause::Transient(TransientCause::Offline));
        }

        if body.len() > self.max_input_bytes {
            return Err(Cause::Unjudgeable(UnjudgeableReason::ContextExceeded));
        }

        let next_reqs = budget
            .used_requests
            .checked_add(1)
            .ok_or(Cause::Transient(TransientCause::BudgetExhausted))?;
        let next_cost = budget
            .used_micro_usd
            .checked_add(estimated_micro_usd)
            .ok_or(Cause::Transient(TransientCause::BudgetExhausted))?;

        if next_reqs > self.max_requests || next_cost > self.max_micro_usd {
            return Err(Cause::Transient(TransientCause::BudgetExhausted));
        }

        budget.used_requests = next_reqs;
        budget.used_micro_usd = next_cost;

        Ok(PermittedRequest {
            grant: grant.clone(),
            body,
            estimated_micro_usd,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sample_external_grant() -> ModelGrant {
        ModelGrant::try_new(
            ProviderKind::Gemini,
            ModelPin::try_new("gemini-decision-1").unwrap(),
            TrustBoundary::ExternalPaidProvider,
        )
        .unwrap()
    }

    #[test]
    fn cloud_provider_cannot_bind_to_local_loopback_boundary() {
        let err = ModelGrant::try_new(
            ProviderKind::Gemini,
            ModelPin::try_new("gemini-decision-1").unwrap(),
            TrustBoundary::LocalLoopback,
        )
        .unwrap_err();
        assert!(matches!(err, GrantError::ProviderBoundaryMismatch { .. }));

        let bad_json =
            r#"{"provider":"Gemini","model":"gemini-decision-1","boundary":"LocalLoopback"}"#;
        assert!(serde_json::from_str::<ModelGrant>(bad_json).is_err());
    }

    #[test]
    fn offline_default_blocks_all_egress() {
        let auth = Authority::offline_default();
        let mut budget = BudgetState::new();
        let res = auth.permit(
            &sample_external_grant(),
            alloc::vec![1, 2, 3],
            false,
            false,
            10,
            &mut budget,
        );
        assert_eq!(res.unwrap_err(), Cause::Transient(TransientCause::Offline));
    }

    #[test]
    fn remote_url_alone_without_local_path_verification_never_enables_egress() {
        let trust = VerifiedRepoTrust {
            repo_label: "spoofed".into(),
            local_path_verified: false,
            remote_corroborated: true,
        };
        let mut grants = BTreeSet::new();
        grants.insert(sample_external_grant());
        let auth = Authority::from_user_grant(&trust, true, false, grants, 100, 50_000, 8192);
        assert!(!auth.egress_enabled());
    }

    #[test]
    fn secret_and_deny_glob_always_block_external_egress_even_when_authorized() {
        let trust = VerifiedRepoTrust {
            repo_label: "Maru32768/cerno".into(),
            local_path_verified: true,
            remote_corroborated: true,
        };
        let mut grants = BTreeSet::new();
        grants.insert(sample_external_grant());
        let auth = Authority::from_user_grant(&trust, true, false, grants, 100, 50_000, 8192);
        let mut budget = BudgetState::new();
        let res = auth.permit(
            &sample_external_grant(),
            alloc::vec![1, 2, 3],
            false,
            true,
            10,
            &mut budget,
        );
        assert_eq!(
            res.unwrap_err(),
            Cause::Unjudgeable(UnjudgeableReason::SecretSuspected)
        );
        let res_deny = auth.permit(
            &sample_external_grant(),
            alloc::vec![1, 2, 3],
            true,
            false,
            10,
            &mut budget,
        );
        assert_eq!(
            res_deny.unwrap_err(),
            Cause::Unjudgeable(UnjudgeableReason::DenyGlob)
        );
        assert_eq!(budget.used_requests, 0);
    }

    proptest! {
        #[test]
        fn narrowed_by_never_widens_authority(
            init_reqs in 0u32..1000,
            init_usd in 0u64..1_000_000,
            init_bytes in 0usize..65536,
            r_reqs in prop::option::of(0u32..2000),
            r_usd in prop::option::of(0u64..2_000_000),
            r_bytes in prop::option::of(0usize..131072),
            force_offline in any::<bool>(),
            disable_local in any::<bool>(),
        ) {
            let trust = VerifiedRepoTrust {
                repo_label: "personal".into(),
                local_path_verified: true,
                remote_corroborated: true,
            };
            let base = Authority::from_user_grant(
                &trust, true, true, BTreeSet::new(), init_reqs, init_usd, init_bytes
            );
            let narrowed = base.clone().narrowed_by(&Restrictions {
                force_offline,
                disable_local_models: disable_local,
                max_requests: r_reqs,
                max_micro_usd: r_usd,
                max_input_bytes: r_bytes,
            });
            prop_assert!(narrowed.max_requests() <= base.max_requests());
            prop_assert!(narrowed.max_micro_usd() <= base.max_micro_usd());
            prop_assert!(narrowed.max_input_bytes() <= base.max_input_bytes());
            if force_offline {
                prop_assert!(!narrowed.egress_enabled());
            }
            if disable_local {
                prop_assert!(!narrowed.allow_local_models());
            }
        }
    }
}

use serde::{Deserialize, Serialize};

/// Exhaustive compile-time safe stderr diagnostic codes.
/// Prevents untrusted source code or provider error bodies from entering stderr, where `jigu`
/// inspects the last 20 lines with regexes for `ENV_BLOCKED` classification.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DiagCode {
    ConfigInvalid,
    CalibrationBandInvalid,
    OfflineModeActive,
    ProviderTransportFailed,
    ProviderRateLimited,
    ProviderCredentialsRejected,
    BudgetLimitReached,
    DeadlineReached,
    AutomationCappedOnRule,
    InternalDefect,
    InternalPanic,
}

impl DiagCode {
    pub const ALL: [Self; 11] = [
        Self::ConfigInvalid,
        Self::CalibrationBandInvalid,
        Self::OfflineModeActive,
        Self::ProviderTransportFailed,
        Self::ProviderRateLimited,
        Self::ProviderCredentialsRejected,
        Self::BudgetLimitReached,
        Self::DeadlineReached,
        Self::AutomationCappedOnRule,
        Self::InternalDefect,
        Self::InternalPanic,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::ConfigInvalid => "E200",
            Self::CalibrationBandInvalid => "E201",
            Self::OfflineModeActive => "E300",
            Self::ProviderTransportFailed => "E301",
            Self::ProviderRateLimited => "E302",
            Self::ProviderCredentialsRejected => "E303",
            Self::BudgetLimitReached => "E304",
            Self::DeadlineReached => "E305",
            Self::AutomationCappedOnRule => "W100",
            Self::InternalDefect => "E400",
            Self::InternalPanic => "E401",
        }
    }

    pub const fn as_static_str(self) -> &'static str {
        match self {
            Self::ConfigInvalid => "cerno[E200]: invalid configuration or arguments",
            Self::CalibrationBandInvalid => "cerno[E201]: invalid calibration threshold band",
            Self::OfflineModeActive => "cerno[E300]: offline mode active; external egress skipped",
            Self::ProviderTransportFailed => "cerno[E301]: decision provider request failed",
            Self::ProviderRateLimited => "cerno[E302]: decision provider rate limit reached",
            Self::ProviderCredentialsRejected => {
                "cerno[E303]: decision provider rejected credentials"
            }
            Self::BudgetLimitReached => "cerno[E304]: execution budget limit reached",
            Self::DeadlineReached => "cerno[E305]: execution deadline reached",
            Self::AutomationCappedOnRule => {
                "cerno[W100]: upper threshold exceeds model ceiling; capped at escalate"
            }
            Self::InternalDefect => "cerno[E400]: internal invariant violation",
            Self::InternalPanic => "cerno[E401]: internal panic captured",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mirrors `jigu`'s `ENV_BLOCKED` stderr regex patterns so no `DiagCode` can accidentally
    /// trigger false environment-block classification.
    #[test]
    fn no_diag_code_matches_jigu_env_blocked_patterns() {
        let forbidden_substrings = [
            "econnrefused",
            "eaddrinuse",
            "etimedout",
            "enotfound",
            "eai_again",
            "cannot connect to the docker daemon",
            "docker daemon is not running",
            "not recognized as an internal or external command",
            "command not found",
            "env_blocked:",
            "auth expired",
            "authentication expired",
            "token expired",
        ];

        for code in DiagCode::ALL {
            let lower = code.as_static_str().to_ascii_lowercase();
            for pat in forbidden_substrings {
                assert!(
                    !lower.contains(pat),
                    "DiagCode::{code:?} matched forbidden jigu pattern '{pat}': '{lower}'"
                );
            }
        }
    }
}

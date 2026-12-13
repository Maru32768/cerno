use alloc::string::{String, ToString};
use core::fmt;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const SCORE_MAX_PPM: u32 = 1_000_000;

/// Probability score normalized to exact parts-per-million (`0..=1_000_000`).
/// Parsed directly from decimal text to eliminate `f64` NaN and cross-platform rounding drift.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct Score(u32);

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ScoreError {
    #[error("score ppm {0} exceeds maximum 1_000_000")]
    OutOfRange(u32),
    #[error("invalid decimal probability syntax")]
    InvalidDecimal,
    #[error("decimal probability outside [0, 1]")]
    DecimalOutOfUnitInterval,
}

impl Score {
    pub const ZERO: Self = Self(0);
    pub const ONE: Self = Self(SCORE_MAX_PPM);

    pub const fn try_from_ppm(ppm: u32) -> Result<Self, ScoreError> {
        if ppm <= SCORE_MAX_PPM {
            Ok(Self(ppm))
        } else {
            Err(ScoreError::OutOfRange(ppm))
        }
    }

    pub const fn ppm(self) -> u32 {
        self.0
    }

    /// Parses decimal text (including scientific notation such as `1e-5`) into exact ppm
    /// using round-half-to-even without touching floating-point arithmetic.
    pub fn parse_decimal_text(raw: &str) -> Result<Self, ScoreError> {
        let s = raw.trim();
        if s.is_empty() || s.starts_with('-') {
            return Err(if s.starts_with('-') {
                ScoreError::DecimalOutOfUnitInterval
            } else {
                ScoreError::InvalidDecimal
            });
        }
        let s = s.strip_prefix('+').unwrap_or(s);

        let (mantissa, exp) = match s.find(['e', 'E']) {
            Some(idx) => {
                let (m, e_part) = s.split_at(idx);
                let e_str = &e_part[1..];
                let e_val: i32 = e_str.parse().map_err(|_| ScoreError::InvalidDecimal)?;
                (m, e_val)
            }
            None => (s, 0),
        };

        let mut digits = alloc::vec::Vec::new();
        let mut frac_len: i32 = 0;
        let mut seen_dot = false;
        let mut seen_digit = false;

        for b in mantissa.bytes() {
            match b {
                b'0'..=b'9' => {
                    seen_digit = true;
                    digits.push(b - b'0');
                    if seen_dot {
                        frac_len = frac_len.checked_add(1).ok_or(ScoreError::InvalidDecimal)?;
                    }
                }
                b'.' if !seen_dot => {
                    seen_dot = true;
                }
                _ => return Err(ScoreError::InvalidDecimal),
            }
        }
        if !seen_digit {
            return Err(ScoreError::InvalidDecimal);
        }

        // Value is `digits * 10^(exp - frac_len)`.
        // In ppm, value is `digits * 10^(exp - frac_len + 6)`.
        let shift = exp
            .checked_sub(frac_len)
            .and_then(|v| v.checked_add(6))
            .ok_or(ScoreError::InvalidDecimal)?;

        let first_nz = digits.iter().position(|&d| d != 0);
        let Some(first_nz) = first_nz else {
            return Ok(Self::ZERO);
        };
        let sig = &digits[first_nz..];

        let total_int_digits: i64 =
            i64::try_from(sig.len()).map_err(|_| ScoreError::InvalidDecimal)? + i64::from(shift);

        // Any value >= 10_000_000 ppm (> 1.0) is immediately out of range.
        if total_int_digits > 7 {
            return Err(ScoreError::DecimalOutOfUnitInterval);
        }
        if total_int_digits < 0 {
            return Ok(Self::ZERO);
        }

        let int_count =
            usize::try_from(total_int_digits).map_err(|_| ScoreError::InvalidDecimal)?;

        let mut ppm: u64 = 0;
        for i in 0..int_count {
            let d = sig.get(i).copied().unwrap_or(0);
            ppm = ppm * 10 + u64::from(d);
        }

        // Fractional remainder digits start at index `int_count` within `sig`.
        let rem = if int_count < sig.len() {
            &sig[int_count..]
        } else {
            &[]
        };

        let round_up = match rem.first().copied() {
            None => false,
            Some(first_rem) if first_rem > 5 => true,
            Some(first_rem) if first_rem < 5 => false,
            Some(_) => {
                let has_tail = rem[1..].iter().any(|&d| d != 0);
                has_tail || (ppm % 2 == 1)
            }
        };

        // Check exact > 1.0 before rounding down (e.g. `1.0000001` is outside [0, 1]).
        let has_nonzero_rem = rem.iter().any(|&d| d != 0);
        if ppm > u64::from(SCORE_MAX_PPM) || (ppm == u64::from(SCORE_MAX_PPM) && has_nonzero_rem) {
            return Err(ScoreError::DecimalOutOfUnitInterval);
        }

        if round_up {
            ppm += 1;
        }
        let ppm_u32 = u32::try_from(ppm).map_err(|_| ScoreError::DecimalOutOfUnitInterval)?;
        Self::try_from_ppm(ppm_u32).map_err(|_| ScoreError::DecimalOutOfUnitInterval)
    }
}

impl TryFrom<u32> for Score {
    type Error = ScoreError;
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::try_from_ppm(value)
    }
}

impl From<Score> for u32 {
    fn from(value: Score) -> Self {
        value.0
    }
}

/// Non-negative ppm delta used for wobble margins (distinct from probability `Score`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct PpmDelta(u32);

impl PpmDelta {
    pub const ZERO: Self = Self(0);

    pub const fn try_new(ppm: u32) -> Result<Self, ScoreError> {
        if ppm <= SCORE_MAX_PPM {
            Ok(Self(ppm))
        } else {
            Err(ScoreError::OutOfRange(ppm))
        }
    }

    pub const fn ppm(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for PpmDelta {
    type Error = ScoreError;
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<PpmDelta> for u32 {
    fn from(value: PpmDelta) -> Self {
        value.0
    }
}

/// Reachable output range of a Decision backend (e.g., Gemini clamps yes/no to `[0.01, 0.99]`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawScoreRange")]
pub struct ScoreRange {
    floor: Score,
    ceil: Score,
}

#[derive(Deserialize)]
struct RawScoreRange {
    floor: Score,
    ceil: Score,
}

impl TryFrom<RawScoreRange> for ScoreRange {
    type Error = RangeError;

    fn try_from(raw: RawScoreRange) -> Result<Self, Self::Error> {
        Self::try_new(raw.floor, raw.ceil)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum RangeError {
    #[error("score range floor {floor} must be strictly less than ceil {ceil}")]
    Degenerate { floor: u32, ceil: u32 },
}

impl ScoreRange {
    pub const GEMINI_DECISION_1: Self = Self {
        floor: Score(10_000),
        ceil: Score(990_000),
    };

    pub const SYSTEM_ONE: Self = Self {
        floor: Score::ZERO,
        ceil: Score::ONE,
    };

    pub const fn try_new(floor: Score, ceil: Score) -> Result<Self, RangeError> {
        if floor.ppm() < ceil.ppm() {
            Ok(Self { floor, ceil })
        } else {
            Err(RangeError::Degenerate {
                floor: floor.ppm(),
                ceil: ceil.ppm(),
            })
        }
    }

    pub const fn floor(self) -> Score {
        self.floor
    }

    pub const fn ceil(self) -> Score {
        self.ceil
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum DigestError {
    #[error("digest hex string must be exactly 64 ASCII hex characters")]
    InvalidHex,
}

/// 256-bit BLAKE3 digest computed with explicit length-prefixed framing to prevent field-boundary collisions.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Digest256([u8; 32]);

impl Digest256 {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Computes a domain-separated, length-prefixed BLAKE3 digest over an ordered slice of parts.
    pub fn from_parts(domain: &str, parts: &[&[u8]]) -> Self {
        let mut hasher = blake3::Hasher::new();
        let domain_bytes = domain.as_bytes();
        let domain_len = u64::try_from(domain_bytes.len()).unwrap_or(u64::MAX);
        hasher.update(&domain_len.to_le_bytes());
        hasher.update(domain_bytes);
        for part in parts {
            let len = u64::try_from(part.len()).unwrap_or(u64::MAX);
            hasher.update(&len.to_le_bytes());
            hasher.update(part);
        }
        Self(*hasher.finalize().as_bytes())
    }

    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for &b in &self.0 {
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 0x0f)] as char);
        }
        out
    }

    pub fn from_hex(raw: &str) -> Result<Self, DigestError> {
        let s = raw.trim();
        let bytes = s.as_bytes();
        if bytes.len() != 64 {
            return Err(DigestError::InvalidHex);
        }
        let hex_nibble = |b: u8| -> Result<u8, DigestError> {
            match b {
                b'0'..=b'9' => Ok(b - b'0'),
                b'a'..=b'f' => Ok(b - b'a' + 10),
                b'A'..=b'F' => Ok(b - b'A' + 10),
                _ => Err(DigestError::InvalidHex),
            }
        };
        let mut out = [0u8; 32];
        for i in 0..32 {
            let hi = hex_nibble(bytes[i * 2])?;
            let lo = hex_nibble(bytes[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
        }
        Ok(Self(out))
    }
}

/// Normalized repository-relative path: `/`-separated, no leading `/`, no `..`, no empty segments, no NUL.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RepoRelPath(String);

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum PathError {
    #[error("repository path must not be empty")]
    Empty,
    #[error("repository path must be relative and use '/' separators without '..' or NUL")]
    InvalidPath,
}

impl RepoRelPath {
    pub fn try_new(raw: impl Into<String>) -> Result<Self, PathError> {
        let s = raw.into();
        if s.is_empty() {
            return Err(PathError::Empty);
        }
        if s.starts_with('/') || s.ends_with('/') || s.contains('\\') || s.contains('\0') {
            return Err(PathError::InvalidPath);
        }
        // Reject Windows drive-letter prefixes (e.g. `C:/foo`) while allowing Unix filenames containing `:`.
        if matches!(s.as_bytes(), [b'A'..=b'Z' | b'a'..=b'z', b':', ..]) {
            return Err(PathError::InvalidPath);
        }
        for seg in s.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(PathError::InvalidPath);
            }
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RepoRelPath {
    type Error = PathError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<RepoRelPath> for String {
    fn from(value: RepoRelPath) -> Self {
        value.0
    }
}

/// Version-pinned model identifier. Rejects moving aliases (`*-latest`, `*-preview`, `~*`) and `:free`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ModelPin(String);

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ModelPinError {
    #[error("model identifier must not be empty or contain whitespace")]
    InvalidSyntax,
    #[error("moving model alias is forbidden; pin an explicit model version")]
    MovingAliasForbidden,
    #[error("free-tier ':free' model identifier is forbidden for code analysis")]
    FreeTierForbidden,
}

impl ModelPin {
    pub fn try_new(raw: impl Into<String>) -> Result<Self, ModelPinError> {
        let s = raw.into();
        if s.is_empty()
            || s.bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(ModelPinError::InvalidSyntax);
        }
        let lower = s.to_ascii_lowercase();
        if lower.ends_with(":free") {
            return Err(ModelPinError::FreeTierForbidden);
        }
        if lower.starts_with('~')
            || lower.ends_with("-latest")
            || lower.ends_with("/latest")
            || lower.ends_with("-preview")
        {
            return Err(ModelPinError::MovingAliasForbidden);
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ModelPin {
    type Error = ModelPinError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<ModelPin> for String {
    fn from(value: ModelPin) -> Self {
        value.0
    }
}

/// Stable, opaque rule identifier (never embeds rule revision or calibration version).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RuleId(String);

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum RuleIdError {
    #[error("rule id must be non-empty ASCII lowercase [a-z0-9/_-]")]
    InvalidRuleId,
}

impl RuleId {
    pub fn try_new(raw: impl Into<String>) -> Result<Self, RuleIdError> {
        let s = raw.into();
        if s.is_empty()
            || !s
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_'))
        {
            return Err(RuleIdError::InvalidRuleId);
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RuleId {
    type Error = RuleIdError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<RuleId> for String {
    fn from(value: RuleId) -> Self {
        value.0
    }
}

impl fmt::Display for RuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Normalizes CRLF and lone CR line endings to LF so fingerprints match across Windows/macOS/Linux.
pub fn normalize_newlines_lf(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

pub fn normalize_rule_id_for_display(id: &RuleId) -> String {
    id.as_str().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn parse_decimal_text_handles_edges_and_half_to_even() {
        assert_eq!(Score::parse_decimal_text("0").unwrap().ppm(), 0);
        assert_eq!(Score::parse_decimal_text("1").unwrap().ppm(), 1_000_000);
        assert_eq!(
            Score::parse_decimal_text("1.000000").unwrap().ppm(),
            1_000_000
        );
        assert_eq!(Score::parse_decimal_text("0.99").unwrap().ppm(), 990_000);
        assert_eq!(Score::parse_decimal_text("0.01").unwrap().ppm(), 10_000);
        assert_eq!(Score::parse_decimal_text("1e-5").unwrap().ppm(), 10);
        assert_eq!(Score::parse_decimal_text("1E-7").unwrap().ppm(), 0);
        // Round half to even at the 7th decimal place:
        assert_eq!(Score::parse_decimal_text("0.0000005").unwrap().ppm(), 0);
        assert_eq!(Score::parse_decimal_text("0.0000015").unwrap().ppm(), 2);
        assert_eq!(Score::parse_decimal_text("0.0000025").unwrap().ppm(), 2);
        assert_eq!(Score::parse_decimal_text("0.00000251").unwrap().ppm(), 3);
        // Out of [0, 1] rejected:
        assert!(Score::parse_decimal_text("-0.01").is_err());
        assert!(Score::parse_decimal_text("1.0000001").is_err());
        assert!(Score::parse_decimal_text("NaN").is_err());
        assert!(Score::parse_decimal_text("inf").is_err());
    }

    #[test]
    fn repo_rel_path_allows_unix_colon_but_rejects_drive_prefix() {
        assert!(RepoRelPath::try_new("src/a:b.ts").is_ok());
        assert!(RepoRelPath::try_new("C:/src/lib.rs").is_err());
        assert!(RepoRelPath::try_new("c:foo.rs").is_err());
        assert!(RepoRelPath::try_new("../escape.rs").is_err());
    }

    #[test]
    fn model_pin_rejects_aliases_and_free_tier() {
        assert!(ModelPin::try_new("gemini-decision-1").is_ok());
        assert!(ModelPin::try_new("jev-1.14.0").is_ok());
        assert!(ModelPin::try_new("typesafe/jev-1.14").is_ok());
        assert_eq!(
            ModelPin::try_new("jev-latest"),
            Err(ModelPinError::MovingAliasForbidden)
        );
        assert_eq!(
            ModelPin::try_new("~typesafe/jev-latest"),
            Err(ModelPinError::MovingAliasForbidden)
        );
        assert_eq!(
            ModelPin::try_new("perplexity/pplx-decider-v1.3:free"),
            Err(ModelPinError::FreeTierForbidden)
        );
    }

    #[test]
    fn score_range_deserialize_rejects_inverted_bounds() {
        let bad = r#"{"floor":900000,"ceil":100000}"#;
        assert!(serde_json::from_str::<ScoreRange>(bad).is_err());
    }

    #[test]
    fn digest_hex_roundtrip_and_invalid_rejected() {
        let d = Digest256::from_parts("test.hex", &[b"payload"]);
        let hex = d.to_hex();
        assert_eq!(Digest256::from_hex(&hex).unwrap(), d);
        assert_eq!(Digest256::from_hex(&hex.to_ascii_uppercase()).unwrap(), d);
        assert!(Digest256::from_hex("abcd").is_err());
        assert!(Digest256::from_hex(&"z".repeat(64)).is_err());
    }

    #[test]
    fn digest_length_prefix_prevents_boundary_collision() {
        let a = Digest256::from_parts("test", &[b"x\ny", b""]);
        let b = Digest256::from_parts("test", &[b"x", b"y\n"]);
        assert_ne!(a, b);
    }

    proptest! {
        #[test]
        fn score_ppm_decimal_roundtrip(ppm in 0u32..=SCORE_MAX_PPM) {
            let text = alloc::format!("{}.{:06}", ppm / 1_000_000, ppm % 1_000_000);
            let parsed = Score::parse_decimal_text(&text).unwrap();
            prop_assert_eq!(parsed.ppm(), ppm);
        }

        #[test]
        fn crlf_and_lf_produce_identical_digest(lines in prop::collection::vec("[a-zA-Z0-9_ ]{0,20}", 1..10)) {
            let lf = lines.join("\n");
            let crlf = lines.join("\r\n");
            let n_lf = normalize_newlines_lf(&lf);
            let n_crlf = normalize_newlines_lf(&crlf);
            prop_assert_eq!(&n_lf, &n_crlf);
            let d1 = Digest256::from_parts("subject", &[n_lf.as_bytes()]);
            let d2 = Digest256::from_parts("subject", &[n_crlf.as_bytes()]);
            prop_assert_eq!(d1, d2);
        }
    }
}

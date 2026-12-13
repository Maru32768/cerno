use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum SecretError {
    #[error("secret value must not be empty or contain control characters")]
    InvalidSecret,
}

/// Opaque credential container that intentionally does NOT implement `Debug`, `Display`,
/// `Serialize`, or `Clone`, preventing accidental leakage into logs, stdout, stderr, or records.
pub struct Secret {
    bytes: Vec<u8>,
}

impl Secret {
    pub fn try_new(raw: impl Into<String>) -> Result<Self, SecretError> {
        let s = raw.into();
        let trimmed = s.trim();
        if trimmed.is_empty()
            || trimmed
                .bytes()
                .any(|b| b < 0x20 || b == 0x7f || b == b'\r' || b == b'\n')
        {
            return Err(SecretError::InvalidSecret);
        }
        Ok(Self {
            bytes: trimmed.as_bytes().to_vec(),
        })
    }

    pub(crate) fn expose_str(&self) -> &str {
        // Constructor guarantees valid UTF-8 from `String::trim()`.
        std::str::from_utf8(&self.bytes).unwrap_or("")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.bytes.fill(0);
        self.bytes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_header_injection_secrets() {
        assert!(Secret::try_new("").is_err());
        assert!(Secret::try_new("   ").is_err());
        assert!(Secret::try_new("abc\r\nX-Injected: 1").is_err());
        let s = Secret::try_new("  valid-token-value  ").unwrap();
        assert_eq!(s.expose_str(), "valid-token-value");
    }
}

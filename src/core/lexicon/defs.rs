use serde::{Deserialize, Serialize};

use super::{invalid, Invalid};

/// `com.atproto.repo.strongRef`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrongRef {
    pub uri: String,
    pub cid: String,
}

impl StrongRef {
    pub(crate) fn validate(&self, field: &str) -> Result<(), Invalid> {
        if !self.uri.starts_with("at://") || self.cid.is_empty() {
            return invalid(format!("{field} is not a strongRef"));
        }
        Ok(())
    }
}

/// DID syntax: `did:<method>:<id>`, method lowercase ASCII letters/digits,
/// id of ASCII letters, digits and `._:%-` not ending in `:`, at most 2048
/// characters.
pub fn is_did(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("did:") else {
        return false;
    };
    let Some((method, id)) = rest.split_once(':') else {
        return false;
    };
    s.len() <= 2048
        && !method.is_empty()
        && method
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !id.is_empty()
        && !id.ends_with(':')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:%-".contains(&b))
}

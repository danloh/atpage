//! Opaque AtFeed page cursor: versioned canonical JSON, base64url (no padding).
//!
//! Callers must treat it as opaque; only core reads it, so its layout can
//! change with the version number.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::Error;

const VERSION: u32 = 1;

/// Where a source resumes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SourceState {
    /// Fully read; never fetched again.
    Done,
    /// Refetch from this `listRecords` cursor (records already shown are
    /// dropped by `after`). Sources missing from the map start from the top.
    From(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct PageCursor {
    /// Last item shown: only older items follow (`(ms, uri)` key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<(i64, String)>,
    /// Keyed by `at://did/collection`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub src: BTreeMap<String, SourceState>,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    v: u32,
    #[serde(flatten)]
    cursor: PageCursor,
}

pub(crate) fn encode(cursor: &PageCursor) -> String {
    let env = Envelope {
        v: VERSION,
        cursor: cursor.clone(),
    };
    // Serializing plain structs, strings and integers cannot fail.
    let json = serde_json::to_vec(&env).unwrap_or_default();
    crate::core::encoding::base64url_encode(&json)
}

pub(crate) fn decode(s: &str) -> Result<PageCursor, Error> {
    let bad = || Error("invalid AtFeed cursor".into());
    let json = crate::core::encoding::base64url_decode(s).ok_or_else(bad)?;
    let env: Envelope = serde_json::from_slice(&json).map_err(|_| bad())?;
    if env.v != VERSION {
        return Err(bad());
    }
    Ok(env.cursor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::encoding::{base64url_decode as b64_decode, base64url_encode as b64_encode};

    #[test]
    fn base64url_round_trips() {
        for data in [
            &b""[..],
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0xff, 0xfe, 0x00],
        ] {
            let s = b64_encode(data);
            assert!(!s.contains('='));
            assert_eq!(b64_decode(&s).as_deref(), Some(data), "{s}");
        }
        assert_eq!(b64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(b64_encode(&[0xfb, 0xff]), "-_8");
        assert_eq!(b64_decode("Zm9vYg"), Some(b"foob".to_vec()));
        assert_eq!(b64_decode("Zm9vYh"), None, "stray low bits");
        assert_eq!(b64_decode("Z"), None);
        assert_eq!(b64_decode("Zm9v+"), None);
    }

    #[test]
    fn cursor_round_trips_and_rejects_garbage() {
        let mut c = PageCursor {
            after: Some((1_700_000_000_000, "at://did:plc:a/x.y.z/3k".into())),
            ..Default::default()
        };
        c.src
            .insert("at://did:plc:a/x.y.z".into(), SourceState::Done);
        c.src.insert(
            "at://did:plc:b/x.y.z".into(),
            SourceState::From("3kabc".into()),
        );
        let s = encode(&c);
        assert_eq!(decode(&s), Ok(c));
        assert_eq!(
            decode(&encode(&PageCursor::default())),
            Ok(PageCursor::default())
        );
        assert!(decode("not a cursor!").is_err());
        assert!(decode(&b64_encode(br#"{"v":2}"#)).is_err());
        assert!(decode(&b64_encode(b"[]")).is_err());
    }
}

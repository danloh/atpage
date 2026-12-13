//! `app.atpage.page`, `app.atpage.pageItem`, `app.atpage.pageReview` and
//! `app.atpage.pageFollow` (topic pages, Phase 13). Validation covers what page assembly relies on:
//! record keys, AT-URIs pointing at the right collections, label ids and
//! editors. Text lengths are left to the lexicon (checked on write in TS):
//! they never change which entries count.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{check_tid, datetime, invalid, nsid, Invalid, StrongRef, Validate};
use crate::core::feed::split_uri;

/// Most labels a page defines.
pub const MAX_PAGE_LABELS: usize = 50;
/// Most editors a page lists.
pub const MAX_PAGE_EDITORS: usize = 50;
/// Most labels on an entry or a review.
pub const MAX_ITEM_LABELS: usize = 10;

/// `app.atpage.page` (key `tid`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Blob, kept as JSON (display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<PageLabel>,
    /// Timeline day notes, kept as JSON (display only): a malformed note
    /// never invalidates the page (clients skip it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_notes: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ViewPrefs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration: Option<Collaboration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_of: Option<StrongRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub langs: Vec<String>,
    /// Hashtags derived from the description (display and discovery only;
    /// assembly ignores them, so they are not validated here).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// `false`: not listed in discovery (display only; assembly ignores it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discoverable: Option<bool>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// `app.atpage.page#pageLabel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLabel {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// `app.atpage.page#viewPrefs`. Values are open (`knownValues`); unknown
/// ones fall back to the defaults (`atpage_core::page::ResolvedView`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
}

/// `app.atpage.page#collaboration`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collaboration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default)]
    pub editors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_on_accept: Option<bool>,
}

/// Who may contribute; unknown modes are `Closed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CollabMode {
    Closed,
    Editors,
    Open,
}

/// How suggestions on an open page count; unknown values are `Pre`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewPolicy {
    /// Count once accepted.
    Pre,
    /// Count until hidden.
    Post,
}

impl Page {
    /// Effective collaboration mode (missing or unknown → `Closed`).
    pub fn mode(&self) -> CollabMode {
        match self.collaboration.as_ref().and_then(|c| c.mode.as_deref()) {
            Some("editors") => CollabMode::Editors,
            Some("open") => CollabMode::Open,
            _ => CollabMode::Closed,
        }
    }

    /// Editors' DIDs; empty while the page is `Closed`. Of the first
    /// [`MAX_PAGE_EDITORS`] listed, those that are DIDs, each once (in list
    /// order): a malformed entry, written by another client, is skipped
    /// instead of making the whole page unusable. The gatherers read the same
    /// repos (`atpage_sync::page::repos_of`, `atp-data-web` `reposOf`).
    pub fn editors(&self) -> Vec<String> {
        let Some(c) = self
            .collaboration
            .as_ref()
            .filter(|_| self.mode() != CollabMode::Closed)
        else {
            return Vec::new();
        };
        let mut seen = BTreeSet::new();
        c.editors
            .iter()
            .take(MAX_PAGE_EDITORS)
            .filter(|d| super::is_did(d) && seen.insert(d.as_str()))
            .cloned()
            .collect()
    }

    /// Review policy for suggestions (missing or unknown → `Pre`).
    pub fn review_policy(&self) -> ReviewPolicy {
        match self
            .collaboration
            .as_ref()
            .and_then(|c| c.review.as_deref())
        {
            Some("post") => ReviewPolicy::Post,
            _ => ReviewPolicy::Pre,
        }
    }

    /// Whether the page defines a label with this id.
    pub fn has_label(&self, id: &str) -> bool {
        self.labels.iter().any(|l| l.id == id)
    }
}

/// Label id: 1..=64 of `[a-z0-9-]`, not starting or ending with `-`.
pub fn is_label_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `at://did/<collection>/<tid>` with the given collection.
fn check_record_uri(field: &str, uri: &str, collection: &str) -> Result<(), Invalid> {
    match split_uri(uri) {
        Some((did, c, rkey)) if super::is_did(did) && c == collection && super::is_tid(rkey) => {
            Ok(())
        }
        _ => invalid(format!("{field} must be an {collection} AT-URI")),
    }
}

/// `at://<did>/<collection>/<rkey>` with a valid DID authority and no wildcard rkey.
fn check_any_record_uri(field: &str, uri: &str) -> Result<(), Invalid> {
    match split_uri(uri) {
        Some((did, collection, rkey))
            if super::is_did(did)
                && !collection.is_empty()
                && !rkey.is_empty()
                && !rkey.contains('*')
                && rkey != "."
                && rkey != ".." =>
        {
            Ok(())
        }
        _ => invalid(format!(
            "{field} must be a record AT-URI with a DID authority"
        )),
    }
}

fn check_item_labels(field: &str, labels: &[String]) -> Result<(), Invalid> {
    if labels.len() > MAX_ITEM_LABELS {
        return invalid(format!("{field}: at most {MAX_ITEM_LABELS} labels"));
    }
    if labels.iter().any(|l| l.is_empty() || l.len() > 64) {
        return invalid(format!("{field}: labels must be 1..=64 bytes"));
    }
    Ok(())
}

impl Validate for Page {
    fn validate(&self, rkey: &str) -> Result<(), Invalid> {
        check_tid(rkey)?;
        if self.title.is_empty() {
            return invalid("title must not be empty");
        }
        if self.labels.len() > MAX_PAGE_LABELS {
            return invalid(format!("at most {MAX_PAGE_LABELS} labels"));
        }
        let mut ids = BTreeSet::new();
        for l in &self.labels {
            if !is_label_id(&l.id) {
                return invalid(format!("label id is not a slug: {:?}", l.id));
            }
            if !ids.insert(l.id.as_str()) {
                return invalid(format!("duplicate label id {:?}", l.id));
            }
            if l.name.is_empty() {
                return invalid("label name must not be empty");
            }
        }
        if let Some(f) = &self.fork_of {
            f.validate("forkOf")?;
            check_record_uri("forkOf", &f.uri, nsid::PAGE)?;
        }
        datetime("createdAt", &self.created_at)?;
        if let Some(u) = &self.updated_at {
            datetime("updatedAt", u)?;
        }
        Ok(())
    }
}

/// `app.atpage.pageItem` (key `tid`), in the collector's repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageItem {
    pub page: String,
    pub subject: ItemSubject,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// On a copy: the original entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<StrongRef>,
    pub created_at: String,
}

/// Open union of collected subjects. Unknown member types parse as
/// [`ItemSubject::Unknown`] and make the entry invalid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum ItemSubject {
    #[serde(rename = "app.atpage.pageItem#recordSubject")]
    Record(RecordSubject),
    #[serde(rename = "app.atpage.pageItem#linkSubject")]
    Link(LinkSubject),
    #[serde(other)]
    Unknown,
}

/// `app.atpage.pageItem#recordSubject`: any atproto record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordSubject {
    #[serde(rename = "ref")]
    pub reference: StrongRef,
}

/// `app.atpage.pageItem#linkSubject`: a web link with a preview snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkSubject {
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    /// Blob, kept as JSON (display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<Value>,
}

/// `http://` or `https://` (scheme case-insensitive), at most 2000 bytes.
/// An http(s) URL as written (no surrounding or inner whitespace) that
/// [`crate::core::page::canonical_url`] accepts: a non-empty host, no userinfo,
/// backslashes or control characters, and a numeric port if any. The same
/// check decides an entry's subject key, so no link is valid here yet keyed
/// as raw text there.
fn is_http_url(uri: &str) -> bool {
    uri.len() <= 2000
        && !uri.contains(char::is_whitespace)
        && crate::core::page::canonical_url(uri).is_some()
}

impl Validate for PageItem {
    fn validate(&self, rkey: &str) -> Result<(), Invalid> {
        check_tid(rkey)?;
        check_record_uri("page", &self.page, nsid::PAGE)?;
        match &self.subject {
            ItemSubject::Record(r) => {
                r.reference.validate("subject.ref")?;
                check_any_record_uri("subject.ref", &r.reference.uri)?;
            }
            ItemSubject::Link(l) if is_http_url(&l.uri) => {}
            ItemSubject::Link(l) => return invalid(format!("link is not http(s): {}", l.uri)),
            ItemSubject::Unknown => return invalid("unknown subject type"),
        }
        check_item_labels("labels", &self.labels)?;
        if let Some(v) = &self.via {
            v.validate("via")?;
            check_record_uri("via", &v.uri, nsid::PAGE_ITEM)?;
        }
        datetime("createdAt", &self.created_at)?;
        Ok(())
    }
}

/// `app.atpage.pageReview` (key `tid`), by the owner or an editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageReview {
    pub page: String,
    pub item: StrongRef,
    pub decision: String,
    /// Replaces the entry's labels when present (empty clears them).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    /// Manual order key (see [`is_position`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    pub created_at: String,
}

/// Manual order key: 1..=64 of `[0-9A-Za-z]`, compared byte-wise.
pub fn is_position(p: &str) -> bool {
    !p.is_empty() && p.len() <= 64 && p.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// A known review decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Hide,
}

impl PageReview {
    /// The decision, or `None` for `none` and unknown ones (the review then
    /// only sets labels and/or position).
    pub fn decision(&self) -> Option<Decision> {
        match self.decision.as_str() {
            "accept" => Some(Decision::Accept),
            "hide" => Some(Decision::Hide),
            _ => None,
        }
    }
}

impl Validate for PageReview {
    fn validate(&self, rkey: &str) -> Result<(), Invalid> {
        check_tid(rkey)?;
        check_record_uri("page", &self.page, nsid::PAGE)?;
        self.item.validate("item")?;
        check_record_uri("item", &self.item.uri, nsid::PAGE_ITEM)?;
        if self.decision.is_empty() || self.decision.len() > 32 {
            return invalid("decision must be 1..=32 bytes");
        }
        if let Some(l) = &self.labels {
            check_item_labels("labels", l)?;
        }
        if let Some(p) = &self.position {
            if !is_position(p) {
                return invalid(format!("position is not [0-9A-Za-z]{{1,64}}: {p:?}"));
            }
        }
        datetime("createdAt", &self.created_at)?;
        Ok(())
    }
}

/// `app.atpage.pageFollow` (key `tid`), in the follower's repo. Never part of
/// assembly: it only lists the page among the follower's updates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageFollow {
    pub subject: String,
    pub created_at: String,
}

impl Validate for PageFollow {
    fn validate(&self, rkey: &str) -> Result<(), Invalid> {
        check_tid(rkey)?;
        check_record_uri("subject", &self.subject, nsid::PAGE)?;
        datetime("createdAt", &self.created_at)?;
        Ok(())
    }
}

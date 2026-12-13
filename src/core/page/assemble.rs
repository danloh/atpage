//! [`page_assemble`]: the page's entries for one viewer.

use crate::core::sort::StableSort;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::canonical_url;
use crate::core::feed::{split_uri, tid_timestamp_ms, RawRecord};
use crate::core::lexicon::{
    nsid, CollabMode, Decision, Invalid, ItemSubject, Page, PageItem, PageReview, ReviewPolicy,
    Validate, ViewPrefs,
};
use crate::core::MAX_CLOCK_SKEW_MS;
use crate::core::time::{format_datetime_ms, parse_datetime_ms};

/// Most entries a page shows; beyond it higher-authority, positioned, and
/// most recently collected entries win (the rest are rejected as `overLimit`).
pub const MAX_PAGE_ENTRIES: usize = 2000;
/// Most item + review records one call accepts.
pub const MAX_PAGE_INPUT_RECORDS: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageAssembleRequest {
    /// The `app.atpage.page` record; its URI names the owner.
    pub page: RawRecord,
    /// `app.atpage.pageItem` records from any repo (other pages' are skipped).
    #[serde(default)]
    pub items: Vec<RawRecord>,
    /// `app.atpage.pageReview` records from any repo (only the owner's and
    /// current editors' are used).
    #[serde(default)]
    pub reviews: Vec<RawRecord>,
    /// The viewer's local view; set fields override the page's defaults.
    #[serde(default)]
    pub view: Option<ViewPrefs>,
    /// Publication/index times of record subjects (e.g. a post's `indexedAt`),
    /// used by the `subjectTime` sort.
    #[serde(default)]
    pub subject_times: Vec<SubjectTime>,
    /// Item URIs or subject keys this viewer must not see (moderation,
    /// logged-out visibility, deleted subjects). Applied before copies and
    /// duplicates are resolved, so a visible duplicate takes over.
    #[serde(default)]
    pub hidden: Vec<String>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectTime {
    /// Subject key (the record's AT-URI).
    pub subject: String,
    /// RFC 3339; unparsable times are ignored.
    pub time: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageAssembly {
    /// The owner's DID.
    pub owner: String,
    /// Effective collaboration mode: `closed`, `editors` or `open`.
    pub mode: String,
    /// Current editors (empty while closed; owner excluded).
    pub editors: Vec<String>,
    pub view: ResolvedView,
    /// Entries in display order.
    pub entries: Vec<PageEntry>,
    /// Indexes into `entries`, in display order. One group (`label: null`)
    /// without grouping; with grouping, the page's labels in order (empty
    /// ones left out), then unlabeled entries.
    pub groups: Vec<EntryGroup>,
    /// Every other item record, sorted by URI.
    pub rejected: Vec<RejectedEntry>,
}

/// The effective view (unknown values fall back to the defaults).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedView {
    /// `none` | `label`
    pub group_by: String,
    /// `collectedAt` | `subjectTime` | `manual`
    pub sort: String,
    /// `desc` | `asc`
    pub direction: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageEntry {
    /// The item record shown (for a merged duplicate, highest authority then earliest collected).
    pub uri: String,
    pub cid: String,
    /// DID of the repo holding the item.
    pub collector: String,
    /// The item's `subject` as written.
    pub subject: Value,
    /// Record subjects: the AT-URI; links: the canonical URL.
    pub subject_key: String,
    /// Effective label ids in the page's label order (review override, else
    /// the item's own; unioned over equal-or-trusted duplicates; undefined ids dropped).
    pub labels: Vec<String>,
    pub title: Option<String>,
    pub note: Option<String>,
    /// Canonical datetime; for a trusted copy, the original's (from its TID).
    pub collected_at: String,
    /// The time the entry is sorted by.
    pub sort_at: String,
    /// On a trusted copy: the original item's URI.
    pub via: Option<String>,
    /// On a trusted copy: the original collector's DID (credit goes to them).
    pub original_collector: Option<String>,
    /// Other counted items with the same subject, merged into this entry.
    pub also_collected: Vec<String>,
    /// Manual order key from the reviews (`manual` sort), if set.
    pub position: Option<String>,
    /// DID whose review applies to this entry, if any.
    pub reviewed_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryGroup {
    /// Label id; `null` = all entries (no grouping) or unlabeled ones.
    pub label: Option<String>,
    pub entries: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedEntry {
    pub uri: String,
    /// `invalid` | `otherPage` | `pending` (a suggestion not accepted yet) |
    /// `hidden` (by a review) | `viewerHidden` | `replaced` (by a counted
    /// copy) | `duplicate` (same item URI listed twice) | `overLimit` |
    /// `future` (collected at a time more than 10 minutes ahead: shown once
    /// it comes).
    pub reason: String,
    pub detail: Option<String>,
}

impl RejectedEntry {
    fn new(uri: &str, reason: &str, detail: Option<String>) -> Self {
        RejectedEntry {
            uri: uri.to_owned(),
            reason: reason.to_owned(),
            detail,
        }
    }
}

/// Owner first, then the latest, then the larger URI.
type Rank = (bool, i64, String);

/// What the reviews of the owner and current editors decide for one item
/// version, field by field: each from the top-ranked review that sets it
/// (so relabeling or reordering never undoes an accept or hide).
#[derive(Default)]
struct Applied {
    decision: Option<(Rank, Decision, String)>,
    labels: Option<(Rank, Vec<String>, String)>,
    position: Option<(Rank, String, String)>,
}

/// The hides and the latest accepts of one item URI, over all its versions.
#[derive(Default)]
struct UriReviews {
    /// `(cid, by the owner, at)` of every hide.
    hides: Vec<(String, bool, i64)>,
    owner_accept: Option<i64>,
    any_accept: Option<i64>,
}

impl UriReviews {
    fn add(&mut self, cid: &str, is_owner: bool, at_ms: i64, decision: Decision) {
        match decision {
            Decision::Hide => self.hides.push((cid.to_owned(), is_owner, at_ms)),
            Decision::Accept => {
                if is_owner {
                    self.owner_accept = self.owner_accept.max(Some(at_ms));
                }
                self.any_accept = self.any_accept.max(Some(at_ms));
            }
        }
    }

    /// Whether a hide of another version still applies to version `cid`: one
    /// that held on its own version and that no strictly later accept (of
    /// any version) has lifted, from the owner for the owner's hide and from
    /// anyone for an editor's. So the owner's old accept of an earlier
    /// version never lifts an editor's newer hide, and an editor's accept
    /// never lifts the owner's. When the owner accepted version `cid` itself
    /// (`owner_accepted`), only the owner's hide can follow onto it: the owner
    /// always wins over an editor.
    fn hide_follows(
        &self,
        uri: &str,
        cid: &str,
        owner_accepted: bool,
        reviews: &BTreeMap<(String, String), Applied>,
    ) -> bool {
        self.hides.iter().any(|(hidden_cid, by_owner, at)| {
            if owner_accepted && !*by_owner {
                return false;
            }
            let lifted_by = if *by_owner {
                self.owner_accept
            } else {
                self.any_accept
            };
            hidden_cid != cid
                && lifted_by.is_none_or(|a| a <= *at)
                && reviews
                    .get(&(uri.to_owned(), hidden_cid.clone()))
                    .and_then(|r| r.decision.as_ref())
                    .is_some_and(|(_, d, _)| *d == Decision::Hide)
        })
    }
}

/// Keeps `value` in `slot` if `rank` beats what is there.
fn keep_best<T>(slot: &mut Option<(Rank, T, String)>, rank: &Rank, value: T, by: &str) {
    if slot.as_ref().is_none_or(|(r, ..)| rank > r) {
        *slot = Some((rank.clone(), value, by.to_owned()));
    }
}

impl Applied {
    /// DID of the review deciding (ignoring `Hide` on the owner's own item,
    /// which has no effect), else relabeling, else positioning.
    fn by(&self, by_owner: bool) -> Option<String> {
        self.decision
            .as_ref()
            .filter(|(_, d, _)| !(by_owner && *d == Decision::Hide))
            .map(|(.., by)| by)
            .or(self.labels.as_ref().map(|(.., by)| by))
            .or(self.position.as_ref().map(|(.., by)| by))
            .cloned()
    }
}

/// An item that passed validation and belongs to this page.
struct Candidate {
    uri: String,
    cid: String,
    collector: String,
    item: PageItem,
    subject: Value,
    subject_key: String,
    collected_ms: i64,
    labels: Vec<String>,
    labels_overridden: bool,
    position: Option<String>,
    reviewed_by: Option<String>,
    /// Authority tier for duplicate resolution and over-limit retention:
    /// 0 owner, 1 current editor, 2 accepted contributor, 3 unreviewed
    /// contributor (open/post).
    tier: u8,
    by_owner: bool,
}

fn resolve_view(page: Option<&ViewPrefs>, viewer: Option<&ViewPrefs>) -> ResolvedView {
    fn pick(
        viewer: Option<&Option<String>>,
        page: Option<&Option<String>>,
        known: &[&str],
    ) -> String {
        [viewer, page]
            .into_iter()
            .flatten()
            .flatten()
            .find(|v| known.contains(&v.as_str()))
            .cloned()
            .unwrap_or_else(|| known[0].to_owned())
    }
    ResolvedView {
        group_by: pick(
            viewer.map(|v| &v.group_by),
            page.map(|v| &v.group_by),
            &["none", "label"],
        ),
        sort: pick(
            viewer.map(|v| &v.sort),
            page.map(|v| &v.sort),
            &["collectedAt", "subjectTime", "manual"],
        ),
        direction: pick(
            viewer.map(|v| &v.direction),
            page.map(|v| &v.direction),
            &["desc", "asc"],
        ),
    }
}

/// `(did, rkey)` of a record URI in `collection`.
fn record_in<'a>(uri: &'a str, collection: &str) -> Option<(&'a str, &'a str)> {
    split_uri(uri)
        .filter(|(_, c, _)| *c == collection)
        .map(|(did, _, rkey)| (did, rkey))
}

/// Assembles a page for one viewer; errors only for an unusable page record
/// or oversized input.
pub fn page_assemble(req: &PageAssembleRequest) -> Result<PageAssembly, Invalid> {
    if req.items.len() + req.reviews.len() > MAX_PAGE_INPUT_RECORDS {
        return Err(Invalid(format!(
            "at most {MAX_PAGE_INPUT_RECORDS} item and review records"
        )));
    }
    let page_uri = req.page.uri.as_str();
    let (owner, page_rkey) = record_in(page_uri, nsid::PAGE)
        .ok_or_else(|| Invalid(format!("page uri is not an {} record", nsid::PAGE)))?;
    let page: Page =
        Page::deserialize(&req.page.value).map_err(|e| Invalid(format!("page: {e}")))?;
    page.validate(page_rkey)
        .map_err(|e| Invalid(format!("page: {e}")))?;
    let now = req.now_ms;
    let mode = page.mode();
    let listed_editors = page.editors();
    let editors: BTreeSet<&str> = listed_editors
        .iter()
        .map(String::as_str)
        .filter(|d| *d != owner)
        .collect();
    let open_post = mode == CollabMode::Open && page.review_policy() == ReviewPolicy::Post;
    let view = resolve_view(page.view.as_ref(), req.view.as_ref());
    let by_subject_time = view.sort == "subjectTime";
    let label_rank: BTreeMap<&str, usize> = page
        .labels
        .iter()
        .enumerate()
        .map(|(i, l)| (l.id.as_str(), i))
        .collect();
    let hidden: BTreeSet<&str> = req.hidden.iter().map(String::as_str).collect();
    let subject_times: BTreeMap<&str, i64> = req
        .subject_times
        .iter()
        .filter_map(|t| parse_datetime_ms(&t.time).map(|ms| (t.subject.as_str(), ms.min(now))))
        .collect();

    // What applies per exact item version (uri, cid), plus every hide and
    // the latest accepts per item URI (see `hide_follows`): editing a hidden
    // item cannot bypass moderation, but a later accept (of any version) by a
    // reviewer of at least the hider's role lifts the hide from its later
    // versions.
    let mut reviews: BTreeMap<(String, String), Applied> = BTreeMap::new();
    let mut uri_reviews: BTreeMap<String, UriReviews> = BTreeMap::new();
    for rec in &req.reviews {
        let Some((did, rkey)) = record_in(&rec.uri, nsid::PAGE_REVIEW) else {
            continue;
        };
        let is_owner = did == owner;
        if !is_owner && !editors.contains(did) {
            continue;
        }
        let Ok(r) = PageReview::deserialize(&rec.value) else {
            continue;
        };
        if r.validate(rkey).is_err() || r.page != page_uri {
            continue;
        }
        let Some(at_ms) = parse_datetime_ms(&r.created_at) else {
            continue;
        };
        // Reject future-dated reviews beyond clock skew (same rule as items),
        // so an editor cannot pin a review permanently ahead of later ones.
        if at_ms > now.saturating_add(MAX_CLOCK_SKEW_MS) {
            continue;
        }
        let at_ms = at_ms.min(now);
        let rank: Rank = (is_owner, at_ms, rec.uri.clone());
        let decision = r.decision();
        if let Some(d) = decision {
            uri_reviews
                .entry(r.item.uri.clone())
                .or_default()
                .add(&r.item.cid, is_owner, at_ms, d);
        }
        let applied = reviews
            .entry((r.item.uri.clone(), r.item.cid.clone()))
            .or_default();
        if let Some(d) = decision {
            keep_best(&mut applied.decision, &rank, d, did);
        }
        if let Some(l) = r.labels {
            keep_best(&mut applied.labels, &rank, l, did);
        }
        if let Some(p) = r.position {
            keep_best(&mut applied.position, &rank, p, did);
        }
    }

    let mut rejected: Vec<RejectedEntry> = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut counted: Vec<Candidate> = Vec::new();
    for rec in &req.items {
        let uri = rec.uri.as_str();
        if !seen.insert(uri) {
            rejected.push(RejectedEntry::new(uri, "duplicate", None));
            continue;
        }
        let Some((collector, rkey)) = record_in(uri, nsid::PAGE_ITEM) else {
            rejected.push(RejectedEntry::new(
                uri,
                "invalid",
                Some("not a pageItem record".into()),
            ));
            continue;
        };
        let item = match PageItem::deserialize(&rec.value)
            .map_err(|e| e.to_string())
            .and_then(|i| i.validate(rkey).map(|()| i).map_err(|e| e.0))
        {
            Ok(i) => i,
            Err(e) => {
                rejected.push(RejectedEntry::new(uri, "invalid", Some(e)));
                continue;
            }
        };
        if item.page != page_uri {
            rejected.push(RejectedEntry::new(uri, "otherPage", None));
            continue;
        }
        let review = reviews.get(&(rec.uri.clone(), rec.cid.clone()));
        let own_review = review.and_then(|r| r.decision.as_ref());
        let own = own_review.map(|(_, d, _)| *d);
        let owner_accepted =
            own_review.is_some_and(|((is_owner, ..), d, _)| *is_owner && *d == Decision::Accept);
        let decision = if own != Some(Decision::Hide)
            && uri_reviews
                .get(&rec.uri)
                .is_some_and(|u| u.hide_follows(&rec.uri, &rec.cid, owner_accepted, &reviews))
        {
            Some(Decision::Hide)
        } else {
            own
        };
        let by_owner = collector == owner;
        let counts = if by_owner {
            true
        } else if editors.contains(collector) || open_post {
            decision != Some(Decision::Hide)
        } else {
            decision == Some(Decision::Accept)
        };
        if !counts {
            let reason = if decision == Some(Decision::Hide) {
                "hidden"
            } else {
                "pending"
            };
            rejected.push(RejectedEntry::new(uri, reason, None));
            continue;
        }
        let subject_key = match &item.subject {
            ItemSubject::Record(r) => r.reference.uri.clone(),
            ItemSubject::Link(l) => canonical_url(&l.uri).unwrap_or_else(|| l.uri.clone()),
            ItemSubject::Unknown => unreachable!("rejected by validate"),
        };
        if hidden.contains(uri) || hidden.contains(subject_key.as_str()) {
            rejected.push(RejectedEntry::new(uri, "viewerHidden", None));
            continue;
        }
        let tier: u8 = if by_owner {
            0
        } else if editors.contains(collector) {
            1
        } else if decision == Some(Decision::Accept) {
            2
        } else {
            3
        };
        // A copy carries its original's date only when the owner or an editor
        // made it and it does not point to itself; future TIDs fall back to
        // `createdAt` so a bad original TID never breaks a valid copy.
        let valid_via = item.via.as_ref().filter(|v| v.uri != uri);
        let via_ms = valid_via
            .filter(|_| tier <= 1)
            .and_then(|v| record_in(&v.uri, nsid::PAGE_ITEM))
            .and_then(|(_, rkey)| tid_timestamp_ms(rkey))
            .filter(|&ms| ms <= now.saturating_add(MAX_CLOCK_SKEW_MS));
        let claimed_ms = via_ms
            .or_else(|| parse_datetime_ms(&item.created_at))
            .unwrap_or(now);
        // A collector's own clock dates its item. One dated ahead (beyond
        // clock skew) would otherwise count as "now" on every view, staying
        // the newest entry and outliving every other at the page's limit:
        // it waits for its time instead.
        if claimed_ms > now.saturating_add(MAX_CLOCK_SKEW_MS) {
            rejected.push(RejectedEntry::new(uri, "future", None));
            continue;
        }
        let collected_ms = claimed_ms.min(now);
        let review_labels = review.and_then(|r| r.labels.as_ref());
        let labels_overridden = review_labels.is_some();
        let own_labels = match review_labels {
            Some((_, l, _)) => l,
            None => &item.labels,
        };
        let labels = own_labels
            .iter()
            .filter(|l| label_rank.contains_key(l.as_str()))
            .cloned()
            .collect();
        counted.push(Candidate {
            uri: rec.uri.clone(),
            cid: rec.cid.clone(),
            collector: collector.to_owned(),
            subject: rec.value.get("subject").cloned().unwrap_or(Value::Null),
            subject_key,
            collected_ms,
            labels,
            labels_overridden,
            position: review
                .and_then(|r| r.position.as_ref())
                .map(|(_, p, _)| p.clone()),
            reviewed_by: review.and_then(|r| r.by(by_owner)),
            tier,
            by_owner,
            item,
        });
    }

    // A counted (and visible) copy replaces its original when it copies that
    // very version (`via` CID), of the same subject, is not a self-copy, and
    // its collector may: the owner any entry, an editor any but the owner's.
    let by_uri: BTreeMap<&str, &Candidate> = counted.iter().map(|c| (c.uri.as_str(), c)).collect();
    // (copy, original) pairs.
    let replacing: BTreeMap<String, String> = counted
        .iter()
        .filter_map(|c| {
            let v = c.item.via.as_ref()?;
            if v.uri == c.uri {
                return None;
            }
            let o = by_uri.get(v.uri.as_str())?;
            let may = c.by_owner || (c.tier <= 1 && !o.by_owner);
            (may && o.cid == v.cid && o.subject_key == c.subject_key)
                .then(|| (c.uri.clone(), v.uri.clone()))
        })
        .collect();
    let originals: BTreeSet<String> = replacing.values().cloned().collect();
    let (replaced, mut counted): (Vec<_>, Vec<_>) = counted
        .into_iter()
        .partition(|c| originals.contains(&c.uri));
    // A copy without a position of its own keeps its original's place in a
    // manual order (the reviews that placed the original name its URI).
    let placed: BTreeMap<&str, &str> = replaced
        .iter()
        .filter_map(|o| Some((o.uri.as_str(), o.position.as_deref()?)))
        .collect();
    for c in counted.iter_mut().filter(|c| c.position.is_none()) {
        if let Some(p) = replacing.get(&c.uri).and_then(|o| placed.get(o.as_str())) {
            c.position = Some((*p).to_owned());
        }
    }
    rejected.extend(
        replaced
            .iter()
            .map(|c| RejectedEntry::new(&c.uri, "replaced", None)),
    );

    // Same subject: one entry, collected by the owner before an editor before
    // an accepted contributor before anyone else, then the earliest collected,
    // then the smallest URI.
    let mut by_subject: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    for c in counted {
        by_subject.entry(c.subject_key.clone()).or_default().push(c);
    }
    // (tier, collected ms, sort ms, entry)
    let mut entries: Vec<(u8, i64, i64, PageEntry)> = Vec::new();
    for (_, mut group) in by_subject {
        group.stable_sort_by(|a, b| {
            (a.tier, a.collected_ms, &a.uri).cmp(&(b.tier, b.collected_ms, &b.uri))
        });
        let mut labels: BTreeSet<(usize, String)> = BTreeSet::new();
        if group[0].labels_overridden {
            // Respect an explicit review label override (including clearing labels).
            for l in &group[0].labels {
                labels.insert((label_rank[l.as_str()], l.clone()));
            }
        } else {
            // Merge labels across curators (owner + editors) or same-tier peers,
            // never letting lower-tier stranger duplicates pollute labels.
            let merge_max_tier = group[0].tier.max(1);
            for c in &group {
                if c.tier <= merge_max_tier {
                    for l in &c.labels {
                        labels.insert((label_rank[l.as_str()], l.clone()));
                    }
                }
            }
        }
        let also_collected: BTreeSet<String> = group[1..].iter().map(|c| c.uri.clone()).collect();
        // The shown item's position, else the lowest of its duplicates.
        let position = group[0]
            .position
            .clone()
            .or_else(|| group.iter().filter_map(|c| c.position.clone()).min());
        let first = group.swap_remove(0);
        let sort_ms = match subject_times.get(first.subject_key.as_str()) {
            Some(&ms) if by_subject_time => ms,
            _ => first.collected_ms,
        };
        // Only expose `via`/`originalCollector` credit on trusted curator copies
        // (never allow strangers to spoof attribution or trigger opt-out hiding).
        let via = first
            .item
            .via
            .as_ref()
            .filter(|v| first.tier <= 1 && v.uri != first.uri)
            .map(|v| v.uri.clone());
        entries.push((
            first.tier,
            first.collected_ms,
            sort_ms,
            PageEntry {
                original_collector: via
                    .as_deref()
                    .and_then(|v| split_uri(v))
                    .map(|(did, _, _)| did.to_owned()),
                via,
                uri: first.uri,
                cid: first.cid,
                collector: first.collector,
                subject: first.subject,
                subject_key: first.subject_key,
                labels: labels.into_iter().map(|(_, l)| l).collect(),
                title: first.item.title,
                note: first.item.note,
                collected_at: format_datetime_ms(first.collected_ms),
                sort_at: format_datetime_ms(sort_ms),
                also_collected: also_collected.into_iter().collect(),
                position,
                reviewed_by: first.reviewed_by,
            },
        ));
    }

    // Over the limit: keep higher-authority tiers first, then positioned
    // entries, then the most recently collected.
    if entries.len() > MAX_PAGE_ENTRIES {
        entries.stable_sort_by(|(ta, ca, _, x), (tb, cb, _, y)| {
            (*ta, x.position.is_none(), Reverse(*ca), &x.uri).cmp(&(
                *tb,
                y.position.is_none(),
                Reverse(*cb),
                &y.uri,
            ))
        });
        for (_, _, _, e) in entries.drain(MAX_PAGE_ENTRIES..) {
            rejected.push(RejectedEntry::new(&e.uri, "overLimit", None));
        }
    }

    let asc = view.direction == "asc";
    if view.sort == "manual" {
        // Positioned entries by position; the rest after them, oldest collected first.
        entries.stable_sort_by(|(_, ca, _, a), (_, cb, _, b)| {
            (a.position.is_none(), &a.position, *ca, &a.uri).cmp(&(
                b.position.is_none(),
                &b.position,
                *cb,
                &b.uri,
            ))
        });
    } else {
        entries.stable_sort_by(|(_, _, ka, a), (_, _, kb, b)| {
            let by_time = if asc { ka.cmp(kb) } else { kb.cmp(ka) };
            by_time.then_with(|| a.uri.cmp(&b.uri))
        });
    }
    let entries: Vec<PageEntry> = entries.into_iter().map(|(_, _, _, e)| e).collect();

    let groups = if view.group_by == "label" {
        // Bucket entries in a single O(E * K) pass instead of scanning all entries per label O(L * E * K).
        let label_index: BTreeMap<&str, usize> = page
            .labels
            .iter()
            .enumerate()
            .map(|(idx, l)| (l.id.as_str(), idx))
            .collect();
        let mut groups: Vec<EntryGroup> = page
            .labels
            .iter()
            .map(|l| EntryGroup {
                label: Some(l.id.clone()),
                entries: Vec::new(),
            })
            .collect();
        let mut unlabeled: Vec<u32> = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let idx = i as u32;
            if entry.labels.is_empty() {
                unlabeled.push(idx);
            } else {
                for l in &entry.labels {
                    if let Some(&g) = label_index.get(l.as_str()) {
                        groups[g].entries.push(idx);
                    }
                }
            }
        }
        if !unlabeled.is_empty() {
            groups.push(EntryGroup {
                label: None,
                entries: unlabeled,
            });
        }
        groups.retain(|g| !g.entries.is_empty());
        groups
    } else {
        vec![EntryGroup {
            label: None,
            entries: (0..entries.len() as u32).collect(),
        }]
    };

    rejected.stable_sort_by(|a, b| a.uri.cmp(&b.uri).then_with(|| a.reason.cmp(&b.reason)));
    Ok(PageAssembly {
        owner: owner.to_owned(),
        mode: match mode {
            CollabMode::Closed => "closed",
            CollabMode::Editors => "editors",
            CollabMode::Open => "open",
        }
        .to_owned(),
        editors: page
            .editors()
            .iter()
            .filter(|d| d.as_str() != owner)
            .cloned()
            .collect(),
        view,
        entries,
        groups,
        rejected,
    })
}

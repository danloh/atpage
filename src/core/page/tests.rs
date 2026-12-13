use std::path::PathBuf;

use serde_json::{json, Value};

use super::*;
use crate::core::feed::RawRecord;
use crate::core::lexicon::{Invalid, ViewPrefs};
use crate::core::time::format_datetime_ms;

/// 2026-11-16T00:00:00.000Z
const NOW: i64 = 1_794_787_200_000;
const OWNER: &str = "did:plc:owner";
const EDITOR: &str = "did:plc:editor";
const STRANGER: &str = "did:plc:stranger";

/// A distinct valid TID per `n` (not time-ordered; tests set `createdAt`).
fn tid(n: u32) -> String {
    const A: &[u8] = b"234567abcdefghijklmnopqrstuvwxyz";
    let tail: String = (0..4)
        .rev()
        .map(|i| char::from(A[((n >> (5 * i)) & 31) as usize]))
        .collect();
    format!("3l2aaaaaa{tail}")
}

fn at(min: i64) -> String {
    format_datetime_ms(NOW - min * 60_000)
}

fn page_uri() -> String {
    format!("at://{OWNER}/app.atpage.page/{}", tid(0))
}

fn page(extra: Value) -> RawRecord {
    let mut value = json!({
        "title": "Async Rust",
        "labels": [
            {"id": "intro", "name": "Intro"},
            {"id": "deep", "name": "Deep dives"},
            {"id": "qa", "name": "Q&A"}
        ],
        "createdAt": at(10_000),
    });
    for (k, v) in extra.as_object().unwrap() {
        value[k] = v.clone();
    }
    RawRecord {
        uri: page_uri(),
        cid: "pagecid".into(),
        value,
    }
}

fn editors_page() -> RawRecord {
    page(json!({"collaboration": {"mode": "editors", "editors": [EDITOR]}}))
}

fn post(n: u32) -> Value {
    json!({
        "$type": "app.atpage.pageItem#recordSubject",
        "ref": {"uri": post_uri(n), "cid": "bafypost"}
    })
}

fn post_uri(n: u32) -> String {
    format!("at://did:plc:author/app.bsky.feed.post/{}", tid(n))
}

fn link(url: &str) -> Value {
    json!({"$type": "app.atpage.pageItem#linkSubject", "uri": url})
}

fn item(did: &str, n: u32, subject: Value, labels: &[&str], min: i64) -> RawRecord {
    RawRecord {
        uri: format!("at://{did}/app.atpage.pageItem/{}", tid(n)),
        cid: format!("itemcid{n}"),
        value: json!({"page": page_uri(), "subject": subject, "labels": labels, "createdAt": at(min)}),
    }
}

fn review(did: &str, n: u32, target: &RawRecord, decision: &str, min: i64) -> RawRecord {
    RawRecord {
        uri: format!("at://{did}/app.atpage.pageReview/{}", tid(n)),
        cid: format!("reviewcid{n}"),
        value: json!({
            "page": page_uri(),
            "item": {"uri": target.uri, "cid": target.cid},
            "decision": decision,
            "createdAt": at(min),
        }),
    }
}

fn relabel(did: &str, n: u32, target: &RawRecord, labels: &[&str], min: i64) -> RawRecord {
    let mut r = review(did, n, target, "accept", min);
    r.value["labels"] = json!(labels);
    r
}

fn req(page: RawRecord, items: Vec<RawRecord>, reviews: Vec<RawRecord>) -> PageAssembleRequest {
    PageAssembleRequest {
        page,
        items,
        reviews,
        view: None,
        subject_times: vec![],
        hidden: vec![],
        now_ms: NOW,
    }
}

fn run(r: &PageAssembleRequest) -> PageAssembly {
    page_assemble(r).unwrap()
}

fn shown(out: &PageAssembly) -> Vec<&str> {
    out.entries.iter().map(|e| e.uri.as_str()).collect()
}

fn reason<'a>(out: &'a PageAssembly, rec: &RawRecord) -> Option<&'a str> {
    out.rejected
        .iter()
        .find(|r| r.uri == rec.uri)
        .map(|r| r.reason.as_str())
}

#[test]
fn now_is_the_documented_day() {
    assert_eq!(format_datetime_ms(NOW), "2026-11-16T00:00:00.000Z");
}

#[test]
fn closed_page_shows_the_owner_and_accepted_entries_only() {
    let p = page(json!({"collaboration": {"mode": "closed", "editors": [EDITOR]}}));
    let own = item(OWNER, 1, post(1), &[], 30);
    let ed = item(EDITOR, 2, post(2), &[], 20);
    let other = item(STRANGER, 3, post(3), &[], 10);
    let accepted = item(STRANGER, 4, post(4), &[], 5);
    let out = run(&req(
        p,
        vec![own.clone(), ed.clone(), other.clone(), accepted.clone()],
        vec![
            review(OWNER, 1, &accepted, "accept", 1),
            // Editors have no say while the page is closed.
            review(EDITOR, 2, &other, "accept", 1),
        ],
    ));
    assert_eq!(out.mode, "closed");
    assert!(out.editors.is_empty());
    assert_eq!(shown(&out), [accepted.uri.as_str(), own.uri.as_str()]);
    assert_eq!(reason(&out, &ed), Some("pending"));
    assert_eq!(reason(&out, &other), Some("pending"));
    assert_eq!(out.entries[0].reviewed_by.as_deref(), Some(OWNER));
}

#[test]
fn editors_count_and_the_owner_reviews_win() {
    let own = item(OWNER, 1, post(1), &[], 50);
    let ed_hidden = item(EDITOR, 2, post(2), &[], 40);
    let ed_kept = item(EDITOR, 3, post(3), &[], 30);
    let suggestion = item(STRANGER, 4, post(4), &[], 20);
    let out = run(&req(
        editors_page(),
        vec![
            own.clone(),
            ed_hidden.clone(),
            ed_kept.clone(),
            suggestion.clone(),
        ],
        vec![
            review(OWNER, 1, &ed_hidden, "hide", 10),
            // An editor cannot hide the owner's entry (and the ignored hide
            // must not populate `reviewed_by`).
            review(EDITOR, 2, &own, "hide", 5),
            // The owner's earlier accept beats the editor's later hide.
            review(OWNER, 3, &ed_kept, "accept", 15),
            review(EDITOR, 4, &ed_kept, "hide", 1),
            // Editors may accept suggestions.
            review(EDITOR, 5, &suggestion, "accept", 2),
        ],
    ));
    assert_eq!(out.mode, "editors");
    assert_eq!(out.editors, [EDITOR]);
    assert_eq!(
        shown(&out),
        [
            suggestion.uri.as_str(),
            ed_kept.uri.as_str(),
            own.uri.as_str()
        ]
    );
    assert_eq!(reason(&out, &ed_hidden), Some("hidden"));
    assert_eq!(out.entries[1].reviewed_by.as_deref(), Some(OWNER));
    assert_eq!(out.entries[0].reviewed_by.as_deref(), Some(EDITOR));
    assert_eq!(out.entries[2].reviewed_by, None);
}

#[test]
fn the_latest_review_of_the_same_rank_applies() {
    let ed = item(EDITOR, 1, post(1), &[], 50);
    let out = run(&req(
        editors_page(),
        vec![ed.clone()],
        vec![
            review(OWNER, 1, &ed, "hide", 20),
            review(OWNER, 2, &ed, "accept", 10),
        ],
    ));
    assert_eq!(shown(&out), [ed.uri.as_str()]);
    let out = run(&req(
        editors_page(),
        vec![ed.clone()],
        vec![
            review(OWNER, 1, &ed, "hide", 10),
            review(OWNER, 2, &ed, "accept", 20),
        ],
    ));
    assert_eq!(reason(&out, &ed), Some("hidden"));
}

#[test]
fn accepts_require_exact_version_while_hides_persist_and_unauthorized_reviews_are_ignored() {
    let ed_hidden = item(EDITOR, 1, post(1), &[], 50);
    let ed_kept = item(EDITOR, 3, post(3), &[], 45);
    let suggestion = item(STRANGER, 2, post(2), &[], 40);
    let mut stale_hide = review(OWNER, 1, &ed_hidden, "hide", 10);
    stale_hide.value["item"]["cid"] = json!("oldcid");
    let mut stale_accept = review(OWNER, 2, &suggestion, "accept", 10);
    stale_accept.value["item"]["cid"] = json!("oldcid");
    let mut other_page = review(OWNER, 3, &ed_kept, "hide", 5);
    other_page.value["page"] = json!(format!("at://{OWNER}/app.atpage.page/{}", tid(9)));
    let out = run(&req(
        editors_page(),
        vec![ed_hidden.clone(), ed_kept.clone(), suggestion.clone()],
        vec![
            stale_hide.clone(),
            stale_accept,
            other_page,
            review(STRANGER, 4, &ed_kept, "hide", 1),
            review(OWNER, 5, &ed_kept, "pin", 1),
        ],
    ));
    assert_eq!(shown(&out), [ed_kept.uri.as_str()]);
    assert_eq!(reason(&out, &ed_hidden), Some("hidden"));
    assert_eq!(reason(&out, &suggestion), Some("pending"));

    // An editor cannot unhide an item the owner hid at an earlier CID.
    let out = run(&req(
        editors_page(),
        vec![ed_hidden.clone()],
        vec![
            stale_hide.clone(),
            review(EDITOR, 6, &ed_hidden, "accept", 1),
        ],
    ));
    assert_eq!(reason(&out, &ed_hidden), Some("hidden"));

    // A newer accept by the owner for the new CID restores it.
    let out = run(&req(
        editors_page(),
        vec![ed_hidden.clone()],
        vec![stale_hide, review(OWNER, 7, &ed_hidden, "accept", 1)],
    ));
    assert_eq!(shown(&out), [ed_hidden.uri.as_str()]);
}

#[test]
fn a_restored_entry_stays_restored_when_its_author_edits_it() {
    let v1 = item(EDITOR, 1, post(1), &[], 50);
    let mut v2 = v1.clone();
    v2.cid = "editedcid".to_owned();
    let hide = review(OWNER, 1, &v1, "hide", 20);
    let restore = review(OWNER, 2, &v1, "accept", 10);
    // Hidden, then restored: the restored version shows, and so does a later edit.
    for shown_version in [&v1, &v2] {
        let out = run(&req(
            editors_page(),
            vec![shown_version.clone()],
            vec![hide.clone(), restore.clone()],
        ));
        assert_eq!(shown(&out), [v1.uri.as_str()]);
    }
    // Hidden again after the restore: the edit stays hidden.
    let out = run(&req(
        editors_page(),
        vec![v2.clone()],
        vec![hide.clone(), restore, review(OWNER, 3, &v1, "hide", 5)],
    ));
    assert_eq!(reason(&out, &v2), Some("hidden"));
    // An editor's accept does not lift the owner's hide from later versions.
    let out = run(&req(
        editors_page(),
        vec![v2.clone()],
        vec![hide, review(EDITOR, 4, &v1, "accept", 1)],
    ));
    assert_eq!(reason(&out, &v2), Some("hidden"));
}

#[test]
fn an_older_owner_accept_never_lifts_a_newer_editor_hide() {
    // The owner accepted v1; its author rewrote it (v2), an editor hid v2,
    // and a one-byte edit (v3) must not bring it back. On an open page that
    // reviews after posting, an entry shows unless it is hidden.
    let open =
        || page(json!({"collaboration": {"mode": "open", "editors": [EDITOR], "review": "post"}}));
    let v1 = item(STRANGER, 1, post(1), &[], 50);
    let mut v2 = v1.clone();
    v2.cid = "rewrittencid".to_owned();
    let mut v3 = v1.clone();
    v3.cid = "touchedcid".to_owned();
    let accept = review(OWNER, 1, &v1, "accept", 30);
    let hide = review(EDITOR, 2, &v2, "hide", 20);
    for version in [&v2, &v3] {
        let out = run(&req(
            open(),
            vec![version.clone()],
            vec![accept.clone(), hide.clone()],
        ));
        assert_eq!(reason(&out, version), Some("hidden"));
    }
    // A later accept, by an editor too, lifts an editor's hide.
    let out = run(&req(
        open(),
        vec![v3.clone()],
        vec![
            accept.clone(),
            hide.clone(),
            review(EDITOR, 3, &v3, "accept", 10),
        ],
    ));
    assert_eq!(shown(&out), [v1.uri.as_str()]);
    // A hide the owner overruled on its own version does not follow edits.
    let out = run(&req(
        open(),
        vec![v3.clone()],
        vec![review(OWNER, 4, &v2, "accept", 25), hide],
    ));
    assert_eq!(shown(&out), [v1.uri.as_str()]);
}

#[test]
fn an_editor_hide_of_another_version_never_overrules_the_owner_accept_of_this_one() {
    // The owner accepted the current version; an editor then hid an older (or
    // made-up) version. The owner always wins, even at the same instant.
    let p = || page(json!({"collaboration": {"mode": "editors", "editors": [EDITOR]}}));
    let current = item(STRANGER, 1, post(1), &[], 50);
    let mut old = current.clone();
    old.cid = "oldcid".to_owned();
    for hidden_at in [10, 20] {
        let out = run(&req(
            p(),
            vec![current.clone()],
            vec![
                review(OWNER, 1, &current, "accept", 20),
                review(EDITOR, 2, &old, "hide", hidden_at),
            ],
        ));
        assert_eq!(shown(&out), [current.uri.as_str()]);
    }
    // A later hide of another version by the owner still follows.
    let out = run(&req(
        p(),
        vec![current.clone()],
        vec![
            review(OWNER, 1, &current, "accept", 20),
            review(OWNER, 2, &old, "hide", 10),
        ],
    ));
    assert_eq!(reason(&out, &current), Some("hidden"));
}

#[test]
fn removed_editors_keep_only_accepted_entries() {
    let p = page(json!({"collaboration": {"mode": "editors", "editors": []}}));
    let kept = item(EDITOR, 1, post(1), &[], 50);
    let dropped = item(EDITOR, 2, post(2), &[], 40);
    let out = run(&req(
        p,
        vec![kept.clone(), dropped.clone()],
        vec![review(OWNER, 1, &kept, "accept", 10)],
    ));
    assert_eq!(shown(&out), [kept.uri.as_str()]);
    assert_eq!(reason(&out, &dropped), Some("pending"));
}

#[test]
fn open_pages_follow_the_review_policy() {
    let a = item(STRANGER, 1, post(1), &[], 50);
    let b = item(STRANGER, 2, post(2), &[], 40);
    let reviews = || {
        vec![
            review(EDITOR, 1, &a, "accept", 10),
            review(OWNER, 2, &b, "hide", 10),
        ]
    };
    let pre = page(json!({"collaboration": {"mode": "open", "editors": [EDITOR]}}));
    let out = run(&req(pre, vec![a.clone(), b.clone()], reviews()));
    assert_eq!(shown(&out), [a.uri.as_str()]);
    assert_eq!(reason(&out, &b), Some("hidden"));

    let c = item(STRANGER, 3, post(3), &[], 30);
    let post_review = page(json!({"collaboration": {"mode": "open", "review": "post"}}));
    let out = run(&req(
        post_review,
        vec![a.clone(), b.clone(), c.clone()],
        reviews(),
    ));
    // The editor list is empty here, so the editor's accept no longer applies,
    // but "post" shows unreviewed suggestions anyway.
    assert_eq!(shown(&out), [c.uri.as_str(), a.uri.as_str()]);
    assert_eq!(reason(&out, &b), Some("hidden"));
}

#[test]
fn a_counted_copy_replaces_its_original_and_keeps_the_credit() {
    let original = item(STRANGER, 1, post(1), &["qa"], 50);
    let mut copy = item(OWNER, 2, post(1), &["deep"], 5);
    copy.value["via"] = json!({"uri": original.uri, "cid": original.cid});
    // The original is accepted, but the copy takes its place.
    let out = run(&req(
        editors_page(),
        vec![original.clone(), copy.clone()],
        vec![review(OWNER, 1, &original, "accept", 10)],
    ));
    assert_eq!(shown(&out), [copy.uri.as_str()]);
    assert_eq!(reason(&out, &original), Some("replaced"));
    let e = &out.entries[0];
    assert_eq!(e.via.as_deref(), Some(original.uri.as_str()));
    assert_eq!(e.original_collector.as_deref(), Some(STRANGER));
    assert_eq!(e.labels, ["deep"], "the copy's own labels");
    // Collected at the original's time (its TID), not the copy's createdAt.
    let tid_ms = crate::core::feed::tid_timestamp_ms(&tid(1)).unwrap().min(NOW);
    assert_eq!(e.collected_at, format_datetime_ms(tid_ms));

    // A copy that is not counted does not replace anything.
    let mut stray = item(STRANGER, 3, post(1), &[], 5);
    stray.value["via"] = json!({"uri": original.uri, "cid": original.cid});
    let out = run(&req(
        editors_page(),
        vec![original.clone(), stray.clone()],
        vec![review(OWNER, 1, &original, "accept", 10)],
    ));
    assert_eq!(shown(&out), [original.uri.as_str()]);
    assert_eq!(reason(&out, &stray), Some("pending"));
}

#[test]
fn only_the_owner_or_an_editor_replaces_an_entry_and_only_that_version() {
    let open =
        || page(json!({"collaboration": {"mode": "open", "review": "post", "editors": [EDITOR]}}));
    let mine = item(OWNER, 1, post(1), &["qa"], 50);
    let theirs = item(STRANGER, 5, post(2), &[], 50);
    // A stranger's copy of the owner's entry (open page, published without
    // review) replaces nothing and does not borrow its date.
    let mut grab = item(STRANGER, 2, post(1), &[], 60);
    grab.value["via"] = json!({"uri": mine.uri, "cid": mine.cid});
    let out = run(&req(open(), vec![mine.clone(), grab.clone()], vec![]));
    assert_eq!(shown(&out), [mine.uri.as_str()]);
    assert_eq!(
        out.entries[0].also_collected,
        std::slice::from_ref(&grab.uri)
    );
    // An editor's copy cannot replace the owner's entry either.
    let mut ed = item(EDITOR, 3, post(1), &[], 60);
    ed.value["via"] = json!({"uri": mine.uri, "cid": mine.cid});
    let out = run(&req(open(), vec![mine.clone(), ed.clone()], vec![]));
    assert!(reason(&out, &mine).is_none());
    // An editor's copy replaces a stranger's entry only at the version it
    // names and for the same subject.
    let mut other_version = item(EDITOR, 6, post(2), &[], 60);
    other_version.value["via"] = json!({"uri": theirs.uri, "cid": "bafyother"});
    let mut other_subject = item(EDITOR, 7, post(3), &[], 60);
    other_subject.value["via"] = json!({"uri": theirs.uri, "cid": theirs.cid});
    let out = run(&req(
        open(),
        vec![theirs.clone(), other_version, other_subject],
        vec![],
    ));
    assert!(reason(&out, &theirs).is_none(), "not replaced");
    let mut copy = item(EDITOR, 8, post(2), &[], 60);
    copy.value["via"] = json!({"uri": theirs.uri, "cid": theirs.cid});
    let out = run(&req(open(), vec![theirs.clone(), copy.clone()], vec![]));
    assert_eq!(reason(&out, &theirs), Some("replaced"));
}

#[test]
fn a_backdated_duplicate_never_takes_over_the_owners_entry() {
    let mine = item(OWNER, 1, post(1), &["qa"], 50);
    let mut early = item(STRANGER, 2, post(1), &[], 50);
    early.value["createdAt"] = json!("0001-01-01T00:00:00.000Z");
    early.value["title"] = json!("hijacked");
    let open = page(json!({"collaboration": {"mode": "open", "review": "post"}}));
    let out = run(&req(open, vec![mine.clone(), early.clone()], vec![]));
    assert_eq!(shown(&out), [mine.uri.as_str()]);
    assert_eq!(out.entries[0].collector, OWNER);
    // Accepted contributions rank below the owner and editors too.
    let out = run(&req(
        editors_page(),
        vec![mine.clone(), early.clone()],
        vec![review(OWNER, 1, &early, "accept", 60)],
    ));
    assert_eq!(shown(&out), [mine.uri.as_str()]);
}

#[test]
fn the_same_subject_shows_once_with_labels_merged() {
    let first = item(EDITOR, 1, post(1), &["qa"], 50);
    let second = item(OWNER, 2, post(1), &["intro", "qa"], 10);
    let l1 = item(
        OWNER,
        3,
        link("HTTPS://Example.com:443?utm_source=x&id=7#top"),
        &[],
        40,
    );
    let l2 = item(
        EDITOR,
        4,
        link("https://example.com/?id=7&fbclid=abc"),
        &["deep"],
        30,
    );
    let out = run(&req(
        editors_page(),
        vec![first.clone(), second.clone(), l1.clone(), l2.clone()],
        vec![],
    ));
    // Owner beats editor even when the editor collected earlier.
    assert_eq!(shown(&out), [second.uri.as_str(), l1.uri.as_str()]);
    let post_entry = &out.entries[0];
    assert_eq!(post_entry.subject_key, post_uri(1));
    assert_eq!(post_entry.labels, ["intro", "qa"], "page label order");
    assert_eq!(post_entry.collector, OWNER);
    assert_eq!(post_entry.also_collected, std::slice::from_ref(&first.uri));
    let link_entry = &out.entries[1];
    assert_eq!(link_entry.subject_key, "https://example.com/?id=7");
    assert_eq!(link_entry.also_collected, std::slice::from_ref(&l2.uri));
    assert_eq!(link_entry.labels, ["deep"]);
    assert!(out.rejected.is_empty());
}

#[test]
fn owner_excluded_from_editors_and_duplicate_labels_respect_authority_and_overrides() {
    let p = page(
        json!({"collaboration": {"mode": "open", "review": "post", "editors": [OWNER, EDITOR]}}),
    );
    let own = item(OWNER, 1, post(1), &["intro"], 30);
    let stranger_dup = item(STRANGER, 2, post(1), &["qa", "deep"], 20);
    let ed_dup = item(EDITOR, 3, post(1), &["deep"], 10);
    // Stranger labels must not pollute owner/editor entries, while editor's merge.
    let out = run(&req(
        p.clone(),
        vec![own.clone(), stranger_dup.clone(), ed_dup.clone()],
        vec![],
    ));
    assert_eq!(out.editors, [EDITOR]);
    assert_eq!(out.entries[0].uri, own.uri);
    assert_eq!(out.entries[0].labels, ["intro", "deep"]);

    // Explicit review label override (including empty) is not overridden by duplicates.
    let mut clear = relabel(OWNER, 1, &own, &[], 5);
    clear.value["decision"] = json!("none");
    let out = run(&req(
        p,
        vec![own.clone(), stranger_dup, ed_dup],
        vec![clear],
    ));
    assert!(out.entries[0].labels.is_empty());
}

#[test]
fn via_self_copy_future_tid_and_untrusted_credit_are_handled() {
    let open = page(json!({"collaboration": {"mode": "open", "review": "post"}}));
    // Self-copy must not replace itself or expose `via`/`originalCollector`.
    let mut self_copy = item(OWNER, 1, post(1), &[], 30);
    self_copy.value["via"] = json!({"uri": self_copy.uri, "cid": self_copy.cid});
    // Stranger cannot spoof `via`/`originalCollector`.
    let mut spoof = item(STRANGER, 2, post(2), &[], 20);
    spoof.value["via"] =
        json!({"uri": format!("at://{OWNER}/app.atpage.pageItem/{}", tid(99)), "cid": "bafyfake"});
    // Owner copy referencing a far-future TID falls back to the copy's `createdAt`.
    let mut future_via = item(OWNER, 3, post(3), &[], 15);
    future_via.value["via"] = json!({
        "uri": format!("at://{STRANGER}/app.atpage.pageItem/7zzzzzzzzzzzz"),
        "cid": "bafyfuture"
    });
    let out = run(&req(
        open,
        vec![self_copy.clone(), spoof.clone(), future_via.clone()],
        vec![],
    ));
    assert_eq!(
        shown(&out),
        [
            future_via.uri.as_str(),
            spoof.uri.as_str(),
            self_copy.uri.as_str()
        ]
    );
    assert_eq!(out.entries[0].collected_at, at(15));
    assert_eq!(out.entries[0].original_collector.as_deref(), Some(STRANGER));
    assert_eq!(out.entries[1].via, None);
    assert_eq!(out.entries[1].original_collector, None);
    assert_eq!(out.entries[2].via, None);
    assert_eq!(out.entries[2].original_collector, None);
}

#[test]
fn over_limit_protects_higher_tier_and_positioned_entries() {
    let open = page(json!({"collaboration": {"mode": "open", "review": "post"}}));
    let old_owner = item(OWNER, 1, post(1), &[], 50_000);
    let positioned_stranger = item(STRANGER, 2, post(2), &[], 40_000);
    let mut items = vec![old_owner.clone(), positioned_stranger.clone()];
    for n in 0..MAX_PAGE_ENTRIES as u32 {
        items.push(item(STRANGER, n + 10, post(n + 10), &[], i64::from(n) + 1));
    }
    let out = run(&req(
        open,
        items,
        vec![reorder(OWNER, 1, &positioned_stranger, "a1", 5)],
    ));
    assert_eq!(out.entries.len(), MAX_PAGE_ENTRIES);
    assert!(out.entries.iter().any(|e| e.uri == old_owner.uri));
    assert!(out.entries.iter().any(|e| e.uri == positioned_stranger.uri));
    assert_eq!(reason(&out, &old_owner), None);
    assert_eq!(reason(&out, &positioned_stranger), None);
}

#[test]
fn labels_come_from_reviews_and_group_in_page_order() {
    let a = item(OWNER, 1, post(1), &["qa", "intro", "nope"], 10);
    let b = item(EDITOR, 2, post(2), &["intro"], 20);
    let c = item(EDITOR, 3, post(3), &["qa"], 30);
    let d = item(OWNER, 4, post(4), &[], 40);
    let p = page(json!({
        "collaboration": {"mode": "editors", "editors": [EDITOR]},
        "view": {"groupBy": "label"}
    }));
    let out = run(&req(
        p,
        vec![a.clone(), b.clone(), c.clone(), d.clone()],
        // The override replaces c's labels; an empty one clears b's.
        vec![
            relabel(OWNER, 1, &c, &["deep"], 5),
            relabel(EDITOR, 2, &b, &[], 5),
        ],
    ));
    assert_eq!(out.view.group_by, "label");
    let uris = shown(&out);
    assert_eq!(uris, [&a.uri, &b.uri, &c.uri, &d.uri].map(String::as_str));
    assert_eq!(out.entries[0].labels, ["intro", "qa"]);
    assert_eq!(out.entries[2].labels, ["deep"]);
    let groups: Vec<(Option<&str>, &[u32])> = out
        .groups
        .iter()
        .map(|g| (g.label.as_deref(), g.entries.as_slice()))
        .collect();
    assert_eq!(
        groups,
        [
            (Some("intro"), &[0][..]),
            (Some("deep"), &[2][..]),
            (Some("qa"), &[0][..]),
            (None, &[1, 3][..]),
        ]
    );
}

#[test]
fn sorting_by_subject_time_with_viewer_overrides() {
    let a = item(OWNER, 1, post(1), &[], 10);
    let b = item(OWNER, 2, post(2), &[], 20);
    let c = item(OWNER, 3, link("https://example.com/c"), &[], 30);
    let p = page(json!({"view": {"sort": "subjectTime", "direction": "sideways"}}));
    let mut r = req(p, vec![a.clone(), b.clone(), c.clone()], vec![]);
    r.subject_times = vec![
        SubjectTime {
            subject: post_uri(1),
            time: at(100),
        },
        SubjectTime {
            subject: post_uri(2),
            time: "not a time".into(),
        },
    ];
    let out = run(&r);
    assert_eq!(
        (out.view.sort.as_str(), out.view.direction.as_str()),
        ("subjectTime", "desc")
    );
    // b falls back to its collected time (20 min ago), a is 100 min old.
    assert_eq!(shown(&out), [&b.uri, &c.uri, &a.uri].map(String::as_str));
    assert_eq!(out.entries[2].sort_at, at(100));
    assert_eq!(out.entries[2].collected_at, at(10));

    r.view = Some(ViewPrefs {
        group_by: None,
        sort: Some("collectedAt".into()),
        direction: Some("asc".into()),
    });
    let out = run(&r);
    assert_eq!(shown(&out), [&c.uri, &b.uri, &a.uri].map(String::as_str));
    assert_eq!(out.groups.len(), 1);
    assert_eq!(out.groups[0].entries, [0, 1, 2]);
}

#[test]
fn hidden_items_and_subjects_let_a_visible_duplicate_take_over() {
    let first = item(EDITOR, 1, post(1), &[], 50);
    let second = item(OWNER, 2, post(1), &[], 10);
    let other = item(OWNER, 3, post(2), &[], 20);
    let mut r = req(
        editors_page(),
        vec![first.clone(), second.clone(), other.clone()],
        vec![],
    );
    r.hidden = vec![first.uri.clone(), post_uri(2)];
    let out = run(&r);
    assert_eq!(shown(&out), [second.uri.as_str()]);
    assert!(out.entries[0].also_collected.is_empty());
    assert_eq!(reason(&out, &first), Some("viewerHidden"));
    assert_eq!(reason(&out, &other), Some("viewerHidden"));
}

#[test]
fn foreign_invalid_and_repeated_records_are_reported() {
    let ok = item(OWNER, 1, post(1), &[], 10);
    let mut foreign = item(OWNER, 2, post(2), &[], 10);
    foreign.value["page"] = json!(format!("at://{OWNER}/app.atpage.page/{}", tid(9)));
    let mut bad = item(OWNER, 3, post(3), &[], 10);
    bad.value["subject"] = json!({"$type": "app.atpage.pageItem#videoSubject"});
    let mut wrong_collection = item(OWNER, 4, post(4), &[], 10);
    wrong_collection.uri = format!("at://{OWNER}/app.bsky.feed.post/{}", tid(4));
    let out = run(&req(
        page(json!({})),
        vec![
            ok.clone(),
            ok.clone(),
            foreign.clone(),
            bad.clone(),
            wrong_collection.clone(),
        ],
        vec![],
    ));
    assert_eq!(shown(&out), [ok.uri.as_str()]);
    let reasons: Vec<(&str, &str)> = out
        .rejected
        .iter()
        .map(|r| (r.uri.as_str(), r.reason.as_str()))
        .collect();
    let mut expected = vec![
        (ok.uri.as_str(), "duplicate"),
        (foreign.uri.as_str(), "otherPage"),
        (bad.uri.as_str(), "invalid"),
        (wrong_collection.uri.as_str(), "invalid"),
    ];
    expected.sort();
    assert_eq!(reasons, expected);
    assert!(out
        .rejected
        .iter()
        .any(|r| r.detail.as_deref() == Some("unknown subject type")));
}

#[test]
fn an_unusable_page_is_an_error() {
    let mut p = page(json!({}));
    p.value["labels"] = json!([{"id": "a", "name": "A"}, {"id": "a", "name": "B"}]);
    let err = page_assemble(&req(p, vec![], vec![])).unwrap_err();
    assert_eq!(err, Invalid("page: duplicate label id \"a\"".into()));
    let mut p = page(json!({}));
    p.uri = format!("at://{OWNER}/app.bsky.feed.post/{}", tid(0));
    assert!(page_assemble(&req(p, vec![], vec![])).is_err());
    // Malformed editors are skipped, not fatal.
    let mut p = page(json!({"collaboration": {"mode": "editors", "editors": ["did:", EDITOR]}}));
    assert_eq!(run(&req(p.clone(), vec![], vec![])).editors, [EDITOR]);
    p.value["collaboration"]["editors"] = json!(["did:plc:bad did"]);
    assert!(run(&req(p, vec![], vec![])).editors.is_empty());
    let many = vec![item(OWNER, 1, post(1), &[], 1); MAX_PAGE_INPUT_RECORDS + 1];
    assert!(page_assemble(&req(page(json!({})), many, vec![])).is_err());
}

#[test]
fn beyond_the_limit_the_most_recently_collected_win() {
    let items: Vec<RawRecord> = (0..MAX_PAGE_ENTRIES as u32 + 2)
        .map(|n| item(OWNER, n + 1, post(n + 1), &[], i64::from(n) + 1))
        .collect();
    let out = run(&req(page(json!({})), items.clone(), vec![]));
    assert_eq!(out.entries.len(), MAX_PAGE_ENTRIES);
    let over: Vec<&str> = out
        .rejected
        .iter()
        .filter(|r| r.reason == "overLimit")
        .map(|r| r.uri.as_str())
        .collect();
    let oldest = &items[items.len() - 2..];
    let mut expected: Vec<&str> = oldest.iter().map(|r| r.uri.as_str()).collect();
    expected.sort();
    assert_eq!(over, expected);
}

#[test]
fn an_item_dated_ahead_waits_for_its_time() {
    // `at(min)` is `min` minutes before now: negative is ahead. Within the
    // clock skew allowance an item counts as collected now; further ahead it
    // is not shown (it would stay the newest on every view, and outlive every
    // other entry at the page's limit).
    let skewed = item(OWNER, 1, post(1), &[], -5);
    let ahead = item(OWNER, 2, post(2), &[], -60 * 24 * 365);
    let older = item(OWNER, 3, post(3), &[], 10);
    let out = run(&req(
        page(json!({})),
        vec![skewed.clone(), ahead.clone(), older.clone()],
        vec![],
    ));
    assert_eq!(reason(&out, &ahead), Some("future"));
    assert_eq!(reason(&out, &skewed), None);
    assert_eq!(out.entries.len(), 2);
    let e = out.entries.iter().find(|e| e.uri == skewed.uri).unwrap();
    assert_eq!(e.collected_at, format_datetime_ms(NOW));
}

#[test]
fn canonical_urls() {
    let c = |s: &str| canonical_url(s);
    assert_eq!(
        c("https://example.com").as_deref(),
        Some("https://example.com/")
    );
    assert_eq!(
        c(" HTTP://Example.COM:80/A/b/?x=1&utm_medium=y&UTM_Campaign=z#frag").as_deref(),
        Some("http://example.com/A/b/?x=1")
    );
    assert_eq!(
        c("https://example.com:8443?gclid=1").as_deref(),
        Some("https://example.com:8443/")
    );
    assert_eq!(
        c("https://example.com/a?&b=2&&c").as_deref(),
        Some("https://example.com/a?b=2&c")
    );
    assert_eq!(c("ftp://example.com/x"), None);
    assert_eq!(c("javascript:alert(1)"), None);
    assert_eq!(c("https:///path"), None);
    assert_eq!(c("https://exa mple.com/"), None);
    // Userinfo, backslashes, empty or non-numeric ports and control
    // characters would let one link be spelled to look like another host.
    assert_eq!(c("https://user@evil.example/"), None);
    assert_eq!(c("https://good.example\\@evil.example/"), None);
    assert_eq!(c("https://example.com:/"), None);
    assert_eq!(c("https://example.com:8x/"), None);
    assert_eq!(c("https://example.com:99999/"), None);
    assert_eq!(c("https://exa\u{7}mple.com/"), None);
    assert_eq!(c("https://[::1]:443/x").as_deref(), Some("https://[::1]/x"));
}

#[test]
fn links_must_be_canonical_http_urls() {
    let ok = item(OWNER, 1, link("https://example.com/a"), &[], 30);
    let userinfo = item(OWNER, 2, link("https://user@example.com/"), &[], 20);
    let spaced = item(OWNER, 3, link("https://example.com/a b"), &[], 10);
    let empty_host = item(OWNER, 4, link("https://:443/"), &[], 5);
    let out = run(&req(
        page(json!({})),
        vec![
            ok.clone(),
            userinfo.clone(),
            spaced.clone(),
            empty_host.clone(),
        ],
        vec![],
    ));
    assert_eq!(shown(&out), [ok.uri.as_str()]);
    for bad in [&userinfo, &spaced, &empty_host] {
        assert_eq!(
            reason(&out, bad),
            Some("invalid"),
            "{}",
            bad.value["subject"]["uri"]
        );
    }
}

fn reorder(did: &str, n: u32, target: &RawRecord, position: &str, min: i64) -> RawRecord {
    let mut r = review(did, n, target, "none", min);
    r.value["position"] = json!(position);
    r
}

#[test]
fn a_copy_keeps_its_originals_place_in_a_manual_order() {
    let p = page(json!({
        "view": {"sort": "manual"},
        "collaboration": {"mode": "open"},
    }));
    let first = item(OWNER, 1, post(1), &[], 50);
    let original = item(STRANGER, 2, post(2), &[], 40);
    let last = item(OWNER, 3, post(3), &[], 30);
    let mut copy = item(OWNER, 4, post(2), &[], 5);
    copy.value["via"] = json!({"uri": original.uri, "cid": original.cid});
    let mut stray = item(STRANGER, 5, post(2), &[], 5);
    stray.value["via"] = json!({"uri": original.uri, "cid": original.cid});
    let reviews = vec![
        review(OWNER, 1, &original, "accept", 20),
        reorder(OWNER, 2, &first, "a", 10),
        reorder(OWNER, 3, &original, "b", 10),
        reorder(OWNER, 4, &last, "c", 10),
    ];
    let out = run(&req(
        p.clone(),
        vec![first.clone(), original.clone(), last.clone(), copy.clone()],
        reviews.clone(),
    ));
    assert_eq!(
        shown(&out),
        [first.uri.as_str(), copy.uri.as_str(), last.uri.as_str()]
    );
    assert_eq!(out.entries[1].position.as_deref(), Some("b"));
    // A copy its collector may not make does not take the original's place.
    let out = run(&req(
        p,
        vec![first, original.clone(), last, stray.clone()],
        reviews,
    ));
    assert_eq!(reason(&out, &original), None);
    assert!(out
        .entries
        .iter()
        .all(|e| e.uri != stray.uri || e.position.is_none()));
}

#[test]
fn relabeling_and_ordering_never_accept_or_hide() {
    let ed = item(EDITOR, 1, post(1), &["qa"], 50);
    let suggestion = item(STRANGER, 2, post(2), &[], 40);
    let mut owner_relabel = relabel(OWNER, 1, &ed, &["deep"], 5);
    owner_relabel.value["decision"] = json!("none");
    let out = run(&req(
        page(json!({"collaboration": {"mode": "open", "editors": [EDITOR]}})),
        vec![ed.clone(), suggestion.clone()],
        vec![
            // An editor hides; the owner's later relabel does not undo it.
            review(EDITOR, 2, &ed, "hide", 10),
            owner_relabel,
            // Positioning a suggestion does not accept it.
            reorder(OWNER, 3, &suggestion, "a0", 1),
        ],
    ));
    assert_eq!(reason(&out, &ed), Some("hidden"));
    assert_eq!(reason(&out, &suggestion), Some("pending"));

    // Without the hide, the relabel applies and the editor's later hide still wins.
    let mut owner_relabel = relabel(OWNER, 1, &ed, &["deep"], 20);
    owner_relabel.value["decision"] = json!("none");
    let out = run(&req(
        editors_page(),
        vec![ed.clone()],
        vec![owner_relabel.clone()],
    ));
    assert_eq!(out.entries[0].labels, ["deep"]);
    assert_eq!(out.entries[0].reviewed_by.as_deref(), Some(OWNER));
    let out = run(&req(
        editors_page(),
        vec![ed.clone()],
        vec![owner_relabel, review(EDITOR, 2, &ed, "hide", 10)],
    ));
    assert_eq!(reason(&out, &ed), Some("hidden"));
}

#[test]
fn manual_order_by_position_then_oldest_collected() {
    let a = item(OWNER, 1, post(1), &[], 10);
    let b = item(OWNER, 2, post(2), &[], 20);
    let c = item(EDITOR, 3, post(3), &[], 30);
    let d = item(OWNER, 4, post(4), &[], 40);
    let p = page(json!({
        "collaboration": {"mode": "editors", "editors": [EDITOR]},
        "view": {"sort": "manual", "direction": "desc"}
    }));
    let out = run(&req(
        p,
        vec![a.clone(), b.clone(), c.clone(), d.clone()],
        vec![
            reorder(OWNER, 1, &a, "a5", 5),
            reorder(OWNER, 2, &c, "a1", 5),
            // The editor's later position loses to the owner's.
            reorder(EDITOR, 3, &c, "a9", 1),
            reorder(EDITOR, 4, &b, "a3", 1),
        ],
    ));
    assert_eq!(out.view.sort, "manual");
    // c (a1), b (a3), a (a5), then d (no position); direction does not apply.
    assert_eq!(
        shown(&out),
        [&c.uri, &b.uri, &a.uri, &d.uri].map(String::as_str)
    );
    assert_eq!(out.entries[0].position.as_deref(), Some("a1"));
    assert_eq!(out.entries[3].position, None);
    // Unpositioned entries: oldest collected first.
    let out = run(&req(
        page(json!({"view": {"sort": "manual"}})),
        vec![a.clone(), d.clone()],
        vec![],
    ));
    assert_eq!(shown(&out), [&d.uri, &a.uri].map(String::as_str));
}

fn fixtures_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/core/fixtures/page.json")
}

/// Runs one golden case (shared with the WASM test). Errors are `{"error": message}`.
pub(crate) fn run_case(f: &str, input: &Value) -> Value {
    match f {
        "assemble" => match page_assemble(&serde_json::from_value(input.clone()).unwrap()) {
            Ok(v) => serde_json::to_value(v).unwrap(),
            Err(e) => json!({"error": e.0}),
        },
        other => panic!("unknown fn {other}"),
    }
}

#[test]
fn golden_fixtures() {
    let path = fixtures_path();
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let update = std::env::var_os("UPDATE_GOLDENS").is_some();
    let cases = doc["cases"].as_array_mut().unwrap();
    assert!(!cases.is_empty());
    for case in cases.iter_mut() {
        let got = run_case(case["fn"].as_str().unwrap(), &case["input"]);
        if update {
            case["output"] = got;
        } else {
            assert_eq!(got, case["output"], "golden case {}", case["name"]);
        }
    }
    if update {
        std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap() + "\n").unwrap();
    }
}

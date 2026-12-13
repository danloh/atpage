use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{json, Value};

use super::*;
use crate::core::time::{format_datetime_ms, parse_datetime_ms};

const NOW: i64 = 1_794_528_000_000; // 2026-11-13T00:00:00Z

/// Encodes a TID (53 bits of microseconds, 10 bits of clock id).
fn tid(ms: i64, clock: u64) -> String {
    const ALPHABET: &[u8] = b"234567abcdefghijklmnopqrstuvwxyz";
    let v = (u64::try_from(ms).unwrap() * 1000) << 10 | clock;
    (0..13)
        .rev()
        .map(|i| char::from(ALPHABET[((v >> (5 * i)) & 31) as usize]))
        .collect()
}

fn rule(nsid: &str, time_field: Option<&str>) -> CollectionRule {
    CollectionRule {
        nsid: nsid.into(),
        time: TimeRule {
            field: time_field.map(Into::into),
        },
        visibility: Vec::new(),
        announcement: None,
        tid_keys: false,
        unordered_keys: false,
    }
}

fn rec(did: &str, collection: &str, rkey: &str, value: Value) -> RawRecord {
    RawRecord {
        uri: format!("at://{did}/{collection}/{rkey}"),
        cid: format!("cid-{rkey}"),
        value,
    }
}

#[test]
fn tid_timestamps() {
    let ms = parse_datetime_ms("2025-06-16T15:01:15.238Z").unwrap();
    assert_eq!(tid_timestamp_ms(&tid(ms, 7)), Some(ms));
    assert_eq!(tid_timestamp_ms(&tid(0, 0)), Some(0));
    // A live WhiteWind entry key (its createdAt is 15:01:15.238Z: the key was
    // minted earlier, which is why catalog time fields take precedence).
    assert_eq!(
        tid_timestamp_ms("3lrqaabjjrz27")
            .map(format_datetime_ms)
            .as_deref(),
        Some("2025-06-16T14:52:45.660Z")
    );
    assert_eq!(tid_timestamp_ms("self"), None);
    assert_eq!(tid_timestamp_ms("3lrqaabjjrz2"), None);
}

#[test]
fn sort_time_falls_back_to_tid_and_is_capped() {
    let k = tid(NOW - 60_000, 0);
    let uri = format!("at://did:plc:a/x.y.z/{k}");
    let t = |s: &str| key::sort_ms(Some(s), &uri, NOW);
    assert_eq!(t("2026-11-12T00:00:00Z"), Some(NOW - 86_400_000));
    assert_eq!(t("2099-01-01T00:00:00Z"), Some(NOW), "future capped at now");
    assert_eq!(t("yesterday"), Some(NOW - 60_000), "invalid: TID");
    assert_eq!(key::sort_ms(None, &uri, NOW), Some(NOW - 60_000));
    assert_eq!(key::sort_ms(None, "at://did:plc:a/x.y.z/self", NOW), None);
    assert_eq!(key::sort_ms(None, "not a uri", NOW), None);
}

#[test]
fn get_field_walks_objects_only() {
    let v = json!({"a": {"b": 1}, "arr": [{"x": 1}]});
    assert_eq!(get_field(&v, "a.b"), Some(&json!(1)));
    assert_eq!(get_field(&v, "a.c"), None);
    assert_eq!(get_field(&v, "arr.0"), None);
}

fn entry(uri: &str, time: &str) -> MergeEntry {
    MergeEntry {
        uri: uri.into(),
        time: Some(time.into()),
        announcement: None,
    }
}

#[test]
fn merge_interleaves_and_waits_for_live_sources() {
    let a = MergeSource {
        entries: vec![
            entry("at://did:plc:a/p/1", "2026-11-12T10:00:00Z"),
            entry("at://did:plc:a/p/2", "2026-11-12T08:00:00Z"),
        ],
        exhausted: false,
    };
    let b = MergeSource {
        entries: vec![
            entry("at://did:plc:b/d/1", "2026-11-12T09:00:00Z"),
            entry("at://did:plc:b/d/2", "2026-11-12T07:00:00Z"),
        ],
        exhausted: true,
    };
    let out = merge(&MergeInput {
        sources: vec![a, b],
        limit: 10,
        now_ms: NOW,
        hide: vec![],
    })
    .unwrap();
    // a/2 is emitted, then a is empty but live: b/2 must wait.
    let got: Vec<_> = out.items.iter().map(|i| (i.source, i.index)).collect();
    assert_eq!(got, vec![(0, 0), (1, 0), (0, 1)]);
    assert_eq!(out.taken, vec![2, 1]);
    assert_eq!(out.needs, vec![0]);
    assert!(!out.done);
    assert_eq!(out.items[0].sort_at, "2026-11-12T10:00:00.000Z");
}

#[test]
fn merge_hides_announcements_and_duplicates() {
    let post = "at://did:plc:a/app.bsky.feed.post/3kpost";
    let mut doc = entry(
        "at://did:plc:a/pub.leaflet.document/3kdoc",
        "2026-11-12T09:00:00Z",
    );
    doc.announcement = Some(post.into());
    let out = merge(&MergeInput {
        sources: vec![
            MergeSource {
                entries: vec![
                    entry(post, "2026-11-12T10:00:00Z"),
                    entry(
                        "at://did:plc:c/app.bsky.feed.post/x",
                        "2026-11-12T08:00:00Z",
                    ),
                ],
                exhausted: true,
            },
            MergeSource {
                entries: vec![
                    doc,
                    entry(
                        "at://did:plc:c/app.bsky.feed.post/x",
                        "2026-11-12T08:00:00Z",
                    ),
                ],
                exhausted: true,
            },
        ],
        limit: 10,
        now_ms: NOW,
        hide: vec![],
    })
    .unwrap();
    let got: Vec<_> = out.items.iter().map(|i| (i.source, i.index)).collect();
    assert_eq!(got, vec![(1, 0), (0, 1)]);
    assert_eq!(out.taken, vec![2, 2]);
    assert!(out.done && out.needs.is_empty());
}

#[test]
fn merge_respects_limit_and_rejects_bad_limits() {
    let src = MergeSource {
        entries: (0..5)
            .map(|i| {
                entry(
                    &format!("at://did:plc:a/p/{i}"),
                    &format!("2026-11-12T0{}:00:00Z", 9 - i),
                )
            })
            .collect(),
        exhausted: false,
    };
    let input = MergeInput {
        sources: vec![src],
        limit: 2,
        now_ms: NOW,
        hide: vec![],
    };
    let out = merge(&input).unwrap();
    assert_eq!(out.items.len(), 2);
    assert!(out.needs.is_empty() && !out.done);
    for limit in [0, MAX_LIMIT + 1] {
        assert!(merge(&MergeInput {
            limit,
            ..input.clone()
        })
        .is_err());
    }
}

/// In-memory repos answering `listRecords` like a PDS: newest record key
/// first, `cursor` = last key of the page, empty page at the end.
struct Pds {
    repos: Vec<(String, String, Vec<RawRecord>)>,
}

impl Pds {
    fn list(&self, did: &str, collection: &str, cursor: Option<&str>, size: usize) -> FetchedPage {
        let (_, _, recs) = self
            .repos
            .iter()
            .find(|(d, c, _)| d == did && c == collection)
            .unwrap();
        let mut sorted = recs.clone();
        sorted.sort_by(|a, b| b.uri.cmp(&a.uri));
        let records: Vec<_> = sorted
            .into_iter()
            .filter(|r| cursor.is_none_or(|c| r.uri.rsplit('/').next().unwrap() < c))
            .take(size)
            .collect();
        FetchedPage {
            cursor: cursor.map(Into::into),
            next: records
                .last()
                .map(|r| r.uri.rsplit('/').next().unwrap().to_owned()),
            records,
        }
    }

    /// One AtFeed page, the way the data layer runs it.
    fn page(
        &self,
        rules: &[CollectionRule],
        cursor: Option<String>,
        limit: u32,
        size: usize,
    ) -> PageOutput {
        let refs = self
            .repos
            .iter()
            .map(|(d, c, _)| SourceRef {
                did: d.clone(),
                collection: c.clone(),
            })
            .collect();
        let plan = page_plan(&PlanInput {
            cursor: cursor.clone(),
            sources: refs,
            collections: Vec::new(),
            now_ms: None,
        })
        .unwrap();
        let mut sources: Vec<SourceInput> = plan
            .iter()
            .map(|s| SourceInput {
                did: s.did.clone(),
                collection: s.collection.clone(),
                pages: if s.done {
                    vec![]
                } else {
                    vec![self.list(&s.did, &s.collection, s.start.as_deref(), size)]
                },
            })
            .collect();
        for _ in 0..50 {
            let out = page(&PageInput {
                collections: rules.to_vec(),
                now_ms: NOW,
                cursor: cursor.clone(),
                limit,
                sources: sources.clone(),
            })
            .unwrap();
            if out.needs.is_empty() {
                return out;
            }
            for n in &out.needs {
                let s = sources
                    .iter_mut()
                    .find(|s| s.did == n.did && s.collection == n.collection)
                    .unwrap();
                s.pages
                    .push(self.list(&n.did, &n.collection, Some(&n.cursor), size));
            }
        }
        panic!("page did not settle");
    }

    fn walk(&self, rules: &[CollectionRule], limit: u32, size: usize) -> Vec<String> {
        let mut uris = Vec::new();
        let mut cursor = None;
        for _ in 0..1000 {
            let out = self.page(rules, cursor, limit, size);
            assert!(out.items.len() <= limit as usize);
            uris.extend(out.items.into_iter().map(|i| i.uri));
            match out.cursor {
                Some(c) => cursor = Some(c),
                None => return uris,
            }
        }
        panic!("feed did not end");
    }
}

/// Deterministic pseudo-random numbers (LCG).
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

fn random_pds(seed: u64, repos: usize, max_records: u64) -> Pds {
    let mut rng = Lcg(seed);
    let collections = ["pub.leaflet.document", "com.whtwnd.blog.entry"];
    let mut out = Vec::new();
    for r in 0..repos {
        let did = format!("did:plc:repo{r:02}");
        for c in collections {
            let n = rng.next(max_records + 1);
            let recs = (0..n)
                .map(|_| {
                    let ms = NOW - 1 - i64::try_from(rng.next(30 * 86_400_000)).unwrap();
                    let key = tid(ms, rng.next(1024));
                    // Time field equal to the TID time, so record-key order is time order.
                    rec(&did, c, &key, json!({"createdAt": format_datetime_ms(ms)}))
                })
                .collect();
            out.push((did.clone(), c.to_owned(), recs));
        }
    }
    Pds { repos: out }
}

fn rules() -> Vec<CollectionRule> {
    vec![
        rule("pub.leaflet.document", Some("createdAt")),
        rule("com.whtwnd.blog.entry", Some("createdAt")),
    ]
}

#[test]
fn paging_yields_every_record_once_in_order() {
    for seed in 1..=12u64 {
        let pds = random_pds(seed, 1 + (seed as usize % 5), 1 + seed * 3);
        let mut expected: Vec<(i64, String)> = pds
            .repos
            .iter()
            .flat_map(|(_, _, r)| r)
            .map(|r| {
                (
                    parse_datetime_ms(r.value["createdAt"].as_str().unwrap()).unwrap(),
                    r.uri.clone(),
                )
            })
            .collect();
        expected.sort_by(|a, b| b.cmp(a));
        let expected: Vec<String> = expected.into_iter().map(|(_, u)| u).collect();
        for (limit, size) in [(1, 1), (3, 2), (5, 10), (20, 3), (100, 100)] {
            let got = pds.walk(&rules(), limit, size);
            assert_eq!(got, expected, "seed {seed} limit {limit} size {size}");
        }
    }
}

#[test]
fn paging_never_repeats_when_times_disagree_with_record_keys() {
    // Time field independent of the record key: order across listRecords
    // pages is only approximate, but nothing may be shown twice and every
    // page must be sorted.
    for seed in 1..=8u64 {
        let mut pds = random_pds(seed, 4, 12);
        let mut rng = Lcg(seed * 77);
        for (_, _, recs) in &mut pds.repos {
            for r in recs.iter_mut() {
                let ms = NOW - 1 - i64::try_from(rng.next(30 * 86_400_000)).unwrap();
                r.value = json!({"createdAt": format_datetime_ms(ms)});
            }
        }
        let got = pds.walk(&rules(), 4, 3);
        let unique: BTreeSet<_> = got.iter().collect();
        assert_eq!(unique.len(), got.len(), "seed {seed}: duplicates");
    }
}

#[test]
fn page_filters_spoofed_hidden_and_timeless_records() {
    let did = "did:plc:alice";
    let c = "com.whtwnd.blog.entry";
    let k1 = tid(NOW - 3_000, 1);
    let k2 = tid(NOW - 2_000, 1);
    let k3 = tid(NOW - 1_000, 1);
    let mut r = rule(c, Some("createdAt"));
    r.visibility = vec![VisibilityRule {
        field: "visibility".into(),
        public: vec!["public".into()],
        default: "public".into(),
    }];
    let records = vec![
        rec(did, c, &k1, json!({})), // no field: default public, TID time
        rec(did, c, &k2, json!({"visibility": "author"})), // draft
        rec(did, c, &k3, json!({"visibility": 1})), // malformed
        rec("did:plc:mallory", c, &k3, json!({})), // another repo's record
        rec(did, "app.bsky.feed.post", &k3, json!({})), // another collection
        rec(did, c, "self", json!({})), // no time at all
        rec(
            did,
            c,
            &tid(NOW - 500, 1),
            json!({"createdAt": "2099-01-01T00:00:00Z"}),
        ),
    ];
    let out = page(&PageInput {
        collections: vec![r],
        now_ms: NOW,
        cursor: None,
        limit: 10,
        sources: vec![SourceInput {
            did: did.into(),
            collection: c.into(),
            pages: vec![FetchedPage {
                cursor: None,
                next: None,
                records,
            }],
        }],
    })
    .unwrap();
    let got: Vec<_> = out
        .items
        .iter()
        .map(|i| (i.rkey.as_str(), i.sort_at.as_str()))
        .collect();
    let now = format_datetime_ms(NOW);
    let t1 = format_datetime_ms(NOW - 3_000);
    assert_eq!(
        got,
        vec![
            (tid(NOW - 500, 1).as_str(), now.as_str()),
            (k1.as_str(), t1.as_str())
        ]
    );
    assert_eq!(out.cursor, None, "all sources exhausted");
}

#[test]
fn page_announcement_must_be_own_post() {
    let did = "did:plc:alice";
    let c = "pub.leaflet.document";
    let mut r = rule(c, Some("publishedAt"));
    r.announcement = Some("postRef".into());
    let own = format!("at://{did}/app.bsky.feed.post/3kpost");
    let records = vec![
        rec(
            did,
            c,
            &tid(NOW - 1_000, 1),
            json!({"postRef": {"uri": own, "cid": "x"}}),
        ),
        rec(
            did,
            c,
            &tid(NOW - 2_000, 1),
            json!({"postRef": {"uri": "at://did:plc:bob/app.bsky.feed.post/3k", "cid": "x"}}),
        ),
        rec(
            did,
            c,
            &tid(NOW - 3_000, 1),
            json!({"postRef": {"uri": format!("at://{did}/app.bsky.graph.follow/3k"), "cid": "x"}}),
        ),
    ];
    let out = page(&PageInput {
        collections: vec![r],
        now_ms: NOW,
        cursor: None,
        limit: 10,
        sources: vec![SourceInput {
            did: did.into(),
            collection: c.into(),
            pages: vec![FetchedPage {
                cursor: None,
                next: None,
                records,
            }],
        }],
    })
    .unwrap();
    let ann: Vec<_> = out.items.iter().map(|i| i.announcement.clone()).collect();
    assert_eq!(ann, vec![Some(own), None, None]);
}

#[test]
fn page_rejects_bad_input() {
    let base = PageInput {
        collections: vec![rule("a.b.c", None)],
        now_ms: NOW,
        cursor: None,
        limit: 10,
        sources: vec![],
    };
    assert!(page(&base).is_ok());
    assert!(page(&PageInput {
        cursor: Some("garbage".into()),
        ..base.clone()
    })
    .is_err());
    assert!(page(&PageInput {
        limit: 0,
        ..base.clone()
    })
    .is_err());
    let unknown = SourceInput {
        did: "did:plc:a".into(),
        collection: "x.y.z".into(),
        pages: vec![],
    };
    assert!(page(&PageInput {
        sources: vec![unknown],
        ..base
    })
    .is_err());
}

#[test]
fn empty_feed_ends_immediately() {
    let out = page(&PageInput {
        collections: vec![],
        now_ms: NOW,
        cursor: None,
        limit: 10,
        sources: vec![],
    })
    .unwrap();
    assert!(out.items.is_empty() && out.needs.is_empty() && out.cursor.is_none());
}

// ---- Golden fixtures, shared with the WASM build (crates/atpage-wasm). ----

fn fixtures_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/core/fixtures/atfeed.json")
}

/// Runs one golden case: `{"fn": "merge" | "page" | "plan" | "index", "input": …}`.
/// Errors are `{"error": message}`.
pub(crate) fn run_case(f: &str, input: &Value) -> Value {
    fn out<T: serde::Serialize>(r: Result<T, Error>) -> Value {
        match r {
            Ok(v) => serde_json::to_value(v).unwrap(),
            Err(e) => json!({"error": e.0}),
        }
    }
    match f {
        "merge" => out(merge(&serde_json::from_value(input.clone()).unwrap())),
        "page" => out(page(&serde_json::from_value(input.clone()).unwrap())),
        "plan" => out(page_plan(&serde_json::from_value(input.clone()).unwrap())),
        "index" => out(index_page(&serde_json::from_value(input.clone()).unwrap())),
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

#[test]
fn visibility_on_a_nested_field_filters_a_shared_collection() {
    // standard.site documents of one app only: `content.$type` must match;
    // a missing field takes the default ("" = hidden).
    let did = "did:plc:alice";
    let c = "site.standard.document";
    let mut r = rule(c, Some("publishedAt"));
    r.visibility = vec![VisibilityRule {
        field: "content.$type".into(),
        public: vec!["pub.leaflet.content".into()],
        default: String::new(),
    }];
    let at = |s: i64| format_datetime_ms(NOW - s);
    let records = vec![
        rec(
            did,
            c,
            &tid(NOW - 1_000, 1),
            json!({"publishedAt": at(1_000), "content": {"$type": "pub.leaflet.content"}}),
        ),
        rec(
            did,
            c,
            &tid(NOW - 2_000, 1),
            json!({"publishedAt": at(2_000), "content": {"$type": "blog.pckt.content"}}),
        ),
        rec(
            did,
            c,
            &tid(NOW - 3_000, 1),
            json!({"publishedAt": at(3_000)}),
        ),
        rec(
            did,
            c,
            &tid(NOW - 4_000, 1),
            json!({"publishedAt": at(4_000), "content": "not an object"}),
        ),
    ];
    let out = page(&PageInput {
        collections: vec![r],
        now_ms: NOW,
        cursor: None,
        limit: 10,
        sources: vec![SourceInput {
            did: did.into(),
            collection: c.into(),
            pages: vec![FetchedPage {
                cursor: None,
                next: None,
                records,
            }],
        }],
    })
    .unwrap();
    let kept: Vec<_> = out.items.iter().map(|i| i.sort_at.clone()).collect();
    assert_eq!(kept, vec![at(1_000)]);
}

#[test]
fn tid_keys_rule_drops_other_apps_records() {
    let did = "did:plc:alice";
    let c = "site.standard.document";
    let mut r = rule(c, Some("publishedAt"));
    r.tid_keys = true;
    let at = |s: i64| format_datetime_ms(NOW - s);
    let records = vec![
        rec(
            did,
            c,
            "mr38ns2d8hf9qzw5mt",
            json!({"publishedAt": at(500)}),
        ),
        rec(
            did,
            c,
            &tid(NOW - 1_000, 1),
            json!({"publishedAt": at(1_000)}),
        ),
        rec(did, c, "self", json!({"publishedAt": at(1_500)})),
    ];
    let out = page(&PageInput {
        collections: vec![r],
        now_ms: NOW,
        cursor: None,
        limit: 10,
        sources: vec![SourceInput {
            did: did.into(),
            collection: c.into(),
            pages: vec![FetchedPage {
                cursor: None,
                next: None,
                records,
            }],
        }],
    })
    .unwrap();
    let kept: Vec<_> = out.items.iter().map(|i| i.rkey.clone()).collect();
    assert_eq!(kept, vec![tid(NOW - 1_000, 1)]);
}

fn whtwnd_rule() -> CollectionRule {
    let mut r = rule("com.whtwnd.blog.entry", Some("createdAt"));
    r.visibility = vec![VisibilityRule {
        field: "visibility".into(),
        public: vec!["public".into()],
        default: "public".into(),
    }];
    r
}

#[test]
fn a_source_with_only_hidden_records_fetched_does_not_block_newer_items() {
    let c = "com.whtwnd.blog.entry";
    let at = |m: i64| NOW - m * 60_000;
    let entry = |did: &str, m: i64, vis: &str| {
        rec(
            did,
            c,
            &tid(at(m), 1),
            json!({"createdAt": format_datetime_ms(at(m)), "visibility": vis}),
        )
    };
    let out = page(&PageInput {
        collections: vec![whtwnd_rule()],
        now_ms: NOW,
        cursor: None,
        limit: 2,
        sources: vec![
            // A: one fetched page of drafts (30–28 min ago), more to fetch.
            SourceInput {
                did: "did:plc:a".into(),
                collection: c.into(),
                pages: vec![FetchedPage {
                    cursor: None,
                    next: Some("more".into()),
                    records: vec![
                        entry("did:plc:a", 28, "author"),
                        entry("did:plc:a", 29, "author"),
                        entry("did:plc:a", 30, "author"),
                    ],
                }],
            },
            // B: public entries newer than everything A could still hold.
            SourceInput {
                did: "did:plc:b".into(),
                collection: c.into(),
                pages: vec![FetchedPage {
                    cursor: None,
                    next: None,
                    records: vec![
                        entry("did:plc:b", 5, "public"),
                        entry("did:plc:b", 10, "public"),
                    ],
                }],
            },
        ],
    })
    .unwrap();
    assert_eq!(
        out.items.len(),
        2,
        "B's items are shown without fetching more of A"
    );
    assert!(out.needs.is_empty());
    assert!(out.items.iter().all(|i| i.did == "did:plc:b"));
}

#[test]
fn paging_with_hidden_records_yields_every_visible_record_once_in_order() {
    for seed in 1..=10u64 {
        let mut pds = random_pds(seed, 4, 14);
        let mut rng = Lcg(seed * 31);
        // Only one collection kind, with drafts mixed in.
        for (_, c, recs) in &mut pds.repos {
            *c = "com.whtwnd.blog.entry".into();
            for r in recs.iter_mut() {
                r.uri = r
                    .uri
                    .replace("pub.leaflet.document", "com.whtwnd.blog.entry");
                let vis = if rng.next(10) < 4 { "author" } else { "public" };
                r.value["visibility"] = json!(vis);
            }
        }
        pds.repos.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        pds.repos.dedup_by(|a, b| {
            if a.0 == b.0 && a.1 == b.1 {
                b.2.append(&mut a.2);
                true
            } else {
                false
            }
        });
        let mut expected: Vec<(i64, String)> = pds
            .repos
            .iter()
            .flat_map(|(_, _, r)| r)
            .filter(|r| r.value["visibility"] == "public")
            .map(|r| {
                (
                    parse_datetime_ms(r.value["createdAt"].as_str().unwrap()).unwrap(),
                    r.uri.clone(),
                )
            })
            .collect();
        expected.sort_by(|a, b| b.cmp(a));
        let expected: Vec<String> = expected.into_iter().map(|(_, u)| u).collect();
        for (limit, size) in [(1, 1), (3, 2), (5, 4), (100, 3)] {
            let got = pds.walk(&[whtwnd_rule()], limit, size);
            assert_eq!(got, expected, "seed {seed} limit {limit} size {size}");
        }
    }
}

#[test]
fn tid_upper_bound_sorts_above_current_tids_and_below_letter_slugs() {
    let bound = tid_upper_bound(NOW);
    assert!(crate::core::lexicon::is_tid(&bound));
    assert!(tid(NOW, 1023) < bound, "now's TIDs are below the bound");
    assert!(
        tid(NOW + 86_400_000 + 3_600_000, 0) > bound,
        "after now + 1 day + 1 hour is above"
    );
    assert_eq!(
        tid_upper_bound(NOW - NOW.rem_euclid(3_600_000) + 1),
        tid_upper_bound(NOW - NOW.rem_euclid(3_600_000) + 3_600_000),
        "one bound per hour"
    );
    for slug in [
        "advent-of-code-2024-day-1",
        "mr38ns2d8hf9qzw5mt",
        "otzqldv2qpkba",
    ] {
        assert!(slug > bound.as_str(), "{slug} is skipped");
    }
}

#[test]
fn plan_starts_tid_key_sources_at_the_bound() {
    let mut std = rule("site.standard.document", Some("publishedAt"));
    std.tid_keys = true;
    let plan = page_plan(&PlanInput {
        cursor: None,
        sources: vec![
            SourceRef {
                did: "did:plc:a".into(),
                collection: "site.standard.document".into(),
            },
            SourceRef {
                did: "did:plc:a".into(),
                collection: "pub.leaflet.document".into(),
            },
        ],
        collections: vec![std, rule("pub.leaflet.document", None)],
        now_ms: Some(NOW),
    })
    .unwrap();
    let starts: Vec<_> = plan
        .iter()
        .map(|s| (s.collection.as_str(), s.start.clone()))
        .collect();
    assert_eq!(
        starts,
        vec![
            ("pub.leaflet.document", None),
            ("site.standard.document", Some(tid_upper_bound(NOW)))
        ]
    );
}

#[test]
fn visibility_rules_all_apply_and_booleans_compare_as_strings() {
    // PinkSea: hide NSFW drawings (boolean `nsfw`) and replies (`inResponseTo` present).
    let did = "did:plc:alice";
    let c = "com.shinolabs.pinksea.oekaki";
    let mut r = rule(c, Some("createdAt"));
    r.visibility = vec![
        VisibilityRule {
            field: "nsfw".into(),
            public: vec!["false".into()],
            default: "false".into(),
        },
        VisibilityRule {
            field: "inResponseTo".into(),
            public: vec![String::new()],
            default: String::new(),
        },
    ];
    let k = |s: i64| tid(NOW - s, 1);
    let records = vec![
        rec(did, c, &k(1_000), json!({"nsfw": false})),
        rec(did, c, &k(2_000), json!({"nsfw": true})),
        rec(
            did,
            c,
            &k(3_000),
            json!({"nsfw": false, "inResponseTo": {"uri": "at://x"}}),
        ),
        rec(did, c, &k(4_000), json!({})),
        rec(did, c, &k(5_000), json!({"nsfw": "false"})),
        rec(did, c, &k(6_000), json!({"nsfw": 0})),
    ];
    let out = page(&PageInput {
        collections: vec![r],
        now_ms: NOW,
        cursor: None,
        limit: 10,
        sources: vec![SourceInput {
            did: did.into(),
            collection: c.into(),
            pages: vec![FetchedPage {
                cursor: None,
                next: None,
                records,
            }],
        }],
    })
    .unwrap();
    let got: Vec<_> = out.items.iter().map(|i| i.rkey.clone()).collect();
    assert_eq!(got, vec![k(1_000), k(4_000), k(5_000)]);
}

#[test]
fn visibility_accepts_one_rule_a_list_or_null() {
    let one: CollectionRule = serde_json::from_value(json!({
        "nsid": "a.b.c", "visibility": {"field": "f", "public": ["x"], "default": "x"}
    }))
    .unwrap();
    assert_eq!(one.visibility.len(), 1);
    let many: CollectionRule = serde_json::from_value(json!({
        "nsid": "a.b.c",
        "visibility": [{"field": "f", "public": ["x"], "default": "x"}, {"field": "g", "public": [""], "default": ""}]
    }))
    .unwrap();
    assert_eq!(many.visibility.len(), 2);
    for v in [
        json!({"nsid": "a.b.c"}),
        json!({"nsid": "a.b.c", "visibility": null}),
    ] {
        let none: CollectionRule = serde_json::from_value(v).unwrap();
        assert!(none.visibility.is_empty());
    }
}

/// Readup-style source: hash keys, `createdAt` times in no key order.
fn unordered_setup() -> (
    CollectionRule,
    CollectionRule,
    Vec<FetchedPage>,
    FetchedPage,
) {
    let (u, o) = ("cc.readup.rbook", "x.ordered.post");
    let mut ur = rule(u, Some("createdAt"));
    ur.unordered_keys = true;
    let at = |s: i64| json!({"createdAt": format_datetime_ms(NOW - s)});
    let hash = |n: u8| format!("{n:032x}");
    let pages = vec![
        FetchedPage {
            cursor: None,
            next: Some("c1".into()),
            records: vec![
                rec("did:plc:u", u, &hash(9), at(300)),
                rec("did:plc:u", u, &hash(8), at(100)),
            ],
        },
        FetchedPage {
            cursor: Some("c1".into()),
            next: None,
            records: vec![
                rec("did:plc:u", u, &hash(7), at(50)),
                rec("did:plc:u", u, &hash(6), at(400)),
            ],
        },
    ];
    let ordered = FetchedPage {
        cursor: None,
        next: None,
        records: vec![rec("did:plc:o", o, &tid(NOW - 200, 0), json!({}))],
    };
    (ur, rule(o, None), pages, ordered)
}

fn unordered_page(cursor: Option<String>, limit: u32, u_pages: &[FetchedPage]) -> PageOutput {
    let (ur, or, _, ordered) = unordered_setup();
    page(&PageInput {
        collections: vec![ur, or],
        now_ms: NOW,
        cursor,
        limit,
        sources: vec![
            SourceInput {
                did: "did:plc:u".into(),
                collection: "cc.readup.rbook".into(),
                pages: u_pages.to_vec(),
            },
            SourceInput {
                did: "did:plc:o".into(),
                collection: "x.ordered.post".into(),
                pages: vec![ordered],
            },
        ],
    })
    .unwrap()
}

fn ages(out: &PageOutput) -> Vec<i64> {
    out.items
        .iter()
        .map(|i| NOW - parse_datetime_ms(&i.sort_at).unwrap())
        .collect()
}

#[test]
fn unordered_keys_wait_until_read_through() {
    let (_, _, pages, _) = unordered_setup();
    // First page only: its records (and older ones elsewhere) must wait,
    // since an unfetched record may be newer.
    let out = unordered_page(None, 10, &pages[..1]);
    assert!(out.items.is_empty());
    assert_eq!(
        out.needs,
        vec![SourceNeed {
            did: "did:plc:u".into(),
            collection: "cc.readup.rbook".into(),
            cursor: "c1".into(),
        }]
    );
    let out = unordered_page(None, 10, &pages);
    assert_eq!(ages(&out), vec![50, 100, 200, 300, 400]);
    assert!(out.needs.is_empty());
    assert_eq!(out.cursor, None);
}

#[test]
fn unordered_keys_restart_on_the_next_page() {
    let (ur, or, pages, _) = unordered_setup();
    let out = unordered_page(None, 2, &pages);
    assert_eq!(ages(&out), vec![50, 100]);
    // The unordered source is read again from the newest key; the ordered
    // one is done.
    let plan = page_plan(&PlanInput {
        cursor: out.cursor.clone(),
        sources: vec![
            SourceRef {
                did: "did:plc:u".into(),
                collection: "cc.readup.rbook".into(),
            },
            SourceRef {
                did: "did:plc:o".into(),
                collection: "x.ordered.post".into(),
            },
        ],
        collections: vec![ur, or],
        now_ms: Some(NOW),
    })
    .unwrap();
    assert_eq!((plan[0].done, plan[0].start.as_deref()), (false, None));
    assert!(!plan[1].done);
    let out = unordered_page(out.cursor, 10, &pages);
    assert_eq!(ages(&out), vec![200, 300, 400]);
    assert_eq!(out.cursor, None);
}

#[test]
fn unordered_keys_stop_at_the_page_cap() {
    let (_, _, pages, _) = unordered_setup();
    let endless: Vec<FetchedPage> = (0..UNORDERED_MAX_PAGES)
        .map(|i| FetchedPage {
            cursor: (i > 0).then(|| format!("c{i}")),
            next: Some(format!("c{}", i + 1)),
            records: pages[i % 2]
                .records
                .iter()
                .map(|r| RawRecord {
                    uri: format!("{}{i}", r.uri),
                    ..r.clone()
                })
                .collect(),
        })
        .collect();
    let out = unordered_page(None, 100, &endless[..UNORDERED_MAX_PAGES - 1]);
    assert!(out.items.is_empty());
    assert_eq!(out.needs.len(), 1);
    let out = unordered_page(None, 100, &endless);
    assert_eq!(out.items.len(), 2 * UNORDERED_MAX_PAGES + 1);
    assert!(out.needs.is_empty());
    assert_eq!(out.cursor, None, "read through at the cap: done");
}

// ---- index_page: the data layer's index, simulated --------------------------

/// What the data layer keeps per source: the records read so far and how far
/// down they reach.
#[derive(Default, Clone)]
struct Segment {
    records: Vec<RawRecord>,
    floor: Option<SortKey>,
    next: Option<String>,
    done: bool,
    read: bool,
}

/// Runs the feed the way the data layer does with its index: heads first,
/// then only the sources `index_page` names. Returns the pages (their URIs
/// and the most sources passed while building them) and the reads made by
/// the end of each page.
fn index_walk(
    pds: &Pds,
    rules: &[CollectionRule],
    limit: u32,
    size: usize,
    k: usize,
) -> (Vec<(Vec<String>, usize)>, Vec<usize>) {
    let rule_of = |c: &str| rules.iter().find(|r| r.nsid == c).unwrap().clone();
    let mut segs: BTreeMap<SourceRef, Segment> = pds
        .repos
        .iter()
        .map(|(d, c, _)| {
            (
                SourceRef {
                    did: d.clone(),
                    collection: c.clone(),
                },
                Segment::default(),
            )
        })
        .collect();
    let mut reads = 0;
    let read = |r: &SourceRef, seg: &mut Segment, reads: &mut usize| {
        *reads += 1;
        let p = pds.list(
            &r.did,
            &r.collection,
            seg.next.as_deref().filter(|_| seg.read),
            size,
        );
        let rule = rule_of(&r.collection);
        for rec in &p.records {
            if let Some(key) = record_key(&rule, rec) {
                if seg.floor.as_ref().is_none_or(|f| &key < f) {
                    seg.floor = Some(key);
                }
            }
        }
        seg.records.extend(p.records.iter().cloned());
        seg.done = p.next.is_none() || p.records.is_empty();
        seg.next = p.next;
        seg.read = true;
    };
    let mut pages = Vec::new();
    let mut reads_by_page = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..1000 {
        let mut widest = 0;
        // Heads of sources never read.
        for (r, seg) in segs.iter_mut() {
            if !seg.read {
                read(r, seg, &mut reads);
            }
        }
        let after = cursor_after(cursor.as_deref()).unwrap();
        let mut want = k;
        let out = loop {
            // The index: records at or above their source's floor, below the
            // cursor, newest first, `want` of them.
            let after = &after;
            let mut cands: Vec<(SortKey, SourceRef, RawRecord)> = segs
                .iter()
                .flat_map(|(r, seg)| {
                    let rule = rule_of(&r.collection);
                    seg.records.iter().filter_map(move |rec| {
                        let key = record_key(&rule, rec)?;
                        (seg.floor.as_ref().is_none_or(|f| &key >= f)
                            && after.as_ref().is_none_or(|a| &key < a))
                        .then(|| (key, r.clone(), rec.clone()))
                    })
                })
                .collect();
            cands.sort_by(|a, b| b.0.cmp(&a.0));
            let cutoff = (cands.len() > want).then(|| cands[want - 1].0.clone());
            cands.truncate(want);
            let mut by_src: BTreeMap<SourceRef, Vec<RawRecord>> = BTreeMap::new();
            for (_, r, rec) in cands {
                by_src.entry(r).or_default().push(rec);
            }
            let passed: Vec<SourceRef> = segs
                .iter()
                .filter(|(r, seg)| {
                    by_src.contains_key(*r)
                        || (!seg.done
                            && cutoff
                                .as_ref()
                                .is_none_or(|c| seg.floor.as_ref().is_none_or(|f| f > c)))
                })
                .map(|(r, _)| r.clone())
                .collect();
            let sources: Vec<KnownSource> = passed
                .iter()
                .map(|r| KnownSource {
                    did: r.did.clone(),
                    collection: r.collection.clone(),
                    records: by_src.remove(r).unwrap_or_default(),
                    floor: segs[r].floor.clone(),
                    exhausted: segs[r].done,
                })
                .collect();
            widest = widest.max(sources.len());
            let out = index_page(&IndexPageInput {
                collections: rules.to_vec(),
                now_ms: NOW,
                cursor: cursor.clone(),
                limit,
                sources,
                cutoff,
            })
            .unwrap();
            if out.more {
                want *= 2;
                continue;
            }
            if out.needs.is_empty() {
                break out;
            }
            for n in &out.needs {
                let seg = segs.get_mut(n).unwrap();
                read(n, seg, &mut reads);
            }
        };
        assert!(out.items.len() <= limit as usize);
        pages.push((out.items.into_iter().map(|i| i.uri).collect(), widest));
        reads_by_page.push(reads);
        match out.cursor {
            Some(c) => cursor = Some(c),
            None => return (pages, reads_by_page),
        }
    }
    panic!("feed did not end");
}

fn uris_of(pages: &[(Vec<String>, usize)]) -> Vec<String> {
    pages.iter().flat_map(|(u, _)| u.clone()).collect()
}

fn expected_order(pds: &Pds) -> Vec<String> {
    let mut expected: Vec<(i64, String)> = pds
        .repos
        .iter()
        .flat_map(|(_, _, r)| r)
        .map(|r| {
            (
                parse_datetime_ms(r.value["createdAt"].as_str().unwrap()).unwrap(),
                r.uri.clone(),
            )
        })
        .collect();
    expected.sort_by(|a, b| b.cmp(a));
    expected.into_iter().map(|(_, u)| u).collect()
}

#[test]
fn index_pages_yield_every_record_once_in_order() {
    for seed in 1..=12u64 {
        let pds = random_pds(seed, 1 + (seed as usize % 5), 1 + seed * 3);
        let expected = expected_order(&pds);
        for (limit, size, k) in [
            (1, 1, 1),
            (3, 2, 2),
            (5, 10, 8),
            (20, 3, 40),
            (100, 100, 100),
            (4, 3, 1),
        ] {
            let (pages, _) = index_walk(&pds, &rules(), limit, size, k);
            assert_eq!(
                uris_of(&pages),
                expected,
                "seed {seed} limit {limit} size {size} k {k}"
            );
        }
    }
}

#[test]
fn index_pages_pass_and_read_only_the_sources_that_matter() {
    // 400 repos; one writes daily, the others once, long ago.
    const QUIET: i64 = 399;
    let mut repos = Vec::new();
    for r in 0..=QUIET {
        let did = format!("did:plc:repo{r:03}");
        let n = if r == 0 { 60 } else { 1 };
        let recs = (0..n)
            .map(|i| {
                let ms = if r == 0 {
                    NOW - (i + 1) * 86_400_000
                } else {
                    NOW - (200 + r) * 86_400_000
                };
                rec(
                    &did,
                    "pub.leaflet.document",
                    &tid(ms, 1),
                    json!({"createdAt": format_datetime_ms(ms)}),
                )
            })
            .collect();
        repos.push((did, "pub.leaflet.document".to_owned(), recs));
    }
    let pds = Pds { repos };
    let rules = vec![rule("pub.leaflet.document", Some("createdAt"))];
    let (pages, reads) = index_walk(&pds, &rules, 10, 10, 20);
    assert_eq!(
        pages.iter().take(6).map(|(u, _)| u.len()).sum::<usize>(),
        60
    );
    assert_eq!(uris_of(&pages), expected_order(&pds));
    // At most the index's 20 candidates' sources plus a blocking one are
    // passed, however many sources there are.
    for (i, (_, widest)) in pages.iter().enumerate().skip(1) {
        assert!(*widest <= 21, "page {i} passed {widest} sources");
    }
    // While the active repo's 60 records are shown: 400 heads, then only its
    // own next 5 pages. (Each quiet repo is read once more only when the
    // walk reaches its record, to learn there is nothing older.)
    let active = "at://did:plc:repo000/";
    let last_active = pages
        .iter()
        .rposition(|(u, _)| u.iter().all(|u| u.starts_with(active)))
        .unwrap();
    assert_eq!(reads[last_active], 400 + 5);
}

#[test]
fn index_page_cursor_keeps_only_the_last_item() {
    let did = "did:plc:a";
    let records: Vec<RawRecord> = (0..3)
        .map(|i| {
            let ms = NOW - (i + 1) * 1000;
            rec(did, "x.y.z", &tid(ms, 0), json!({}))
        })
        .collect();
    let out = index_page(&IndexPageInput {
        collections: vec![rule("x.y.z", None)],
        now_ms: NOW,
        cursor: None,
        limit: 2,
        sources: vec![KnownSource {
            did: did.into(),
            collection: "x.y.z".into(),
            floor: record_key(&rule("x.y.z", None), &records[2]),
            records,
            exhausted: true,
        }],
        cutoff: None,
    })
    .unwrap();
    assert_eq!(out.items.len(), 2);
    let after = cursor_after(out.cursor.as_deref()).unwrap().unwrap();
    assert_eq!(after.uri, out.items[1].uri);
    // Only `after`: a few dozen bytes, whatever the number of sources.
    assert!(out.cursor.unwrap().len() < 120);
}

#[test]
fn record_keys_are_raw_and_respect_the_rule() {
    let r = rule("x.y.z", Some("createdAt"));
    let future = NOW + 86_400_000;
    let rec_future = rec(
        "did:plc:a",
        "x.y.z",
        &tid(NOW, 0),
        json!({"createdAt": format_datetime_ms(future)}),
    );
    assert_eq!(
        record_key(&r, &rec_future).unwrap().ms,
        future,
        "not capped"
    );
    let slug = rec("did:plc:a", "x.y.z", "self", json!({}));
    assert_eq!(record_key(&r, &slug), None, "no time, no TID");
    let mut tids = rule("x.y.z", None);
    tids.tid_keys = true;
    assert_eq!(
        record_key(
            &tids,
            &rec(
                "did:plc:a",
                "x.y.z",
                "slug",
                json!({"createdAt": "2026-01-01T00:00:00Z"})
            )
        ),
        None
    );
    assert_eq!(
        record_key(&r, &rec("did:plc:a", "other.c", &tid(NOW, 0), json!({}))),
        None,
        "other collection"
    );
}

#[test]
fn index_page_future_cutoff_does_not_drop_higher_uri_future_records() {
    let r = rule("x.y.z", Some("createdAt"));
    let rec_z = rec(
        "did:plc:z",
        "x.y.z",
        &tid(NOW, 0),
        json!({"createdAt": format_datetime_ms(NOW + 1_000)}),
    );
    let rec_a = rec(
        "did:plc:a",
        "x.y.z",
        &tid(NOW, 0),
        json!({"createdAt": format_datetime_ms(NOW + 999_999)}),
    );
    let cutoff = record_key(&r, &rec_a).unwrap();
    let out = index_page(&IndexPageInput {
        collections: vec![r.clone()],
        now_ms: NOW,
        cursor: None,
        limit: 1,
        sources: vec![
            KnownSource {
                did: "did:plc:z".into(),
                collection: "x.y.z".into(),
                floor: record_key(&r, &rec_z),
                records: vec![rec_z.clone()],
                exhausted: true,
            },
            KnownSource {
                did: "did:plc:a".into(),
                collection: "x.y.z".into(),
                floor: record_key(&r, &rec_a),
                records: vec![rec_a.clone()],
                exhausted: true,
            },
        ],
        cutoff: Some(cutoff),
    })
    .unwrap();
    assert_eq!(
        out.items.iter().map(|i| i.uri.as_str()).collect::<Vec<_>>(),
        vec![rec_z.uri.as_str()],
        "higher-URI future record must not be dropped by a raw-later cutoff"
    );

    // A non-exhausted source whose only fetched records are future-dated is
    // not known below `now_ms`, so once its buffer empties it must request
    // its next page rather than being clipped by a cutoff.
    let rec_past = rec(
        "did:plc:b",
        "x.y.z",
        &tid(NOW - 5_000, 0),
        json!({"createdAt": format_datetime_ms(NOW - 5_000)}),
    );
    let out2 = index_page(&IndexPageInput {
        collections: vec![r.clone()],
        now_ms: NOW,
        cursor: None,
        limit: 2,
        sources: vec![
            KnownSource {
                did: "did:plc:a".into(),
                collection: "x.y.z".into(),
                floor: record_key(&r, &rec_a),
                records: vec![rec_a.clone()],
                exhausted: false,
            },
            KnownSource {
                did: "did:plc:b".into(),
                collection: "x.y.z".into(),
                floor: record_key(&r, &rec_past),
                records: vec![rec_past.clone()],
                exhausted: true,
            },
        ],
        cutoff: Some(SortKey {
            ms: NOW - 10_000,
            uri: String::new(),
        }),
    })
    .unwrap();
    assert_eq!(out2.items.len(), 1);
    assert_eq!(out2.needs.len(), 1);
    assert_eq!(out2.needs[0].did, "did:plc:a");
    assert!(!out2.more);
}

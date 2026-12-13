//! Sample records of a collection for the custom app editor (port of
//! atpage-app's `custom/sample.ts`): from one named account, or from the
//! accounts the relay lists for the collection, the user's own repo and the
//! people they follow first.

use std::collections::BTreeSet;

use super::check::SampleRecord;
use crate::xrpc::{XrpcError, graph, identity, pool, relay, repo};

/// Accounts read when sampling the network.
pub const SAMPLE_REPOS: usize = 6;
/// Records per account.
pub const SAMPLE_RECORDS: u32 = 10;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
	pub records: Vec<SampleRecord>,
	/// Accounts the records came from.
	pub repos: Vec<String>,
	/// Accounts the relay lists for the collection (`None`: one account was
	/// asked, or the relay failed).
	pub network_repos: Option<usize>,
}

/// `n` items spread over the list (relay order is by DID, so this mixes PDSes).
fn spread(xs: &[String], n: usize) -> Vec<String> {
	if xs.len() <= n {
		return xs.to_vec();
	}
	(0..n).map(|i| xs[i * xs.len() / n].clone()).collect()
}

/// Which accounts to read: up to half near the user, the rest spread over the network.
pub fn candidates(me: &str, follows: &[String], network: Option<&[String]>) -> Vec<String> {
	let mut out: Vec<String> = Vec::new();
	let push = |d: &String, out: &mut Vec<String>| {
		if !out.contains(d) {
			out.push(d.clone());
		}
	};
	match network {
		Some(network) => {
			let listed: BTreeSet<&String> = network.iter().collect();
			let me = me.to_string();
			let near: Vec<String> =
				std::iter::once(&me).chain(follows.iter()).filter(|d| listed.contains(d)).cloned().collect();
			let near_set: BTreeSet<&String> = near.iter().collect();
			let rest: Vec<String> = network.iter().filter(|d| **d != me && !near_set.contains(d)).cloned().collect();
			for d in near.iter().take(SAMPLE_REPOS.div_ceil(2)) {
				push(d, &mut out);
			}
			for d in &spread(&rest, SAMPLE_REPOS) {
				push(d, &mut out);
			}
		}
		None => {
			push(&me.to_string(), &mut out);
			for d in follows.iter().take(SAMPLE_REPOS - 1) {
				push(d, &mut out);
			}
		}
	}
	out.truncate(SAMPLE_REPOS);
	out
}

async fn list(did: &str, nsid: &str, limit: u32) -> Result<Vec<SampleRecord>, XrpcError> {
	let pds = identity::pds_for(did).await?;
	let out = repo::list_records(&pds, did, nsid, limit, None, false).await?;
	Ok(out.records.into_iter().map(|r| SampleRecord { uri: r.uri, value: r.value }).collect())
}

/// Samples `nsid`: from `account` when given, else from the network.
pub async fn sample_collection(nsid: &str, me: &str, account: Option<&str>) -> Result<Sample, XrpcError> {
	if let Some(account) = account {
		let did = identity::resolve_actor(account).await?;
		let records = list(&did, nsid, SAMPLE_RECORDS * 2).await?;
		let repos = if records.is_empty() { Vec::new() } else { vec![did] };
		return Ok(Sample { records, repos, network_repos: None });
	}
	let (network, follows) =
		futures::join!(relay::repos_by_collection(nsid, false), graph::follows(me, false));
	let network = network.ok();
	let follows = follows.unwrap_or_default();
	let picked = candidates(me, &follows, network.as_deref());
	let pages = pool(picked.clone(), SAMPLE_REPOS, |d| async move { list(&d, nsid, SAMPLE_RECORDS).await }).await;
	let mut sample = Sample { network_repos: network.map(|n| n.len()), ..Default::default() };
	for (did, page) in picked.into_iter().zip(pages) {
		if let Ok(recs) = page
			&& !recs.is_empty()
		{
			sample.records.extend(recs);
			sample.repos.push(did);
		}
	}
	Ok(sample)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn dids(n: usize) -> Vec<String> {
		(0..n).map(|i| format!("did:plc:{i:03}")).collect()
	}

	#[test]
	fn picks_near_then_far() {
		let network = dids(100);
		let follows = vec!["did:plc:010".to_string(), "did:plc:zzz".to_string()];
		let c = candidates("did:plc:005", &follows, Some(&network));
		assert_eq!(c.len(), SAMPLE_REPOS);
		assert_eq!(&c[..2], &["did:plc:005".to_string(), "did:plc:010".to_string()]);
		let c = candidates("did:plc:me", &follows, None);
		assert_eq!(c, vec!["did:plc:me", "did:plc:010", "did:plc:zzz"]);
	}
}

//! Synapse's retired keys whose `expired_ts` falls before events they signed.
//! From room version 5, peers accept a signature only from a key valid at the
//! event's `origin_server_ts`, so they refuse those events from tuwunel, which
//! serves Synapse's `expired_ts`, as they did from Synapse. Finding them reads
//! every event, so the scan is kept in tuwunel's database for the delta, which
//! runs while Synapse is stopped.

use std::{collections::BTreeMap, pin::pin};

use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tuwunel_core::{Result, info, warn};
use tuwunel_service::Services;

use super::{
	config::SynapseConfig,
	source::{Param, Source},
};

pub(super) const KEPT: &str = "synapse_import_old_key_scan";

/// One key's events signed after the `expired_ts` it was scanned with.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
struct Late {
	expired_ts: u64,
	signed: usize,
	latest: i64,
}

type Scan = BTreeMap<String, Late>;

/// The warnings for the config's old keys. A delta reuses the scan its shadow
/// import kept when the config's expiries still decide it; otherwise the
/// events are scanned once for every key and the scan is kept.
pub(super) async fn scan_or_reuse(
	services: &Services,
	source: &Source,
	config: &SynapseConfig,
	delta: bool,
) -> Result<Vec<String>> {
	let keys: Vec<(&str, u64)> = config
		.old_signing_keys
		.iter()
		.map(|(key_id, old)| (key_id.as_str(), old.expired_ts))
		.collect();

	let kept = delta
		.then(|| {
			services.db["global"]
				.get_blocking(KEPT.as_bytes())
				.ok()
		})
		.flatten()
		.and_then(|json| serde_json::from_slice::<Scan>(&json).ok());

	let warnings = match kept.and_then(|kept| reused(&kept, &keys)) {
		| Some(warnings) => {
			info!("old_signing_keys: the shadow import's scan of events they signed still holds");
			warnings
		},
		| None if keys.is_empty() => Vec::new(),
		| None => {
			info!("old_signing_keys: scanning events for signatures after each key's expiry");
			let server_name = services.globals.server_name().as_str();
			let scan = scan(source, &keys, server_name).await?;
			services.db["global"].insert(KEPT.as_bytes(), serde_json::to_vec(&scan)?);
			warnings(&scan)
		},
	};

	for warning in &warnings {
		warn!("Synapse import: {warning}");
	}

	Ok(warnings)
}

/// `None` when a key's expiry changed so that only a new scan can tell.
fn reused(kept: &Scan, keys: &[(&str, u64)]) -> Option<Vec<String>> {
	let mut scan = Scan::new();
	for &(key_id, expired_ts) in keys {
		let late = kept.get(key_id)?;
		let none_late = expired_ts > late.expired_ts
			&& (late.signed == 0 || i64::try_from(expired_ts).is_ok_and(|ts| ts >= late.latest));
		let late = match (late.expired_ts == expired_ts, none_late) {
			| (true, _) => *late,
			| (false, true) => Late { expired_ts, signed: 0, latest: i64::MIN },
			| (false, false) => return None,
		};
		scan.insert(key_id.to_owned(), late);
	}

	Some(warnings(&scan))
}

fn warnings(scan: &Scan) -> Vec<String> {
	scan.iter()
		.filter_map(|(key_id, late)| {
			expiry_warning(key_id, late.expired_ts, late.signed, late.latest)
		})
		.collect()
}

/// Each key's events in rooms that enforce key validity, signed after its
/// expiry, in one pass; the JSON match only narrows it, the signature decides.
async fn scan(source: &Source, keys: &[(&str, u64)], server_name: &str) -> Result<Scan> {
	let mut scan: Scan = keys
		.iter()
		.map(|&(key_id, expired_ts)| {
			(key_id.to_owned(), Late { expired_ts, signed: 0, latest: i64::MIN })
		})
		.collect();

	let Some(earliest) = keys.iter().map(|&(_, expired)| expired).min() else {
		return Ok(scan);
	};

	let earliest = i64::try_from(earliest).unwrap_or(i64::MAX);
	let mentions: Vec<String> = keys
		.iter()
		.map(|(key_id, _)| format!("%\"{key_id}\"%"))
		.collect();
	let mut params: Vec<&dyn Param> = vec![&earliest];
	for mention in &mentions {
		params.push(mention);
	}

	let mut rows = pin!(
		source
			.stream(&scan_sql(keys.len()), &params)
			.await?
	);
	while let Some(row) = rows.try_next().await? {
		let ts: i64 = row.get(0);
		for signer in signers(row.get(1), server_name) {
			if let Some(late) = scan.get_mut(&signer)
				&& u64::try_from(ts).is_ok_and(|ts| ts > late.expired_ts)
			{
				late.signed = late.signed.saturating_add(1);
				late.latest = late.latest.max(ts);
			}
		}
	}

	Ok(scan)
}

fn scan_sql(keys: usize) -> String {
	let mentions: Vec<String> = (2..keys.saturating_add(2))
		.map(|param| format!("j.json LIKE ${param}"))
		.collect();

	format!(
		"SELECT e.origin_server_ts, j.json FROM events e JOIN event_json j USING (event_id) \
		 JOIN rooms r ON r.room_id = e.room_id WHERE e.origin_server_ts > $1 AND ({}) AND \
		 r.room_version NOT IN ('1', '2', '3', '4')",
		mentions.join(" OR ")
	)
}

/// The key IDs `server_name` signed the event with.
fn signers(json: &str, server_name: &str) -> Vec<String> {
	serde_json::from_str::<Value>(json)
		.ok()
		.as_ref()
		.and_then(|event| {
			event
				.get("signatures")?
				.get(server_name)?
				.as_object()
		})
		.map(|keys| keys.keys().cloned().collect())
		.unwrap_or_default()
}

fn expiry_warning(key_id: &str, expired_ts: u64, signed: usize, latest: i64) -> Option<String> {
	(signed > 0).then(|| {
		format!(
			"old_signing_keys {key_id} has expired_ts {expired_ts}, before {signed} event(s) it \
			 signed in rooms of version 5 or later (the latest at {latest}): other servers \
			 refuse those events, from tuwunel as from Synapse. Set its expired_ts to at least \
			 {latest} in homeserver.yaml before importing: the import writes it once, so once \
			 an import has finished only a new import into an empty database changes it (a dry \
			 run or a shadow import reports this first)"
		)
	})
}

#[cfg(test)]
mod tests;

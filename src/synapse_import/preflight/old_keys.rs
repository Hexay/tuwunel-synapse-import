//! Synapse's retired keys whose `expired_ts` falls before events they signed.
//! From room version 5, peers accept a signature only from a key valid at the
//! event's `origin_server_ts`, so they refuse those events from tuwunel, which
//! serves Synapse's `expired_ts`, as they did from Synapse.

use std::pin::pin;

use futures::TryStreamExt;
use serde_json::Value;
use tuwunel_core::Result;

use super::super::{
	config::SynapseConfig,
	source::{Param, Source},
};

/// Each old key's events in rooms that enforce key validity, signed after its
/// expiry, from one scan for all keys; the JSON match only narrows the scan,
/// the signature decides. Nothing on a delta: Synapse is stopped for it, and
/// the shadow import before it already reported these.
pub(super) async fn expiry_warnings(
	source: &Source,
	config: &SynapseConfig,
	server_name: &str,
	delta: bool,
) -> Result<Vec<String>> {
	let keys: Vec<(&str, u64)> = config
		.old_signing_keys
		.iter()
		.map(|(key_id, old)| (key_id.as_str(), old.expired_ts))
		.collect();

	let earliest = keys.iter().map(|&(_, expired)| expired).min();
	let (Some(earliest), false) = (earliest, delta) else {
		return Ok(Vec::new());
	};

	let earliest = i64::try_from(earliest).unwrap_or(i64::MAX);
	let mentions: Vec<String> = keys
		.iter()
		.map(|(key_id, _)| format!("%\"{key_id}\"%"))
		.collect();
	let mut params: Vec<&dyn Param> = vec![&earliest];
	params.extend(mentions.iter().map(|mention| mention as &dyn Param));
	let mut rows = pin!(source.stream(&scan_sql(keys.len()), &params).await?);

	let mut late = vec![(0_usize, i64::MIN); keys.len()];
	while let Some(row) = rows.try_next().await? {
		let ts: i64 = row.get(0);
		let signers = signers(row.get(1), server_name);
		for (&(key_id, expired), (signed, latest)) in keys.iter().zip(&mut late) {
			if u64::try_from(ts).is_ok_and(|ts| ts > expired) && signers.iter().any(|s| s == key_id) {
				*signed = signed.saturating_add(1);
				*latest = (*latest).max(ts);
			}
		}
	}

	Ok(keys
		.iter()
		.zip(late)
		.filter_map(|(&(key_id, expired), (signed, latest))| {
			expiry_warning(key_id, expired, signed, latest)
		})
		.collect())
}

fn scan_sql(keys: usize) -> String {
	let mentions: Vec<String> = (2..keys.saturating_add(2))
		.map(|param| format!("j.json LIKE ${param}"))
		.collect();

	format!(
		"SELECT e.origin_server_ts, j.json FROM events e JOIN event_json j USING (event_id) JOIN \
		 rooms r ON r.room_id = e.room_id WHERE e.origin_server_ts > $1 AND ({}) AND \
		 r.room_version NOT IN ('1', '2', '3', '4')",
		mentions.join(" OR ")
	)
}

/// The key IDs `server_name` signed the event with.
fn signers(json: &str, server_name: &str) -> Vec<String> {
	serde_json::from_str::<Value>(json)
		.ok()
		.as_ref()
		.and_then(|event| event.get("signatures")?.get(server_name)?.as_object())
		.map(|keys| keys.keys().cloned().collect())
		.unwrap_or_default()
}

pub(super) fn expiry_warning(
	key_id: &str,
	expired_ts: u64,
	signed: usize,
	latest: i64,
) -> Option<String> {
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
mod tests {
	use std::path::Path;

	use super::{
		super::super::{config::SynapseConfig, source::TempDb},
		expiry_warning, expiry_warnings, signers,
	};

	const KEYS: &str = "server_name: a.test\nsigning_key_path: k\nold_signing_keys:\n  \
	                    \"ed25519:k1\": {key: x, expired_ts: 10}\n  \"ed25519:k2\": {key: x, \
	                    expired_ts: 20}\n";

	fn config() -> SynapseConfig {
		SynapseConfig::parse(KEYS, Path::new("homeserver.yaml")).expect("parses")
	}

	fn event(id: &str, room: &str, ts: i64, keys: &[&str]) -> String {
		let signed: Vec<String> = keys.iter().map(|k| format!("\"ed25519:{k}\":\"s\"")).collect();
		let json = format!(r#"{{"signatures":{{"a.test":{{{}}}}}}}"#, signed.join(","));
		format!(
			"INSERT INTO events VALUES ('{id}', '{room}', {ts}); INSERT INTO event_json VALUES \
			 ('{id}', '{json}');"
		)
	}

	#[tokio::test]
	async fn one_scan_counts_each_key_after_its_own_expiry() {
		let events = [
			event("e1", "v5", 15, &["k1"]),
			event("e2", "v5", 15, &["k2"]),
			event("e3", "v5", 30, &["k2"]),
			event("e4", "v4", 30, &["k1"]),
			event("e5", "v5", 40, &["k1", "k2"]),
		];
		let db = TempDb::new(
			"oldkeys",
			&format!(
				"CREATE TABLE events (event_id TEXT, room_id TEXT, origin_server_ts BIGINT);
				 CREATE TABLE event_json (event_id TEXT, json TEXT);
				 CREATE TABLE rooms (room_id TEXT, room_version TEXT);
				 INSERT INTO rooms VALUES ('v5', '5'), ('v4', '4'); {}",
				events.concat()
			),
		);

		let warnings = expiry_warnings(&db.source().await, &config(), "a.test", false)
			.await
			.expect("the scan runs");

		assert_eq!(warnings.len(), 2, "{warnings:?}");
		assert!(warnings[0].starts_with("old_signing_keys ed25519:k1 has expired_ts 10, before 2"));
		assert!(warnings[1].starts_with("old_signing_keys ed25519:k2 has expired_ts 20, before 2"));
		assert!(warnings.iter().all(|w| w.contains("(the latest at 40)")), "{warnings:?}");
	}

	#[tokio::test]
	async fn a_delta_reads_no_events() {
		let db = TempDb::new("oldkeys-delta", "CREATE TABLE unrelated (x INT);");
		let source = db.source().await;
		expiry_warnings(&source, &config(), "a.test", false)
			.await
			.expect_err("a full import scans events");

		let warnings = expiry_warnings(&source, &config(), "a.test", true)
			.await
			.expect("a delta scans nothing");
		assert!(warnings.is_empty());
	}

	#[test]
	fn no_late_event_no_warning() {
		assert_eq!(expiry_warning("ed25519:a_old", 5, 0, i64::MIN), None);
	}

	#[test]
	fn late_events_name_the_fix() {
		let warning = expiry_warning("ed25519:a_old", 5, 2, 9).expect("warning");
		assert!(warning.contains("expired_ts 5, before 2 event(s)"), "{warning}");
		assert!(warning.contains("Set its expired_ts to at least 9"), "{warning}");
		assert!(warning.contains("only a new import into an empty database"), "{warning}");
	}

	#[test]
	fn only_our_signatures_count() {
		let event =
			r#"{"signatures":{"a.test":{"ed25519:k":"x"}},"content":{"body":"\"ed25519:o\""}}"#;
		assert_eq!(signers(event, "a.test"), ["ed25519:k"]);
		assert!(signers(event, "b.test").is_empty());
		assert!(signers("not json", "a.test").is_empty());
	}
}

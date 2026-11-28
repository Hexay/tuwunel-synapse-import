//! Synapse's retired keys whose `expired_ts` falls before events they signed.
//! From room version 5, peers accept a signature only from a key valid at the
//! event's `origin_server_ts`, so they refuse those events from tuwunel, which
//! serves Synapse's `expired_ts`, as they did from Synapse.

use std::pin::pin;

use futures::TryStreamExt;
use serde_json::Value;
use tuwunel_core::Result;

use super::super::{config::SynapseConfig, source::Source};

/// Each old key's events in rooms that enforce key validity, signed after its
/// expiry; the JSON match only narrows the scan, the signature decides.
pub(super) async fn expiry_warnings(
	source: &Source,
	config: &SynapseConfig,
	server_name: &str,
) -> Result<Vec<String>> {
	let mut warnings = Vec::new();
	for (key_id, old) in &config.old_signing_keys {
		let expired = i64::try_from(old.expired_ts).unwrap_or(i64::MAX);
		let mention = format!("%\"{key_id}\"%");
		let mut rows = pin!(
			source
				.stream(
					"SELECT e.origin_server_ts, j.json FROM events e JOIN event_json j USING \
					 (event_id) JOIN rooms r ON r.room_id = e.room_id WHERE e.origin_server_ts \
					 > $1 AND j.json LIKE $2 AND r.room_version NOT IN ('1', '2', '3', '4')",
					&[&expired, &mention],
				)
				.await?
		);

		let (mut signed, mut latest) = (0_usize, i64::MIN);
		while let Some(row) = rows.try_next().await? {
			if signed_by(row.get(1), server_name, key_id) {
				signed = signed.saturating_add(1);
				latest = latest.max(row.get(0));
			}
		}

		warnings.extend(expiry_warning(key_id, old.expired_ts, signed, latest));
	}

	Ok(warnings)
}

fn signed_by(json: &str, server_name: &str, key_id: &str) -> bool {
	serde_json::from_str::<Value>(json)
		.ok()
		.and_then(|event| {
			event
				.get("signatures")?
				.get(server_name)?
				.get(key_id)
				.map(drop)
		})
		.is_some()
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
			 {latest} in homeserver.yaml before importing"
		)
	})
}

#[cfg(test)]
mod tests {
	use super::{expiry_warning, signed_by};

	#[test]
	fn no_late_event_no_warning() {
		assert_eq!(expiry_warning("ed25519:a_old", 5, 0, i64::MIN), None);
	}

	#[test]
	fn late_events_name_the_fix() {
		let warning = expiry_warning("ed25519:a_old", 5, 2, 9).expect("warning");
		assert!(warning.contains("expired_ts 5, before 2 event(s)"), "{warning}");
		assert!(warning.contains("Set its expired_ts to at least 9"), "{warning}");
	}

	#[test]
	fn only_our_signature_by_that_key_counts() {
		let event =
			r#"{"signatures":{"a.test":{"ed25519:k":"x"}},"content":{"body":"\"ed25519:o\""}}"#;
		assert!(signed_by(event, "a.test", "ed25519:k"));
		assert!(!signed_by(event, "a.test", "ed25519:o"));
		assert!(!signed_by(event, "b.test", "ed25519:k"));
		assert!(!signed_by("not json", "a.test", "ed25519:k"));
	}
}

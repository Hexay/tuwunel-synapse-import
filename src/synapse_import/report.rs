//! What an import carried over and left behind, written as `--import-report`.

use std::{fmt::Display, path::Path};

use serde::{Deserialize, Serialize};
use tuwunel_core::{Result, err, info, warn};

use super::{media, private_file::write_private, skipped};

/// What an import carried over, and what it had to leave behind. A resumed
/// import counts only what it did itself.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Report {
	/// The import failed with `error`; the rest counts what it did until then.
	#[serde(default)]
	pub incomplete: bool,
	#[serde(default)]
	pub error: Option<String>,
	pub dry_run: bool,
	pub resumed: bool,
	pub shadow: bool,
	pub delta: bool,
	/// Delta only: rooms imported before that it took new events into.
	pub delta_rooms: usize,
	/// Delta only: every room it imported into, new ones included, by this
	/// run or an interrupted one; what `--import-verify-delta` checks.
	pub delta_room_ids: Vec<String>,
	/// Delta only: devices, and other rows (named), Synapse deleted since the
	/// shadow.
	pub pruned_devices: usize,
	pub pruned: Vec<String>,
	/// Delta only: events Synapse backfilled since the shadow, prepended to
	/// their rooms' history.
	#[serde(default)]
	pub backfilled: usize,
	/// Delta only: events Synapse backfilled since the shadow into the middle
	/// of their rooms' history, placed in the gaps the shadow reserved there.
	#[serde(default)]
	pub gap_backfilled: usize,
	pub old_keys: usize,
	pub server_keys: usize,
	pub users: usize,
	pub deactivated: usize,
	pub erased: usize,
	/// Guests and other local IDs without an account, kept deactivated.
	pub reserved: usize,
	pub admins: usize,
	pub locked: usize,
	pub suspended: usize,
	pub profiles: usize,
	pub threepids: usize,
	pub sso: usize,
	pub oauth_clients: usize,
	pub devices: usize,
	pub tokens: usize,
	pub dehydrated_devices: usize,
	pub cross_signing: usize,
	pub remote_cross_signing: usize,
	pub device_keys: usize,
	pub one_time_keys: usize,
	pub fallback_keys: usize,
	pub signatures: usize,
	pub backups: usize,
	pub room_keys: usize,
	pub to_device: usize,
	/// Peers' to-device message IDs Synapse had received, kept for dedup.
	#[serde(default)]
	pub to_device_seen: usize,
	pub account_data: usize,
	pub tags: usize,
	pub filters: usize,
	pub push_rules: usize,
	pub pushers: usize,
	pub rooms: usize,
	pub events: usize,
	pub outliers: usize,
	pub rejected: usize,
	pub soft_failed: usize,
	/// Thread replies imported as plain messages: their root wasn't imported.
	#[serde(default)]
	pub orphan_thread_replies: usize,
	/// Events that follow history Synapse never fetched: "<room> before
	/// <event>", each filled from peers when `/messages` pages back to it.
	#[serde(default)]
	pub history_gaps: Vec<String>,
	pub public_rooms: usize,
	pub aliases: usize,
	pub forgotten_rooms: usize,
	pub out_of_band: usize,
	pub receipts: usize,
	pub unread_counts: usize,
	pub notifications: usize,
	pub media: usize,
	pub remote_media: usize,
	pub media_bytes: u64,
	/// Dry run only: what copying the media would add to the downtime.
	pub media_copy_estimate_secs: Option<u64>,
	#[serde(skip)]
	pub(super) media_copied: media::Copied,
	pub presence: usize,
	pub appservices: usize,
	/// Events queued for appservices that Synapse hadn't delivered to them.
	#[serde(default)]
	pub appservice_backlog: usize,
	/// To-device messages queued for other servers that Synapse hadn't sent.
	#[serde(default)]
	pub to_device_outbound: usize,
	pub blocked_rooms: usize,
	pub registration_tokens: usize,
	pub delayed_events: usize,
	/// Preflight's warnings: what the import can't carry over from the config,
	/// or a live database in a dry run.
	pub warnings: Vec<String>,
	pub skipped: Vec<String>,
}

impl Report {
	pub fn write_json(&self, path: &Path) -> Result {
		let json = serde_json::to_vec_pretty(self).expect("the report serializes");

		write_private(path, &json)
			.map_err(|e| err!("Cannot write the import report to {}: {e}", path.display()))
	}

	pub(super) fn skip(&mut self, why: String) { self.skipped.push(why); }

	/// A row's value, or `None` with the row reported as skipped, so one
	/// malformed row doesn't stop the import.
	pub(super) fn keep<T>(&mut self, what: impl Display, value: Result<T>) -> Option<T> {
		value
			.map_err(|e| self.skip(format!("{what}: {e}")))
			.ok()
	}

	pub(super) fn count(counter: &mut usize) { *counter = counter.saturating_add(1); }

	pub(super) fn log(&self) {
		let mut counts = serde_json::to_value(self).expect("the report serializes");
		counts
			.as_object_mut()
			.expect("the report is an object")
			.retain(|key, _| key != "skipped" && key != "warnings");

		info!(skipped = self.skipped.len(), "Synapse import finished: {counts}");
		skipped::log(&self.skipped);
		if let Some(secs) = self.media_copy_estimate_secs {
			warn!(
				"Dry run: copying the media ({} bytes) adds about {secs}s to the downtime, \
				 which this run's own duration leaves out",
				self.media_bytes
			);
		}
	}
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::Report;

	#[test]
	fn a_report_from_before_failures_were_written_reads_as_complete() {
		let mut older = serde_json::to_value(Report::default()).expect("serializes");
		let fields = older.as_object_mut().expect("an object");
		for field in ["incomplete", "error", "orphan_thread_replies"] {
			assert!(fields.remove(field).is_some(), "{field} is written");
		}

		let read: Report = serde_json::from_value(older).expect("reads");
		assert!(!read.incomplete && read.error.is_none());
	}

	#[test]
	fn a_failed_import_is_marked_with_its_error() {
		let report = Report {
			incomplete: true,
			error: Some("room !r:x: event $e: boom".into()),
			..Report::default()
		};

		let json = serde_json::to_value(&report).expect("serializes");
		assert_eq!(
			(&json["incomplete"], &json["error"]),
			(&Value::Bool(true), &json!("room !r:x: event $e: boom"))
		);
	}
}

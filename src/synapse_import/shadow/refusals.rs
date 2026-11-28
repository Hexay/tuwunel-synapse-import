//! Changes since the shadow import that a delta can't carry over. Each would
//! leave tuwunel's history unlike Synapse's, so the delta refuses before it
//! writes anything, and the operator imports afresh.

use std::collections::HashSet;

use futures::StreamExt;
use tuwunel_core::{Err, Result};
use tuwunel_service::Services;

use super::{Watermark, erased_users, window::held};
use crate::source::Source;

/// Names shown per refusal; the rest are counted.
const SHOWN: usize = 5;

pub(super) async fn check(services: &Services, source: &Source, watermark: &Watermark) -> Result {
	let problems: Vec<String> = [
		gone_rooms(services, source).await?,
		newly_erased(source, watermark).await?,
		backfilled(services, source, watermark).await?,
	]
	.into_iter()
	.flatten()
	.collect();

	if problems.is_empty() {
		return Ok(());
	}

	Err!(
		"Cannot bring the shadow import up to date; import into a new database instead:\n- {}",
		problems.join("\n- ")
	)
}

/// Rooms deleted or purged in Synapse: tuwunel would keep their history.
async fn gone_rooms(services: &Services, source: &Source) -> Result<Option<String>> {
	let synapse: HashSet<String> = source
		.rows("SELECT room_id FROM rooms", &[])
		.await?
		.iter()
		.map(|row| row.get(0))
		.collect();

	let prefix = b"synapse_import_room:";
	let gone: Vec<String> = services.db["global"]
		.raw_keys_prefix(prefix)
		.filter_map(async |key| {
			let room_id = std::str::from_utf8(key.ok()?.strip_prefix(prefix)?).ok()?;
			(!synapse.contains(room_id)).then(|| room_id.to_owned())
		})
		.collect()
		.await;

	Ok(listed(
		&gone,
		"rooms the shadow imported are gone from Synapse (deleted or purged)",
	))
}

/// Their events were imported unpruned (see `rooms::events::convert`).
async fn newly_erased(source: &Source, watermark: &Watermark) -> Result<Option<String>> {
	let erased: Vec<String> = erased_users(source)
		.await?
		.difference(&watermark.erased)
		.cloned()
		.collect();

	Ok(listed(
		&erased,
		"users erased since the shadow import, whose events it holds unpruned",
	))
}

/// Backfill numbers events below every earlier one, and they may sit anywhere
/// in a room's history, which tuwunel only appends to.
async fn backfilled(
	services: &Services,
	source: &Source,
	watermark: &Watermark,
) -> Result<Option<String>> {
	let rows = source
		.rows(
			"SELECT e.room_id, e.event_id, e.outlier FROM events e LEFT JOIN rejections r USING \
			 (event_id) WHERE e.stream_ordering < $1 AND e.rejection_reason IS NULL AND \
			 r.event_id IS NULL",
			&[&watermark.events_min],
		)
		.await?;

	let mut rooms = Vec::new();
	for row in &rows {
		let room_id: String = row.get(0);
		if !held(services, row.get(1), row.get(2)).await && !rooms.contains(&room_id) {
			rooms.push(room_id);
		}
	}

	Ok(listed(
		&rooms,
		"rooms Synapse backfilled older events into since the shadow import",
	))
}

fn listed(items: &[String], what: &str) -> Option<String> {
	if items.is_empty() {
		return None;
	}

	let shown = items
		.iter()
		.take(SHOWN)
		.map(String::as_str)
		.collect::<Vec<_>>()
		.join(", ");

	let more = items.len().saturating_sub(SHOWN);
	Some(match more {
		| 0 => format!("{} {what}: {shown}", items.len()),
		| more => format!("{} {what}: {shown} and {more} more", items.len()),
	})
}

#[cfg(test)]
mod tests {
	use super::listed;

	#[test]
	fn nothing_listed_is_no_problem() {
		assert_eq!(listed(&[], "rooms"), None);
	}

	#[test]
	fn long_lists_are_cut_short() {
		let items: Vec<String> = (1..=7).map(|n| format!("!r{n}")).collect();
		assert_eq!(
			listed(&items, "rooms").as_deref(),
			Some("7 rooms: !r1, !r2, !r3, !r4, !r5 and 2 more")
		);
		assert_eq!(listed(&items[..1], "rooms").as_deref(), Some("1 rooms: !r1"));
	}
}

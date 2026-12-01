//! Which rooms a delta re-enters, and which of their events it reads again.

use std::collections::HashSet;

use futures::StreamExt;
use ruma::{EventId, OwnedRoomId, RoomId};
use tuwunel_core::{Result, info};
use tuwunel_service::Services;

use super::{Watermark, backfill};
use crate::source::Source;

/// Synapse numbers an event before committing it and persists rooms side by
/// side, so the shadow's snapshot may lack events below its highest position.
const SLACK: i64 = 10_000;

/// Events of a room past these positions are read again. Those tuwunel holds
/// are passed over, so the slack costs lookups, not imports.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Since {
	stream: i64,
	ex_outlier: i64,

	/// Synapse numbers backfill since the shadow below this (`backfilled_below`).
	pub(crate) backfilled_below: i64,

	/// The shadow's highest position: an event at or below it was persisted
	/// before the shadow, not live since.
	pub(crate) shadow_max: i64,
}

pub(crate) struct Window {
	pub(crate) since: Since,

	/// Rooms with an accepted event past `since` that tuwunel doesn't hold,
	/// or one Synapse backfilled since (`backfill`).
	rooms: HashSet<OwnedRoomId>,
}

impl Window {
	pub(super) async fn find(
		services: &Services,
		source: &Source,
		watermark: &Watermark,
	) -> Result<Self> {
		let since = Since {
			stream: events_since(watermark.events_max, watermark.events_persisted),
			ex_outlier: watermark.ex_outlier_max.saturating_sub(SLACK),
			backfilled_below: watermark.backfilled_below(),
			shadow_max: watermark.events_max,
		};

		let rows = source
			.rows(
				&format!(
					"SELECT e.room_id, e.event_id, e.outlier FROM events e LEFT JOIN rejections \
					 r USING (event_id) WHERE e.rejection_reason IS NULL AND r.event_id IS NULL \
					 {}",
					Since::condition_of(Some(since), 0)
				),
				&[&since.stream, &since.ex_outlier],
			)
			.await?;

		let mut rooms = entered(services).await;
		let reentered = rooms.len();
		let backfilled = backfill::classify(services, source, watermark).await?;
		rooms.extend(backfilled.prepended);
		for row in &rows {
			let Ok(room_id) = <&RoomId>::try_from(row.get::<_, &str>(0)) else {
				continue;
			};

			if !rooms.contains(room_id) && !held(services, row.get(1), row.get(2)).await {
				rooms.insert(room_id.to_owned());
			}
		}

		info!(
			"Delta: {} events past the shadow's positions; {} rooms to re-enter, {reentered} of \
			 them entered by an interrupted delta",
			rows.len(),
			rooms.len()
		);
		Ok(Self { since, rooms })
	}

	pub(crate) fn has(&self, room_id: &RoomId) -> bool { self.rooms.contains(room_id) }
}

/// Where a delta reads the events stream from: below anything a writer may
/// still have had in flight, which for a lagging writer of several (Synapse
/// workers' `stream_writers.events`) can be further back than the slack.
pub(super) fn events_since(events_max: i64, persisted: Option<i64>) -> i64 {
	let slack = events_max.saturating_sub(crate::failpoint::delta_slack(SLACK));
	persisted.map_or(slack, |persisted| slack.min(persisted))
}

/// The bound below which a delta reads backfill again: backfill is numbered
/// down from -1 and committed out of order as the forward stream is, so the
/// snapshot's lowest position takes the same slack, toward 0, and stops no
/// lower than a lagging writer's backfill position.
pub(super) fn backfilled_below(events_min: i64, persisted: Option<i64>) -> i64 {
	let slack = events_min.saturating_add(crate::failpoint::delta_slack(SLACK));
	persisted
		.map_or(slack, |persisted| slack.max(persisted))
		.min(0)
}

/// The lowest position any events writer has reported fully persisted; every
/// event below it was committed when the snapshot was taken.
pub(super) async fn persisted_position(source: &Source) -> Result<Option<i64>> {
	stream_position(
		source,
		"SELECT min(stream_id) FROM stream_positions WHERE stream_name = 'events'",
	)
	.await
}

/// The same for backfill, whose positions count down: the highest writer's.
pub(super) async fn persisted_backfill_position(source: &Source) -> Result<Option<i64>> {
	stream_position(
		source,
		"SELECT max(stream_id) FROM stream_positions WHERE stream_name = 'backfill'",
	)
	.await
}

async fn stream_position(source: &Source, sql: &str) -> Result<Option<i64>> {
	let rows = source.rows(sql, &[]).await?;

	Ok(rows
		.first()
		.and_then(|row| row.get::<_, Option<i64>>(0)))
}

impl Window {
	/// Recorded before the room's import, which may append every event of its
	/// window and stop before resetting its current state and extremities.
	pub(crate) fn enter(services: &Services, room_id: &RoomId) {
		crate::stamp(services, &format!("{ENTERED}{room_id}"));
	}
}

const ENTERED: &str = "synapse_import_delta_room:";

/// Every room this delta imported into, by any of its runs: what
/// `--import-verify-delta` checks, whichever phase a rerun resumed from.
pub(crate) async fn delta_rooms(services: &Services) -> Vec<String> {
	let mut rooms: Vec<String> = entered(services)
		.await
		.iter()
		.map(ToString::to_string)
		.collect();

	rooms.sort_unstable();
	rooms
}

/// Rooms a delta entered before it stopped: their events may all be held.
async fn entered(services: &Services) -> HashSet<OwnedRoomId> {
	services.db["global"]
		.raw_keys_prefix(ENTERED.as_bytes())
		.filter_map(async |key| {
			let room_id = key.ok()?.strip_prefix(ENTERED.as_bytes())?;
			OwnedRoomId::try_from(std::str::from_utf8(room_id).ok()?).ok()
		})
		.collect()
		.await
}

impl Since {
	/// `AND (...)` on `events e`, binding the two positions (`params`) from
	/// parameter `after + 1` on; nothing outside a delta.
	pub(crate) fn condition_of(since: Option<Self>, after: usize) -> String {
		let (stream, ex_outlier) = (after.saturating_add(1), after.saturating_add(2));
		since.map_or_else(String::new, |_| {
			format!(
				"AND (e.stream_ordering > ${stream} OR e.event_id IN (SELECT event_id FROM \
				 ex_outlier_stream WHERE event_stream_ordering > ${ex_outlier}))"
			)
		})
	}

	pub(crate) fn params(&self) -> [i64; 2] { [self.stream, self.ex_outlier] }
}

/// Whether tuwunel already holds an event as Synapse does: in the timeline
/// (or hidden there as soft-failed), or as an outlier. An invalid ID was
/// reported by the shadow import and is never stored.
pub(crate) async fn held(services: &Services, event_id: &str, outlier: bool) -> bool {
	let Ok(event_id) = <&EventId>::try_from(event_id) else {
		return true;
	};

	if services
		.timeline
		.get_pdu_id(event_id)
		.await
		.is_ok()
	{
		return true;
	}

	match outlier {
		| true => services
			.timeline
			.get_outlier_pdu_json(event_id)
			.await
			.is_ok(),
		| false =>
			services
				.pdu_metadata
				.is_event_soft_failed(event_id)
				.await,
	}
}

#[cfg(test)]
mod tests {
	use super::{
		super::super::source::TempDb, SLACK, Since, backfilled_below, events_since,
		persisted_backfill_position, persisted_position,
	};

	#[tokio::test]
	async fn a_lagging_event_writer_moves_the_window_back() {
		let db = TempDb::new(
			"writers",
			"CREATE TABLE stream_positions (stream_name TEXT, instance_name TEXT, stream_id \
			 BIGINT);
			 INSERT INTO stream_positions VALUES ('events', 'persister1', 50000), ('events', \
			 'persister2', 30000), ('to_device', 'persister1', 10);",
		);

		let persisted = persisted_position(&db.source().await)
			.await
			.expect("the query runs");
		assert_eq!(persisted, Some(30_000), "the lowest events writer");
		assert_eq!(events_since(50_000, persisted), 30_000, "behind persister2, not the slack");
		assert_eq!(
			events_since(50_000, Some(49_990)),
			50_000 - SLACK,
			"the slack when writers keep up"
		);
		assert_eq!(
			events_since(50_000, None),
			50_000 - SLACK,
			"a shadow recorded before writers were"
		);
	}

	#[tokio::test]
	async fn backfill_committed_after_the_snapshot_is_read_again() {
		let db = TempDb::new(
			"backfill_writers",
			"CREATE TABLE stream_positions (stream_name TEXT, instance_name TEXT, stream_id \
			 BIGINT);
			 INSERT INTO stream_positions VALUES ('backfill', 'persister1', -50000), ('backfill', \
			 'persister2', -30000), ('events', 'persister1', 9);",
		);

		let persisted = persisted_backfill_position(&db.source().await)
			.await
			.expect("the query runs");
		assert_eq!(persisted, Some(-30_000), "the lagging writer counts down least");
		assert_eq!(backfilled_below(-50_000, persisted), -30_000, "behind persister2");
		assert_eq!(
			backfilled_below(-50_000, Some(-49_990)),
			-50_000 + SLACK,
			"an id allocated before the snapshot's lowest and committed after it"
		);
		assert_eq!(backfilled_below(-50_000, None), -50_000 + SLACK, "one writer");
		assert_eq!(backfilled_below(-20, None), 0, "never a live event's position");
	}

	#[test]
	fn the_window_binds_after_the_callers_parameters() {
		let since = Since {
			stream: 5,
			ex_outlier: 7,
			backfilled_below: -3,
			shadow_max: 9,
		};
		assert_eq!(Since::condition_of(None, 1), "");
		let condition = Since::condition_of(Some(since), 1);
		assert!(condition.contains("stream_ordering > $2"), "{condition}");
		assert!(condition.contains("event_stream_ordering > $3"), "{condition}");
		assert_eq!(since.params(), [5, 7]);
	}
}

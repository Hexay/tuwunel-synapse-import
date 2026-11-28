//! Which rooms a delta re-enters, and which of their events it reads again.

use std::collections::HashSet;

use futures::StreamExt;
use ruma::{EventId, OwnedRoomId, RoomId};
use tuwunel_core::{Result, info};
use tuwunel_service::Services;

use super::Watermark;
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
}

pub(crate) struct Window {
	pub(crate) since: Since,

	/// Rooms with an accepted event past `since` that tuwunel doesn't hold.
	rooms: HashSet<OwnedRoomId>,
}

impl Window {
	pub(super) async fn find(
		services: &Services,
		source: &Source,
		watermark: &Watermark,
	) -> Result<Self> {
		let since = Since {
			stream: watermark.events_max.saturating_sub(SLACK),
			ex_outlier: watermark.ex_outlier_max.saturating_sub(SLACK),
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

	/// Recorded before the room's import, which may append every event of its
	/// window and stop before resetting its current state and extremities.
	pub(crate) fn enter(services: &Services, room_id: &RoomId) {
		crate::stamp(services, &format!("{ENTERED}{room_id}"));
	}
}

const ENTERED: &str = "synapse_import_delta_room:";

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

	/// Events past this position, by `stream_ordering` alone.
	pub(crate) fn stream(&self) -> i64 { self.stream }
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
	use super::Since;

	#[test]
	fn the_window_binds_after_the_callers_parameters() {
		let since = Since { stream: 5, ex_outlier: 7 };
		assert_eq!(Since::condition_of(None, 1), "");
		let condition = Since::condition_of(Some(since), 1);
		assert!(condition.contains("stream_ordering > $2"), "{condition}");
		assert!(condition.contains("event_stream_ordering > $3"), "{condition}");
		assert_eq!(since.params(), [5, 7]);
	}
}

//! Events Synapse backfilled since the shadow import. It numbers them below
//! every position the shadow read (`Since::backfilled_below`). Those older
//! than all of a room's history in tuwunel are prepended to it, as tuwunel's
//! own backfill would (`rooms::backfill`); one inside that history fills a gap
//! tuwunel has no place for, and refuses the delta (`refusals`).

use std::collections::{HashMap, HashSet};

use ruma::{OwnedRoomId, RoomId};
use tuwunel_core::Result;
use tuwunel_service::Services;

use super::{Watermark, window::held};
use crate::source::Source;

#[derive(Default)]
pub(crate) struct Backfilled {
	/// Rooms to prepend to; events stored only as outliers count here too.
	pub(crate) prepended: HashSet<OwnedRoomId>,

	/// Rooms with a backfilled timeline event at or after their oldest one.
	pub(crate) refused: Vec<String>,
}

pub(crate) async fn classify(
	services: &Services,
	source: &Source,
	watermark: &Watermark,
) -> Result<Backfilled> {
	let rows = source
		.rows(
			"SELECT e.room_id, e.event_id, e.outlier, e.topological_ordering FROM events e LEFT \
			 JOIN rejections r USING (event_id) WHERE e.stream_ordering < $1 AND \
			 e.rejection_reason IS NULL AND r.event_id IS NULL",
			&[&watermark.events_min],
		)
		.await?;

	let mut oldest: HashMap<String, Option<i64>> = HashMap::new();
	let mut backfilled = Backfilled::default();
	for row in &rows {
		let room: String = row.get(0);
		let outlier: bool = row.get(2);
		if held(services, row.get(1), outlier).await {
			continue;
		}

		let Ok(room_id) = OwnedRoomId::try_from(room.as_str()) else {
			continue;
		};

		if !oldest.contains_key(&room) {
			oldest.insert(room.clone(), oldest_depth(services, &room_id).await);
		}

		let older = oldest[&room].is_none_or(|oldest| row.get::<_, i64>(3) < oldest);
		if outlier || older {
			backfilled.prepended.insert(room_id);
		} else if !backfilled.refused.contains(&room) {
			backfilled.refused.push(room);
		}
	}

	backfilled.prepended.retain(|room_id| {
		!backfilled
			.refused
			.iter()
			.any(|room| room == room_id.as_str())
	});

	Ok(backfilled)
}

/// The depth of the oldest event of the room's timeline in tuwunel, which
/// Synapse's topological ordering equals; `None` for a room without one.
pub(crate) async fn oldest_depth(services: &Services, room_id: &RoomId) -> Option<i64> {
	let first = services
		.timeline
		.first_pdu_in_room(room_id)
		.await
		.ok()?;

	i64::try_from(u64::from(first.depth)).ok()
}

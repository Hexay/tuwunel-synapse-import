//! Events Synapse backfilled since the shadow import. It numbers them below
//! every position the shadow read, though one may commit after a lower one
//! did: each read below `Since::backfilled_below` that tuwunel holds no copy
//! of counts. Those older than all of a room's history in tuwunel are
//! prepended to it, as tuwunel's own backfill would; those inside it go into
//! the mid-history gaps the shadow reserved (both `rooms::backfill`). A room
//! where one fits no gap with counts left refuses the delta (`refusals`).

use std::collections::{HashMap, HashSet};

use ruma::{OwnedRoomId, RoomId};
use tuwunel_core::Result;
use tuwunel_matrix::room_version;
use tuwunel_service::Services;

use super::{Watermark, window::held};
use crate::{
	rooms::{convert, plan_gap_fill},
	source::Source,
};

/// A room's oldest depth in tuwunel when a delta first entered it.
const OLDEST: &str = "synapse_import_delta_oldest:";

#[derive(Default)]
pub(crate) struct Backfilled {
	/// Rooms to prepend to; events stored only as outliers count here too.
	pub(crate) prepended: HashSet<OwnedRoomId>,

	/// Rooms with a backfilled timeline event at or after their oldest one
	/// that no reserved gap has room for.
	pub(crate) refused: Vec<String>,
}

pub(crate) async fn classify(
	services: &Services,
	source: &Source,
	watermark: &Watermark,
) -> Result<Backfilled> {
	let rows = source
		.rows(
			"SELECT e.room_id, e.event_id, e.outlier, e.topological_ordering, e.stream_ordering \
			 FROM events e LEFT JOIN rejections r USING (event_id) WHERE e.stream_ordering < $1 \
			 AND e.rejection_reason IS NULL AND r.event_id IS NULL",
			&[&watermark.backfilled_below()],
		)
		.await?;

	let mut oldest: HashMap<String, Option<i64>> = HashMap::new();
	let mut within: HashMap<OwnedRoomId, Vec<(i64, bool)>> = HashMap::new();
	let mut backfilled = Backfilled::default();
	for row in &rows {
		let (room, event_id): (String, &str) = (row.get(0), row.get(1));
		let outlier: bool = row.get(2);
		let read_by_shadow = row.get::<_, i64>(4) >= watermark.events_min;
		if held(services, event_id, outlier || read_by_shadow).await {
			continue;
		}

		let Ok(room_id) = OwnedRoomId::try_from(room.as_str()) else {
			continue;
		};

		if !oldest.contains_key(&room) {
			oldest.insert(room.clone(), pinned_oldest_depth(services, &room_id).await);
		}

		let depth: i64 = row.get(3);
		if outlier || oldest[&room].is_none_or(|oldest| depth < oldest) {
			backfilled.prepended.insert(room_id);
		} else if storable(services, source, &room_id, event_id).await? {
			within
				.entry(room_id)
				.or_default()
				.push((depth, true));
		}
	}

	for (room_id, mut events) in within {
		events.sort_unstable_by(|a, b| b.cmp(a));
		if plan_gap_fill(services, &room_id, &events)
			.await
			.fits_required
		{
			backfilled.prepended.insert(room_id);
		} else {
			backfilled.refused.push(room_id.to_string());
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

/// Whether the delta could store the event: one it can't is reported, never
/// placed, so it needs no gap.
async fn storable(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	event_id: &str,
) -> Result<bool> {
	let Ok(version) = services.state.get_room_version(room_id).await else {
		return Ok(true);
	};

	let rows = source
		.rows("SELECT json FROM event_json WHERE event_id = $1", &[&event_id])
		.await?;

	let Some(json) = rows.first().map(|row| row.get::<_, String>(0)) else {
		return Ok(false);
	};

	let rules = room_version::rules(&version)?;
	Ok(convert(room_id, event_id, &json, &version, &rules, &HashSet::new()).is_ok())
}

/// The depth of the oldest event of the room's timeline in tuwunel, which
/// Synapse's topological ordering equals, as the delta first found it; `None`
/// for a room without one. Recorded on the first call, so a rerun splits the
/// room's backfill where the interrupted run did, not below what it prepended.
pub(crate) async fn pinned_oldest_depth(services: &Services, room_id: &RoomId) -> Option<i64> {
	let global = &services.db["global"];
	let key = format!("{OLDEST}{room_id}");
	if let Ok(pinned) = global.get_blocking(key.as_bytes()) {
		return <[u8; 8]>::try_from(&*pinned)
			.ok()
			.map(i64::from_be_bytes);
	}

	let depth = oldest_depth(services, room_id).await;
	let value = depth.map_or_else(Vec::new, |depth| depth.to_be_bytes().to_vec());
	global.insert(key.as_bytes(), value);
	depth
}

async fn oldest_depth(services: &Services, room_id: &RoomId) -> Option<i64> {
	let first = services
		.timeline
		.first_pdu_in_room(room_id)
		.await
		.ok()?;

	i64::try_from(u64::from(first.depth)).ok()
}

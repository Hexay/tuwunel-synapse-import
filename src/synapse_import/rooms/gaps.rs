//! Events that follow history Synapse never fetched (its
//! `event_backward_extremities`, mid-timeline). Each gets counts reserved
//! below it, which `/messages` fills from the room's servers later (the
//! service's `timeline/gap.rs`); the report names each gap.

use std::collections::HashSet;

use ruma::RoomId;
use tuwunel_core::Result;
use tuwunel_matrix::{Event as _, PduEvent};
use tuwunel_service::{
	Services,
	rooms::timeline::{GapReservation, RawPduId},
};

use super::super::{Report, source::Source};

pub(super) async fn backward_extremities(
	source: &Source,
	room_id: &RoomId,
) -> Result<HashSet<String>> {
	let rows = source
		.rows(
			"SELECT event_id FROM event_backward_extremities WHERE room_id = $1",
			&[&room_id.as_str()],
		)
		.await?;

	Ok(rows
		.iter()
		.map(|row| row.get::<_, &str>(0).to_owned())
		.collect())
}

/// Counts reserved for `pdu`'s gap, when a predecessor is one Synapse lacked
/// and tuwunel doesn't hold either. The room's first event is left to
/// backfill, which prepends below it.
pub(super) async fn reserve(
	services: &Services,
	extremities: &HashSet<String>,
	pdu: &PduEvent,
) -> Option<GapReservation> {
	let mut follows_gap = false;
	for prev in pdu
		.prev_events()
		.filter(|prev| extremities.contains(prev.as_str()))
	{
		if services.timeline.get_pdu_id(prev).await.is_err() {
			follows_gap = true;
			break;
		}
	}

	if !follows_gap
		|| services
			.timeline
			.first_item_in_room(pdu.room_id())
			.await
			.is_err()
	{
		return None;
	}

	Some(services.timeline.reserve_history_gap())
}

pub(super) fn mark(
	services: &Services,
	report: &mut Report,
	pdu: &PduEvent,
	pdu_id: &RawPduId,
	gap: Option<GapReservation>,
) {
	if let Some(gap) = gap {
		services.timeline.mark_history_gap(pdu_id, gap);
		report
			.history_gaps
			.push(format!("{} before {}", pdu.room_id(), pdu.event_id()));
	}
}

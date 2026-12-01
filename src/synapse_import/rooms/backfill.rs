//! A delta's share of what Synapse backfilled since the shadow
//! (`shadow::backfill`): stored as outliers, then each timeline event given its
//! state and placed, newest first. One older than the room's oldest in
//! tuwunel, at a position the shadow had read (`events::older_than`), is
//! prepended; one inside the room's history goes into the reserved
//! mid-history gap it lies in (`plan`, the service's `timeline/gap`).
//! Current state is left alone: the room's import resets it after.

use std::{collections::HashSet, pin::pin};

use futures::TryStreamExt;
use ruma::{CanonicalJsonObject, OwnedUserId, RoomId, RoomVersionId};
use tuwunel_core::{Err, Result};
use tuwunel_matrix::PduEvent;
use tuwunel_service::{
	Services,
	rooms::timeline::{ImportGap, RawPduId},
};

use super::{
	super::{
		Report,
		shadow::{Since, held, oldest_depth},
		source::Source,
	},
	event_state::EventStates,
	events::{self, Placement, Rows},
};

#[expect(clippy::too_many_arguments)]
pub(super) async fn prepend(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	version: &RoomVersionId,
	since: Since,
	erased: &HashSet<OwnedUserId>,
	states: &mut EventStates,
	report: &mut Report,
) -> Result {
	let below = [since.backfilled_below];
	let rows = Rows {
		condition: "AND e.stream_ordering < $2",
		positions: &below,
	};

	events::store_outliers_where(services, source, room_id, version, rows, erased, report)
		.await?;

	// Without a timeline here yet, the room's whole timeline is older.
	let oldest = oldest_depth(services, room_id).await;
	let depth = oldest.unwrap_or(i64::MAX);

	let mut older = pin!(events::older_than(source, room_id, depth, since.shadow_max).await?);
	while let Some(placement) = older.try_next().await? {
		let Some((pdu, json)) = ready(services, source, &placement, states, report).await? else {
			continue;
		};

		let pdu_id = services
			.timeline
			.prepend_imported_pdu(&pdu, &json)
			.await?;

		record(services, &placement, &pdu_id);
		Report::count(&mut report.backfilled);
	}

	match oldest {
		| Some(depth) => fill_gaps(services, source, room_id, since, depth, states, report).await,
		| None => Ok(()),
	}
}

/// The events Synapse backfilled into the room's history at or above `depth`
/// that tuwunel lacks, each into the gap `plan` gives it. An outlier backfill
/// made a timeline event keeps its position (`events::backfilled_within`):
/// one that fits no gap is appended, as before.
async fn fill_gaps(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	since: Since,
	depth: i64,
	states: &mut EventStates,
	report: &mut Report,
) -> Result {
	let mut pending = Vec::new();
	let mut within = pin!(
		events::backfilled_within(
			source,
			room_id,
			since.backfilled_below,
			since.shadow_max,
			depth
		)
		.await?
	);
	while let Some(placement) = within.try_next().await? {
		if !held(services, placement.event_id.as_str(), false).await {
			pending.push(placement);
		}
	}

	if pending.is_empty() {
		return Ok(());
	}

	let events: Vec<(i64, bool)> = pending
		.iter()
		.map(|placement| {
			let (topological, stream) = placement.synapse_position;
			(topological, stream < since.backfilled_below)
		})
		.collect();

	let Some(Plan { mut gaps, into }) = plan(services, room_id, &events).await else {
		return Err!("Synapse backfilled history into {room_id} that no gap of it has room for");
	};

	for (placement, gap) in pending.iter().zip(into) {
		let Some(gap) = gap else {
			continue;
		};

		let Some((pdu, json)) = ready(services, source, placement, states, report).await? else {
			continue;
		};

		let pdu_id = services
			.timeline
			.insert_imported_in_gap(&mut gaps[gap], &pdu, &json)
			.await?;

		record(services, placement, &pdu_id);
		Report::count(&mut report.gap_backfilled);
	}

	for gap in &gaps {
		services.timeline.save_import_gap(gap);
	}

	Ok(())
}

pub(crate) struct Plan {
	gaps: Vec<ImportGap>,

	/// Per event, the index of its gap; `None` for one left to append.
	into: Vec<Option<usize>>,
}

/// The gap each event at its depth (newest first) goes into: the first that
/// it lies in with counts left. `None` when a required event fits none, which
/// refuses the delta (`shadow::refusals`); the others are left out.
pub(crate) async fn plan(
	services: &Services,
	room_id: &RoomId,
	events: &[(i64, bool)],
) -> Option<Plan> {
	let gaps = services.timeline.import_gaps(room_id).await;
	let mut free: Vec<u64> = gaps.iter().map(ImportGap::free).collect();
	let mut into = Vec::with_capacity(events.len());
	for &(depth, required) in events {
		let gap = u64::try_from(depth).ok().and_then(|depth| {
			gaps.iter()
				.zip(&free)
				.position(|(gap, &free)| free > 0 && gap.fits(depth))
		});

		match gap {
			| Some(gap) => free[gap] = free[gap].saturating_sub(1),
			| None if required => return None,
			| None => {},
		}

		into.push(gap);
	}

	Some(Plan { gaps, into })
}

/// The stored outlier of a placement, once given its state; `None` for one
/// held, not stored (already reported), without state, or soft-failed
/// (counted).
async fn ready(
	services: &Services,
	source: &Source,
	placement: &Placement,
	states: &mut EventStates,
	report: &mut Report,
) -> Result<Option<(PduEvent, CanonicalJsonObject)>> {
	let event_id = &placement.event_id;
	if held(services, event_id.as_str(), false).await {
		return Ok(None);
	}

	let Ok(json) = services
		.timeline
		.get_outlier_pdu_json(event_id)
		.await
	else {
		return Ok(None);
	};

	let pdu = services
		.timeline
		.get_outlier_pdu(event_id)
		.await?;

	if states
		.state_before(services, source, &pdu, placement.state_group, report)
		.await?
		.is_none()
	{
		return Ok(None);
	}

	if placement.soft_failed {
		services
			.pdu_metadata
			.mark_event_soft_failed(event_id);
		Report::count(&mut report.soft_failed);
		return Ok(None);
	}

	Ok(Some((pdu, json)))
}

fn record(services: &Services, placement: &Placement, pdu_id: &RawPduId) {
	let (topological, stream) = placement.synapse_position;
	services.timeline.record_synapse_position(
		u64::from_be_bytes(pdu_id.shortroomid()),
		topological,
		stream,
		pdu_id.pdu_count(),
	);
}

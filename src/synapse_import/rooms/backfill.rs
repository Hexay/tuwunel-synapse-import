//! A delta's share of what Synapse backfilled since the shadow
//! (`shadow::backfill`): stored as outliers, then each timeline event given its
//! state and placed, newest first. One older than the room's oldest in
//! tuwunel before the delta, at a position the shadow had read
//! (`events::older_than`), is prepended; one inside the room's history goes
//! into the reserved mid-history gap it lies in (`gap_plan`, the service's
//! `timeline/gap`). Current state is left alone: the room's import resets it
//! after.
//!
//! A rerun of an interrupted delta splits the room at the same depth
//! (`shadow::pinned_oldest_depth`), and indexes and records the position of
//! each event an earlier run placed again: the service stores an event and
//! indexes it apart, and its position is recorded after.

use std::{collections::HashSet, pin::pin};

use futures::TryStreamExt;
use ruma::{CanonicalJsonObject, OwnedUserId, RoomId, RoomVersionId};
use tuwunel_core::{Result, warn};
use tuwunel_matrix::PduEvent;
use tuwunel_service::{Services, rooms::timeline::RawPduId};

use super::{
	super::{
		Report, failpoint,
		shadow::{Since, held, pinned_oldest_depth},
		source::Source,
	},
	event_state::EventStates,
	events::{self, Placement, Rows},
	gap_plan::{Plan, plan},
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
	skipped: &mut HashSet<String>,
	report: &mut Report,
) -> Result {
	let oldest = pinned_oldest_depth(services, room_id).await;
	let below = [since.backfilled_below];
	let rows = Rows {
		condition: "AND e.stream_ordering < $2",
		positions: &below,
	};

	events::store_outliers_where(
		services, source, room_id, version, rows, erased, skipped, report,
	)
	.await?;

	// Without a timeline here yet, the room's whole timeline is older.
	let depth = oldest.unwrap_or(i64::MAX);

	let mut older = pin!(events::older_than(source, room_id, depth, since.shadow_max).await?);
	while let Some(placement) = older.try_next().await? {
		if repaired(services, &placement).await? {
			continue;
		}

		let Some((pdu, json)) = ready(services, source, &placement, states, report).await? else {
			continue;
		};

		let pdu_id = services
			.timeline
			.prepend_imported_pdu(&pdu, &json)
			.await?;

		failpoint::reached("delta_prepend", report.backfilled.saturating_add(1)).await;
		record(services, &placement, &pdu_id);
		Report::count(&mut report.backfilled);
	}

	match oldest {
		| Some(depth) => fill_gaps(services, source, room_id, since, depth, states, report).await,
		| None => Ok(()),
	}
}

/// The events Synapse backfilled into the room's history at or above `depth`
/// that tuwunel lacks, each into the gap `plan` gives it. Only those ready to
/// place are planned, so one without state takes no count. An outlier
/// backfill made a timeline event keeps its position
/// (`events::backfilled_within`): one that fits no gap is appended, as before;
/// a required one is reported, `refusals` having let the delta through.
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
		if !repaired(services, &placement).await?
			&& ready(services, source, &placement, states, report)
				.await?
				.is_some()
		{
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

	let Plan { mut gaps, into, fits_required } = plan(services, room_id, &events).await;
	if !fits_required {
		warn!("Synapse backfilled history into {room_id} that no gap of it has room for");
	}

	for (placement, gap) in pending.iter().zip(into) {
		let Some(gap) = gap else {
			if placement.synapse_position.1 < since.backfilled_below {
				report.skip(format!(
					"{room_id} event {}: Synapse backfilled it into the room's history where no \
					 gap the shadow reserved has room",
					placement.event_id
				));
			}
			continue;
		};

		let (pdu, json) = stored(services, placement).await?;
		let pdu_id = services
			.timeline
			.insert_imported_in_gap(&mut gaps[gap], &pdu, &json)
			.await?;

		// Before the gap's row moves and the position is recorded: a rerun must repair both.
		failpoint::reached("delta_gap_fill", report.gap_backfilled.saturating_add(1)).await;
		record(services, placement, &pdu_id);
		Report::count(&mut report.gap_backfilled);
	}

	for gap in &gaps {
		services.timeline.save_import_gap(gap);
	}

	Ok(())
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
	if held(services, placement.event_id.as_str(), false).await {
		return Ok(None);
	}

	let Ok((pdu, json)) = stored(services, placement).await else {
		return Ok(None);
	};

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
			.mark_event_soft_failed(&placement.event_id);
		Report::count(&mut report.soft_failed);
		return Ok(None);
	}

	Ok(Some((pdu, json)))
}

async fn stored(
	services: &Services,
	placement: &Placement,
) -> Result<(PduEvent, CanonicalJsonObject)> {
	let event_id = &placement.event_id;
	let json = services
		.timeline
		.get_outlier_pdu_json(event_id)
		.await?;
	let pdu = services
		.timeline
		.get_outlier_pdu(event_id)
		.await?;

	Ok((pdu, json))
}

/// Whether an earlier run placed the event; if so, indexes it and records its
/// position again, which that run may have stopped before.
async fn repaired(services: &Services, placement: &Placement) -> Result<bool> {
	let Ok(pdu_id) = services
		.timeline
		.get_pdu_id(&placement.event_id)
		.await
	else {
		return Ok(false);
	};

	let pdu = services.timeline.get_pdu_from_id(&pdu_id).await?;
	services
		.timeline
		.index_imported_pdu(&pdu_id, &pdu);
	record(services, placement, &pdu_id);
	Ok(true)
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

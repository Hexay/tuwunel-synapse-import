//! One room: its events, the state at each, its current state and forward
//! extremities. Modelled on how tuwunel accepts a federated event: stored as
//! an outlier first, then given its state and appended.

use std::{collections::HashSet, pin::pin};

use futures::TryStreamExt;
use ruma::{OwnedUserId, RoomId, RoomVersionId};
use tuwunel_core::{Error, Result, err};
use tuwunel_matrix::Event as _;
use tuwunel_service::{
	Services,
	rooms::{state::RoomMutexGuard, timeline::RawPduId},
};

use super::{
	super::{Report, failpoint, shadow::Since, source::Source},
	backfill,
	current::{set_current_state, set_forward_extremities},
	event_state::EventStates,
	events::{self, Placement},
	gaps, redactions,
	relations::{self, Orphans},
	state::StateGroups,
};

/// Events appended between returns of freed memory to the system: room workers
/// are plain threads, which tuwunel's runtime never trims, and the retained
/// pages were half of the bulk fixture's peak RSS (migrator r4-perf.md).
const TRIM_EVERY: usize = 5_000;

pub(super) async fn import(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	version: &RoomVersionId,
	since: Option<Since>,
	erased: &HashSet<OwnedUserId>,
	report: &mut Report,
) -> Result {
	let shortroomid = services
		.short
		.get_or_create_shortroomid(room_id)
		.await;

	let mut skipped =
		events::store_outliers(services, source, room_id, version, since, erased, report).await?;

	let mut states = EventStates::new(StateGroups::load(services, source, room_id).await?);
	let state_lock = services.state.mutex.lock(room_id).await;

	if let Some(since) = since {
		backfill::prepend(
			services,
			source,
			room_id,
			version,
			since,
			erased,
			&mut states,
			&mut skipped,
			report,
		)
		.await?;
	}

	let mut orphans = Orphans::default();
	let appended = append_timeline(
		services,
		source,
		room_id,
		since,
		&mut states,
		&state_lock,
		&mut orphans,
		report,
	)
	.await?;
	if since.is_some() && appended > 0 {
		failpoint::reached("delta_room_appended", 1).await;
	}

	let state = set_current_state(services, source, room_id, &state_lock).await?;
	let extremities =
		set_forward_extremities(services, source, room_id, &skipped, &state_lock).await?;

	let dropped = states
		.groups
		.dropped
		.saturating_add(state)
		.saturating_add(extremities);

	if dropped > 0 {
		report.skip(format!(
			"{room_id}: left out {dropped} state entries with an invalid event ID and forward \
			 extremities naming an event that wasn't imported"
		));
	}

	relations::relate_late(services, source, room_id, since, orphans, report).await?;

	// After current state, so the room's power levels decide who could redact.
	redactions::apply_late(services, source, room_id, shortroomid, &state_lock, report).await
}

/// Gives each timeline event the state before it, then appends it, or only
/// marks it soft-failed. A failure names the event.
#[expect(clippy::too_many_arguments)]
async fn append_timeline(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	since: Option<Since>,
	states: &mut EventStates,
	state_lock: &RoomMutexGuard,
	orphans: &mut Orphans,
	report: &mut Report,
) -> Result<usize> {
	let mut timeline = pin!(events::timeline(source, room_id, since).await?);
	let extremities = gaps::backward_extremities(source, room_id).await?;
	let mut appended: usize = 0;
	while let Some(placement) = timeline.try_next().await? {
		let Placement {
			event_id,
			state_group,
			soft_failed,
			synapse_position: (topological, stream),
		} = placement;
		let event_id = &event_id;
		let at = |e: Error| err!("event {event_id}: {e}");
		let record = |pdu_id: RawPduId| {
			services.timeline.record_synapse_position(
				u64::from_be_bytes(pdu_id.shortroomid()),
				topological,
				stream,
				pdu_id.pdu_count(),
			);
		};

		// Appended by an earlier run that stopped partway through this room.
		if let Ok(pdu_id) = services.timeline.get_pdu_id(event_id).await {
			record(pdu_id);
			continue;
		}

		// Not stored when it couldn't be converted, which is already reported.
		let Ok(json) = services
			.timeline
			.get_outlier_pdu_json(event_id)
			.await
		else {
			continue;
		};

		let pdu = services
			.timeline
			.get_outlier_pdu(event_id)
			.await
			.map_err(at)?;

		let Some(shortstatehash) = states
			.state_before(services, source, &pdu, state_group, report)
			.await
			.map_err(at)?
		else {
			continue;
		};

		// The next event's state is stored as a diff against the room's current one.
		services
			.state
			.set_room_state(room_id, shortstatehash, state_lock);

		if soft_failed {
			services
				.pdu_metadata
				.mark_as_referenced(room_id, pdu.prev_events());
			services
				.pdu_metadata
				.mark_event_soft_failed(event_id);
			Report::count(&mut report.soft_failed);
			continue;
		}

		let gap = gaps::reserve(services, &extremities, &pdu).await;
		let (pdu_id, degraded) = services
			.timeline
			.append_imported_pdu(&pdu, json, state_lock)
			.await
			.map_err(at)?;

		let orphaned = orphans.note(room_id, event_id, degraded, report);
		record(pdu_id);
		gaps::mark(services, report, &pdu, &pdu_id, gap);
		if orphaned {
			failpoint::reached("orphan_reply", orphans.len()).await;
		}

		Report::count(&mut report.events);
		Report::count(&mut appended);
		if appended.is_multiple_of(TRIM_EVERY) {
			_ = tuwunel_core::alloc::trim();
		}

		failpoint::reached("room_events", appended).await;
	}

	Ok(appended)
}

//! One room: its events, the state at each, its current state and forward
//! extremities. Modelled on how tuwunel accepts a federated event: stored as
//! an outlier first, then given its state and appended.

use std::{collections::HashSet, pin::pin, sync::Arc};

use futures::TryStreamExt;
use ruma::{EventId, OwnedUserId, RoomId, RoomVersionId, events::StateEventType};
use tuwunel_core::{Result, err};
use tuwunel_matrix::Event as _;
use tuwunel_service::{
	Services,
	rooms::{state::RoomMutexGuard, state_compressor::CompressedState, timeline::RawPduId},
};

use super::{
	super::{
		Report, failpoint,
		shadow::{Since, held},
		source::Source,
	},
	event_state::EventStates,
	events::{self, Placement, imported},
	gaps,
	redactions,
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

	let skipped =
		events::store_outliers(services, source, room_id, version, since, erased, report).await?;

	let mut states = EventStates::new(StateGroups::load(services, source, room_id).await?);
	let state_lock = services.state.mutex.lock(room_id).await;

	let appended =
		append_timeline(services, source, room_id, since, &mut states, &state_lock, report)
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

	// After current state, so the room's power levels decide who could redact.
	redactions::apply_late(services, source, room_id, shortroomid, &state_lock, report).await
}

/// Gives each timeline event the state before it, then appends it, or only
/// marks it soft-failed.
async fn append_timeline(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	since: Option<Since>,
	states: &mut EventStates,
	state_lock: &RoomMutexGuard,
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
			.await?;

		let before = states
			.groups
			.before(services, source, &pdu, state_group)
			.await
			.and_then(|before| {
				before.ok_or_else(|| err!("Synapse doesn't record the state before it"))
			})
			.and_then(|before| states.resolve(before));

		let Some(before) = report.keep(format_args!("{room_id} event {event_id}"), before) else {
			continue;
		};

		let shortstatehash = states
			.set(services, event_id, room_id, before)
			.await?;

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
		let pdu_id = services
			.timeline
			.append_imported_pdu(&pdu, json, state_lock)
			.await?;

		record(pdu_id);
		gaps::mark(services, report, &pdu, &pdu_id, gap);

		Report::count(&mut report.events);
		Report::count(&mut appended);
		if appended.is_multiple_of(TRIM_EVERY) {
			_ = tuwunel_core::alloc::trim();
		}

		failpoint::reached("room_events", appended).await;
	}

	Ok(appended)
}

/// Synapse's current state, installed as the room's, with membership caches
/// brought in line. Events that couldn't be imported stay in it, as they do in
/// the state other servers hold. Returns how many entries had an invalid ID.
async fn set_current_state(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	state_lock: &RoomMutexGuard,
) -> Result<usize> {
	let rows = source
		.rows(
			"SELECT type, state_key, event_id FROM current_state_events WHERE room_id = $1",
			&[&room_id.as_str()],
		)
		.await?;

	// Appending leaves the member counts to force_state, which isn't reached here.
	if rows.is_empty() {
		services
			.state_cache
			.update_joined_count(room_id)
			.await;

		return Ok(0);
	}

	let mut dropped: usize = 0;
	let mut state = CompressedState::new();
	for row in &rows {
		let Ok(event_id) = <&EventId>::try_from(row.get::<_, &str>(2)) else {
			dropped = dropped.saturating_add(1);
			continue;
		};

		let event_type = StateEventType::from(row.get::<_, &str>(0));
		let key = services
			.short
			.get_or_create_shortstatekey(&event_type, row.get(1))
			.await;

		state.insert(
			services
				.state_compressor
				.compress_state_event(key, event_id)
				.await,
		);
	}

	let state = Arc::new(state);
	let saved = services
		.state_compressor
		.save_state(room_id, Arc::clone(&state))
		.await?;

	// All of it, not saved.added: an outlier member event already in the prior state had no membership recorded.
	services
		.state
		.force_state(room_id, saved.shortstatehash, state, saved.removed, state_lock)
		.await?;

	Ok(dropped)
}

/// Returns how many extremities named an event not imported: new events can't
/// build on one Tuwunel doesn't have. A delta's `skipped` covers only its
/// window, so an extremity an earlier run left out is looked up too.
async fn set_forward_extremities(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	skipped: &HashSet<String>,
	state_lock: &RoomMutexGuard,
) -> Result<usize> {
	let rows = source
		.rows("SELECT event_id FROM event_forward_extremities WHERE room_id = $1", &[
			&room_id.as_str()
		])
		.await?;

	let mut extremities: Vec<&EventId> = Vec::with_capacity(rows.len());
	for row in &rows {
		if let Some(event_id) = imported(row.get(0), skipped)
			&& held(services, event_id.as_str(), true).await
		{
			extremities.push(event_id);
		}
	}

	services
		.state
		.set_forward_extremities(room_id, extremities.iter().copied(), state_lock)
		.await;

	Ok(rows.len().saturating_sub(extremities.len()))
}

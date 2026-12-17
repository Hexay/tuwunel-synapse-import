//! A room's current state and forward extremities, from Synapse's, once its
//! events are appended.

use std::{collections::HashSet, sync::Arc};

use ruma::{EventId, RoomId, events::StateEventType};
use tuwunel_core::Result;
use tuwunel_service::{
	Services,
	rooms::{state::RoomMutexGuard, state_compressor::CompressedState},
};

use super::{
	super::{shadow::held, source::Source},
	events::imported,
};

/// Synapse's current state, installed as the room's, with membership caches
/// brought in line. Events that couldn't be imported stay in it, as they do in
/// the state other servers hold. Returns how many entries had an invalid ID.
pub(super) async fn set_current_state(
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
pub(super) async fn set_forward_extremities(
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

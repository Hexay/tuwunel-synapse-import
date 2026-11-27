//! The state before each timeline event, stored in tuwunel. Most events share
//! their predecessor's group, so each group's snapshot is compressed and
//! hashed once per room rather than once per event.

use std::{collections::HashMap, sync::Arc};

use ruma::{EventId, RoomId};
use tuwunel_core::Result;
use tuwunel_service::{
	Services,
	rooms::{short::ShortStateHash, state_compressor::CompressedState},
};

use super::state::{Before, StateGroups};

pub(super) struct EventStates {
	pub(super) groups: StateGroups,
	stored: HashMap<i64, ShortStateHash>,
}

/// An event's state before it, resolved and ready to store.
pub(super) enum Resolved {
	Stored(ShortStateHash),
	State(Option<i64>, CompressedState),
}

impl EventStates {
	pub(super) fn new(groups: StateGroups) -> Self { Self { groups, stored: HashMap::new() } }

	/// Fails for this event alone, when Synapse's groups for it are broken.
	pub(super) fn resolve(&mut self, before: Before) -> Result<Resolved> {
		match before {
			| Before::Computed(state) => Ok(Resolved::State(None, state)),
			| Before::Group(group) => match self.stored.get(&group) {
				| Some(&shortstatehash) => Ok(Resolved::Stored(shortstatehash)),
				| None => Ok(Resolved::State(Some(group), self.groups.compressed(group)?)),
			},
		}
	}

	/// Records `resolved` as `event_id`'s state; returns its snapshot.
	pub(super) async fn set(
		&mut self,
		services: &Services,
		event_id: &EventId,
		room_id: &RoomId,
		resolved: Resolved,
	) -> Result<ShortStateHash> {
		let (group, state) = match resolved {
			| Resolved::Stored(shortstatehash) => {
				services
					.state
					.set_event_shortstatehash(event_id, shortstatehash)
					.await;

				return Ok(shortstatehash);
			},
			| Resolved::State(group, state) => (group, state),
		};

		let shortstatehash = services
			.state
			.set_event_state(event_id, room_id, Arc::new(state))
			.await?;

		if let Some(group) = group {
			self.stored.insert(group, shortstatehash);
		}

		Ok(shortstatehash)
	}
}

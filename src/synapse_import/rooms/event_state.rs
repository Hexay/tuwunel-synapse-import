//! The state before each timeline event, stored in tuwunel. Most events share
//! their predecessor's group, so each group's snapshot is compressed and
//! hashed once per room rather than once per event.

use std::{collections::HashMap, sync::Arc};

use ruma::{EventId, RoomId};
use tuwunel_core::Result;
use tuwunel_service::{Services, rooms::short::ShortStateHash};

use super::state::{Before, StateGroups};

pub(super) struct EventStates {
	pub(super) groups: StateGroups,
	stored: HashMap<i64, ShortStateHash>,
}

impl EventStates {
	pub(super) fn new(groups: StateGroups) -> Self { Self { groups, stored: HashMap::new() } }

	/// Records `before` as `event_id`'s state; returns its snapshot.
	pub(super) async fn set(
		&mut self,
		services: &Services,
		event_id: &EventId,
		room_id: &RoomId,
		before: Before,
	) -> Result<ShortStateHash> {
		let group = match before {
			| Before::Computed(state) =>
				return services
					.state
					.set_event_state(event_id, room_id, Arc::new(state))
					.await,
			| Before::Group(group) => group,
		};

		if let Some(&shortstatehash) = self.stored.get(&group) {
			services
				.state
				.set_event_shortstatehash(event_id, shortstatehash)
				.await;

			return Ok(shortstatehash);
		}

		let state = self.groups.compressed(group)?;
		let shortstatehash = services
			.state
			.set_event_state(event_id, room_id, Arc::new(state))
			.await?;

		self.stored.insert(group, shortstatehash);
		Ok(shortstatehash)
	}
}

//! The state before each timeline event, stored in tuwunel. Most events share
//! their predecessor's group, so each group's snapshot is compressed and
//! hashed once per room rather than once per event.

use std::{collections::HashMap, sync::Arc};

use ruma::{EventId, RoomId};
use tuwunel_core::{Result, err};
use tuwunel_matrix::{Event as _, PduEvent};
use tuwunel_service::{
	Services,
	rooms::{short::ShortStateHash, state_compressor::CompressedState},
};

use super::{
	super::{Report, source::Source},
	state::{Before, StateGroups},
};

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

	/// Stores the state before `pdu`, from Synapse's `state_group` after it;
	/// `None` when the groups don't give it, which is reported.
	pub(super) async fn state_before(
		&mut self,
		services: &Services,
		source: &Source,
		pdu: &PduEvent,
		state_group: Option<i64>,
		report: &mut Report,
	) -> Result<Option<ShortStateHash>> {
		let before = self
			.groups
			.before(services, source, pdu, state_group)
			.await
			.and_then(|before| {
				before.ok_or_else(|| err!("Synapse doesn't record the state before it"))
			})
			.and_then(|before| self.resolve(before));

		let (room_id, event_id) = (pdu.room_id(), pdu.event_id());
		let Some(before) = report.keep(format_args!("{room_id} event {event_id}"), before) else {
			return Ok(None);
		};

		self.set(services, event_id, room_id, before)
			.await
			.map(Some)
	}
}

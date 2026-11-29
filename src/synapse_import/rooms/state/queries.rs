//! Synapse's state group graph and each group's delta, read for one room or
//! one event.

use std::{
	collections::{HashMap, hash_map::Entry},
	pin::pin,
};

use futures::TryStreamExt;
use ruma::{EventId, RoomId, events::StateEventType};
use tuwunel_core::Result;
use tuwunel_matrix::{Event as _, PduEvent};
use tuwunel_service::{Services, rooms::short::ShortStateKey};

use super::{
	super::super::source::{Param, Source, placeholders},
	Group, StateGroups,
};

pub(super) async fn load_edges(source: &Source, room_id: &RoomId) -> Result<HashMap<i64, Group>> {
	let mut rows = pin!(
		source
			.state()
			.stream(
				"SELECT g.id, e.prev_state_group FROM state_groups g LEFT JOIN \
				 state_group_edges e ON e.state_group = g.id WHERE g.room_id = $1",
				&[&room_id.as_str()],
			)
			.await?
	);

	let mut groups: HashMap<i64, Group> = HashMap::new();
	while let Some(row) = rows.try_next().await? {
		groups.entry(row.get(0)).or_default().parent = row.get(1);
	}

	Ok(groups)
}

/// The group of each of `pdu`'s predecessors, where Synapse recorded one.
pub(super) async fn prev_groups(source: &Source, pdu: &PduEvent) -> Result<Vec<Option<i64>>> {
	let prevs: Vec<&str> = pdu.prev_events().map(EventId::as_str).collect();
	if prevs.is_empty() {
		return Ok(Vec::new());
	}

	let params: Vec<&dyn Param> = prevs
		.iter()
		.map(|prev| -> &dyn Param { prev })
		.collect();
	let groups: HashMap<String, i64> = source
		.rows(
			&format!(
				"SELECT event_id, state_group FROM event_to_state_groups WHERE event_id IN ({})",
				placeholders(0, prevs.len())
			),
			&params,
		)
		.await?
		.iter()
		.map(|row| (row.get(0), row.get(1)))
		.collect();

	Ok(prevs
		.iter()
		.map(|prev| groups.get(*prev).copied())
		.collect())
}

impl StateGroups {
	pub(super) async fn load_deltas(
		&mut self,
		services: &Services,
		source: &Source,
		room_id: &RoomId,
	) -> Result {
		// Through state_groups: Synapse indexes state_groups_state by group, not by room.
		let mut rows = pin!(
			source
				.state()
				.stream(
					"SELECT s.state_group, s.type, s.state_key, s.event_id FROM state_groups g \
					 JOIN state_groups_state s ON s.state_group = g.id WHERE g.room_id = $1",
					&[&room_id.as_str()],
				)
				.await?
		);

		let mut keys: HashMap<(String, String), ShortStateKey> = HashMap::new();
		while let Some(row) = rows.try_next().await? {
			let event_id = row
				.get::<_, Option<&str>>(3)
				.map(<&EventId>::try_from);

			if matches!(event_id, Some(Err(_))) {
				self.dropped = self.dropped.saturating_add(1);
				continue;
			}

			let key = match keys.entry((row.get(1), row.get(2))) {
				| Entry::Occupied(entry) => *entry.get(),
				| Entry::Vacant(entry) => {
					let (event_type, state_key) = entry.key();
					let short = services
						.short
						.get_or_create_shortstatekey(
							&StateEventType::from(event_type.as_str()),
							state_key,
						)
						.await;

					*entry.insert(short)
				},
			};

			let group = self.groups.entry(row.get(0)).or_default();
			match event_id {
				| Some(Ok(event_id)) => {
					let event = services
						.short
						.get_or_create_shorteventid(event_id)
						.await;

					group.delta.push((key, event));
				},
				| _ => group.removed.push(key),
			}
		}

		Ok(())
	}
}

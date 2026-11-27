//! Synapse's state group graph, read for one room or one event.

use std::{collections::HashMap, pin::pin};

use futures::TryStreamExt;
use ruma::{EventId, RoomId};
use tuwunel_core::Result;
use tuwunel_matrix::{Event as _, PduEvent};

use super::{
	super::super::source::{Param, Source, placeholders},
	Group,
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
